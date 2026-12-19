/*
 * WMOS Git-Compatible SHA-256 Content-Addressed VCS CLI (user/oss_vcs_git.c)
 *
 * Standalone ISO C99 pure-integer Git-format object store & VCS CLI supporting:
 *   - init [dir]
 *   - hash-object [-w] <file>
 *   - write-tree [dir]
 *   - commit-tree <tree-oid> [-p <parent-oid>] -m <message>
 *   - log [ref-or-oid]
 *   - diff <oid-or-ref-a> <oid-or-ref-b>
 *   - branch [name [start-oid]]
 *   - checkout <branch>
 *   - --selftest (default when invoked with no arguments)
 *
 * Stores real Git SHA-256 loose objects (repositoryformatversion = 1,
 * extensions.objectformat = sha256) wrapped in RFC 1950/1951 stored zlib blocks
 * with Adler-32 integrity checksums under .git/objects/<xx>/<62-hex>.
 *
 * Compiles cleanly with:
 *   - Host gcc -std=c99 -O2 -Wall -Wextra -Werror
 *   - Baseline x86-64-v1 musl-gcc -std=c99 -O2 -static -no-pie
 */

#ifndef _WIN32
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#endif

#include <dirent.h>
#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>

#ifdef _WIN32
#include <direct.h>
#else
#include <unistd.h>
#endif

#define VCS_SHA256_BYTES     32U
#define VCS_OID_HEX_LEN      64U
#define VCS_PATH_MAX         1024U
#define VCS_NAME_MAX         128U
#define VCS_MAX_TREE_ENTRIES 64U
#define VCS_MAX_FILE_BYTES   (256U * 1024U)
#define VCS_MAX_DIFF_LINES   128U
#define VCS_MAX_LOG_DEPTH    64U
#define VCS_MAX_BRANCHES     64U
#define VCS_COMMIT_TIMESTAMP "1700000000 +0000"

/* ============================================================================
 * Minimal Portable OS Directory & File Primitives
 * ============================================================================ */

static int vcs_mkdir(const char *path) {
#ifdef _WIN32
    return _mkdir(path);
#else
    return mkdir(path, 0755);
#endif
}

static int vcs_mkdir_ok(const char *path) {
    struct stat st;
    if (vcs_mkdir(path) == 0) {
        return 0;
    }
    if (errno == EEXIST && stat(path, &st) == 0 && S_ISDIR(st.st_mode)) {
        return 0;
    }
    return -1;
}

static int vcs_rmdir(const char *path) {
#ifdef _WIN32
    return _rmdir(path);
#else
    return rmdir(path);
#endif
}

static int vcs_unlink(const char *path) {
    return remove(path);
}

static int vcs_path_exists(const char *path) {
    struct stat st;
    return stat(path, &st) == 0;
}

static int vcs_is_dir(const char *path) {
    struct stat st;
    return (stat(path, &st) == 0) && S_ISDIR(st.st_mode);
}

static int vcs_is_reg(const char *path) {
    struct stat st;
    return (stat(path, &st) == 0) && S_ISREG(st.st_mode);
}

static int vcs_join2(char *dst, size_t cap, const char *a, const char *b) {
    int n;
    size_t alen = strlen(a);
    if (alen > 0 && a[alen - 1] == '/') {
        n = snprintf(dst, cap, "%s%s", a, b);
    } else {
        n = snprintf(dst, cap, "%s/%s", a, b);
    }
    return (n < 0 || (size_t)n >= cap) ? -1 : 0;
}

static int vcs_join3(char *dst, size_t cap, const char *a, const char *b, const char *c) {
    char tmp[VCS_PATH_MAX];
    if (vcs_join2(tmp, sizeof(tmp), a, b) != 0) {
        return -1;
    }
    return vcs_join2(dst, cap, tmp, c);
}

static int vcs_copy_str(char *dst, size_t cap, const char *src) {
    size_t len;
    if (cap == 0) {
        return -1;
    }
    len = strlen(src);
    if (len >= cap) {
        return -1;
    }
    memcpy(dst, src, len + 1U);
    return 0;
}

static int vcs_read_file(const char *path, uint8_t **out_buf, size_t *out_len) {
    FILE *fp;
    long sz;
    uint8_t *buf;
    size_t got;

    *out_buf = NULL;
    *out_len = 0;

    fp = fopen(path, "rb");
    if (!fp) {
        return -1;
    }
    if (fseek(fp, 0, SEEK_END) != 0) {
        fclose(fp);
        return -1;
    }
    sz = ftell(fp);
    if (sz < 0 || (size_t)sz > VCS_MAX_FILE_BYTES) {
        fclose(fp);
        return -1;
    }
    if (fseek(fp, 0, SEEK_SET) != 0) {
        fclose(fp);
        return -1;
    }
    buf = (uint8_t *)malloc((size_t)sz + 1U);
    if (!buf) {
        fclose(fp);
        return -1;
    }
    got = 0;
    if (sz > 0) {
        got = fread(buf, 1U, (size_t)sz, fp);
        if (got != (size_t)sz) {
            free(buf);
            fclose(fp);
            return -1;
        }
    }
    buf[got] = '\0';
    fclose(fp);
    *out_buf = buf;
    *out_len = got;
    return 0;
}

static int vcs_write_file(const char *path, const uint8_t *data, size_t len) {
    FILE *fp = fopen(path, "wb");
    if (!fp) {
        return -1;
    }
    if (len > 0 && fwrite(data, 1U, len, fp) != len) {
        fclose(fp);
        return -1;
    }
    if (fclose(fp) != 0) {
        return -1;
    }
    return 0;
}

static int vcs_rmtree(const char *path) {
    DIR *dir;
    struct dirent *ent;
    char child[VCS_PATH_MAX];

    if (!vcs_path_exists(path)) {
        return 0;
    }
    if (!vcs_is_dir(path)) {
        return vcs_unlink(path);
    }
    dir = opendir(path);
    if (!dir) {
        return -1;
    }
    while ((ent = readdir(dir)) != NULL) {
        if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0) {
            continue;
        }
        if (vcs_join2(child, sizeof(child), path, ent->d_name) != 0) {
            closedir(dir);
            return -1;
        }
        if (vcs_is_dir(child)) {
            if (vcs_rmtree(child) != 0) {
                closedir(dir);
                return -1;
            }
        } else {
            if (vcs_unlink(child) != 0) {
                closedir(dir);
                return -1;
            }
        }
    }
    closedir(dir);
    return vcs_rmdir(path);
}

/* ============================================================================
 * FIPS 180-4 SHA-256 (Pure Integer)
 * ============================================================================ */

typedef struct {
    uint32_t state[8];
    uint64_t bitlen;
    uint8_t  data[64];
    size_t   datalen;
} Sha256Ctx;

static const uint32_t SHA256_K[64] = {
    0x428a2f98U, 0x71374491U, 0xb5c0fbcfU, 0xe9b5dba5U,
    0x3956c25bU, 0x59f111f1U, 0x923f82a4U, 0xab1c5ed5U,
    0xd807aa98U, 0x12835b01U, 0x243185beU, 0x550c7dc3U,
    0x72be5d74U, 0x80deb1feU, 0x9bdc06a7U, 0xc19bf174U,
    0xe49b69c1U, 0xefbe4786U, 0x0fc19dc6U, 0x240ca1ccU,
    0x2de92c6fU, 0x4a7484aaU, 0x5cb0a9dcU, 0x76f988daU,
    0x983e5152U, 0xa831c66dU, 0xb00327c8U, 0xbf597fc7U,
    0xc6e00bf3U, 0xd5a79147U, 0x06ca6351U, 0x14292967U,
    0x27b70a85U, 0x2e1b2138U, 0x4d2c6dfcU, 0x53380d13U,
    0x650a7354U, 0x766a0abbU, 0x81c2c92eU, 0x92722c85U,
    0xa2bfe8a1U, 0xa81a664bU, 0xc24b8b70U, 0xc76c51a3U,
    0xd192e819U, 0xd6990624U, 0xf40e3585U, 0x106aa070U,
    0x19a4c116U, 0x1e376c08U, 0x2748774cU, 0x34b0bcb5U,
    0x391c0cb3U, 0x4ed8aa4aU, 0x5b9cca4fU, 0x682e6ff3U,
    0x748f82eeU, 0x78a5636fU, 0x84c87814U, 0x8cc70208U,
    0x90befffaU, 0xa4506cebU, 0xbef9a3f7U, 0xc67178f2U
};

static uint32_t rotr32(uint32_t x, uint32_t n) {
    return (x >> n) | (x << (32U - n));
}

