/*
 * WMOS v25.0.0 Built-in Native Ring-3 MP3 Decoder (wmos_mp3dec.c)
 *
 * Cross-compiled as pure x86-64-v1 (SSE2-only) static musl ELF64 linked with
 * single-header public-domain `lieff/minimp3` -> `/disk/bin/mp3dec.elf`.
 *
 * Unlocks zero-plugin out-of-the-box playback of any standard MPEG-1/2/2.5
 * Layer III (MP3) CBR/VBR audio file with full-song PCM decoding.
 *
 * Usage:
 *   mp3dec --version
 *   mp3dec --info <input.mp3>
 *   mp3dec --decode <input.mp3> <out.wma1> [max_secs=90]
 */

#define MINIMP3_IMPLEMENTATION
#define MINIMP3_ONLY_MP3
#include "minimp3.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define MAX_MP3_FILE_BYTES (16 * 1024 * 1024)
#define MAX_PCM_BYTES      (12 * 1024 * 1024)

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

static uint8_t *read_entire_file(const char *path, size_t *out_len) {
    FILE *f = fopen(path, "rb");
    if (!f) return NULL;
    if (fseek(f, 0, SEEK_END) != 0) {
        fclose(f);
        return NULL;
    }
    long sz = ftell(f);
    if (sz <= 0 || sz > MAX_MP3_FILE_BYTES) {
        fclose(f);
        return NULL;
    }
    if (fseek(f, 0, SEEK_SET) != 0) {
        fclose(f);
        return NULL;
    }
    uint8_t *buf = (uint8_t *)malloc((size_t)sz);
    if (!buf) {
        fclose(f);
        return NULL;
    }
    size_t got = fread(buf, 1, (size_t)sz, f);
    fclose(f);
    if (got == 0) {
        free(buf);
        return NULL;
    }
    *out_len = got;
    return buf;
}

static size_t skip_id3v2(const uint8_t *buf, size_t len) {
    if (len >= 10 && buf[0] == 'I' && buf[1] == 'D' && buf[2] == '3') {
        size_t sz = ((size_t)(buf[6] & 0x7F) << 21)
                  | ((size_t)(buf[7] & 0x7F) << 14)
                  | ((size_t)(buf[8] & 0x7F) << 7)
                  | ((size_t)(buf[9] & 0x7F));
        size_t total = 10 + sz + ((buf[5] & 0x10) ? 10 : 0);
        if (total < len) return total;
    }
    return 0;
}

static int cmd_info(const char *in_path) {
    size_t len = 0;
    uint8_t *data = read_entire_file(in_path, &len);
    if (!data) {
        fprintf(stderr, "mp3dec: cannot open %s\n", in_path);
        return 1;
    }

    mp3dec_t dec;
    mp3dec_init(&dec);
    mp3dec_frame_info_t info;
    size_t off = skip_id3v2(data, len);
    int sample_rate = 0;
    int channels = 0;
    uint64_t kbps_sum = 0;
    uint32_t mpeg_frames = 0;
    uint64_t total_pcm_frames = 0;

    while (off < len) {
        memset(&info, 0, sizeof(info));
        int samples = mp3dec_decode_frame(&dec, data + off, (int)(len - off), NULL, &info);
        if (info.frame_bytes <= 0) break;
        off += (size_t)info.frame_bytes;
        if (samples > 0 && info.hz > 0 && info.channels > 0) {
            if (sample_rate == 0) {
                sample_rate = info.hz;
                channels = info.channels;
            }
            kbps_sum += (uint64_t)info.bitrate_kbps;
            mpeg_frames++;
            total_pcm_frames += (uint64_t)samples;
        }
    }

    free(data);
    if (sample_rate <= 0 || total_pcm_frames == 0) {
        fprintf(stderr, "mp3dec: no valid MP3 frames in %s\n", in_path);
        return 2;
    }

    uint32_t avg_kbps = mpeg_frames > 0 ? (uint32_t)(kbps_sum / mpeg_frames) : 128;
    uint32_t dur_ms = (uint32_t)((total_pcm_frames * 1000ULL) / (uint64_t)sample_rate);
    printf("MP3INFO_OK sr=%d ch=%d kbps=%u frames=%u samples=%llu dur_ms=%u\n",
           sample_rate, channels, avg_kbps, mpeg_frames,
           (unsigned long long)total_pcm_frames, dur_ms);
    return 0;
}

