/*
 * Native persistent wlroots / Hyprland screencopy -> /dev/shm frame publisher.
 *
 * Uses zwlr_screencopy_manager_v1 over a single persistent Wayland connection and
 * reusable wl_shm buffer, publishing double-buffered BGRx frames into
 * /dev/shm/ghosthand_wayland_desktop.shm in the exact 64-byte GHWL header format
 * consumed by WaylandShmDesktopCapture.
 *
 * Zero portal popups, zero subprocess spawns per frame, zero idle CPU after
 * --idle-timeout seconds.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>

#include "wlr-screencopy-unstable-v1-client-protocol.h"

#define SHM_MAGIC 0x4748574Cu /* 'GHWL' */
#define SHM_HEADER_SIZE 64u
#define DEFAULT_SHM_PATH "/dev/shm/ghosthand_wayland_desktop.shm"

typedef struct __attribute__((packed)) {
    uint32_t magic;
    uint32_t seq;
    uint32_t width;
    uint32_t height;
    uint32_t stride;
    uint32_t slot;
    uint64_t ts_ns;
    uint64_t touch_ns;
    uint8_t pad[24];
} ShmHeader;

_Static_assert(sizeof(ShmHeader) == SHM_HEADER_SIZE, "ShmHeader must be 64 bytes");

static volatile sig_atomic_t g_running = 1;

static void handle_sig(int sig) {
    (void)sig;
    g_running = 0;
}

static uint64_t monotonic_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
}

/* ---------- Output SHM writer (double-buffered GHWL) ---------- */
typedef struct {
    char path[256];
    int fd;
    uint8_t *mm;
    size_t mm_size;
    size_t slot_bytes;
    uint32_t seq;
    uint32_t active_slot;
} OutShm;

static void out_shm_close(OutShm *o) {
    if (o->mm && o->mm != MAP_FAILED) {
        munmap(o->mm, o->mm_size);
    }
    o->mm = NULL;
    o->mm_size = 0;
    if (o->fd >= 0) {
        close(o->fd);
    }
    o->fd = -1;
    o->slot_bytes = 0;
}

