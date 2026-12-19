/*
 * WMOS v24.0.0 Universal Ring-3 Multimedia Codec Plugin (wmos_ffdec.c)
 *
 * Cross-compiled as pure x86-64-v1 (SSE2-only, zero AVX/AVX2/BMI/SSE4) static
 * musl ELF64 linked against official FFmpeg (libavformat + libavcodec +
 * libswscale + libswresample) -> installed at /disk/lib/codecs/wmos_ffdec.elf.
 *
 * Unlocks universal playback of:
 *   Video : H.264 (Baseline/Main/High/CABAC/B-frames), H.265/HEVC, VP8, VP9,
 *           MPEG-4 Part 2 (Xvid/DivX), MPEG-1/2, FLV1, WMV, Theora, MJPEG
 *           in MP4, MKV, WebM, MOV, AVI, FLV, MPEG-TS, OGV, M4V, 3GP
 *   Audio : AAC, MP3, Opus, Vorbis, FLAC, ALAC, AC-3, PCM (in WAV/MP3/M4A/OGG/FLAC/MP4/MKV/WebM)
 *   Photo : WebP, Progressive JPEG (SOF2), PNG (all bit depths), BMP, GIF, TIFF
 *
 * Commands:
 *   wmos_ffdec.elf --version
 *   wmos_ffdec.elf --codecs
 *   wmos_ffdec.elf --probe <input>
 *   wmos_ffdec.elf --decode <input> <out.wmv2> [max_frames=24] [start_ms=0]
 */

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <ctype.h>

#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavutil/avutil.h>
#include <libavutil/imgutils.h>
#include <libavutil/channel_layout.h>
#include <libavutil/version.h>
#include <libswscale/swscale.h>
#include <libswresample/swresample.h>

#define MAX_VID_W 480
#define MAX_VID_H 270
#define MAX_PIC_W 960
#define MAX_PIC_H 540
#define MAX_FRAMES_CAP 32
#define MAX_AUDIO_PCM_BYTES (512 * 1024)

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

static int str_ends_ci(const char *s, const char *suf) {
    size_t sl = strlen(s), fl = strlen(suf);
    if (sl < fl) return 0;
    s += (sl - fl);
    for (size_t i = 0; i < fl; i++) {
        if (tolower((unsigned char)s[i]) != tolower((unsigned char)suf[i])) return 0;
    }
    return 1;
}

static int is_photo_extension(const char *path) {
    return str_ends_ci(path, ".webp") || str_ends_ci(path, ".jpg") ||
           str_ends_ci(path, ".jpeg") || str_ends_ci(path, ".png") ||
           str_ends_ci(path, ".bmp")  || str_ends_ci(path, ".tga") ||
           str_ends_ci(path, ".ppm")  || str_ends_ci(path, ".tif") ||
           str_ends_ci(path, ".tiff");
}

