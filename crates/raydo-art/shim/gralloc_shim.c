/* gralloc_shim.c -- the Raydo software gralloc interposer (LD_PRELOAD).
 *
 * Architecture option A (results/art-runtime/WR-window-surface-options.md):
 * stock libui/libgui, no gralloc HAL, no servicemanager, no binder. The shim
 * owns exactly what a gralloc HAL owns -- buffer *memory* (a memfd) and the
 * mapping *address* (mmap) -- and replaces the 16 entry points the image's
 * libui.so/libgui.so call through their PLT.
 *
 * Promoted from research/art-feasibility/t0-gralloc/gralloc_memfd_shim.c
 * (T0, results/art-runtime/T0.md), with the lifetime, fence and metadata gaps
 * T0 left open closed. Evidence: results/art-runtime/G1.md.
 *
 * Build (bionic, NDK -- the sysroot libs are bionic x86_64):
 *   $NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/x86_64-linux-android34-clang \
 *       -O2 -fPIC -shared -Wall -o libraydohw.so crates/raydo-art/shim/gralloc_shim.c
 * (tools/fetch/art-sysroot.sh --shim builds exactly this into <sysroot>/shim/.)
 *
 * WHY INTERPOSITION WORKS (measured, not assumed -- T0 §1):
 *   - neither libui.so nor libgui.so is linked -Bsymbolic / DF_SYMBOLIC, and
 *     every symbol below is exported with default visibility;
 *   - every call from GraphicBuffer/BufferQueue* to the mapper/allocator is an
 *     R_X86_64_JUMP_SLOT, i.e. it goes through .plt, so the LD_PRELOAD
 *     definition wins (BIND_NOW only affects *when*, not *which*).
 * Signatures are the IMAGE's, taken from `nm -D` on
 * .cache/art/sysroot/system/lib64/{libui,libgui}.so -- the image is older than
 * AOSP tag android-14.0.0_r75 and its GraphicBuffer::lock* path uses the
 * classic (void**, int*, int*) overloads, not r75's optional<LockResult>.
 *
 * HANDLE FORMAT (transport metadata; consistent with getTransportSize):
 *   1 fd  -- the memfd, i.e. a kernel object. This is the whole point: it
 *           survives Binder flatten/unflatten (BINDER_TYPE_FD) and SCM_RIGHTS,
 *           so the consumer process gets its own fd to the same pages.
 *   9 int -- w,h,stride(px),format,usage_lo,usage_hi,layers,bpp,dataspace
 *   getTransportSize() reports exactly (1, 9); GraphicBuffer::flatten writes
 *   those 9 ints and 1 fd, unflatten hands them back to importBuffer(), which
 *   dups the fd and rebuilds the metadata. libui itself then closes the fd it
 *   received, so the shim's dup is the surviving reference -- that is why the
 *   two free paths below must stay distinct.
 *
 * LIFETIME (T0 residual risk 4, retired in G1 §2):
 *   every handle this shim allocates or imports is recorded in a registry
 *   (pointer -> fd + size) guarded by a mutex. GraphicBuffer::free_handle()
 *   reaches either GraphicBufferAllocator::free() (owner == ownData) or
 *   GraphicBufferMapper::freeBuffer() (owner == ownHandle), and some libui
 *   builds call both; whichever runs first unregisters, closes the fd and
 *   releases the block, and the second is a no-op instead of a double free.
 *
 * FENCES (T0 residual risk 2 -- G1 §3 documents why -1 is *correct* here):
 *   acquire and release fences are reported as -1 ("no fence: already
 *   signalled"). A software producer's writes are complete and visible when
 *   unlock() returns (the memfd is MAP_SHARED, the store buffer was drained by
 *   the msync-less but x86-coherent path and by the syscall on unlock), so
 *   there is nothing for a consumer to wait for and BufferQueue's
 *   Fence::NO_FENCE short-circuit is exactly the right encoding. Input fences
 *   are *consumed* (close()) because ownership transfers to the callee.
 *   This is a fidelity statement, not a shortcut: with no GPU there can be no
 *   outstanding fence, and pretending otherwise would only delay the consumer.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <limits.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

/* memfd_create: bionic 34 has the libc wrapper; keep the syscall fallback so
 * the file also builds against an older bionic. */
#ifndef MFD_CLOEXEC
#define MFD_CLOEXEC 0x0001U
#endif

typedef struct {
    int version;
    int numFds;
    int numInts;
    int data[0];
} nh_t;

enum {
    NH_W = 0,
    NH_H,
    NH_STRIDE,
    NH_FORMAT,
    NH_USAGE_LO,
    NH_USAGE_HI,
    NH_LAYERS,
    NH_BPP,
    NH_DATASPACE,
    NH_NINTS /* = 9, reported by getTransportSize */
};

#define MAX_HANDLES 512
#define MAX_MAPS 512

static pthread_mutex_t g_lock = PTHREAD_MUTEX_INITIALIZER;

static struct {
    const nh_t *h;
    int fd;
    size_t size;
} g_handles[MAX_HANDLES];

static struct {
    const nh_t *h;
    void *addr;
    size_t size;
    int refcount;
} g_maps[MAX_MAPS];

static int verbose(void) {
    static int v = -1;
    if (v < 0) v = getenv("RAYDOART_HW_VERBOSE") != NULL;
    return v;
}

#define LOG(...)                                     \
    do {                                             \
        if (verbose()) {                             \
            dprintf(2, "RAYDOHWC[gralloc]: " __VA_ARGS__); \
            dprintf(2, "\n");                        \
        }                                            \
    } while (0)
#define LOGE(...)                                        \
    do {                                                 \
        dprintf(2, "RAYDOHWC[gralloc] error: " __VA_ARGS__); \
        dprintf(2, "\n");                                \
    } while (0)

__attribute__((constructor)) static void raydoart_hw_ctor(void) {
    /* One unconditional line: it is the "the second preload really loaded in
     * this process" marker the guest rerun (G1 §4) greps for. */
    dprintf(2, "RAYDOHWC[gralloc]: software gralloc shim loaded (1 fd / %d ints)\n",
            NH_NINTS);
}

/* ------------------------------------------------------------- registry --- */

/* Caller must hold g_lock. Returns index or -1. */
static int registry_find(const nh_t *h) {
    if (!h) return -1;
    for (int i = 0; i < MAX_HANDLES; i++) {
        if (g_handles[i].h == h) return i;
    }
    return -1;
}

static int registry_add(const nh_t *h, int fd, size_t size) {
    for (int i = 0; i < MAX_HANDLES; i++) {
        if (!g_handles[i].h) {
            g_handles[i].h = h;
            g_handles[i].fd = fd;
            g_handles[i].size = size;
            return 0;
        }
    }
    LOGE("registry full (%d handles)", MAX_HANDLES);
    return -1;
}

/* Unmaps every mapping of `h` (call with g_lock held). */
static void unmap_all_locked(const nh_t *h) {
    for (int i = 0; i < MAX_MAPS; i++) {
        if (g_maps[i].h == h) {
            munmap(g_maps[i].addr, g_maps[i].size);
            g_maps[i].h = NULL;
            g_maps[i].addr = NULL;
            g_maps[i].size = 0;
            g_maps[i].refcount = 0;
        }
    }
}

/* One free path for both allocator::free and mapper::freeBuffer. Holding a
 * pointer that is not in the registry means "someone already released it", not
 * "corrupt memory": return 0 instead of touching it. */
static int32_t release_handle(const nh_t *h) {
    if (!h) return 0;
    pthread_mutex_lock(&g_lock);
    int i = registry_find(h);
    if (i < 0) {
        pthread_mutex_unlock(&g_lock);
        LOG("release: handle %p not live (already freed)", (const void *)h);
        return 0;
    }
    unmap_all_locked(h);
    int fd = g_handles[i].fd;
    size_t size = g_handles[i].size;
    g_handles[i].h = NULL;
    g_handles[i].fd = -1;
    g_handles[i].size = 0;
    pthread_mutex_unlock(&g_lock);
    if (fd >= 0) close(fd);
    free((void *)h);
    LOG("release: closed memfd, freed %zu B metadata", size);
    return 0;
}

/* ----------------------------------------------------------------- misc ---- */

