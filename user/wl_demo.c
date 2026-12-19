/*
 * WMOS v44.0.0 Ring-3 Wayland Binary Wire Protocol Verification Client (/disk/bin/wl_demo.elf)
 * Compiled with baseline x86-64-v1 static musl-1.2.5 toolchain; runs cleanly on both Linux host
 * and WMOS Ring-3.
 *
 * Exchanges authentic little-endian Wayland 1.x binary wire messages over an AF_UNIX SOCK_STREAM
 * socketpair() between client and embedded Wayland compositor stub:
 *   1. wl_display(1).get_registry(2) -> 3x wl_registry(2).global events (wl_compositor, wl_shm, xdg_wm_base)
 *   2. wl_registry(2).bind(wl_compositor -> 3, wl_shm -> 5) -> 2x wl_shm(5).format events
 *   3. wl_compositor(3).create_surface(4)
 *   4. wl_shm(5).create_pool(6) + wl_shm_pool(6).create_buffer(7, 0, 160, 120, 640, ARGB8888)
 *   5. wl_surface(4).attach(7, 0, 0) + wl_surface(4).damage(0, 0, 160, 120) + wl_surface(4).commit()
 *      -> wl_buffer(7).release()
 *   6. wl_display(1).sync(8) -> wl_callback(8).done(serial) + wl_display(1).delete_id(8)
 *
 * Verifies exact Wayland wire header/payload framing byte-for-byte and prints:
 *   WL_DEMO_PASS globals=3 surface=4 commits=1 wire_bytes=<N>
 */

#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/socket.h>

#define WL_DISPLAY_ID                    1u
#define WL_REGISTRY_ID                   2u
#define WL_COMPOSITOR_ID                 3u
#define WL_SURFACE_ID                    4u
#define WL_SHM_ID                        5u
#define WL_SHM_POOL_ID                   6u
#define WL_BUFFER_ID                     7u
#define WL_SYNC_CB_ID                    8u

#define WL_DISPLAY_REQ_SYNC              0u
#define WL_DISPLAY_REQ_GET_REGISTRY      1u
#define WL_REGISTRY_REQ_BIND             0u
#define WL_COMPOSITOR_REQ_CREATE_SURFACE 0u
#define WL_SHM_REQ_CREATE_POOL           0u
#define WL_SHM_POOL_REQ_CREATE_BUFFER    0u
#define WL_SURFACE_REQ_ATTACH            1u
#define WL_SURFACE_REQ_DAMAGE            2u
#define WL_SURFACE_REQ_COMMIT            6u

#define WL_DISPLAY_EVT_DELETE_ID         1u
#define WL_CALLBACK_EVT_DONE             0u
#define WL_REGISTRY_EVT_GLOBAL           0u
#define WL_SHM_EVT_FORMAT                0u
#define WL_BUFFER_EVT_RELEASE            0u

#define WL_SHM_FORMAT_ARGB8888           0u
#define WL_SHM_FORMAT_XRGB8888           1u

#define GLOBAL_WL_COMPOSITOR             1u
#define GLOBAL_WL_SHM                    2u
#define GLOBAL_XDG_WM_BASE               3u

#define WL_MAX_MSG                       256u

typedef struct {
    uint32_t object_id;
    uint16_t size;
    uint16_t opcode;
} wl_hdr_t;

typedef struct {
    uint32_t reg_id;
    uint32_t comp_id;
    uint32_t shm_id;
    uint32_t pool_id;
    uint32_t buf_id;
    uint32_t surf_id;
    uint32_t attached_buf;
    uint32_t commits;
    uint32_t next_serial;
    int32_t  dmg_w;
    int32_t  dmg_h;
} wl_server_state_t;

static uint32_t g_wire_bytes = 0;

static void put_u32_le(uint8_t *dst, uint32_t v) {
    dst[0] = (uint8_t)(v & 0xFFu);
    dst[1] = (uint8_t)((v >> 8) & 0xFFu);
    dst[2] = (uint8_t)((v >> 16) & 0xFFu);
    dst[3] = (uint8_t)((v >> 24) & 0xFFu);
}

static uint32_t get_u32_le(const uint8_t *src) {
    return ((uint32_t)src[0])
         | ((uint32_t)src[1] << 8)
         | ((uint32_t)src[2] << 16)
         | ((uint32_t)src[3] << 24);
}