static void sha256_transform(Sha256Ctx *ctx, const uint8_t block[64]) {
    uint32_t m[64];
    uint32_t a, b, c, d, e, f, g, h, t1, t2;
    size_t i;

    for (i = 0; i < 16; i++) {
        m[i] = ((uint32_t)block[i * 4U] << 24)
             | ((uint32_t)block[i * 4U + 1U] << 16)
             | ((uint32_t)block[i * 4U + 2U] << 8)
             | ((uint32_t)block[i * 4U + 3U]);
    }
    for (i = 16; i < 64; i++) {
        uint32_t s0 = rotr32(m[i - 15], 7U) ^ rotr32(m[i - 15], 18U) ^ (m[i - 15] >> 3U);
        uint32_t s1 = rotr32(m[i - 2], 17U) ^ rotr32(m[i - 2], 19U) ^ (m[i - 2] >> 10U);
        m[i] = m[i - 16] + s0 + m[i - 7] + s1;
    }

    a = ctx->state[0];
    b = ctx->state[1];
    c = ctx->state[2];
    d = ctx->state[3];
    e = ctx->state[4];
    f = ctx->state[5];
    g = ctx->state[6];
    h = ctx->state[7];

    for (i = 0; i < 64; i++) {
        uint32_t s1 = rotr32(e, 6U) ^ rotr32(e, 11U) ^ rotr32(e, 25U);
        uint32_t ch = (e & f) ^ ((~e) & g);
        uint32_t s0 = rotr32(a, 2U) ^ rotr32(a, 13U) ^ rotr32(a, 22U);
        uint32_t maj = (a & b) ^ (a & c) ^ (b & c);
        t1 = h + s1 + ch + SHA256_K[i] + m[i];
        t2 = s0 + maj;
        h = g;
        g = f;
        f = e;
        e = d + t1;
        d = c;
        c = b;
        b = a;
        a = t1 + t2;
    }

    ctx->state[0] += a;
    ctx->state[1] += b;
    ctx->state[2] += c;
    ctx->state[3] += d;
    ctx->state[4] += e;
    ctx->state[5] += f;
    ctx->state[6] += g;
    ctx->state[7] += h;
}

static void sha256_init(Sha256Ctx *ctx) {
    ctx->datalen = 0;
    ctx->bitlen = 0;
    ctx->state[0] = 0x6a09e667U;
    ctx->state[1] = 0xbb67ae85U;
    ctx->state[2] = 0x3c6ef372U;
    ctx->state[3] = 0xa54ff53aU;
    ctx->state[4] = 0x510e527fU;
    ctx->state[5] = 0x9b05688cU;
    ctx->state[6] = 0x1f83d9abU;
    ctx->state[7] = 0x5be0cd19U;
}

static void sha256_update(Sha256Ctx *ctx, const uint8_t *data, size_t len) {
    size_t i;
    for (i = 0; i < len; i++) {
        ctx->data[ctx->datalen++] = data[i];
        if (ctx->datalen == 64U) {
            sha256_transform(ctx, ctx->data);
            ctx->bitlen += 512U;
            ctx->datalen = 0;
        }
    }
}

static void sha256_final(Sha256Ctx *ctx, uint8_t out[VCS_SHA256_BYTES]) {
    size_t i = ctx->datalen;
    uint64_t total_bits = ctx->bitlen + (uint64_t)ctx->datalen * 8U;

    if (i < 56U) {
        ctx->data[i++] = 0x80U;
        while (i < 56U) {
            ctx->data[i++] = 0x00U;
        }
    } else {
        ctx->data[i++] = 0x80U;
        while (i < 64U) {
            ctx->data[i++] = 0x00U;
        }
        sha256_transform(ctx, ctx->data);
        memset(ctx->data, 0, 56U);
    }

    for (i = 0; i < 8U; i++) {
        ctx->data[63U - i] = (uint8_t)((total_bits >> (i * 8U)) & 0xFFU);
    }
    sha256_transform(ctx, ctx->data);

    for (i = 0; i < 8U; i++) {
        out[i * 4U]      = (uint8_t)((ctx->state[i] >> 24) & 0xFFU);
        out[i * 4U + 1U] = (uint8_t)((ctx->state[i] >> 16) & 0xFFU);
        out[i * 4U + 2U] = (uint8_t)((ctx->state[i] >> 8) & 0xFFU);
        out[i * 4U + 3U] = (uint8_t)(ctx->state[i] & 0xFFU);
    }
}

static void sha256_bytes(const uint8_t *data, size_t len, uint8_t out[VCS_SHA256_BYTES]) {
    Sha256Ctx ctx;
    sha256_init(&ctx);
    sha256_update(&ctx, data, len);
    sha256_final(&ctx, out);
}

static void oid_to_hex(const uint8_t raw[VCS_SHA256_BYTES], char hex[VCS_OID_HEX_LEN + 1U]) {
    static const char digits[] = "0123456789abcdef";
    size_t i;
    for (i = 0; i < VCS_SHA256_BYTES; i++) {
        hex[i * 2U]      = digits[(raw[i] >> 4) & 0x0FU];
        hex[i * 2U + 1U] = digits[raw[i] & 0x0FU];
    }
    hex[VCS_OID_HEX_LEN] = '\0';
}

static int hex_nibble(char c) {
    if (c >= '0' && c <= '9') {
        return c - '0';
    }
    if (c >= 'a' && c <= 'f') {
        return 10 + (c - 'a');
    }
    if (c >= 'A' && c <= 'F') {
        return 10 + (c - 'A');
    }
    return -1;
}

static int hex_to_oid(const char *hex, uint8_t raw[VCS_SHA256_BYTES]) {
    size_t i;
    if (!hex || strlen(hex) != VCS_OID_HEX_LEN) {
        return -1;
    }
    for (i = 0; i < VCS_SHA256_BYTES; i++) {
        int hi = hex_nibble(hex[i * 2U]);
        int lo = hex_nibble(hex[i * 2U + 1U]);
        if (hi < 0 || lo < 0) {
            return -1;
        }
        raw[i] = (uint8_t)((hi << 4) | lo);
    }
    return 0;
}

static int is_valid_oid_hex(const char *s) {
    uint8_t dummy[VCS_SHA256_BYTES];
    return hex_to_oid(s, dummy) == 0;
}

/* ============================================================================
 * RFC 1950 / RFC 1951 Stored Zlib Wrapper with Adler-32 Checksum
 * (100% readable by real Git while remaining pure zero-dependency ISO C99)
 * ============================================================================ */

static uint32_t adler32_calc(const uint8_t *data, size_t len) {
    uint32_t s1 = 1U;
    uint32_t s2 = 0U;
    size_t i;
    for (i = 0; i < len; i++) {
        s1 = (s1 + (uint32_t)data[i]) % 65521U;
        s2 = (s2 + s1) % 65521U;
    }
    return (s2 << 16) | s1;
}

static int zlib_wrap_stored(const uint8_t *in, size_t in_len, uint8_t **out, size_t *out_len) {
    size_t max_blocks = (in_len == 0) ? 1U : ((in_len + 65534U) / 65535U);
    size_t total = 2U + max_blocks * 5U + in_len + 4U;
    uint8_t *buf = (uint8_t *)malloc(total);
    size_t pos = 0;
    size_t off = 0;
    uint32_t adler;

    if (!buf) {
        return -1;
    }
    /* zlib header: CMF=0x78 (deflate, 32K window), FLG=0x01 (no dict, FCHECK ok) */
    buf[pos++] = 0x78U;
    buf[pos++] = 0x01U;

    do {
        size_t chunk = in_len - off;
        uint8_t bfinal;
        uint16_t len16;
        uint16_t nlen16;
        if (chunk > 65535U) {
            chunk = 65535U;
        }
        bfinal = (off + chunk >= in_len) ? 1U : 0U;
        len16 = (uint16_t)chunk;
        nlen16 = (uint16_t)(~len16);
        buf[pos++] = bfinal;
        buf[pos++] = (uint8_t)(len16 & 0xFFU);
        buf[pos++] = (uint8_t)((len16 >> 8) & 0xFFU);
        buf[pos++] = (uint8_t)(nlen16 & 0xFFU);
        buf[pos++] = (uint8_t)((nlen16 >> 8) & 0xFFU);
        if (chunk > 0) {
            memcpy(buf + pos, in + off, chunk);
            pos += chunk;
            off += chunk;
        }
    } while (off < in_len);

    adler = adler32_calc(in, in_len);
    buf[pos++] = (uint8_t)((adler >> 24) & 0xFFU);
    buf[pos++] = (uint8_t)((adler >> 16) & 0xFFU);
    buf[pos++] = (uint8_t)((adler >> 8) & 0xFFU);
    buf[pos++] = (uint8_t)(adler & 0xFFU);

    *out = buf;
    *out_len = pos;
    return 0;
}

