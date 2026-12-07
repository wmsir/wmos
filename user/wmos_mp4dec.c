/*
 * WMOS v23.0.0 Ring-3 Real H.264/AVC + ISO BMFF MP4 Video Decoder (/disk/bin/h264dec.elf)
 *
 * Links statically with pure-C `oneam/h264bsd` (ISO/IEC 14496-10 H.264/AVC decoder)
 * and baseline x86-64-v1 musl 1.2.5 libc.
 *
 * Usage:
 *   h264dec.elf --version
 *   h264dec.elf --info <input.mp4|input.mov|input.h264>
 *   h264dec.elf --decode <input.mp4|input.mov|input.h264> <output.wmv1> [max_frames]
 *
 * Output WMV1 binary frame pack format (little-endian):
 *   Offset  0..4 : "WMV1"
 *   Offset  4..6 : u16 width
 *   Offset  6..8 : u16 height
 *   Offset  8..10: u16 fps (clamped 1..60)
 *   Offset 10..12: u16 frame_count
 *   Offset 12..16: u32 duration_ms
 *   Offset 16..  : frame_count * (width * height * 3) raw RGB888 bytes
 */

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "h264bsd_decoder.h"
#include "h264bsd_util.h"

#define MAX_FRAMES_HARD 72
#define MAX_OUT_W 480
#define MAX_OUT_H 270

typedef struct {
    uint32_t first_chunk;
    uint32_t samples_per_chunk;
    uint32_t desc_idx;
} StscEntry;

typedef struct {
    int is_mp4;
    char codec[5];
    uint32_t width;
    uint32_t height;
    uint32_t timescale;
    uint64_t duration_units;
    uint32_t stts_delta;
    uint32_t fps;
    uint32_t nal_len_size;

    uint8_t *sps_pps_annexb;
    size_t sps_pps_len;

    uint32_t *sample_sizes;
    uint32_t sample_count;
    uint64_t *chunk_offsets;
    uint32_t chunk_count;
    StscEntry *stsc;
    uint32_t stsc_count;
} Mp4Track;

static uint16_t rd_be16(const uint8_t *p) {
    return (uint16_t)(((uint16_t)p[0] << 8) | p[1]);
}

static uint32_t rd_be32(const uint8_t *p) {
    return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) | ((uint32_t)p[2] << 8) | p[3];
}

static uint64_t rd_be64(const uint8_t *p) {
    return ((uint64_t)rd_be32(p) << 32) | rd_be32(p + 4);
}

static void wr_le16(uint8_t *p, uint16_t v) {
    p[0] = (uint8_t)(v & 0xFF);
    p[1] = (uint8_t)((v >> 8) & 0xFF);
}

static void wr_le32(uint8_t *p, uint32_t v) {
    p[0] = (uint8_t)(v & 0xFF);
    p[1] = (uint8_t)((v >> 8) & 0xFF);
    p[2] = (uint8_t)((v >> 16) & 0xFF);
    p[3] = (uint8_t)((v >> 24) & 0xFF);
}

static int fourcc_eq(const uint8_t *p, const char *s) {
    return p[0] == (uint8_t)s[0] && p[1] == (uint8_t)s[1] && p[2] == (uint8_t)s[2] && p[3] == (uint8_t)s[3];
}

static void mp4_track_free(Mp4Track *t) {
    free(t->sps_pps_annexb);
    free(t->sample_sizes);
    free(t->chunk_offsets);
    free(t->stsc);
    memset(t, 0, sizeof(*t));
}

