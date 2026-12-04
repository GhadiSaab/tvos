/* Capture conversion and short, nonblocking PCM capture. Keep FFmpeg and
 * ALSA layouts on this side of the Rust FFI, as in tav.c. */
#include <alsa/asoundlib.h>
#include <libavcodec/avcodec.h>
#include <libavutil/imgutils.h>
#include <libavutil/opt.h>
#include <libswscale/swscale.h>
#include <linux/videodev2.h>

struct live_video {
    AVCodecContext *decoder;
    AVPacket *packet;
    AVFrame *frame;
    struct SwsContext *scale;
    int key[8];
    int width, height, format, matrix, full_range;
};

void tav_live_video_close(struct live_video *v)
{
    if (!v)
        return;
    avcodec_free_context(&v->decoder);
    av_packet_free(&v->packet);
    av_frame_free(&v->frame);
    sws_freeContext(v->scale);
    free(v);
}

struct live_video *tav_live_video_open(int format, int width, int height,
                                      unsigned colorspace, unsigned encoding, unsigned quantization)
{
    struct live_video *v = calloc(1, sizeof(*v));
    if (!v)
        return NULL;
    v->width = width;
    v->height = height;
    v->frame = av_frame_alloc();
    if (!v->frame)
        goto fail;
    if (format == 1) { /* MJPG */
        const AVCodec *codec = avcodec_find_decoder(AV_CODEC_ID_MJPEG);
        if (!codec)
            goto fail;
        v->decoder = avcodec_alloc_context3(codec);
        v->packet = av_packet_alloc();
        if (!v->decoder || !v->packet)
            goto fail;
        v->decoder->max_pixels = 4096 * 2160;
        v->decoder->thread_count = 1; /* independent JPEGs, no frame delay */
        if (avcodec_open2(v->decoder, codec, NULL) < 0)
            goto fail;
        return v;
    }

    switch (format) {
    case 0: v->format = AV_PIX_FMT_NV12; break;
    case 2: v->format = AV_PIX_FMT_YUYV422; break;
    case 3: v->format = AV_PIX_FMT_RGB24; break;
    case 4: v->format = AV_PIX_FMT_BGR0; break;
    default: goto fail;
    }
    v->frame->width = width;
    v->frame->height = height;
    v->frame->format = v->format;
    if (av_frame_get_buffer(v->frame, 32) < 0)
        goto fail;
    if (colorspace == V4L2_COLORSPACE_DEFAULT)
        colorspace = height >= 720 ? V4L2_COLORSPACE_REC709 : V4L2_COLORSPACE_SMPTE170M;
    if (!encoding)
        encoding = V4L2_MAP_YCBCR_ENC_DEFAULT(colorspace);
    switch (encoding) {
    case V4L2_YCBCR_ENC_709:
    case V4L2_YCBCR_ENC_XV709:
        v->matrix = SWS_CS_ITU709;
        break;
    case V4L2_YCBCR_ENC_BT2020:
    case V4L2_YCBCR_ENC_BT2020_CONST_LUM:
        v->matrix = SWS_CS_BT2020;
        break;
    case V4L2_YCBCR_ENC_SMPTE240M:
        v->matrix = SWS_CS_SMPTE240M;
        break;
    default:
        v->matrix = SWS_CS_ITU601;
        break;
    }
    if (quantization == V4L2_QUANTIZATION_DEFAULT)
        quantization = V4L2_MAP_QUANTIZATION_DEFAULT(format >= 3, colorspace, encoding);
    v->full_range = quantization == V4L2_QUANTIZATION_FULL_RANGE;
    return v;
fail:
    tav_live_video_close(v);
    return NULL;
}

static int copy_plane(uint8_t *dst, int pitch, const uint8_t *input, size_t size,
                      unsigned stride, unsigned rows, unsigned active)
{
    if (!rows || !active || stride < active || (size_t)stride * (rows - 1) + active > size)
        return AVERROR_INVALIDDATA;
    for (unsigned y = 0; y < rows; y++)
        memcpy(dst + (size_t)y * pitch, input + (size_t)y * stride, active);
    return 0;
}

static int load_raw(struct live_video *v, const uint8_t *const data[2], const size_t size[2],
                    const unsigned stride[2])
{
    unsigned width = v->width, height = v->height;
    if (v->format == AV_PIX_FMT_NV12) {
        size_t y_size = (size_t)stride[0] * height;
        const uint8_t *uv = data[1];
        size_t uv_size = size[1];
        unsigned uv_stride = stride[1];
        if (!uv) {
            if (size[0] < y_size)
                return AVERROR_INVALIDDATA;
            uv = data[0] + y_size;
            uv_size = size[0] - y_size;
            uv_stride = stride[0];
        }
        int r = copy_plane(v->frame->data[1], v->frame->linesize[1], uv, uv_size,
                           uv_stride, (height + 1) / 2, (width + 1) & ~1u);
        if (r < 0)
            return r;
    }
    int line = av_image_get_linesize(v->format, width, 0);
    if (line < 0)
        return line;
    return copy_plane(v->frame->data[0], v->frame->linesize[0], data[0], size[0], stride[0], height, line);
}

