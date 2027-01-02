// Native regression tests for `crates/raydo-art/shim/gralloc_shim.c`.
//
// Exercises the real shim source compiled directly on the host so both:
//   1. `GraphicBufferMapper` virtuals (`getDataspace` et al.) survive `self=NULL`
//      without dereferencing a null `mMapper` (the `RenderThread` / `libui.so`
//      PixelCopy crash during RefApp dark-mode transitions), and
//   2. Concurrent `lock` / `unlock` callers on the same `native_handle_t` share
//      a single refcounted `mmap`, so an early `unlock` (e.g. `Surface::unlock`)
//      never unmaps pages another active locker (e.g. SwiftShader `Thread<01>`)
//      is still reading/writing.
//
// Usage: gralloc_shim_test <case>   exit 0 = pass; alarm(15) guards against hangs.

#include "../../shim/gralloc_shim.c"

#include <sched.h>
#include <limits.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <stddef.h>
#include <sys/stat.h>

#define CHECK(cond, ...)                                                           \
    do {                                                                           \
        if (!(cond)) {                                                             \
            dprintf(2, "CHECK FAILED %s:%d: %s: ", __FILE__, __LINE__, #cond);     \
            dprintf(2, __VA_ARGS__);                                               \
            dprintf(2, "\n");                                                      \
            exit(1);                                                               \
        }                                                                          \
    } while (0)

static int count_live_handles(void) {
    pthread_mutex_lock(&g_lock);
    int n = 0;
    for (int i = 0; i < MAX_HANDLES; i++) {
        if (g_handles[i].h) n++;
    }
    pthread_mutex_unlock(&g_lock);
    return n;
}

static int count_live_maps(void) {
    pthread_mutex_lock(&g_lock);
    int n = 0;
    for (int i = 0; i < MAX_MAPS; i++) {
        if (g_maps[i].h) n++;
    }
    pthread_mutex_unlock(&g_lock);
    return n;
}

static void case_dataspace_and_metadata_without_hal(void) {
    const nh_t *nh = NULL;
    uint32_t stride = 0;
    CHECK(alloc9(NULL, 1080, 2400, 1 /* RGBA_8888 */, 1, 0x933ULL, &nh, &stride, 1ULL, NULL) == 0,
          "alloc9 should succeed with self=NULL");
    CHECK(nh != NULL, "handle allocated");
    CHECK(stride == 1080, "stride=%u expected 1080", stride);

    int32_t ds = -1;
    CHECK(mapper_get_dataspace(NULL, nh, &ds) == 0, "initial getDataspace");
    CHECK(ds == 0, "initial dataspace=%d expected 0", ds);

    const int32_t kSrgb = 0x08810000;
    CHECK(mapper_set_dataspace(NULL, nh, kSrgb) == 0, "setDataspace");
    CHECK(mapper_get_dataspace(NULL, nh, &ds) == 0, "getDataspace after set");
    CHECK(ds == kSrgb, "dataspace=0x%x expected 0x%x", (unsigned)ds, (unsigned)kSrgb);

    /* Imported handle must preserve dataspace and survive independent free. */
    const nh_t *imported = NULL;
    CHECK(mapper_import_novalidate(NULL, nh, &imported) == 0, "importBufferNoValidate");
    CHECK(imported != NULL && imported != nh, "imported handle distinct");
    ds = -1;
    CHECK(mapper_get_dataspace(NULL, imported, &ds) == 0, "getDataspace on imported");
    CHECK(ds == kSrgb, "imported dataspace=0x%x expected 0x%x", (unsigned)ds, (unsigned)kSrgb);
    CHECK(mapper_free_buffer(NULL, imported) == 0, "free imported buffer");

    uint64_t u64 = 0;
    int32_t fmt = 0;
    CHECK(mapper_get_width(NULL, nh, &u64) == 0 && u64 == 1080, "getWidth");
    CHECK(mapper_get_height(NULL, nh, &u64) == 0 && u64 == 2400, "getHeight");
    CHECK(mapper_get_layer_count(NULL, nh, &u64) == 0 && u64 == 1, "getLayerCount");
    CHECK(mapper_get_usage(NULL, nh, &u64) == 0 && u64 == 0x933ULL, "getUsage");
    CHECK(mapper_get_allocation_size(NULL, nh, &u64) == 0 && u64 == 1080ULL * 2400ULL * 4ULL,
          "getAllocationSize");
    CHECK(mapper_get_pixel_format_requested(NULL, nh, &fmt) == 0 && fmt == 1,
          "getPixelFormatRequested");
    u64 = 99;
    CHECK(mapper_get_protected_content(NULL, nh, &u64) == 0 && u64 == 0, "getProtectedContent");
    u64 = 99;
    CHECK(mapper_get_pixel_format_modifier(NULL, nh, &u64) == 0 && u64 == 0,
          "getPixelFormatModifier");

    uint32_t u32 = 0;
    int32_t i32 = 0;
    char opaque[64] = {0};
    CHECK(mapper_get_buffer_id(NULL, nh, &u64) == -38, "getBufferId");
    CHECK(mapper_get_name(NULL, nh, opaque) == -38, "getName");
    CHECK(mapper_get_pixel_format_fourcc(NULL, nh, &u32) == -38, "getPixelFormatFourCC");
    CHECK(mapper_get_compression(NULL, nh, opaque) == -38, "getCompression");
    CHECK(mapper_get_compression_ext(NULL, nh, opaque) == -38, "getCompressionExt");
    CHECK(mapper_get_interlaced(NULL, nh, opaque) == -38, "getInterlaced");
    CHECK(mapper_get_interlaced_ext(NULL, nh, opaque) == -38, "getInterlacedExt");
    CHECK(mapper_get_chroma_siting(NULL, nh, opaque) == -38, "getChromaSiting");
    CHECK(mapper_get_chroma_siting_ext(NULL, nh, opaque) == -38, "getChromaSitingExt");
    CHECK(mapper_get_plane_layouts(NULL, nh, opaque) == -38, "getPlaneLayouts");
    CHECK(mapper_get_blend_mode(NULL, nh, &i32) == -38, "getBlendMode");
    CHECK(mapper_get_smpte2086(NULL, nh, opaque) == -38, "getSmpte2086");
    CHECK(mapper_set_smpte2086(NULL, nh, opaque) == 0, "setSmpte2086");
    CHECK(mapper_get_cta861_3(NULL, nh, opaque) == -38, "getCta861_3");
    CHECK(mapper_set_cta861_3(NULL, nh, opaque) == 0, "setCta861_3");
    CHECK(mapper_get_smpte2094_40(NULL, nh, opaque) == -38, "getSmpte2094_40");
    CHECK(mapper_set_smpte2094_40(NULL, nh, opaque) == 0, "setSmpte2094_40");
    CHECK(mapper_get_smpte2094_10(NULL, nh, opaque) == -38, "getSmpte2094_10");
    CHECK(mapper_set_smpte2094_10(NULL, nh, opaque) == 0, "setSmpte2094_10");
    mapper_dump_buffer(NULL, nh, opaque, 1);

    CHECK(alloc_free(NULL, nh) == 0, "alloc_free");
    CHECK(mapper_free_buffer(NULL, nh) == 0, "double free is safe no-op");
    CHECK(count_live_handles() == 0, "no leaked handles");
    CHECK(count_live_maps() == 0, "no leaked maps");
}

static void case_concurrent_lock_unlock_preserves_mapping(void) {
    const nh_t *nh = NULL;
    uint32_t stride = 0;
    CHECK(alloc9(NULL, 1080, 2400, 1, 1, 0x933ULL, &nh, &stride, 2ULL, NULL) == 0, "alloc9");
    const size_t expected_size = 1080ULL * 2400ULL * 4ULL;

    /* Lock #1 (e.g. SwiftShader AHardwareBuffer_lockPlanes) */
    void *raw1 = NULL;
    int32_t bpp = 0;
    int32_t stride_bytes = 0;
    CHECK(mapper_lock_async64(NULL, nh, 0x33ULL, 0x100ULL, NULL, &raw1, -1, &bpp, &stride_bytes) == 0,
          "lock #1");
    CHECK(raw1 != NULL && bpp == 4 && stride_bytes == 4320,
          "lock #1 outputs addr=%p bpp=%d stride=%d", raw1, bpp, stride_bytes);

    volatile uint8_t *p1 = (volatile uint8_t *)raw1;
    p1[0] = 0xAA;
    p1[4 * 4320] = 0xBB;
    p1[10 * 4320] = 0xCC;
    p1[expected_size - 1] = 0xDD;

    /* Lock #2 (e.g. Surface::lock / Readback on the same handle) */
    void *raw2 = NULL;
    CHECK(mapper_lock(NULL, nh, 0x33ULL, NULL, &raw2, &bpp, &stride_bytes) == 0, "lock #2");
    CHECK(raw2 == raw1, "concurrent lock must reuse canonical mapping (%p vs %p)", raw2, raw1);
    CHECK(count_live_maps() == 1, "one shared mapping slot");

    /* Unlock #1 (e.g. Surface::unlockAndPost finishes first) */
    int fence = 0;
    CHECK(mapper_unlock_async(NULL, nh, &fence) == 0 && fence == -1, "unlock #1");
    CHECK(count_live_maps() == 1, "mapping stays alive while refcount > 0");

    /* Verify Lock #1's pages are STILL mapped and writable/readable! */
    CHECK(p1[0] == 0xAA, "scanline 0 intact");
    CHECK(p1[4 * 4320] == 0xBB, "scanline 4 intact");
    CHECK(p1[10 * 4320] == 0xCC, "scanline 10 intact");
    CHECK(p1[expected_size - 1] == 0xDD, "tail byte intact");
    p1[4 * 4320] = 0xEE;

    /* Unlock #2 (last holder drops refcount to 0 and unmaps) */
    CHECK(mapper_unlock(NULL, nh) == 0, "unlock #2");
    CHECK(count_live_maps() == 0, "mapping released after final unlock");

    /* Re-lock sees writes persisted in memfd */
    void *raw3 = NULL;
    CHECK(mapper_lock(NULL, nh, 0x33ULL, NULL, &raw3, NULL, NULL) == 0, "lock #3");
    CHECK(((volatile uint8_t *)raw3)[4 * 4320] == 0xEE, "memfd preserved write");
    CHECK(mapper_unlock(NULL, nh) == 0, "unlock #3");

    CHECK(alloc_free(NULL, nh) == 0, "alloc_free");
    CHECK(count_live_handles() == 0 && count_live_maps() == 0, "clean registry");
}

#define STRESS_WORKERS 4

typedef struct {
    const nh_t *nh;
    size_t size;
    atomic_int ready;
    atomic_int churn_active;
    atomic_int stop;
    atomic_uint scans_during_churn[STRESS_WORKERS];
} StressCtx;

typedef struct {
    StressCtx *ctx;
    int worker_id;
} WorkerArg;

static void *worker_reader_thread(void *arg) {
    WorkerArg *wa = (WorkerArg *)arg;
    StressCtx *ctx = wa->ctx;
    int id = wa->worker_id;
    void *addr = NULL;
    CHECK(mapper_lock_async64(NULL, ctx->nh, 0x33ULL, 0x100ULL, NULL, &addr, -1, NULL, NULL) == 0,
          "worker lock");
    atomic_fetch_add_explicit(&ctx->ready, 1, memory_order_release);
    volatile uint8_t *p = (volatile uint8_t *)addr;
    uint64_t acc = 0;
    while (!atomic_load_explicit(&ctx->stop, memory_order_acquire)) {
        int during_churn = atomic_load_explicit(&ctx->churn_active, memory_order_acquire);
        for (size_t off = 0; off < ctx->size; off += 4096) {
            acc += p[off];
        }
        acc += p[ctx->size - 1];
        if (during_churn) {
            atomic_fetch_add_explicit(&ctx->scans_during_churn[id], 1, memory_order_release);
        }
    }
    (void)acc;
    CHECK(mapper_unlock(NULL, ctx->nh) == 0, "worker unlock");
    return NULL;
}

static int all_workers_scanned_during_churn(StressCtx *ctx) {
    for (int i = 0; i < STRESS_WORKERS; i++) {
        if (atomic_load_explicit(&ctx->scans_during_churn[i], memory_order_acquire) == 0) {
            return 0;
        }
    }
    return 1;
}

static void case_multithreaded_lock_unlock_stress(void) {
    const nh_t *nh = NULL;
    uint32_t stride = 0;
    CHECK(alloc9(NULL, 64, 64, 1, 1, 0x933ULL, &nh, &stride, 3ULL, NULL) == 0, "alloc9");
    size_t size = (size_t)stride * 64 * 4;
    CHECK(size > 2, "buffer large enough for disjoint churn byte");

    StressCtx ctx = {.nh = nh, .size = size};
    atomic_init(&ctx.ready, 0);
    atomic_init(&ctx.churn_active, 0);
    atomic_init(&ctx.stop, 0);
    for (int i = 0; i < STRESS_WORKERS; i++) {
        atomic_init(&ctx.scans_during_churn[i], 0);
    }

    pthread_t workers[STRESS_WORKERS];
    WorkerArg args[STRESS_WORKERS];
    for (int i = 0; i < STRESS_WORKERS; i++) {
        args[i].ctx = &ctx;
        args[i].worker_id = i;
        CHECK(pthread_create(&workers[i], NULL, worker_reader_thread, &args[i]) == 0,
              "pthread_create");
    }

    // Wait until every reader holds an active lock before starting churn.
    while (atomic_load_explicit(&ctx.ready, memory_order_acquire) < STRESS_WORKERS) {
        sched_yield();
    }

    atomic_store_explicit(&ctx.churn_active, 1, memory_order_release);
    // Run at least 500 churn iterations, and continue churning until every
    // reader has completed at least one full scan while churn is active.
    for (int iter = 0; iter < 500 || !all_workers_scanned_during_churn(&ctx); iter++) {
        void *addr = NULL;
        CHECK(mapper_lock(NULL, nh, 0x33ULL, NULL, &addr, NULL, NULL) == 0, "churn lock");
        // Write to offset 1 (disjoint from worker reads at 0, 4096, ..., size-1)
        // so the stress test exercises live writes without a C11 data race.
        ((volatile uint8_t *)addr)[1] = (uint8_t)iter;
        int fence = 0;
        CHECK(mapper_unlock_async(NULL, nh, &fence) == 0, "churn unlock");
        if (iter >= 500) {
            sched_yield();
        }
    }

    atomic_store_explicit(&ctx.stop, 1, memory_order_release);
    for (int i = 0; i < STRESS_WORKERS; i++) {
        pthread_join(workers[i], NULL);
        CHECK(atomic_load_explicit(&ctx.scans_during_churn[i], memory_order_acquire) >= 1,
              "worker %d completed scan during churn", i);
    }

    CHECK(count_live_maps() == 0, "no leaked maps after stress");
    CHECK(alloc_free(NULL, nh) == 0, "alloc_free");
    CHECK(count_live_handles() == 0, "no leaked handles after stress");
}

static void check_yuv_lock(const nh_t *nh, size_t ystride, size_t cstride, size_t cb_off,
                           size_t cr_off) {
    raydo_android_ycbcr_t yc;
    CHECK(do_lock_ycbcr(nh, &yc) == 0, "lockYCbCr");
    uint8_t *y = (uint8_t *)yc.y;
    CHECK(yc.ystride == ystride, "ystride=%zu expected %zu", yc.ystride, ystride);
    CHECK(yc.cstride == cstride, "cstride=%zu expected %zu", yc.cstride, cstride);
    CHECK(yc.chroma_step == 1, "chroma_step=%zu", yc.chroma_step);
    CHECK((uint8_t *)yc.cb - y == (ptrdiff_t)cb_off, "cb off=%td expected %zu",
          (uint8_t *)yc.cb - y, cb_off);
    CHECK((uint8_t *)yc.cr - y == (ptrdiff_t)cr_off, "cr off=%td expected %zu",
          (uint8_t *)yc.cr - y, cr_off);
    size_t total = cb_off > cr_off ? cb_off + cstride * 6 : cr_off + cstride * 6;
    memset(y, 0x5a, total);
    CHECK(do_unlock(nh) == 0, "unlock");
}

static void case_yv12_and_raw_handle(void) {
    int live = count_live_handles();
    const nh_t *raw = NULL;
    uint32_t stride = 0;
    CHECK(alloc_raw(NULL, 20, 12, HAL_PIXEL_FORMAT_YV12, 1, 0x3ULL, &raw, &stride, NULL) == 0,
          "allocateRawHandle YV12");
    CHECK(raw != NULL, "raw handle");
    CHECK(stride == 32, "YV12 stride=%u expected 32", stride);
    CHECK(count_live_handles() == live, "raw handle must not be registered");
    CHECK(handle_bytes(raw) == 32 * 12 + 2 * 16 * 6, "YV12 size=%zu", handle_bytes(raw));
    struct stat st;
    CHECK(fstat(handle_fd(raw), &st) == 0 && st.st_size == 32 * 12 + 2 * 16 * 6,
          "YV12 memfd size=%lld", (long long)st.st_size);

    const nh_t *imp = NULL;
    CHECK(mapper_import(NULL, raw, 20, 12, 1, HAL_PIXEL_FORMAT_YV12, 0x3ULL, stride, &imp) == 0,
          "import raw handle");
    CHECK(count_live_handles() == live + 1, "imported handle registered");
    check_yuv_lock(imp, 32, 16, 32 * 12 + 16 * 6, 32 * 12);
    CHECK(mapper_free_buffer(NULL, imp) == 0, "free imported");
    CHECK(alloc_free(NULL, raw) == 0, "alloc_free on raw handle is a no-op");
    close(handle_fd(raw));
    free((void *)raw);
    CHECK(count_live_handles() == live, "no leaked handles");

    const nh_t *i420 = NULL;
    CHECK(alloc8(NULL, 20, 12, HAL_PIXEL_FORMAT_YCBCR_420_888, 1, 0x3ULL, &i420, &stride, NULL) == 0,
          "allocate I420");
    CHECK(stride == 32, "I420 stride=%u expected 32", stride);
    CHECK(handle_bytes(i420) == 32 * 12 + 2 * 16 * 6, "I420 size=%zu", handle_bytes(i420));
    check_yuv_lock(i420, 32, 16, 32 * 12, 32 * 12 + 16 * 6);
    CHECK(alloc_free(NULL, i420) == 0, "free I420");

    const nh_t *rgba = NULL;
    CHECK(alloc8(NULL, 20, 12, 1, 1, 0x3ULL, &rgba, &stride, NULL) == 0, "allocate RGBA");
    CHECK(stride == 20, "RGBA stride=%u expected 20", stride);
    raydo_android_ycbcr_t yc;
    CHECK(do_lock_ycbcr(rgba, &yc) == -22, "lockYCbCr rejects RGBA");
    CHECK(alloc_free(NULL, rgba) == 0, "free RGBA");
    CHECK(count_live_handles() == live, "no leaked handles at end");
    CHECK(count_live_maps() == 0, "no leaked maps at end");
}


static void case_gralloc0_hw_module(void) {
    const raydo_hw_module_t *common = NULL;
    CHECK(hw_get_module("gralloc", &common) == 0 && common != NULL, "hw_get_module(gralloc)");
    CHECK(common->tag == 0x544d5748u, "tag=0x%x", common->tag);
    CHECK(common->module_api_version == 0x0001u, "module api version=0x%x",
          (unsigned)common->module_api_version);
    CHECK(common->hal_api_version == 0, "hal api version=%u", (unsigned)common->hal_api_version);
    CHECK(strcmp(common->id, "gralloc") == 0, "id=%s", common->id);
    CHECK(hw_get_module("other", &common) == -2, "unknown module id must fail");
    CHECK(hw_get_module("gralloc", NULL) == -22, "null module out must fail");

    const raydo_gralloc_module_t *mod = (const raydo_gralloc_module_t *)common;
    CHECK(mod->registerBuffer && mod->unregisterBuffer && mod->lock && mod->unlock,
          "gralloc0 method table");
    const nh_t *nh = NULL;
    uint32_t stride = 0;
    CHECK(alloc9(NULL, 64, 32, 1, 1, 0x933ULL, &nh, &stride, 1ULL, NULL) == 0, "allocate RGBA");
    CHECK(stride == 64, "stride=%u expected 64", stride);
    int real_fd = handle_fd(nh);
    CHECK(real_fd >= 0, "handle fd");
    nh_t *bad_stride = make_handle(64, 32, (uint32_t)-1, 1, 0x933ULL, 1, 0, real_fd);
    CHECK(bad_stride != NULL, "forged negative-stride handle");
    CHECK(gralloc0_valid_handle(bad_stride) == 0, "negative stride rejected");
    CHECK(mod->registerBuffer(mod, bad_stride) == -22, "negative stride register rejected");
    void *forged_base = NULL;
    CHECK(mod->lock(mod, bad_stride, 0, 0, 0, 64, 32, &forged_base) == -22,
          "negative stride lock rejected");
    free(bad_stride);
    nh_t *bad_size = make_handle(64, 1024, 64, 1, 0x933ULL, 1, 0, real_fd);
    CHECK(bad_size != NULL, "forged oversized handle");
    CHECK(gralloc0_valid_handle(bad_size) == 0, "oversized handle rejected");
    CHECK(mod->registerBuffer(mod, bad_size) == -22, "oversized register rejected");
    CHECK(mod->lock(mod, bad_size, 0, 0, 0, 64, 1024, &forged_base) == -22,
          "oversized lock rejected");
    free(bad_size);
    nh_t *overflow = make_handle(INT_MAX, INT_MAX, INT_MAX, 1, 0x933ULL, 1, 0, real_fd);
    CHECK(overflow != NULL, "forged overflow handle");
    CHECK(gralloc0_valid_handle(overflow) == 0, "overflow handle rejected");
    free(overflow);
    CHECK(mod->registerBuffer(mod, nh) == 0, "registerBuffer");
    CHECK(mod->validateBufferSize(mod, nh, 64, 32, 1, 0x933ULL, 64) == 0, "validateBufferSize");
    CHECK(mod->validateBufferSize(mod, nh, 63, 32, 1, 0x933ULL, 64) == -22,
          "validateBufferSize wrong width");

    uint32_t fds = 0, ints = 0;
    CHECK(mod->getTransportSize(mod, nh, &fds, &ints) == 0 && fds == 1 && ints == NH_NINTS,
          "getTransportSize (%u,%u)", fds, ints);

    void *base = NULL;
    CHECK(mod->lock(mod, nh, 0, 0, 0, 64, 32, &base) == 0 && base != NULL, "lock");
    void *offset = NULL;
    CHECK(mod->lock(mod, nh, 0, 4, 2, 8, 4, &offset) == 0, "lock offset rect");
    CHECK(offset == (uint8_t *)base + (2 * 64 + 4) * 4,
          "offset=%p expected=%p", offset, (uint8_t *)base + (2 * 64 + 4) * 4);
    CHECK(mod->lock(mod, nh, 0, 60, 0, 8, 1, &offset) == -22, "lock out of bounds");
    CHECK(mod->lock(mod, nh, 0, 64, 0, 1, 1, &offset) == -22, "lock l at width");
    CHECK(mod->lock(mod, nh, 0, 0, 32, 1, 1, &offset) == -22, "lock t at height");
    CHECK(mod->lock(mod, nh, 0, -1, 0, 1, 1, &offset) == -22, "lock negative l");
    CHECK(mod->lock(mod, nh, 0, 0, -1, 1, 1, &offset) == -22, "lock negative t");
    CHECK(mod->lock(mod, nh, 0, 0, 0, -1, 1, &offset) == -22, "lock negative w");
    CHECK(mod->lock(mod, nh, 0, 0, 0, 1, -1, &offset) == -22, "lock negative h");
    CHECK(mod->lock(mod, nh, 0, 1, 0, INT_MAX, 1, &offset) == -22, "lock l+w overflow");
    CHECK(mod->lock(mod, nh, 0, 0, 1, 1, INT_MAX, &offset) == -22, "lock t+h overflow");
    CHECK(mod->lock(mod, nh, 0, 0, 0, INT_MAX, 32, &offset) == -22, "lock w INT_MAX");
    CHECK(mod->lock(mod, nh, 0, 0, 0, 64, INT_MAX, &offset) == -22, "lock h INT_MAX");
    CHECK(mod->lock(mod, nh, 0, 0, 0, 0, 0, &offset) == 0 && offset == base,
          "lock zero w/h covers handle");
    CHECK(mod->lock(mod, nh, 0, 4, 2, 0, 0, &offset) == 0 &&
              offset == (uint8_t *)base + (2 * 64 + 4) * 4,
          "lock zero w/h anchors at l/t");
    memset(base, 0x5a, 64 * 32 * 4);
    CHECK(((uint8_t *)offset)[0] == 0x5a, "offset pointer is mapped");
    CHECK(mod->unlock(mod, nh) == 0, "unlock 1");
    CHECK(mod->unlock(mod, nh) == 0, "unlock 2");
    CHECK(mod->unlock(mod, nh) == 0, "unlock 3");
    CHECK(mod->unlock(mod, nh) == 0, "unlock 4");
    CHECK(count_live_maps() == 0, "no live maps after unlocks");
    CHECK(mod->unregisterBuffer(mod, nh) == 0, "unregisterBuffer");
    CHECK(alloc_free(NULL, nh) == 0, "free handle");
    CHECK(count_live_handles() == 0, "no leaked handles");
}

static void case_gralloc0_ycbcr(void) {
    const nh_t *nh = NULL;
    uint32_t stride = 0;
    CHECK(alloc8(NULL, 20, 12, HAL_PIXEL_FORMAT_YCBCR_420_888, 1, 0x3ULL, &nh, &stride, NULL) == 0,
          "allocate I420");
    const raydo_gralloc_module_t *mod = &g_gralloc0_module;
    raydo_android_ycbcr_t yc;
    CHECK(mod->lock_ycbcr(mod, nh, 0, 0, 0, 20, 12, &yc) == 0, "lock_ycbcr");
    CHECK(yc.y != NULL && yc.cb != NULL && yc.cr != NULL && yc.chroma_step == 1, "ycbcr layout");
    CHECK(mod->lock_ycbcr(mod, nh, 0, 4, 0, 16, 12, &yc) == -22, "lock_ycbcr rect rejected");
    CHECK(mod->lock_ycbcr(mod, nh, 0, -1, 0, 1, 1, &yc) == -22, "lock_ycbcr negative l");
    CHECK(mod->lock_ycbcr(mod, nh, 0, 0, -1, 1, 1, &yc) == -22, "lock_ycbcr negative t");
    CHECK(mod->lock_ycbcr(mod, nh, 0, 0, 0, -1, 1, &yc) == -22, "lock_ycbcr negative w");
    CHECK(mod->lock_ycbcr(mod, nh, 0, 0, 0, 1, -1, &yc) == -22, "lock_ycbcr negative h");
    CHECK(mod->lock_ycbcr(mod, nh, 0, 0, 0, 21, 12, &yc) == -22, "lock_ycbcr too wide");
    CHECK(mod->lock_ycbcr(mod, nh, 0, 0, 0, 20, 13, &yc) == -22, "lock_ycbcr too tall");
    CHECK(mod->lock_ycbcr(mod, nh, 0, 1, 0, INT_MAX, 12, &yc) == -22, "lock_ycbcr overflow");
    CHECK(mod->lock_ycbcr(mod, nh, 0, 0, 0, 0, 0, &yc) == 0, "lock_ycbcr zero w/h");
    CHECK(mod->unlock(mod, nh) == 0, "unlock ycbcr zeros");
    CHECK(mod->unlock(mod, nh) == 0, "unlock ycbcr");
    CHECK(alloc_free(NULL, nh) == 0, "free I420");
}

static void case_rgb565_layout(void) {
    int live = count_live_handles();
    const nh_t *nh = NULL;
    uint32_t stride = 0;
    CHECK(alloc8(NULL, 20, 12, 4 /* RGB_565 */, 1, 0x3ULL, &nh, &stride, NULL) == 0,
          "allocate RGB_565");
    CHECK(stride == 24, "RGB_565 stride=%u expected 24", stride);
    CHECK(handle_bytes(nh) == 24 * 12 * 2, "RGB_565 size=%zu", handle_bytes(nh));
    struct stat st;
    CHECK(fstat(handle_fd(nh), &st) == 0 && st.st_size == 24 * 12 * 2,
          "RGB_565 memfd size=%lld", (long long)st.st_size);
    void *base = NULL;
    int32_t bpp = 0, row_bytes = 0;
    CHECK(do_lock(nh, &base, &bpp, &row_bytes) == 0, "lock RGB_565");
    CHECK(bpp == 2, "RGB_565 bpp=%d expected 2", bpp);
    CHECK(row_bytes == 48, "RGB_565 row bytes=%d expected 48", row_bytes);
    CHECK(do_unlock(nh) == 0, "unlock RGB_565");
    CHECK(alloc_free(NULL, nh) == 0, "free RGB_565");
    CHECK(count_live_handles() == live, "no leaked handles");
    CHECK(count_live_maps() == 0, "no leaked maps");
}

int main(int argc, char **argv) {
    alarm(15);
    if (argc < 2) {
        dprintf(2, "usage: gralloc_shim_test <case>\n");
        return 2;
    }
    const char *c = argv[1];
    if (!strcmp(c, "dataspace_and_metadata_without_hal")) {
        case_dataspace_and_metadata_without_hal();
    } else if (!strcmp(c, "concurrent_lock_unlock_preserves_mapping")) {
        case_concurrent_lock_unlock_preserves_mapping();
    } else if (!strcmp(c, "multithreaded_lock_unlock_stress")) {
        case_multithreaded_lock_unlock_stress();
    } else if (!strcmp(c, "yv12_and_raw_handle")) {
        case_yv12_and_raw_handle();
    } else if (!strcmp(c, "gralloc0_hw_module")) {
        case_gralloc0_hw_module();
    } else if (!strcmp(c, "gralloc0_ycbcr")) {
        case_gralloc0_ycbcr();
    } else if (!strcmp(c, "rgb565_layout")) {
        case_rgb565_layout();
    } else {
        dprintf(2, "unknown case: %s\n", c);
        return 2;
    }
    printf("PASS %s\n", c);
    return 0;
}
