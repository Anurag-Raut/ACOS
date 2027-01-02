// window_replay.c -- draw a window's RenderNode tree on the CPU.
//
// Raydo windows have no RenderThread. `android.view.RenderNodeOverlay` records a
// window that needs RenderNodes, and this file replays the recording into the
// window's software canvas with the code that hwui itself runs on the
// RenderThread:
//
//   AnimationContext::startFrame      RenderNode animators get the frame time
//   RenderNode::prepareTree           sync staging state, find damage, make layers
//   AnimationContext::runRemaining    animators of nodes outside the tree
//   SkiaPipeline::renderLayers        draw each layer (here: a raster surface)
//   SkiaPipeline::renderFrameImpl     draw the tree into the SkCanvas
//
// libhwui does not export these functions. Every private address and field
// offset is in the one table below. A libhwui with another build ID, or with
// other code at one of the addresses, is refused: `nAvailable` is false and the
// framework keeps its stock behaviour. To add a build, see
// docs/IMAGE_ABI_NOTEBOOK.md ("libhwui window replay").
#include <dlfcn.h>
#include <elf.h>
#include <jni.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define LOG(...) (dprintf(2, "RAYDOART[replay]: " __VA_ARGS__), dprintf(2, "\n"))

#define HWUI_FUNCTIONS(X) \
    X(prepare_tree, "_ZN7android10uirenderer10RenderNode11prepareTreeERNS0_8TreeInfoE") \
    X(render_layers, "_ZN7android10uirenderer12skiapipeline12SkiaPipeline12renderLayersERKNS0_13LightGeometryEPNS0_16LayerUpdateQueueEbRKNS0_9LightInfoE") \
    X(render_frame, "_ZN7android10uirenderer12skiapipeline12SkiaPipeline15renderFrameImplERK6SkRectRKNSt3__16vectorINS_2spINS0_10RenderNodeEEENS6_9allocatorISA_EEEEbRKNS0_4RectEP8SkCanvasRK8SkMatrix") \
    X(set_layer_surface, "_ZN7android10uirenderer10RenderNode15setLayerSurfaceE5sk_spI9SkSurfaceE") \
    X(make_raster, "_ZN9SkSurface10MakeRasterERK11SkImageInfomPK14SkSurfaceProps") \
    X(set_max_texture_size, "_ZN7android10uirenderer10DeviceInfo17setMaxTextureSizeEi") \
    X(allocator_create, "_ZN7android10uirenderer15LinearAllocatorC1Ev") \
    X(allocator_destroy, "_ZN7android10uirenderer15LinearAllocatorD1Ev") \
    X(current_transform, "_ZNK7android10uirenderer17DamageAccumulator23computeCurrentTransformEPNS0_7Matrix4E") \
    X(animation_create, "_ZN7android10uirenderer18ContextFactoryImpl22createAnimationContextERNS0_12renderthread8TimeLordE") \
    X(animation_start_frame, "_ZN7android10uirenderer22AnimationContextBridge10startFrameENS0_8TreeInfo13TraversalModeE") \
    X(animation_run_remaining, "_ZN7android10uirenderer22AnimationContextBridge22runRemainingAnimationsERNS0_8TreeInfoE") \
    X(animation_destroy, "_ZN7android10uirenderer22AnimationContextBridge7destroyEv") \
    X(animation_delete, "_ZN7android10uirenderer22AnimationContextBridgeD0Ev") \
    X(root_attach_animating, "_ZN7android10uirenderer14RootRenderNode19attachAnimatingNodeEPNS0_10RenderNodeE") \
    X(root_destroy, "_ZN7android10uirenderer14RootRenderNode7destroyEv")

/// Where a private function starts, and its first 8 bytes.
struct hwui_function {
    uint32_t address;
    uint64_t head;
};