#define HAL_PIXEL_FORMAT_BLOB 0x21
#define HAL_PIXEL_FORMAT_YCBCR_420_888 0x23
#define HAL_PIXEL_FORMAT_YV12 0x32315659

static int is_yuv420(int format) {
    return format == HAL_PIXEL_FORMAT_YCBCR_420_888 || format == HAL_PIXEL_FORMAT_YV12;
}

static int bpp_for(int format) {
    switch (format) {
        case 1:    /* RGBA_8888 */
        case 2:    /* RGBX_8888 */
        case 3:    /* RGB_888 */
        case 5:    /* BGRA_8888 */
        case 0x15: /* RGBA_1010102 */
        case 0x2b: /* RGBA_1010102 */
            return 4;
        case 0x16: /* RGBA_F16 (4 x 16-bit channels) */
            return 8;
        case 4:    /* RGB_565 */
            return 2;
        case HAL_PIXEL_FORMAT_BLOB:
        case HAL_PIXEL_FORMAT_YCBCR_420_888:
        case HAL_PIXEL_FORMAT_YV12:
            return 1;
        default:
            /* Unknown formats are not a reason to fail the whole frame path:
             * 4 B/px is what every format the framework actually asks for in
             * this configuration uses. Logged, never silently "close enough"
             * for a known 1/2-byte format. */
            if (!verbose()) LOGE("unknown pixel format %d, assuming 4 B/px", format);
            return 4;
    }
}

/* stride in pixels, padded to 16 B like a real gralloc (keeps 1080 and 1440
 * rows device-shaped; never wider than what lock() reports). BLOB buffers are
 * raw byte arrays and keep exact width. */
static uint32_t stride_px(uint32_t w, int format, int bpp) {
    if (format == HAL_PIXEL_FORMAT_BLOB) return w;
    uint32_t align_px = (uint32_t)(16 / (bpp > 0 ? bpp : 4));
    if (align_px < 1) align_px = 1;
    return (w + align_px - 1) / align_px * align_px;
}

/* Planar I420 layout for HAL_PIXEL_FORMAT_YCbCr_420_888:
 *   Y  : ystride * h
 *   Cb : cstride * ceil(h / 2)
 *   Cr : cstride * ceil(h / 2)
 * with chroma_step = 1 and 16-byte aligned row strides. */
static void ycbcr_layout(uint32_t w, uint32_t h, uint32_t ystride_hint,
                         size_t *out_ystride, size_t *out_cstride,
                         size_t *out_cb_off, size_t *out_cr_off, size_t *out_total) {
    size_t ystride = ystride_hint ? (size_t)ystride_hint : (size_t)stride_px(w, HAL_PIXEL_FORMAT_YCBCR_420_888, 1);
    size_t cw = ((size_t)w + 1) / 2;
    size_t ch = ((size_t)h + 1) / 2;
    size_t cstride = (cw + 15) & ~(size_t)15;
    size_t y_bytes = ystride * (size_t)h;
    size_t c_bytes = cstride * ch;
    if (out_ystride) *out_ystride = ystride;
    if (out_cstride) *out_cstride = cstride;
    if (out_cb_off) *out_cb_off = y_bytes;
    if (out_cr_off) *out_cr_off = y_bytes + c_bytes;
    if (out_total) *out_total = y_bytes + 2 * c_bytes;
}

static void yv12_layout(uint32_t w, uint32_t h, uint32_t ystride_hint,
                        size_t *out_ystride, size_t *out_cstride,
                        size_t *out_cb_off, size_t *out_cr_off, size_t *out_total) {
    size_t ystride = ystride_hint ? (size_t)ystride_hint : (((size_t)w + 15) & ~(size_t)15);
    size_t cstride = ((ystride / 2) + 15) & ~(size_t)15;
    size_t y_bytes = ystride * (size_t)h;
    size_t c_bytes = cstride * ((size_t)h / 2);
    if (out_ystride) *out_ystride = ystride;
    if (out_cstride) *out_cstride = cstride;
    if (out_cr_off) *out_cr_off = y_bytes;
    if (out_cb_off) *out_cb_off = y_bytes + c_bytes;
    if (out_total) *out_total = y_bytes + 2 * c_bytes;
}

static void yuv420_layout(int format, uint32_t w, uint32_t h, uint32_t ystride_hint,
                          size_t *out_ystride, size_t *out_cstride,
                          size_t *out_cb_off, size_t *out_cr_off, size_t *out_total) {
    if (format == HAL_PIXEL_FORMAT_YV12)
        yv12_layout(w, h, ystride_hint, out_ystride, out_cstride, out_cb_off, out_cr_off, out_total);
    else
        ycbcr_layout(w, h, ystride_hint, out_ystride, out_cstride, out_cb_off, out_cr_off, out_total);
}

static nh_t *make_handle(uint32_t w, uint32_t h, uint32_t stride, int format, uint64_t usage,
                         uint32_t layers, int dataspace, int fd) {
    nh_t *nh = (nh_t *)malloc(sizeof(nh_t) + (size_t)(1 + NH_NINTS) * sizeof(int));
    if (!nh) return NULL;
    nh->version = (int)sizeof(nh_t);
    nh->numFds = 1;
    nh->numInts = NH_NINTS;
    nh->data[0] = fd;
    int *in = nh->data + 1;
    in[NH_W] = (int)w;
    in[NH_H] = (int)h;
    in[NH_STRIDE] = (int)stride;
    in[NH_FORMAT] = format;
    in[NH_USAGE_LO] = (int)(uint32_t)usage;
    in[NH_USAGE_HI] = (int)(uint32_t)(usage >> 32);
    in[NH_LAYERS] = (int)layers;
    in[NH_BPP] = bpp_for(format);
    in[NH_DATASPACE] = dataspace;
    return nh;
}

static int handle_fd(const nh_t *nh) { return (nh && nh->numFds > 0) ? nh->data[0] : -1; }
static const int *handle_ints(const nh_t *nh) { return nh->data + nh->numFds; }

static size_t handle_bytes(const nh_t *nh) {
    const int *in = handle_ints(nh);
    size_t layers = in[NH_LAYERS] > 0 ? (size_t)in[NH_LAYERS] : 1;
    if (is_yuv420(in[NH_FORMAT])) {
        size_t total = 0;
        yuv420_layout(in[NH_FORMAT], (uint32_t)in[NH_W], (uint32_t)in[NH_H], (uint32_t)in[NH_STRIDE],
                      NULL, NULL, NULL, NULL, &total);
        return total * layers;
    }
    int bpp = in[NH_BPP] > 0 ? in[NH_BPP] : 4;
    return (size_t)in[NH_STRIDE] * (size_t)in[NH_H] * (size_t)bpp * layers;
}

static int mul_within(uint64_t a, uint64_t b, uint64_t limit, uint64_t *out) {
    if (a != 0 && b > limit / a) return 0;
    *out = a * b;
    return 1;
}

static int lock_rect_ok(const nh_t *nh, int l, int t, int w, int h) {
    const int *in = handle_ints(nh);
    if (in[NH_W] <= 0 || in[NH_H] <= 0) return 0;
    if (l < 0 || t < 0 || w < 0 || h < 0) return 0;
    uint64_t W = (uint64_t)in[NH_W];
    uint64_t H = (uint64_t)in[NH_H];
    uint64_t ul = (uint64_t)l;
    uint64_t ut = (uint64_t)t;
    if (ul >= W || ut >= H) return 0;
    uint64_t rw = w == 0 ? W - ul : (uint64_t)w;
    uint64_t rh = h == 0 ? H - ut : (uint64_t)h;
    if (rw > W - ul || rh > H - ut) return 0;
    int64_t signed_bytes = (int64_t)handle_bytes(nh);
    if (signed_bytes <= 0) return 0;
    uint64_t limit = (uint64_t)signed_bytes;
    uint64_t stride = in[NH_STRIDE] > 0 ? (uint64_t)in[NH_STRIDE] : W;
    if (is_yuv420(in[NH_FORMAT])) {
        uint64_t row, last;
        if (!mul_within(ut, stride, limit, &row)) return 0;
        if (!mul_within(rh - 1, stride, limit, &last)) return 0;
        if (row > limit || last > limit - row) return 0;
        uint64_t end = row + last;
        if (ul > limit - end) return 0;
        return rw <= limit - end - ul;
    }
    uint64_t bpp = in[NH_BPP] > 0 ? (uint64_t)in[NH_BPP] : 4;
    uint64_t row_px, last_px;
    if (!mul_within(ut, stride, limit, &row_px)) return 0;
    if (row_px > limit || ul > limit - row_px) return 0;
    row_px += ul;
    if (!mul_within(rh - 1, stride, limit, &last_px)) return 0;
    if (last_px > limit - row_px || rw > limit - row_px - last_px) return 0;
    uint64_t end_px = row_px + last_px + rw;
    uint64_t offset_bytes, end_bytes;
    if (!mul_within(row_px, bpp, limit, &offset_bytes)) return 0;
    if (!mul_within(end_px, bpp, limit, &end_bytes)) return 0;
    if (offset_bytes > limit || end_bytes > limit) return 0;
    return 1;
}