static int parse_avcc(const uint8_t *d, size_t len, Mp4Track *t) {
    if (len < 7 || d[0] != 1) return 0;
    t->nal_len_size = (uint32_t)((d[4] & 0x03) + 1);
    uint8_t num_sps = (uint8_t)(d[5] & 0x1F);
    size_t pos = 6;
    size_t cap = 256;
    uint8_t *out = (uint8_t *)malloc(cap);
    size_t out_len = 0;
    if (!out) return 0;

    for (uint8_t i = 0; i < num_sps; i++) {
        if (pos + 2 > len) { free(out); return 0; }
        uint16_t slen = rd_be16(d + pos);
        pos += 2;
        if (pos + slen > len) { free(out); return 0; }
        while (out_len + 4 + slen > cap) {
            cap *= 2;
            out = (uint8_t *)realloc(out, cap);
            if (!out) return 0;
        }
        out[out_len++] = 0; out[out_len++] = 0; out[out_len++] = 0; out[out_len++] = 1;
        memcpy(out + out_len, d + pos, slen);
        out_len += slen;
        pos += slen;
    }
    if (pos + 1 > len) { free(out); return 0; }
    uint8_t num_pps = d[pos++];
    for (uint8_t i = 0; i < num_pps; i++) {
        if (pos + 2 > len) { free(out); return 0; }
        uint16_t plen = rd_be16(d + pos);
        pos += 2;
        if (pos + plen > len) { free(out); return 0; }
        while (out_len + 4 + plen > cap) {
            cap *= 2;
            out = (uint8_t *)realloc(out, cap);
            if (!out) return 0;
        }
        out[out_len++] = 0; out[out_len++] = 0; out[out_len++] = 0; out[out_len++] = 1;
        memcpy(out + out_len, d + pos, plen);
        out_len += plen;
        pos += plen;
    }

    free(t->sps_pps_annexb);
    t->sps_pps_annexb = out;
    t->sps_pps_len = out_len;
    return 1;
}

static void parse_stbl(const uint8_t *buf, size_t len, Mp4Track *t) {
    size_t pos = 0;
    while (pos + 8 <= len) {
        uint64_t sz = rd_be32(buf + pos);
        const uint8_t *typ = buf + pos + 4;
        size_t hdr = 8;
        if (sz == 1 && pos + 16 <= len) {
            sz = rd_be64(buf + pos + 8);
            hdr = 16;
        } else if (sz == 0) {
            sz = len - pos;
        }
        if (sz < hdr || pos + sz > len) break;
        const uint8_t *body = buf + pos + hdr;
        size_t blen = (size_t)(sz - hdr);

        if (fourcc_eq(typ, "stsd") && blen >= 16) {
            /* FullBox(4) + entry_count(4) + VisualSampleEntry */
            const uint8_t *e = body + 8;
            size_t elen = blen - 8;
            if (elen >= 86) {
                uint32_t esz = rd_be32(e);
                if (esz >= 86 && esz <= elen) {
                    memcpy(t->codec, e + 4, 4);
                    t->codec[4] = '\0';
                    t->width = rd_be16(e + 32);
                    t->height = rd_be16(e + 34);
                    /* Scan child boxes inside VisualSampleEntry starting at offset 86 */
                    size_t sub = 86;
                    while (sub + 8 <= esz) {
                        uint32_t csz = rd_be32(e + sub);
                        if (csz < 8 || sub + csz > esz) break;
                        if (fourcc_eq(e + sub + 4, "avcC")) {
                            parse_avcc(e + sub + 8, csz - 8, t);
                        }
                        sub += csz;
                    }
                }
            }
        } else if (fourcc_eq(typ, "stsz") && blen >= 12) {
            uint32_t uniform_sz = rd_be32(body + 4);
            uint32_t count = rd_be32(body + 8);
            if (count > 0 && count <= 200000) {
                uint32_t *arr = (uint32_t *)malloc((size_t)count * sizeof(uint32_t));
                if (arr) {
                    if (uniform_sz > 0) {
                        for (uint32_t i = 0; i < count; i++) arr[i] = uniform_sz;
                        free(t->sample_sizes);
                        t->sample_sizes = arr;
                        t->sample_count = count;
                    } else if (blen >= 12 + (size_t)count * 4) {
                        for (uint32_t i = 0; i < count; i++) {
                            arr[i] = rd_be32(body + 12 + (size_t)i * 4);
                        }
                        free(t->sample_sizes);
                        t->sample_sizes = arr;
                        t->sample_count = count;
                    } else {
                        free(arr);
                    }
                }
            }
        } else if (fourcc_eq(typ, "stco") && blen >= 8) {
            uint32_t count = rd_be32(body + 4);
            if (count > 0 && count <= 200000 && blen >= 8 + (size_t)count * 4) {
                uint64_t *arr = (uint64_t *)malloc((size_t)count * sizeof(uint64_t));
                if (arr) {
                    for (uint32_t i = 0; i < count; i++) {
                        arr[i] = rd_be32(body + 8 + (size_t)i * 4);
                    }
                    free(t->chunk_offsets);
                    t->chunk_offsets = arr;
                    t->chunk_count = count;
                }
            }
        } else if (fourcc_eq(typ, "co64") && blen >= 8) {
            uint32_t count = rd_be32(body + 4);
            if (count > 0 && count <= 200000 && blen >= 8 + (size_t)count * 8) {
                uint64_t *arr = (uint64_t *)malloc((size_t)count * sizeof(uint64_t));
                if (arr) {
                    for (uint32_t i = 0; i < count; i++) {
                        arr[i] = rd_be64(body + 8 + (size_t)i * 8);
                    }
                    free(t->chunk_offsets);
                    t->chunk_offsets = arr;
                    t->chunk_count = count;
                }
            }
        } else if (fourcc_eq(typ, "stsc") && blen >= 8) {
            uint32_t count = rd_be32(body + 4);
            if (count > 0 && count <= 200000 && blen >= 8 + (size_t)count * 12) {
                StscEntry *arr = (StscEntry *)malloc((size_t)count * sizeof(StscEntry));
                if (arr) {
                    for (uint32_t i = 0; i < count; i++) {
                        const uint8_t *p = body + 8 + (size_t)i * 12;
                        arr[i].first_chunk = rd_be32(p);
                        arr[i].samples_per_chunk = rd_be32(p + 4);
                        arr[i].desc_idx = rd_be32(p + 8);
                    }
                    free(t->stsc);
                    t->stsc = arr;
                    t->stsc_count = count;
                }
            }
        } else if (fourcc_eq(typ, "stts") && blen >= 16) {
            uint32_t cnt = rd_be32(body + 4);
            if (cnt >= 1) {
                t->stts_delta = rd_be32(body + 12);
            }
        }

        pos += (size_t)sz;
    }
}