struct hwui_abi {
    const char* build_id;
#define X(name, symbol) struct hwui_function name;
    HWUI_FUNCTIONS(X)
#undef X
    // android::uirenderer::RenderNode
    uint32_t node_size;   // int mWidth, mHeight of mProperties
    uint32_t node_layer;  // unique_ptr<SkiaLayer>: {sk_sp<SkSurface>, Matrix4}
    // android::uirenderer::renderthread::CanvasContext
    uint32_t context_thread;
    uint32_t context_pipeline;
    // SkiaPipeline's own IRenderPipeline virtual functions
    uint32_t vtable_create_layer;
    uint32_t vtable_pin_images;
    // SkSurface
    uint32_t surface_size;
    // android::SkiaCanvas
    uint32_t canvas_sk;
};

static const struct hwui_abi kHwuiAbis[] = {
        {
                // Android SDK image system-images;android-34;google_apis;x86_64
                .build_id = "428825c8c10bbbc19334086c16db5553",
                .prepare_tree = {0x690180, 0x4155415641574155},
                .render_layers = {0x5acea0, 0x46100ff3d3894853},
                .render_frame = {0x58ce20, 0x4155415641574155},
                .set_layer_surface = {0x48b380, 0xfb89485356415741},
                .make_raster = {0x8f77d0, 0x4828ec8348535641},
                .set_max_texture_size = {0x5a4a70, 0xc84605b60ffb8953},
                .allocator_create = {0x48b180, 0x480000020007c748},
                .allocator_destroy = {0x48b340, 0x28478b48fb894853},
                .current_transform = {0x692810, 0x0f06893f800000b8},
                .animation_create = {0x6ac8c0, 0xf689495356415741},
                .animation_start_frame = {0x757a20, 0x4155415641574155},
                .animation_run_remaining = {0x669e70, 0x49f3894850535641},
                .animation_destroy = {0x67b330, 0x000017e8fb894853},
                .animation_delete = {0x62d2b0, 0x000017e8fb894853},
                .root_attach_animating = {0x6f5cf0, 0x4155415641574155},
                .root_destroy = {0x6f2360, 0x5053544156415741},
                .node_size = 0x48,
                .node_layer = 0x490,
                .context_thread = 0x10,
                .context_pipeline = 0x5b58,
                .vtable_create_layer = 0x70,
                .vtable_pin_images = 0x78,
                .surface_size = 0x14,
                .canvas_sk = 0x10,
        },
};

static const struct hwui_abi* g_abi;
static uintptr_t g_hwui;
static pthread_mutex_t g_replay_lock = PTHREAD_MUTEX_INITIALIZER;

#define HWUI(name, type) ((type)(g_hwui + g_abi->name.address))

enum { MAX_LAYER = 16384, LAYER_STEP = 64 };

/// android::uirenderer::TreeInfo, checked against RenderNode::prepareTree,
/// prepareTreeImpl and AnimatorManager::animateCommon of the builds in the table.
struct tree_info {
    int32_t mode;
    bool prepare_textures;
    void* context;
    bool run_animations;
    void* damage;
    int64_t generation;
    void* layers;
    void* error_handler;
    bool update_window_positions;
    int32_t disable_force_dark;
    int32_t screen[2];
    int32_t stretch_count;
    bool force_draw;
    struct {
        bool has_functors;
        bool has_animations;
        bool needs_ui_redraw;
        int64_t image_delay_ns;
    } out;
    uint8_t rest[64];
};
_Static_assert(__builtin_offsetof(struct tree_info, context) == 0x08, "TreeInfo");
_Static_assert(__builtin_offsetof(struct tree_info, damage) == 0x18, "TreeInfo");
_Static_assert(__builtin_offsetof(struct tree_info, layers) == 0x28, "TreeInfo");
_Static_assert(__builtin_offsetof(struct tree_info, update_window_positions) == 0x38, "TreeInfo");
_Static_assert(__builtin_offsetof(struct tree_info, disable_force_dark) == 0x3c, "TreeInfo");
_Static_assert(__builtin_offsetof(struct tree_info, screen) == 0x40, "TreeInfo");
_Static_assert(__builtin_offsetof(struct tree_info, stretch_count) == 0x48, "TreeInfo");
_Static_assert(__builtin_offsetof(struct tree_info, out.has_animations) == 0x51, "TreeInfo");
_Static_assert(__builtin_offsetof(struct tree_info, out.image_delay_ns) == 0x58, "TreeInfo");