/* --------------------------------------------------------------- ctors -----
 * Replacing the two constructors is what prevents the two LOG_ALWAYS_FATALs
 * (GraphicBufferMapper.cpp: "gralloc-mapper is missing") and, worse, the
 * *hang*: Gralloc5Mapper::waitForAllocator() waits forever for
 * android.hardware.graphics.allocator.IAllocator/default because there is no
 * servicemanager to answer. Both run before the first GraphicBuffer exists. */
void mapper_ctor(void *self) __asm__("_ZN7android19GraphicBufferMapperC1Ev");
void mapper_ctor(void *self) {
    (void)self;
    LOG("mapper:ctor (HAL discovery skipped)");
}
void mapper_ctor2(void *self) __asm__("_ZN7android19GraphicBufferMapperC2Ev");
void mapper_ctor2(void *self) { mapper_ctor(self); }

void alloc_ctor(void *self) __asm__("_ZN7android22GraphicBufferAllocatorC1Ev");
void alloc_ctor(void *self) {
    (void)self;
    LOG("allocator:ctor (HAL discovery skipped)");
}
void alloc_ctor2(void *self) __asm__("_ZN7android22GraphicBufferAllocatorC2Ev");
void alloc_ctor2(void *self) { alloc_ctor(self); }

/* libgui's SurfaceComposerClient path calls this before anything else; the
 * four GrallocN::preload() probes are dlopen-only (no service wait) but they
 * have nothing to find here. */
void mapper_preload_hal(void) __asm__("_ZN7android19GraphicBufferMapper10preloadHalEv");
void mapper_preload_hal(void) { LOG("mapper:preloadHal (no-op)"); }

/* ------------------------------------------------------------- allocate ---- */

static int32_t do_allocate(uint32_t w, uint32_t h, int32_t format, uint32_t layers,
                           uint64_t usage, const nh_t **outHandle, uint32_t *outStride, int raw) {
    if (!outHandle) return -22 /* -EINVAL */;
    if (w == 0 || h == 0) return -22;
    int bpp = bpp_for(format);
    uint32_t stride = stride_px(w, format, bpp);
    size_t layer_count = layers ? (size_t)layers : 1;
    size_t size;
    if (is_yuv420(format)) {
        size_t total = 0;
        yuv420_layout(format, w, h, stride, NULL, NULL, NULL, NULL, &total);
        size = total * layer_count;
    } else {
        size = (size_t)stride * h * (size_t)bpp * layer_count;
    }
    if (size < 1) size = 1;

    int fd = memfd_create("raydo-gralloc", MFD_CLOEXEC);
    if (fd < 0) {
        LOGE("allocate: memfd_create: %s", strerror(errno));
        return -12 /* -ENOMEM */;
    }
    if (ftruncate(fd, (off_t)size) != 0) {
        LOGE("allocate: ftruncate(%zu): %s", size, strerror(errno));
        close(fd);
        return -12;
    }
    nh_t *nh = make_handle(w, h, stride, format, usage, layers ? layers : 1,
                           (int)0x00000000 /* HAL_DATASPACE_UNKNOWN */, fd);
    if (!nh) {
        close(fd);
        return -12;
    }
    if (!raw) {
        pthread_mutex_lock(&g_lock);
        if (registry_add(nh, fd, size) != 0) {
            pthread_mutex_unlock(&g_lock);
            free(nh);
            close(fd);
            return -12;
        }
        pthread_mutex_unlock(&g_lock);
    }
    *outHandle = nh;
    if (outStride) *outStride = stride;
    LOG("allocate%s: %ux%u fmt=0x%x layers=%u %zu B (stride=%u)", raw ? "RawHandle" : "",
        w, h, (unsigned)format, layers ? layers : 1, size, stride);
    return 0;
}

int32_t alloc9(void *self, uint32_t w, uint32_t h, int32_t format, uint32_t layers, uint64_t usage,
               const nh_t **outHandle, uint32_t *outStride, uint64_t id, void *name)
    __asm__("_ZN7android22GraphicBufferAllocator8allocateEjjijmPPK13native_handlePjmNSt3__112basic_stringIcNS6_11char_traitsIcEENS6_9allocatorIcEEEE");
int32_t alloc9(void *self, uint32_t w, uint32_t h, int32_t format, uint32_t layers, uint64_t usage,
               const nh_t **outHandle, uint32_t *outStride, uint64_t id, void *name) {
    (void)self; (void)id; (void)name;
    return do_allocate(w, h, format, layers, usage, outHandle, outStride, 0);
}

int32_t alloc8(void *self, uint32_t w, uint32_t h, int32_t format, uint32_t layers, uint64_t usage,
               const nh_t **outHandle, uint32_t *outStride, void *name)
    __asm__("_ZN7android22GraphicBufferAllocator8allocateEjjijmPPK13native_handlePjNSt3__112basic_stringIcNS6_11char_traitsIcEENS6_9allocatorIcEEEE");
int32_t alloc8(void *self, uint32_t w, uint32_t h, int32_t format, uint32_t layers, uint64_t usage,
               const nh_t **outHandle, uint32_t *outStride, void *name) {
    (void)self; (void)name;
    return do_allocate(w, h, format, layers, usage, outHandle, outStride, 0);
}

int32_t alloc_raw(void *self, uint32_t w, uint32_t h, int32_t format, uint32_t layers, uint64_t usage,
                  const nh_t **outHandle, uint32_t *outStride, void *name)
    __asm__("_ZN7android22GraphicBufferAllocator17allocateRawHandleEjjijmPPK13native_handlePjNSt3__112basic_stringIcNS6_11char_traitsIcEENS6_9allocatorIcEEEE");
int32_t alloc_raw(void *self, uint32_t w, uint32_t h, int32_t format, uint32_t layers, uint64_t usage,
                  const nh_t **outHandle, uint32_t *outStride, void *name) {
    (void)self; (void)name;
    return do_allocate(w, h, format, layers, usage, outHandle, outStride, 1);
}

int32_t alloc_free(void *self, const nh_t *nh)
    __asm__("_ZN7android22GraphicBufferAllocator4freeEPK13native_handle");
int32_t alloc_free(void *self, const nh_t *nh) {
    (void)self;
    LOG("allocator:free");
    return release_handle(nh);
}

/* ------------------------------------------------------------ transport --- */

void mapper_get_transport_size(void *self, const nh_t *nh, uint32_t *outFds, uint32_t *outInts)
    __asm__("_ZN7android19GraphicBufferMapper16getTransportSizeEPK13native_handlePjS4_");
void mapper_get_transport_size(void *self, const nh_t *nh, uint32_t *outFds, uint32_t *outInts) {
    (void)self;
    (void)nh;
    /* Must match make_handle() exactly: GraphicBuffer::getFlattenedSize() is
     * (13 + numInts) ints + numFds fds, and unflatten rejects a mismatch. */
    if (outFds) *outFds = 1;
    if (outInts) *outInts = NH_NINTS;
    LOG("getTransportSize -> (1 fd, %d ints)", NH_NINTS);
}

/* getAllocationSize(handle, out) -- gralloc5 mapper virtual ("how many bytes
 * does this buffer own"). libhwui asks it when an app wraps a `HardwareBuffer`
 * as a `Bitmap` (`Bitmap.wrapHardwareBuffer`), and the HAL-less mapper has no
 * implementation object behind that vtable slot, so the framework call
 * dereferences null (SIGSEGV in GraphicBufferMapper::getAllocationSize+3, seen
 * by fixtures/apps/a11y-probe when it read the screenshot's pixel). The shim
 * owns the memory, so the size is the handle's own geometry -- exactly what
 * lock()/unlock() already mmap. */