static int zlib_unwrap_stored(const uint8_t *in, size_t in_len, uint8_t **out, size_t *out_len) {
    size_t pos = 2U;
    size_t cap = in_len + 1U;
    size_t out_pos = 0;
    uint8_t *buf;
    uint32_t expected_adler;
    uint32_t actual_adler;
    int bfinal = 0;

    if (in_len < 11U) {
        return -1;
    }
    if ((in[0] & 0x0FU) != 8U || ((((uint32_t)in[0] << 8) | in[1]) % 31U) != 0U) {
        return -1;
    }
    if ((in[1] & 0x20U) != 0U) {
        return -1;
    }
    buf = (uint8_t *)malloc(cap);
    if (!buf) {
        return -1;
    }
    while (!bfinal) {
        uint8_t hdr;
        uint16_t len16;
        uint16_t nlen16;
        if (pos + 5U > in_len - 4U) {
            free(buf);
            return -1;
        }
        hdr = in[pos++];
        bfinal = (hdr & 0x01U) != 0U;
        if (((hdr >> 1) & 0x03U) != 0U) {
            /* Only RFC 1951 stored blocks (BTYPE=00) are decoded here. */
            free(buf);
            return -1;
        }
        len16 = (uint16_t)((uint16_t)in[pos] | ((uint16_t)in[pos + 1U] << 8));
        nlen16 = (uint16_t)((uint16_t)in[pos + 2U] | ((uint16_t)in[pos + 3U] << 8));
        pos += 4U;
        if ((uint16_t)(~len16) != nlen16) {
            free(buf);
            return -1;
        }
        if (pos + (size_t)len16 > in_len - 4U || out_pos + (size_t)len16 >= cap) {
            free(buf);
            return -1;
        }
        if (len16 > 0) {
            memcpy(buf + out_pos, in + pos, (size_t)len16);
            pos += (size_t)len16;
            out_pos += (size_t)len16;
        }
    }
    if (pos + 4U != in_len) {
        free(buf);
        return -1;
    }
    expected_adler = ((uint32_t)in[pos] << 24)
                   | ((uint32_t)in[pos + 1U] << 16)
                   | ((uint32_t)in[pos + 2U] << 8)
                   | ((uint32_t)in[pos + 3U]);
    actual_adler = adler32_calc(buf, out_pos);
    if (expected_adler != actual_adler) {
        free(buf);
        return -1;
    }
    buf[out_pos] = '\0';
    *out = buf;
    *out_len = out_pos;
    return 0;
}

/* ============================================================================
 * Git SHA-256 Loose Object Store
 * ============================================================================ */

static int vcs_object_path(const char *repo, const char *oid_hex, char *out_dir, size_t dir_cap,
                           char *out_file, size_t file_cap) {
    char prefix[3];
    if (!is_valid_oid_hex(oid_hex)) {
        return -1;
    }
    prefix[0] = oid_hex[0];
    prefix[1] = oid_hex[1];
    prefix[2] = '\0';
    if (vcs_join3(out_dir, dir_cap, repo, ".git/objects", prefix) != 0) {
        return -1;
    }
    return vcs_join2(out_file, file_cap, out_dir, oid_hex + 2);
}

static int vcs_format_raw_object(const char *type, const uint8_t *payload, size_t payload_len,
                                 uint8_t **out_raw, size_t *out_raw_len,
                                 char out_oid[VCS_OID_HEX_LEN + 1U]) {
    char header[64];
    int hlen;
    size_t total;
    uint8_t *raw;
    uint8_t digest[VCS_SHA256_BYTES];

    hlen = snprintf(header, sizeof(header), "%s %lu", type, (unsigned long)payload_len);
    if (hlen < 0 || (size_t)hlen >= sizeof(header)) {
        return -1;
    }
    total = (size_t)hlen + 1U + payload_len;
    raw = (uint8_t *)malloc(total);
    if (!raw) {
        return -1;
    }
    memcpy(raw, header, (size_t)hlen);
    raw[hlen] = '\0';
    if (payload_len > 0) {
        memcpy(raw + (size_t)hlen + 1U, payload, payload_len);
    }
    sha256_bytes(raw, total, digest);
    oid_to_hex(digest, out_oid);
    *out_raw = raw;
    *out_raw_len = total;
    return 0;
}

static int vcs_write_object(const char *repo, const char *type, const uint8_t *payload,
                            size_t payload_len, int persist, char out_oid[VCS_OID_HEX_LEN + 1U]) {
    uint8_t *raw = NULL;
    size_t raw_len = 0;
    uint8_t *comp = NULL;
    size_t comp_len = 0;
    char obj_dir[VCS_PATH_MAX];
    char obj_file[VCS_PATH_MAX];

    if (vcs_format_raw_object(type, payload, payload_len, &raw, &raw_len, out_oid) != 0) {
        return -1;
    }
    if (!persist) {
        free(raw);
        return 0;
    }
    if (vcs_object_path(repo, out_oid, obj_dir, sizeof(obj_dir), obj_file, sizeof(obj_file)) != 0) {
        free(raw);
        return -1;
    }
    if (vcs_mkdir_ok(obj_dir) != 0) {
        free(raw);
        return -1;
    }
    if (zlib_wrap_stored(raw, raw_len, &comp, &comp_len) != 0) {
        free(raw);
        return -1;
    }
    free(raw);
    if (vcs_write_file(obj_file, comp, comp_len) != 0) {
        free(comp);
        return -1;
    }
    free(comp);
    return 0;
}

static int vcs_read_object(const char *repo, const char *oid_hex, char expected_type_out[16],
                           uint8_t **out_payload, size_t *out_payload_len) {
    char obj_dir[VCS_PATH_MAX];
    char obj_file[VCS_PATH_MAX];
    uint8_t *comp = NULL;
    size_t comp_len = 0;
    uint8_t *raw = NULL;
    size_t raw_len = 0;
    uint8_t digest[VCS_SHA256_BYTES];
    char verify_hex[VCS_OID_HEX_LEN + 1U];
    uint8_t *nul;
    size_t header_len;
    char header[64];
    char *sp;
    unsigned long parsed_len;
    char *endp = NULL;
    size_t payload_len;
    uint8_t *payload;

    *out_payload = NULL;
    *out_payload_len = 0;

    if (vcs_object_path(repo, oid_hex, obj_dir, sizeof(obj_dir), obj_file, sizeof(obj_file)) != 0) {
        return -1;
    }
    if (vcs_read_file(obj_file, &comp, &comp_len) != 0) {
        return -1;
    }
    if (zlib_unwrap_stored(comp, comp_len, &raw, &raw_len) != 0) {
        free(comp);
        return -1;
    }
    free(comp);

    /* Verify exact SHA-256 content-address integrity on every read. */
    sha256_bytes(raw, raw_len, digest);
    oid_to_hex(digest, verify_hex);
    if (strcmp(verify_hex, oid_hex) != 0) {
        free(raw);
        return -1;
    }

    nul = (uint8_t *)memchr(raw, '\0', raw_len);
    if (!nul) {
        free(raw);
        return -1;
    }
    header_len = (size_t)(nul - raw);
    if (header_len == 0 || header_len >= sizeof(header)) {
        free(raw);
        return -1;
    }
    memcpy(header, raw, header_len);
    header[header_len] = '\0';
    sp = strchr(header, ' ');
    if (!sp) {
        free(raw);
        return -1;
    }
    *sp = '\0';
    if (strlen(header) >= 16U) {
        free(raw);
        return -1;
    }
    parsed_len = strtoul(sp + 1, &endp, 10);
    if (!endp || *endp != '\0') {
        free(raw);
        return -1;
    }
    payload_len = raw_len - header_len - 1U;
    if ((unsigned long)payload_len != parsed_len) {
        free(raw);
        return -1;
    }
    payload = (uint8_t *)malloc(payload_len + 1U);
    if (!payload) {
        free(raw);
        return -1;
    }
    if (payload_len > 0) {
        memcpy(payload, nul + 1, payload_len);
    }
    payload[payload_len] = '\0';
    free(raw);
    vcs_copy_str(expected_type_out, 16U, header);
    *out_payload = payload;
    *out_payload_len = payload_len;
    return 0;
}

/* ============================================================================
 * Repository Metadata, Trees, Commits, Refs & Branches
 * ============================================================================ */

typedef struct {
    char    name[VCS_NAME_MAX];
    uint8_t oid[VCS_SHA256_BYTES];
    char    oid_hex[VCS_OID_HEX_LEN + 1U];
} TreeEntry;

typedef struct {
    TreeEntry entries[VCS_MAX_TREE_ENTRIES];
    size_t    count;
} VcsTree;

static int tree_entry_cmp(const void *a, const void *b) {
    const TreeEntry *ea = (const TreeEntry *)a;
    const TreeEntry *eb = (const TreeEntry *)b;
    return strcmp(ea->name, eb->name);
}