static int parse_trak(const uint8_t *buf, size_t len, Mp4Track *out_track) {
    Mp4Track cand;
    memset(&cand, 0, sizeof(cand));
    cand.is_mp4 = 1;
    int is_vide = 0;

    /* Find mdia box */
    size_t pos = 0;
    while (pos + 8 <= len) {
        uint64_t sz = rd_be32(buf + pos);
        const uint8_t *typ = buf + pos + 4;
        size_t hdr = 8;
        if (sz == 1 && pos + 16 <= len) { sz = rd_be64(buf + pos + 8); hdr = 16; }
        else if (sz == 0) sz = len - pos;
        if (sz < hdr || pos + sz > len) break;

        if (fourcc_eq(typ, "mdia")) {
            const uint8_t *mb = buf + pos + hdr;
            size_t ml = (size_t)(sz - hdr);
            size_t mp = 0;
            while (mp + 8 <= ml) {
                uint64_t msz = rd_be32(mb + mp);
                const uint8_t *mt = mb + mp + 4;
                size_t mhdr = 8;
                if (msz == 1 && mp + 16 <= ml) { msz = rd_be64(mb + mp + 8); mhdr = 16; }
                else if (msz == 0) msz = ml - mp;
                if (msz < mhdr || mp + msz > ml) break;
                const uint8_t *mbody = mb + mp + mhdr;
                size_t mblen = (size_t)(msz - mhdr);

                if (fourcc_eq(mt, "mdhd") && mblen >= 20) {
                    uint8_t ver = mbody[0];
                    if (ver == 0 && mblen >= 20) {
                        cand.timescale = rd_be32(mbody + 12);
                        cand.duration_units = rd_be32(mbody + 16);
                    } else if (ver == 1 && mblen >= 32) {
                        cand.timescale = rd_be32(mbody + 20);
                        cand.duration_units = rd_be64(mbody + 24);
                    }
                } else if (fourcc_eq(mt, "hdlr") && mblen >= 12) {
                    if (fourcc_eq(mbody + 8, "vide")) {
                        is_vide = 1;
                    }
                } else if (fourcc_eq(mt, "minf")) {
                    size_t ip = 0;
                    while (ip + 8 <= mblen) {
                        uint64_t isz = rd_be32(mbody + ip);
                        const uint8_t *it = mbody + ip + 4;
                        size_t ihdr = 8;
                        if (isz == 1 && ip + 16 <= mblen) { isz = rd_be64(mbody + ip + 8); ihdr = 16; }
                        else if (isz == 0) isz = mblen - ip;
                        if (isz < ihdr || ip + isz > mblen) break;
                        if (fourcc_eq(it, "stbl")) {
                            parse_stbl(mbody + ip + ihdr, (size_t)(isz - ihdr), &cand);
                        }
                        ip += (size_t)isz;
                    }
                }
                mp += (size_t)msz;
            }
        }
        pos += (size_t)sz;
    }

    if (is_vide && cand.sample_count > 0 && cand.chunk_count > 0) {
        if (cand.timescale > 0 && cand.stts_delta > 0) {
            cand.fps = (cand.timescale + cand.stts_delta / 2) / cand.stts_delta;
        } else if (cand.timescale > 0 && cand.duration_units > 0) {
            cand.fps = (uint32_t)((cand.sample_count * (uint64_t)cand.timescale) / cand.duration_units);
        }
        if (cand.fps < 1) cand.fps = 12;
        if (cand.fps > 60) cand.fps = 60;
        *out_track = cand;
        return 1;
    }
    mp4_track_free(&cand);
    return 0;
}