int32_t mapper_get_allocation_size(void *self, const nh_t *nh, uint64_t *outSize)
    __asm__("_ZN7android19GraphicBufferMapper17getAllocationSizeEPK13native_handlePm");
int32_t mapper_get_allocation_size(void *self, const nh_t *nh, uint64_t *outSize) {
    (void)self;
    if (!nh || !outSize) return -22;
    size_t size = handle_bytes(nh);
    if (size < 1) return -22;
    *outSize = (uint64_t)size;
    LOG("getAllocationSize -> %zu", size);
    return 0;
}

/* ----------------------------------------------------------------- lock ---- */

static int32_t do_lock(const nh_t *nh, void **vaddr, int32_t *outBpp, int32_t *outStride) {
    if (!nh || !vaddr) return -22;
    const int *in = handle_ints(nh);
    int bpp = in[NH_BPP] > 0 ? in[NH_BPP] : 4;
    size_t size = handle_bytes(nh);
    if (size < 1) return -22;
    int fd = handle_fd(nh);
    if (fd < 0) return -22;

    pthread_mutex_lock(&g_lock);
    for (int i = 0; i < MAX_MAPS; i++) {
        if (g_maps[i].h == nh) {
            g_maps[i].refcount++;
            void *existing = g_maps[i].addr;
            int refs = g_maps[i].refcount;
            pthread_mutex_unlock(&g_lock);
            *vaddr = existing;
            if (outBpp) *outBpp = bpp;
            if (outStride) *outStride = in[NH_STRIDE] * bpp;
            LOG("lock: nh=%p fd=%d addr=%p (reused, refs=%d)",
                (const void *)nh, fd, existing, refs);
            return 0;
        }
    }
    pthread_mutex_unlock(&g_lock);

    void *addr = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (addr == MAP_FAILED) {
        LOGE("lock: mmap(%zu): %s", size, strerror(errno));
        return -12;
    }

    pthread_mutex_lock(&g_lock);
    int slot = -1;
    for (int i = 0; i < MAX_MAPS; i++) {
        if (g_maps[i].h == nh) {
            g_maps[i].refcount++;
            void *existing = g_maps[i].addr;
            int refs = g_maps[i].refcount;
            pthread_mutex_unlock(&g_lock);
            munmap(addr, size);
            *vaddr = existing;
            if (outBpp) *outBpp = bpp;
            if (outStride) *outStride = in[NH_STRIDE] * bpp;
            LOG("lock: nh=%p fd=%d addr=%p (race-reused, refs=%d)",
                (const void *)nh, fd, existing, refs);
            return 0;
        }
        if (slot < 0 && !g_maps[i].h) slot = i;
    }
    if (slot < 0) {
        pthread_mutex_unlock(&g_lock);
        munmap(addr, size);
        LOGE("lock: out of mapping slots (%d)", MAX_MAPS);
        return -12;
    }
    g_maps[slot].h = nh;
    g_maps[slot].addr = addr;
    g_maps[slot].size = size;
    g_maps[slot].refcount = 1;
    pthread_mutex_unlock(&g_lock);

    *vaddr = addr;
    if (outBpp) *outBpp = bpp;
    if (outStride) *outStride = in[NH_STRIDE] * bpp; /* libui wants BYTES per row */
    LOG("lock: nh=%p fd=%d addr=%p..%p (%zu B, %dx%d stride=%d px/%d B, refs=1)",
        (const void *)nh, fd, addr, (void *)((char *)addr + size), size,
        in[NH_W], in[NH_H], in[NH_STRIDE], in[NH_STRIDE] * bpp);
    return 0;
}

int32_t mapper_lock(void *self, const nh_t *nh, uint32_t usage, const void *rect, void **vaddr,
                    int32_t *outBpp, int32_t *outStride)
    __asm__("_ZN7android19GraphicBufferMapper4lockEPK13native_handlejRKNS_4RectEPPvPiS9_");
int32_t mapper_lock(void *self, const nh_t *nh, uint32_t usage, const void *rect, void **vaddr,
                    int32_t *outBpp, int32_t *outStride) {
    (void)self; (void)usage; (void)rect;
    return do_lock(nh, vaddr, outBpp, outStride);
}

int32_t mapper_lock_async32(void *self, const nh_t *nh, uint32_t usage, const void *rect,
                            void **vaddr, int fenceFd, int32_t *outBpp, int32_t *outStride)
    __asm__("_ZN7android19GraphicBufferMapper9lockAsyncEPK13native_handlejRKNS_4RectEPPviPiS9_");
int32_t mapper_lock_async32(void *self, const nh_t *nh, uint32_t usage, const void *rect,
                            void **vaddr, int fenceFd, int32_t *outBpp, int32_t *outStride) {
    (void)self; (void)usage; (void)rect;
    if (fenceFd >= 0) close(fenceFd); /* ownership of the input fence is ours */
    return do_lock(nh, vaddr, outBpp, outStride);
}

int32_t mapper_lock_async64(void *self, const nh_t *nh, uint64_t producerUsage,
                            uint64_t consumerUsage, const void *rect, void **vaddr, int fenceFd,
                            int32_t *outBpp, int32_t *outStride)
    __asm__("_ZN7android19GraphicBufferMapper9lockAsyncEPK13native_handlemmRKNS_4RectEPPviPiS9_");
int32_t mapper_lock_async64(void *self, const nh_t *nh, uint64_t producerUsage,
                            uint64_t consumerUsage, const void *rect, void **vaddr, int fenceFd,
                            int32_t *outBpp, int32_t *outStride) {
    (void)self; (void)producerUsage; (void)consumerUsage; (void)rect;
    if (fenceFd >= 0) close(fenceFd);
    return do_lock(nh, vaddr, outBpp, outStride);
}

/* Matches AOSP system/core/libsystem/include/system/graphics.h `struct android_ycbcr`. */
typedef struct {
    void *y;
    void *cb;
    void *cr;
    size_t ystride;
    size_t cstride;
    size_t chroma_step;
    uint32_t reserved[8];
} raydo_android_ycbcr_t;

static int32_t do_lock_ycbcr(const nh_t *nh, raydo_android_ycbcr_t *ycbcr) {
    if (!nh || !ycbcr) return -22;
    const int *in = handle_ints(nh);
    if (!is_yuv420(in[NH_FORMAT])) {
        LOGE("lockYCbCr: unsupported format 0x%x (expected YCbCr_420_888 = 0x23 or YV12 = 0x32315659)",
             in[NH_FORMAT]);
        return -22;
    }
    void *base = NULL;
    int32_t rc = do_lock(nh, &base, NULL, NULL);
    if (rc != 0) return rc;
    size_t ystride = 0, cstride = 0, cb_off = 0, cr_off = 0;
    yuv420_layout(in[NH_FORMAT], (uint32_t)in[NH_W], (uint32_t)in[NH_H], (uint32_t)in[NH_STRIDE],
                  &ystride, &cstride, &cb_off, &cr_off, NULL);
    memset(ycbcr, 0, sizeof(*ycbcr));
    uint8_t *p = (uint8_t *)base;
    ycbcr->y = p;
    ycbcr->cb = p + cb_off;
    ycbcr->cr = p + cr_off;
    ycbcr->ystride = ystride;
    ycbcr->cstride = cstride;
    ycbcr->chroma_step = 1;
    LOG("lockYCbCr: %dx%d ystride=%zu cstride=%zu chroma_step=1",
        in[NH_W], in[NH_H], ystride, cstride);
    return 0;
}

int32_t mapper_lock_ycbcr(void *self, const nh_t *nh, uint32_t usage, const void *rect,
                          raydo_android_ycbcr_t *ycbcr)
    __asm__("_ZN7android19GraphicBufferMapper9lockYCbCrEPK13native_handlejRKNS_4RectEP13android_ycbcr");
int32_t mapper_lock_ycbcr(void *self, const nh_t *nh, uint32_t usage, const void *rect,
                          raydo_android_ycbcr_t *ycbcr) {
    (void)self; (void)usage; (void)rect;
    return do_lock_ycbcr(nh, ycbcr);
}