static int vcs_init(const char *repo) {
    char path[VCS_PATH_MAX];
    static const char head_content[] = "ref: refs/heads/main\n";
    static const char cfg_content[] =
        "[core]\n"
        "\trepositoryformatversion = 1\n"
        "\tfilemode = true\n"
        "\tbare = false\n"
        "[extensions]\n"
        "\tobjectformat = sha256\n";

    if (vcs_mkdir_ok(repo) != 0) return -1;
    if (vcs_join2(path, sizeof(path), repo, ".git") != 0 || vcs_mkdir_ok(path) != 0) return -1;
    if (vcs_join2(path, sizeof(path), repo, ".git/objects") != 0 || vcs_mkdir_ok(path) != 0) return -1;
    if (vcs_join2(path, sizeof(path), repo, ".git/refs") != 0 || vcs_mkdir_ok(path) != 0) return -1;
    if (vcs_join2(path, sizeof(path), repo, ".git/refs/heads") != 0 || vcs_mkdir_ok(path) != 0) return -1;
    if (vcs_join2(path, sizeof(path), repo, ".git/refs/tags") != 0 || vcs_mkdir_ok(path) != 0) return -1;

    if (vcs_join2(path, sizeof(path), repo, ".git/HEAD") != 0) return -1;
    if (vcs_write_file(path, (const uint8_t *)head_content, strlen(head_content)) != 0) return -1;

    if (vcs_join2(path, sizeof(path), repo, ".git/config") != 0) return -1;
    if (vcs_write_file(path, (const uint8_t *)cfg_content, strlen(cfg_content)) != 0) return -1;
    return 0;
}

static int vcs_hash_object_file(const char *repo, const char *file_path, int write_flag,
                                char out_oid[VCS_OID_HEX_LEN + 1U]) {
    uint8_t *data = NULL;
    size_t len = 0;
    int rc;
    if (vcs_read_file(file_path, &data, &len) != 0) {
        return -1;
    }
    rc = vcs_write_object(repo, "blob", data, len, write_flag, out_oid);
    free(data);
    return rc;
}

static int vcs_write_tree(const char *repo, const char *work_dir,
                          char out_tree_oid[VCS_OID_HEX_LEN + 1U]) {
    DIR *dir;
    struct dirent *ent;
    VcsTree *tree;
    size_t i;
    size_t total_len = 0;
    uint8_t *buf = NULL;
    size_t pos = 0;
    int rc = -1;

    tree = (VcsTree *)calloc(1U, sizeof(VcsTree));
    if (!tree) {
        return -1;
    }
    dir = opendir(work_dir);
    if (!dir) {
        free(tree);
        return -1;
    }
    while ((ent = readdir(dir)) != NULL) {
        char full[VCS_PATH_MAX];
        if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0
            || strcmp(ent->d_name, ".git") == 0) {
            continue;
        }
        if (vcs_join2(full, sizeof(full), work_dir, ent->d_name) != 0) {
            closedir(dir);
            free(tree);
            return -1;
        }
        if (!vcs_is_reg(full)) {
            continue;
        }
        if (tree->count >= VCS_MAX_TREE_ENTRIES || strlen(ent->d_name) >= VCS_NAME_MAX) {
            closedir(dir);
            free(tree);
            return -1;
        }
        {
            TreeEntry *te = &tree->entries[tree->count];
            if (vcs_copy_str(te->name, sizeof(te->name), ent->d_name) != 0
                || vcs_hash_object_file(repo, full, 1, te->oid_hex) != 0
                || hex_to_oid(te->oid_hex, te->oid) != 0) {
                closedir(dir);
                free(tree);
                return -1;
            }
            tree->count++;
        }
    }
    closedir(dir);

    if (tree->count > 1U) {
        qsort(tree->entries, tree->count, sizeof(TreeEntry), tree_entry_cmp);
    }
    for (i = 0; i < tree->count; i++) {
        /* "100644 <name>\0<32-byte raw sha256>" */
        total_len += 7U + strlen(tree->entries[i].name) + 1U + VCS_SHA256_BYTES;
    }
    buf = (uint8_t *)malloc(total_len + 1U);
    if (!buf) {
        free(tree);
        return -1;
    }
    for (i = 0; i < tree->count; i++) {
        size_t nlen = strlen(tree->entries[i].name);
        memcpy(buf + pos, "100644 ", 7U);
        pos += 7U;
        memcpy(buf + pos, tree->entries[i].name, nlen);
        pos += nlen;
        buf[pos++] = '\0';
        memcpy(buf + pos, tree->entries[i].oid, VCS_SHA256_BYTES);
        pos += VCS_SHA256_BYTES;
    }
    rc = vcs_write_object(repo, "tree", buf, pos, 1, out_tree_oid);
    free(buf);
    free(tree);
    return rc;
}

static int vcs_read_tree(const char *repo, const char *tree_oid, VcsTree *out_tree) {
    char obj_type[16];
    uint8_t *payload = NULL;
    size_t len = 0;
    size_t pos = 0;

    memset(out_tree, 0, sizeof(*out_tree));
    if (vcs_read_object(repo, tree_oid, obj_type, &payload, &len) != 0) {
        return -1;
    }
    if (strcmp(obj_type, "tree") != 0) {
        free(payload);
        return -1;
    }
    while (pos < len) {
        uint8_t *sp = (uint8_t *)memchr(payload + pos, ' ', len - pos);
        uint8_t *nul;
        size_t name_len;
        TreeEntry *te;
        if (!sp) {
            free(payload);
            return -1;
        }
        pos = (size_t)(sp - payload) + 1U;
        nul = (uint8_t *)memchr(payload + pos, '\0', len - pos);
        if (!nul) {
            free(payload);
            return -1;
        }
        name_len = (size_t)(nul - (payload + pos));
        if (name_len == 0 || name_len >= VCS_NAME_MAX || out_tree->count >= VCS_MAX_TREE_ENTRIES) {
            free(payload);
            return -1;
        }
        if ((size_t)(nul - payload) + 1U + VCS_SHA256_BYTES > len) {
            free(payload);
            return -1;
        }
        te = &out_tree->entries[out_tree->count++];
        memcpy(te->name, payload + pos, name_len);
        te->name[name_len] = '\0';
        pos = (size_t)(nul - payload) + 1U;
        memcpy(te->oid, payload + pos, VCS_SHA256_BYTES);
        oid_to_hex(te->oid, te->oid_hex);
        pos += VCS_SHA256_BYTES;
    }
    free(payload);
    return 0;
}

static int vcs_commit_tree(const char *repo, const char *tree_oid, const char *parent_oid,
                           const char *message, char out_commit_oid[VCS_OID_HEX_LEN + 1U]) {
    char obj_type[16];
    uint8_t *check_buf = NULL;
    size_t check_len = 0;
    char body[2048];
    int n;

    if (vcs_read_object(repo, tree_oid, obj_type, &check_buf, &check_len) != 0) {
        return -1;
    }
    free(check_buf);
    if (strcmp(obj_type, "tree") != 0) {
        return -1;
    }
    if (parent_oid && parent_oid[0] != '\0') {
        if (vcs_read_object(repo, parent_oid, obj_type, &check_buf, &check_len) != 0) {
            return -1;
        }
        free(check_buf);
        if (strcmp(obj_type, "commit") != 0) {
            return -1;
        }
        n = snprintf(body, sizeof(body),
                     "tree %s\nparent %s\nauthor WMOS <wmos@local> %s\n"
                     "committer WMOS <wmos@local> %s\n\n%s\n",
                     tree_oid, parent_oid, VCS_COMMIT_TIMESTAMP, VCS_COMMIT_TIMESTAMP, message);
    } else {
        n = snprintf(body, sizeof(body),
                     "tree %s\nauthor WMOS <wmos@local> %s\n"
                     "committer WMOS <wmos@local> %s\n\n%s\n",
                     tree_oid, VCS_COMMIT_TIMESTAMP, VCS_COMMIT_TIMESTAMP, message);
    }
    if (n < 0 || (size_t)n >= sizeof(body)) {
        return -1;
    }
    return vcs_write_object(repo, "commit", (const uint8_t *)body, (size_t)n, 1, out_commit_oid);
}

static int vcs_parse_commit(const char *repo, const char *commit_oid,
                            char out_tree[VCS_OID_HEX_LEN + 1U],
                            char out_parent[VCS_OID_HEX_LEN + 1U],
                            char out_msg[256]) {
    char obj_type[16];
    uint8_t *payload = NULL;
    size_t len = 0;
    const char *p;
    const char *body;

    out_tree[0] = '\0';
    out_parent[0] = '\0';
    out_msg[0] = '\0';

    if (vcs_read_object(repo, commit_oid, obj_type, &payload, &len) != 0) {
        return -1;
    }
    if (strcmp(obj_type, "commit") != 0) {
        free(payload);
        return -1;
    }
    p = (const char *)payload;
    body = strstr(p, "\n\n");
    if (body) {
        const char *mstart = body + 2;
        size_t mlen = strlen(mstart);
        while (mlen > 0 && (mstart[mlen - 1U] == '\n' || mstart[mlen - 1U] == '\r')) {
            mlen--;
        }
        if (mlen >= 256U) {
            mlen = 255U;
        }
        memcpy(out_msg, mstart, mlen);
        out_msg[mlen] = '\0';
    }
    while (*p != '\0' && (!body || p < body)) {
        const char *nl = strchr(p, '\n');
        size_t llen = nl ? (size_t)(nl - p) : strlen(p);
        if (llen == 5U + VCS_OID_HEX_LEN && strncmp(p, "tree ", 5U) == 0) {
            memcpy(out_tree, p + 5U, VCS_OID_HEX_LEN);
            out_tree[VCS_OID_HEX_LEN] = '\0';
        } else if (llen == 7U + VCS_OID_HEX_LEN && strncmp(p, "parent ", 7U) == 0) {
            memcpy(out_parent, p + 7U, VCS_OID_HEX_LEN);
            out_parent[VCS_OID_HEX_LEN] = '\0';
        }
        if (!nl) {
            break;
        }
        p = nl + 1;
    }
    free(payload);
    return is_valid_oid_hex(out_tree) ? 0 : -1;
}