static int parse_mp4(const uint8_t *data, size_t len, Mp4Track *track) {
    memset(track, 0, sizeof(*track));
    if (len < 16) return 0;
    /* Check if ISO BMFF box structure exists */
    size_t pos = 0;
    int saw_ftyp = 0;
    while (pos + 8 <= len) {
        uint64_t sz = rd_be32(data + pos);
        const uint8_t *typ = data + pos + 4;
        size_t hdr = 8;
        if (sz == 1 && pos + 16 <= len) { sz = rd_be64(data + pos + 8); hdr = 16; }
        else if (sz == 0) sz = len - pos;
        if (sz < hdr || pos + sz > len) break;

        if (fourcc_eq(typ, "ftyp")) {
            saw_ftyp = 1;
        } else if (fourcc_eq(typ, "moov")) {
            const uint8_t *mb = data + pos + hdr;
            size_t ml = (size_t)(sz - hdr);
            size_t mp = 0;
            while (mp + 8 <= ml) {
                uint64_t msz = rd_be32(mb + mp);
                const uint8_t *mt = mb + mp + 4;
                size_t mhdr = 8;
                if (msz == 1 && mp + 16 <= ml) { msz = rd_be64(mb + mp + 8); mhdr = 16; }
                else if (msz == 0) msz = ml - mp;
                if (msz < mhdr || mp + msz > ml) break;
                if (fourcc_eq(mt, "trak")) {
                    if (parse_trak(mb + mp + mhdr, (size_t)(msz - mhdr), track)) {
                        return 1;
                    }
                }
                mp += (size_t)msz;
            }
        }
        pos += (size_t)sz;
    }
    return saw_ftyp ? 0 : 0;
}