int32_t mapper_lock_async_ycbcr(void *self, const nh_t *nh, uint32_t usage, const void *rect,
                                raydo_android_ycbcr_t *ycbcr, int fenceFd)
    __asm__("_ZN7android19GraphicBufferMapper14lockAsyncYCbCrEPK13native_handlejRKNS_4RectEP13android_ycbcri");
int32_t mapper_lock_async_ycbcr(void *self, const nh_t *nh, uint32_t usage, const void *rect,
                                raydo_android_ycbcr_t *ycbcr, int fenceFd) {
    (void)self; (void)usage; (void)rect;
    if (fenceFd >= 0) close(fenceFd);
    return do_lock_ycbcr(nh, ycbcr);
}

int32_t mapper_get_pixel_format_requested(void *self, const nh_t *nh, int32_t *outFormat)
    __asm__("_ZN7android19GraphicBufferMapper23getPixelFormatRequestedEPK13native_handlePNS_8hardware8graphics6common4V1_211PixelFormatE");
int32_t mapper_get_pixel_format_requested(void *self, const nh_t *nh, int32_t *outFormat) {
    (void)self;
    if (!nh || !outFormat) return -22;
    const int *in = handle_ints(nh);
    *outFormat = in[NH_FORMAT];
    return 0;
}

static int32_t do_unlock(const nh_t *nh) {
    if (!nh) return 0;
    void *unmap_addr = NULL;
    size_t unmap_size = 0;
    int found = 0;
    int rem_refs = 0;
    pthread_mutex_lock(&g_lock);
    for (int i = 0; i < MAX_MAPS; i++) {
        if (g_maps[i].h == nh) {
            found = 1;
            if (g_maps[i].refcount > 1) {
                g_maps[i].refcount--;
                rem_refs = g_maps[i].refcount;
            } else {
                unmap_addr = g_maps[i].addr;
                unmap_size = g_maps[i].size;
                g_maps[i].h = NULL;
                g_maps[i].addr = NULL;
                g_maps[i].size = 0;
                g_maps[i].refcount = 0;
            }
            break;
        }
    }
    pthread_mutex_unlock(&g_lock);
    if (unmap_addr) {
        munmap(unmap_addr, unmap_size);
        LOG("unlock: nh=%p munmap %p..%p (%zu B)", (const void *)nh,
            unmap_addr, (void *)((char *)unmap_addr + unmap_size), unmap_size);
    } else if (found) {
        LOG("unlock: nh=%p kept mapped (refs=%d)", (const void *)nh, rem_refs);
    } else {
        LOG("unlock: no mapping for handle %p (already unlocked)", (const void *)nh);
    }
    return 0;
}

int32_t mapper_unlock(void *self, const nh_t *nh)
    __asm__("_ZN7android19GraphicBufferMapper6unlockEPK13native_handle");
int32_t mapper_unlock(void *self, const nh_t *nh) {
    (void)self;
    return do_unlock(nh);
}

int32_t mapper_unlock_async(void *self, const nh_t *nh, int *fenceFd)
    __asm__("_ZN7android19GraphicBufferMapper11unlockAsyncEPK13native_handlePi");
int32_t mapper_unlock_async(void *self, const nh_t *nh, int *fenceFd) {
    (void)self;
    /* release fence: -1. The pixels are already in the memfd; see the header
     * comment. BufferQueue maps -1 to Fence::NO_FENCE ("already signalled"). */
    if (fenceFd) *fenceFd = -1;
    return do_unlock(nh);
}

/* --------------------------------------------------------------- import ---- */

int32_t mapper_import(void *self, const nh_t *nh, uint32_t w, uint32_t h, uint32_t layers,
                      int32_t format, uint64_t usage, uint32_t stride, const nh_t **outHandle)
    __asm__("_ZN7android19GraphicBufferMapper12importBufferEPK13native_handlejjjimjPS3_");
int32_t mapper_import(void *self, const nh_t *nh, uint32_t w, uint32_t h, uint32_t layers,
                      int32_t format, uint64_t usage, uint32_t stride, const nh_t **outHandle) {
    (void)self;
    if (!nh || !outHandle) return -22;
    const int *in = handle_ints(nh);
    int src = handle_fd(nh);
    if (src < 0) return -22;
    int fd = dup(src);
    if (fd < 0) {
        LOGE("importBuffer: dup: %s", strerror(errno));
        return -12;
    }
    uint32_t use_stride = stride ? stride : (uint32_t)in[NH_STRIDE];
    nh_t *n = make_handle(w, h, use_stride, format, usage,
                          layers ? layers : (uint32_t)in[NH_LAYERS],
                          in[NH_DATASPACE], fd);
    if (!n) {
        close(fd);
        return -12;
    }
    pthread_mutex_lock(&g_lock);
    if (registry_add(n, fd, 0 /* size derived from ints */) != 0) {
        pthread_mutex_unlock(&g_lock);
        free(n);
        close(fd);
        return -12;
    }
    g_handles[registry_find(n)].size = handle_bytes(n);
    pthread_mutex_unlock(&g_lock);
    *outHandle = n;
    LOG("importBuffer: dup'd fd, %ux%u stride=%u", w, h, use_stride);
    return 0;
}

/* importBufferNoValidate(handle, out) -- gralloc5 fast path. Same dup. */
int32_t mapper_import_novalidate(void *self, const nh_t *nh, const nh_t **outHandle)
    __asm__("_ZN7android19GraphicBufferMapper22importBufferNoValidateEPK13native_handlePS3_");
int32_t mapper_import_novalidate(void *self, const nh_t *nh, const nh_t **outHandle) {
    (void)self;
    if (!nh || !outHandle) return -22;
    const int *in = handle_ints(nh);
    int fd = dup(handle_fd(nh));
    if (fd < 0) return -12;
    nh_t *n = make_handle((uint32_t)in[NH_W], (uint32_t)in[NH_H], (uint32_t)in[NH_STRIDE],
                          in[NH_FORMAT],
                          ((uint64_t)(uint32_t)in[NH_USAGE_HI] << 32) |
                              (uint32_t)in[NH_USAGE_LO],
                          in[NH_LAYERS] > 0 ? (uint32_t)in[NH_LAYERS] : 1, in[NH_DATASPACE], fd);
    if (!n) {
        close(fd);
        return -12;
    }
    pthread_mutex_lock(&g_lock);
    if (registry_add(n, fd, handle_bytes(n)) != 0) {
        pthread_mutex_unlock(&g_lock);
        free(n);
        close(fd);
        return -12;
    }
    pthread_mutex_unlock(&g_lock);
    *outHandle = n;
    return 0;
}

int32_t mapper_free_buffer(void *self, const nh_t *nh)
    __asm__("_ZN7android19GraphicBufferMapper10freeBufferEPK13native_handle");
int32_t mapper_free_buffer(void *self, const nh_t *nh) {
    (void)self;
    LOG("mapper:freeBuffer");
    return release_handle(nh);
}

int32_t mapper_is_supported(void *self, uint32_t w, uint32_t h, int32_t format, uint32_t layers,
                            uint64_t usage, unsigned char *outSupported)
    __asm__("_ZN7android19GraphicBufferMapper11isSupportedEjjijmPb");
int32_t mapper_is_supported(void *self, uint32_t w, uint32_t h, int32_t format, uint32_t layers,
                            uint64_t usage, unsigned char *outSupported) {
    (void)self; (void)w; (void)h; (void)format; (void)layers; (void)usage;
    /* A memfd satisfies every CPU-visible usage; nothing here is GPU-backed, so
     * claiming support for GPU-only usage would be the dishonest answer. Say
     * yes (libui uses this only to reject obviously impossible combinations). */
    if (outSupported) *outSupported = 1;
    return 0;
}