static void trim_trailing_ws(char *s) {
    size_t n = strlen(s);
    while (n > 0 && (s[n - 1U] == '\n' || s[n - 1U] == '\r' || s[n - 1U] == ' ')) {
        s[--n] = '\0';
    }
}

static int vcs_read_head_branch(const char *repo, char out_branch[VCS_NAME_MAX]) {
    char head_path[VCS_PATH_MAX];
    uint8_t *buf = NULL;
    size_t len = 0;
    const char *prefix = "ref: refs/heads/";
    if (vcs_join2(head_path, sizeof(head_path), repo, ".git/HEAD") != 0) {
        return -1;
    }
    if (vcs_read_file(head_path, &buf, &len) != 0) {
        return -1;
    }
    trim_trailing_ws((char *)buf);
    if (strncmp((const char *)buf, prefix, strlen(prefix)) != 0) {
        free(buf);
        return -1;
    }
    if (vcs_copy_str(out_branch, VCS_NAME_MAX, (const char *)buf + strlen(prefix)) != 0) {
        free(buf);
        return -1;
    }
    free(buf);
    return 0;
}

static int vcs_write_head_branch(const char *repo, const char *branch) {
    char head_path[VCS_PATH_MAX];
    char line[256];
    int n = snprintf(line, sizeof(line), "ref: refs/heads/%s\n", branch);
    if (n < 0 || (size_t)n >= sizeof(line)) {
        return -1;
    }
    if (vcs_join2(head_path, sizeof(head_path), repo, ".git/HEAD") != 0) {
        return -1;
    }
    return vcs_write_file(head_path, (const uint8_t *)line, (size_t)n);
}

static int vcs_update_branch(const char *repo, const char *branch, const char *commit_oid) {
    char ref_path[VCS_PATH_MAX];
    char line[VCS_OID_HEX_LEN + 2U];
    if (!is_valid_oid_hex(commit_oid) || branch[0] == '\0' || strchr(branch, '/') != NULL) {
        return -1;
    }
    if (vcs_join3(ref_path, sizeof(ref_path), repo, ".git/refs/heads", branch) != 0) {
        return -1;
    }
    snprintf(line, sizeof(line), "%s\n", commit_oid);
    return vcs_write_file(ref_path, (const uint8_t *)line, strlen(line));
}

static int vcs_read_branch(const char *repo, const char *branch, char out_oid[VCS_OID_HEX_LEN + 1U]) {
    char ref_path[VCS_PATH_MAX];
    uint8_t *buf = NULL;
    size_t len = 0;
    if (vcs_join3(ref_path, sizeof(ref_path), repo, ".git/refs/heads", branch) != 0) {
        return -1;
    }
    if (vcs_read_file(ref_path, &buf, &len) != 0) {
        return -1;
    }
    trim_trailing_ws((char *)buf);
    if (!is_valid_oid_hex((const char *)buf)) {
        free(buf);
        return -1;
    }
    memcpy(out_oid, buf, VCS_OID_HEX_LEN + 1U);
    free(buf);
    return 0;
}

static int vcs_resolve_ref_or_oid(const char *repo, const char *spec,
                                  char out_oid[VCS_OID_HEX_LEN + 1U]) {
    char branch[VCS_NAME_MAX];
    if (!spec || strcmp(spec, "HEAD") == 0) {
        if (vcs_read_head_branch(repo, branch) != 0) {
            return -1;
        }
        return vcs_read_branch(repo, branch, out_oid);
    }
    if (is_valid_oid_hex(spec)) {
        memcpy(out_oid, spec, VCS_OID_HEX_LEN + 1U);
        return 0;
    }
    return vcs_read_branch(repo, spec, out_oid);
}

static int vcs_count_branches(const char *repo, size_t *out_count, int print_list) {
    char heads_dir[VCS_PATH_MAX];
    char cur_branch[VCS_NAME_MAX];
    DIR *dir;
    struct dirent *ent;
    size_t count = 0;

    cur_branch[0] = '\0';
    (void)vcs_read_head_branch(repo, cur_branch);

    if (vcs_join2(heads_dir, sizeof(heads_dir), repo, ".git/refs/heads") != 0) {
        return -1;
    }
    dir = opendir(heads_dir);
    if (!dir) {
        return -1;
    }
    while ((ent = readdir(dir)) != NULL) {
        if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0) {
            continue;
        }
        if (count >= VCS_MAX_BRANCHES) {
            break;
        }
        count++;
        if (print_list) {
            printf("%c %s\n", (strcmp(ent->d_name, cur_branch) == 0) ? '*' : ' ', ent->d_name);
        }
    }
    closedir(dir);
    if (out_count) {
        *out_count = count;
    }
    return 0;
}

static int vcs_log(const char *repo, const char *start_spec, size_t *out_count,
                   char out_chain[][VCS_OID_HEX_LEN + 1U], size_t max_chain, int print_out) {
    char cur[VCS_OID_HEX_LEN + 1U];
    size_t count = 0;

    if (vcs_resolve_ref_or_oid(repo, start_spec, cur) != 0) {
        return -1;
    }
    while (cur[0] != '\0' && count < VCS_MAX_LOG_DEPTH) {
        char tree_oid[VCS_OID_HEX_LEN + 1U];
        char parent_oid[VCS_OID_HEX_LEN + 1U];
        char msg[256];
        if (vcs_parse_commit(repo, cur, tree_oid, parent_oid, msg) != 0) {
            return -1;
        }
        if (out_chain && count < max_chain) {
            memcpy(out_chain[count], cur, VCS_OID_HEX_LEN + 1U);
        }
        if (print_out) {
            printf("commit %s\ntree   %s\n", cur, tree_oid);
            if (parent_oid[0] != '\0') {
                printf("parent %s\n", parent_oid);
            }
            printf("\n    %s\n\n", msg);
        }
        count++;
        if (parent_oid[0] == '\0') {
            break;
        }
        memcpy(cur, parent_oid, VCS_OID_HEX_LEN + 1U);
    }
    if (out_count) {
        *out_count = count;
    }
    return 0;
}

static const TreeEntry *tree_find(const VcsTree *t, const char *name) {
    size_t i;
    for (i = 0; i < t->count; i++) {
        if (strcmp(t->entries[i].name, name) == 0) {
            return &t->entries[i];
        }
    }
    return NULL;
}

static int vcs_checkout(const char *repo, const char *branch) {
    char target_commit[VCS_OID_HEX_LEN + 1U];
    char target_tree_oid[VCS_OID_HEX_LEN + 1U];
    char dummy_parent[VCS_OID_HEX_LEN + 1U];
    char dummy_msg[256];
    char cur_branch[VCS_NAME_MAX];
    VcsTree *cur_tree = NULL;
    VcsTree *target_tree = NULL;
    size_t i;
    int rc = -1;

    if (vcs_read_branch(repo, branch, target_commit) != 0) {
        return -1;
    }
    if (vcs_parse_commit(repo, target_commit, target_tree_oid, dummy_parent, dummy_msg) != 0) {
        return -1;
    }
    target_tree = (VcsTree *)calloc(1U, sizeof(VcsTree));
    cur_tree = (VcsTree *)calloc(1U, sizeof(VcsTree));
    if (!target_tree || !cur_tree) {
        free(target_tree);
        free(cur_tree);
        return -1;
    }
    if (vcs_read_tree(repo, target_tree_oid, target_tree) != 0) {
        goto done;
    }

    /* Remove tracked files belonging to the current branch that are absent in target_tree. */
    if (vcs_read_head_branch(repo, cur_branch) == 0) {
        char cur_commit[VCS_OID_HEX_LEN + 1U];
        char cur_tree_oid[VCS_OID_HEX_LEN + 1U];
        if (vcs_read_branch(repo, cur_branch, cur_commit) == 0
            && vcs_parse_commit(repo, cur_commit, cur_tree_oid, dummy_parent, dummy_msg) == 0
            && vcs_read_tree(repo, cur_tree_oid, cur_tree) == 0) {
            for (i = 0; i < cur_tree->count; i++) {
                if (!tree_find(target_tree, cur_tree->entries[i].name)) {
                    char rm_path[VCS_PATH_MAX];
                    if (vcs_join2(rm_path, sizeof(rm_path), repo, cur_tree->entries[i].name) == 0) {
                        (void)vcs_unlink(rm_path);
                    }
                }
            }
        }
    }

    /* Restore every blob in target_tree verbatim after verifying its SHA-256 object hash. */
    for (i = 0; i < target_tree->count; i++) {
        char obj_type[16];
        uint8_t *blob = NULL;
        size_t blob_len = 0;
        char dst_path[VCS_PATH_MAX];
        if (vcs_read_object(repo, target_tree->entries[i].oid_hex, obj_type, &blob, &blob_len) != 0
            || strcmp(obj_type, "blob") != 0) {
            free(blob);
            goto done;
        }
        if (vcs_join2(dst_path, sizeof(dst_path), repo, target_tree->entries[i].name) != 0
            || vcs_write_file(dst_path, blob, blob_len) != 0) {
            free(blob);
            goto done;
        }
        free(blob);
    }

    if (vcs_write_head_branch(repo, branch) != 0) {
        goto done;
    }
    rc = 0;

done:
    free(target_tree);
    free(cur_tree);
    return rc;
}

