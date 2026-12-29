/* FFmpeg VA-API (/dev/dri/renderD128) -> Zero-Copy DRM_PRIME DMA-BUF + RGBA fallback decoder. */
#include <libavcodec/avcodec.h>
#include <libavutil/avutil.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_drm.h>
#include <libavutil/imgutils.h>
#include <libswscale/swscale.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef struct OplusDecodedFrame {
    int is_dmabuf;
    uint32_t width;
    uint32_t height;
    uint32_t fourcc;
    uint64_t modifier;
    uint32_t nb_planes;
    int fds[4];
    uint32_t offsets[4];
    uint32_t strides[4];
    const uint8_t *rgba_ptr;
    uint32_t rgba_stride;
    uint32_t rgba_len;
} OplusDecodedFrame;

typedef struct OplusVaapiDecoder {
    int codec_flag;
    AVCodecContext *ctx;
    AVBufferRef *hw_device_ctx;
    AVFrame *frame;
    AVFrame *drm_frame;
    AVFrame *sw_frame;
    AVPacket *pkt;
    struct SwsContext *sws;
    uint8_t *rgba_buf;
    int rgba_buf_cap;
    int sws_w;
    int sws_h;
    enum AVPixelFormat sws_fmt;
} OplusVaapiDecoder;

static enum AVPixelFormat select_vaapi_format(AVCodecContext *ctx, const enum AVPixelFormat *pix_fmts) {
    (void)ctx;
    for (const enum AVPixelFormat *p = pix_fmts; *p != AV_PIX_FMT_NONE; p++) {
        if (*p == AV_PIX_FMT_VAAPI) {
            return *p;
        }
    }
    return pix_fmts[0];
}

OplusVaapiDecoder *oplus_vaapi_create(int codec_flag, const char *render_node) {
    enum AVCodecID cid = (codec_flag == 2) ? AV_CODEC_ID_HEVC : AV_CODEC_ID_H264;
    const AVCodec *codec = avcodec_find_decoder(cid);
    if (!codec) return NULL;

    OplusVaapiDecoder *d = (OplusVaapiDecoder *)calloc(1, sizeof(OplusVaapiDecoder));
    if (!d) return NULL;
    d->codec_flag = codec_flag;
    d->sws_fmt = AV_PIX_FMT_NONE;

    d->ctx = avcodec_alloc_context3(codec);
    if (!d->ctx) {
        free(d);
        return NULL;
    }

    const char *dev = (render_node && render_node[0]) ? render_node : "/dev/dri/renderD128";
    if (av_hwdevice_ctx_create(&d->hw_device_ctx, AV_HWDEVICE_TYPE_VAAPI, dev, NULL, 0) == 0) {
        d->ctx->hw_device_ctx = av_buffer_ref(d->hw_device_ctx);
        d->ctx->get_format = select_vaapi_format;
    }

    d->ctx->thread_count = 1;
    d->ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;

    if (avcodec_open2(d->ctx, codec, NULL) < 0) {
        if (d->hw_device_ctx) av_buffer_unref(&d->hw_device_ctx);
        avcodec_free_context(&d->ctx);
        free(d);
        return NULL;
    }

    d->frame = av_frame_alloc();
    d->drm_frame = av_frame_alloc();
    d->sw_frame = av_frame_alloc();
    d->pkt = av_packet_alloc();
    return d;
}

static int convert_sw_to_rgba(OplusVaapiDecoder *d, AVFrame *src, OplusDecodedFrame *out) {
    int w = src->width;
    int h = src->height;
    enum AVPixelFormat fmt = (enum AVPixelFormat)src->format;
    if (w <= 0 || h <= 0) return -1;

    if (!d->sws || d->sws_w != w || d->sws_h != h || d->sws_fmt != fmt) {
        if (d->sws) sws_freeContext(d->sws);
        d->sws = sws_getContext(w, h, fmt, w, h, AV_PIX_FMT_RGBA, SWS_BILINEAR, NULL, NULL, NULL);
        if (!d->sws) return -1;
        d->sws_w = w;
        d->sws_h = h;
        d->sws_fmt = fmt;
    }

    int stride = w * 4;
    int needed = stride * h;
    if (needed > d->rgba_buf_cap) {
        uint8_t *nb = (uint8_t *)realloc(d->rgba_buf, (size_t)needed);
        if (!nb) return -1;
        d->rgba_buf = nb;
        d->rgba_buf_cap = needed;
    }

    uint8_t *dst_data[4] = { d->rgba_buf, NULL, NULL, NULL };
    int dst_linesize[4] = { stride, 0, 0, 0 };
    sws_scale(d->sws, (const uint8_t *const *)src->data, src->linesize, 0, h, dst_data, dst_linesize);

    out->is_dmabuf = 0;
    out->width = (uint32_t)w;
    out->height = (uint32_t)h;
    out->rgba_ptr = d->rgba_buf;
    out->rgba_stride = (uint32_t)stride;
    out->rgba_len = (uint32_t)needed;
    return 1;
}