static void format_codec_label(const AVCodecParameters *par, int is_prog_hint, char out[16]) {
    memset(out, 0, 16);
    if (!par) {
        strncpy(out, "none", 15);
        return;
    }
    const char *base = avcodec_get_name(par->codec_id);
    if (!base) base = "unknown";

    if (par->codec_id == AV_CODEC_ID_H264) {
        int p = par->profile >= 0 ? (par->profile & 0xFF) : -1;
        const char *prof = avcodec_profile_name(par->codec_id, par->profile);
        if (p == 100 || p == 110 || p == 122 || p == 144 || p == 244 || (prof && strstr(prof, "High"))) {
            strncpy(out, "H.264 High", 15);
        } else if (p == 77 || p == 88 || (prof && strstr(prof, "Main"))) {
            strncpy(out, "H.264 Main", 15);
        } else if (p == 66 || (prof && strstr(prof, "Baseline"))) {
            strncpy(out, "H.264 Base", 15);
        } else {
            strncpy(out, "H.264/AVC", 15);
        }
    } else if (par->codec_id == AV_CODEC_ID_HEVC) {
        strncpy(out, "H.265/HEVC", 15);
    } else if (par->codec_id == AV_CODEC_ID_VP9) {
        strncpy(out, "VP9", 15);
    } else if (par->codec_id == AV_CODEC_ID_VP8) {
        strncpy(out, "VP8", 15);
    } else if (par->codec_id == AV_CODEC_ID_MPEG4) {
        strncpy(out, "MPEG-4", 15);
    } else if (par->codec_id == AV_CODEC_ID_MPEG2VIDEO) {
        strncpy(out, "MPEG-2", 15);
    } else if (par->codec_id == AV_CODEC_ID_MPEG1VIDEO) {
        strncpy(out, "MPEG-1", 15);
    } else if (par->codec_id == AV_CODEC_ID_FLV1) {
        strncpy(out, "FLV1", 15);
    } else if (par->codec_id == AV_CODEC_ID_MJPEG) {
        strncpy(out, is_prog_hint ? "JPEG-Prog" : "MJPEG", 15);
    } else if (par->codec_id == AV_CODEC_ID_WEBP) {
        strncpy(out, "WebP", 15);
    } else if (par->codec_id == AV_CODEC_ID_PNG) {
        strncpy(out, "PNG", 15);
    } else if (par->codec_id == AV_CODEC_ID_GIF) {
        strncpy(out, "GIF", 15);
    } else if (par->codec_id == AV_CODEC_ID_AAC) {
        strncpy(out, "AAC", 15);
    } else if (par->codec_id == AV_CODEC_ID_MP3) {
        strncpy(out, "MP3", 15);
    } else if (par->codec_id == AV_CODEC_ID_OPUS) {
        strncpy(out, "Opus", 15);
    } else if (par->codec_id == AV_CODEC_ID_VORBIS) {
        strncpy(out, "Vorbis", 15);
    } else if (par->codec_id == AV_CODEC_ID_FLAC) {
        strncpy(out, "FLAC", 15);
    } else if (par->codec_id == AV_CODEC_ID_AC3) {
        strncpy(out, "AC-3", 15);
    } else if (par->codec_id == AV_CODEC_ID_ALAC) {
        strncpy(out, "ALAC", 15);
    } else if (par->codec_id >= AV_CODEC_ID_FIRST_AUDIO && par->codec_id < AV_CODEC_ID_ADPCM_IMA_QT) {
        strncpy(out, "PCM", 15);
    } else {
        strncpy(out, base, 15);
    }
}

static void container_label(const AVFormatContext *fmt, const char *path, char out[16]) {
    memset(out, 0, 16);
    if (str_ends_ci(path, ".mp4") || str_ends_ci(path, ".m4v")) { strncpy(out, "MP4", 15); return; }
    if (str_ends_ci(path, ".mov"))  { strncpy(out, "MOV", 15); return; }
    if (str_ends_ci(path, ".m4a"))  { strncpy(out, "M4A", 15); return; }
    if (str_ends_ci(path, ".mkv"))  { strncpy(out, "MKV", 15); return; }
    if (str_ends_ci(path, ".webm")) { strncpy(out, "WebM", 15); return; }
    if (str_ends_ci(path, ".avi"))  { strncpy(out, "AVI", 15); return; }
    if (str_ends_ci(path, ".flv"))  { strncpy(out, "FLV", 15); return; }
    if (str_ends_ci(path, ".ts") || str_ends_ci(path, ".mts")) { strncpy(out, "MPEG-TS", 15); return; }
    if (str_ends_ci(path, ".mpg") || str_ends_ci(path, ".mpeg")) { strncpy(out, "MPEG", 15); return; }
    if (str_ends_ci(path, ".ogg") || str_ends_ci(path, ".ogv")) { strncpy(out, "OGG", 15); return; }
    if (str_ends_ci(path, ".mp3"))  { strncpy(out, "MP3", 15); return; }
    if (str_ends_ci(path, ".flac")) { strncpy(out, "FLAC", 15); return; }
    if (str_ends_ci(path, ".wav"))  { strncpy(out, "WAV", 15); return; }
    if (str_ends_ci(path, ".webp")) { strncpy(out, "WebP", 15); return; }
    if (str_ends_ci(path, ".jpg") || str_ends_ci(path, ".jpeg")) { strncpy(out, "JPEG", 15); return; }
    if (str_ends_ci(path, ".png"))  { strncpy(out, "PNG", 15); return; }
    if (fmt && fmt->iformat && fmt->iformat->name) {
        const char *n = fmt->iformat->name;
        const char *comma = strchr(n, ',');
        size_t len = comma ? (size_t)(comma - n) : strlen(n);
        if (len > 15) len = 15;
        memcpy(out, n, len);
    } else {
        strncpy(out, "MEDIA", 15);
    }
}