static int load_jpeg(struct live_video *v, const uint8_t *data, size_t size)
{
    if (!size || size > 4096 * 2160 * 4)
        return AVERROR_INVALIDDATA;
    av_frame_unref(v->frame);
    int r = av_new_packet(v->packet, (int)size);
    if (r < 0)
        return r;
    /* The decoder may read into the zero padding FFmpeg adds. */
    memcpy(v->packet->data, data, size);
    r = avcodec_send_packet(v->decoder, v->packet);
    av_packet_unref(v->packet);
    if (r < 0) {
        avcodec_flush_buffers(v->decoder);
        return r;
    }
    return avcodec_receive_frame(v->decoder, v->frame);
}

static struct SwsContext *scaler(struct live_video *v, const AVFrame *f, int w, int h)
{
    int matrix = v->matrix, full = v->full_range;
    if (v->decoder) {
        matrix = f->colorspace == AVCOL_SPC_BT709 ? SWS_CS_ITU709 : SWS_CS_ITU601;
        full = f->color_range != AVCOL_RANGE_MPEG;
    }
    int key[8] = {f->width, f->height, f->format, matrix, full, w, h, AV_PIX_FMT_BGR0};
    if (v->scale && !memcmp(v->key, key, sizeof(key)))
        return v->scale;
    sws_freeContext(v->scale);
    struct SwsContext *c = v->scale = sws_alloc_context();
    if (!c)
        return NULL;
    av_opt_set_int(c, "srcw", f->width, 0);
    av_opt_set_int(c, "srch", f->height, 0);
    av_opt_set_int(c, "src_format", f->format, 0);
    av_opt_set_int(c, "dstw", w, 0);
    av_opt_set_int(c, "dsth", h, 0);
    av_opt_set_int(c, "dst_format", AV_PIX_FMT_BGR0, 0);
    av_opt_set_int(c, "sws_flags", SWS_BILINEAR, 0);
    if (sws_init_context(c, NULL, NULL) < 0) {
        sws_freeContext(c);
        v->scale = NULL;
        return NULL;
    }
    const int *coeff = sws_getCoefficients(matrix);
    sws_setColorspaceDetails(c, coeff, full, sws_getCoefficients(SWS_CS_DEFAULT), 1, 0, 1 << 16, 1 << 16);
    memcpy(v->key, key, sizeof(key));
    return c;
}

int tav_live_video_convert(struct live_video *v, const uint8_t *const data[2], const size_t size[2],
                           const unsigned stride[2], uint8_t *dst, int width, int height, int pitch)
{
    if (!data[0] || !size[0])
        return AVERROR_INVALIDDATA;
    if (!v->decoder && v->format == AV_PIX_FMT_BGR0 && v->width == width && v->height == height)
        return copy_plane(dst, pitch, data[0], size[0], stride[0], height, width * 4);

    /* MMAP buffers have no FFmpeg padding guarantee. Stage raw pixels in
     * an aligned AVFrame and JPEG bytes in a padded AVPacket. */
    int r = v->decoder ? load_jpeg(v, data[0], size[0]) : load_raw(v, data, size, stride);
    if (r < 0)
        return r;
    AVFrame *f = v->frame;
    int w = width, h = height;
    if ((int64_t)width * f->height > (int64_t)height * f->width)
        w = (int)((int64_t)height * f->width / f->height);
    else
        h = (int)((int64_t)width * f->height / f->width);
    if (w < 1 || h < 1)
        return AVERROR_INVALIDDATA;
    const int x = (width - w) / 2, y = (height - h) / 2;
    struct SwsContext *c = scaler(v, f, w, h);
    if (!c)
        return AVERROR(EINVAL);
    uint8_t *planes[4] = {dst + (size_t)y * pitch + x * 4};
    const int pitches[4] = {pitch};
    r = sws_scale(c, (const uint8_t *const *)f->data, f->linesize, 0, f->height, planes, pitches);
    if (r != h)
        return r < 0 ? r : AVERROR_INVALIDDATA;
    if (x || y || w != width || h != height) {
        for (int row = 0; row < height; row++) {
            uint8_t *start = dst + (size_t)row * pitch;
            if (row < y || row >= y + h) {
                memset(start, 0, width * 4);
            } else {
                memset(start, 0, x * 4);
                memset(start + (x + w) * 4, 0, (width - w - x) * 4);
            }
        }
    }
    return 0;
}

void *tav_capture_pcm_open(const char *device, unsigned rate, unsigned channels,
                           unsigned bits, unsigned latency_us, int *error)
{
    snd_pcm_t *pcm;
    *error = snd_pcm_open(&pcm, device, SND_PCM_STREAM_CAPTURE, SND_PCM_NONBLOCK);
    if (*error < 0)
        return NULL;
    *error = snd_pcm_set_params(pcm, bits > 16 ? SND_PCM_FORMAT_S32_LE : SND_PCM_FORMAT_S16_LE,
                                SND_PCM_ACCESS_RW_INTERLEAVED, channels, rate, 1, latency_us);
    if (!*error)
        *error = snd_pcm_start(pcm);
    if (*error < 0) {
        snd_pcm_close(pcm);
        return NULL;
    }
    return pcm;
}

int tav_capture_pcm_read(void *pcm, void *samples, unsigned frames, int timeout)
{
    int r = snd_pcm_wait(pcm, timeout);
    if (r > 0)
        r = (int)snd_pcm_readi(pcm, samples, frames);
    if (r == -EAGAIN)
        return 0;
    if (r == -EPIPE) {
        r = snd_pcm_prepare(pcm);
        if (!r)
            r = snd_pcm_start(pcm);
    }
    return r;
}

void tav_capture_pcm_close(void *pcm)
{
    snd_pcm_close(pcm);
}
