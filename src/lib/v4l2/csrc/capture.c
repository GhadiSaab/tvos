#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/videodev2.h>
#include <poll.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#define MAX_BUFFERS 32
#define MAX_PLANES 2
#define MAX_FORMATS 32

struct capture_probe {
    char name[32], driver[16], bus[32];
    uint32_t formats[MAX_FORMATS], count, connector, digital, multiplanar;
};

struct capture_request {
    uint32_t formats[8], count, connector, width, height, fps, buffers;
};

struct capture_mode {
    uint32_t width, height, fps_num, fps_den, format, buffers;
    uint32_t stride[MAX_PLANES], colorspace, ycbcr_enc, quantization;
};

struct capture_frame {
    const uint8_t *data[MAX_PLANES];
    size_t size[MAX_PLANES];
    int64_t mono_ns;
    uint32_t sequence;
};

struct buffer {
    void *data[MAX_PLANES];
    size_t size[MAX_PLANES];
};

struct capture {
    int fd, held, streaming;
    uint32_t type, count, planes, input;
    struct buffer buffers[MAX_BUFFERS];
};

static int call(int fd, unsigned long op, void *arg)
{
    int r;
    do r = ioctl(fd, op, arg); while (r < 0 && errno == EINTR);
    return r;
}

static uint32_t capabilities(const struct v4l2_capability *cap)
{
    return cap->capabilities & V4L2_CAP_DEVICE_CAPS ? cap->device_caps : cap->capabilities;
}

static uint32_t capture_type(uint32_t caps)
{
    if (!(caps & V4L2_CAP_STREAMING) || caps & (V4L2_CAP_VIDEO_M2M | V4L2_CAP_VIDEO_M2M_MPLANE))
        return 0;
    if (caps & V4L2_CAP_VIDEO_CAPTURE)
        return V4L2_BUF_TYPE_VIDEO_CAPTURE;
    if (caps & V4L2_CAP_VIDEO_CAPTURE_MPLANE)
        return V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
    return 0;
}

static uint32_t connector(int fd, int *digital)
{
    uint32_t current = 0;
    (void)call(fd, VIDIOC_G_INPUT, &current);
    for (struct v4l2_input in = {0}; in.index < 64 && call(fd, VIDIOC_ENUMINPUT, &in) == 0; in.index++) {
        if (in.capabilities & V4L2_IN_CAP_DV_TIMINGS ||
            strcasestr((const char *)in.name, "HDMI")) {
            *digital = 1;
            return in.index;
        }
    }
    return current;
}