int oplus_vaapi_decode(OplusVaapiDecoder *d, const uint8_t *data, int len, OplusDecodedFrame *out) {
    if (!d || !data || len <= 0 || !out) return -1;
    memset(out, 0, sizeof(*out));
    for (int i = 0; i < 4; i++) out->fds[i] = -1;

    av_packet_unref(d->pkt);
    d->pkt->data = (uint8_t *)data;
    d->pkt->size = len;

    int ret = avcodec_send_packet(d->ctx, d->pkt);
    if (ret < 0) return -1;

    av_frame_unref(d->frame);
    ret = avcodec_receive_frame(d->ctx, d->frame);
    if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) return 0;
    if (ret < 0) return -1;

    if (d->frame->format == AV_PIX_FMT_VAAPI) {
        /* Try zero-copy VA-API -> DRM_PRIME DMA-BUF export first. */
        av_frame_unref(d->drm_frame);
        d->drm_frame->format = AV_PIX_FMT_DRM_PRIME;
        if (av_hwframe_map(d->drm_frame, d->frame, AV_HWFRAME_MAP_READ) == 0) {
            const AVDRMFrameDescriptor *desc = (const AVDRMFrameDescriptor *)d->drm_frame->data[0];
            if (desc && desc->nb_layers > 0 && desc->nb_objects > 0) {
                const AVDRMLayerDescriptor *layer = &desc->layers[0];
                int nplanes = layer->nb_planes > 4 ? 4 : layer->nb_planes;
                int ok = (nplanes > 0);
                out->is_dmabuf = 1;
                out->width = (uint32_t)d->frame->width;
                out->height = (uint32_t)d->frame->height;
                out->fourcc = layer->format;
                out->modifier = desc->objects[0].format_modifier;
                out->nb_planes = (uint32_t)nplanes;
                for (int p = 0; p < nplanes; p++) {
                    int obj_idx = layer->planes[p].object_index;
                    if (obj_idx < 0 || obj_idx >= desc->nb_objects) {
                        ok = 0;
                        break;
                    }
                    int dup_fd = dup(desc->objects[obj_idx].fd);
                    if (dup_fd < 0) {
                        ok = 0;
                        break;
                    }
                    out->fds[p] = dup_fd;
                    out->offsets[p] = (uint32_t)layer->planes[p].offset;
                    out->strides[p] = (uint32_t)layer->planes[p].pitch;
                }
                if (ok) {
                    return 1;
                }
                for (int p = 0; p < 4; p++) {
                    if (out->fds[p] >= 0) {
                        close(out->fds[p]);
                        out->fds[p] = -1;
                    }
                }
            }
        }

        /* Fallback: transfer VA-API surface to CPU and convert to RGBA. */
        av_frame_unref(d->sw_frame);
        if (av_hwframe_transfer_data(d->sw_frame, d->frame, 0) == 0) {
            return convert_sw_to_rgba(d, d->sw_frame, out);
        }
        return -1;
    }

    return convert_sw_to_rgba(d, d->frame, out);
}

void oplus_vaapi_frame_release(OplusDecodedFrame *out) {
    if (!out) return;
    for (int i = 0; i < 4; i++) {
        if (out->fds[i] >= 0) {
            close(out->fds[i]);
            out->fds[i] = -1;
        }
    }
}

int oplus_vaapi_has_hwaccel(OplusVaapiDecoder *d) {
    return (d && d->hw_device_ctx != NULL) ? 1 : 0;
}

void oplus_vaapi_destroy(OplusVaapiDecoder *d) {
    if (!d) return;
    if (d->sws) sws_freeContext(d->sws);
    if (d->rgba_buf) free(d->rgba_buf);
    if (d->pkt) av_packet_free(&d->pkt);
    if (d->frame) av_frame_free(&d->frame);
    if (d->drm_frame) av_frame_free(&d->drm_frame);
    if (d->sw_frame) av_frame_free(&d->sw_frame);
    if (d->hw_device_ctx) av_buffer_unref(&d->hw_device_ctx);
    if (d->ctx) avcodec_free_context(&d->ctx);
    free(d);
}