/// android::uirenderer::DamageAccumulator with its root DirtyStack entry.
struct damage {
    char allocator[0x50];
    void* head;
    struct {
        int32_t type;
        void* transform;
        float dirty[4];
        void* prev;
        void* next;
    } root;
};
_Static_assert(__builtin_offsetof(struct damage, head) == 0x50, "DamageAccumulator");

/// One window (or one off-screen picture) that draws its nodes here.
struct replay {
    int64_t clock[16];  // TimeLord: {frame interval, frame time, ...}
    void* root;         // RootRenderNode, owned by the Java RenderNode
    void* animations;   // AnimationContextBridge
};

/// Copy the build ID of the ELF image at `base` as hex.
static bool elf_build_id(uintptr_t base, char* out, size_t size) {
    const Elf64_Ehdr* elf = (const Elf64_Ehdr*)base;
    const Elf64_Phdr* segments = (const Elf64_Phdr*)(base + elf->e_phoff);
    for (int i = 0; i < elf->e_phnum; i++) {
        if (segments[i].p_type != PT_NOTE) continue;
        uintptr_t at = base + segments[i].p_vaddr, end = at + segments[i].p_memsz;
        while (at + sizeof(Elf64_Nhdr) <= end) {
            const Elf64_Nhdr* note = (const Elf64_Nhdr*)at;
            const char* name = (const char*)(note + 1);
            const uint8_t* id = (const uint8_t*)name + ((note->n_namesz + 3) & ~3u);
            if (note->n_type == NT_GNU_BUILD_ID && note->n_namesz == 4 &&
                memcmp(name, "GNU", 4) == 0 && note->n_descsz * 2 < size) {
                for (uint32_t k = 0; k < note->n_descsz; k++) sprintf(out + 2 * k, "%02x", id[k]);
                return true;
            }
            at = (uintptr_t)id + ((note->n_descsz + 3) & ~3u);
        }
    }
    return false;
}