int tvos_capture_probe(const char *node, struct capture_probe *out)
{
    int fd = open(node, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    if (fd < 0)
        return -errno;
    struct v4l2_capability cap = {0};
    int r = call(fd, VIDIOC_QUERYCAP, &cap);
    if (r < 0) {
        r = -errno;
        goto done;
    }
    uint32_t type = capture_type(capabilities(&cap));
    if (!type) {
        r = -ENOTSUP;
        goto done;
    }
    memcpy(out->name, cap.card, sizeof(out->name));
    memcpy(out->driver, cap.driver, sizeof(out->driver));
    memcpy(out->bus, cap.bus_info, sizeof(out->bus));
    int digital = 0;
    out->connector = connector(fd, &digital);
    out->digital = digital;
    out->multiplanar = type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
    struct v4l2_fmtdesc f = {.type = type};
    while (f.index < MAX_FORMATS && call(fd, VIDIOC_ENUM_FMT, &f) == 0) {
        out->formats[out->count++] = f.pixelformat;
        f.index++;
    }
done:
    close(fd);
    return r;
}

void tvos_capture_close(struct capture *c)
{
    if (!c)
        return;
    if (c->streaming)
        (void)call(c->fd, VIDIOC_STREAMOFF, &c->type);
    for (uint32_t i = 0; i < c->count; i++)
        for (uint32_t p = 0; p < c->planes; p++)
            if (c->buffers[i].size[p])
                munmap(c->buffers[i].data[p], c->buffers[i].size[p]);
    close(c->fd);
    free(c);
}

static struct v4l2_format try_format(uint32_t type, uint32_t format, uint32_t width, uint32_t height)
{
    struct v4l2_format f = {.type = type};
    if (type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE) {
        f.fmt.pix_mp.width = width;
        f.fmt.pix_mp.height = height;
        f.fmt.pix_mp.pixelformat = format;
        f.fmt.pix_mp.field = V4L2_FIELD_ANY;
    } else {
        f.fmt.pix.width = width;
        f.fmt.pix.height = height;
        f.fmt.pix.pixelformat = format;
        f.fmt.pix.field = V4L2_FIELD_ANY;
    }
    return f;
}

static void read_format(const struct v4l2_format *f, struct capture_mode *mode)
{
    if (f->type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE) {
        const struct v4l2_pix_format_mplane *p = &f->fmt.pix_mp;
        mode->width = p->width;
        mode->height = p->height;
        mode->format = p->pixelformat;
        for (uint32_t i = 0; i < p->num_planes && i < MAX_PLANES; i++)
            mode->stride[i] = p->plane_fmt[i].bytesperline;
        mode->colorspace = p->colorspace;
        mode->ycbcr_enc = p->ycbcr_enc;
        mode->quantization = p->quantization;
    } else {
        const struct v4l2_pix_format *p = &f->fmt.pix;
        mode->width = p->width;
        mode->height = p->height;
        mode->format = p->pixelformat;
        mode->stride[0] = p->bytesperline;
        mode->colorspace = p->colorspace;
        mode->ycbcr_enc = p->ycbcr_enc;
        mode->quantization = p->quantization;
    }
}

static struct v4l2_fract frame_interval(int fd, const struct capture_mode *mode, uint32_t target)
{
    struct v4l2_frmivalenum e = {.pixel_format = mode->format, .width = mode->width, .height = mode->height};
    struct v4l2_fract best = {1, target};
    double best_delta = 1e9;
    for (; e.index < 128 && call(fd, VIDIOC_ENUM_FRAMEINTERVALS, &e) == 0; e.index++) {
        if (e.type != V4L2_FRMIVAL_TYPE_DISCRETE)
            break; /* drivers quantize a requested continuous/stepwise rate */
        if (!e.discrete.numerator || !e.discrete.denominator)
            continue;
        double fps = (double)e.discrete.denominator / e.discrete.numerator;
        double delta = __builtin_fabs(fps - target);
        if (delta < best_delta) {
            best_delta = delta;
            best = e.discrete;
        }
    }
    return best;
}

static struct v4l2_buffer queue_buffer(const struct capture *c, uint32_t i,
                                      struct v4l2_plane planes[VIDEO_MAX_PLANES])
{
    struct v4l2_buffer b = {.type = c->type, .memory = V4L2_MEMORY_MMAP, .index = i};
    if (c->type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE) {
        b.length = c->planes;
        b.m.planes = planes;
    }
    return b;
}

static int allocate(struct capture *c, uint32_t n)
{
    struct v4l2_requestbuffers req = {.count = n, .type = c->type, .memory = V4L2_MEMORY_MMAP};
    if (call(c->fd, VIDIOC_REQBUFS, &req) < 0)
        return -errno;
    if (req.count < 2 || req.count > MAX_BUFFERS)
        return -ENOBUFS;
    c->count = req.count;
    for (uint32_t i = 0; i < c->count; i++) {
        struct v4l2_plane planes[VIDEO_MAX_PLANES] = {0};
        struct v4l2_buffer b = queue_buffer(c, i, planes);
        if (call(c->fd, VIDIOC_QUERYBUF, &b) < 0)
            return -errno;
        for (uint32_t p = 0; p < c->planes; p++) {
            size_t len = c->type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE ? planes[p].length : b.length;
            off_t offset = c->type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE ? planes[p].m.mem_offset : b.m.offset;
            void *data = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_SHARED, c->fd, offset);
            if (data == MAP_FAILED)
                return -errno;
            c->buffers[i].data[p] = data;
            c->buffers[i].size[p] = len;
        }
        if (call(c->fd, VIDIOC_QBUF, &b) < 0)
            return -errno;
    }
    return 0;
}