static uint8_t *build_annexb_from_mp4(const uint8_t *file_data, size_t file_len, const Mp4Track *t, size_t *out_len) {
    size_t est = t->sps_pps_len + 64;
    for (uint32_t i = 0; i < t->sample_count; i++) {
        est += (size_t)t->sample_sizes[i] + 16;
    }
    uint8_t *buf = (uint8_t *)malloc(est + 64);
    if (!buf) return NULL;
    size_t pos = 0;

    if (t->sps_pps_annexb && t->sps_pps_len > 0) {
        memcpy(buf, t->sps_pps_annexb, t->sps_pps_len);
        pos += t->sps_pps_len;
    }

    uint32_t nal_ls = t->nal_len_size;
    if (nal_ls < 1 || nal_ls > 4) nal_ls = 4;

    uint32_t sample_idx = 0;
    for (uint32_t chunk_idx = 0; chunk_idx < t->chunk_count && sample_idx < t->sample_count; chunk_idx++) {
        uint32_t chunk_num_1 = chunk_idx + 1;
        uint32_t spc = 1;
        for (uint32_t e = 0; e < t->stsc_count; e++) {
            if (t->stsc[e].first_chunk <= chunk_num_1) {
                spc = t->stsc[e].samples_per_chunk;
            } else {
                break;
            }
        }
        uint64_t off = t->chunk_offsets[chunk_idx];
        for (uint32_t s = 0; s < spc && sample_idx < t->sample_count; s++) {
            uint32_t ssz = t->sample_sizes[sample_idx++];
            if (off + ssz > file_len) break;
            const uint8_t *sp = file_data + off;
            size_t sp_pos = 0;
            while (sp_pos + nal_ls <= ssz) {
                uint32_t nlen = 0;
                for (uint32_t k = 0; k < nal_ls; k++) {
                    nlen = (nlen << 8) | sp[sp_pos + k];
                }
                sp_pos += nal_ls;
                if (nlen == 0 || sp_pos + nlen > ssz) break;
                if (pos + 4 + nlen + 32 > est) {
                    est = (pos + 4 + nlen + 64) * 2;
                    buf = (uint8_t *)realloc(buf, est);
                    if (!buf) return NULL;
                }
                buf[pos++] = 0; buf[pos++] = 0; buf[pos++] = 0; buf[pos++] = 1;
                memcpy(buf + pos, sp + sp_pos, nlen);
                pos += nlen;
                sp_pos += nlen;
            }
            off += ssz;
        }
    }

    /* Safety trailing zero padding for bitstream reader */
    memset(buf + pos, 0, 16);
    *out_len = pos;
    return buf;
}

static uint8_t *read_entire_file(const char *path, size_t *out_len) {
    FILE *f = fopen(path, "rb");
    if (!f) return NULL;
    if (fseek(f, 0, SEEK_END) != 0) { fclose(f); return NULL; }
    long sz = ftell(f);
    if (sz <= 0 || sz > 16 * 1024 * 1024) { fclose(f); return NULL; }
    if (fseek(f, 0, SEEK_SET) != 0) { fclose(f); return NULL; }
    uint8_t *buf = (uint8_t *)malloc((size_t)sz + 32);
    if (!buf) { fclose(f); return NULL; }
    size_t got = fread(buf, 1, (size_t)sz, f);
    fclose(f);
    memset(buf + got, 0, 32);
    *out_len = got;
    return buf;
}

static void extract_scaled_rgb24(
    const u32 *rgba,
    uint32_t mb_w,
    uint32_t crop_x,
    uint32_t crop_y,
    uint32_t src_w,
    uint32_t src_h,
    uint32_t out_w,
    uint32_t out_h,
    uint8_t *dst_rgb
) {
    for (uint32_t dy = 0; dy < out_h; dy++) {
        uint32_t sy = crop_y + (dy * src_h) / out_h;
        const u32 *row = rgba + (size_t)sy * mb_w;
        uint8_t *drow = dst_rgb + (size_t)dy * out_w * 3;
        for (uint32_t dx = 0; dx < out_w; dx++) {
            uint32_t sx = crop_x + (dx * src_w) / out_w;
            u32 px = row[sx];
            drow[dx * 3 + 0] = (uint8_t)(px & 0xFF);
            drow[dx * 3 + 1] = (uint8_t)((px >> 8) & 0xFF);
            drow[dx * 3 + 2] = (uint8_t)((px >> 16) & 0xFF);
        }
    }
}