static uint32_t append_u32(uint8_t *buf, uint32_t off, uint32_t v) {
    put_u32_le(buf + off, v);
    return off + 4u;
}

static uint32_t append_i32(uint8_t *buf, uint32_t off, int32_t v) {
    put_u32_le(buf + off, (uint32_t)v);
    return off + 4u;
}

static uint32_t append_wl_str(uint8_t *buf, uint32_t off, const char *s) {
    uint32_t slen = (uint32_t)strlen(s);
    uint32_t wire_len = slen + 1u;
    uint32_t padded = (wire_len + 3u) & ~3u;
    put_u32_le(buf + off, wire_len);
    off += 4u;
    memcpy(buf + off, s, slen);
    buf[off + slen] = 0;
    for (uint32_t i = wire_len; i < padded; i++) {
        buf[off + i] = 0;
    }
    return off + padded;
}

static int decode_wl_str(const uint8_t *args, uint32_t args_len, uint32_t *cursor,
                         char *out, uint32_t out_cap) {
    if (*cursor + 4u > args_len) {
        return -1;
    }
    uint32_t wire_len = get_u32_le(args + *cursor);
    *cursor += 4u;
    if (wire_len == 0u) {
        if (out_cap > 0u) {
            out[0] = '\0';
        }
        return 0;
    }
    uint32_t padded = (wire_len + 3u) & ~3u;
    if (*cursor + padded > args_len) {
        return -1;
    }
    if (args[*cursor + wire_len - 1u] != 0u) {
        return -1;
    }
    for (uint32_t i = wire_len; i < padded; i++) {
        if (args[*cursor + i] != 0u) {
            return -1;
        }
    }
    if (wire_len > out_cap) {
        return -1;
    }
    memcpy(out, args + *cursor, wire_len);
    *cursor += padded;
    return 0;
}

static int write_all(int fd, const uint8_t *buf, uint32_t len) {
    uint32_t done = 0;
    while (done < len) {
        ssize_t n = write(fd, buf + done, (size_t)(len - done));
        if (n <= 0) {
            return -1;
        }
        done += (uint32_t)n;
    }
    g_wire_bytes += len;
    return 0;
}

static int read_exact(int fd, uint8_t *buf, uint32_t len) {
    uint32_t done = 0;
    while (done < len) {
        ssize_t n = read(fd, buf + done, (size_t)(len - done));
        if (n <= 0) {
            return -1;
        }
        done += (uint32_t)n;
    }
    return 0;
}

static int wl_send_msg(int fd, uint32_t obj_id, uint16_t opcode,
                       const uint8_t *args, uint32_t args_len) {
    uint32_t padded = (args_len + 3u) & ~3u;
    uint32_t total = 8u + padded;
    uint8_t frame[WL_MAX_MSG];
    if (total > WL_MAX_MSG) {
        return -1;
    }
    put_u32_le(frame, obj_id);
    put_u32_le(frame + 4u, (total << 16) | (uint32_t)opcode);
    if (args_len > 0u) {
        memcpy(frame + 8u, args, args_len);
    }
    for (uint32_t i = args_len; i < padded; i++) {
        frame[8u + i] = 0;
    }
    return write_all(fd, frame, total);
}

static int wl_recv_msg(int fd, wl_hdr_t *hdr, uint8_t *args_out, uint32_t *args_len_out) {
    uint8_t raw_hdr[8];
    if (read_exact(fd, raw_hdr, 8u) != 0) {
        return -1;
    }
    uint32_t obj_id = get_u32_le(raw_hdr);
    uint32_t word1 = get_u32_le(raw_hdr + 4u);
    uint16_t size = (uint16_t)(word1 >> 16);
    uint16_t opcode = (uint16_t)(word1 & 0xFFFFu);
    if (obj_id == 0u || size < 8u || (size & 3u) != 0u || size > WL_MAX_MSG) {
        return -1;
    }
    uint32_t payload_len = (uint32_t)size - 8u;
    if (payload_len > 0u) {
        if (read_exact(fd, args_out, payload_len) != 0) {
            return -1;
        }
    }
    hdr->object_id = obj_id;
    hdr->size = size;
    hdr->opcode = opcode;
    *args_len_out = payload_len;
    return 0;
}