int tvos_capture_open(const char *node, const char *driver, const char *bus,
                      const struct capture_request *req, struct capture_mode *mode,
                      struct capture **out)
{
    int fd = open(node, O_RDWR | O_NONBLOCK | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0)
        return -errno;
    struct capture *c = calloc(1, sizeof(*c));
    if (!c) {
        close(fd);
        return -ENOMEM;
    }
    c->fd = fd;
    c->held = -1;
    struct v4l2_capability cap = {0};
    int r = -ENODEV;
    if (call(fd, VIDIOC_QUERYCAP, &cap) < 0 ||
        strncmp((const char *)cap.driver, driver, sizeof(cap.driver)) ||
        strncmp((const char *)cap.bus_info, bus, sizeof(cap.bus_info)))
        goto fail;
    c->type = capture_type(capabilities(&cap));
    r = -ENOTSUP;
    if (!c->type)
        goto fail;

    uint32_t input = c->input = req->connector, current = 0;
    if (call(fd, VIDIOC_G_INPUT, &current) == 0 && input != current &&
        call(fd, VIDIOC_S_INPUT, &input) < 0) {
        r = -errno;
        goto fail;
    }
    struct v4l2_event_subscription sub = {.type = V4L2_EVENT_SOURCE_CHANGE};
    (void)call(fd, VIDIOC_SUBSCRIBE_EVENT, &sub);
    struct v4l2_input info = {.index = input};
    struct v4l2_dv_timings timings = {0};
    uint32_t width = req->width, height = req->height;
    int fixed = call(fd, VIDIOC_ENUMINPUT, &info) == 0 && (info.capabilities & V4L2_IN_CAP_DV_TIMINGS);
    if (fixed) {
        if (call(fd, VIDIOC_QUERY_DV_TIMINGS, &timings) < 0) {
            r = -errno;
            goto fail;
        }
        if (timings.bt.interlaced) {
            r = -ERANGE;
            goto fail;
        }
        if (call(fd, VIDIOC_S_DV_TIMINGS, &timings) < 0) {
            r = -errno;
            goto fail;
        }
        width = timings.bt.width;
        height = timings.bt.height;
    }

    struct v4l2_format best = {0};
    uint64_t best_score = UINT64_MAX;
    for (uint32_t i = 0; i < req->count; i++) {
        struct v4l2_format f = try_format(c->type, req->formats[i], width, height);
        if (call(fd, VIDIOC_TRY_FMT, &f) < 0)
            continue;
        struct capture_mode candidate = {0};
        read_format(&f, &candidate);
        if (candidate.format != req->formats[i] || !candidate.width || !candidate.height ||
            candidate.width > 4096 || candidate.height > 2160 ||
            (c->type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE && f.fmt.pix_mp.num_planes > MAX_PLANES))
            continue;
        struct v4l2_fract interval = frame_interval(fd, &candidate, req->fps);
        uint32_t fps = interval.denominator / interval.numerator;
        uint64_t score = (uint64_t)(llabs((int64_t)candidate.width - width) +
                           llabs((int64_t)candidate.height - height)) * 1000;
        if (!fixed)
            score += (uint64_t)llabs((int64_t)fps - req->fps) * 10;
        if (score < best_score) {
            best_score = score;
            best = f;
        }
    }
    if (!best.type)
        goto fail;
    struct capture_mode expected = {0};
    read_format(&best, &expected);
    if (call(fd, VIDIOC_S_FMT, &best) < 0) {
        r = -errno;
        goto fail;
    }
    read_format(&best, mode);
    c->planes = c->type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE ? best.fmt.pix_mp.num_planes : 1;
    if (mode->format != expected.format || !mode->width || !mode->height ||
        mode->width > 4096 || mode->height > 2160 || !c->planes || c->planes > MAX_PLANES)
        goto fail;

    struct v4l2_streamparm rate = {.type = c->type};
    if (!fixed) {
        rate.parm.capture.timeperframe = frame_interval(fd, mode, req->fps);
        (void)call(fd, VIDIOC_S_PARM, &rate);
    }
    memset(&rate.parm, 0, sizeof(rate.parm));
    if (call(fd, VIDIOC_G_PARM, &rate) == 0) {
        mode->fps_num = rate.parm.capture.timeperframe.denominator;
        mode->fps_den = rate.parm.capture.timeperframe.numerator;
    }
    if (fixed && !mode->fps_den) {
        uint64_t lines = (uint64_t)timings.bt.height + timings.bt.vfrontporch + timings.bt.vsync + timings.bt.vbackporch;
        uint64_t pixels = lines * ((uint64_t)timings.bt.width + timings.bt.hfrontporch + timings.bt.hsync + timings.bt.hbackporch);
        if (pixels && pixels <= UINT32_MAX && timings.bt.pixelclock <= UINT32_MAX) {
            mode->fps_num = timings.bt.pixelclock;
            mode->fps_den = pixels;
        }
    }
    r = allocate(c, req->buffers);
    if (r < 0)
        goto fail;
    if (call(fd, VIDIOC_STREAMON, &c->type) < 0) {
        r = -errno;
        goto fail;
    }
    mode->buffers = c->count;
    c->streaming = 1;
    *out = c;
    return 0;
fail:
    tvos_capture_close(c);
    return r;
}