/* ============================================================================
 * Line-by-Line LCS Unified Diff Engine
 * ============================================================================ */

typedef struct {
    const char *ptr;
    size_t      len;
} LineSlice;

static size_t split_lines(const char *buf, size_t buf_len, LineSlice *out, size_t max_lines) {
    size_t count = 0;
    size_t start = 0;
    size_t i;
    if (buf_len == 0) {
        return 0;
    }
    for (i = 0; i < buf_len && count < max_lines; i++) {
        if (buf[i] == '\n') {
            out[count].ptr = buf + start;
            out[count].len = i - start;
            count++;
            start = i + 1U;
        }
    }
    if (start < buf_len && count < max_lines) {
        out[count].ptr = buf + start;
        out[count].len = buf_len - start;
        count++;
    }
    return count;
}

static int lines_equal(LineSlice a, LineSlice b) {
    return (a.len == b.len) && (a.len == 0 || memcmp(a.ptr, b.ptr, a.len) == 0);
}

static int diff_append_line(char *out, size_t out_cap, size_t *out_pos,
                            char prefix, LineSlice line) {
    if (!out || out_cap == 0) {
        return 0;
    }
    if (*out_pos + 2U + line.len >= out_cap) {
        return -1;
    }
    out[(*out_pos)++] = prefix;
    if (line.len > 0) {
        memcpy(out + *out_pos, line.ptr, line.len);
        *out_pos += line.len;
    }
    out[(*out_pos)++] = '\n';
    out[*out_pos] = '\0';
    return 0;
}

static int vcs_unified_diff_buffers(const char *name,
                                    const uint8_t *old_buf, size_t old_len,
                                    const uint8_t *new_buf, size_t new_len,
                                    char *diff_out, size_t diff_cap, size_t *diff_pos,
                                    int *out_added, int *out_removed) {
    LineSlice *a_lines;
    LineSlice *b_lines;
    size_t na, nb, stride;
    uint16_t *dp;
    size_t i, j;
    int added = 0;
    int removed = 0;
    char *ops;
    size_t *op_idx;
    size_t op_len = 0;
    size_t max_ops;

    if (old_len == new_len && (old_len == 0 || memcmp(old_buf, new_buf, old_len) == 0)) {
        *out_added = 0;
        *out_removed = 0;
        return 0;
    }

    a_lines = (LineSlice *)malloc(VCS_MAX_DIFF_LINES * sizeof(LineSlice));
    b_lines = (LineSlice *)malloc(VCS_MAX_DIFF_LINES * sizeof(LineSlice));
    if (!a_lines || !b_lines) {
        free(a_lines);
        free(b_lines);
        return -1;
    }
    na = split_lines((const char *)old_buf, old_len, a_lines, VCS_MAX_DIFF_LINES);
    nb = split_lines((const char *)new_buf, new_len, b_lines, VCS_MAX_DIFF_LINES);
    stride = nb + 1U;
    dp = (uint16_t *)calloc((na + 1U) * stride, sizeof(uint16_t));
    max_ops = na + nb + 1U;
    ops = (char *)malloc(max_ops);
    op_idx = (size_t *)malloc(max_ops * sizeof(size_t));
    if (!dp || !ops || !op_idx) {
        free(a_lines);
        free(b_lines);
        free(dp);
        free(ops);
        free(op_idx);
        return -1;
    }

    for (i = na; i > 0; i--) {
        for (j = nb; j > 0; j--) {
            if (lines_equal(a_lines[i - 1U], b_lines[j - 1U])) {
                dp[(i - 1U) * stride + (j - 1U)] = (uint16_t)(dp[i * stride + j] + 1U);
            } else {
                uint16_t down = dp[i * stride + (j - 1U)];
                uint16_t right = dp[(i - 1U) * stride + j];
                dp[(i - 1U) * stride + (j - 1U)] = (down >= right) ? down : right;
            }
        }
    }

    i = 0;
    j = 0;
    while (i < na && j < nb) {
        if (lines_equal(a_lines[i], b_lines[j])) {
            ops[op_len] = ' ';
            op_idx[op_len++] = i;
            i++;
            j++;
        } else if (dp[(i + 1U) * stride + j] >= dp[i * stride + (j + 1U)]) {
            ops[op_len] = '-';
            op_idx[op_len++] = i++;
            removed++;
        } else {
            ops[op_len] = '+';
            op_idx[op_len++] = j++;
            added++;
        }
    }
    while (i < na) {
        ops[op_len] = '-';
        op_idx[op_len++] = i++;
        removed++;
    }
    while (j < nb) {
        ops[op_len] = '+';
        op_idx[op_len++] = j++;
        added++;
    }

    if (diff_out && diff_cap > 0) {
        int n = snprintf(diff_out + *diff_pos, diff_cap - *diff_pos,
                         "--- a/%s\n+++ b/%s\n@@ -1,%lu +1,%lu @@\n",
                         name, name, (unsigned long)na, (unsigned long)nb);
        if (n > 0 && (size_t)n < diff_cap - *diff_pos) {
            *diff_pos += (size_t)n;
        }
        for (i = 0; i < op_len; i++) {
            LineSlice sl = (ops[i] == '+') ? b_lines[op_idx[i]] : a_lines[op_idx[i]];
            if (diff_append_line(diff_out, diff_cap, diff_pos, ops[i], sl) != 0) {
                break;
            }
        }
    }

    free(a_lines);
    free(b_lines);
    free(dp);
    free(ops);
    free(op_idx);
    *out_added = added;
    *out_removed = removed;
    return 0;
}