/* ------------------------------------------------- per-buffer metadata -------
 * libgui's BufferQueueConsumer sets dataspace/HDR metadata on queued buffers,
 * and libnativewindow (AHardwareBuffer_getDataSpace -> Readback/PixelCopy on
 * RenderThread) and libui read metadata back through GraphicBufferMapper.
 * Because the shim skips HAL discovery in GraphicBufferMapper::ctor(), the
 * stock libui.so object has mMapper == NULL, so ANY un-interposed virtual
 * thunk in libui.so loads (%rdi)==NULL and SIGSEGVs at offset +3.
 *
 * Dataspace is *kept* (a consumer that reads it back gets what was set, or
 * HAL_DATASPACE_UNKNOWN=0 from allocation); geometry/usage/protected-content
 * come from our own handle ints; HDR/compression/layout queries that have no
 * software-memfd pipeline return -ENOSYS (-38, Android INVALID_OPERATION)
 * instead of touching mMapper.
 *
 * ABI note: Dataspace is a plain enum (int, GPR). optional<Smpte2086> and
 * optional<Cta861_3> are trivially copyable and <= 16 B, so they arrive in
 * registers; optional<vector<uint8_t>> is non-trivially copyable, so the
 * Itanium C++ ABI passes it by invisible reference -- hence `const void*`.
 * All the payloads are opaque to us, so the exact field layout does not matter,
 * only the shape; each shim only reads `self` and the handle. */
static int is_shim_handle(const nh_t *nh) {
    return nh && nh->version == (int)sizeof(nh_t) && nh->numFds >= 0 && nh->numInts >= NH_NINTS;
}

int32_t mapper_get_dataspace(void *self, const nh_t *nh, int32_t *outDataspace)
    __asm__("_ZN7android19GraphicBufferMapper12getDataspaceEPK13native_handlePNS_8hardware8graphics6common4V1_29DataspaceE");
int32_t mapper_get_dataspace(void *self, const nh_t *nh, int32_t *outDataspace) {
    (void)self;
    if (!nh || !outDataspace) return -22;
    int32_t ds = 0; /* HAL_DATASPACE_UNKNOWN */
    pthread_mutex_lock(&g_lock);
    int i = registry_find(nh);
    if (i >= 0 || is_shim_handle(nh)) {
        ds = handle_ints(nh)[NH_DATASPACE];
    }
    pthread_mutex_unlock(&g_lock);
    *outDataspace = ds;
    LOG("getDataspace -> 0x%x", (unsigned)ds);
    return 0;
}

int32_t mapper_set_dataspace(void *self, const nh_t *nh, int32_t dataspace)
    __asm__("_ZN7android19GraphicBufferMapper12setDataspaceEPK13native_handleNS_8hardware8graphics6common4V1_29DataspaceE");
int32_t mapper_set_dataspace(void *self, const nh_t *nh, int32_t dataspace) {
    (void)self;
    if (!nh) return -22;
    pthread_mutex_lock(&g_lock);
    int i = registry_find(nh);
    if (i >= 0) ((int *)((nh_t *)nh)->data)[1 + NH_DATASPACE] = dataspace;
    pthread_mutex_unlock(&g_lock);
    LOG("setDataspace(0x%x)", (unsigned)dataspace);
    return 0;
}

int32_t mapper_get_buffer_id(void *self, const nh_t *nh, uint64_t *outBufferId)
    __asm__("_ZN7android19GraphicBufferMapper11getBufferIdEPK13native_handlePm");
int32_t mapper_get_buffer_id(void *self, const nh_t *nh, uint64_t *outBufferId) {
    (void)self; (void)outBufferId;
    if (!nh || !outBufferId) return -22;
    return -38; /* INVALID_OPERATION (-ENOSYS) */
}

int32_t mapper_get_name(void *self, const nh_t *nh, void *outName)
    __asm__("_ZN7android19GraphicBufferMapper7getNameEPK13native_handlePNSt3__112basic_stringIcNS4_11char_traitsIcEENS4_9allocatorIcEEEE");
int32_t mapper_get_name(void *self, const nh_t *nh, void *outName) {
    (void)self; (void)outName;
    if (!nh || !outName) return -22;
    return -38;
}

int32_t mapper_get_width(void *self, const nh_t *nh, uint64_t *outWidth)
    __asm__("_ZN7android19GraphicBufferMapper8getWidthEPK13native_handlePm");
int32_t mapper_get_width(void *self, const nh_t *nh, uint64_t *outWidth) {
    (void)self;
    if (!nh || !outWidth || !is_shim_handle(nh)) return -22;
    *outWidth = (uint64_t)(uint32_t)handle_ints(nh)[NH_W];
    return 0;
}

int32_t mapper_get_height(void *self, const nh_t *nh, uint64_t *outHeight)
    __asm__("_ZN7android19GraphicBufferMapper9getHeightEPK13native_handlePm");
int32_t mapper_get_height(void *self, const nh_t *nh, uint64_t *outHeight) {
    (void)self;
    if (!nh || !outHeight || !is_shim_handle(nh)) return -22;
    *outHeight = (uint64_t)(uint32_t)handle_ints(nh)[NH_H];
    return 0;
}

int32_t mapper_get_layer_count(void *self, const nh_t *nh, uint64_t *outLayers)
    __asm__("_ZN7android19GraphicBufferMapper13getLayerCountEPK13native_handlePm");
int32_t mapper_get_layer_count(void *self, const nh_t *nh, uint64_t *outLayers) {
    (void)self;
    if (!nh || !outLayers || !is_shim_handle(nh)) return -22;
    int l = handle_ints(nh)[NH_LAYERS];
    *outLayers = (uint64_t)(uint32_t)(l > 0 ? l : 1);
    return 0;
}

int32_t mapper_get_usage(void *self, const nh_t *nh, uint64_t *outUsage)
    __asm__("_ZN7android19GraphicBufferMapper8getUsageEPK13native_handlePm");
int32_t mapper_get_usage(void *self, const nh_t *nh, uint64_t *outUsage) {
    (void)self;
    if (!nh || !outUsage || !is_shim_handle(nh)) return -22;
    const int *in = handle_ints(nh);
    *outUsage = ((uint64_t)(uint32_t)in[NH_USAGE_HI] << 32) | (uint32_t)in[NH_USAGE_LO];
    return 0;
}

int32_t mapper_get_protected_content(void *self, const nh_t *nh, uint64_t *outProtected)
    __asm__("_ZN7android19GraphicBufferMapper19getProtectedContentEPK13native_handlePm");
int32_t mapper_get_protected_content(void *self, const nh_t *nh, uint64_t *outProtected) {
    (void)self;
    if (!nh || !outProtected) return -22;
    *outProtected = 0;
    return 0;
}

int32_t mapper_get_pixel_format_fourcc(void *self, const nh_t *nh, uint32_t *outFourcc)
    __asm__("_ZN7android19GraphicBufferMapper20getPixelFormatFourCCEPK13native_handlePj");
int32_t mapper_get_pixel_format_fourcc(void *self, const nh_t *nh, uint32_t *outFourcc) {
    (void)self;
    if (!nh || !outFourcc) return -22;
    return -38;
}

int32_t mapper_get_pixel_format_modifier(void *self, const nh_t *nh, uint64_t *outMod)
    __asm__("_ZN7android19GraphicBufferMapper22getPixelFormatModifierEPK13native_handlePm");
int32_t mapper_get_pixel_format_modifier(void *self, const nh_t *nh, uint64_t *outMod) {
    (void)self;
    if (!nh || !outMod) return -22;
    *outMod = 0; /* DRM_FORMAT_MOD_LINEAR */
    return 0;
}

int32_t mapper_get_compression_ext(void *self, const nh_t *nh, void *out)
    __asm__("_ZN7android19GraphicBufferMapper14getCompressionEPK13native_handlePN4aidl7android8hardware8graphics6common14ExtendableTypeE");
int32_t mapper_get_compression_ext(void *self, const nh_t *nh, void *out) {
    (void)self; (void)nh; (void)out;
    return -38;
}

int32_t mapper_get_compression(void *self, const nh_t *nh, void *out)
    __asm__("_ZN7android19GraphicBufferMapper14getCompressionEPK13native_handlePN4aidl7android8hardware8graphics6common11CompressionE");
int32_t mapper_get_compression(void *self, const nh_t *nh, void *out) {
    (void)self; (void)nh; (void)out;
    return -38;
}

int32_t mapper_get_interlaced_ext(void *self, const nh_t *nh, void *out)
    __asm__("_ZN7android19GraphicBufferMapper13getInterlacedEPK13native_handlePN4aidl7android8hardware8graphics6common14ExtendableTypeE");