static int cmd_decode(const char *in_path, const char *out_path, int max_secs) {
    if (max_secs < 1) max_secs = 1;
    if (max_secs > 120) max_secs = 120;

    size_t len = 0;
    uint8_t *data = read_entire_file(in_path, &len);
    if (!data) {
        fprintf(stderr, "mp3dec: cannot open %s\n", in_path);
        return 1;
    }

    mp3dec_t dec;
    mp3dec_init(&dec);
    mp3dec_frame_info_t info;
    mp3d_sample_t frame_pcm[MINIMP3_MAX_SAMPLES_PER_FRAME];

    size_t cap = 262144;
    size_t used = 0;
    uint8_t *pcm_buf = (uint8_t *)malloc(cap);
    if (!pcm_buf) {
        free(data);
        return 2;
    }

    size_t off = skip_id3v2(data, len);
    int sample_rate = 0;
    int channels = 0;
    uint64_t kbps_sum = 0;
    uint32_t mpeg_frames = 0;
    uint64_t total_pcm_frames = 0;
    size_t max_bytes = MAX_PCM_BYTES;

    while (off < len) {
        memset(&info, 0, sizeof(info));
        int samples = mp3dec_decode_frame(&dec, data + off, (int)(len - off), frame_pcm, &info);
        if (info.frame_bytes <= 0) break;
        off += (size_t)info.frame_bytes;
        if (samples <= 0 || info.hz <= 0 || info.channels <= 0) continue;

        if (sample_rate == 0) {
            sample_rate = info.hz;
            channels = info.channels;
            size_t sec_cap = (size_t)sample_rate * (size_t)channels * 2U * (size_t)max_secs;
            if (sec_cap < max_bytes) max_bytes = sec_cap;
        }
        kbps_sum += (uint64_t)info.bitrate_kbps;
        mpeg_frames++;

        size_t chunk_bytes = (size_t)samples * (size_t)info.channels * sizeof(int16_t);
        if (used + chunk_bytes > max_bytes) {
            size_t rem = (max_bytes > used) ? (max_bytes - used) : 0;
            size_t align = (size_t)info.channels * sizeof(int16_t);
            rem = (rem / align) * align;
            if (rem > 0) {
                if (used + rem > cap) {
                    cap = used + rem;
                    uint8_t *nb = (uint8_t *)realloc(pcm_buf, cap);
                    if (!nb) break;
                    pcm_buf = nb;
                }
                memcpy(pcm_buf + used, frame_pcm, rem);
                used += rem;
                total_pcm_frames += rem / align;
            }
            break;
        }

        if (used + chunk_bytes > cap) {
            size_t ncap = cap * 2;
            while (ncap < used + chunk_bytes) ncap *= 2;
            if (ncap > max_bytes) ncap = max_bytes;
            uint8_t *nb = (uint8_t *)realloc(pcm_buf, ncap);
            if (!nb) break;
            pcm_buf = nb;
            cap = ncap;
        }
        memcpy(pcm_buf + used, frame_pcm, chunk_bytes);
        used += chunk_bytes;
        total_pcm_frames += (uint64_t)samples;
    }

    free(data);

    if (sample_rate <= 0 || used == 0) {
        free(pcm_buf);
        fprintf(stderr, "mp3dec: decoded 0 PCM bytes from %s\n", in_path);
        return 3;
    }

    uint32_t avg_kbps = mpeg_frames > 0 ? (uint32_t)(kbps_sum / mpeg_frames) : 128;
    uint32_t dur_ms = (uint32_t)((total_pcm_frames * 1000ULL) / (uint64_t)sample_rate);

    uint8_t hdr[24];
    memcpy(hdr, "WMA1", 4);
    wr_le32(hdr + 4, (uint32_t)sample_rate);
    wr_le16(hdr + 8, (uint16_t)channels);
    wr_le16(hdr + 10, (uint16_t)avg_kbps);
    wr_le32(hdr + 12, dur_ms);
    wr_le32(hdr + 16, (uint32_t)used);
    wr_le32(hdr + 20, mpeg_frames);

    FILE *out = fopen(out_path, "wb");
    if (!out) {
        free(pcm_buf);
        fprintf(stderr, "mp3dec: cannot create %s\n", out_path);
        return 4;
    }
    int ok = (fwrite(hdr, 1, sizeof(hdr), out) == sizeof(hdr))
          && (fwrite(pcm_buf, 1, used, out) == used);
    fclose(out);
    free(pcm_buf);
    if (!ok) {
        fprintf(stderr, "mp3dec: write failed for %s\n", out_path);
        return 5;
    }

    printf("MP3DEC_OK sr=%d ch=%d kbps=%u frames=%u dur_ms=%u pcm_bytes=%zu\n",
           sample_rate, channels, avg_kbps, mpeg_frames, dur_ms, used);
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        printf("WMOS MP3 Decoder v25.0.0 (minimp3 x86-64-v1)\n");
        return 0;
    }
    if (strcmp(argv[1], "--version") == 0) {
        printf("WMOS MP3 Decoder v25.0.0 (minimp3 x86-64-v1)\n");
        return 0;
    }
    if (strcmp(argv[1], "--info") == 0 && argc >= 3) {
        return cmd_info(argv[2]);
    }
    if (strcmp(argv[1], "--decode") == 0 && argc >= 4) {
        int max_secs = (argc >= 5) ? atoi(argv[4]) : 90;
        return cmd_decode(argv[2], argv[3], max_secs);
    }
    fprintf(stderr, "Usage: mp3dec --version | --info <in.mp3> | --decode <in.mp3> <out.wma1> [max_secs]\n");
    return 1;
}