static int vcs_diff_specs(const char *repo, const char *spec_a, const char *spec_b,
                          char *diff_out, size_t diff_cap,
                          int *out_files_changed, int *out_added, int *out_removed) {
    char oid_a[VCS_OID_HEX_LEN + 1U];
    char oid_b[VCS_OID_HEX_LEN + 1U];
    char type_a[16];
    char type_b[16];
    uint8_t *buf_a = NULL;
    uint8_t *buf_b = NULL;
    size_t len_a = 0;
    size_t len_b = 0;
    size_t diff_pos = 0;
    int files_changed = 0;
    int total_added = 0;
    int total_removed = 0;

    if (diff_out && diff_cap > 0) {
        diff_out[0] = '\0';
    }
    if (vcs_resolve_ref_or_oid(repo, spec_a, oid_a) != 0
        || vcs_resolve_ref_or_oid(repo, spec_b, oid_b) != 0) {
        return -1;
    }
    if (vcs_read_object(repo, oid_a, type_a, &buf_a, &len_a) != 0
        || vcs_read_object(repo, oid_b, type_b, &buf_b, &len_b) != 0) {
        free(buf_a);
        free(buf_b);
        return -1;
    }

    if (strcmp(type_a, "blob") == 0 && strcmp(type_b, "blob") == 0) {
        int a = 0, r = 0;
        int rc = vcs_unified_diff_buffers("blob", buf_a, len_a, buf_b, len_b,
                                          diff_out, diff_cap, &diff_pos, &a, &r);
        free(buf_a);
        free(buf_b);
        if (rc != 0) return -1;
        if (a > 0 || r > 0) files_changed = 1;
        total_added = a;
        total_removed = r;
    } else if (strcmp(type_a, "commit") == 0 && strcmp(type_b, "commit") == 0) {
        char tree_oid_a[VCS_OID_HEX_LEN + 1U];
        char tree_oid_b[VCS_OID_HEX_LEN + 1U];
        char dummy_p[VCS_OID_HEX_LEN + 1U];
        char dummy_m[256];
        VcsTree *ta;
        VcsTree *tb;
        size_t i;

        free(buf_a);
        free(buf_b);
        if (vcs_parse_commit(repo, oid_a, tree_oid_a, dummy_p, dummy_m) != 0
            || vcs_parse_commit(repo, oid_b, tree_oid_b, dummy_p, dummy_m) != 0) {
            return -1;
        }
        ta = (VcsTree *)calloc(1U, sizeof(VcsTree));
        tb = (VcsTree *)calloc(1U, sizeof(VcsTree));
        if (!ta || !tb) {
            free(ta);
            free(tb);
            return -1;
        }
        if (vcs_read_tree(repo, tree_oid_a, ta) != 0 || vcs_read_tree(repo, tree_oid_b, tb) != 0) {
            free(ta);
            free(tb);
            return -1;
        }

        for (i = 0; i < ta->count; i++) {
            const TreeEntry *eb = tree_find(tb, ta->entries[i].name);
            if (!eb || strcmp(ta->entries[i].oid_hex, eb->oid_hex) != 0) {
                char bt1[16], bt2[16];
                uint8_t *old_b = NULL, *new_b = NULL;
                size_t old_l = 0, new_l = 0;
                int a = 0, r = 0;
                if (vcs_read_object(repo, ta->entries[i].oid_hex, bt1, &old_b, &old_l) != 0) {
                    free(ta);
                    free(tb);
                    return -1;
                }
                if (eb) {
                    if (vcs_read_object(repo, eb->oid_hex, bt2, &new_b, &new_l) != 0) {
                        free(old_b);
                        free(ta);
                        free(tb);
                        return -1;
                    }
                } else {
                    new_b = (uint8_t *)calloc(1U, 1U);
                    new_l = 0;
                }
                if (vcs_unified_diff_buffers(ta->entries[i].name, old_b, old_l, new_b, new_l,
                                             diff_out, diff_cap, &diff_pos, &a, &r) != 0) {
                    free(old_b);
                    free(new_b);
                    free(ta);
                    free(tb);
                    return -1;
                }
                free(old_b);
                free(new_b);
                files_changed++;
                total_added += a;
                total_removed += r;
            }
        }
        for (i = 0; i < tb->count; i++) {
            if (!tree_find(ta, tb->entries[i].name)) {
                char bt2[16];
                uint8_t *new_b = NULL;
                size_t new_l = 0;
                int a = 0, r = 0;
                static const uint8_t empty_b[1] = { 0 };
                if (vcs_read_object(repo, tb->entries[i].oid_hex, bt2, &new_b, &new_l) != 0) {
                    free(ta);
                    free(tb);
                    return -1;
                }
                if (vcs_unified_diff_buffers(tb->entries[i].name, empty_b, 0, new_b, new_l,
                                             diff_out, diff_cap, &diff_pos, &a, &r) != 0) {
                    free(new_b);
                    free(ta);
                    free(tb);
                    return -1;
                }
                free(new_b);
                files_changed++;
                total_added += a;
                total_removed += r;
            }
        }
        free(ta);
        free(tb);
    } else {
        free(buf_a);
        free(buf_b);
        return -1;
    }

    if (out_files_changed) *out_files_changed = files_changed;
    if (out_added) *out_added = total_added;
    if (out_removed) *out_removed = total_removed;
    return 0;
}

/* ============================================================================
 * End-to-End Self-Test
 * ============================================================================ */

static int vcs_choose_temp_repo(char out_repo[VCS_PATH_MAX]) {
    const char *env_tmp;
    if (vcs_is_dir("/tmp")) {
        if (vcs_copy_str(out_repo, VCS_PATH_MAX, "/tmp/wmos_git_test") == 0) {
            return 0;
        }
    }
    env_tmp = getenv("TMPDIR");
    if (env_tmp && env_tmp[0] != '\0' && vcs_is_dir(env_tmp)) {
        if (vcs_join2(out_repo, VCS_PATH_MAX, env_tmp, "wmos_git_test") == 0) {
            return 0;
        }
    }
#ifdef _WIN32
    env_tmp = getenv("TEMP");
    if (!env_tmp || env_tmp[0] == '\0') {
        env_tmp = getenv("TMP");
    }
    if (env_tmp && env_tmp[0] != '\0' && vcs_is_dir(env_tmp)) {
        if (vcs_join2(out_repo, VCS_PATH_MAX, env_tmp, "wmos_git_test") == 0) {
            return 0;
        }
    }
#endif
    return vcs_copy_str(out_repo, VCS_PATH_MAX, "./wmos_git_test");
}

static int vcs_expect_file_eq(const char *path, const char *expected) {
    uint8_t *buf = NULL;
    size_t len = 0;
    size_t elen = strlen(expected);
    int ok;
    if (vcs_read_file(path, &buf, &len) != 0) {
        return -1;
    }
    ok = (len == elen && memcmp(buf, expected, elen) == 0);
    free(buf);
    return ok ? 0 : -1;
}