static uint32_t stream_fps(const AVStream *st) {
    AVRational r = st->avg_frame_rate;
    if (r.num <= 0 || r.den <= 0) r = st->r_frame_rate;
    if (r.num <= 0 || r.den <= 0) return 12;
    int64_t fps = (r.num + r.den / 2) / r.den;
    if (fps < 1) fps = 1;
    if (fps > 60) fps = 60;
    return (uint32_t)fps;
}

static void compute_scaled_dims(int sw, int sh, int max_w, int max_h, int *ow, int *oh) {
    if (sw <= 0) sw = 320;
    if (sh <= 0) sh = 180;
    int w = sw, h = sh;
    if (w > max_w || h > max_h) {
        if ((int64_t)w * max_h >= (int64_t)h * max_w) {
            w = max_w;
            h = (int)(((int64_t)sh * max_w) / sw);
        } else {
            h = max_h;
            w = (int)(((int64_t)sw * max_h) / sh);
        }
    }
    if (w < 2) w = 2;
    if (h < 2) h = 2;
    /* Keep even dimensions for crisp swscale chroma sampling */
    w &= ~1;
    h &= ~1;
    if (w < 2) w = 2;
    if (h < 2) h = 2;
    *ow = w;
    *oh = h;
}

static int cmd_probe(const char *path) {
    AVFormatContext *fmt = NULL;
    if (avformat_open_input(&fmt, path, NULL, NULL) < 0) {
        fprintf(stderr, "FFPROBE_ERR open_failed path=%s\n", path);
        return 1;
    }
    if (avformat_find_stream_info(fmt, NULL) < 0) {
        avformat_close_input(&fmt);
        fprintf(stderr, "FFPROBE_ERR stream_info_failed path=%s\n", path);
        return 1;
    }

    int vidx = av_find_best_stream(fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    int aidx = av_find_best_stream(fmt, AVMEDIA_TYPE_AUDIO, -1, -1, NULL, 0);
    if (vidx >= 0 && aidx >= 0 && (fmt->streams[vidx]->disposition & AV_DISPOSITION_ATTACHED_PIC)) {
        vidx = -1;
    }

    char cont[16], vc[16], ac[16];
    container_label(fmt, path, cont);

    int is_photo = is_photo_extension(path) && aidx < 0;
    int w = 0, h = 0;
    uint32_t fps = 0, frames = 0, dur_ms = 0;
    uint32_t sr = 0;
    uint16_t ch = 0;

    if (fmt->duration > 0 && fmt->duration != AV_NOPTS_VALUE) {
        dur_ms = (uint32_t)(fmt->duration / 1000);
    }

    if (vidx >= 0) {
        AVStream *vs = fmt->streams[vidx];
        w = vs->codecpar->width;
        h = vs->codecpar->height;
        format_codec_label(vs->codecpar, is_photo && vs->codecpar->codec_id == AV_CODEC_ID_MJPEG, vc);
        if (!is_photo && vs->nb_frames == 1 && aidx < 0 && dur_ms <= 50) {
            is_photo = 1;
        }
        if (is_photo) {
            fps = 0;
            frames = 1;
            dur_ms = 0;
        } else {
            fps = stream_fps(vs);
            frames = (vs->nb_frames > 0) ? (uint32_t)vs->nb_frames : ((dur_ms > 0) ? (dur_ms * fps / 1000) : 0);
            if (frames == 0) frames = 1;
        }
    } else {
        strncpy(vc, "none", 15);
        vc[15] = '\0';
    }

    if (aidx >= 0) {
        AVStream *as = fmt->streams[aidx];
        format_codec_label(as->codecpar, 0, ac);
        sr = (uint32_t)as->codecpar->sample_rate;
        ch = (uint16_t)as->codecpar->ch_layout.nb_channels;
        if (ch == 0) ch = 2;
    } else {
        strncpy(ac, "none", 15);
        ac[15] = '\0';
    }

    const char *kind = (vidx >= 0) ? (is_photo ? "photo" : "video") : ((aidx >= 0) ? "audio" : "unknown");
    /* Replace spaces with '_' in probe key-value fields */
    for (int i = 0; vc[i]; i++) if (vc[i] == ' ') vc[i] = '_';
    for (int i = 0; ac[i]; i++) if (ac[i] == ' ') ac[i] = '_';

    printf("FFPROBE_OK container=%s kind=%s vcodec=%s acodec=%s width=%d height=%d fps=%u frames=%u duration_ms=%u sr=%u ch=%u\n",
           cont, kind, vc, ac, w, h, fps, frames, dur_ms, sr, (unsigned)ch);

    avformat_close_input(&fmt);
    return 0;
}

typedef struct {
    uint8_t *data;
    size_t len;
    size_t cap;
} ByteBuf;

static int buf_append(ByteBuf *b, const uint8_t *src, size_t n, size_t hard_cap) {
    if (n == 0) return 0;
    if (b->len >= hard_cap) return 0;
    if (b->len + n > hard_cap) n = hard_cap - b->len;
    if (b->len + n > b->cap) {
        size_t ncap = b->cap ? b->cap * 2 : 65536;
        while (ncap < b->len + n) ncap *= 2;
        if (ncap > hard_cap) ncap = hard_cap;
        uint8_t *p = (uint8_t *)realloc(b->data, ncap);
        if (!p) return -1;
        b->data = p;
        b->cap = ncap;
    }
    memcpy(b->data + b->len, src, n);
    b->len += n;
    return 0;
}

static int push_video_frame(
    AVFrame *frame,
    struct SwsContext **sws_ptr,
    int out_w, int out_h,
    uint8_t *rgb_data[4], int rgb_linesize[4],
    ByteBuf *vid_buf,
    int *decoded_frames,
    int max_frames
) {
    if (*decoded_frames >= max_frames) return 0;
    if (frame->width <= 0 || frame->height <= 0) return 0;

    if (!*sws_ptr) {
        *sws_ptr = sws_getContext(
            frame->width, frame->height, (enum AVPixelFormat)frame->format,
            out_w, out_h, AV_PIX_FMT_RGB24,
            SWS_BILINEAR, NULL, NULL, NULL
        );
        if (!*sws_ptr) return -1;
    }
    sws_scale(*sws_ptr, (const uint8_t *const *)frame->data, frame->linesize,
              0, frame->height, rgb_data, rgb_linesize);

    size_t frame_bytes = (size_t)out_w * (size_t)out_h * 3;
    if (buf_append(vid_buf, rgb_data[0], frame_bytes, (size_t)max_frames * frame_bytes) < 0) {
        return -1;
    }
    (*decoded_frames)++;
    return 0;
}

static int push_audio_frame(
    AVFrame *frame,
    AVCodecContext *actx,
    SwrContext **swr_ptr,
    int out_sr, int out_ch,
    ByteBuf *aud_buf
) {
    if (aud_buf->len >= MAX_AUDIO_PCM_BYTES) return 0;
    if (frame->nb_samples <= 0) return 0;

    if (!*swr_ptr) {
        AVChannelLayout out_layout;
        AVChannelLayout in_layout;
        memset(&out_layout, 0, sizeof(out_layout));
        memset(&in_layout, 0, sizeof(in_layout));
        av_channel_layout_default(&out_layout, out_ch);
        if (actx->ch_layout.nb_channels > 0) {
            av_channel_layout_copy(&in_layout, &actx->ch_layout);
        } else {
            av_channel_layout_default(&in_layout, 2);
        }
        int ret = swr_alloc_set_opts2(
            swr_ptr,
            &out_layout, AV_SAMPLE_FMT_S16, out_sr,
            &in_layout, actx->sample_fmt, actx->sample_rate > 0 ? actx->sample_rate : out_sr,
            0, NULL
        );
        av_channel_layout_uninit(&out_layout);
        av_channel_layout_uninit(&in_layout);
        if (ret < 0 || !*swr_ptr || swr_init(*swr_ptr) < 0) {
            return -1;
        }
    }

    int max_out = (int)av_rescale_rnd(
        swr_get_delay(*swr_ptr, actx->sample_rate > 0 ? actx->sample_rate : out_sr) + frame->nb_samples,
        out_sr, actx->sample_rate > 0 ? actx->sample_rate : out_sr, AV_ROUND_UP
    );
    if (max_out <= 0) return 0;

    size_t tmp_bytes = (size_t)max_out * (size_t)out_ch * 2;
    uint8_t *tmp = (uint8_t *)malloc(tmp_bytes);
    if (!tmp) return -1;
    uint8_t *out_planes[1] = { tmp };
    int converted = swr_convert(*swr_ptr, out_planes, max_out,
                                (const uint8_t **)frame->extended_data, frame->nb_samples);
    if (converted > 0) {
        size_t got = (size_t)converted * (size_t)out_ch * 2;
        buf_append(aud_buf, tmp, got, MAX_AUDIO_PCM_BYTES);
    }
    free(tmp);
    return 0;
}

static int cmd_decode(const char *in_path, const char *out_path, int max_frames, uint32_t start_ms) {
    if (max_frames < 1) max_frames = 1;
    if (max_frames > MAX_FRAMES_CAP) max_frames = MAX_FRAMES_CAP;

    AVFormatContext *fmt = NULL;
    if (avformat_open_input(&fmt, in_path, NULL, NULL) < 0) {
        fprintf(stderr, "FFDEC_ERR open_failed path=%s\n", in_path);
        return 1;
    }
    if (avformat_find_stream_info(fmt, NULL) < 0) {
        avformat_close_input(&fmt);
        fprintf(stderr, "FFDEC_ERR stream_info_failed path=%s\n", in_path);
        return 1;
    }

    int vidx = av_find_best_stream(fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    int aidx = av_find_best_stream(fmt, AVMEDIA_TYPE_AUDIO, -1, -1, NULL, 0);
    if (vidx >= 0 && aidx >= 0 && (fmt->streams[vidx]->disposition & AV_DISPOSITION_ATTACHED_PIC)) {
        vidx = -1;
    }
    if (vidx < 0 && aidx < 0) {
        avformat_close_input(&fmt);
        fprintf(stderr, "FFDEC_ERR no_streams\n");
        return 1;
    }

    int is_photo = is_photo_extension(in_path) && aidx < 0;
    if (is_photo) max_frames = 1;

    AVCodecContext *vctx = NULL;
    AVCodecContext *actx = NULL;
    char vcodec_lbl[16], acodec_lbl[16];
    memset(vcodec_lbl, 0, sizeof(vcodec_lbl));
    memset(acodec_lbl, 0, sizeof(acodec_lbl));
    strncpy(vcodec_lbl, "none", 15);
    strncpy(acodec_lbl, "none", 15);

    int src_w = 0, src_h = 0, out_w = 0, out_h = 0;
    uint32_t fps = 12;
    uint32_t out_sr = 0;
    uint16_t out_ch = 0;

    if (vidx >= 0) {
        AVStream *vs = fmt->streams[vidx];
        const AVCodec *vc = avcodec_find_decoder(vs->codecpar->codec_id);
        if (vc) {
            vctx = avcodec_alloc_context3(vc);
            if (vctx) {
                avcodec_parameters_to_context(vctx, vs->codecpar);
                vctx->thread_count = 1;
                if (avcodec_open2(vctx, vc, NULL) < 0) {
                    avcodec_free_context(&vctx);
                } else {
                    src_w = vctx->width > 0 ? vctx->width : vs->codecpar->width;
                    src_h = vctx->height > 0 ? vctx->height : vs->codecpar->height;
                    fps = is_photo ? 0 : stream_fps(vs);
                    format_codec_label(vs->codecpar, is_photo && vs->codecpar->codec_id == AV_CODEC_ID_MJPEG, vcodec_lbl);
                    compute_scaled_dims(
                        src_w, src_h,
                        is_photo ? MAX_PIC_W : MAX_VID_W,
                        is_photo ? MAX_PIC_H : MAX_VID_H,
                        &out_w, &out_h
                    );
                }
            }
        }
    }

    if (aidx >= 0) {
        AVStream *as = fmt->streams[aidx];
        const AVCodec *ac = avcodec_find_decoder(as->codecpar->codec_id);
        if (ac) {
            actx = avcodec_alloc_context3(ac);
            if (actx) {
                avcodec_parameters_to_context(actx, as->codecpar);
                actx->thread_count = 1;
                if (avcodec_open2(actx, ac, NULL) < 0) {
                    avcodec_free_context(&actx);
                } else {
                    format_codec_label(as->codecpar, 0, acodec_lbl);
                    out_sr = (uint32_t)(actx->sample_rate > 0 ? actx->sample_rate : 44100);
                    if (out_sr < 8000) out_sr = 8000;
                    if (out_sr > 48000) out_sr = 48000;
                    out_ch = (actx->ch_layout.nb_channels == 1) ? 1 : 2;
                }
            }
        }
    }

    if (!vctx && !actx) {
        avformat_close_input(&fmt);
        fprintf(stderr, "FFDEC_ERR decoder_open_failed\n");
        return 1;
    }

    if (start_ms > 0 && !is_photo) {
        av_seek_frame(fmt, -1, (int64_t)start_ms * 1000, AVSEEK_FLAG_BACKWARD);
        if (vctx) avcodec_flush_buffers(vctx);
        if (actx) avcodec_flush_buffers(actx);
    }

    uint8_t *rgb_data[4] = { NULL, NULL, NULL, NULL };
    int rgb_linesize[4] = { 0, 0, 0, 0 };
    if (vctx) {
        if (av_image_alloc(rgb_data, rgb_linesize, out_w, out_h, AV_PIX_FMT_RGB24, 1) < 0) {
            if (vctx) avcodec_free_context(&vctx);
            if (actx) avcodec_free_context(&actx);
            avformat_close_input(&fmt);
            fprintf(stderr, "FFDEC_ERR oom_rgb\n");
            return 1;
        }
    }

    struct SwsContext *sws = NULL;
    SwrContext *swr = NULL;
    ByteBuf vid_buf = { NULL, 0, 0 };
    ByteBuf aud_buf = { NULL, 0, 0 };
    int decoded_frames = 0;

    AVPacket *pkt = av_packet_alloc();
    AVFrame *frame = av_frame_alloc();

    while (av_read_frame(fmt, pkt) >= 0) {
        if (vctx && pkt->stream_index == vidx && decoded_frames < max_frames) {
            if (avcodec_send_packet(vctx, pkt) >= 0) {
                while (decoded_frames < max_frames && avcodec_receive_frame(vctx, frame) == 0) {
                    if (start_ms > 0 && frame->best_effort_timestamp != AV_NOPTS_VALUE) {
                        AVStream *vs = fmt->streams[vidx];
                        int64_t den = vs->time_base.den > 0 ? vs->time_base.den : 1;
                        int64_t pts_ms = (frame->best_effort_timestamp * vs->time_base.num * 1000) / den;
                        if (pts_ms + 40 < (int64_t)start_ms) {
                            av_frame_unref(frame);
                            continue;
                        }
                    }
                    if (src_w == 0 || src_h == 0) {
                        src_w = frame->width;
                        src_h = frame->height;
                    }
                    push_video_frame(frame, &sws, out_w, out_h, rgb_data, rgb_linesize, &vid_buf, &decoded_frames, max_frames);
                    av_frame_unref(frame);
                }
            }
        } else if (actx && pkt->stream_index == aidx && aud_buf.len < MAX_AUDIO_PCM_BYTES) {
            if (avcodec_send_packet(actx, pkt) >= 0) {
                while (aud_buf.len < MAX_AUDIO_PCM_BYTES && avcodec_receive_frame(actx, frame) == 0) {
                    if (start_ms > 0 && frame->best_effort_timestamp != AV_NOPTS_VALUE) {
                        AVStream *as = fmt->streams[aidx];
                        int64_t den = as->time_base.den > 0 ? as->time_base.den : 1;
                        int64_t pts_ms = (frame->best_effort_timestamp * as->time_base.num * 1000) / den;
                        if (pts_ms + 40 < (int64_t)start_ms) {
                            av_frame_unref(frame);
                            continue;
                        }
                    }
                    push_audio_frame(frame, actx, &swr, (int)out_sr, (int)out_ch, &aud_buf);
                    av_frame_unref(frame);
                }
            }
        }
        av_packet_unref(pkt);

        int vid_done = (!vctx) || (decoded_frames >= max_frames);
        int aud_done = (!actx) || (aud_buf.len >= MAX_AUDIO_PCM_BYTES);
        if (vid_done && aud_done) break;
    }

    /* Flush decoders to collect delayed B-frames and single-frame photos */
    if (vctx && decoded_frames < max_frames) {
        avcodec_send_packet(vctx, NULL);
        while (decoded_frames < max_frames && avcodec_receive_frame(vctx, frame) == 0) {
            push_video_frame(frame, &sws, out_w, out_h, rgb_data, rgb_linesize, &vid_buf, &decoded_frames, max_frames);
            av_frame_unref(frame);
        }
    }
    if (actx && aud_buf.len < MAX_AUDIO_PCM_BYTES) {
        avcodec_send_packet(actx, NULL);
        while (aud_buf.len < MAX_AUDIO_PCM_BYTES && avcodec_receive_frame(actx, frame) == 0) {
            push_audio_frame(frame, actx, &swr, (int)out_sr, (int)out_ch, &aud_buf);
            av_frame_unref(frame);
        }
    }

    uint32_t dur_ms = 0;
    if (fmt->duration > 0 && fmt->duration != AV_NOPTS_VALUE) {
        dur_ms = (uint32_t)(fmt->duration / 1000);
    } else if (decoded_frames > 0 && fps > 0) {
        dur_ms = (uint32_t)((uint64_t)decoded_frames * 1000 / fps);
    } else if (aud_buf.len > 0 && out_sr > 0 && out_ch > 0) {
        dur_ms = (uint32_t)(((uint64_t)(aud_buf.len / (out_ch * 2)) * 1000) / out_sr);
    }

    uint16_t flags = 0;
    if (decoded_frames > 0) flags |= 1;
    if (aud_buf.len > 0) flags |= 2;
    if (is_photo || (decoded_frames == 1 && aud_buf.len == 0 && dur_ms <= 50)) flags |= 4;

    if (decoded_frames == 0 && aud_buf.len == 0) {
        fprintf(stderr, "FFDEC_ERR empty_output\n");
        if (rgb_data[0]) av_freep(&rgb_data[0]);
        if (sws) sws_freeContext(sws);
        if (swr) swr_free(&swr);
        av_frame_free(&frame);
        av_packet_free(&pkt);
        if (vctx) avcodec_free_context(&vctx);
        if (actx) avcodec_free_context(&actx);
        avformat_close_input(&fmt);
        free(vid_buf.data);
        free(aud_buf.data);
        return 1;
    }

    FILE *fout = fopen(out_path, "wb");
    if (!fout) {
        fprintf(stderr, "FFDEC_ERR output_open_failed path=%s\n", out_path);
        if (rgb_data[0]) av_freep(&rgb_data[0]);
        if (sws) sws_freeContext(sws);
        if (swr) swr_free(&swr);
        av_frame_free(&frame);
        av_packet_free(&pkt);
        if (vctx) avcodec_free_context(&vctx);
        if (actx) avcodec_free_context(&actx);
        avformat_close_input(&fmt);
        free(vid_buf.data);
        free(aud_buf.data);
        return 1;
    }

    uint8_t hdr[32];
    memset(hdr, 0, sizeof(hdr));
    memcpy(hdr, "WMV2", 4);
    wr_le16(hdr + 4, (uint16_t)out_w);
    wr_le16(hdr + 6, (uint16_t)out_h);
    wr_le16(hdr + 8, (uint16_t)fps);
    wr_le16(hdr + 10, (uint16_t)decoded_frames);
    wr_le32(hdr + 12, dur_ms);
    wr_le32(hdr + 16, (uint32_t)src_w);
    wr_le32(hdr + 20, (uint32_t)src_h);
    wr_le32(hdr + 24, out_sr);
    wr_le16(hdr + 28, out_ch);
    wr_le16(hdr + 30, flags);

    uint8_t aud_len_le[4];
    wr_le32(aud_len_le, (uint32_t)aud_buf.len);

    fwrite(hdr, 1, 32, fout);
    fwrite(vcodec_lbl, 1, 16, fout);
    fwrite(acodec_lbl, 1, 16, fout);
    fwrite(aud_len_le, 1, 4, fout);
    if (aud_buf.len > 0) fwrite(aud_buf.data, 1, aud_buf.len, fout);
    if (vid_buf.len > 0) fwrite(vid_buf.data, 1, vid_buf.len, fout);
    fclose(fout);

    printf("FFDEC_OK vcodec=%s acodec=%s src=%dx%d out=%dx%d fps=%u frames=%d audio_bytes=%zu sr=%u ch=%u dur_ms=%u flags=%u\n",
           vcodec_lbl, acodec_lbl, src_w, src_h, out_w, out_h, fps, decoded_frames,
           aud_buf.len, out_sr, (unsigned)out_ch, dur_ms, (unsigned)flags);

    if (rgb_data[0]) av_freep(&rgb_data[0]);
    if (sws) sws_freeContext(sws);
    if (swr) swr_free(&swr);
    av_frame_free(&frame);
    av_packet_free(&pkt);
    if (vctx) avcodec_free_context(&vctx);
    if (actx) avcodec_free_context(&actx);
    avformat_close_input(&fmt);
    free(vid_buf.data);
    free(aud_buf.data);
    return 0;
}

int main(int argc, char **argv) {
    av_log_set_level(AV_LOG_QUIET);

    if (argc < 2 || strcmp(argv[1], "--version") == 0) {
        printf("wmos-ffdec 24.0.0 (FFmpeg %s universal Ring-3 codec plugin)\n", av_version_info());
        return 0;
    }
    if (strcmp(argv[1], "--codecs") == 0) {
        printf("CONTAINERS: mp4 mov m4v m4a mkv webm avi flv ts mpg ogg mp3 flac wav webp jpg png bmp gif\n");
        printf("VIDEO: h264(Baseline/Main/High) hevc(h265) vp9 vp8 mpeg4 mpeg2 mpeg1 flv1 mjpeg gif webp png bmp\n");
        printf("AUDIO: aac mp3 opus vorbis flac alac ac3 pcm\n");
        return 0;
    }
    if (strcmp(argv[1], "--probe") == 0 && argc >= 3) {
        return cmd_probe(argv[2]);
    }
    if (strcmp(argv[1], "--decode") == 0 && argc >= 4) {
        int max_f = (argc >= 5) ? atoi(argv[4]) : 24;
        uint32_t start_ms = (argc >= 6) ? (uint32_t)strtoul(argv[5], NULL, 10) : 0;
        return cmd_decode(argv[2], argv[3], max_f, start_ms);
    }

    fprintf(stderr, "Usage: wmos_ffdec.elf [--version|--codecs|--probe <in>|--decode <in> <out.wmv2> [max_frames] [start_ms]]\n");
    return 2;
}