static bool out_shm_ensure(OutShm *o, size_t frame_bytes) {
    if (o->mm && frame_bytes <= o->slot_bytes) {
        return true;
    }
    out_shm_close(o);
    size_t slot_bytes = frame_bytes > 4096 ? frame_bytes : 4096;
    size_t total = SHM_HEADER_SIZE + slot_bytes * 2;
    int fd = open(o->path, O_CREAT | O_RDWR, 0600);
    if (fd < 0) {
        fprintf(stderr, "[wlr-cap] open(%s) failed: %s\n", o->path, strerror(errno));
        return false;
    }
    if (ftruncate(fd, (off_t)total) != 0) {
        fprintf(stderr, "[wlr-cap] ftruncate failed: %s\n", strerror(errno));
        close(fd);
        return false;
    }
    uint8_t *mm = mmap(NULL, total, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (mm == MAP_FAILED) {
        fprintf(stderr, "[wlr-cap] mmap failed: %s\n", strerror(errno));
        close(fd);
        return false;
    }
    ShmHeader hdr;
    memset(&hdr, 0, sizeof(hdr));
    hdr.magic = SHM_MAGIC;
    hdr.touch_ns = monotonic_ns();
    memcpy(mm, &hdr, sizeof(hdr));
    o->fd = fd;
    o->mm = mm;
    o->mm_size = total;
    o->slot_bytes = slot_bytes;
    o->seq = 0;
    o->active_slot = 0;
    return true;
}

static uint64_t out_shm_read_touch_ns(const OutShm *o) {
    if (!o->mm) return 0;
    uint64_t v = 0;
    memcpy(&v, o->mm + 32, sizeof(v));
    return v;
}

/* ---------- Wayland screencopy state ---------- */
typedef struct {
    struct wl_display *display;
    struct wl_registry *registry;
    struct wl_shm *shm;
    struct zwlr_screencopy_manager_v1 *sc_mgr;
    struct wl_output *outputs[8];
    int n_outputs;
    int target_output;

    /* Reusable wl_shm capture buffer */
    int wl_fd;
    uint8_t *wl_data;
    size_t wl_size;
    struct wl_shm_pool *wl_pool;
    struct wl_buffer *wl_buf;
    uint32_t buf_w;
    uint32_t buf_h;
    uint32_t buf_stride;
    uint32_t buf_fmt;

    /* Per-frame callback state */
    bool have_shm_fmt;
    uint32_t req_w;
    uint32_t req_h;
    uint32_t req_stride;
    uint32_t req_fmt;
    uint32_t frame_flags;
    bool copy_sent;
    bool frame_ready;
    bool frame_failed;
} AppState;

static void destroy_wl_buf(AppState *st) {
    if (st->wl_buf) { wl_buffer_destroy(st->wl_buf); st->wl_buf = NULL; }
    if (st->wl_pool) { wl_shm_pool_destroy(st->wl_pool); st->wl_pool = NULL; }
    if (st->wl_data && st->wl_data != MAP_FAILED) { munmap(st->wl_data, st->wl_size); }
    st->wl_data = NULL;
    st->wl_size = 0;
    if (st->wl_fd >= 0) { close(st->wl_fd); st->wl_fd = -1; }
    st->buf_w = st->buf_h = st->buf_stride = st->buf_fmt = 0;
}

static bool ensure_wl_buf(AppState *st, uint32_t w, uint32_t h, uint32_t stride, uint32_t fmt) {
    size_t sz = (size_t)stride * (size_t)h;
    if (st->wl_buf && st->buf_w == w && st->buf_h == h && st->buf_stride == stride && st->buf_fmt == fmt) {
        return true;
    }
    destroy_wl_buf(st);
    int fd = memfd_create("ghosthand-wlr-cap", MFD_CLOEXEC);
    if (fd < 0) return false;
    if (ftruncate(fd, (off_t)sz) != 0) { close(fd); return false; }
    uint8_t *data = mmap(NULL, sz, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (data == MAP_FAILED) { close(fd); return false; }
    struct wl_shm_pool *pool = wl_shm_create_pool(st->shm, fd, (int32_t)sz);
    if (!pool) { munmap(data, sz); close(fd); return false; }
    struct wl_buffer *buf = wl_shm_pool_create_buffer(pool, 0, (int32_t)w, (int32_t)h, (int32_t)stride, fmt);
    if (!buf) { wl_shm_pool_destroy(pool); munmap(data, sz); close(fd); return false; }
    st->wl_fd = fd;
    st->wl_data = data;
    st->wl_size = sz;
    st->wl_pool = pool;
    st->wl_buf = buf;
    st->buf_w = w;
    st->buf_h = h;
    st->buf_stride = stride;
    st->buf_fmt = fmt;
    return true;
}

static void frame_buffer(void *data, struct zwlr_screencopy_frame_v1 *frame,
                         uint32_t fmt, uint32_t w, uint32_t h, uint32_t stride) {
    (void)frame;
    AppState *st = (AppState *)data;
    if (!st->have_shm_fmt || fmt == WL_SHM_FORMAT_XRGB8888 || fmt == WL_SHM_FORMAT_ARGB8888) {
        st->have_shm_fmt = true;
        st->req_fmt = fmt;
        st->req_w = w;
        st->req_h = h;
        st->req_stride = stride;
    }
}

static void frame_flags(void *data, struct zwlr_screencopy_frame_v1 *frame, uint32_t flags) {
    (void)frame;
    ((AppState *)data)->frame_flags = flags;
}

static void frame_ready(void *data, struct zwlr_screencopy_frame_v1 *frame,
                        uint32_t sec_hi, uint32_t sec_lo, uint32_t nsec) {
    (void)frame; (void)sec_hi; (void)sec_lo; (void)nsec;
    ((AppState *)data)->frame_ready = true;
}

static void frame_failed(void *data, struct zwlr_screencopy_frame_v1 *frame) {
    (void)frame;
    ((AppState *)data)->frame_failed = true;
}

static void frame_damage(void *data, struct zwlr_screencopy_frame_v1 *frame,
                         uint32_t x, uint32_t y, uint32_t w, uint32_t h) {
    (void)data; (void)frame; (void)x; (void)y; (void)w; (void)h;
}

static void frame_linux_dmabuf(void *data, struct zwlr_screencopy_frame_v1 *frame,
                               uint32_t fmt, uint32_t w, uint32_t h) {
    (void)data; (void)frame; (void)fmt; (void)w; (void)h;
}

static void frame_buffer_done(void *data, struct zwlr_screencopy_frame_v1 *frame) {
    AppState *st = (AppState *)data;
    if (st->copy_sent) return;
    if (!st->have_shm_fmt || !ensure_wl_buf(st, st->req_w, st->req_h, st->req_stride, st->req_fmt)) {
        st->frame_failed = true;
        return;
    }
    st->copy_sent = true;
    zwlr_screencopy_frame_v1_copy(frame, st->wl_buf);
}

static const struct zwlr_screencopy_frame_v1_listener g_frame_listener = {
    .buffer = frame_buffer,
    .flags = frame_flags,
    .ready = frame_ready,
    .failed = frame_failed,
    .damage = frame_damage,
    .linux_dmabuf = frame_linux_dmabuf,
    .buffer_done = frame_buffer_done,
};

static void reg_global(void *data, struct wl_registry *reg, uint32_t name,
                       const char *iface, uint32_t ver) {
    AppState *st = (AppState *)data;
    if (strcmp(iface, wl_shm_interface.name) == 0) {
        st->shm = wl_registry_bind(reg, name, &wl_shm_interface, 1);
    } else if (strcmp(iface, zwlr_screencopy_manager_v1_interface.name) == 0) {
        uint32_t v = ver < 3 ? ver : 3;
        st->sc_mgr = wl_registry_bind(reg, name, &zwlr_screencopy_manager_v1_interface, v);
    } else if (strcmp(iface, wl_output_interface.name) == 0 && st->n_outputs < 8) {
        st->outputs[st->n_outputs++] = wl_registry_bind(reg, name, &wl_output_interface, 1);
    }
}

static void reg_remove(void *data, struct wl_registry *reg, uint32_t name) {
    (void)data; (void)reg; (void)name;
}

static const struct wl_registry_listener g_reg_listener = {
    .global = reg_global,
    .global_remove = reg_remove,
};

static bool capture_one(AppState *st, OutShm *out, uint32_t max_w, int overlay_cursor) {
    st->have_shm_fmt = false;
    st->frame_flags = 0;
    st->copy_sent = false;
    st->frame_ready = false;
    st->frame_failed = false;

    int idx = st->target_output < st->n_outputs ? st->target_output : 0;
    struct zwlr_screencopy_frame_v1 *frame =
        zwlr_screencopy_manager_v1_capture_output(st->sc_mgr, overlay_cursor, st->outputs[idx]);
    zwlr_screencopy_frame_v1_add_listener(frame, &g_frame_listener, st);

    /* Wait for buffer_done -> copy -> ready */
    while (g_running && !st->frame_ready && !st->frame_failed) {
        if (wl_display_dispatch(st->display) < 0) {
            st->frame_failed = true;
            break;
        }
        /* For protocol v1/v2 compositors without buffer_done */
        if (st->have_shm_fmt && !st->copy_sent && zwlr_screencopy_manager_v1_get_version(st->sc_mgr) < 3) {
            frame_buffer_done(st, frame);
        }
    }
    zwlr_screencopy_frame_v1_destroy(frame);
    if (!st->frame_ready || st->frame_failed || !st->wl_data) {
        return false;
    }

    uint32_t src_w = st->buf_w;
    uint32_t src_h = st->buf_h;
    uint32_t src_stride = st->buf_stride;
    bool y_inv = (st->frame_flags & ZWLR_SCREENCOPY_FRAME_V1_FLAGS_Y_INVERT) != 0;
    bool swap_rb = (st->buf_fmt == WL_SHM_FORMAT_XBGR8888 || st->buf_fmt == WL_SHM_FORMAT_ABGR8888);

    /* Fast 2x integer decimation for HiDPI panels (e.g. 3840x2400 -> 1920x1200) */
    uint32_t step = (max_w > 0 && src_w > max_w && (src_w / 2) >= 640) ? 2u : 1u;
    uint32_t dst_w = src_w / step;
    uint32_t dst_h = src_h / step;
    uint32_t dst_stride = dst_w * 4u;
    size_t dst_bytes = (size_t)dst_stride * (size_t)dst_h;

    if (!out_shm_ensure(out, dst_bytes)) {
        return false;
    }

    uint32_t next_slot = 1u - out->active_slot;
    uint8_t *dst = out->mm + SHM_HEADER_SIZE + (size_t)next_slot * out->slot_bytes;

    if (step == 1 && !y_inv && !swap_rb && dst_stride == src_stride) {
        memcpy(dst, st->wl_data, dst_bytes);
    } else {
        for (uint32_t y = 0; y < dst_h; y++) {
            uint32_t sy = y_inv ? (src_h - 1u - y * step) : (y * step);
            const uint32_t *srow = (const uint32_t *)(st->wl_data + (size_t)sy * src_stride);
            uint32_t *drow = (uint32_t *)(dst + (size_t)y * dst_stride);
            if (step == 1 && !swap_rb) {
                memcpy(drow, srow, dst_stride);
            } else if (!swap_rb) {
                for (uint32_t x = 0; x < dst_w; x++) {
                    drow[x] = srow[x * step];
                }
            } else {
                for (uint32_t x = 0; x < dst_w; x++) {
                    uint32_t p = srow[x * step];
                    /* ABGR -> ARGB (little-endian RGBA -> BGRA) */
                    drow[x] = (p & 0xFF00FF00u) | ((p & 0x00FF0000u) >> 16) | ((p & 0x000000FFu) << 16);
                }
            }
        }
    }

    uint64_t ts_ns = monotonic_ns();
    uint64_t touch_ns = out_shm_read_touch_ns(out);
    out->seq = (out->seq + 2u) & 0x7FFFFFFEu;
    if (out->seq == 0) out->seq = 2u;
    out->active_slot = next_slot;

    ShmHeader hdr;
    memset(&hdr, 0, sizeof(hdr));
    hdr.magic = SHM_MAGIC;
    hdr.seq = out->seq;
    hdr.width = dst_w;
    hdr.height = dst_h;
    hdr.stride = dst_stride;
    hdr.slot = next_slot;
    hdr.ts_ns = ts_ns;
    hdr.touch_ns = touch_ns;
    __sync_synchronize();
    memcpy(out->mm, &hdr, sizeof(hdr));
    return true;
}

int main(int argc, char **argv) {
    const char *shm_path = DEFAULT_SHM_PATH;
    double max_fps = 24.0;
    double idle_timeout = 30.0;
    uint32_t max_w = 2560; /* halve 3840x2400 -> 1920x1200 in C (~1.5ms) */
    int overlay_cursor = 1;
    int target_output = 0;
    bool oneshot = false;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--shm") == 0 && i + 1 < argc) {
            shm_path = argv[++i];
        } else if (strcmp(argv[i], "--max-fps") == 0 && i + 1 < argc) {
            max_fps = atof(argv[++i]);
        } else if (strcmp(argv[i], "--idle-timeout") == 0 && i + 1 < argc) {
            idle_timeout = atof(argv[++i]);
        } else if (strcmp(argv[i], "--max-width") == 0 && i + 1 < argc) {
            max_w = (uint32_t)atoi(argv[++i]);
        } else if (strcmp(argv[i], "--width") == 0 && i + 1 < argc) {
            int w = atoi(argv[++i]);
            if (w > 0) max_w = (uint32_t)w;
        } else if (strcmp(argv[i], "--height") == 0 && i + 1 < argc) {
            i++; /* accepted for CLI compatibility with ghosthand_wayland_capture.py */
        } else if (strcmp(argv[i], "--output") == 0 && i + 1 < argc) {
            target_output = atoi(argv[++i]);
        } else if (strcmp(argv[i], "--no-cursor") == 0) {
            overlay_cursor = 0;
        } else if (strcmp(argv[i], "--oneshot") == 0) {
            oneshot = true;
        }
    }

    signal(SIGTERM, handle_sig);
    signal(SIGINT, handle_sig);

    AppState st;
    memset(&st, 0, sizeof(st));
    st.wl_fd = -1;
    st.target_output = target_output;

    st.display = wl_display_connect(NULL);
    if (!st.display) {
        fprintf(stderr, "[wlr-cap] wl_display_connect failed\n");
        return 1;
    }
    st.registry = wl_display_get_registry(st.display);
    wl_registry_add_listener(st.registry, &g_reg_listener, &st);
    wl_display_roundtrip(st.display);

    if (!st.shm || !st.sc_mgr || st.n_outputs == 0) {
        fprintf(stderr, "[wlr-cap] missing wl_shm=%p sc_mgr=%p outputs=%d\n",
                (void *)st.shm, (void *)st.sc_mgr, st.n_outputs);
        wl_display_disconnect(st.display);
        return 2;
    }

    OutShm out;
    memset(&out, 0, sizeof(out));
    out.fd = -1;
    snprintf(out.path, sizeof(out.path), "%s", shm_path);

    if (max_fps < 1.0) max_fps = 1.0;
    if (max_fps > 60.0) max_fps = 60.0;
    uint64_t active_period_ns = (uint64_t)(1e9 / max_fps);
    uint64_t idle_period_ns = 250000000ull; /* 4 Hz while warm-idle to keep CPU ~0% */
    uint64_t start_ns = monotonic_ns();
    uint64_t frames = 0;

    while (g_running) {
        uint64_t t0 = monotonic_ns();
        if (capture_one(&st, &out, max_w, overlay_cursor)) {
            frames++;
            if (frames == 1) {
                ShmHeader h;
                memcpy(&h, out.mm, sizeof(h));
                fprintf(stdout, "[wlr-cap] live %ux%u BGRx (src %ux%u) shm=%s\n",
                        h.width, h.height, st.buf_w, st.buf_h, out.path);
                fflush(stdout);
            }
            if (oneshot) break;
        } else {
            if (oneshot) break;
            usleep(50000);
            continue;
        }

        uint64_t now_ns = monotonic_ns();
        uint64_t touch_ns = out_shm_read_touch_ns(&out);
        uint64_t ref_ns = touch_ns > start_ns ? touch_ns : start_ns;
        double idle_s = (double)(now_ns > ref_ns ? (now_ns - ref_ns) : 0ull) / 1e9;
        if (idle_timeout > 0.0 && idle_s >= idle_timeout) {
            fprintf(stdout, "[wlr-cap] idle %.1fs -> exiting cleanly\n", idle_s);
            fflush(stdout);
            break;
        }

        uint64_t period = (idle_s < 1.0) ? active_period_ns : idle_period_ns;
        uint64_t elapsed = now_ns - t0;
        if (period > elapsed) {
            struct timespec sl;
            uint64_t rem = period - elapsed;
            sl.tv_sec = (time_t)(rem / 1000000000ull);
            sl.tv_nsec = (long)(rem % 1000000000ull);
            nanosleep(&sl, NULL);
        }
    }

    out_shm_close(&out);
    destroy_wl_buf(&st);
    for (int i = 0; i < st.n_outputs; i++) {
        wl_output_destroy(st.outputs[i]);
    }
    zwlr_screencopy_manager_v1_destroy(st.sc_mgr);
    wl_shm_destroy(st.shm);
    wl_registry_destroy(st.registry);
    wl_display_disconnect(st.display);
    return 0;
}