static int server_send_global(int srv_fd, uint32_t reg_id, uint32_t name,
                              const char *iface, uint32_t version) {
    uint8_t args[WL_MAX_MSG];
    uint32_t off = 0;
    off = append_u32(args, off, name);
    off = append_wl_str(args, off, iface);
    off = append_u32(args, off, version);
    return wl_send_msg(srv_fd, reg_id, WL_REGISTRY_EVT_GLOBAL, args, off);
}

static int server_process_one(int srv_fd, wl_server_state_t *st) {
    wl_hdr_t hdr;
    uint8_t args[WL_MAX_MSG];
    uint32_t args_len = 0;
    if (wl_recv_msg(srv_fd, &hdr, args, &args_len) != 0) {
        return -1;
    }

    if (hdr.object_id == WL_DISPLAY_ID) {
        if (hdr.opcode == WL_DISPLAY_REQ_GET_REGISTRY && args_len == 4u) {
            st->reg_id = get_u32_le(args);
            if (server_send_global(srv_fd, st->reg_id, GLOBAL_WL_COMPOSITOR, "wl_compositor", 4u) != 0) {
                return -1;
            }
            if (server_send_global(srv_fd, st->reg_id, GLOBAL_WL_SHM, "wl_shm", 1u) != 0) {
                return -1;
            }
            if (server_send_global(srv_fd, st->reg_id, GLOBAL_XDG_WM_BASE, "xdg_wm_base", 2u) != 0) {
                return -1;
            }
            return 0;
        }
        if (hdr.opcode == WL_DISPLAY_REQ_SYNC && args_len == 4u) {
            uint32_t cb_id = get_u32_le(args);
            uint32_t serial = st->next_serial++;
            uint8_t out_args[4];
            put_u32_le(out_args, serial);
            if (wl_send_msg(srv_fd, cb_id, WL_CALLBACK_EVT_DONE, out_args, 4u) != 0) {
                return -1;
            }
            put_u32_le(out_args, cb_id);
            return wl_send_msg(srv_fd, WL_DISPLAY_ID, WL_DISPLAY_EVT_DELETE_ID, out_args, 4u);
        }
        return -1;
    }

    if (hdr.object_id == st->reg_id && hdr.opcode == WL_REGISTRY_REQ_BIND) {
        uint32_t cur = 0;
        if (args_len < 16u) {
            return -1;
        }
        uint32_t name = get_u32_le(args);
        cur = 4u;
        char iface[64];
        if (decode_wl_str(args, args_len, &cur, iface, sizeof(iface)) != 0) {
            return -1;
        }
        if (cur + 8u != args_len) {
            return -1;
        }
        uint32_t version = get_u32_le(args + cur);
        uint32_t new_id = get_u32_le(args + cur + 4u);
        if (name == GLOBAL_WL_COMPOSITOR && strcmp(iface, "wl_compositor") == 0 && version == 4u) {
            st->comp_id = new_id;
            return 0;
        }
        if (name == GLOBAL_WL_SHM && strcmp(iface, "wl_shm") == 0 && version == 1u) {
            st->shm_id = new_id;
            uint8_t f0[4];
            uint8_t f1[4];
            put_u32_le(f0, WL_SHM_FORMAT_ARGB8888);
            put_u32_le(f1, WL_SHM_FORMAT_XRGB8888);
            if (wl_send_msg(srv_fd, st->shm_id, WL_SHM_EVT_FORMAT, f0, 4u) != 0) {
                return -1;
            }
            return wl_send_msg(srv_fd, st->shm_id, WL_SHM_EVT_FORMAT, f1, 4u);
        }
        return -1;
    }

    if (hdr.object_id == st->comp_id && hdr.opcode == WL_COMPOSITOR_REQ_CREATE_SURFACE && args_len == 4u) {
        st->surf_id = get_u32_le(args);
        return 0;
    }

    if (hdr.object_id == st->shm_id && hdr.opcode == WL_SHM_REQ_CREATE_POOL && args_len == 8u) {
        st->pool_id = get_u32_le(args);
        int32_t pool_size = (int32_t)get_u32_le(args + 4u);
        return (st->pool_id != 0u && pool_size > 0) ? 0 : -1;
    }

    if (hdr.object_id == st->pool_id && hdr.opcode == WL_SHM_POOL_REQ_CREATE_BUFFER && args_len == 24u) {
        st->buf_id = get_u32_le(args);
        int32_t offset = (int32_t)get_u32_le(args + 4u);
        int32_t w = (int32_t)get_u32_le(args + 8u);
        int32_t h = (int32_t)get_u32_le(args + 12u);
        int32_t stride = (int32_t)get_u32_le(args + 16u);
        uint32_t fmt = get_u32_le(args + 20u);
        if (st->buf_id == 0u || offset < 0 || w <= 0 || h <= 0 || stride < w * 4 || fmt != WL_SHM_FORMAT_ARGB8888) {
            return -1;
        }
        return 0;
    }

    if (hdr.object_id == st->surf_id) {
        if (hdr.opcode == WL_SURFACE_REQ_ATTACH && args_len == 12u) {
            st->attached_buf = get_u32_le(args);
            return 0;
        }
        if (hdr.opcode == WL_SURFACE_REQ_DAMAGE && args_len == 16u) {
            st->dmg_w = (int32_t)get_u32_le(args + 8u);
            st->dmg_h = (int32_t)get_u32_le(args + 12u);
            return 0;
        }
        if (hdr.opcode == WL_SURFACE_REQ_COMMIT && args_len == 0u) {
            if (st->attached_buf != st->buf_id || st->dmg_w <= 0 || st->dmg_h <= 0) {
                return -1;
            }
            st->commits += 1u;
            return wl_send_msg(srv_fd, st->buf_id, WL_BUFFER_EVT_RELEASE, NULL, 0u);
        }
    }

    return -1;
}