/* Some bridges continue to transmit placeholder frames on signal loss.
 * Honor input status where the driver can report it. */
int tvos_capture_check_signal(struct capture *c)
{
    struct v4l2_input in = {.index = c->input};
    if (call(c->fd, VIDIOC_ENUMINPUT, &in) < 0)
        return errno == ENODEV ? -errno : 0;
    if (in.status & (V4L2_IN_ST_NO_POWER | V4L2_IN_ST_NO_SIGNAL | V4L2_IN_ST_NO_H_LOCK |
                     V4L2_IN_ST_NO_V_LOCK | V4L2_IN_ST_NO_SYNC | V4L2_IN_ST_NO_CARRIER |
                     V4L2_IN_ST_NO_ACCESS))
        return -ENOLINK;
    return 0;
}

static int requeue(struct capture *c)
{
    if (c->held < 0)
        return 0;
    struct v4l2_plane planes[VIDEO_MAX_PLANES] = {0};
    struct v4l2_buffer b = queue_buffer(c, c->held, planes);
    if (call(c->fd, VIDIOC_QBUF, &b) < 0)
        return -errno;
    c->held = -1;
    return 0;
}

/* Return the newest complete buffer in this bounded dequeue pass. Hold it
 * until the next call so conversion can read the original MMAP directly. */
int tvos_capture_next(struct capture *c, int timeout, struct capture_frame *frame)
{
    int r = requeue(c);
    if (r < 0)
        return r;
    struct pollfd p = {.fd = c->fd, .events = POLLIN | POLLPRI};
    r = poll(&p, 1, timeout);
    if (r < 0)
        return errno == EINTR ? 0 : -errno;
    if (!r)
        return 0;
    if (p.revents & (POLLHUP | POLLNVAL))
        return -ENODEV;
    if (p.revents & POLLPRI) {
        struct v4l2_event ev = {0};
        while (call(c->fd, VIDIOC_DQEVENT, &ev) == 0)
            if (ev.type == V4L2_EVENT_SOURCE_CHANGE)
                return -EPIPE;
    }
    if (!(p.revents & POLLIN))
        return p.revents & POLLERR ? -EIO : 0;

    for (uint32_t i = 0; i < c->count; i++) {
        struct v4l2_plane planes[VIDEO_MAX_PLANES] = {0};
        struct v4l2_buffer b = queue_buffer(c, 0, planes);
        if (call(c->fd, VIDIOC_DQBUF, &b) < 0) {
            if (errno == EAGAIN)
                break;
            return -errno;
        }
        if (b.index >= c->count)
            return -EPROTO;
        struct capture_frame next = {.sequence = b.sequence};
        if ((b.flags & V4L2_BUF_FLAG_TIMESTAMP_MASK) == V4L2_BUF_FLAG_TIMESTAMP_MONOTONIC)
            next.mono_ns = (int64_t)b.timestamp.tv_sec * 1000000000 + (int64_t)b.timestamp.tv_usec * 1000;
        int valid = !(b.flags & V4L2_BUF_FLAG_ERROR);
        for (uint32_t j = 0; j < c->planes; j++) {
            size_t used = c->type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE ? planes[j].bytesused : b.bytesused;
            size_t offset = c->type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE ? planes[j].data_offset : 0;
            if (used > c->buffers[b.index].size[j] || used <= offset) {
                valid = 0;
                break;
            }
            next.data[j] = (const uint8_t *)c->buffers[b.index].data[j] + offset;
            next.size[j] = used - offset;
        }
        if (!valid) {
            if (call(c->fd, VIDIOC_QBUF, &b) < 0)
                return -errno;
            continue;
        }
        if ((r = requeue(c)) < 0)
            return r;
        c->held = b.index;
        *frame = next;
    }
    return c->held >= 0;
}