/// The table row for the libhwui at `base`, or NULL when the build ID is unknown
/// or one function does not start with the expected code.
static const struct hwui_abi* find_abi(uintptr_t base) {
    char id[65];
    if (!elf_build_id(base, id, sizeof(id))) {
        LOG("off: libhwui has no build ID");
        return NULL;
    }
    for (size_t i = 0; i < sizeof(kHwuiAbis) / sizeof(kHwuiAbis[0]); i++) {
        const struct hwui_abi* abi = &kHwuiAbis[i];
        if (strcmp(abi->build_id, id) != 0) continue;
#define X(name, symbol) \
    if (memcmp((const void*)(base + abi->name.address), &abi->name.head, 8) != 0) { \
        LOG("off: libhwui %s has other code at " #name, id); \
        return NULL; \
    }
        HWUI_FUNCTIONS(X)
#undef X
        return abi;
    }
    LOG("off: unknown libhwui build ID %s", id);
    return NULL;
}

static void unexpected_call(void) {
    LOG("hwui called an unexpected pipeline function");
    abort();
}

/// IRenderPipeline::createOrUpdateLayer: give `node` a raster layer. Returns
/// true when the layer is new, so that hwui draws all of it.
static bool create_layer(void* self, char* node, void* damage, void* errors) {
    (void)self;
    (void)errors;
    const int* size = (const int*)(node + g_abi->node_size);
    int width = (size[0] + LAYER_STEP - 1) / LAYER_STEP * LAYER_STEP;
    int height = (size[1] + LAYER_STEP - 1) / LAYER_STEP * LAYER_STEP;
    void*** slot = (void***)(node + g_abi->node_layer);
    if (*slot && (*slot)[0]) {
        const int* old = (const int*)((char*)(*slot)[0] + g_abi->surface_size);
        if (old[0] == width && old[1] == height) return false;
    }
    static void (*make_info)(void*, int, int);
    if (!make_info) make_info = dlsym(RTLD_DEFAULT, "_ZN11SkImageInfo13MakeN32PremulEii");
    char info[64] = {0};
    make_info(info, width, height);
    void* surface = NULL;
    HWUI(make_raster, void (*)(void*, const void*, size_t, const void*))(&surface, info, 0, NULL);
    if (!surface) {
        LOG("no memory for a %dx%d layer", width, height);
        abort();
    }
    HWUI(set_layer_surface, void (*)(void*, void*))(node, &surface);
    float window[17] = {0};
    HWUI(current_transform, void (*)(const void*, void*))(damage, window);
    float* inverse = (float*)&(*slot)[1];
    memset(inverse, 0, 16 * sizeof(float));
    inverse[0] = inverse[5] = inverse[10] = inverse[15] = 1;
    inverse[12] = -window[12];
    inverse[13] = -window[13];
    return true;
}

static bool pin_images(void* self, void* images) {
    (void)self;
    (void)images;
    return true;
}

/// The CanvasContext that prepareTree sees: no GPU context, and a pipeline that
/// can only make raster layers.
static void* canvas_context(void** pipeline_out) {
    static void* vtable[64];
    static void* pipeline[64];
    static char* context;
    if (!context) {
        for (int i = 0; i < 64; i++) vtable[i] = (void*)unexpected_call;
        vtable[g_abi->vtable_create_layer / 8] = (void*)create_layer;
        vtable[g_abi->vtable_pin_images / 8] = (void*)pin_images;
        pipeline[0] = vtable;
        context = calloc(1, 0x8000);
        *(void**)(context + g_abi->context_pipeline) = pipeline;
        *(void**)(context + g_abi->context_thread) = calloc(1, 0x1000);
        HWUI(set_max_texture_size, void (*)(int))(MAX_LAYER);
    }
    *pipeline_out = pipeline;
    return context;
}

/// Sync and draw one frame of `replay`. Without a canvas it only syncs, which
/// also frees the layers of the nodes that left the tree.
static void draw_frame(struct replay* replay, void* sk_canvas, int width, int height,
                       int64_t frame_time_ns, const float light[4], const float shadow_alpha[2],
                       struct tree_info* info) {
    static int64_t generation;
    void* pipeline;
    void* layers[3] = {0};
    struct damage damage;
    HWUI(allocator_create, void (*)(void*))(&damage);
    memset(&damage.root, 0, sizeof(damage.root));
    damage.head = damage.root.prev = &damage.root;
    damage.root.type = 3;  // TransformNone
    memset(info, 0, sizeof(*info));
    info->context = canvas_context(&pipeline);
    info->run_animations = true;
    info->damage = &damage;
    info->generation = ++generation;
    info->layers = layers;
    info->disable_force_dark = 1;
    info->screen[0] = info->screen[1] = INT32_MAX;
    info->out.image_delay_ns = -1;

    replay->clock[1] = frame_time_ns;
    HWUI(animation_start_frame, void (*)(void*, int))(replay->animations, 0);
    info->update_window_positions = true;
    HWUI(prepare_tree, void (*)(void*, void*))(replay->root, info);
    info->update_window_positions = false;
    HWUI(animation_run_remaining, void (*)(void*, void*))(replay->animations, info);

    if (sk_canvas) {
        const uint8_t alpha[2] = {(uint8_t)(255 * shadow_alpha[0] + 0.5f),
                                  (uint8_t)(255 * shadow_alpha[1] + 0.5f)};
        HWUI(render_layers, void (*)(void*, const void*, void*, bool, const void*))
        (pipeline, light, layers, false, alpha);
        void* nodes[3] = {&replay->root, &replay->root + 1, &replay->root + 1};
        const float bounds[4] = {0, 0, (float)width, (float)height};
        const struct {
            float values[9];
            int type;
        } identity = {{1, 0, 0, 0, 1, 0, 0, 0, 1}, 0x10};
        HWUI(render_frame,
             void (*)(void*, const void*, const void*, bool, const void*, void*, const void*))
        (pipeline, bounds, nodes, true, bounds, sk_canvas, &identity);
    }
    free(layers[0]);
    HWUI(allocator_destroy, void (*)(void*))(&damage);
}

static jboolean JNICALL replay_available(JNIEnv* env, jclass klass) {
    (void)env;
    (void)klass;
    static bool checked;
    pthread_mutex_lock(&g_replay_lock);
    if (!checked) {
        checked = true;
        Dl_info image;
        void* known = dlsym(RTLD_DEFAULT, "register_android_graphics_classes");
        if (known && dladdr(known, &image)) {
            g_hwui = (uintptr_t)image.dli_fbase;
            g_abi = find_abi(g_hwui);
        }
    }
    bool available = g_abi != NULL;
    pthread_mutex_unlock(&g_replay_lock);
    return available;
}

static jlong JNICALL replay_open(JNIEnv* env, jclass klass, jlong root) {
    (void)env;
    (void)klass;
    struct replay* replay = calloc(1, sizeof(*replay));
    replay->root = (void*)root;
    void* factory[2] = {NULL, replay->root};
    replay->animations = HWUI(animation_create, void* (*)(void*, void*))(factory, replay->clock);
    return (jlong)replay;
}

static void JNICALL replay_animate(JNIEnv* env, jclass klass, jlong handle, jlong node) {
    (void)env;
    (void)klass;
    HWUI(root_attach_animating, void (*)(void*, void*))(((struct replay*)handle)->root, (void*)node);
}

/// Draw one frame. Returns when the window needs the next one: 0 for the next
/// frame (an animator runs), a delay in ns (an animated image), or -1.
static jlong JNICALL replay_draw(JNIEnv* env, jclass klass, jlong handle, jlong canvas, jint width,
                                 jint height, jlong frame_time_ns, jfloat light_x, jfloat light_y,
                                 jfloat light_z, jfloat light_radius, jfloat ambient, jfloat spot) {
    (void)env;
    (void)klass;
    const float light[4] = {light_x, light_y, light_z, light_radius};
    const float alpha[2] = {ambient, spot};
    struct tree_info info;
    pthread_mutex_lock(&g_replay_lock);
    draw_frame((struct replay*)handle, *(void**)((char*)canvas + g_abi->canvas_sk), width, height,
               frame_time_ns, light, alpha, &info);
    pthread_mutex_unlock(&g_replay_lock);
    return info.out.has_animations ? 0 : info.out.image_delay_ns;
}

/// End a window whose root node is empty now: free its layers and animators.
static void JNICALL replay_close(JNIEnv* env, jclass klass, jlong handle) {
    (void)env;
    (void)klass;
    struct replay* replay = (struct replay*)handle;
    struct tree_info info;
    pthread_mutex_lock(&g_replay_lock);
    draw_frame(replay, NULL, 0, 0, replay->clock[1], NULL, NULL, &info);
    pthread_mutex_unlock(&g_replay_lock);
    HWUI(root_destroy, void (*)(void*))(replay->root);
    HWUI(animation_destroy, void (*)(void*))(replay->animations);
    HWUI(animation_delete, void (*)(void*))(replay->animations);
    free(replay);
}

/// Bind the natives of the overlay class. Returns 1 on success, 0 when the
/// sysroot has no such class, -1 on an error.
JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_registerWindowReplay(JNIEnv* env, jclass klass) {
    (void)klass;
    jclass overlay = (*env)->FindClass(env, "android/view/RenderNodeOverlay");
    if (!overlay) {
        (*env)->ExceptionClear(env);
        return 0;
    }
    const JNINativeMethod methods[] = {
            {"nAvailable", "()Z", (void*)replay_available},
            {"nOpen", "(J)J", (void*)replay_open},
            {"nAnimate", "(JJ)V", (void*)replay_animate},
            {"nDraw", "(JJIIJFFFFFF)J", (void*)replay_draw},
            {"nClose", "(J)V", (void*)replay_close},
    };
    return (*env)->RegisterNatives(env, overlay, methods, 5) == JNI_OK ? 1 : -1;
}