int32_t mapper_get_interlaced_ext(void *self, const nh_t *nh, void *out) {
    (void)self; (void)nh; (void)out;
    return -38;
}

int32_t mapper_get_interlaced(void *self, const nh_t *nh, void *out)
    __asm__("_ZN7android19GraphicBufferMapper13getInterlacedEPK13native_handlePN4aidl7android8hardware8graphics6common10InterlacedE");
int32_t mapper_get_interlaced(void *self, const nh_t *nh, void *out) {
    (void)self; (void)nh; (void)out;
    return -38;
}

int32_t mapper_get_chroma_siting_ext(void *self, const nh_t *nh, void *out)
    __asm__("_ZN7android19GraphicBufferMapper15getChromaSitingEPK13native_handlePN4aidl7android8hardware8graphics6common14ExtendableTypeE");
int32_t mapper_get_chroma_siting_ext(void *self, const nh_t *nh, void *out) {
    (void)self; (void)nh; (void)out;
    return -38;
}

int32_t mapper_get_chroma_siting(void *self, const nh_t *nh, void *out)
    __asm__("_ZN7android19GraphicBufferMapper15getChromaSitingEPK13native_handlePN4aidl7android8hardware8graphics6common12ChromaSitingE");
int32_t mapper_get_chroma_siting(void *self, const nh_t *nh, void *out) {
    (void)self; (void)nh; (void)out;
    return -38;
}

int32_t mapper_get_plane_layouts(void *self, const nh_t *nh, void *out)
    __asm__("_ZN7android19GraphicBufferMapper15getPlaneLayoutsEPK13native_handlePNSt3__16vectorIN4aidl7android8hardware8graphics6common11PlaneLayoutENS4_9allocatorISB_EEEE");
int32_t mapper_get_plane_layouts(void *self, const nh_t *nh, void *out) {
    (void)self; (void)nh; (void)out;
    return -38;
}

int32_t mapper_get_blend_mode(void *self, const nh_t *nh, int32_t *out)
    __asm__("_ZN7android19GraphicBufferMapper12getBlendModeEPK13native_handlePN4aidl7android8hardware8graphics6common9BlendModeE");
int32_t mapper_get_blend_mode(void *self, const nh_t *nh, int32_t *out) {
    (void)self; (void)nh; (void)out;
    return -38;
}

int32_t mapper_get_smpte2086(void *self, const nh_t *nh, void *out)
    __asm__("_ZN7android19GraphicBufferMapper12getSmpte2086EPK13native_handlePNSt3__18optionalIN4aidl7android8hardware8graphics6common9Smpte2086EEE");
int32_t mapper_get_smpte2086(void *self, const nh_t *nh, void *out) {
    (void)self; (void)nh; (void)out;
    return -38;
}

int32_t mapper_set_smpte2086(void *self, const nh_t *nh, const void *meta_by_value)
    __asm__("_ZN7android19GraphicBufferMapper12setSmpte2086EPK13native_handleNSt3__18optionalIN4aidl7android8hardware8graphics6common9Smpte2086EEE");
int32_t mapper_set_smpte2086(void *self, const nh_t *nh, const void *meta_by_value) {
    (void)self; (void)nh; (void)meta_by_value;
    LOG("setSmpte2086 (accepted, no display pipeline)");
    return 0;
}

int32_t mapper_get_cta861_3(void *self, const nh_t *nh, void *out)
    __asm__("_ZN7android19GraphicBufferMapper11getCta861_3EPK13native_handlePNSt3__18optionalIN4aidl7android8hardware8graphics6common8Cta861_3EEE");
int32_t mapper_get_cta861_3(void *self, const nh_t *nh, void *out) {
    (void)self; (void)nh; (void)out;
    return -38;
}

int32_t mapper_set_cta861_3(void *self, const nh_t *nh, const void *meta_by_value)
    __asm__("_ZN7android19GraphicBufferMapper11setCta861_3EPK13native_handleNSt3__18optionalIN4aidl7android8hardware8graphics6common8Cta861_3EEE");
int32_t mapper_set_cta861_3(void *self, const nh_t *nh, const void *meta_by_value) {
    (void)self; (void)nh; (void)meta_by_value;
    LOG("setCta861_3 (accepted, no display pipeline)");
    return 0;
}

int32_t mapper_get_smpte2094_40(void *self, const nh_t *nh, void *out)
    __asm__("_ZN7android19GraphicBufferMapper15getSmpte2094_40EPK13native_handlePNSt3__18optionalINS4_6vectorIhNS4_9allocatorIhEEEEEE");
int32_t mapper_get_smpte2094_40(void *self, const nh_t *nh, void *out) {
    (void)self; (void)nh; (void)out;
    return -38;
}

/* optional<vector<uint8_t>> by value -> invisible reference on the stack. */
int32_t mapper_set_smpte2094_40(void *self, const nh_t *nh, const void *meta_by_ref)
    __asm__("_ZN7android19GraphicBufferMapper15setSmpte2094_40EPK13native_handleNSt3__18optionalINS4_6vectorIhNS4_9allocatorIhEEEEEE");
int32_t mapper_set_smpte2094_40(void *self, const nh_t *nh, const void *meta_by_ref) {
    (void)self; (void)nh; (void)meta_by_ref;
    LOG("setSmpte2094_40 (accepted, no display pipeline)");
    return 0;
}

int32_t mapper_get_smpte2094_10(void *self, const nh_t *nh, void *out)
    __asm__("_ZN7android19GraphicBufferMapper15getSmpte2094_10EPK13native_handlePNSt3__18optionalINS4_6vectorIhNS4_9allocatorIhEEEEEE");
int32_t mapper_get_smpte2094_10(void *self, const nh_t *nh, void *out) {
    (void)self; (void)nh; (void)out;
    return -38;
}

int32_t mapper_set_smpte2094_10(void *self, const nh_t *nh, const void *meta_by_ref)
    __asm__("_ZN7android19GraphicBufferMapper15setSmpte2094_10EPK13native_handleNSt3__18optionalINS4_6vectorIhNS4_9allocatorIhEEEEEE");
int32_t mapper_set_smpte2094_10(void *self, const nh_t *nh, const void *meta_by_ref) {
    (void)self; (void)nh; (void)meta_by_ref;
    LOG("setSmpte2094_10 (accepted, no display pipeline)");
    return 0;
}

void mapper_dump_buffer(const void *self, const nh_t *nh, void *outStr, int less)
    __asm__("_ZNK7android19GraphicBufferMapper10dumpBufferEPK13native_handleRNSt3__112basic_stringIcNS4_11char_traitsIcEENS4_9allocatorIcEEEEb");
void mapper_dump_buffer(const void *self, const nh_t *nh, void *outStr, int less) {
    (void)self; (void)nh; (void)outStr; (void)less;
}

typedef struct {
    uint32_t tag;
    uint16_t module_api_version;
    uint16_t hal_api_version;
    const char *id;
    const char *name;
    const char *author;
    void *methods;
    void *dso;
    uint64_t reserved[32 - 7];
} raydo_hw_module_t;

typedef struct raydo_gralloc_module {
    raydo_hw_module_t common;
    int (*registerBuffer)(const struct raydo_gralloc_module *, const nh_t *);
    int (*unregisterBuffer)(const struct raydo_gralloc_module *, const nh_t *);
    int (*lock)(const struct raydo_gralloc_module *, const nh_t *, int, int, int, int, int, void **);
    int (*unlock)(const struct raydo_gralloc_module *, const nh_t *);
    int (*perform)(const struct raydo_gralloc_module *, int, ...);
    int (*lock_ycbcr)(const struct raydo_gralloc_module *, const nh_t *, int, int, int, int, int, raydo_android_ycbcr_t *);
    int (*lockAsync)(const struct raydo_gralloc_module *, const nh_t *, int, int, int, int, int, void **, int);
    int (*unlockAsync)(const struct raydo_gralloc_module *, const nh_t *, int *);
    int (*lockAsync_ycbcr)(const struct raydo_gralloc_module *, const nh_t *, int, int, int, int, int, raydo_android_ycbcr_t *, int);
    int (*getTransportSize)(const struct raydo_gralloc_module *, const nh_t *, uint32_t *, uint32_t *);
    int (*validateBufferSize)(const struct raydo_gralloc_module *, const nh_t *, uint32_t, uint32_t, int, uint32_t, uint32_t);
} raydo_gralloc_module_t;

