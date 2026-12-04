/*
 * tav: the narrow C layer between tvos-player and FFmpeg / alsa-lib.
 *
 * Rust only sees the functions in tav.h: plain integers, pointers and
 * buffers, no FFmpeg struct layouts. That keeps the player independent of
 * FFmpeg's ABI (the image has 6.1, desktops have newer) and of bindgen.
 *
 * What lives here is mechanics only: demux, decode (VA-API when the GPU
 * has it, software otherwise), scale to the screen, convert audio, ALSA
 * writes. Every decision (which stream, which device, when a frame is
 * shown, A/V sync) is made in Rust.
 */
#include "tav.h"
#include "tonemap.h"

#include <alsa/asoundlib.h>
#include <ass/ass.h>
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/channel_layout.h>
#include <libavutil/hwcontext.h>
#include <unistd.h>
#ifdef TAV_VAAPI
#include <libavutil/hwcontext_vaapi.h>
#include <va/va.h>
#include <va/va_drmcommon.h>
#include <va/va_vpp.h>
#else
typedef unsigned int VASurfaceID;
#endif
#include <libavutil/imgutils.h>
#include <libavutil/mastering_display_metadata.h>
#include <libavutil/opt.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>
#include <dlfcn.h>
#include <math.h>
#include <libavutil/pixdesc.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>

/* Decoding errors in a row (one decoder) before a title is given up on:
 * a few seconds of video that won't decode at all. */
#define MAX_DECODE_ERRORS 100

/* Picture subtitles (PGS, DVD, DVB) decoded ahead of the video, each with
 * the time it shows; drawn into the frames they cover. */
#define MAX_BSUBS 32
struct bsub {
    AVSubtitle sub;
    int64_t start_us, end_us; /* end: INT64_MAX until the next one */
};

/* One event of a subtitle file, as libass takes it. */
struct ext_event {
    char *line;
    long long start_ms, dur_ms;
};

/* A text subtitle file next to the video, read whole when added. */
struct ext_sub {
    char lang[16], title[128], codec[32];
    char *header;
    int header_size;
    struct ext_event *ev;
    int nev;
};

struct tav {
    AVFormatContext *fmt;
    int vi, ai; /* stream indexes, -1 if none */
    AVCodecContext *vdec, *adec;
    AVBufferRef *hw;
    int hw_active;
    AVPacket *pkt;
    AVFrame *frame, *sw;
    int eof_sent;
    /* The file's start time (fmt->start_time, 0 if unknown), in µs: taken
     * off every timestamp handed out, so a title starts at 0 (MPEG-TS
     * starts at 1.4 s, or anywhere), and put back on seeks. */
    int64_t start_us;
    /* Packets the decoders refused, or frames they failed: skipped. In a
     * row (per decoder) only up to MAX_DECODE_ERRORS, then the title is
     * given up on. */
    int64_t decode_errors;
    int verr_run, aerr_run;
    /* After a seek: video packets before this time (µs) are decoded only
     * to reach it, without their non-reference frames (skip_frame). */
    int64_t skip_until;
    /* video output */
    struct SwsContext *sws;
    /* What `sws` was made for: source size, format, colours; output size;
     * HDR (to RGB48 for tone mapping) or not. */
    int sws_key[8];
    /* HDR frames: scaled into `hdr_buf` (RGB48), then tone-mapped into the
     * output with `tone_profile`. The content's peak brightness comes from
     * its metadata, as soon as some is seen. */
    struct tone_map *tm;
    uint16_t *hdr_buf;
    size_t hdr_size;
    int tone_profile;
    double hdr_peak;
    /* The screen's signal (tav_set_hdr_output): 0 SDR, else TONE_PQ or
     * TONE_HLG. HDR frames in it are sent as they are, 10-bit. */
    int out_transfer;
    /* HDR metadata from the first frame (HEVC SEI), for files whose
     * container has none: what the TV is told when it switches to HDR. */
    AVMasteringDisplayMetadata first_md;
    AVContentLightMetadata first_cll;
    int has_first_md, has_first_cll;
    char tone_desc[64];
    int out_w, out_h;
    /* Last decoded video frame: on the GPU (VAAPI) or in system memory.
     * A GPU frame is copied out only when it is shown (tav_video), into
     * `sw`, whose buffers are kept from frame to frame. */
    AVFrame *vlast;
    /* Frames on a display plane (tav_video_plane): the decoder's surfaces
     * as DMA-BUFs (exported once each, for the pool `gpool`), and the
     * frames kept alive while the screen may show them. */
    VASurfaceID gid[TAV_MAX_SURFACES];
    tav_surface gsurf[TAV_MAX_SURFACES];
    int ngsurf;
    /* The pool the table is for: a reference, so that it can't be freed
     * and another made at the same address while the table names its
     * surfaces. */
    AVBufferRef *gpool;
    uint64_t ggen;
    AVFrame *held[TAV_MAX_HELD];
    /* HDR frames for an SDR screen tone-mapped on the GPU (VA-API video
     * processing) into surfaces of `vpp_frames` (NV12, BT.709), which go
     * on the plane instead of the decoder's. `vpp_state`: 0 not tried yet,
     * 1 ready for `vpp_w` x `vpp_h`, -1 the GPU can't (`vpp_why`). The
     * HDR10 metadata the driver reads while processing is `vpp_md`. */
    int vpp_state, vpp_w, vpp_h;
    unsigned int vpp_config, vpp_context; /* VAConfigID, VAContextID */
    AVBufferRef *vpp_frames;
    char vpp_why[96];
#ifdef TAV_VAAPI
    VAHdrMetaDataHDR10 vpp_md;
#endif
    /* Output buffers whose black bars are already drawn for the current
     * picture geometry (the bars never change while it stays the same). */
    uint8_t *barred[16];
    int nbarred, bar_key[3];
    /* audio output */
    SwrContext *swr;
    int out_rate, out_ch, out_bits;
    uint8_t *abuf;
    size_t abuf_size;
    int perm[8];
    int req_ch; /* channels asked for: kept when the audio track changes */
    /* Passthrough (tav_set_passthrough): the audio track's packets go into
     * an IEC 61937 muxer instead of the decoder; its bursts wait in `iec`
     * (from the packet at `iec_pts` on) for tav_audio. */
    AVFormatContext *spdif;
    char pt_mode[16];
    int pt_rate, pt_ch;
    uint8_t *iec;
    size_t iec_len, iec_cap;
    int64_t iec_pts;
    /* The next packet into the muxer starts a new burst: its time is the
     * burst's (TrueHD's muxer holds 24 packets before a burst comes out). */
    int iec_pts_pending;
    int64_t iec_seq; /* the muxer's packet timestamps: a count */
    int64_t vpts_us, apts_us;
    /* Subtitles: the track shown (a stream index, TAV_EXTERNAL + n for a
     * file, -1 for none). Text goes through libass, pictures are kept in
     * `bsubs`; both are drawn into the frames by tav_video. */
    int si;
    AVCodecContext *sdec;
    int sbitmap;
    struct bsub bsubs[MAX_BSUBS];
    int nbsubs;
    ASS_Library *ass;
    ASS_Renderer *assr;
    ASS_Track *asst;
    /* Subtitles as a layer: libass's images of the last tav_subtitle_sig,
     * and a count bumped whenever they change. */
    ASS_Image *ass_imgs;
    int64_t ass_sig;
    int ass_key[6]; /* geometry the renderer is set up for */
    char font[512];
    struct ext_sub *ext;
    int next;
    /* For the information panel. */
    int64_t frames_decoded, gpu_frames;
    int last_format, last_sw_format;
    char hw_driver[160];
};

static void err_str(int e, char *err, int len) {
    if (err && len > 0)
        av_strerror(e, err, len);
}

static void vpp_free(tav *t);

static enum AVPixelFormat get_hw_format(AVCodecContext *ctx, const enum AVPixelFormat *fmts) {
    for (const enum AVPixelFormat *p = fmts; *p != AV_PIX_FMT_NONE; p++)
        if (*p == AV_PIX_FMT_VAAPI)
            return *p;
    /* The GPU can't decode this one: let FFmpeg fall back to software. */
    struct tav *t = ctx->opaque;
    t->hw_active = 0;
    return fmts[0] == AV_PIX_FMT_VAAPI ? fmts[1] : fmts[0];
}

static int open_decoder(struct tav *t, int idx, AVCodecContext **out, int hwaccel) {
    AVStream *st = t->fmt->streams[idx];
    const AVCodec *codec = avcodec_find_decoder(st->codecpar->codec_id);
    if (!codec)
        return AVERROR_DECODER_NOT_FOUND;
    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c)
        return AVERROR(ENOMEM);
    int r = avcodec_parameters_to_context(c, st->codecpar);
    if (r < 0)
        goto fail;
    c->pkt_timebase = st->time_base;
    c->opaque = t;
    if (st->codecpar->codec_type == AVMEDIA_TYPE_VIDEO) {
        c->thread_count = 0; /* as many as there are cores */
        if (hwaccel && av_hwdevice_ctx_create(&t->hw, AV_HWDEVICE_TYPE_VAAPI, NULL, NULL, 0) == 0) {
            c->hw_device_ctx = av_buffer_ref(t->hw);
            c->get_format = get_hw_format;
            /* Room in the surface pool for the last frame (vlast) and for
             * the frames a display plane holds (TAV_MAX_HELD at most, the
             * player's ring uses fewer) while the next ones decode. */
            c->extra_hw_frames = 2 + 8;
            t->hw_active = 1;
        }
    }
    r = avcodec_open2(c, codec, NULL);
    if (r < 0)
        goto fail;
    *out = c;
    return 0;
fail:
    avcodec_free_context(&c);
    return r;
}

int tav_next(tav *t, int64_t *pts_us);
int tav_seek(tav *t, int64_t us);

/* HDR video whose container carries no mastering metadata (it is in the
 * HEVC SEI): decode the first frame for it, then go back to the start. */
static void probe_hdr_metadata(tav *t) {
    if (t->vi < 0)
        return;
    const AVCodecParameters *p = t->fmt->streams[t->vi]->codecpar;
    if (p->color_trc != AVCOL_TRC_SMPTE2084 ||
        av_packet_side_data_get(p->coded_side_data, p->nb_coded_side_data, AV_PKT_DATA_MASTERING_DISPLAY_METADATA))
        return;
    int64_t pts;
    for (int i = 0; i < 1000; i++) {
        int r = tav_next(t, &pts);
        if (r <= 0)
            break;
        if (r != TAV_VIDEO)
            continue;
        const AVFrameSideData *sd = av_frame_get_side_data(t->vlast, AV_FRAME_DATA_MASTERING_DISPLAY_METADATA);
        if (sd) {
            t->first_md = *(const AVMasteringDisplayMetadata *)sd->data;
            t->has_first_md = 1;
        }
        sd = av_frame_get_side_data(t->vlast, AV_FRAME_DATA_CONTENT_LIGHT_LEVEL);
        if (sd) {
            t->first_cll = *(const AVContentLightMetadata *)sd->data;
            t->has_first_cll = 1;
        }
        break;
    }
    tav_seek(t, 0); /* the start (times are from it) */
    t->frames_decoded = t->gpu_frames = 0;
    t->vpts_us = t->apts_us = AV_NOPTS_VALUE;
}