int main(void) {
    int sv[2] = { -1, -1 };
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv) != 0) {
        printf("WL_DEMO_FAIL: socketpair(AF_UNIX) failed\n");
        return 1;
    }

    int cli_fd = sv[0];
    int srv_fd = sv[1];
    wl_server_state_t srv;
    memset(&srv, 0, sizeof(srv));
    srv.next_serial = 1u;

    /* 1. Client -> Server: wl_display(1).get_registry(new_id=2) */
    uint8_t args[WL_MAX_MSG];
    uint32_t off = append_u32(args, 0u, WL_REGISTRY_ID);
    if (wl_send_msg(cli_fd, WL_DISPLAY_ID, WL_DISPLAY_REQ_GET_REGISTRY, args, off) != 0) {
        printf("WL_DEMO_FAIL: send get_registry\n");
        close(cli_fd);
        close(srv_fd);
        return 2;
    }
    if (server_process_one(srv_fd, &srv) != 0) {
        printf("WL_DEMO_FAIL: server get_registry\n");
        close(cli_fd);
        close(srv_fd);
        return 3;
    }

    /* 2. Client receives and verifies all 3 wl_registry.global binary wire events */
    uint32_t globals = 0;
    int got_comp = 0;
    int got_shm = 0;
    int got_xdg = 0;
    for (uint32_t i = 0; i < 3u; i++) {
        wl_hdr_t hdr;
        uint8_t rbuf[WL_MAX_MSG];
        uint32_t rlen = 0;
        if (wl_recv_msg(cli_fd, &hdr, rbuf, &rlen) != 0) {
            printf("WL_DEMO_FAIL: recv global %u\n", i);
            close(cli_fd);
            close(srv_fd);
            return 4;
        }
        if (hdr.object_id != WL_REGISTRY_ID || hdr.opcode != WL_REGISTRY_EVT_GLOBAL || rlen < 12u) {
            printf("WL_DEMO_FAIL: bad global header obj=%u op=%u len=%u\n",
                   hdr.object_id, hdr.opcode, rlen);
            close(cli_fd);
            close(srv_fd);
            return 5;
        }
        uint32_t name = get_u32_le(rbuf);
        uint32_t cur = 4u;
        char iface[64];
        if (decode_wl_str(rbuf, rlen, &cur, iface, sizeof(iface)) != 0 || cur + 4u != rlen) {
            printf("WL_DEMO_FAIL: bad global string framing\n");
            close(cli_fd);
            close(srv_fd);
            return 6;
        }
        uint32_t ver = get_u32_le(rbuf + cur);
        if (name == GLOBAL_WL_COMPOSITOR && strcmp(iface, "wl_compositor") == 0 && ver == 4u) {
            got_comp = 1;
        } else if (name == GLOBAL_WL_SHM && strcmp(iface, "wl_shm") == 0 && ver == 1u) {
            got_shm = 1;
        } else if (name == GLOBAL_XDG_WM_BASE && strcmp(iface, "xdg_wm_base") == 0 && ver == 2u) {
            got_xdg = 1;
        } else {
            printf("WL_DEMO_FAIL: unexpected global name=%u iface=%s ver=%u\n", name, iface, ver);
            close(cli_fd);
            close(srv_fd);
            return 7;
        }
        globals++;
    }
    if (globals != 3u || !got_comp || !got_shm || !got_xdg) {
        printf("WL_DEMO_FAIL: missing globals\n");
        close(cli_fd);
        close(srv_fd);
        return 8;
    }

    /* 3. Bind wl_compositor -> id 3, then create_surface -> id 4 */
    off = 0u;
    off = append_u32(args, off, GLOBAL_WL_COMPOSITOR);
    off = append_wl_str(args, off, "wl_compositor");
    off = append_u32(args, off, 4u);
    off = append_u32(args, off, WL_COMPOSITOR_ID);
    if (wl_send_msg(cli_fd, WL_REGISTRY_ID, WL_REGISTRY_REQ_BIND, args, off) != 0 ||
        server_process_one(srv_fd, &srv) != 0) {
        printf("WL_DEMO_FAIL: bind wl_compositor\n");
        close(cli_fd);
        close(srv_fd);
        return 9;
    }

    off = append_u32(args, 0u, WL_SURFACE_ID);
    if (wl_send_msg(cli_fd, WL_COMPOSITOR_ID, WL_COMPOSITOR_REQ_CREATE_SURFACE, args, off) != 0 ||
        server_process_one(srv_fd, &srv) != 0) {
        printf("WL_DEMO_FAIL: create_surface\n");
        close(cli_fd);
        close(srv_fd);
        return 10;
    }

    /* 4. Bind wl_shm -> id 5 (expect 2 wl_shm.format events), create_pool(6), create_buffer(7) */
    off = 0u;
    off = append_u32(args, off, GLOBAL_WL_SHM);
    off = append_wl_str(args, off, "wl_shm");
    off = append_u32(args, off, 1u);
    off = append_u32(args, off, WL_SHM_ID);
    if (wl_send_msg(cli_fd, WL_REGISTRY_ID, WL_REGISTRY_REQ_BIND, args, off) != 0 ||
        server_process_one(srv_fd, &srv) != 0) {
        printf("WL_DEMO_FAIL: bind wl_shm\n");
        close(cli_fd);
        close(srv_fd);
        return 11;
    }
    for (uint32_t i = 0; i < 2u; i++) {
        wl_hdr_t hdr;
        uint8_t rbuf[WL_MAX_MSG];
        uint32_t rlen = 0;
        if (wl_recv_msg(cli_fd, &hdr, rbuf, &rlen) != 0 ||
            hdr.object_id != WL_SHM_ID || hdr.opcode != WL_SHM_EVT_FORMAT || rlen != 4u) {
            printf("WL_DEMO_FAIL: shm format event\n");
            close(cli_fd);
            close(srv_fd);
            return 12;
        }
    }

    const int32_t w = 160;
    const int32_t h = 120;
    const int32_t stride = w * 4;
    off = 0u;
    off = append_u32(args, off, WL_SHM_POOL_ID);
    off = append_i32(args, off, stride * h);
    if (wl_send_msg(cli_fd, WL_SHM_ID, WL_SHM_REQ_CREATE_POOL, args, off) != 0 ||
        server_process_one(srv_fd, &srv) != 0) {
        printf("WL_DEMO_FAIL: create_pool\n");
        close(cli_fd);
        close(srv_fd);
        return 13;
    }

    off = 0u;
    off = append_u32(args, off, WL_BUFFER_ID);
    off = append_i32(args, off, 0);
    off = append_i32(args, off, w);
    off = append_i32(args, off, h);
    off = append_i32(args, off, stride);
    off = append_u32(args, off, WL_SHM_FORMAT_ARGB8888);
    if (wl_send_msg(cli_fd, WL_SHM_POOL_ID, WL_SHM_POOL_REQ_CREATE_BUFFER, args, off) != 0 ||
        server_process_one(srv_fd, &srv) != 0) {
        printf("WL_DEMO_FAIL: create_buffer\n");
        close(cli_fd);
        close(srv_fd);
        return 14;
    }

    /* 5. wl_surface(4).attach(7, 0, 0), damage(0, 0, 160, 120), commit() -> wl_buffer(7).release() */
    off = 0u;
    off = append_u32(args, off, WL_BUFFER_ID);
    off = append_i32(args, off, 0);
    off = append_i32(args, off, 0);
    if (wl_send_msg(cli_fd, WL_SURFACE_ID, WL_SURFACE_REQ_ATTACH, args, off) != 0 ||
        server_process_one(srv_fd, &srv) != 0) {
        printf("WL_DEMO_FAIL: surface attach\n");
        close(cli_fd);
        close(srv_fd);
        return 15;
    }

    off = 0u;
    off = append_i32(args, off, 0);
    off = append_i32(args, off, 0);
    off = append_i32(args, off, w);
    off = append_i32(args, off, h);
    if (wl_send_msg(cli_fd, WL_SURFACE_ID, WL_SURFACE_REQ_DAMAGE, args, off) != 0 ||
        server_process_one(srv_fd, &srv) != 0) {
        printf("WL_DEMO_FAIL: surface damage\n");
        close(cli_fd);
        close(srv_fd);
        return 16;
    }

    if (wl_send_msg(cli_fd, WL_SURFACE_ID, WL_SURFACE_REQ_COMMIT, NULL, 0u) != 0 ||
        server_process_one(srv_fd, &srv) != 0) {
        printf("WL_DEMO_FAIL: surface commit\n");
        close(cli_fd);
        close(srv_fd);
        return 17;
    }

    wl_hdr_t rel_hdr;
    uint8_t rel_buf[WL_MAX_MSG];
    uint32_t rel_len = 0;
    if (wl_recv_msg(cli_fd, &rel_hdr, rel_buf, &rel_len) != 0 ||
        rel_hdr.object_id != WL_BUFFER_ID || rel_hdr.opcode != WL_BUFFER_EVT_RELEASE || rel_len != 0u) {
        printf("WL_DEMO_FAIL: buffer release event\n");
        close(cli_fd);
        close(srv_fd);
        return 18;
    }

    /* 6. wl_display(1).sync(8) -> wl_callback(8).done(serial) + wl_display(1).delete_id(8) */
    off = append_u32(args, 0u, WL_SYNC_CB_ID);
    if (wl_send_msg(cli_fd, WL_DISPLAY_ID, WL_DISPLAY_REQ_SYNC, args, off) != 0 ||
        server_process_one(srv_fd, &srv) != 0) {
        printf("WL_DEMO_FAIL: display sync\n");
        close(cli_fd);
        close(srv_fd);
        return 19;
    }

    wl_hdr_t cb_hdr;
    uint8_t cb_buf[WL_MAX_MSG];
    uint32_t cb_len = 0;
    if (wl_recv_msg(cli_fd, &cb_hdr, cb_buf, &cb_len) != 0 ||
        cb_hdr.object_id != WL_SYNC_CB_ID || cb_hdr.opcode != WL_CALLBACK_EVT_DONE ||
        cb_len != 4u || get_u32_le(cb_buf) == 0u) {
        printf("WL_DEMO_FAIL: sync callback done\n");
        close(cli_fd);
        close(srv_fd);
        return 20;
    }

    wl_hdr_t del_hdr;
    uint8_t del_buf[WL_MAX_MSG];
    uint32_t del_len = 0;
    if (wl_recv_msg(cli_fd, &del_hdr, del_buf, &del_len) != 0 ||
        del_hdr.object_id != WL_DISPLAY_ID || del_hdr.opcode != WL_DISPLAY_EVT_DELETE_ID ||
        del_len != 4u || get_u32_le(del_buf) != WL_SYNC_CB_ID) {
        printf("WL_DEMO_FAIL: display delete_id\n");
        close(cli_fd);
        close(srv_fd);
        return 21;
    }

    close(cli_fd);
    close(srv_fd);

    printf("WL_DEMO_PASS globals=%u surface=%u commits=%u wire_bytes=%u\n",
           globals, srv.surf_id, srv.commits, g_wire_bytes);
    return 0;
}