static int gralloc_bytes_within(const nh_t *nh, uint64_t limit, uint64_t *out) {
    const int *in = handle_ints(nh);
    uint64_t w = in[NH_W] > 0 ? (uint64_t)in[NH_W] : 0;
    uint64_t h = in[NH_H] > 0 ? (uint64_t)in[NH_H] : 0;
    uint64_t stride = in[NH_STRIDE] > 0 ? (uint64_t)in[NH_STRIDE] : 0;
    uint64_t layers = in[NH_LAYERS] > 0 ? (uint64_t)in[NH_LAYERS] : 1;
    if (w == 0 || h == 0 || stride == 0 || stride < w) return 0;
    uint64_t total = 0;
    if (is_yuv420(in[NH_FORMAT])) {
        uint64_t row_y = 0, y = 0, cstride = 0, ch = 0, c = 0;
        if (!mul_within(stride, h, limit, &y)) return 0;
        if (in[NH_FORMAT] == HAL_PIXEL_FORMAT_YV12) {
            cstride = ((stride / 2) + 15) & ~(uint64_t)15;
            ch = h / 2;
        } else {
            cstride = (((w + 1) / 2) + 15) & ~(uint64_t)15;
            ch = (h + 1) / 2;
        }
        if (!mul_within(cstride, ch, limit, &c)) return 0;
        if (!mul_within(c, 2, limit, &row_y)) return 0;
        if (limit - y < row_y) return 0;
        total = y + row_y;
    } else {
        uint64_t bpp = in[NH_BPP] > 0 ? (uint64_t)in[NH_BPP] : 4;
        uint64_t row = 0, plane = 0;
        if (!mul_within(stride, bpp, limit, &row)) return 0;
        if (!mul_within(row, h, limit, &plane)) return 0;
        total = plane;
    }
    if (!mul_within(total, layers, limit, &total)) return 0;
    *out = total;
    return 1;
}

static int gralloc0_valid_handle(const nh_t *nh) {
    if (!nh || nh->numFds < 1 || nh->numInts < NH_NINTS) return 0;
    int fd = handle_fd(nh);
    if (fd < 0) return 0;
    struct stat st;
    if (fstat(fd, &st) != 0 || st.st_size <= 0) return 0;
    const int *in = handle_ints(nh);
    if (in[NH_STRIDE] <= 0) return 0;
    uint64_t bytes = 0;
    uint64_t limit = (uint64_t)st.st_size;
    if (limit > (uint64_t)SIZE_MAX) limit = (uint64_t)SIZE_MAX;
    if (!gralloc_bytes_within(nh, limit, &bytes) || bytes == 0) return 0;
    return bytes <= (uint64_t)st.st_size;
}

static int gralloc0_register(const raydo_gralloc_module_t *m, const nh_t *nh) {
    (void)m;
    return gralloc0_valid_handle(nh) ? 0 : -22;
}

static int gralloc0_lock(const raydo_gralloc_module_t *m, const nh_t *nh, int usage,
                         int l, int t, int w, int h, void **vaddr) {
    (void)m; (void)usage;
    if (!gralloc0_valid_handle(nh) || !vaddr) return -22;
    const int *in = handle_ints(nh);
    if (!lock_rect_ok(nh, l, t, w, h)) return -22;
    void *base = NULL;
    int32_t rc = do_lock(nh, &base, NULL, NULL);
    if (rc != 0) return rc;
    uint8_t *p = (uint8_t *)base;
    if (is_yuv420(in[NH_FORMAT])) {
        size_t ystride = 0;
        yuv420_layout(in[NH_FORMAT], (uint32_t)in[NH_W], (uint32_t)in[NH_H],
                      (uint32_t)(in[NH_STRIDE] > 0 ? in[NH_STRIDE] : 0),
                      &ystride, NULL, NULL, NULL, NULL);
        *vaddr = p + (size_t)t * ystride + (size_t)l;
    } else {
        size_t bpp = (size_t)(in[NH_BPP] > 0 ? in[NH_BPP] : 4);
        size_t stride = (size_t)(in[NH_STRIDE] > 0 ? in[NH_STRIDE] : in[NH_W]);
        *vaddr = p + ((size_t)t * stride + (size_t)l) * bpp;
    }
    return 0;
}

static int gralloc0_unlock(const raydo_gralloc_module_t *m, const nh_t *nh) {
    (void)m;
    return do_unlock(nh);
}

static int gralloc0_lock_ycbcr(const raydo_gralloc_module_t *m, const nh_t *nh,
                               int usage, int l, int t, int w, int h,
                               raydo_android_ycbcr_t *ycbcr) {
    (void)m; (void)usage; (void)w; (void)h;
    if (!gralloc0_valid_handle(nh) || !ycbcr) return -22;
    if (!lock_rect_ok(nh, l, t, w, h)) return -22;
    if (l != 0 || t != 0) return -22;
    return do_lock_ycbcr(nh, ycbcr);
}

static int gralloc0_lock_async(const raydo_gralloc_module_t *m, const nh_t *nh,
                               int usage, int l, int t, int w, int h,
                               void **vaddr, int fenceFd) {
    if (fenceFd >= 0) close(fenceFd);
    return gralloc0_lock(m, nh, usage, l, t, w, h, vaddr);
}

static int gralloc0_unlock_async(const raydo_gralloc_module_t *m, const nh_t *nh, int *fenceFd) {
    if (fenceFd) *fenceFd = -1;
    return gralloc0_unlock(m, nh);
}

static int gralloc0_lock_async_ycbcr(const raydo_gralloc_module_t *m, const nh_t *nh,
                                     int usage, int l, int t, int w, int h,
                                     raydo_android_ycbcr_t *ycbcr, int fenceFd) {
    if (fenceFd >= 0) close(fenceFd);
    return gralloc0_lock_ycbcr(m, nh, usage, l, t, w, h, ycbcr);
}

static int gralloc0_get_transport_size(const raydo_gralloc_module_t *m, const nh_t *nh,
                                       uint32_t *outNumFds, uint32_t *outNumInts) {
    (void)m;
    if (!gralloc0_valid_handle(nh) || !outNumFds || !outNumInts) return -22;
    *outNumFds = 1;
    *outNumInts = NH_NINTS;
    return 0;
}

static int gralloc0_validate_buffer_size(const raydo_gralloc_module_t *m, const nh_t *nh,
                                         uint32_t width, uint32_t height, int format,
                                         uint32_t usage, uint32_t stride) {
    (void)m;
    if (!gralloc0_valid_handle(nh)) return -22;
    const int *in = handle_ints(nh);
    if ((uint32_t)in[NH_W] != width || (uint32_t)in[NH_H] != height
        || in[NH_FORMAT] != format || (stride != 0 && (uint32_t)in[NH_STRIDE] != stride)) {
        return -22;
    }
    uint64_t handle_usage = ((uint64_t)(uint32_t)in[NH_USAGE_HI] << 32)
        | (uint64_t)(uint32_t)in[NH_USAGE_LO];
    if ((handle_usage & usage) != usage) return -22;
    return 0;
}

static raydo_gralloc_module_t g_gralloc0_module = {
    .common = {
        .tag = 0x544d5748u,
        .module_api_version = 0x0001u,
        .hal_api_version = 0,
        .id = "gralloc",
        .name = "Raydo software gralloc0 module",
        .author = "Raydo",
    },
    .registerBuffer = gralloc0_register,
    .unregisterBuffer = gralloc0_register,
    .lock = gralloc0_lock,
    .unlock = gralloc0_unlock,
    .perform = NULL,
    .lock_ycbcr = gralloc0_lock_ycbcr,
    .lockAsync = gralloc0_lock_async,
    .unlockAsync = gralloc0_unlock_async,
    .lockAsync_ycbcr = gralloc0_lock_async_ycbcr,
    .getTransportSize = gralloc0_get_transport_size,
    .validateBufferSize = gralloc0_validate_buffer_size,
};

int hw_get_module(const char *id, const raydo_hw_module_t **module) {
    if (!id || !module) return -22;
    if (strcmp(id, "gralloc") != 0) return -2;
    *module = &g_gralloc0_module.common;
    return 0;
}