tav *tav_open(const char *url, int hwaccel, char *err, int errlen) {
    struct tav *t = calloc(1, sizeof *t);
    if (!t) {
        err_str(AVERROR(ENOMEM), err, errlen);
        return NULL;
    }
    t->vi = t->ai = t->si = -1;
    t->skip_until = AV_NOPTS_VALUE;
    int r = avformat_open_input(&t->fmt, url, NULL, NULL);
    if (r < 0)
        goto fail;
    r = avformat_find_stream_info(t->fmt, NULL);
    if (r < 0)
        goto fail;
    t->start_us = t->fmt->start_time != AV_NOPTS_VALUE ? t->fmt->start_time : 0;
    t->vi = av_find_best_stream(t->fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    t->ai = av_find_best_stream(t->fmt, AVMEDIA_TYPE_AUDIO, -1, -1, NULL, 0);
    if (t->vi < 0)
        t->vi = -1;
    if (t->ai < 0)
        t->ai = -1;
    /* Cover art is a "video" stream of one picture: not video. */
    if (t->vi >= 0 && (t->fmt->streams[t->vi]->disposition & AV_DISPOSITION_ATTACHED_PIC))
        t->vi = -1;
    if (t->vi < 0 && t->ai < 0) {
        r = AVERROR_STREAM_NOT_FOUND;
        goto fail;
    }
    if (t->vi >= 0 && (r = open_decoder(t, t->vi, &t->vdec, hwaccel)) < 0)
        goto fail;
    if (t->ai >= 0 && (r = open_decoder(t, t->ai, &t->adec, 0)) < 0)
        goto fail;
    for (unsigned i = 0; i < t->fmt->nb_streams; i++)
        if ((int)i != t->vi && (int)i != t->ai)
            t->fmt->streams[i]->discard = AVDISCARD_ALL;
    t->pkt = av_packet_alloc();
    t->frame = av_frame_alloc();
    t->sw = av_frame_alloc();
    t->vlast = av_frame_alloc();
    if (!t->pkt || !t->frame || !t->sw || !t->vlast) {
        r = AVERROR(ENOMEM);
        goto fail;
    }
    t->vpts_us = t->apts_us = AV_NOPTS_VALUE;
    t->last_format = t->last_sw_format = AV_PIX_FMT_NONE;
    if (t->hw) {
        /* Which VA-API driver (and so which GPU) decodes: libva's own
         * description, asked at run time so libva stays optional. */
        AVHWDeviceContext *dev = (AVHWDeviceContext *)t->hw->data;
        void *display = dev->hwctx ? *(void **)dev->hwctx : NULL;
        void *va = dlopen("libva.so.2", RTLD_LAZY | RTLD_NOLOAD);
        if (!va)
            va = dlopen("libva.so.2", RTLD_LAZY);
        const char *(*vendor)(void *) = va ? (const char *(*)(void *))dlsym(va, "vaQueryVendorString") : NULL;
        if (vendor && display)
            snprintf(t->hw_driver, sizeof t->hw_driver, "%s", vendor(display));
    }
    probe_hdr_metadata(t);
    return t;
fail:
    err_str(r, err, errlen);
    tav_close(t);
    return NULL;
}

static void bsubs_clear(tav *t) {
    for (int i = 0; i < t->nbsubs; i++)
        avsubtitle_free(&t->bsubs[i].sub);
    t->nbsubs = 0;
}

/* Stop showing subtitles. */
static void sub_off(tav *t) {
    if (t->si >= 0 && t->si < (int)t->fmt->nb_streams)
        t->fmt->streams[t->si]->discard = AVDISCARD_ALL;
    avcodec_free_context(&t->sdec);
    bsubs_clear(t);
    if (t->asst)
        ass_free_track(t->asst);
    t->asst = NULL;
    t->ass_imgs = NULL;
    t->ass_sig++;
    t->si = -1;
    t->sbitmap = 0;
}

/* ------------------------------------------------------ passthrough ---- */

static void pt_close(tav *t) {
    if (!t->spdif)
        return;
    if (t->spdif->pb) {
        av_freep(&t->spdif->pb->buffer);
        avio_context_free(&t->spdif->pb);
    }
    avformat_free_context(t->spdif);
    t->spdif = NULL;
    t->iec_len = 0;
    t->iec_pts_pending = 1;
}

#if defined(FF_API_AVIO_WRITE_NONCONST) && FF_API_AVIO_WRITE_NONCONST
static int iec_write(void *opaque, uint8_t *buf, int size) {
#else
static int iec_write(void *opaque, const uint8_t *buf, int size) {
#endif
    tav *t = opaque;
    if (t->iec_len + (size_t)size > t->iec_cap) {
        size_t cap = (t->iec_len + (size_t)size) * 2;
        uint8_t *n = av_realloc(t->iec, cap);
        if (!n)
            return AVERROR(ENOMEM);
        t->iec = n;
        t->iec_cap = cap;
    }
    memcpy(t->iec + t->iec_len, buf, (size_t)size);
    t->iec_len += (size_t)size;
    return size;
}

/* A new IEC 61937 muxer for the audio track, in mode `t->pt_mode`. */
static int pt_open(tav *t) {
    pt_close(t);
    const AVStream *in = t->fmt->streams[t->ai];
    const AVOutputFormat *of = av_guess_format("spdif", NULL, NULL);
    if (!of)
        return AVERROR_MUXER_NOT_FOUND;
    AVFormatContext *m = NULL;
    int r = avformat_alloc_output_context2(&m, of, NULL, NULL);
    if (r < 0)
        return r;
    AVStream *st = avformat_new_stream(m, NULL);
    uint8_t *buf = av_malloc(4096);
    if (!st || !buf || (r = avcodec_parameters_copy(st->codecpar, in->codecpar)) < 0) {
        av_free(buf);
        avformat_free_context(m);
        return r < 0 ? r : AVERROR(ENOMEM);
    }
    st->time_base = in->time_base;
    m->pb = avio_alloc_context(buf, 4096, 1, t, NULL, iec_write, NULL);
    if (!m->pb) {
        av_free(buf);
        avformat_free_context(m);
        return AVERROR(ENOMEM);
    }
    t->spdif = m;
    AVDictionary *o = NULL;
    /* DTS-HD MA whole (high bit rate); plain DTS: the core only. */
    if (!strcmp(t->pt_mode, "dtshd-ma"))
        av_dict_set(&o, "dtshd_rate", "768000", 0);
    r = avformat_write_header(m, &o);
    av_dict_free(&o);
    if (r < 0) {
        pt_close(t);
        return r;
    }
    t->iec_len = 0;
    t->iec_pts_pending = 1;
    t->iec_seq = 0;
    return 0;
}

int tav_set_passthrough(tav *t, const char *mode, int *rate, int *channels) {
    pt_close(t);
    t->pt_mode[0] = 0;
    if (!mode || !*mode || t->ai < 0)
        return 0;
    const AVCodecParameters *p = t->fmt->streams[t->ai]->codecpar;
    int sr = p->sample_rate > 0 ? p->sample_rate : 48000;
    /* What the bursts travel as (IEC 61937): 16-bit stereo at the codec's
     * rate (AC-3, DTS core) or four times it (E-AC-3); high bit rate
     * formats as 8 channels at 192 kHz (176.4 for the 44.1 kHz family). */
    int ok = 1;
    switch (p->codec_id) {
    case AV_CODEC_ID_AC3:
        ok = !strcmp(mode, "ac3");
        *rate = sr, *channels = 2;
        break;
    case AV_CODEC_ID_EAC3:
        ok = !strcmp(mode, "eac3");
        *rate = sr * 4, *channels = 2;
        break;
    case AV_CODEC_ID_DTS:
        ok = !strcmp(mode, "dts") || !strcmp(mode, "dtshd-ma");
        if (!strcmp(mode, "dtshd-ma"))
            *rate = 192000, *channels = 8;
        else
            *rate = sr, *channels = 2;
        break;
    case AV_CODEC_ID_TRUEHD:
        ok = !strcmp(mode, "truehd");
        *rate = sr % 44100 == 0 ? 176400 : 192000, *channels = 8;
        break;
    default:
        ok = 0;
    }
    if (!ok)
        return AVERROR(EINVAL);
    snprintf(t->pt_mode, sizeof t->pt_mode, "%s", mode);
    int r = pt_open(t);
    if (r < 0) {
        t->pt_mode[0] = 0;
        return r;
    }
    t->pt_rate = *rate;
    t->pt_ch = *channels;
    return 0;
}

static int64_t to_us(tav *t, int idx, int64_t ts);

/* One audio packet into the muxer. */
static void pt_write(tav *t, AVPacket *pkt) {
    /* The burst starts with the first packet written since the last one
     * was taken: its time, not that of the packets the muxer holds with it. */
    if (t->iec_pts_pending) {
        int64_t ts = pkt->pts != AV_NOPTS_VALUE ? pkt->pts : pkt->dts;
        t->iec_pts = to_us(t, t->ai, ts);
        t->iec_pts_pending = 0;
    }
    AVPacket *p = av_packet_clone(pkt);
    if (!p)
        return;
    p->stream_index = 0;
    /* The muxer only checks that timestamps increase, and drops packets
     * whose don't: Matroska's are rounded to the millisecond, so TrueHD's
     * 0.83 ms units often share one. A count instead. */
    p->pts = p->dts = t->iec_seq++;
    p->duration = 0;
    /* A broken frame is skipped (the receiver mutes for it). */
    av_write_frame(t->spdif, p);
    av_packet_free(&p);
    /* Whatever burst came out, whole, into `iec` now. */
    avio_flush(t->spdif->pb);
}

static void gsurf_clear(tav *t) {
    for (int i = 0; i < t->ngsurf; i++)
        close(t->gsurf[i].fd);
    t->ngsurf = 0;
    av_buffer_unref(&t->gpool);
    t->ggen++;
}

void tav_plane_release(tav *t) {
    for (int i = 0; i < TAV_MAX_HELD; i++)
        av_frame_free(&t->held[i]);
}

void tav_close(tav *t) {
    if (!t)
        return;
    tav_plane_release(t);
    gsurf_clear(t);
    vpp_free(t);
    if (t->fmt)
        sub_off(t);
    if (t->assr)
        ass_renderer_done(t->assr);
    if (t->ass)
        ass_library_done(t->ass);
    for (int i = 0; i < t->next; i++) {
        for (int e = 0; e < t->ext[i].nev; e++)
            free(t->ext[i].ev[e].line);
        free(t->ext[i].ev);
        free(t->ext[i].header);
    }
    free(t->ext);
    avcodec_free_context(&t->vdec);
    avcodec_free_context(&t->adec);
    av_buffer_unref(&t->hw);
    avformat_close_input(&t->fmt);
    av_packet_free(&t->pkt);
    av_frame_free(&t->frame);
    av_frame_free(&t->sw);
    av_frame_free(&t->vlast);
    sws_freeContext(t->sws);
    pt_close(t);
    av_free(t->iec);
    tone_free(t->tm);
    av_free(t->hdr_buf);
    swr_free(&t->swr);
    av_free(t->abuf);
    free(t);
}

void tav_info(tav *t, struct tav_info *i) {
    memset(i, 0, sizeof *i);
    i->duration_us = t->fmt->duration > 0 ? t->fmt->duration : 0;
    i->hw = t->hw_active;
    if (t->vi >= 0) {
        AVStream *st = t->fmt->streams[t->vi];
        AVRational r = st->avg_frame_rate.num ? st->avg_frame_rate : st->r_frame_rate;
        i->width = st->codecpar->width;
        i->height = st->codecpar->height;
        i->fps_num = r.num;
        i->fps_den = r.den;
        i->transfer = st->codecpar->color_trc == AVCOL_TRC_SMPTE2084 ? 1
                    : st->codecpar->color_trc == AVCOL_TRC_ARIB_STD_B67 ? 2 : 0;
        snprintf(i->video_codec, sizeof i->video_codec, "%s", avcodec_get_name(st->codecpar->codec_id));
    }
    if (t->ai >= 0) {
        AVStream *st = t->fmt->streams[t->ai];
        i->audio_channels = st->codecpar->ch_layout.nb_channels;
        i->audio_rate = st->codecpar->sample_rate;
        snprintf(i->audio_codec, sizeof i->audio_codec, "%s", avcodec_get_name(st->codecpar->codec_id));
        AVDictionaryEntry *lang = av_dict_get(st->metadata, "language", NULL, 0);
        if (lang)
            snprintf(i->audio_lang, sizeof i->audio_lang, "%s", lang->value);
    }
    AVDictionaryEntry *title = av_dict_get(t->fmt->metadata, "title", NULL, 0);
    if (title)
        snprintf(i->title, sizeof i->title, "%s", title->value);

    snprintf(i->container, sizeof i->container, "%s",
             t->fmt->iformat->long_name ? t->fmt->iformat->long_name : t->fmt->iformat->name);
    i->bitrate = t->fmt->bit_rate;
    for (unsigned s = 0; s < t->fmt->nb_streams; s++) {
        enum AVMediaType type = t->fmt->streams[s]->codecpar->codec_type;
        i->audio_tracks += type == AVMEDIA_TYPE_AUDIO;
        i->subtitle_tracks += type == AVMEDIA_TYPE_SUBTITLE;
    }
    if (t->vi >= 0) {
        AVCodecParameters *p = t->fmt->streams[t->vi]->codecpar;
        const char *prof = avcodec_profile_name(p->codec_id, p->profile);
        snprintf(i->video_profile, sizeof i->video_profile, "%s", prof ? prof : "");
        const AVPixFmtDescriptor *d = av_pix_fmt_desc_get(p->format);
        snprintf(i->pixel_format, sizeof i->pixel_format, "%s", d ? d->name : "");
        i->bit_depth = d ? d->comp[0].depth : 0;
        const char *n = av_color_primaries_name(p->color_primaries);
        snprintf(i->primaries, sizeof i->primaries, "%s", n && p->color_primaries != AVCOL_PRI_UNSPECIFIED ? n : "");
        n = av_color_transfer_name(p->color_trc);
        snprintf(i->transfer_name, sizeof i->transfer_name, "%s", n && p->color_trc != AVCOL_TRC_UNSPECIFIED ? n : "");
        snprintf(i->range, sizeof i->range, "%s", p->color_range == AVCOL_RANGE_JPEG ? "full" : p->color_range == AVCOL_RANGE_MPEG ? "limited" : "");
        i->video_bitrate = p->bit_rate;
        i->decode_threads = t->vdec ? t->vdec->thread_count : 0;
        i->hw = t->hw_active && (t->frames_decoded == 0 || t->last_format == AV_PIX_FMT_VAAPI);
        snprintf(i->hw_driver, sizeof i->hw_driver, "%s", i->hw ? t->hw_driver : "");
        n = t->last_format != AV_PIX_FMT_NONE ? av_get_pix_fmt_name(t->last_format) : NULL;
        snprintf(i->frame_format, sizeof i->frame_format, "%s", n ? n : "");
        n = t->last_sw_format != AV_PIX_FMT_NONE ? av_get_pix_fmt_name(t->last_sw_format) : NULL;
        snprintf(i->frame_sw_format, sizeof i->frame_sw_format, "%s", n ? n : "");
        i->frames_decoded = t->frames_decoded;
        snprintf(i->tone_map, sizeof i->tone_map, "%s", t->tone_desc);
        const AVPacketSideData *sd =
            av_packet_side_data_get(p->coded_side_data, p->nb_coded_side_data, AV_PKT_DATA_MASTERING_DISPLAY_METADATA);
        const AVMasteringDisplayMetadata *m = sd ? (const void *)sd->data : t->has_first_md ? &t->first_md : NULL;
        if (m) {
            if (m->has_primaries) {
                for (int c = 0; c < 3; c++) {
                    i->mastering_xy[c * 2] = av_q2d(m->display_primaries[c][0]);
                    i->mastering_xy[c * 2 + 1] = av_q2d(m->display_primaries[c][1]);
                }
                i->mastering_xy[6] = av_q2d(m->white_point[0]);
                i->mastering_xy[7] = av_q2d(m->white_point[1]);
            }
            if (m->has_luminance) {
                i->mastering_max = av_q2d(m->max_luminance);
                i->mastering_min = av_q2d(m->min_luminance);
            }
        }
        sd = av_packet_side_data_get(p->coded_side_data, p->nb_coded_side_data, AV_PKT_DATA_CONTENT_LIGHT_LEVEL);
        const AVContentLightMetadata *cll = sd ? (const void *)sd->data : t->has_first_cll ? &t->first_cll : NULL;
        if (cll) {
            i->max_cll = (int)cll->MaxCLL;
            i->max_fall = (int)cll->MaxFALL;
        }
        i->gpu_frames = t->gpu_frames;
    }
    i->decode_errors = t->decode_errors;
    if (t->ai >= 0) {
        AVCodecParameters *p = t->fmt->streams[t->ai]->codecpar;
        const char *prof = avcodec_profile_name(p->codec_id, p->profile);
        snprintf(i->audio_profile, sizeof i->audio_profile, "%s", prof ? prof : "");
        av_channel_layout_describe(&p->ch_layout, i->audio_layout, sizeof i->audio_layout);
        const char *f = av_get_sample_fmt_name(p->format);
        snprintf(i->audio_sample_format, sizeof i->audio_sample_format, "%s", f ? f : "");
        i->audio_bitrate = p->bit_rate;
    }
}

int tav_set_video_output(tav *t, int w, int h) {
    t->out_w = w;
    t->out_h = h;
    return 0;
}

int tav_set_audio_output(tav *t, int rate, int channels, int bits) {
    if (t->ai < 0)
        return 0;
    AVChannelLayout out;
    /* Orders as FFmpeg has them; tav_audio permutes them into ALSA's. */
    if (channels >= 8)
        out = (AVChannelLayout)AV_CHANNEL_LAYOUT_7POINT1;
    else if (channels >= 6)
        out = (AVChannelLayout)AV_CHANNEL_LAYOUT_5POINT1_BACK;
    else
        out = (AVChannelLayout)AV_CHANNEL_LAYOUT_STEREO;
    swr_free(&t->swr);
    t->req_ch = channels;
    /* 24 and 32 bits both travel as S32 (24 in the top bits). */
    enum AVSampleFormat fmt = bits > 16 ? AV_SAMPLE_FMT_S32 : AV_SAMPLE_FMT_S16;
    int r = swr_alloc_set_opts2(&t->swr, &out, fmt, rate, &t->adec->ch_layout, t->adec->sample_fmt,
                                t->adec->sample_rate, 0, NULL);
    if (r < 0)
        return r;
    /* Going down to 16 bits: dither instead of truncating. */
    if (fmt == AV_SAMPLE_FMT_S16)
        av_opt_set_int(t->swr, "dither_method", SWR_DITHER_TRIANGULAR, 0);
    if ((r = swr_init(t->swr)) < 0)
        return r;
    t->out_rate = rate;
    t->out_bits = bits > 16 ? 32 : 16;
    t->out_ch = out.nb_channels;
    /* FFmpeg: FL FR FC LFE BL BR [SL SR]. ALSA (HDA/HDMI): FL FR RL RR FC LFE [SL SR]. */
    static const int p6[8] = {0, 1, 4, 5, 2, 3, 6, 7};
    for (int c = 0; c < 8; c++)
        t->perm[c] = t->out_ch >= 6 ? p6[c] : c;
    return t->out_ch;
}

/* A timestamp of stream `idx` in µs from the file's start. */
static int64_t to_us(tav *t, int idx, int64_t ts) {
    if (ts == AV_NOPTS_VALUE)
        return AV_NOPTS_VALUE;
    return av_rescale_q(ts, t->fmt->streams[idx]->time_base, AV_TIME_BASE_Q) - t->start_us;
}

/* A duration of stream `idx` in µs. */
static int64_t dur_us(tav *t, int idx, int64_t d) {
    return av_rescale_q(d, t->fmt->streams[idx]->time_base, AV_TIME_BASE_Q);
}

/* A decoder failed a packet or a frame: skipped (the picture or sound
 * conceals it), unless it fails everything it is given. `run` counts its
 * failures in a row; 0, or the error to give up with. */
static int decode_error(tav *t, int *run, int err) {
    t->decode_errors++;
    if (++*run >= MAX_DECODE_ERRORS)
        return err;
    return 0;
}

/* Try to take one frame out of a decoder: 1 got one, 0 needs input or is
 * drained (or failed this frame: skipped), <0 too many failures in a row. */
static int receive(tav *t, AVCodecContext *c, int idx, int *run, int64_t *pts_us) {
    int r = avcodec_receive_frame(c, t->frame);
    if (r == AVERROR(EAGAIN) || r == AVERROR_EOF)
        return 0;
    if (r < 0)
        return decode_error(t, run, r);
    *run = 0;
    *pts_us = to_us(t, idx, t->frame->best_effort_timestamp);
    return 1;
}

static int is_text_sub(const AVCodecContext *c) {
    return c->codec_descriptor && (c->codec_descriptor->props & AV_CODEC_PROP_TEXT_SUB);
}

/* One subtitle packet of the shown track: text to libass, pictures to the
 * queue (a newer picture, or an empty one, ends the one before). */
static void decode_subtitle(tav *t, AVPacket *pkt) {
    AVSubtitle sub;
    int got = 0;
    if (avcodec_decode_subtitle2(t->sdec, &sub, &got, pkt) < 0 || !got)
        return;
    /* sub.pts is in µs from the stream's origin, as the packet's. */
    int64_t pts = sub.pts != AV_NOPTS_VALUE ? sub.pts - t->start_us : to_us(t, t->si, pkt->pts);
    if (pts == AV_NOPTS_VALUE) {
        avsubtitle_free(&sub);
        return;
    }
    if (!t->sbitmap) {
        long long start = pts / 1000 + sub.start_display_time;
        long long dur = (long long)sub.end_display_time - sub.start_display_time;
        if (dur <= 0 && pkt->duration > 0)
            dur = dur_us(t, t->si, pkt->duration) / 1000;
        for (unsigned i = 0; i < sub.num_rects; i++)
            if (sub.rects[i]->ass && t->asst)
                ass_process_chunk(t->asst, sub.rects[i]->ass, (int)strlen(sub.rects[i]->ass), start, dur > 0 ? dur : 5000);
        avsubtitle_free(&sub);
        return;
    }
    int64_t start = pts + (int64_t)sub.start_display_time * 1000;
    for (int i = 0; i < t->nbsubs; i++)
        if (t->bsubs[i].start_us < start && t->bsubs[i].end_us > start)
            t->bsubs[i].end_us = start;
    if (!sub.num_rects) {
        avsubtitle_free(&sub);
        return;
    }
    if (t->nbsubs == MAX_BSUBS) {
        avsubtitle_free(&t->bsubs[0].sub);
        memmove(t->bsubs, t->bsubs + 1, sizeof t->bsubs[0] * (MAX_BSUBS - 1));
        t->nbsubs--;
    }
    struct bsub *b = &t->bsubs[t->nbsubs++];
    b->sub = sub;
    b->start_us = start;
    b->end_us = sub.end_display_time && sub.end_display_time != UINT32_MAX ? pts + (int64_t)sub.end_display_time * 1000
                                                                           : INT64_MAX;
}

/* Decoding towards a seek's target: frames nothing refers to are skipped
 * until a packet near the target, from which every frame is decoded whole. */
static void preroll_packet(tav *t, const AVPacket *pkt) {
    int64_t ts = to_us(t, t->vi, pkt->pts != AV_NOPTS_VALUE ? pkt->pts : pkt->dts);
    int64_t d = pkt->duration > 0 ? dur_us(t, t->vi, pkt->duration) : 0;
    /* A frame's length of margin: the player keeps a frame from half a
     * frame before the target. */
    if (d <= 0 || d > 200000)
        d = 50000;
    if (ts == AV_NOPTS_VALUE || ts + d >= t->skip_until) {
        t->vdec->skip_frame = AVDISCARD_DEFAULT;
        t->skip_until = AV_NOPTS_VALUE;
    }
}

int tav_next(tav *t, int64_t *pts_us) {
    for (;;) {
        /* Drain what the decoders already have. */
        if (t->vdec) {
            int r = receive(t, t->vdec, t->vi, &t->verr_run, pts_us);
            if (r < 0)
                return r;
            if (r == 1) {
                av_frame_unref(t->vlast);
                t->frames_decoded++;
                t->last_format = t->frame->format;
                t->gpu_frames += t->frame->format == AV_PIX_FMT_VAAPI;
                /* GPU frames stay on the GPU until shown (tav_video). */
                av_frame_move_ref(t->vlast, t->frame);
                t->vpts_us = *pts_us;
                return TAV_VIDEO;
            }
        }
        if (t->adec) {
            int r = receive(t, t->adec, t->ai, &t->aerr_run, pts_us);
            if (r < 0)
                return r;
            if (r == 1) {
                t->apts_us = *pts_us;
                return TAV_AUDIO;
            }
        }
        if (t->eof_sent)
            return TAV_EOF;
        int r = av_read_frame(t->fmt, t->pkt);
        if (r == AVERROR_EOF) {
            /* Flush the decoders: the last frames come out above. */
            if (t->vdec)
                avcodec_send_packet(t->vdec, NULL);
            if (t->adec)
                avcodec_send_packet(t->adec, NULL);
            t->eof_sent = 1;
            continue;
        }
        if (r == AVERROR(EAGAIN))
            continue;
        if (r < 0)
            return r; /* the file can't be read further */
        if (t->sdec && t->pkt->stream_index == t->si) {
            decode_subtitle(t, t->pkt);
            av_packet_unref(t->pkt);
            continue;
        }
        if (t->spdif && t->pkt->stream_index == t->ai) {
            pt_write(t, t->pkt);
            av_packet_unref(t->pkt);
            if (t->iec_len >= (size_t)t->pt_ch * 2) {
                *pts_us = t->apts_us = t->iec_pts;
                return TAV_AUDIO;
            }
            continue;
        }
        int video = t->pkt->stream_index == t->vi;
        AVCodecContext *c = video ? t->vdec : t->pkt->stream_index == t->ai ? t->adec : NULL;
        if (c) {
            if (video && t->skip_until != AV_NOPTS_VALUE)
                preroll_packet(t, t->pkt);
            r = avcodec_send_packet(c, t->pkt);
            /* A packet the decoder refuses (corrupt) is skipped. */
            if (r < 0 && r != AVERROR(EAGAIN) && (r = decode_error(t, video ? &t->verr_run : &t->aerr_run, r)) < 0) {
                av_packet_unref(t->pkt);
                return r;
            }
        }
        av_packet_unref(t->pkt);
    }
}

/* The shown frame in system memory: a GPU frame is copied out into `sw`,
 * reusing its buffers while the size and format stay the same. */
static AVFrame *shown_frame(tav *t) {
    AVFrame *f = t->vlast;
    if (f->format != AV_PIX_FMT_VAAPI)
        return f;
    /* Map the surface and copy it out with streaming loads: GPU memory is
     * mapped uncached, where plain copies crawl. A 4K 10-bit frame on i915
     * (Tiger Lake): 19 ms through av_hwframe_transfer_data (the driver
     * copies it first), 13 ms this way, most of it the mapping. */
    AVFrame *map = av_frame_alloc();
    if (map) {
        map->format = ((AVHWFramesContext *)f->hw_frames_ctx->data)->sw_format;
        /* Direct: the surface itself (no copy by the driver first). */
        if (av_hwframe_map(map, f, AV_HWFRAME_MAP_READ | AV_HWFRAME_MAP_DIRECT) >= 0) {
            if (!t->sw->buf[0] || t->sw->width != f->width || t->sw->height != f->height || t->sw->format != map->format) {
                av_frame_unref(t->sw);
                t->sw->format = map->format;
                t->sw->width = f->width;
                t->sw->height = f->height;
                if (av_frame_get_buffer(t->sw, 64) < 0) {
                    av_frame_free(&map);
                    return NULL;
                }
            }
            av_image_copy_uc_from(t->sw->data, (const ptrdiff_t[4]){t->sw->linesize[0], t->sw->linesize[1], t->sw->linesize[2], t->sw->linesize[3]},
                                  (const uint8_t **)map->data,
                                  (const ptrdiff_t[4]){map->linesize[0], map->linesize[1], map->linesize[2], map->linesize[3]},
                                  map->format, f->width, f->height);
            av_frame_free(&map);
            av_frame_copy_props(t->sw, f);
            t->last_sw_format = t->sw->format;
            return t->sw;
        }
        av_frame_free(&map);
    }
    if (t->sw->buf[0] && (t->sw->width != f->width || t->sw->height != f->height))
        av_frame_unref(t->sw);
    int e = av_hwframe_transfer_data(t->sw, f, 0);
    if (e < 0 && t->sw->buf[0]) {
        /* Its format changed (8 to 10-bit): allocate anew. */
        av_frame_unref(t->sw);
        e = av_hwframe_transfer_data(t->sw, f, 0);
    }
    if (e < 0)
        return NULL;
    av_frame_copy_props(t->sw, f);
    t->last_sw_format = t->sw->format;
    return t->sw;
}

/* swscale's YUV matrix for a frame; SD and HD differ when unspecified. */
static int sws_matrix(const AVFrame *f) {
    switch (f->colorspace) {
    case AVCOL_SPC_BT709:
        return SWS_CS_ITU709;
    case AVCOL_SPC_BT2020_NCL:
    case AVCOL_SPC_BT2020_CL:
        return SWS_CS_BT2020;
    case AVCOL_SPC_SMPTE170M:
    case AVCOL_SPC_BT470BG:
        return SWS_CS_ITU601;
    case AVCOL_SPC_SMPTE240M:
        return SWS_CS_SMPTE240M;
    case AVCOL_SPC_FCC:
        return SWS_CS_FCC;
    default:
        return f->height >= 720 ? SWS_CS_ITU709 : SWS_CS_ITU601;
    }
}

/* The scaler for this frame, output size and format (BGR0; RGB48LE for
 * tone mapping; X2RGB10LE for an HDR signal): made again only when one of
 * them changes; its slices run on every core. */
static struct SwsContext *scaler(tav *t, const AVFrame *f, int w, int h, enum AVPixelFormat dst) {
    int full = f->color_range == AVCOL_RANGE_JPEG;
    int key[8] = {f->width, f->height, f->format, sws_matrix(f), full, w, h, dst};
    if (t->sws && !memcmp(key, t->sws_key, sizeof key))
        return t->sws;
    sws_freeContext(t->sws);
    struct SwsContext *c = t->sws = sws_alloc_context();
    if (!c)
        return NULL;
    av_opt_set_int(c, "srcw", f->width, 0);
    av_opt_set_int(c, "srch", f->height, 0);
    av_opt_set_int(c, "src_format", f->format, 0);
    av_opt_set_int(c, "dstw", w, 0);
    av_opt_set_int(c, "dsth", h, 0);
    av_opt_set_int(c, "dst_format", dst, 0);
    av_opt_set_int(c, "sws_flags", dst == AV_PIX_FMT_X2RGB10LE ? (SWS_BILINEAR | SWS_FULL_CHR_H_INT) : SWS_BILINEAR, 0);
    av_opt_set_int(c, "threads", 0, 0); /* as many as there are cores */
    if (sws_init_context(c, NULL, NULL) < 0) {
        sws_freeContext(c);
        t->sws = NULL;
        return NULL;
    }
    const int *coefs = sws_getCoefficients(key[3]);
    sws_setColorspaceDetails(c, coefs, full, sws_getCoefficients(SWS_CS_DEFAULT), 1, 0, 1 << 16, 1 << 16);
    memcpy(t->sws_key, key, sizeof key);
    return c;
}

/* Blend one libass image (an alpha mask in one colour) into BGRX. */
/* A subtitle colour, in the output's format: 8-bit BT.709, or (in an HDR
 * signal) 10-bit codes of that signal. */
struct subcol {
    int c[3];
    int deep;  /* XRGB2101010 */
    int layer; /* a layer of its own: premultiplied ARGB8888 */
};

static struct subcol sub_colour(int transfer, int layer, int r, int g, int b) {
    struct subcol s = {{r, g, b}, transfer != 0 && !layer, layer};
    if (transfer) {
        uint16_t o[3];
        tone_sdr_in_hdr(transfer, (uint8_t)r, (uint8_t)g, (uint8_t)b, o);
        /* A layer is 8 bits a colour: the signal's top 8. */
        int sh = layer ? 2 : 0;
        s.c[0] = o[0] >> sh, s.c[1] = o[1] >> sh, s.c[2] = o[2] >> sh;
    }
    return s;
}

/* `c` at opacity `a` (0..255) over pixel `p`. */
static inline uint32_t blend_px(uint32_t p, const struct subcol *c, int a) {
    int k = 255 - a;
    if (c->layer) {
        /* Over what is drawn already, alpha included (premultiplied). */
        uint32_t pa = (uint32_t)a + ((p >> 24) * k + 127) / 255;
        uint32_t r = ((uint32_t)c->c[0] * a + ((p >> 16) & 255) * k + 127) / 255;
        uint32_t g = ((uint32_t)c->c[1] * a + ((p >> 8) & 255) * k + 127) / 255;
        uint32_t b = ((uint32_t)c->c[2] * a + (p & 255) * k + 127) / 255;
        return pa << 24 | r << 16 | g << 8 | b;
    }
    if (c->deep) {
        uint32_t r = ((uint32_t)c->c[0] * a + ((p >> 20) & 1023) * k + 127) / 255;
        uint32_t g = ((uint32_t)c->c[1] * a + ((p >> 10) & 1023) * k + 127) / 255;
        uint32_t b = ((uint32_t)c->c[2] * a + (p & 1023) * k + 127) / 255;
        return r << 20 | g << 10 | b;
    }
    uint32_t r = ((uint32_t)c->c[0] * a + ((p >> 16) & 255) * k + 127) / 255;
    uint32_t g = ((uint32_t)c->c[1] * a + ((p >> 8) & 255) * k + 127) / 255;
    uint32_t b = ((uint32_t)c->c[2] * a + (p & 255) * k + 127) / 255;
    return r << 16 | g << 8 | b;
}

/* Rows drawn by the last blend_ass / draw_bitmaps calls (a layer's). */
static int drawn_y0, drawn_y1;

static void drawn_rows(int y0, int y1) {
    if (y0 < drawn_y0)
        drawn_y0 = y0;
    if (y1 > drawn_y1)
        drawn_y1 = y1;
}

static void blend_ass(uint8_t *dst, int stride, int ow, int oh, const ASS_Image *im, int transfer, int layer) {
    uint32_t c = im->color;
    int opacity = 255 - (int)(c & 0xff);
    if (!opacity)
        return;
    struct subcol col = sub_colour(transfer, layer, (int)(c >> 24), (int)(c >> 16) & 255, (int)(c >> 8) & 255);
    drawn_rows(im->dst_y < 0 ? 0 : im->dst_y, im->dst_y + im->h > oh ? oh : im->dst_y + im->h);
    for (int y = 0; y < im->h; y++) {
        int dy = im->dst_y + y;
        if (dy < 0 || dy >= oh)
            continue;
        uint32_t *row = (uint32_t *)(dst + (size_t)dy * stride);
        const uint8_t *m = im->bitmap + (size_t)y * im->stride;
        for (int x = 0; x < im->w; x++) {
            int dx = im->dst_x + x;
            if (dx < 0 || dx >= ow || !m[x])
                continue;
            row[dx] = blend_px(row[dx], &col, (m[x] * opacity + 127) / 255);
        }
    }
}

/* Text subtitles at `pts_us` over the frame: libass lays them out on the
 * whole output, the bars included (below a wide film's picture). Returns
 * whether anything was drawn. */
static int draw_ass(tav *t, uint8_t *dst, int stride, int64_t pts_us, int x0, int y0, int w, int h, int transfer) {
    const AVFrame *f = t->vlast;
    int key[6] = {t->out_w, t->out_h, x0, y0, f->width, f->height};
    if (memcmp(key, t->ass_key, sizeof key)) {
        memcpy(t->ass_key, key, sizeof key);
        ass_set_frame_size(t->assr, t->out_w, t->out_h);
        ass_set_storage_size(t->assr, f->width, f->height);
        ass_set_margins(t->assr, y0, t->out_h - y0 - h, x0, t->out_w - x0 - w);
        ass_set_use_margins(t->assr, 1);
    }
    int drew = 0;
    for (ASS_Image *im = ass_render_frame(t->assr, t->asst, pts_us / 1000, NULL); im; im = im->next) {
        blend_ass(dst, stride, t->out_w, t->out_h, im, transfer, 0);
        drew = 1;
    }
    return drew;
}

/* Picture subtitles showing at `pts_us`, scaled from their canvas (the
 * disc's frame, usually the video's size) onto the picture. */
static int draw_bitmaps_to(tav *t, uint8_t *dst, int stride, int64_t pts_us, int x0, int y0, int w, int h, int transfer, int layer);

static int draw_bitmaps(tav *t, uint8_t *dst, int stride, int64_t pts_us, int x0, int y0, int w, int h, int transfer) {
    return draw_bitmaps_to(t, dst, stride, pts_us, x0, y0, w, h, transfer, 0);
}

/* Picture subtitles no longer shown at `pts_us` go. */
static void bsubs_expire(tav *t, int64_t pts_us) {
    int keep = 0;
    for (int i = 0; i < t->nbsubs; i++) {
        if (t->bsubs[i].end_us <= pts_us)
            avsubtitle_free(&t->bsubs[i].sub);
        else
            t->bsubs[keep++] = t->bsubs[i];
    }
    t->nbsubs = keep;
}

static int draw_bitmaps_to(tav *t, uint8_t *dst, int stride, int64_t pts_us, int x0, int y0, int w, int h, int transfer, int layer) {
    /* Gone for good: before the shown frame. */
    bsubs_expire(t, pts_us);
    int cw = t->sdec->width > 0 ? t->sdec->width : t->vlast->width;
    int ch = t->sdec->height > 0 ? t->sdec->height : t->vlast->height;
    if (cw <= 0 || ch <= 0)
        return 0;
    int drew = 0;
    for (int i = 0; i < t->nbsubs; i++) {
        struct bsub *b = &t->bsubs[i];
        if (b->start_us > pts_us)
            continue;
        for (unsigned n = 0; n < b->sub.num_rects; n++) {
            const AVSubtitleRect *r = b->sub.rects[n];
            if (r->type != SUBTITLE_BITMAP || r->w <= 0 || r->h <= 0 || !r->data[1])
                continue;
            const uint32_t *pal = (const uint32_t *)r->data[1];
            /* Its colours in the output's format (r->nb_colors of them). */
            struct subcol cols[256];
            int ncol = r->nb_colors > 0 && r->nb_colors <= 256 ? r->nb_colors : 256;
            for (int i = 0; i < ncol; i++)
                cols[i] = sub_colour(transfer, layer, (int)(pal[i] >> 16) & 255, (int)(pal[i] >> 8) & 255, (int)pal[i] & 255);
            int dx0 = x0 + (int)((int64_t)r->x * w / cw), dy0 = y0 + (int)((int64_t)r->y * h / ch);
            int dw = (int)((int64_t)r->w * w / cw), dh = (int)((int64_t)r->h * h / ch);
            drawn_rows(dy0 < 0 ? 0 : dy0, dy0 + dh > t->out_h ? t->out_h : dy0 + dh);
            for (int y = 0; y < dh; y++) {
                int oy = dy0 + y;
                if (oy < 0 || oy >= t->out_h)
                    continue;
                const uint8_t *src = r->data[0] + (size_t)(y * r->h / dh) * r->linesize[0];
                uint32_t *row = (uint32_t *)(dst + (size_t)oy * stride);
                for (int x = 0; x < dw; x++) {
                    int ox = dx0 + x;
                    if (ox < 0 || ox >= t->out_w)
                        continue;
                    int idx = src[x * r->w / dw];
                    int a = idx < ncol ? (int)(pal[idx] >> 24) : 0;
                    if (!a)
                        continue;
                    row[ox] = blend_px(row[ox], &cols[idx], a);
                    drew = 1;
                }
            }
        }
    }
    return drew;
}

/* A frame's transfer as tav_info.transfer: 1 PQ, 2 HLG, 0 SDR. */
static int frame_transfer(tav *t, const AVFrame *f) {
    enum AVColorTransferCharacteristic trc = f->color_trc;
    if (trc == AVCOL_TRC_UNSPECIFIED && t->vi >= 0)
        trc = t->fmt->streams[t->vi]->codecpar->color_trc;
    return trc == AVCOL_TRC_SMPTE2084 ? TONE_PQ : trc == AVCOL_TRC_ARIB_STD_B67 ? TONE_HLG : 0;
}

/* The content's peak brightness in nits: MaxCLL, else the mastering
 * display's peak, from the frame (HEVC SEI) or the stream (Matroska, MP4);
 * the last seen is kept (SEI often comes with keyframes only), 1000 until
 * then. */
static double content_peak(tav *t, const AVFrame *f) {
    const AVFrameSideData *sd = av_frame_get_side_data(f, AV_FRAME_DATA_CONTENT_LIGHT_LEVEL);
    if (sd && ((const AVContentLightMetadata *)sd->data)->MaxCLL)
        return t->hdr_peak = ((const AVContentLightMetadata *)sd->data)->MaxCLL;
    sd = av_frame_get_side_data(f, AV_FRAME_DATA_MASTERING_DISPLAY_METADATA);
    if (sd && ((const AVMasteringDisplayMetadata *)sd->data)->has_luminance)
        return t->hdr_peak = av_q2d(((const AVMasteringDisplayMetadata *)sd->data)->max_luminance);
    if (t->hdr_peak > 0)
        return t->hdr_peak;
    const AVCodecParameters *p = t->fmt->streams[t->vi]->codecpar;
    const AVPacketSideData *psd = av_packet_side_data_get(p->coded_side_data, p->nb_coded_side_data, AV_PKT_DATA_CONTENT_LIGHT_LEVEL);
    if (psd && ((const AVContentLightMetadata *)psd->data)->MaxCLL)
        return t->hdr_peak = ((const AVContentLightMetadata *)psd->data)->MaxCLL;
    psd = av_packet_side_data_get(p->coded_side_data, p->nb_coded_side_data, AV_PKT_DATA_MASTERING_DISPLAY_METADATA);
    if (psd && ((const AVMasteringDisplayMetadata *)psd->data)->has_luminance)
        return t->hdr_peak = av_q2d(((const AVMasteringDisplayMetadata *)psd->data)->max_luminance);
    return t->hdr_peak = 1000;
}

void tav_set_tone_mapping(tav *t, int profile) {
    t->tone_profile = profile;
}

void tav_set_hdr_output(tav *t, int transfer) {
    t->out_transfer = transfer == TONE_PQ || transfer == TONE_HLG ? transfer : 0;
    /* In HDR, nothing to tone-map: the GPU's surfaces for it can go (those
     * still on screen are kept by their frames). */
    if (t->out_transfer)
        vpp_free(t);
}

static void no_free(void *opaque, uint8_t *data) {
    (void)opaque;
    (void)data;
}

/* Where the picture goes in the output: as large as fits, keeping its
 * shape (sample aspect included), centred; black bars fill the rest. */
static void fit_picture(const tav *t, const AVFrame *f, int *x0, int *y0, int *w, int *h) {
    AVRational sar = f->sample_aspect_ratio.num ? f->sample_aspect_ratio : (AVRational){1, 1};
    /* The visible picture (a GPU frame may keep a left or top crop). */
    int fw = f->width - (int)(f->crop_left + f->crop_right), fh = f->height - (int)(f->crop_top + f->crop_bottom);
    double aspect = (double)fw * sar.num / ((double)fh * sar.den);
    *w = t->out_w;
    *h = (int)(t->out_w / aspect + 0.5);
    if (*h > t->out_h) {
        *h = t->out_h;
        *w = (int)(t->out_h * aspect + 0.5);
    }
    *w &= ~1;
    *h &= ~1;
    *x0 = (t->out_w - *w) / 2;
    *y0 = (t->out_h - *h) / 2;
}

/* ------------------------------------------------- display planes ---- */

#ifdef TAV_VAAPI
/* The table index of the surface behind a VAAPI frame, exporting it as a
 * DMA-BUF the first time it is seen; <0 if it can't be. A new surface pool
 * (the decoder started again: new size, new stream) empties the table. */
static int plane_surface(tav *t, const AVFrame *f, char *why, int whylen) {
    AVHWFramesContext *fc = (AVHWFramesContext *)f->hw_frames_ctx->data;
    if (!t->gpool || t->gpool->data != f->hw_frames_ctx->data) {
        gsurf_clear(t);
        if (!(t->gpool = av_buffer_ref(f->hw_frames_ctx))) {
            snprintf(why, whylen, "out of memory");
            return -1;
        }
    }
    VASurfaceID id = (VASurfaceID)(uintptr_t)f->data[3];
    for (int i = 0; i < t->ngsurf; i++)
        if (t->gid[i] == id)
            return i;
    if (t->ngsurf == TAV_MAX_SURFACES) {
        snprintf(why, whylen, "more than %d decoder surfaces", TAV_MAX_SURFACES);
        return -1;
    }
    VADisplay dpy = ((AVVAAPIDeviceContext *)fc->device_ctx->hwctx)->display;
    VADRMPRIMESurfaceDescriptor d;
    VAStatus st = vaExportSurfaceHandle(dpy, id, VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                                        VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_COMPOSED_LAYERS, &d);
    if (st != VA_STATUS_SUCCESS) {
        snprintf(why, whylen, "the driver can't export its surfaces (%s)", vaErrorStr(st));
        return -1;
    }
    if (d.num_objects != 1 || d.num_layers != 1 || d.layers[0].num_planes > 4) {
        for (uint32_t i = 0; i < d.num_objects; i++)
            close(d.objects[i].fd);
        snprintf(why, whylen, "surfaces in %u buffers, %u layers", d.num_objects, d.num_layers);
        return -1;
    }
    tav_surface *s = &t->gsurf[t->ngsurf];
    memset(s, 0, sizeof *s);
    s->fd = d.objects[0].fd;
    s->width = d.width;
    s->height = d.height;
    s->fourcc = d.layers[0].drm_format;
    s->modifier = d.objects[0].drm_format_modifier;
    s->planes = d.layers[0].num_planes;
    for (uint32_t p = 0; p < s->planes; p++) {
        s->offset[p] = d.layers[0].offset[p];
        s->pitch[p] = d.layers[0].pitch[p];
    }
    t->gid[t->ngsurf] = id;
    return t->ngsurf++;
}
#endif

/* ------------------------------------------ tone mapping on the GPU ---- */

static const char *tone_names[] = {"Natural", "Bright", "Filmic", "Reference"};

static int tone_profile(const tav *t) {
    return t->tone_profile >= 0 && t->tone_profile <= 3 ? t->tone_profile : TONE_NATURAL;
}

static void vpp_free(tav *t) {
#ifdef TAV_VAAPI
    if (t->vpp_state == 1 && t->hw) {
        VADisplay dpy = ((AVVAAPIDeviceContext *)((AVHWDeviceContext *)t->hw->data)->hwctx)->display;
        vaDestroyContext(dpy, t->vpp_context);
        vaDestroyConfig(dpy, t->vpp_config);
    }
#endif
    av_buffer_unref(&t->vpp_frames);
    if (t->vpp_state == 1)
        t->vpp_state = 0;
}

#ifdef TAV_VAAPI
/* The GPU gives up on tone mapping for the rest of the title: frames are
 * tone-mapped by the CPU from now on, and the information panel says why. */
static int vpp_fail(tav *t, const char *what, VAStatus st) {
    vpp_free(t);
    t->vpp_state = -1;
    if (st != VA_STATUS_SUCCESS)
        snprintf(t->vpp_why, sizeof t->vpp_why, "the GPU can't tone-map: %s (%s)", what, vaErrorStr(st));
    else
        snprintf(t->vpp_why, sizeof t->vpp_why, "the GPU can't tone-map: %s", what);
    return -1;
}

/* A video processing context for w x h frames, with the driver's HDR to
 * SDR tone mapping (Intel's iHD has it; Mesa's drivers don't), and a pool
 * of NV12 surfaces for what it makes. 0 when ready. */
static int vpp_setup(tav *t, const AVFrame *f, int w, int h) {
    if (t->vpp_state == -1)
        return -1;
    if (t->vpp_state == 1 && t->vpp_w == w && t->vpp_h == h)
        return 0;
    vpp_free(t);
    AVHWFramesContext *fc = (AVHWFramesContext *)f->hw_frames_ctx->data;
    VADisplay dpy = ((AVVAAPIDeviceContext *)fc->device_ctx->hwctx)->display;
    VAConfigID config;
    VAContextID context;
    VAStatus st = vaCreateConfig(dpy, VAProfileNone, VAEntrypointVideoProc, NULL, 0, &config);
    if (st != VA_STATUS_SUCCESS)
        return vpp_fail(t, "no video processing", st);
    st = vaCreateContext(dpy, config, w, h, VA_PROGRESSIVE, NULL, 0, &context);
    if (st != VA_STATUS_SUCCESS) {
        vaDestroyConfig(dpy, config);
        return vpp_fail(t, "no video processing", st);
    }
    t->vpp_config = config;
    t->vpp_context = context;
    t->vpp_state = 1; /* so that vpp_free destroys them from here on */
    VAProcFilterType filters[VAProcFilterCount];
    unsigned int nf = VAProcFilterCount;
    st = vaQueryVideoProcFilters(dpy, context, filters, &nf);
    int has = 0;
    for (unsigned int i = 0; st == VA_STATUS_SUCCESS && i < nf; i++)
        has |= filters[i] == VAProcFilterHighDynamicRangeToneMapping;
    if (!has)
        return vpp_fail(t, "the driver has no HDR tone mapping", VA_STATUS_SUCCESS);
    VAProcFilterCapHighDynamicRange caps[VAProcHighDynamicRangeMetadataTypeCount];
    unsigned int nc = VAProcHighDynamicRangeMetadataTypeCount;
    st = vaQueryVideoProcFilterCaps(dpy, context, VAProcFilterHighDynamicRangeToneMapping, caps, &nc);
    has = 0;
    for (unsigned int i = 0; st == VA_STATUS_SUCCESS && i < nc; i++)
        has |= caps[i].metadata_type == VAProcHighDynamicRangeMetadataHDR10 && (caps[i].caps_flag & VA_TONE_MAPPING_HDR_TO_SDR);
    if (!has)
        return vpp_fail(t, "the driver has no HDR10 to SDR tone mapping", st);
    /* Surfaces made as needed and reused (a pool that grows to what the
     * plane holds at once), each exported once like the decoder's. */
    t->vpp_frames = av_hwframe_ctx_alloc(fc->device_ref);
    if (!t->vpp_frames)
        return vpp_fail(t, "out of memory", VA_STATUS_SUCCESS);
    AVHWFramesContext *out = (AVHWFramesContext *)t->vpp_frames->data;
    out->format = AV_PIX_FMT_VAAPI;
    out->sw_format = AV_PIX_FMT_NV12;
    out->width = w;
    out->height = h;
    out->initial_pool_size = 0;
    if (av_hwframe_ctx_init(t->vpp_frames) < 0)
        return vpp_fail(t, "no NV12 surfaces", VA_STATUS_SUCCESS);
    t->vpp_w = w;
    t->vpp_h = h;
    return 0;
}

/* The content's mastering display: from the frame (HEVC SEI), the stream
 * (Matroska, MP4) or the first frame's SEI; NULL if none. */
static const AVMasteringDisplayMetadata *mastering(const tav *t, const AVFrame *f) {
    const AVFrameSideData *sd = av_frame_get_side_data(f, AV_FRAME_DATA_MASTERING_DISPLAY_METADATA);
    if (sd)
        return (const void *)sd->data;
    const AVCodecParameters *p = t->fmt->streams[t->vi]->codecpar;
    const AVPacketSideData *psd = av_packet_side_data_get(p->coded_side_data, p->nb_coded_side_data, AV_PKT_DATA_MASTERING_DISPLAY_METADATA);
    if (psd)
        return (const void *)psd->data;
    return t->has_first_md ? &t->first_md : NULL;
}

/* VA-API's chroma siting for a frame's. */
static uint8_t va_siting(enum AVChromaLocation loc) {
    switch (loc) {
    case AVCHROMA_LOC_LEFT:
        return VA_CHROMA_SITING_VERTICAL_CENTER | VA_CHROMA_SITING_HORIZONTAL_LEFT;
    case AVCHROMA_LOC_CENTER:
        return VA_CHROMA_SITING_VERTICAL_CENTER | VA_CHROMA_SITING_HORIZONTAL_CENTER;
    case AVCHROMA_LOC_TOPLEFT:
        return VA_CHROMA_SITING_VERTICAL_TOP | VA_CHROMA_SITING_HORIZONTAL_LEFT;
    case AVCHROMA_LOC_TOP:
        return VA_CHROMA_SITING_VERTICAL_TOP | VA_CHROMA_SITING_HORIZONTAL_CENTER;
    default:
        return VA_CHROMA_SITING_UNKNOWN;
    }
}

/* The last frame (HDR10, on the GPU) tone-mapped into a new NV12 BT.709
 * surface by the GPU: a frame of `vpp_frames`, or NULL (`why` says why;
 * the GPU is then given up on, see vpp_fail). The driver's curve maps the
 * content's peak brightness (content_peak, as the CPU's curves) to SDR
 * white; it is told through the frame's HDR10 metadata. */
static AVFrame *vpp_tone_map(tav *t, const AVFrame *f, double peak, char *why, int whylen) {
    int w = f->width - (int)(f->crop_left + f->crop_right);
    int h = f->height - (int)(f->crop_top + f->crop_bottom);
    AVFrame *out = NULL;
    if (vpp_setup(t, f, w, h) < 0)
        goto fail;
    out = av_frame_alloc();
    if (!out || av_hwframe_get_buffer(t->vpp_frames, out, 0) < 0) {
        vpp_fail(t, "no free NV12 surface", VA_STATUS_SUCCESS);
        goto fail;
    }
    av_frame_copy_props(out, f);
    out->crop_left = out->crop_right = out->crop_top = out->crop_bottom = 0;
    out->color_primaries = AVCOL_PRI_BT709;
    out->color_trc = AVCOL_TRC_BT709;
    out->colorspace = AVCOL_SPC_BT709;
    out->color_range = AVCOL_RANGE_MPEG;
    av_frame_remove_side_data(out, AV_FRAME_DATA_MASTERING_DISPLAY_METADATA);
    av_frame_remove_side_data(out, AV_FRAME_DATA_CONTENT_LIGHT_LEVEL);

    /* HDR10 metadata in VA-API's units: chromaticity in 0.00002, mastering
     * luminance in 0.0001 nits, primaries in G, B, R order (as HEVC's SEI).
     * The peak is the content's, as the CPU's curves take it. */
    VAHdrMetaDataHDR10 *md = &t->vpp_md;
    memset(md, 0, sizeof *md);
    const AVMasteringDisplayMetadata *m = mastering(t, f);
    if (m && m->has_primaries) {
        static const int order[3] = {1, 2, 0};
        for (int i = 0; i < 3; i++) {
            md->display_primaries_x[i] = (uint16_t)FFMIN(lrint(50000 * av_q2d(m->display_primaries[order[i]][0])), 50000);
            md->display_primaries_y[i] = (uint16_t)FFMIN(lrint(50000 * av_q2d(m->display_primaries[order[i]][1])), 50000);
        }
        md->white_point_x = (uint16_t)FFMIN(lrint(50000 * av_q2d(m->white_point[0])), 50000);
        md->white_point_y = (uint16_t)FFMIN(lrint(50000 * av_q2d(m->white_point[1])), 50000);
    } else {
        /* BT.2020 primaries, D65: what HDR10 is mastered in. */
        static const uint16_t x[3] = {8500, 6550, 35400}, y[3] = {39850, 2300, 14600};
        memcpy(md->display_primaries_x, x, sizeof x);
        memcpy(md->display_primaries_y, y, sizeof y);
        md->white_point_x = 15635;
        md->white_point_y = 16450;
    }
    md->max_display_mastering_luminance = (uint32_t)lrint(peak * 10000);
    md->min_display_mastering_luminance = m && m->has_luminance ? (uint32_t)FFMIN(lrint(av_q2d(m->min_luminance) * 10000), md->max_display_mastering_luminance) : 50;
    md->max_content_light_level = (uint16_t)FFMIN(lrint(peak), 65535);
    const AVFrameSideData *sd = av_frame_get_side_data(f, AV_FRAME_DATA_CONTENT_LIGHT_LEVEL);
    if (sd)
        md->max_pic_average_light_level = (uint16_t)((const AVContentLightMetadata *)sd->data)->MaxFALL;
    else if (t->has_first_cll)
        md->max_pic_average_light_level = (uint16_t)t->first_cll.MaxFALL;

    AVHWFramesContext *fc = (AVHWFramesContext *)f->hw_frames_ctx->data;
    VADisplay dpy = ((AVVAAPIDeviceContext *)fc->device_ctx->hwctx)->display;
    VAProcFilterParameterBufferHDRToneMapping tm = {
        .type = VAProcFilterHighDynamicRangeToneMapping,
        .data = {.metadata_type = VAProcHighDynamicRangeMetadataHDR10, .metadata = md, .metadata_size = sizeof *md},
    };
    VABufferID bufs[2] = {VA_INVALID_ID, VA_INVALID_ID};
    VAStatus st = vaCreateBuffer(dpy, t->vpp_context, VAProcFilterParameterBufferType, sizeof tm, 1, &tm, &bufs[0]);
    if (st != VA_STATUS_SUCCESS) {
        vpp_fail(t, "filter parameters", st);
        goto fail;
    }
    VARectangle region = {(int16_t)f->crop_left, (int16_t)f->crop_top, (uint16_t)w, (uint16_t)h};
    int bt709 = f->color_primaries == AVCOL_PRI_BT709;
    VAProcPipelineParameterBuffer pp = {
        .surface = (VASurfaceID)(uintptr_t)f->data[3],
        .surface_region = &region,
        .surface_color_standard = VAProcColorStandardExplicit,
        .output_region = NULL,
        .output_background_color = 0xff000000,
        .output_color_standard = VAProcColorStandardExplicit,
        .filter_flags = VA_FRAME_PICTURE,
        .filters = &bufs[0],
        .num_filters = 1,
        .input_color_properties = {
            .chroma_sample_location = va_siting(f->chroma_location),
            .color_range = f->color_range == AVCOL_RANGE_JPEG ? VA_SOURCE_RANGE_FULL : VA_SOURCE_RANGE_REDUCED,
            .colour_primaries = bt709 ? AVCOL_PRI_BT709 : AVCOL_PRI_BT2020,
            .transfer_characteristics = AVCOL_TRC_SMPTE2084,
            .matrix_coefficients = f->colorspace == AVCOL_SPC_BT709 ? AVCOL_SPC_BT709 : AVCOL_SPC_BT2020_NCL,
        },
        .output_color_properties = {
            .chroma_sample_location = VA_CHROMA_SITING_VERTICAL_CENTER | VA_CHROMA_SITING_HORIZONTAL_LEFT,
            .color_range = VA_SOURCE_RANGE_REDUCED,
            .colour_primaries = AVCOL_PRI_BT709,
            .transfer_characteristics = AVCOL_TRC_BT709,
            .matrix_coefficients = AVCOL_SPC_BT709,
        },
    };
    st = vaCreateBuffer(dpy, t->vpp_context, VAProcPipelineParameterBufferType, sizeof pp, 1, &pp, &bufs[1]);
    if (st != VA_STATUS_SUCCESS) {
        vaDestroyBuffer(dpy, bufs[0]);
        vpp_fail(t, "pipeline parameters", st);
        goto fail;
    }
    VASurfaceID target = (VASurfaceID)(uintptr_t)out->data[3];
    st = vaBeginPicture(dpy, t->vpp_context, target);
    if (st == VA_STATUS_SUCCESS) {
        VAStatus rs = vaRenderPicture(dpy, t->vpp_context, &bufs[1], 1);
        st = vaEndPicture(dpy, t->vpp_context);
        if (rs != VA_STATUS_SUCCESS)
            st = rs;
    }
    vaDestroyBuffer(dpy, bufs[1]);
    vaDestroyBuffer(dpy, bufs[0]);
    if (st != VA_STATUS_SUCCESS) {
        vpp_fail(t, "processing failed", st);
        goto fail;
    }
    return out;
fail:
    av_frame_free(&out);
    snprintf(why, whylen, "%s", t->vpp_why);
    return NULL;
}
#endif

/* HDR frame `f` for an SDR screen: 0 if the GPU tone-maps it (so it can go
 * on a plane), else 1 and why the CPU must. */
static int gpu_tone_blocker(tav *t, const AVFrame *f, int transfer, char *why, int whylen) {
    (void)f;
    if (transfer != TONE_PQ) {
        snprintf(why, whylen, "HLG tone-mapped by the CPU");
        return 1;
    }
    /* The driver has one curve, close to Natural (BT.2390); the others are
     * the CPU's own. */
    if (tone_profile(t) != TONE_NATURAL) {
        snprintf(why, whylen, "%s tone mapping is done by the CPU", tone_names[tone_profile(t)]);
        return 1;
    }
    if (t->vpp_state == -1) {
        snprintf(why, whylen, "%s", t->vpp_why);
        return 1;
    }
#ifdef TAV_VAAPI
    int w = f->width - (int)(f->crop_left + f->crop_right);
    int h = f->height - (int)(f->crop_top + f->crop_bottom);
    if (vpp_setup(t, f, w, h) < 0) {
        snprintf(why, whylen, "%s", t->vpp_why);
        return 1;
    }
#endif
    return 0;
}

int tav_plane_blocker(tav *t, char *why, int whylen) {
    const AVFrame *f = t->vlast;
#ifndef TAV_VAAPI
    (void)f;
    snprintf(why, whylen, "built without VA-API");
    return 1;
#endif
    if (f->format != AV_PIX_FMT_VAAPI || !f->hw_frames_ctx) {
        snprintf(why, whylen, "decoded in software");
        return 1;
    }
    int transfer = frame_transfer(t, f);
    if (transfer && transfer != t->out_transfer)
        return gpu_tone_blocker(t, f, transfer, why, whylen);
    return 0;
}

void tav_plane_release_one(tav *t, int hold) {
    if (hold >= 0 && hold < TAV_MAX_HELD)
        av_frame_free(&t->held[hold]);
}

int tav_video_plane(tav *t, int hold, tav_plane_frame *pf, char *why, int whylen) {
    AVFrame *f = t->vlast;
    if (!f->width || !t->out_w)
        return AVERROR(EINVAL);
    if (hold < 0 || hold >= TAV_MAX_HELD)
        return AVERROR(EINVAL);
    if (tav_plane_blocker(t, why, whylen))
        return 0;
#ifndef TAV_VAAPI
    (void)pf;
    return 0;
#else
    int transfer = frame_transfer(t, f);
    /* HDR for an SDR screen: tone-mapped by the GPU into a surface of its
     * own, which goes on the plane instead (NV12, BT.709). */
    const AVFrame *dec = f;
    AVFrame *mapped = NULL;
    double peak = 0;
    if (transfer && transfer != t->out_transfer) {
        peak = content_peak(t, f);
        if (!(mapped = vpp_tone_map(t, f, peak, why, whylen)))
            return 0;
        f = mapped;
    }
    int i = plane_surface(t, f, why, whylen);
    if (i < 0) {
        av_frame_free(&mapped);
        return 0;
    }
    /* Decoding (and tone mapping) is done before the screen reads it. */
    VADisplay dpy = ((AVVAAPIDeviceContext *)((AVHWFramesContext *)f->hw_frames_ctx->data)->device_ctx->hwctx)->display;
    vaSyncSurface(dpy, t->gid[i]);
    if (!t->held[hold] && !(t->held[hold] = av_frame_alloc())) {
        av_frame_free(&mapped);
        return AVERROR(ENOMEM);
    }
    av_frame_unref(t->held[hold]);
    int r = av_frame_ref(t->held[hold], f);
    if (r >= 0)
        f = t->held[hold];
    av_frame_free(&mapped);
    if (r < 0)
        return r;
    memset(pf, 0, sizeof *pf);
    pf->surface = i;
    pf->src_x = (int)f->crop_left;
    pf->src_y = (int)f->crop_top;
    /* A GPU frame's right and bottom crop are off its size already (FFmpeg
     * does that for hardware frames); the left and top remain. */
    pf->src_w = f->width - (int)(f->crop_left + f->crop_right);
    pf->src_h = f->height - (int)(f->crop_top + f->crop_bottom);
    fit_picture(t, f, &pf->dst_x, &pf->dst_y, &pf->dst_w, &pf->dst_h);
    switch (f->colorspace) {
    case AVCOL_SPC_BT2020_NCL:
    case AVCOL_SPC_BT2020_CL:
        pf->encoding = 2;
        break;
    case AVCOL_SPC_BT709:
        pf->encoding = 1;
        break;
    case AVCOL_SPC_SMPTE170M:
    case AVCOL_SPC_BT470BG:
        pf->encoding = 0;
        break;
    default:
        pf->encoding = transfer ? 2 : f->height >= 720 ? 1 : 0;
    }
    pf->full_range = f->color_range == AVCOL_RANGE_JPEG;
    t->last_sw_format = ((AVHWFramesContext *)dec->hw_frames_ctx->data)->sw_format;
    if (peak > 0)
        snprintf(t->tone_desc, sizeof t->tone_desc, "%s · PQ peak %.0f nits, on the GPU", tone_names[TONE_NATURAL], peak);
    else
        /* As it is: no tone mapping (the frames before may have had some,
         * converted while the TV was still in SDR). */
        t->tone_desc[0] = 0;
    return 1;
#endif
}

/* ------------------------------------------- subtitles as a layer ---- */

int64_t tav_subtitle_sig(tav *t) {
    if (t->si < 0 || t->vpts_us == AV_NOPTS_VALUE || !t->vlast->width || !t->out_w)
        return 0;
    int64_t pts = t->vpts_us;
    if (t->sbitmap && t->sdec) {
        bsubs_expire(t, pts);
        /* What shows: the subtitles started by now (each has its start). */
        uint64_t h = 1469598103934665603ull;
        int any = 0;
        for (int i = 0; i < t->nbsubs; i++) {
            if (t->bsubs[i].start_us > pts || !t->bsubs[i].sub.num_rects)
                continue;
            h = (h ^ (uint64_t)t->bsubs[i].start_us) * 1099511628211ull;
            h = (h ^ t->bsubs[i].sub.num_rects) * 1099511628211ull;
            any = 1;
        }
        return any ? (int64_t)(h | 1) : 0;
    }
    if (t->asst && t->assr) {
        int x0, y0, w, h;
        fit_picture(t, t->vlast, &x0, &y0, &w, &h);
        const AVFrame *f = t->vlast;
        int key[6] = {t->out_w, t->out_h, x0, y0, f->width, f->height};
        if (memcmp(key, t->ass_key, sizeof key)) {
            memcpy(t->ass_key, key, sizeof key);
            ass_set_frame_size(t->assr, t->out_w, t->out_h);
            ass_set_storage_size(t->assr, f->width, f->height);
            ass_set_margins(t->assr, y0, t->out_h - y0 - h, x0, t->out_w - x0 - w);
            ass_set_use_margins(t->assr, 1);
            t->ass_sig++;
        }
        int change = 0;
        t->ass_imgs = ass_render_frame(t->assr, t->asst, pts / 1000, &change);
        if (change)
            t->ass_sig++;
        return t->ass_imgs ? t->ass_sig : 0;
    }
    return 0;
}

int tav_subtitle_draw(tav *t, uint8_t *dst, int stride, int *y0, int *y1) {
    drawn_y0 = t->out_h;
    drawn_y1 = 0;
    int transfer = frame_transfer(t, t->vlast);
    int drew = 0;
    if (t->sbitmap && t->sdec) {
        int x0, py0, w, h;
        fit_picture(t, t->vlast, &x0, &py0, &w, &h);
        drew = draw_bitmaps_to(t, dst, stride, t->vpts_us, x0, py0, w, h, transfer, 1);
    } else if (t->asst && t->assr) {
        /* The images tav_subtitle_sig had libass lay out. */
        for (ASS_Image *im = t->ass_imgs; im; im = im->next) {
            blend_ass(dst, stride, t->out_w, t->out_h, im, transfer, 1);
            drew = 1;
        }
    }
    *y0 = drew && drawn_y1 > drawn_y0 ? drawn_y0 : 0;
    *y1 = drew && drawn_y1 > drawn_y0 ? drawn_y1 : 0;
    return drew;
}

int tav_plane_surfaces(tav *t, const tav_surface **list, uint64_t *generation) {
    *list = t->gsurf;
    *generation = t->ggen;
    return t->ngsurf;
}

int tav_video(tav *t, uint8_t *dst, int stride) {
    if (!t->vlast->width || !t->out_w)
        return -1;
    AVFrame *f = shown_frame(t);
    if (!f)
        return -1;
    int x0, y0, w, h;
    fit_picture(t, f, &x0, &y0, &w, &h);
    int transfer = frame_transfer(t, f);
    /* In the TV's own HDR signal: as it is, 10-bit, straight from swscale.
     * Other HDR: RGB48 for the tone mapper. SDR: BGRX. */
    int deep = transfer && transfer == t->out_transfer;
    enum AVPixelFormat fmt = deep ? AV_PIX_FMT_X2RGB10LE : transfer ? AV_PIX_FMT_RGB48LE : AV_PIX_FMT_BGR0;
    struct SwsContext *sws = scaler(t, f, w, h, fmt);
    if (!sws)
        return -1;
    /* Black bars (top/bottom, left/right), once per output buffer while
     * the geometry stays the same. */
    int bar_key[3] = {w, h, stride};
    if (memcmp(bar_key, t->bar_key, sizeof bar_key)) {
        memcpy(t->bar_key, bar_key, sizeof bar_key);
        t->nbarred = 0;
    }
    int barred = 0;
    for (int i = 0; i < t->nbarred; i++)
        barred |= t->barred[i] == dst;
    if (!barred) {
        for (int y = 0; y < t->out_h; y++) {
            uint32_t *row = (uint32_t *)(dst + (size_t)y * stride);
            if (y < y0 || y >= y0 + h) {
                memset(row, 0, (size_t)t->out_w * 4);
            } else {
                memset(row, 0, (size_t)x0 * 4);
                memset(row + x0 + w, 0, (size_t)(t->out_w - x0 - w) * 4);
            }
        }
        if (t->nbarred < (int)(sizeof t->barred / sizeof t->barred[0]))
            t->barred[t->nbarred++] = dst;
    }
    /* The picture, straight into `dst`: a frame that wraps it (no copy, no
     * free) so swscale's threaded frame API can write there. */
    AVFrame *out = av_frame_alloc();
    if (!out)
        return -1;
    uint8_t *pic = dst + (size_t)y0 * stride + (size_t)x0 * 4;
    out->width = w;
    out->height = h;
    if (transfer && !deep) {
        /* HDR on an SDR screen: RGB48 first, tone-mapped into `dst` below. */
        size_t need = (size_t)w * h * 6;
        if (need > t->hdr_size) {
            av_free(t->hdr_buf);
            t->hdr_buf = av_malloc(need);
            t->hdr_size = t->hdr_buf ? need : 0;
        }
        if (!t->tm)
            t->tm = tone_new();
        if (!t->hdr_buf || !t->tm) {
            av_frame_free(&out);
            return AVERROR(ENOMEM);
        }
        out->format = AV_PIX_FMT_RGB48LE;
        out->data[0] = (uint8_t *)t->hdr_buf;
        out->linesize[0] = w * 6;
    } else {
        out->format = fmt;
        out->data[0] = pic;
        out->linesize[0] = stride;
    }
    out->buf[0] = av_buffer_create(out->data[0], (size_t)out->linesize[0] * h, no_free, NULL, 0);
    int r = out->buf[0] ? sws_scale_frame(sws, out, f) : AVERROR(ENOMEM);
    av_frame_free(&out);
    if (r < 0)
        return r;
    if (deep) {
        t->tone_desc[0] = 0;
    } else if (transfer) {
        int profile = tone_profile(t);
        double peak = transfer == TONE_HLG ? 1000 : content_peak(t, f);
        int bt2020 = f->color_primaries == AVCOL_PRI_BT2020 ||
                     (f->color_primaries == AVCOL_PRI_UNSPECIFIED && t->fmt->streams[t->vi]->codecpar->color_primaries != AVCOL_PRI_BT709);
        tone_setup(t->tm, profile, transfer, peak, bt2020);
        tone_apply(t->tm, t->hdr_buf, w * 3, pic, stride, w, h);
        snprintf(t->tone_desc, sizeof t->tone_desc, "%s · %s peak %.0f nits", tone_names[profile], transfer == TONE_HLG ? "HLG" : "PQ", peak);
    } else {
        t->tone_desc[0] = 0;
    }
    /* Subtitles over the picture. Where they were drawn (the bars too),
     * this buffer must be cleaned next time it is used. */
    int drew = 0;
    if (t->si >= 0 && t->vpts_us != AV_NOPTS_VALUE) {
        if (t->sbitmap && t->sdec)
            drew = draw_bitmaps(t, dst, stride, t->vpts_us, x0, y0, w, h, deep ? transfer : 0);
        else if (t->asst && t->assr)
            drew = draw_ass(t, dst, stride, t->vpts_us, x0, y0, w, h, deep ? transfer : 0);
    }
    if (drew) {
        for (int i = 0; i < t->nbarred; i++)
            if (t->barred[i] == dst)
                t->barred[i] = t->barred[--t->nbarred];
    }
    return 0;
}

int tav_audio(tav *t, const void **data) {
    if (t->spdif) {
        /* Whole frames of bursts; a part frame waits for the next. */
        size_t fb = (size_t)t->pt_ch * 2, n = t->iec_len / fb;
        if (n * fb > t->abuf_size) {
            av_free(t->abuf);
            t->abuf = av_malloc(n * fb);
            t->abuf_size = t->abuf ? n * fb : 0;
            if (!t->abuf)
                return AVERROR(ENOMEM);
        }
        memcpy(t->abuf, t->iec, n * fb);
        memmove(t->iec, t->iec + n * fb, t->iec_len - n * fb);
        t->iec_len -= n * fb;
        /* All taken: the next packet starts the next burst. */
        if (!t->iec_len)
            t->iec_pts_pending = 1;
        *data = t->abuf;
        return (int)n;
    }
    if (!t->swr)
        return -1;
    int max = swr_get_out_samples(t->swr, t->frame->nb_samples);
    size_t bytes = t->out_bits / 8, need = (size_t)max * t->out_ch * bytes;
    if (need > t->abuf_size) {
        av_free(t->abuf);
        t->abuf = av_malloc(need);
        t->abuf_size = t->abuf ? need : 0;
        if (!t->abuf)
            return AVERROR(ENOMEM);
    }
    uint8_t *out[1] = {t->abuf};
    int n = swr_convert(t->swr, out, max, (const uint8_t **)t->frame->extended_data, t->frame->nb_samples);
    av_frame_unref(t->frame);
    if (n < 0)
        return n;
    if (t->out_ch >= 6 && bytes == 2) {
        int16_t *s = (int16_t *)t->abuf, tmp[8];
        for (int i = 0; i < n; i++, s += t->out_ch) {
            for (int c = 0; c < t->out_ch; c++)
                tmp[c] = s[t->perm[c]];
            memcpy(s, tmp, (size_t)t->out_ch * 2);
        }
    } else if (t->out_ch >= 6) {
        int32_t *s = (int32_t *)t->abuf, tmp[8];
        for (int i = 0; i < n; i++, s += t->out_ch) {
            for (int c = 0; c < t->out_ch; c++)
                tmp[c] = s[t->perm[c]];
            memcpy(s, tmp, (size_t)t->out_ch * 4);
        }
    }
    *data = t->abuf;
    return n;
}

/* MPEG-TS and MPEG-PS have no index: libavformat seeks them by bisecting
 * on timestamps, to just before `ts` but not to a keyframe, so the video
 * after it can't be decoded until the next one (past the end, near it).
 * Look back from `ts` (1 s, then further) for the last video keyframe at or
 * before it, and seek to its bytes. <0 if none was found. */
static int seek_keyframe_unindexed(tav *t, int64_t ts) {
    int64_t found = -1;
    for (int64_t back = 1000000; back <= 16000000 && found < 0; back *= 2) {
        int64_t at = ts - back;
        if (avformat_seek_file(t->fmt, -1, INT64_MIN, at, at, 0) < 0)
            return -1;
        for (int n = 0; n < 100000 && av_read_frame(t->fmt, t->pkt) >= 0; n++) {
            int video = t->pkt->stream_index == t->vi;
            int64_t pts = video ? to_us(t, t->vi, t->pkt->pts != AV_NOPTS_VALUE ? t->pkt->pts : t->pkt->dts) : 0;
            int key = video && (t->pkt->flags & AV_PKT_FLAG_KEY) && t->pkt->pos >= 0;
            int64_t pos = t->pkt->pos;
            av_packet_unref(t->pkt);
            if (!video || pts == AV_NOPTS_VALUE)
                continue;
            if (pts + t->start_us > ts)
                break;
            if (key)
                found = pos;
        }
        if (at <= t->start_us)
            break;
    }
    if (found < 0)
        return -1;
    return avformat_seek_file(t->fmt, -1, found, found, found, AVSEEK_FLAG_BYTE);
}

int tav_seek(tav *t, int64_t us) {
    /* Times handed out are from the file's start; the demuxer's are not. */
    int64_t ts = us + t->start_us;
    int r = -1;
    if (t->vi >= 0 && (t->fmt->iformat->flags & AVFMT_TS_DISCONT))
        r = seek_keyframe_unindexed(t, ts);
    if (r < 0)
        r = avformat_seek_file(t->fmt, -1, INT64_MIN, ts, ts, 0);
    if (r < 0)
        return r;
    if (t->vdec) {
        avcodec_flush_buffers(t->vdec);
        /* Frames before the target are decoded only to get there: those
         * nothing refers to are skipped until near it (preroll_packet).
         * The in-loop filter isn't skipped: reference frames decoded
         * without it would leave their errors in the frames shown. */
        t->vdec->skip_frame = AVDISCARD_NONREF;
        t->skip_until = us;
    }
    if (t->adec)
        avcodec_flush_buffers(t->adec);
    if (t->swr) {
        /* Drop what was buffered for the old position. */
        swr_close(t->swr);
        swr_init(t->swr);
    }
    if (t->spdif)
        pt_open(t); /* a new burst sequence from here */
    if (t->sdec) {
        avcodec_flush_buffers(t->sdec);
        bsubs_clear(t);
        /* Events of an embedded track come back with the packets; a file's
         * are all loaded already. */
        if (t->asst)
            ass_flush_events(t->asst);
    }
    av_frame_unref(t->vlast);
    t->vpts_us = t->apts_us = AV_NOPTS_VALUE;
    t->eof_sent = 0;
    return 0;
}

/* ----------------------------------------------------------- tracks ---- */

static void ass_quiet(int level, const char *fmt, va_list va, void *data) {
    (void)level;
    (void)fmt;
    (void)va;
    (void)data;
}

void tav_set_subtitle_font(tav *t, const char *path) {
    snprintf(t->font, sizeof t->font, "%s", path ? path : "");
}

/* libass, made on first use: the default font, and the fonts the file
 * carries (Matroska attachments) for styled subtitles. */
static int ensure_ass(tav *t) {
    if (t->assr)
        return 0;
    if (!t->ass && !(t->ass = ass_library_init()))
        return AVERROR(ENOMEM);
    ass_set_message_cb(t->ass, ass_quiet, NULL);
    ass_set_extract_fonts(t->ass, 1);
    for (unsigned i = 0; i < t->fmt->nb_streams; i++) {
        AVStream *st = t->fmt->streams[i];
        if (st->codecpar->codec_type != AVMEDIA_TYPE_ATTACHMENT || !st->codecpar->extradata_size)
            continue;
        AVDictionaryEntry *name = av_dict_get(st->metadata, "filename", NULL, 0);
        ass_add_font(t->ass, name ? name->value : "attachment", (const char *)st->codecpar->extradata,
                     st->codecpar->extradata_size);
    }
    if (!(t->assr = ass_renderer_init(t->ass)))
        return AVERROR(ENOMEM);
    /* Without a font file (a desktop), the system's fonts. */
    ass_set_fonts(t->assr, t->font[0] ? t->font : NULL, "sans-serif",
                  t->font[0] ? ASS_FONTPROVIDER_NONE : ASS_FONTPROVIDER_AUTODETECT, NULL, 1);
    return 0;
}

int tav_tracks(tav *t, struct tav_track *out, int max) {
    int n = 0;
    for (unsigned i = 0; i < t->fmt->nb_streams && n < max; i++) {
        AVStream *st = t->fmt->streams[i];
        enum AVMediaType type = st->codecpar->codec_type;
        if (type != AVMEDIA_TYPE_AUDIO && type != AVMEDIA_TYPE_SUBTITLE)
            continue;
        struct tav_track *k = &out[n++];
        memset(k, 0, sizeof *k);
        k->id = (int)i;
        k->type = type == AVMEDIA_TYPE_AUDIO ? TAV_AUDIO : TAV_SUBTITLE;
        snprintf(k->codec, sizeof k->codec, "%s", avcodec_get_name(st->codecpar->codec_id));
        AVDictionaryEntry *e = av_dict_get(st->metadata, "language", NULL, 0);
        if (e)
            snprintf(k->lang, sizeof k->lang, "%s", e->value);
        if ((e = av_dict_get(st->metadata, "title", NULL, 0)))
            snprintf(k->title, sizeof k->title, "%s", e->value);
        k->channels = st->codecpar->ch_layout.nb_channels;
        k->is_default = !!(st->disposition & AV_DISPOSITION_DEFAULT);
        k->forced = !!(st->disposition & AV_DISPOSITION_FORCED);
        k->hearing_impaired = !!(st->disposition & AV_DISPOSITION_HEARING_IMPAIRED);
        const AVCodecDescriptor *d = avcodec_descriptor_get(st->codecpar->codec_id);
        k->bitmap = type == AVMEDIA_TYPE_SUBTITLE && d && (d->props & AV_CODEC_PROP_BITMAP_SUB);
    }
    for (int i = 0; i < t->next && n < max; i++) {
        struct tav_track *k = &out[n++];
        memset(k, 0, sizeof *k);
        k->id = TAV_EXTERNAL + i;
        k->type = TAV_SUBTITLE;
        k->external = 1;
        snprintf(k->codec, sizeof k->codec, "%s", t->ext[i].codec);
        snprintf(k->lang, sizeof k->lang, "%s", t->ext[i].lang);
        snprintf(k->title, sizeof k->title, "%s", t->ext[i].title);
    }
    return n;
}

void tav_selected(tav *t, int *audio, int *subtitle) {
    *audio = t->ai;
    *subtitle = t->si;
}

int tav_select_audio(tav *t, int id) {
    if (id == t->ai)
        return 0;
    if (id < 0 || id >= (int)t->fmt->nb_streams || t->fmt->streams[id]->codecpar->codec_type != AVMEDIA_TYPE_AUDIO)
        return AVERROR(EINVAL);
    AVCodecContext *c = NULL;
    int r = open_decoder(t, id, &c, 0);
    if (r < 0)
        return r;
    avcodec_free_context(&t->adec);
    t->adec = c;
    /* Another stream: passthrough is decided again (tav_set_passthrough). */
    pt_close(t);
    t->pt_mode[0] = 0;
    if (t->ai >= 0)
        t->fmt->streams[t->ai]->discard = AVDISCARD_ALL;
    t->fmt->streams[id]->discard = AVDISCARD_DEFAULT;
    t->ai = id;
    /* Same output as before (the device is open for it). */
    if (t->swr && (r = tav_set_audio_output(t, t->out_rate, t->req_ch, t->out_bits)) < 0)
        return r;
    return 0;
}

int tav_select_subtitle(tav *t, int id) {
    sub_off(t);
    if (id < 0)
        return 0;
    if (id >= TAV_EXTERNAL) {
        int k = id - TAV_EXTERNAL;
        if (k >= t->next)
            return AVERROR(EINVAL);
        int r = ensure_ass(t);
        if (r < 0)
            return r;
        if (!(t->asst = ass_new_track(t->ass)))
            return AVERROR(ENOMEM);
        struct ext_sub *x = &t->ext[k];
        if (x->header)
            ass_process_codec_private(t->asst, x->header, x->header_size);
        for (int e = 0; e < x->nev; e++)
            ass_process_chunk(t->asst, x->ev[e].line, (int)strlen(x->ev[e].line), x->ev[e].start_ms, x->ev[e].dur_ms);
        t->si = id;
        return 0;
    }
    if (id >= (int)t->fmt->nb_streams || t->fmt->streams[id]->codecpar->codec_type != AVMEDIA_TYPE_SUBTITLE)
        return AVERROR(EINVAL);
    AVStream *st = t->fmt->streams[id];
    const AVCodec *codec = avcodec_find_decoder(st->codecpar->codec_id);
    if (!codec)
        return AVERROR_DECODER_NOT_FOUND;
    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c)
        return AVERROR(ENOMEM);
    int r = avcodec_parameters_to_context(c, st->codecpar);
    if (r >= 0) {
        c->pkt_timebase = st->time_base;
        r = avcodec_open2(c, codec, NULL);
    }
    if (r < 0) {
        avcodec_free_context(&c);
        return r;
    }
    t->sdec = c;
    t->sbitmap = !is_text_sub(c);
    if (!t->sbitmap) {
        if ((r = ensure_ass(t)) < 0 || !(t->asst = ass_new_track(t->ass))) {
            sub_off(t);
            return r < 0 ? r : AVERROR(ENOMEM);
        }
        if (c->subtitle_header)
            ass_process_codec_private(t->asst, (const char *)c->subtitle_header, c->subtitle_header_size);
    }
    st->discard = AVDISCARD_DEFAULT;
    t->si = id;
    return 0;
}

int tav_add_subtitle_file(tav *t, const char *path, const char *lang, const char *title, char *err, int errlen) {
    AVFormatContext *f = NULL;
    AVCodecContext *c = NULL;
    AVPacket *pkt = av_packet_alloc();
    struct ext_sub x = {0};
    int r = pkt ? avformat_open_input(&f, path, NULL, NULL) : AVERROR(ENOMEM);
    if (r < 0)
        goto done;
    if ((r = avformat_find_stream_info(f, NULL)) < 0)
        goto done;
    int idx = av_find_best_stream(f, AVMEDIA_TYPE_SUBTITLE, -1, -1, NULL, 0);
    if ((r = idx) < 0)
        goto done;
    AVStream *st = f->streams[idx];
    const AVCodec *codec = avcodec_find_decoder(st->codecpar->codec_id);
    if (!codec) {
        r = AVERROR_DECODER_NOT_FOUND;
        goto done;
    }
    if (!(c = avcodec_alloc_context3(codec))) {
        r = AVERROR(ENOMEM);
        goto done;
    }
    if ((r = avcodec_parameters_to_context(c, st->codecpar)) < 0)
        goto done;
    c->pkt_timebase = st->time_base;
    if ((r = avcodec_open2(c, codec, NULL)) < 0)
        goto done;
    if (!is_text_sub(c)) {
        r = AVERROR_PATCHWELCOME; /* picture subtitle files (.sup, .sub) */
        goto done;
    }
    snprintf(x.lang, sizeof x.lang, "%s", lang ? lang : "");
    snprintf(x.title, sizeof x.title, "%s", title ? title : "");
    snprintf(x.codec, sizeof x.codec, "%s", codec->name);
    if (c->subtitle_header && c->subtitle_header_size > 0) {
        x.header = malloc(c->subtitle_header_size);
        if (x.header) {
            memcpy(x.header, c->subtitle_header, c->subtitle_header_size);
            x.header_size = c->subtitle_header_size;
        }
    }
    while (av_read_frame(f, pkt) >= 0) {
        AVSubtitle sub;
        int got = 0;
        if (pkt->stream_index == idx && avcodec_decode_subtitle2(c, &sub, &got, pkt) >= 0 && got) {
            long long start = (sub.pts != AV_NOPTS_VALUE ? sub.pts / 1000 : 0) + sub.start_display_time;
            long long dur = (long long)sub.end_display_time - sub.start_display_time;
            if (dur <= 0 && pkt->duration > 0)
                dur = av_rescale_q(pkt->duration, st->time_base, (AVRational){1, 1000});
            for (unsigned i = 0; i < sub.num_rects; i++) {
                if (!sub.rects[i]->ass)
                    continue;
                struct ext_event *ev = realloc(x.ev, sizeof *ev * (x.nev + 1));
                if (!ev)
                    break;
                x.ev = ev;
                x.ev[x.nev++] = (struct ext_event){strdup(sub.rects[i]->ass), start, dur > 0 ? dur : 5000};
            }
            avsubtitle_free(&sub);
        }
        av_packet_unref(pkt);
    }
    struct ext_sub *all = realloc(t->ext, sizeof *all * (t->next + 1));
    if (!all) {
        r = AVERROR(ENOMEM);
        goto done;
    }
    t->ext = all;
    t->ext[t->next] = x;
    memset(&x, 0, sizeof x);
    r = TAV_EXTERNAL + t->next++;
done:
    if (r < 0)
        err_str(r, err, errlen);
    for (int e = 0; e < x.nev; e++)
        free(x.ev[e].line);
    free(x.ev);
    free(x.header);
    avcodec_free_context(&c);
    avformat_close_input(&f);
    av_packet_free(&pkt);
    return r;
}

/* ------------------------------------------------------------- ALSA ---- */

struct tav_pcm {
    snd_pcm_t *pcm;
    int rate, channels, bytes;
    /* Passthrough: the card and IEC958 control set to non-audio, and the
     * status it had, put back on close. */
    int iec_card, iec_index;
    unsigned char iec_old[4];
};

/* Set an HDMI/S/PDIF output's channel status ("IEC958 Playback Default"
 * `index` of card `card`); the previous one into `old`. */
static int set_iec958(int card, int index, const unsigned char aes[4], unsigned char old[4]) {
    char name[16];
    snprintf(name, sizeof name, "hw:%d", card);
    snd_ctl_t *ctl;
    int r = snd_ctl_open(&ctl, name, 0);
    if (r < 0)
        return r;
    snd_ctl_elem_id_t *id;
    snd_ctl_elem_id_alloca(&id);
    snd_ctl_elem_id_set_interface(id, SND_CTL_ELEM_IFACE_MIXER);
    snd_ctl_elem_id_set_name(id, SND_CTL_NAME_IEC958("", PLAYBACK, DEFAULT));
    snd_ctl_elem_id_set_index(id, (unsigned)index);
    snd_ctl_elem_value_t *v;
    snd_ctl_elem_value_alloca(&v);
    snd_ctl_elem_value_set_id(v, id);
    r = snd_ctl_elem_read(ctl, v);
    if (r >= 0) {
        snd_aes_iec958_t iec;
        snd_ctl_elem_value_get_iec958(v, &iec);
        if (old)
            memcpy(old, iec.status, 4);
        memcpy(iec.status, aes, 4);
        snd_ctl_elem_value_set_iec958(v, &iec);
        r = snd_ctl_elem_write(ctl, v);
    }
    snd_ctl_close(ctl);
    return r;
}

tav_pcm *tav_pcm_open_iec(int card, int device, int ctl_index, int rate, int channels, char *err, int errlen) {
    /* Non-audio (the receiver decodes), consumer, rate as sent: 768 kHz
     * for 8-channel high bit rate. */
    unsigned char fs;
    switch (channels == 8 ? 768000 : rate) {
    case 32000: fs = IEC958_AES3_CON_FS_32000; break;
    case 44100: fs = IEC958_AES3_CON_FS_44100; break;
    case 88200: fs = IEC958_AES3_CON_FS_88200; break;
    case 96000: fs = IEC958_AES3_CON_FS_96000; break;
    case 176400: fs = IEC958_AES3_CON_FS_176400; break;
    case 192000: fs = IEC958_AES3_CON_FS_192000; break;
    case 768000: fs = 0x09; break; /* IEC958_AES3_CON_FS_768000 */
    default: fs = IEC958_AES3_CON_FS_48000;
    }
    unsigned char aes[4] = {IEC958_AES0_NONAUDIO | IEC958_AES0_CON_NOT_COPYRIGHT,
                            IEC958_AES1_CON_ORIGINAL | IEC958_AES1_CON_PCM_CODER, 0, fs};
    unsigned char old[4];
    int r = set_iec958(card, ctl_index, aes, old);
    if (r < 0) {
        snprintf(err, errlen, "can't mark the output as non-audio: %s", snd_strerror(r));
        return NULL;
    }
    char dev[32];
    snprintf(dev, sizeof dev, "hw:%d,%d", card, device);
    /* Bit exact: hw, S16_LE, no conversion. */
    tav_pcm *p = tav_pcm_open(dev, rate, channels, 16, err, errlen);
    if (!p) {
        set_iec958(card, ctl_index, old, NULL);
        return NULL;
    }
    p->iec_card = card;
    p->iec_index = ctl_index;
    memcpy(p->iec_old, old, 4);
    return p;
}

static tav_pcm *pcm_open(const char *dev, int rate, int channels, int bits, int flags, unsigned latency_us, char *err, int errlen) {
    snd_pcm_t *pcm;
    int r = snd_pcm_open(&pcm, dev, SND_PCM_STREAM_PLAYBACK, flags);
    if (r < 0) {
        snprintf(err, errlen, "%s", snd_strerror(r));
        return NULL;
    }
    r = snd_pcm_set_params(pcm, bits > 16 ? SND_PCM_FORMAT_S32_LE : SND_PCM_FORMAT_S16_LE, SND_PCM_ACCESS_RW_INTERLEAVED,
                           channels, rate, 1, latency_us);
    if (r < 0) {
        snprintf(err, errlen, "%s", snd_strerror(r));
        snd_pcm_close(pcm);
        return NULL;
    }
    struct tav_pcm *p = calloc(1, sizeof *p);
    if (!p) {
        snprintf(err, errlen, "out of memory");
        snd_pcm_close(pcm);
        return NULL;
    }
    p->pcm = pcm;
    p->rate = rate;
    p->channels = channels;
    p->bytes = bits > 16 ? 4 : 2;
    p->iec_card = -1;
    return p;
}

tav_pcm *tav_pcm_open(const char *dev, int rate, int channels, int bits, char *err, int errlen) {
    /* 200 ms for file playback to ride over a slow decode. */
    return pcm_open(dev, rate, channels, bits, 0, 200000, err, errlen);
}

tav_pcm *tav_pcm_open_live(const char *dev, int rate, int channels, int bits,
                           unsigned latency_us, char *err, int errlen) {
    return pcm_open(dev, rate, channels, bits, SND_PCM_NONBLOCK, latency_us, err, errlen);
}

int tav_pcm_write_live(tav_pcm *p, const void *samples, int frames) {
    snd_pcm_sframes_t n = snd_pcm_writei(p->pcm, samples, frames);
    if (n == -EAGAIN)
        return 0;
    if (n == -EPIPE) {
        int r = snd_pcm_prepare(p->pcm);
        return r < 0 ? r : 0;
    }
    return (int)n;
}

int tav_pcm_write(tav_pcm *p, const void *samples, int frames) {
    const uint8_t *data = samples;
    while (frames > 0) {
        snd_pcm_sframes_t n = snd_pcm_writei(p->pcm, data, frames);
        if (n < 0) {
            n = snd_pcm_recover(p->pcm, (int)n, 1);
            if (n < 0)
                return (int)n;
            continue;
        }
        data += (size_t)n * p->channels * p->bytes;
        frames -= (int)n;
    }
    return 0;
}

int64_t tav_pcm_delay_us(tav_pcm *p) {
    snd_pcm_sframes_t d = 0;
    if (snd_pcm_delay(p->pcm, &d) < 0 || d < 0)
        return 0;
    return (int64_t)d * 1000000 / p->rate;
}

void tav_pcm_drop(tav_pcm *p) {
    snd_pcm_drop(p->pcm);
    snd_pcm_prepare(p->pcm);
}

void tav_pcm_drain(tav_pcm *p) {
    snd_pcm_drain(p->pcm);
}

void tav_pcm_close(tav_pcm *p) {
    if (!p)
        return;
    snd_pcm_close(p->pcm);
    if (p->iec_card >= 0)
        set_iec958(p->iec_card, p->iec_index, p->iec_old, NULL);
    free(p);
}

void tav_strerror(int e, char *buf, int len) {
    av_strerror(e, buf, len);
}