int main(int argc, char **argv) {
    if (argc < 2 || strcmp(argv[1], "--version") == 0 || strcmp(argv[1], "-v") == 0) {
        printf("WMOS H.264/MP4 Decoder (h264bsd ISO/IEC 14496-10 + ISO BMFF) v23.0.0\n");
        return 0;
    }

    if (strcmp(argv[1], "--info") == 0 && argc >= 3) {
        size_t flen = 0;
        uint8_t *fdata = read_entire_file(argv[2], &flen);
        if (!fdata) {
            fprintf(stderr, "h264dec: cannot read %s\n", argv[2]);
            return 1;
        }
        Mp4Track trk;
        if (parse_mp4(fdata, flen, &trk)) {
            uint32_t dur_ms = (trk.timescale > 0)
                ? (uint32_t)((trk.duration_units * 1000ULL) / trk.timescale)
                : (trk.sample_count * 1000U) / (trk.fps ? trk.fps : 12);
            printf("MP4_INFO codec=%s width=%u height=%u fps=%u samples=%u duration_ms=%u\n",
                   trk.codec[0] ? trk.codec : "unknown",
                   trk.width, trk.height, trk.fps, trk.sample_count, dur_ms);
            mp4_track_free(&trk);
        } else {
            printf("MP4_INFO codec=h264-raw width=0 height=0 fps=12 samples=0 duration_ms=0\n");
        }
        free(fdata);
        return 0;
    }

    if (strcmp(argv[1], "--decode") == 0 && argc >= 4) {
        const char *in_path = argv[2];
        const char *out_path = argv[3];
        uint32_t max_frames = 48;
        if (argc >= 5) {
            int req = atoi(argv[4]);
            if (req >= 1 && req <= MAX_FRAMES_HARD) max_frames = (uint32_t)req;
        }

        size_t flen = 0;
        uint8_t *fdata = read_entire_file(in_path, &flen);
        if (!fdata) {
            fprintf(stderr, "h264dec: cannot open %s\n", in_path);
            return 1;
        }

        Mp4Track trk;
        int is_mp4 = parse_mp4(fdata, flen, &trk);
        uint8_t *annexb = NULL;
        size_t annexb_len = 0;
        uint32_t fps = 12;
        uint32_t dur_ms = 0;
        char codec_name[8] = "avc1";

        if (is_mp4) {
            if (trk.codec[0]) {
                memcpy(codec_name, trk.codec, 5);
            }
            if (strcmp(trk.codec, "avc1") != 0 && strcmp(trk.codec, "avc3") != 0) {
                fprintf(stderr, "h264dec: unsupported mp4 video codec '%s' (requires avc1/H.264)\n", trk.codec);
                mp4_track_free(&trk);
                free(fdata);
                return 2;
            }
            fps = trk.fps ? trk.fps : 12;
            dur_ms = (trk.timescale > 0)
                ? (uint32_t)((trk.duration_units * 1000ULL) / trk.timescale)
                : (trk.sample_count * 1000U) / fps;
            annexb = build_annexb_from_mp4(fdata, flen, &trk, &annexb_len);
            mp4_track_free(&trk);
        } else {
            strcpy(codec_name, "h264");
            annexb = (uint8_t *)malloc(flen + 32);
            if (annexb) {
                memcpy(annexb, fdata, flen);
                memset(annexb + flen, 0, 32);
                annexb_len = flen;
            }
        }
        free(fdata);

        if (!annexb || annexb_len < 4) {
            fprintf(stderr, "h264dec: empty H.264 bitstream\n");
            free(annexb);
            return 3;
        }

        storage_t *dec = h264bsdAlloc();
        if (!dec || h264bsdInit(dec, 1) != HANTRO_OK) {
            fprintf(stderr, "h264dec: h264bsdInit failed\n");
            if (dec) h264bsdFree(dec);
            free(annexb);
            return 4;
        }

        uint32_t src_w = 0, src_h = 0, out_w = 0, out_h = 0;
        uint8_t *frames_buf = NULL;
        size_t frame_stride = 0;
        uint32_t decoded_count = 0;

        size_t pos = 0;
        u32 pic_id = 0;
        uint32_t stall_guard = 0;

        while (pos < annexb_len && decoded_count < max_frames) {
            u32 read_bytes = 0;
            u32 st = h264bsdDecode(dec, annexb + pos, (u32)(annexb_len - pos), pic_id, &read_bytes);

            if (st == H264BSD_PIC_RDY) {
                pic_id++;
                u32 out_id = 0, is_idr = 0, err_mbs = 0;
                u32 *rgba = NULL;
                while ((rgba = h264bsdNextOutputPictureRGBA(dec, &out_id, &is_idr, &err_mbs)) != NULL) {
                    if (decoded_count >= max_frames) break;
                    u32 mb_w = h264bsdPicWidth(dec) * 16;
                    u32 mb_h = h264bsdPicHeight(dec) * 16;
                    u32 cflag = 0, cx = 0, cw = mb_w, cy = 0, ch = mb_h;
                    h264bsdCroppingParams(dec, &cflag, &cx, &cw, &cy, &ch);
                    if (!cflag || cw == 0 || ch == 0 || cx + cw > mb_w || cy + ch > mb_h) {
                        cx = 0; cy = 0; cw = mb_w; ch = mb_h;
                    }
                    if (!frames_buf) {
                        src_w = cw; src_h = ch;
                        out_w = cw; out_h = ch;
                        if (out_w > MAX_OUT_W) {
                            out_h = (out_h * MAX_OUT_W) / out_w;
                            out_w = MAX_OUT_W;
                        }
                        if (out_h > MAX_OUT_H) {
                            out_w = (out_w * MAX_OUT_H) / out_h;
                            out_h = MAX_OUT_H;
                        }
                        if (out_w < 16) out_w = 16;
                        if (out_h < 16) out_h = 16;
                        frame_stride = (size_t)out_w * out_h * 3;
                        frames_buf = (uint8_t *)malloc(frame_stride * max_frames);
                        if (!frames_buf) break;
                    }
                    extract_scaled_rgb24(
                        rgba, mb_w, cx, cy, cw, ch, out_w, out_h,
                        frames_buf + (size_t)decoded_count * frame_stride
                    );
                    decoded_count++;
                }
            }

            if (read_bytes > 0) {
                pos += read_bytes;
                stall_guard = 0;
            } else if (st == H264BSD_HDRS_RDY) {
                stall_guard++;
                if (stall_guard > 8) pos++;
            } else {
                pos++;
                stall_guard = 0;
            }
        }

        /* Flush DPB for any trailing buffered frame */
        h264bsdFlushBuffer(dec);
        if (frames_buf && decoded_count < max_frames) {
            u32 out_id = 0, is_idr = 0, err_mbs = 0;
            u32 *rgba = NULL;
            while (decoded_count < max_frames &&
                   (rgba = h264bsdNextOutputPictureRGBA(dec, &out_id, &is_idr, &err_mbs)) != NULL) {
                u32 mb_w = h264bsdPicWidth(dec) * 16;
                u32 mb_h = h264bsdPicHeight(dec) * 16;
                u32 cflag = 0, cx = 0, cw = mb_w, cy = 0, ch = mb_h;
                h264bsdCroppingParams(dec, &cflag, &cx, &cw, &cy, &ch);
                if (!cflag || cw == 0 || ch == 0 || cx + cw > mb_w || cy + ch > mb_h) {
                    cx = 0; cy = 0; cw = mb_w; ch = mb_h;
                }
                extract_scaled_rgb24(
                    rgba, mb_w, cx, cy, cw, ch, out_w, out_h,
                    frames_buf + (size_t)decoded_count * frame_stride
                );
                decoded_count++;
            }
        }

        h264bsdShutdown(dec);
        h264bsdFree(dec);
        free(annexb);

        if (!frames_buf || decoded_count == 0) {
            fprintf(stderr, "h264dec: decoded 0 frames\n");
            free(frames_buf);
            return 5;
        }

        if (dur_ms == 0) {
            dur_ms = (decoded_count * 1000U) / (fps ? fps : 12);
        }

        FILE *of = fopen(out_path, "wb");
        if (!of) {
            fprintf(stderr, "h264dec: cannot write %s\n", out_path);
            free(frames_buf);
            return 6;
        }
        uint8_t hdr[16];
        hdr[0] = 'W'; hdr[1] = 'M'; hdr[2] = 'V'; hdr[3] = '1';
        wr_le16(hdr + 4, (uint16_t)out_w);
        wr_le16(hdr + 6, (uint16_t)out_h);
        wr_le16(hdr + 8, (uint16_t)fps);
        wr_le16(hdr + 10, (uint16_t)decoded_count);
        wr_le32(hdr + 12, dur_ms);
        fwrite(hdr, 1, 16, of);
        fwrite(frames_buf, 1, (size_t)decoded_count * frame_stride, of);
        fclose(of);
        free(frames_buf);

        printf("H264_OK codec=%s width=%u height=%u out_w=%u out_h=%u fps=%u frames=%u duration_ms=%u\n",
               codec_name, src_w, src_h, out_w, out_h, fps, decoded_count, dur_ms);
        return 0;
    }

    fprintf(stderr, "Usage: h264dec.elf [--version | --info <mp4> | --decode <mp4> <out.wmv1> [max_frames]]\n");
    return 1;
}