static int vcs_selftest(void) {
    uint8_t digest[VCS_SHA256_BYTES];
    char hex[VCS_OID_HEX_LEN + 1U];
    char repo[VCS_PATH_MAX];
    char p_hello[VCS_PATH_MAX];
    char p_notes[VCS_PATH_MAX];
    char p_feat[VCS_PATH_MAX];
    char blob_oid[VCS_OID_HEX_LEN + 1U];
    char blob_oid_check[VCS_OID_HEX_LEN + 1U];
    char tree1[VCS_OID_HEX_LEN + 1U];
    char tree2[VCS_OID_HEX_LEN + 1U];
    char commit1[VCS_OID_HEX_LEN + 1U];
    char commit2[VCS_OID_HEX_LEN + 1U];
    char chain[8][VCS_OID_HEX_LEN + 1U];
    char *diff_buf = NULL;
    size_t log_count = 0;
    size_t branch_count = 0;
    int files_changed = 0;
    int added = 0;
    int removed = 0;
    int rc = 1;

    static const char hello_v1[] =
        "alpha line\n"
        "beta original\n"
        "gamma line\n";
    static const char hello_v2[] =
        "alpha line\n"
        "beta updated\n"
        "gamma line\n"
        "delta added\n";
    static const char notes_v1[] = "wmos sha256 object store\n";
    static const char feat_v1[] = "feature branch file\n";

    /* 1. Verify FIPS 180-4 SHA-256 against NIST test vectors. */
    sha256_bytes((const uint8_t *)"", 0U, digest);
    oid_to_hex(digest, hex);
    if (strcmp(hex, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855") != 0) {
        fprintf(stderr, "sha256 empty vector failed: %s\n", hex);
        return 1;
    }
    sha256_bytes((const uint8_t *)"abc", 3U, digest);
    oid_to_hex(digest, hex);
    if (strcmp(hex, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad") != 0) {
        fprintf(stderr, "sha256 abc vector failed: %s\n", hex);
        return 1;
    }

    /* 2. Verify Adler-32 tamper detection inside zlib stored-block wrapper. */
    {
        uint8_t *wrapped = NULL;
        size_t wrapped_len = 0;
        uint8_t *unwrapped = NULL;
        size_t unwrapped_len = 0;
        if (zlib_wrap_stored((const uint8_t *)"blob 3\0abc", 10U, &wrapped, &wrapped_len) != 0) {
            return 1;
        }
        wrapped[wrapped_len - 1U] ^= 0xFFU;
        if (zlib_unwrap_stored(wrapped, wrapped_len, &unwrapped, &unwrapped_len) == 0) {
            free(unwrapped);
            free(wrapped);
            fprintf(stderr, "zlib integrity check failed to reject corruption\n");
            return 1;
        }
        free(wrapped);
    }

    /* 3. Initialize isolated temp repo (/tmp/wmos_git_test with cwd fallback). */
    if (vcs_choose_temp_repo(repo) != 0) {
        return 1;
    }
    (void)vcs_rmtree(repo);
    if (vcs_init(repo) != 0) {
        fprintf(stderr, "vcs_init failed for %s\n", repo);
        goto cleanup;
    }
    if (vcs_join2(p_hello, sizeof(p_hello), repo, "hello.txt") != 0
        || vcs_join2(p_notes, sizeof(p_notes), repo, "notes.txt") != 0
        || vcs_join2(p_feat, sizeof(p_feat), repo, "feature.txt") != 0) {
        goto cleanup;
    }

    /* 4. Commit 1 on main branch + hash-object verification. */
    if (vcs_write_file(p_hello, (const uint8_t *)hello_v1, strlen(hello_v1)) != 0
        || vcs_write_file(p_notes, (const uint8_t *)notes_v1, strlen(notes_v1)) != 0) {
        goto cleanup;
    }
    if (vcs_hash_object_file(repo, p_hello, 0, blob_oid) != 0) {
        fprintf(stderr, "hash-object(0) failed repo=%s path=%s errno=%d\n", repo, p_hello, errno);
        goto cleanup;
    }
    if (vcs_hash_object_file(repo, p_hello, 1, blob_oid_check) != 0) {
        fprintf(stderr, "hash-object(1) failed repo=%s path=%s oid=%s errno=%d\n", repo, p_hello, blob_oid, errno);
        goto cleanup;
    }
    if (strcmp(blob_oid, blob_oid_check) != 0) {
        fprintf(stderr, "hash-object mismatch %s != %s\n", blob_oid, blob_oid_check);
        goto cleanup;
    }
    if (vcs_write_tree(repo, repo, tree1) != 0
        || vcs_commit_tree(repo, tree1, NULL, "initial commit", commit1) != 0
        || vcs_update_branch(repo, "main", commit1) != 0) {
        fprintf(stderr, "commit 1 failed\n");
        goto cleanup;
    }

    /* 5. Create feature branch, switch, mutate files, commit 2 chained to commit 1. */
    if (vcs_update_branch(repo, "feature", commit1) != 0
        || vcs_checkout(repo, "feature") != 0) {
        fprintf(stderr, "branch/checkout feature failed\n");
        goto cleanup;
    }
    if (vcs_write_file(p_hello, (const uint8_t *)hello_v2, strlen(hello_v2)) != 0
        || vcs_write_file(p_feat, (const uint8_t *)feat_v1, strlen(feat_v1)) != 0) {
        goto cleanup;
    }
    if (vcs_write_tree(repo, repo, tree2) != 0
        || vcs_commit_tree(repo, tree2, commit1, "feature update", commit2) != 0
        || vcs_update_branch(repo, "feature", commit2) != 0) {
        fprintf(stderr, "commit 2 failed\n");
        goto cleanup;
    }

    /* 6. Verify 2-commit parent chain integrity. */
    if (vcs_log(repo, "feature", &log_count, chain, 8U, 0) != 0
        || log_count != 2U
        || strcmp(chain[0], commit2) != 0
        || strcmp(chain[1], commit1) != 0) {
        fprintf(stderr, "log parent chain mismatch count=%lu\n", (unsigned long)log_count);
        goto cleanup;
    }

    /* 7. Verify line-by-line unified diff between commit1 and commit2. */
    diff_buf = (char *)malloc(8192U);
    if (!diff_buf) {
        goto cleanup;
    }
    if (vcs_diff_specs(repo, commit1, commit2, diff_buf, 8192U,
                       &files_changed, &added, &removed) != 0
        || files_changed != 2
        || added != 3
        || removed != 1
        || !strstr(diff_buf, "--- a/hello.txt\n+++ b/hello.txt\n")
        || !strstr(diff_buf, "-beta original\n")
        || !strstr(diff_buf, "+beta updated\n")
        || !strstr(diff_buf, "+delta added\n")
        || !strstr(diff_buf, "--- a/feature.txt\n+++ b/feature.txt\n")
        || !strstr(diff_buf, "+feature branch file\n")) {
        fprintf(stderr, "unified diff verification failed files=%d +%d -%d\n%s\n",
                files_changed, added, removed, diff_buf);
        goto cleanup;
    }

    /* 8. Verify branch checkout restores exact file contents and cleans removed files. */
    if (vcs_checkout(repo, "main") != 0
        || vcs_expect_file_eq(p_hello, hello_v1) != 0
        || vcs_expect_file_eq(p_notes, notes_v1) != 0
        || vcs_path_exists(p_feat)) {
        fprintf(stderr, "checkout main content restore failed\n");
        goto cleanup;
    }
    if (vcs_checkout(repo, "feature") != 0
        || vcs_expect_file_eq(p_hello, hello_v2) != 0
        || vcs_expect_file_eq(p_notes, notes_v1) != 0
        || vcs_expect_file_eq(p_feat, feat_v1) != 0) {
        fprintf(stderr, "checkout feature content restore failed\n");
        goto cleanup;
    }

    /* 9. Verify branch count == 2. */
    if (vcs_count_branches(repo, &branch_count, 0) != 0 || branch_count != 2U) {
        fprintf(stderr, "branch count mismatch: %lu\n", (unsigned long)branch_count);
        goto cleanup;
    }

    rc = 0;

cleanup:
    free(diff_buf);
    if (vcs_rmtree(repo) != 0) {
        fprintf(stderr, "warning: failed to remove temp repo %s\n", repo);
        rc = 1;
    }
    if (rc == 0) {
        printf("WMOS_GIT_VCS_PASS commits=%lu branches=%lu diff=ok\n",
               (unsigned long)log_count, (unsigned long)branch_count);
    }
    return rc;
}

/* ============================================================================
 * CLI Dispatcher
 * ============================================================================ */

int main(int argc, char **argv) {
    const char *cmd;
    const char *repo = ".";

    if (argc <= 1 || strcmp(argv[1], "--selftest") == 0) {
        return vcs_selftest();
    }

    cmd = argv[1];
    if (strcmp(cmd, "init") == 0) {
        const char *dir = (argc >= 3) ? argv[2] : ".";
        if (vcs_init(dir) != 0) {
            fprintf(stderr, "error: init failed\n");
            return 1;
        }
        printf("Initialized empty WMOS SHA-256 Git repository in %s/.git/\n", dir);
        return 0;
    }

    if (strcmp(cmd, "hash-object") == 0) {
        int write_flag = 0;
        const char *file = NULL;
        char oid[VCS_OID_HEX_LEN + 1U];
        int i;
        for (i = 2; i < argc; i++) {
            if (strcmp(argv[i], "-w") == 0) {
                write_flag = 1;
            } else {
                file = argv[i];
            }
        }
        if (!file || vcs_hash_object_file(repo, file, write_flag, oid) != 0) {
            fprintf(stderr, "error: hash-object [-w] <file>\n");
            return 1;
        }
        printf("%s\n", oid);
        return 0;
    }

    if (strcmp(cmd, "write-tree") == 0) {
        const char *dir = (argc >= 3) ? argv[2] : ".";
        char oid[VCS_OID_HEX_LEN + 1U];
        if (vcs_write_tree(repo, dir, oid) != 0) {
            fprintf(stderr, "error: write-tree failed\n");
            return 1;
        }
        printf("%s\n", oid);
        return 0;
    }

    if (strcmp(cmd, "commit-tree") == 0) {
        const char *tree_oid = NULL;
        const char *parent_oid = NULL;
        const char *msg = NULL;
        char oid[VCS_OID_HEX_LEN + 1U];
        int i;
        if (argc < 3) {
            fprintf(stderr, "error: commit-tree <tree-oid> [-p <parent-oid>] -m <msg>\n");
            return 1;
        }
        tree_oid = argv[2];
        for (i = 3; i < argc; i++) {
            if (strcmp(argv[i], "-p") == 0 && i + 1 < argc) {
                parent_oid = argv[++i];
            } else if (strcmp(argv[i], "-m") == 0 && i + 1 < argc) {
                msg = argv[++i];
            }
        }
        if (!msg || vcs_commit_tree(repo, tree_oid, parent_oid, msg, oid) != 0) {
            fprintf(stderr, "error: commit-tree failed\n");
            return 1;
        }
        printf("%s\n", oid);
        return 0;
    }

    if (strcmp(cmd, "log") == 0) {
        const char *spec = (argc >= 3) ? argv[2] : "HEAD";
        if (vcs_log(repo, spec, NULL, NULL, 0U, 1) != 0) {
            fprintf(stderr, "error: log failed\n");
            return 1;
        }
        return 0;
    }

    if (strcmp(cmd, "diff") == 0) {
        char *buf;
        int rc;
        if (argc < 4) {
            fprintf(stderr, "error: diff <oid-or-ref-a> <oid-or-ref-b>\n");
            return 1;
        }
        buf = (char *)malloc(16384U);
        if (!buf) {
            return 1;
        }
        rc = vcs_diff_specs(repo, argv[2], argv[3], buf, 16384U, NULL, NULL, NULL);
        if (rc == 0) {
            fputs(buf, stdout);
        } else {
            fprintf(stderr, "error: diff failed\n");
        }
        free(buf);
        return (rc == 0) ? 0 : 1;
    }

    if (strcmp(cmd, "branch") == 0) {
        if (argc == 2) {
            if (vcs_count_branches(repo, NULL, 1) != 0) {
                fprintf(stderr, "error: branch list failed\n");
                return 1;
            }
            return 0;
        }
        {
            char target[VCS_OID_HEX_LEN + 1U];
            const char *start = (argc >= 4) ? argv[3] : "HEAD";
            if (vcs_resolve_ref_or_oid(repo, start, target) != 0
                || vcs_update_branch(repo, argv[2], target) != 0) {
                fprintf(stderr, "error: branch create failed\n");
                return 1;
            }
            return 0;
        }
    }

    if (strcmp(cmd, "checkout") == 0) {
        if (argc < 3 || vcs_checkout(repo, argv[2]) != 0) {
            fprintf(stderr, "error: checkout <branch> failed\n");
            return 1;
        }
        return 0;
    }

    fprintf(stderr, "error: unknown command '%s'\n", cmd);
    return 1;
}
