// render_shim.c -- the `raydo-art render-app` substrate shim (LD_PRELOAD).
//
// Ported from the E2D feasibility shim
// (research/art-feasibility/d-framework/native/framework_shim.c), with the
// property table dropped: `libartshim.so` (crates/raydo-art/shim/artshim.c)
// already serves `__system_property_*` from /data/raydo.properties, and both are
// LD_PRELOADed together. Three jobs remain:
//
//  1. LOAD libandroid_runtime.so + libhwui.so IN THE DEFAULT LINKER NAMESPACE.
//     `System.load` would go through libnativeloader and put the framework into
//     a fresh *classloader* namespace whose permitted paths are just
//     /data:/mnt/expand, so every system library is "not accessible". On device
//     the framework natives are registered from app_process in the default
//     namespace; a preload constructor does the same, RTLD_GLOBAL, before any
//     Java runs. This is what makes libhwui's exported
//     `register_android_graphics_classes(JNIEnv*)` reachable.
//
//  2. A memfd stand-in for /dev/binder (RAYDOART_BINDER_FAKE=1). There is no
//     servicemanager and no binder driver, but ProcessState::open_driver()
//     wants open(O_RDWR|O_CLOEXEC), ioctl(BINDER_VERSION)==8, ioctl(SET_MAX_
//     THREADS)==0 and an mmap of BINDER_VM_SIZE. A memfd satisfies open+mmap;
//     the two ioctls are answered here, everything else gets ENOTTY (and
//     therefore a normal "service unavailable" on the Java side).
//
//  3. THE Java -> `android::register_*_(_JNIEnv*)` BRIDGE
//     (dev.acos.art.RenderNat). It must live in the *same* object as the
//     constructor: bionic symbol lookup is namespace-scoped, so a library in
//     the id/task classloader namespace cannot dlsym a library from the default
//     namespace even with RTLD_GLOBAL (measured in E2D).
#define _GNU_SOURCE
#include <jni.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <pthread.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef __NR_memfd_create
#define __NR_memfd_create 319
#endif
#ifndef MFD_CLOEXEC
#define MFD_CLOEXEC 0x0001U
#endif

#define BINDER_VM_SIZE (1024 * 1024 - 2 * 4096)
#define LOG(...)                      \
    do {                              \
        dprintf(2, "RAYDOART[render]: "); \
        dprintf(2, __VA_ARGS__);      \
        dprintf(2, "\n");             \
    } while (0)

static int raydo_translated_process(void) {
    static int cached = -1;
    if (cached < 0) {
        const char* v = getenv("RAYDOLAUNCH_TRANSLATED");
        cached = v != NULL && v[0] == '1' && v[1] == '\0';
    }
    return cached;
}

extern void* __loader_dlsym(void*, const char*, const void*);

static void* raydo_handle(const char* soname, const char* path) {
    void* h = dlopen(soname, RTLD_LAZY | RTLD_NOLOAD);
    if (h == NULL) h = dlopen(path, RTLD_LAZY | RTLD_GLOBAL);
    return h;
}

static int raydo_extension_blocked(const char* token, size_t len) {
    static const char* blocked[] = {
        "GL_ANGLE_base_vertex_base_instance",
        "GL_ANGLE_multi_draw",
        "GL_CHROMIUM_bind_uniform_location",
    };
    for (size_t i = 0; i < sizeof(blocked) / sizeof(blocked[0]); i++) {
        if (strlen(blocked[i]) == len && memcmp(blocked[i], token, len) == 0) return 1;
    }
    return 0;
}

static const char* raydo_filter_extensions(const char* ext) {
    if (ext == NULL || !raydo_translated_process()) return ext;
    static __thread char out[16384];
    size_t o = 0;
    const char* p = ext;
    while (*p != '\0') {
        while (*p == ' ') p++;
        if (*p == '\0') break;
        const char* start = p;
        while (*p != '\0' && *p != ' ') p++;
        size_t len = (size_t)(p - start);
        if (raydo_extension_blocked(start, len)) continue;
        if (o != 0 && o + 1 < sizeof(out)) out[o++] = ' ';
        if (o + len >= sizeof(out)) break;
        memcpy(out + o, start, len);
        o += len;
    }
    out[o] = '\0';
    return out;
}

typedef const unsigned char* (*raydo_gl_get_string_fn)(unsigned int);
typedef const unsigned char* (*raydo_gl_get_string_i_fn)(unsigned int, unsigned int);
typedef void (*raydo_gl_get_integerv_fn)(unsigned int, int*);
typedef void (*raydo_egl_get_proc_fn)(const char*);
typedef void* (*raydo_egl_get_proc_symbol_fn)(const char*);

static void* g_gles_handle;
static void* g_egl_handle;
static volatile int g_arm_bridge_ready;

static const char* raydo_redirect_path(const char* path) {
    if (g_arm_bridge_ready && path != NULL && strcmp(path, "/proc/self/auxv") == 0) {
        return "/data/arm64.auxv";
    }
    return path;
}

static void raydo_load_gl_libraries(void) {
    if (!raydo_translated_process()) return;
    g_gles_handle = raydo_handle("libGLESv2.so", "/system/lib64/libGLESv2.so");
    g_egl_handle = raydo_handle("libEGL.so", "/system/lib64/libEGL.so");
}

static raydo_gl_get_string_fn raydo_real_gl_get_string(void) {
    static raydo_gl_get_string_fn fn;
    if (fn == NULL && g_gles_handle != NULL) {
        fn = (raydo_gl_get_string_fn)__loader_dlsym(g_gles_handle, "glGetString", __builtin_return_address(0));
    }
    return fn;
}

static raydo_gl_get_string_i_fn raydo_real_gl_get_string_i(void) {
    static raydo_gl_get_string_i_fn fn;
    if (fn == NULL && g_gles_handle != NULL) {
        fn = (raydo_gl_get_string_i_fn)__loader_dlsym(g_gles_handle, "glGetStringi", __builtin_return_address(0));
    }
    return fn;
}

static raydo_gl_get_integerv_fn raydo_real_gl_get_integerv(void) {
    static raydo_gl_get_integerv_fn fn;
    if (fn == NULL && g_gles_handle != NULL) {
        fn = (raydo_gl_get_integerv_fn)__loader_dlsym(g_gles_handle, "glGetIntegerv", __builtin_return_address(0));
    }
    return fn;
}

static const unsigned char* raydo_gl_get_string(unsigned int name) {
    raydo_gl_get_string_fn fn = raydo_real_gl_get_string();
    if (fn == NULL) return NULL;
    const unsigned char* value = fn(name);
    if (name == 0x1F03 && raydo_translated_process()) {
        return (const unsigned char*)raydo_filter_extensions((const char*)value);
    }
    return value;
}

static const unsigned char* raydo_gl_get_string_i(unsigned int name, unsigned int index) {
    raydo_gl_get_string_i_fn fn = raydo_real_gl_get_string_i();
    if (fn == NULL) return NULL;
    if (name != 0x1F03 || !raydo_translated_process()) return fn(name, index);
    unsigned int real_index = 0;
    unsigned int kept = 0;
    for (;;) {
        const unsigned char* value = fn(0x1F03, real_index);
        if (value == NULL) return NULL;
        if (!raydo_extension_blocked((const char*)value, strlen((const char*)value))) {
            if (kept == index) return value;
            kept++;
        }
        real_index++;
        if (real_index > 4096u) return NULL;
    }
}

static void raydo_gl_get_integerv(unsigned int name, int* data) {
    raydo_gl_get_integerv_fn fn = raydo_real_gl_get_integerv();
    if (fn == NULL) return;
    fn(name, data);
    if (name != 0x821D || data == NULL || !raydo_translated_process()) return;
    raydo_gl_get_string_i_fn fn_i = raydo_real_gl_get_string_i();
    if (fn_i == NULL) return;
    int blocked = 0;
    for (unsigned int i = 0; i < (unsigned int)*data; i++) {
        const unsigned char* value = fn_i(0x1F03, i);
        if (value == NULL) break;
        if (raydo_extension_blocked((const char*)value, strlen((const char*)value))) blocked++;
    }
    *data -= blocked;
}

static raydo_egl_get_proc_symbol_fn raydo_real_egl_get_proc(void) {
    static raydo_egl_get_proc_symbol_fn fn;
    if (fn == NULL && g_egl_handle != NULL) {
        fn = (raydo_egl_get_proc_symbol_fn)__loader_dlsym(g_egl_handle, "eglGetProcAddress", __builtin_return_address(0));
    }
    return fn;
}

static void* raydo_egl_get_proc(const char* name) {
    if (name != NULL && raydo_translated_process()) {
        if (strcmp(name, "glGetString") == 0) return (void*)raydo_gl_get_string;
        if (strcmp(name, "glGetStringi") == 0) return (void*)raydo_gl_get_string_i;
        if (strcmp(name, "glGetIntegerv") == 0) return (void*)raydo_gl_get_integerv;
    }
    raydo_egl_get_proc_symbol_fn fn = raydo_real_egl_get_proc();
    if (fn == NULL) return NULL;
    return fn(name);
}

void* dlsym(void* handle, const char* symbol) {
    if (symbol != NULL && raydo_translated_process()) {
        if (handle == g_gles_handle) {
            if (strcmp(symbol, "glGetString") == 0) return (void*)raydo_gl_get_string;
            if (strcmp(symbol, "glGetStringi") == 0) return (void*)raydo_gl_get_string_i;
            if (strcmp(symbol, "glGetIntegerv") == 0) return (void*)raydo_gl_get_integerv;
        } else if (handle == g_egl_handle) {
            if (strcmp(symbol, "eglGetProcAddress") == 0) return (void*)raydo_egl_get_proc;
        }
    }
    return __loader_dlsym(handle, symbol, __builtin_return_address(0));
}

// ------------------------------------------------------------------ (1) load

__attribute__((constructor)) static void raydoart_load_framework(void) {
    raydo_load_gl_libraries();
    const char* list = getenv("RAYDOART_LOAD");
    if (list == NULL || *list == '\0') list = "libandroid_runtime.so:libhwui.so";
    char buf[4096];
    snprintf(buf, sizeof(buf), "%s", list);
    for (char* save = NULL, *tok = strtok_r(buf, ":", &save); tok;
         tok = strtok_r(NULL, ":", &save)) {
        void* h = dlopen(tok, RTLD_NOW | RTLD_GLOBAL);
        if (h == NULL && tok[0] != '/') {
            // A bare soname is what the device uses; if the default namespace
            // does not resolve it, retry at its on-device absolute path.
            char path[512];
            snprintf(path, sizeof(path), "/system/lib64/%s", tok);
            h = dlopen(path, RTLD_NOW | RTLD_GLOBAL);
            if (h == NULL) h = dlopen(strcat(path, ".so"), RTLD_NOW | RTLD_GLOBAL);
        }
        if (h == NULL) LOG("dlopen(%s) FAILED: %s", tok, dlerror());
        else LOG("dlopen(%s) ok @%p (default namespace, RTLD_GLOBAL)", tok, h);
    }
}

// -------------------------------------------------- (2) fake /dev/binder{,fs}

static const char* kBinderPaths[] = {
        "/dev/binder", "/dev/hwbinder", "/dev/vndbinder", "/dev/binderfs/binder", NULL};

static char g_fake[8][64];
static int g_fake_n;

static int is_binder_path(const char* p) {
    if (p == NULL) return 0;
    for (int i = 0; kBinderPaths[i]; i++)
        if (strcmp(p, kBinderPaths[i]) == 0) return 1;
    return 0;
}

static int is_our_fd(int fd) {
    for (int i = 0; i < g_fake_n; i++)
        if (atoi(g_fake[i] + strcspn(g_fake[i], "=") + 1) == fd) return 1;
    return 0;
}

static int fake_binder(const char* path) {
    const char* on = getenv("RAYDOART_BINDER_FAKE");
    if (on == NULL || strcmp(on, "1") != 0) return -1;
    int fd = (int)syscall(__NR_memfd_create, "acosart-binder", MFD_CLOEXEC);
    if (fd < 0) {
        LOG("memfd_create failed: %s", strerror(errno));
        return -1;
    }
    if (ftruncate(fd, BINDER_VM_SIZE) != 0) LOG("ftruncate failed: %s", strerror(errno));
    if (g_fake_n < 8) {
        snprintf(g_fake[g_fake_n], sizeof(g_fake[0]), "%s=%d", path, fd);
        g_fake_n++;
    }
    return fd;
}

typedef int (*open_fn)(const char*, int, ...);
typedef int (*openat_fn)(int, const char*, int, ...);
typedef int (*ioctl_fn)(int, unsigned long, ...);

int open(const char* path, int flags, ...) {
    if (is_binder_path(path)) {
        int fd = fake_binder(path);
        if (fd >= 0) return fd;
    }
    static open_fn real;
    if (!real) real = (open_fn)dlsym(RTLD_NEXT, "open");
    va_list ap;
    va_start(ap, flags);
    mode_t mode = (mode_t)va_arg(ap, int);
    va_end(ap);
    return real(raydo_redirect_path(path), flags, mode);
}

int open64(const char* path, int flags, ...) {
    if (is_binder_path(path)) {
        int fd = fake_binder(path);
        if (fd >= 0) return fd;
    }
    static open_fn real;
    if (!real) real = (open_fn)dlsym(RTLD_NEXT, "open64");
    va_list ap;
    va_start(ap, flags);
    mode_t mode = (mode_t)va_arg(ap, int);
    va_end(ap);
    return real(raydo_redirect_path(path), flags, mode);
}

int openat(int dirfd, const char* path, int flags, ...) {
    static openat_fn real;
    if (!real) real = (openat_fn)dlsym(RTLD_NEXT, "openat");
    va_list ap;
    va_start(ap, flags);
    mode_t mode = (mode_t)va_arg(ap, int);
    va_end(ap);
    return real(dirfd, raydo_redirect_path(path), flags, mode);
}

int openat64(int dirfd, const char* path, int flags, ...) {
    static openat_fn real;
    if (!real) real = (openat_fn)dlsym(RTLD_NEXT, "openat64");
    va_list ap;
    va_start(ap, flags);
    mode_t mode = (mode_t)va_arg(ap, int);
    va_end(ap);
    return real(dirfd, raydo_redirect_path(path), flags, mode);
}

int __open_2(const char* path, int flags) {
    if (is_binder_path(path)) {
        int fd = fake_binder(path);
        if (fd >= 0) return fd;
    }
    static open_fn real;
    if (!real) real = (open_fn)dlsym(RTLD_NEXT, "__open_2");
    return real(path, flags);
}

int __openat_2(int dirfd, const char* path, int flags) {
    static openat_fn real;
    if (!real) real = (openat_fn)dlsym(RTLD_NEXT, "__openat_2");
    return real(dirfd, path, flags);
}

int ioctl(int fd, int request, ...) {
    va_list ap;
    va_start(ap, request);
    void* arg = va_arg(ap, void*);
    va_end(ap);

    static ioctl_fn real;
    if (!real) real = (ioctl_fn)dlsym(RTLD_NEXT, "ioctl");

    if (is_our_fd(fd)) {
        switch ((unsigned int)request) {
            case 0xc0046209u:  // BINDER_VERSION
                if (arg) *(int*)arg = 8;
                return 0;
            case 0x40046210u:  // BINDER_ENABLE_ONEWAY_SPAM_DETECTION
            case 0x40046208u:  // BINDER_SET_INHERIT_FIFO_PRIO
            case 0x40046205u:  // BINDER_SET_MAX_THREADS
                return 0;
            default:
                LOG("ioctl(fd=%d, req=0x%x) -> ENOTTY (no binder transport)", fd, (unsigned)request);
                errno = ENOTTY;
                return -1;
        }
    }
    return ((ioctl_fn)real)(fd, (unsigned long)request, arg);
}

// --------------------------------------------------------------------- (3) JNI

static void mangle_android_register(const char* plain, char* out, size_t n) {
    snprintf(out, n, "_ZN7android%zu%sEP7_JNIEnv", strlen(plain), plain);
}

static void mangle_global_register(const char* plain, char* out, size_t n) {
    snprintf(out, n, "_Z%zu%sP7_JNIEnv", strlen(plain), plain);
}

// Most entry points are in namespace android (_ZN7android...), a few
// (register_android_os_Binder/Process) are at global scope (_Z...).
static void* lookup_symbol(const char* plain, char* mangled, size_t n) {
    mangle_android_register(plain, mangled, n);
    void* p = dlsym(RTLD_DEFAULT, mangled);
    if (p) return p;
    char gmangled[256];
    mangle_global_register(plain, gmangled, sizeof(gmangled));
    p = dlsym(RTLD_DEFAULT, gmangled);
    if (p) {
        snprintf(mangled, n, "%s", gmangled);
        return p;
    }
    return dlsym(RTLD_DEFAULT, plain);
}

JNIEXPORT jlong JNICALL Java_dev_acos_art_RenderNat_sym(JNIEnv* env, jclass klass, jstring name) {
    (void)klass;
    const char* plain = (*env)->GetStringUTFChars(env, name, NULL);
    char mangled[256];
    void* p = lookup_symbol(plain, mangled, sizeof(mangled));
    (*env)->ReleaseStringUTFChars(env, name, plain);
    return (jlong)(intptr_t)p;
}

JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_register(JNIEnv* env, jclass klass, jstring name) {
    (void)klass;
    const char* plain = (*env)->GetStringUTFChars(env, name, NULL);
    char mangled[256];
    void* p = lookup_symbol(plain, mangled, sizeof(mangled));
    if (p == NULL) {
        LOG("register: missing symbol %s (%s)", plain, mangled);
        (*env)->ReleaseStringUTFChars(env, name, plain);
        return 0;
    }
    typedef void (*register_fn)(JNIEnv*);
    ((register_fn)p)(env);
    jint rc = 1;
    if ((*env)->ExceptionCheck(env)) rc = -1;  // leave it pending: Java prints it
    (*env)->ReleaseStringUTFChars(env, name, plain);
    return rc;
}

JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_setTimeOffset(
        JNIEnv* env, jclass klass, jlong offsetMs) {
    (void)env; (void)klass;
    typedef void (*raydo_set_time_offset_fn)(long long);
    static raydo_set_time_offset_fn fn = NULL;
    if (fn == NULL) {
        fn = (raydo_set_time_offset_fn)dlsym(RTLD_DEFAULT, "raydoart_set_time_offset");
    }
    if (fn == NULL) {
        LOG("RenderNat.setTimeOffset: raydoart_set_time_offset not found in libartshim.so");
        return 0;
    }
    fn((long long)offsetMs);
    return 1;
}

static void* raydo_nativebridge_handle(void) {
    void* h = dlopen("libnativebridge.so", RTLD_NOW | RTLD_NOLOAD);
    if (h == NULL) {
        h = dlopen("/apex/com.android.art/lib64/libnativebridge.so", RTLD_NOW | RTLD_NOLOAD);
    }
    if (h == NULL) {
        h = dlopen("libnativebridge.so", RTLD_NOW | RTLD_GLOBAL);
    }
    return h;
}

JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_armPreInitializeBridge(
        JNIEnv* env, jclass klass, jstring app_data_dir) {
    (void)klass;
    typedef bool (*fn_t)(const char*, const char*);
    void* h = raydo_nativebridge_handle();
    fn_t fn = h ? (fn_t)dlsym(h, "PreInitializeNativeBridge") : NULL;
    if (!fn) {
        LOG("arm bridge: PreInitializeNativeBridge symbol missing");
        return 0;
    }
    const char* dir = app_data_dir ? (*env)->GetStringUTFChars(env, app_data_dir, NULL) : NULL;
    bool ok = fn(dir, "arm64");
    if (dir) (*env)->ReleaseStringUTFChars(env, app_data_dir, dir);
    if (ok) g_arm_bridge_ready = 1;
    return ok ? 1 : 0;
}

/*
 * API 34 emulator: hint sessions work, the preferred rate is 1 ms and the
 * example power HAL ignores each report. The sysroot has no power HAL.
 */
#define RAYDO_PH_SEAL_FUTURE_WRITE 0x10
#define RAYDO_PH_SEAL_SEAL 0x1
#define RAYDO_PH_F_ADD_SEALS 1033
#define RAYDO_PH_F_GET_SEALS 1034

int ashmem_set_prot_region(int fd, int prot) {
    int seals = fcntl(fd, RAYDO_PH_F_GET_SEALS);
    if (seals == -1) {
        int (*real_fn)(int, int) = NULL;
        *(void**)(&real_fn) = dlsym(RTLD_NEXT, "ashmem_set_prot_region");
        if (real_fn) return real_fn(fd, prot);
        return -1;
    }
    if (prot & PROT_WRITE) {
        if (seals & RAYDO_PH_SEAL_FUTURE_WRITE) {
            errno = EINVAL;
            return -1;
        }
        return 0;
    }
    if (prot == 0) {
        if (seals & RAYDO_PH_SEAL_SEAL) return 0;
        return fcntl(fd, RAYDO_PH_F_ADD_SEALS,
                     RAYDO_PH_SEAL_FUTURE_WRITE | RAYDO_PH_SEAL_SEAL) == -1
                   ? -1
                   : 0;
    }
    if (seals & RAYDO_PH_SEAL_SEAL) {
        errno = EINVAL;
        return -1;
    }
    if (seals & RAYDO_PH_SEAL_FUTURE_WRITE) return 0;
    return fcntl(fd, RAYDO_PH_F_ADD_SEALS, RAYDO_PH_SEAL_FUTURE_WRITE) == -1 ? -1 : 0;
}

#define RAYDO_PH_MAX_TIDS 32
#define RAYDO_PH_SESSION_MAGIC 0x50485353
typedef struct raydo_hint_session {
    int magic;
    size_t count;
    int32_t tids[RAYDO_PH_MAX_TIDS];
    int64_t target;
} raydo_hint_session;
static int raydo_hint_manager;

static raydo_hint_session* raydo_ph_session(void* raw) {
    raydo_hint_session* s = (raydo_hint_session*)raw;
    if (!s || s->magic != RAYDO_PH_SESSION_MAGIC) return NULL;
    return s;
}

static int raydo_ph_set_threads(raydo_hint_session* s, const int32_t* tids, size_t size) {
    if (!s) return EINVAL;
    if (size == 0 || size > RAYDO_PH_MAX_TIDS) return EINVAL;
    for (size_t i = 0; i < size; i++) {
        /* The guest PID namespace starts at low tids; Android reserves those
         * for kernel threads, so reject them like a device does. */
        if (tids[i] <= 0) return EINVAL;
        if (tids[i] <= 2) return EPERM;
        if (syscall(SYS_tgkill, getpid(), tids[i], 0) != 0) return EPERM;
    }
    memcpy(s->tids, tids, size * sizeof(int32_t));
    s->count = size;
    return 0;
}

void* APerformanceHint_getManager(void) { return &raydo_hint_manager; }

int64_t APerformanceHint_getPreferredUpdateRateNanos(void* manager) {
    (void)manager;
    return 1000000;
}

void* APerformanceHint_createSession(void* manager, const int32_t* tids, size_t size,
                                     int64_t initial_target) {
    if (!manager || !tids || size == 0 || size > RAYDO_PH_MAX_TIDS) return NULL;
    raydo_hint_session* s = (raydo_hint_session*)calloc(1, sizeof(*s));
    if (!s) return NULL;
    s->magic = RAYDO_PH_SESSION_MAGIC;
    s->target = initial_target;
    memcpy(s->tids, tids, size * sizeof(int32_t));
    s->count = size;
    return s;
}

int APerformanceHint_updateTargetWorkDuration(void* session_raw, int64_t target) {
    raydo_hint_session* s = raydo_ph_session(session_raw);
    if (!s || target <= 0) return EINVAL;
    s->target = target;
    return 0;
}

int APerformanceHint_reportActualWorkDuration(void* session_raw, int64_t actual) {
    raydo_hint_session* s = raydo_ph_session(session_raw);
    if (!s || actual <= 0) return EINVAL;
    return 0;
}

void APerformanceHint_closeSession(void* session_raw) {
    raydo_hint_session* s = raydo_ph_session(session_raw);
    if (!s) return;
    s->magic = 0;
    free(s);
}

int APerformanceHint_sendHint(void* session_raw, int32_t hint) {
    if (!raydo_ph_session(session_raw) || hint < 0) return EINVAL;
    return 0;
}

int APerformanceHint_setThreads(void* session_raw, const int32_t* tids, size_t size) {
    raydo_hint_session* s = raydo_ph_session(session_raw);
    if (!s) return EINVAL;
    return raydo_ph_set_threads(s, tids, size);
}

int APerformanceHint_setPreferPowerEfficiency(void* session_raw, bool enabled) {
    (void)enabled;
    return raydo_ph_session(session_raw) ? 0 : EINVAL;
}

void APerformanceHint_getThreadIds(void* session_raw, int32_t* const tids, size_t* const size) {
    raydo_hint_session* s = raydo_ph_session(session_raw);
    if (!size) return;
    if (!s) {
        *size = 0;
        return;
    }
    if (!tids) {
        *size = s->count;
        return;
    }
    size_t n = *size < s->count ? *size : s->count;
    memcpy(tids, s->tids, n * sizeof(int32_t));
    *size = n;
}

int APerformanceHint_reportActualWorkDuration2(void* session_raw, void* work_duration) {
    (void)work_duration;
    return raydo_ph_session(session_raw) ? 0 : EINVAL;
}

static jlong ph_jni_acquire_manager(JNIEnv* env, jclass cls) {
    (void)env;
    (void)cls;
    return (jlong)(intptr_t)APerformanceHint_getManager();
}

static jlong ph_jni_get_preferred(JNIEnv* env, jclass cls, jlong manager) {
    (void)env;
    (void)cls;
    return (jlong)APerformanceHint_getPreferredUpdateRateNanos((void*)(intptr_t)manager);
}

static jlong ph_jni_create_session(JNIEnv* env, jclass cls, jlong manager, jintArray tids,
                                   jlong target) {
    (void)cls;
    if (!tids) return 0;
    jsize n = (*env)->GetArrayLength(env, tids);
    if (n <= 0 || n > RAYDO_PH_MAX_TIDS) return 0;
    jint buf[RAYDO_PH_MAX_TIDS];
    (*env)->GetIntArrayRegion(env, tids, 0, n, buf);
    return (jlong)(intptr_t)APerformanceHint_createSession(
        (void*)(intptr_t)manager, buf, (size_t)n, (int64_t)target);
}

static jintArray ph_jni_get_thread_ids(JNIEnv* env, jclass cls, jlong session) {
    (void)cls;
    raydo_hint_session* s = raydo_ph_session((void*)(intptr_t)session);
    if (!s) return (*env)->NewIntArray(env, 0);
    jintArray out = (*env)->NewIntArray(env, (jsize)s->count);
    if (!out) return NULL;
    (*env)->SetIntArrayRegion(env, out, 0, (jsize)s->count, s->tids);
    return out;
}

static void ph_jni_update_target(JNIEnv* env, jclass cls, jlong session, jlong target) {
    (void)env;
    (void)cls;
    APerformanceHint_updateTargetWorkDuration((void*)(intptr_t)session, (int64_t)target);
}

static void ph_jni_report_actual(JNIEnv* env, jclass cls, jlong session, jlong actual) {
    (void)env;
    (void)cls;
    APerformanceHint_reportActualWorkDuration((void*)(intptr_t)session, (int64_t)actual);
}

static void ph_jni_close(JNIEnv* env, jclass cls, jlong session) {
    (void)env;
    (void)cls;
    APerformanceHint_closeSession((void*)(intptr_t)session);
}

static void ph_jni_send_hint(JNIEnv* env, jclass cls, jlong session, jint hint) {
    (void)env;
    (void)cls;
    APerformanceHint_sendHint((void*)(intptr_t)session, (int32_t)hint);
}

static void ph_jni_set_threads(JNIEnv* env, jclass cls, jlong session, jintArray tids) {
    (void)cls;
    if (!tids) return;
    jsize n = (*env)->GetArrayLength(env, tids);
    if (n <= 0 || n > RAYDO_PH_MAX_TIDS) return;
    jint buf[RAYDO_PH_MAX_TIDS];
    (*env)->GetIntArrayRegion(env, tids, 0, n, buf);
    int err = APerformanceHint_setThreads((void*)(intptr_t)session, buf, (size_t)n);
    if (err != 0) {
        jclass ex = (*env)->FindClass(env, "java/lang/SecurityException");
        if (ex) (*env)->ThrowNew(env, ex, "thread id does not belong to the process");
    }
}

JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_registerPerformanceHint(JNIEnv* env,
                                                                           jclass klass) {
    (void)klass;
    jclass cls = (*env)->FindClass(env, "android/os/PerformanceHintManager");
    if (!cls) return -1;
    static const JNINativeMethod methods[] = {
        {"nativeAcquireManager", "()J", (void*)ph_jni_acquire_manager},
        {"nativeGetPreferredUpdateRateNanos", "(J)J", (void*)ph_jni_get_preferred},
        {"nativeCreateSession", "(J[IJ)J", (void*)ph_jni_create_session},
        {"nativeGetThreadIds", "(J)[I", (void*)ph_jni_get_thread_ids},
        {"nativeUpdateTargetWorkDuration", "(JJ)V", (void*)ph_jni_update_target},
        {"nativeReportActualWorkDuration", "(JJ)V", (void*)ph_jni_report_actual},
        {"nativeCloseSession", "(J)V", (void*)ph_jni_close},
        {"nativeSendHint", "(JI)V", (void*)ph_jni_send_hint},
        {"nativeSetThreads", "(J[I)V", (void*)ph_jni_set_threads},
    };
    if ((*env)->RegisterNatives(env, cls, methods,
                                (jint)(sizeof(methods) / sizeof(methods[0]))) != JNI_OK) {
        return -1;
    }
    return 1;
}

JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_forkProcess(JNIEnv* env, jclass klass) {
    (void)env;
    (void)klass;
    pid_t pid = fork();
    if (pid < 0) return -(jint)errno;
    return (jint)pid;
}

JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_waitForChild(
        JNIEnv* env, jclass klass, jint pid) {
    (void)env;
    (void)klass;
    int status = 0;
    int rc;
    do {
        rc = waitpid((pid_t)pid, &status, 0);
    } while (rc < 0 && errno == EINTR);
    if (rc < 0) return 1;
    if (WIFEXITED(status)) return WEXITSTATUS(status);
    if (WIFSIGNALED(status)) return 128 + WTERMSIG(status);
    return 1;
}

typedef void (*raydo_guest_call_add_arg64_fn)(void*, uint64_t);
typedef void (*raydo_guest_call_run_void_fn)(void*, uint64_t);

static pthread_once_t g_guest_call_once = PTHREAD_ONCE_INIT;
static int g_guest_call_resolved = 0;
static raydo_guest_call_add_arg64_fn g_guest_call_add_arg64 = NULL;
static raydo_guest_call_run_void_fn g_guest_call_run_void = NULL;

struct raydo_android_dlextinfo {
    uint64_t flags;
    void* reserved_addr;
    size_t reserved_size;
    int relro_fd;
    int library_fd;
    int64_t library_fd_offset;
    void* library_namespace;
};

#define RAYDO_DLEXT_USE_NAMESPACE 0x200ULL

static void* raydo_ndk_translation_handle(void) {
    static const char* paths[] = {
            "/system/lib64/libndk_translation.so",
            "libndk_translation.so",
    };
    for (size_t i = 0; i < sizeof(paths) / sizeof(paths[0]); i++) {
        void* h = dlopen(paths[i], RTLD_NOW | RTLD_NOLOAD);
        if (h != NULL) return h;
    }
    typedef void* (*raydo_get_namespace_fn)(const char*);
    typedef void* (*raydo_android_dlopen_ext_fn)(const char*, int, const void*);
    void* dl_android = dlopen("libdl_android.so", RTLD_NOW);
    if (dl_android == NULL) {
        dl_android = dlopen("/apex/com.android.runtime/lib64/bionic/libdl_android.so", RTLD_NOW);
    }
    if (dl_android == NULL) {
        dl_android = dlopen("/system/apex/com.android.runtime/lib64/bionic/libdl_android.so",
                            RTLD_NOW);
    }
    raydo_get_namespace_fn get_namespace =
            (raydo_get_namespace_fn)dlsym(RTLD_DEFAULT, "android_get_exported_namespace");
    if (get_namespace == NULL && dl_android != NULL) {
        get_namespace =
                (raydo_get_namespace_fn)dlsym(dl_android, "android_get_exported_namespace");
    }
    raydo_android_dlopen_ext_fn dlopen_ext =
            (raydo_android_dlopen_ext_fn)dlsym(RTLD_DEFAULT, "android_dlopen_ext");
    if (dlopen_ext == NULL && dl_android != NULL) {
        dlopen_ext = (raydo_android_dlopen_ext_fn)dlsym(dl_android, "android_dlopen_ext");
    }
    if (dlopen_ext == NULL) {
        void* dl = dlopen("libdl.so", RTLD_NOW);
        if (dl == NULL) {
            dl = dlopen("/apex/com.android.runtime/lib64/bionic/libdl.so", RTLD_NOW);
        }
        if (dl != NULL) {
            dlopen_ext = (raydo_android_dlopen_ext_fn)dlsym(dl, "android_dlopen_ext");
        }
    }
    if (get_namespace == NULL || dlopen_ext == NULL) {
        LOG("guest free-function: linker namespace lookup unavailable (get_ns=%p dlopen_ext=%p)",
            (void*)get_namespace, (void*)dlopen_ext);
        return NULL;
    }
    static const char* namespaces[] = {"system", "default", "com_android_art", "runtime"};
    for (size_t n = 0; n < sizeof(namespaces) / sizeof(namespaces[0]); n++) {
        void* ns = get_namespace(namespaces[n]);
        if (ns == NULL) continue;
        struct raydo_android_dlextinfo info;
        memset(&info, 0, sizeof(info));
        info.flags = RAYDO_DLEXT_USE_NAMESPACE;
        info.library_namespace = ns;
        for (size_t i = 0; i < sizeof(paths) / sizeof(paths[0]); i++) {
            void* h = dlopen_ext(paths[i], RTLD_NOW | RTLD_NOLOAD, &info);
            if (h != NULL) return h;
        }
    }
    LOG("guest free-function: libndk_translation.so not found");
    return NULL;
}

static void raydo_resolve_guest_call_symbols(void) {
    if (g_guest_call_resolved) return;
    g_guest_call_add_arg64 = (raydo_guest_call_add_arg64_fn)dlsym(
            RTLD_DEFAULT, "_ZN15ndk_translation9GuestCall11AddArgInt64Em");
    g_guest_call_run_void = (raydo_guest_call_run_void_fn)dlsym(
            RTLD_DEFAULT, "_ZN15ndk_translation9GuestCall7RunVoidEm");
    if (g_guest_call_add_arg64 == NULL || g_guest_call_run_void == NULL) {
        void* h = raydo_ndk_translation_handle();
        if (h != NULL) {
            if (g_guest_call_add_arg64 == NULL) {
                g_guest_call_add_arg64 = (raydo_guest_call_add_arg64_fn)dlsym(
                        h, "_ZN15ndk_translation9GuestCall11AddArgInt64Em");
            }
            if (g_guest_call_run_void == NULL) {
                g_guest_call_run_void = (raydo_guest_call_run_void_fn)dlsym(
                        h, "_ZN15ndk_translation9GuestCall7RunVoidEm");
            }
        }
    }
    g_guest_call_resolved = 1;
    if (g_guest_call_add_arg64 == NULL || g_guest_call_run_void == NULL) {
        LOG("guest free-function: GuestCall symbols unavailable (add=%p run=%p)",
            (void*)g_guest_call_add_arg64, (void*)g_guest_call_run_void);
    }
}

static int raydo_pointer_mapping_is_executable(uintptr_t addr) {
    FILE* maps = fopen("/proc/self/maps", "r");
    if (maps == NULL) return 0;
    char line[512];
    int executable = 0;
    while (fgets(line, sizeof(line), maps) != NULL) {
        unsigned long start = 0;
        unsigned long end = 0;
        char perms[8];
        if (sscanf(line, "%lx-%lx %7s", &start, &end, perms) != 3) continue;
        if (addr < (uintptr_t)start || addr >= (uintptr_t)end) continue;
        executable = strchr(perms, 'x') != NULL;
        break;
    }
    fclose(maps);
    return executable;
}

/**
 * Whether a free function is host code. An app frees many objects through a few
 * functions, so the answer is kept by address; bit 63, unused in a user address,
 * holds it.
 */
static int raydo_free_function_is_host(uintptr_t addr) {
    static _Atomic uint64_t known[256];
    const uint64_t host_bit = 1ULL << 63;
    _Atomic uint64_t* slot = &known[(addr >> 2) % 256];
    uint64_t seen = atomic_load_explicit(slot, memory_order_relaxed);
    if ((seen & ~host_bit) == (uint64_t)addr) return (seen & host_bit) != 0;
    int host = raydo_pointer_mapping_is_executable(addr);
    atomic_store_explicit(slot, (uint64_t)addr | (host ? host_bit : 0), memory_order_relaxed);
    return host;
}

static void JNICALL raydo_apply_free_function(
        JNIEnv* env, jclass klass, jlong free_function, jlong native_ptr) {
    (void)env;
    (void)klass;
    if (free_function == 0) return;
    void* fn = (void*)(uintptr_t)free_function;
    if (raydo_free_function_is_host((uintptr_t)free_function)) {
        ((void (*)(void*))fn)((void*)(uintptr_t)native_ptr);
        return;
    }
    pthread_once(&g_guest_call_once, raydo_resolve_guest_call_symbols);
    if (g_guest_call_add_arg64 == NULL || g_guest_call_run_void == NULL) {
        LOG("guest free-function: cannot dispatch guest callback %p", fn);
        return;
    }
    struct {
        unsigned char bytes[0xf0];
    } __attribute__((aligned(16))) call;
    memset(&call, 0, sizeof(call));
    g_guest_call_add_arg64(&call, (uint64_t)(uintptr_t)native_ptr);
    g_guest_call_run_void(&call, (uint64_t)(uintptr_t)free_function);
}

JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_installGuestFreeFunction(
        JNIEnv* env, jclass klass) {
    (void)klass;
    jclass registry = (*env)->FindClass(env, "libcore/util/NativeAllocationRegistry");
    if (registry == NULL) {
        LOG("installGuestFreeFunction: NativeAllocationRegistry not found");
        return 0;
    }
    JNINativeMethod method = {"applyFreeFunction", "(JJ)V", (void*)raydo_apply_free_function};
    if ((*env)->RegisterNatives(env, registry, &method, 1) != JNI_OK) {
        LOG("installGuestFreeFunction: RegisterNatives failed");
        return 0;
    }
    return 1;
}

// ------------------------------------------------ (4) Camera Option A frame sink
//
// CAMERA3 (ADR camera frames Option A): the host Session Controller (`hw.camera`
// in raydo-services) serves ICameraService / ICameraDeviceUser and drives
// ICameraDeviceCallbacks. Pixels are filled in-process by this tiny JNI helper
// on the app's own local ANativeWindow (from the stream's Surface), exercising
// the real stock libgui BufferQueue, libnativewindow AHardwareBuffer_lockPlanes,
// gralloc_shim.c YUV_420_888/BLOB, and ImageReader.OnImageAvailableListener.

#include <poll.h>
#include <pthread.h>

typedef struct ANativeWindow ANativeWindow;
typedef struct ANativeWindowBuffer ANativeWindowBuffer;
typedef struct AHardwareBuffer AHardwareBuffer;

typedef struct {
    int32_t left;
    int32_t top;
    int32_t right;
    int32_t bottom;
} raydo_arect_t;

typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t layers;
    uint32_t format;
    uint64_t usage;
    uint32_t stride;
    uint32_t rfu0;
    uint64_t rfu1;
} raydo_ahb_desc_t;

typedef struct {
    void* data;
    uint32_t pixelStride;
    uint32_t rowStride;
} raydo_ahb_plane_t;

typedef struct {
    uint32_t planeCount;
    raydo_ahb_plane_t planes[4];
} raydo_ahb_planes_t;

typedef ANativeWindow* (*fn_ANW_fromSurface)(JNIEnv*, jobject);
typedef void (*fn_ANW_release)(ANativeWindow*);
typedef int32_t (*fn_ANW_getDim)(ANativeWindow*);
typedef int32_t (*fn_ANW_setUsage)(ANativeWindow*, uint64_t);
typedef int32_t (*fn_ANW_setDims)(ANativeWindow*, int32_t, int32_t);
typedef int32_t (*fn_ANW_setFormat)(ANativeWindow*, int32_t);
typedef int32_t (*fn_ANW_setTimestamp)(ANativeWindow*, int64_t);
typedef int32_t (*fn_ANW_dequeue)(ANativeWindow*, ANativeWindowBuffer**, int*);
typedef int32_t (*fn_ANW_queue)(ANativeWindow*, ANativeWindowBuffer*, int);
typedef int32_t (*fn_ANW_cancel)(ANativeWindow*, ANativeWindowBuffer*, int);
typedef AHardwareBuffer* (*fn_ANWB_getAHB)(ANativeWindowBuffer*);
typedef void (*fn_AHB_describe)(const AHardwareBuffer*, raydo_ahb_desc_t*);
typedef int (*fn_AHB_lockPlanes)(AHardwareBuffer*, uint64_t, int32_t, const raydo_arect_t*, raydo_ahb_planes_t*);
typedef int (*fn_AHB_lock)(AHardwareBuffer*, uint64_t, int32_t, const raydo_arect_t*, void**);
typedef int (*fn_AHB_unlock)(AHardwareBuffer*, int32_t*);
typedef int (*fn_ANW_perform)(ANativeWindow*, int, ...);

/* Verified against this image's libnativewindow.so and libgui.so (Surface::perform). */
#define RAYDO_ANW_PERFORM_OFFSET 0x98
#define RAYDO_NATIVE_WINDOW_API_CONNECT 13
#define RAYDO_NATIVE_WINDOW_API_DISCONNECT 14
#define RAYDO_NATIVE_WINDOW_API_CAMERA 4
/* NATIVE_WINDOW_SET_DEQUEUE_TIMEOUT: verified in this image's libgui.so (Surface::perform's
 * jump table entry 37 reads an int64 and calls IGraphicBufferProducer::setDequeueTimeout; 36 and
 * 38 are GET_LAST_DEQUEUE_START / _DURATION). */
#define RAYDO_NATIVE_WINDOW_SET_DEQUEUE_TIMEOUT 37
#define RAYDO_AHB_USAGE_CPU_WRITE_OFTEN 0x30ULL
#define RAYDO_AHB_USAGE_CPU_READ_OFTEN 0x3ULL
#define RAYDO_FMT_RGBA_8888 0x1u
#define RAYDO_FMT_RGBX_8888 0x2u
#define RAYDO_FMT_BLOB 0x21u
#define RAYDO_FMT_YUV_420_888 0x23u
#define RAYDO_CAMERA3_JPEG_BLOB_ID 0x000000FFu
#define RAYDO_FRAME_BLOB_MAGIC 0x464D4341u
#define RAYDO_FRAME_BLOB_VERSION 1u

typedef struct {
    uint32_t magic;
    uint32_t version;
    uint32_t width;
    uint32_t height;
    uint32_t flags;
    uint32_t rgba_offset;
    uint32_t rgba_size;
    uint32_t yuv_offset;
    uint32_t yuv_size;
    uint32_t jpeg_offset;
    uint32_t jpeg_size;
    uint32_t crc32_yuv;
} raydo_cam_frame_blob_t;

static struct {
    int loaded;
    fn_ANW_fromSurface fromSurface;
    fn_ANW_release release;
    fn_ANW_getDim getWidth;
    fn_ANW_getDim getHeight;
    fn_ANW_getDim getFormat;
    fn_ANW_setUsage setUsage;
    fn_ANW_setDims setDims;
    fn_ANW_setFormat setFormat;
    fn_ANW_setTimestamp setTimestamp;
    fn_ANW_dequeue dequeue;
    fn_ANW_queue queue;
    fn_ANW_cancel cancel;
    fn_ANWB_getAHB getAHB;
    fn_AHB_describe describe;
    fn_AHB_lockPlanes lockPlanes;
    fn_AHB_lock lock;
    fn_AHB_unlock unlock;
} g_cam_api;

#define RAYDO_MAX_CAM_STREAMS 16
static pthread_mutex_t g_cam_lock = PTHREAD_MUTEX_INITIALIZER;
/* CR1FIX #17: g_cam_lock guards only this table. A delivery pins its stream
 * (`inflight`) under the lock and then works on the window WITHOUT it, so a
 * dequeue that cannot return never stalls release, registration or any other
 * stream. Closing a stream is `closing` -> disconnect the producer (which wakes a
 * blocked dequeue) -> wait for `inflight == 0` -> drop the window reference. */
static pthread_cond_t g_cam_cond = PTHREAD_COND_INITIALIZER;
/* A full queue drops the frame (as real Android does); it never blocks the sink. */
#define RAYDO_CAM_DEQUEUE_TIMEOUT_NS 0LL
static struct {
    int active;
    int closing;
    int inflight;
    unsigned drops;
    int stream_id;
    ANativeWindow* anw;
    int width;
    int height;
    int format;
} g_cam_streams[RAYDO_MAX_CAM_STREAMS];

static int cam_load_api(void) {
    if (g_cam_api.loaded) return 0;
    void* h_android = dlopen("libandroid.so", RTLD_LAZY | RTLD_LOCAL);
    if (!h_android) h_android = dlopen("/system/lib64/libandroid.so", RTLD_LAZY | RTLD_LOCAL);
    void* h_nw = dlopen("libnativewindow.so", RTLD_LAZY | RTLD_LOCAL);
    if (!h_nw) h_nw = dlopen("/system/lib64/libnativewindow.so", RTLD_LAZY | RTLD_LOCAL);
    if (!h_android || !h_nw) {
        LOG("camera-sink: dlopen failed android=%p nw=%p err=%s", h_android, h_nw, dlerror());
        return -ENOSYS;
    }
    g_cam_api.fromSurface = (fn_ANW_fromSurface)dlsym(h_android, "ANativeWindow_fromSurface");
    g_cam_api.release = (fn_ANW_release)dlsym(h_nw, "ANativeWindow_release");
    g_cam_api.getWidth = (fn_ANW_getDim)dlsym(h_nw, "ANativeWindow_getWidth");
    g_cam_api.getHeight = (fn_ANW_getDim)dlsym(h_nw, "ANativeWindow_getHeight");
    g_cam_api.getFormat = (fn_ANW_getDim)dlsym(h_nw, "ANativeWindow_getFormat");
    g_cam_api.setUsage = (fn_ANW_setUsage)dlsym(h_nw, "ANativeWindow_setUsage");
    g_cam_api.setDims = (fn_ANW_setDims)dlsym(h_nw, "ANativeWindow_setBuffersDimensions");
    g_cam_api.setFormat = (fn_ANW_setFormat)dlsym(h_nw, "ANativeWindow_setBuffersFormat");
    g_cam_api.setTimestamp = (fn_ANW_setTimestamp)dlsym(h_nw, "ANativeWindow_setBuffersTimestamp");
    g_cam_api.dequeue = (fn_ANW_dequeue)dlsym(h_nw, "ANativeWindow_dequeueBuffer");
    g_cam_api.queue = (fn_ANW_queue)dlsym(h_nw, "ANativeWindow_queueBuffer");
    g_cam_api.cancel = (fn_ANW_cancel)dlsym(h_nw, "ANativeWindow_cancelBuffer");
    g_cam_api.getAHB = (fn_ANWB_getAHB)dlsym(h_nw, "ANativeWindowBuffer_getHardwareBuffer");
    g_cam_api.describe = (fn_AHB_describe)dlsym(h_nw, "AHardwareBuffer_describe");
    g_cam_api.lockPlanes = (fn_AHB_lockPlanes)dlsym(h_nw, "AHardwareBuffer_lockPlanes");
    g_cam_api.lock = (fn_AHB_lock)dlsym(h_nw, "AHardwareBuffer_lock");
    g_cam_api.unlock = (fn_AHB_unlock)dlsym(h_nw, "AHardwareBuffer_unlock");
    if (!g_cam_api.fromSurface || !g_cam_api.release || !g_cam_api.dequeue || !g_cam_api.queue ||
        !g_cam_api.getAHB || !g_cam_api.describe || !g_cam_api.lockPlanes || !g_cam_api.unlock) {
        LOG("camera-sink: missing ANativeWindow/AHardwareBuffer symbol(s)");
        return -ENOSYS;
    }
    g_cam_api.loaded = 1;
    return 0;
}

static int cam_anw_connect(ANativeWindow* anw) {
    fn_ANW_perform perform = *(fn_ANW_perform*)((char*)anw + RAYDO_ANW_PERFORM_OFFSET);
    if (!perform) return -EINVAL;
    return perform(anw, RAYDO_NATIVE_WINDOW_API_CONNECT, RAYDO_NATIVE_WINDOW_API_CAMERA);
}

/* Make dequeueBuffer return -ETIMEDOUT instead of blocking when no buffer is free. */
static int cam_anw_set_dequeue_timeout(ANativeWindow* anw, int64_t timeout_ns) {
    fn_ANW_perform perform = *(fn_ANW_perform*)((char*)anw + RAYDO_ANW_PERFORM_OFFSET);
    if (!perform) return -EINVAL;
    return perform(anw, RAYDO_NATIVE_WINDOW_SET_DEQUEUE_TIMEOUT, timeout_ns);
}

static void cam_anw_disconnect(ANativeWindow* anw) {
    fn_ANW_perform perform = *(fn_ANW_perform*)((char*)anw + RAYDO_ANW_PERFORM_OFFSET);
    if (perform) {
        (void)perform(anw, RAYDO_NATIVE_WINDOW_API_DISCONNECT, RAYDO_NATIVE_WINDOW_API_CAMERA, 0);
    }
}

/* Pin a live stream for one delivery. Returns its window (or NULL with *err set). */
static ANativeWindow* cam_stream_begin(int streamId, int* req_w, int* req_h, int* slot_out,
                                       int* err) {
    pthread_mutex_lock(&g_cam_lock);
    if (!g_cam_api.loaded) {
        pthread_mutex_unlock(&g_cam_lock);
        *err = -ENOSYS;
        return NULL;
    }
    for (int i = 0; i < RAYDO_MAX_CAM_STREAMS; i++) {
        if (g_cam_streams[i].active && !g_cam_streams[i].closing &&
            g_cam_streams[i].stream_id == streamId) {
            if (*req_w <= 0) *req_w = g_cam_streams[i].width;
            if (*req_h <= 0) *req_h = g_cam_streams[i].height;
            g_cam_streams[i].inflight++;
            *slot_out = i;
            ANativeWindow* anw = g_cam_streams[i].anw;
            pthread_mutex_unlock(&g_cam_lock);
            return anw;
        }
    }
    pthread_mutex_unlock(&g_cam_lock);
    *err = -ENOENT;
    return NULL;
}

static void cam_stream_end(int slot) {
    pthread_mutex_lock(&g_cam_lock);
    if (--g_cam_streams[slot].inflight == 0) pthread_cond_broadcast(&g_cam_cond);
    pthread_mutex_unlock(&g_cam_lock);
}

/* A dequeue that returned because the queue is full is a dropped frame, not an
 * error. Logs the first drop and then every 128th per stream. */
static int cam_dequeue_failed(int slot, int streamId, const char* what, int rc) {
    if (rc != -ETIMEDOUT && rc != -EAGAIN) {
        LOG("camera-sink: %sdequeueBuffer(stream=%d) failed rc=%d", what, (int)streamId, rc);
        return rc;
    }
    pthread_mutex_lock(&g_cam_lock);
    unsigned n = ++g_cam_streams[slot].drops;
    pthread_mutex_unlock(&g_cam_lock);
    if (n == 1u || (n % 128u) == 0u) {
        LOG("camera-sink: stream %d queue full, dropped %u frame(s)", (int)streamId, n);
    }
    return 0;
}

/* Close slot `i` (g_cam_lock held; may release it while waiting). The producer is
 * disconnected FIRST: that wakes a delivery blocked in dequeue so `inflight` can
 * drain. Other callers that need the same slot wait for it to finish. */
static void cam_close_slot_locked(int i) {
    if (g_cam_streams[i].closing) {
        while (g_cam_streams[i].active && g_cam_streams[i].closing) {
            pthread_cond_wait(&g_cam_cond, &g_cam_lock);
        }
        return;
    }
    g_cam_streams[i].closing = 1;
    ANativeWindow* anw = g_cam_streams[i].anw;
    if (anw) cam_anw_disconnect(anw);
    while (g_cam_streams[i].inflight > 0) pthread_cond_wait(&g_cam_cond, &g_cam_lock);
    if (anw && g_cam_api.release) g_cam_api.release(anw);
    g_cam_streams[i].anw = NULL;
    g_cam_streams[i].active = 0;
    g_cam_streams[i].closing = 0;
    pthread_cond_broadcast(&g_cam_cond);
}

/* Deterministic RAYDO_PATTERN_COLORBARS_V1 test pattern (YUV_420_888):
 *   - Rows 0 .. 3*H/4 - 1: 8 vertical BT.601 color bars
 *       0=White(235,128,128), 1=Yellow(210,16,146), 2=Cyan(170,166,16),
 *       3=Green(145,54,34),   4=Magenta(106,202,222), 5=Red(81,90,240),
 *       6=Blue(41,240,110),   7=Black(16,128,128)
 *   - Rows 3*H/4 .. H - 1: horizontal luma gradient Y = x*255/(W-1), U=128, V=128
 *   - Frame tag at row 0, x=0..3:
 *       Y(0,0)=0xA0|(fn&0xF), Y(1,0)=(fn>>4)&0xFF, Y(2,0)=(fn>>12)&0xFF, Y(3,0)=0x5A
 * Keep in exact sync with Rust reference in crates/raydo-services/src/modules/camera.rs. */
static const uint8_t kBarY[8] = {235, 210, 170, 145, 106, 81, 41, 16};
static const uint8_t kBarU[8] = {128, 16, 166, 54, 202, 90, 240, 128};
static const uint8_t kBarV[8] = {128, 146, 16, 34, 222, 240, 110, 128};

static void fill_yuv420_colorbars(const raydo_ahb_planes_t* p,
                                  uint32_t w, uint32_t h, uint64_t frame_number) {
    uint8_t* y_base = (uint8_t*)p->planes[0].data;
    uint32_t y_row = p->planes[0].rowStride;
    uint32_t y_px = p->planes[0].pixelStride ? p->planes[0].pixelStride : 1u;

    uint8_t* u_base = (uint8_t*)p->planes[1].data;
    uint32_t u_row = p->planes[1].rowStride;
    uint32_t u_px = p->planes[1].pixelStride ? p->planes[1].pixelStride : 1u;

    uint8_t* v_base = (uint8_t*)p->planes[2].data;
    uint32_t v_row = p->planes[2].rowStride;
    uint32_t v_px = p->planes[2].pixelStride ? p->planes[2].pixelStride : 1u;

    uint32_t ramp_y0 = (h * 3u) / 4u;
    for (uint32_t y = 0; y < h; y++) {
        uint8_t* row = y_base + (size_t)y * y_row;
        for (uint32_t x = 0; x < w; x++) {
            uint8_t val;
            if (y == 0 && x < 4u) {
                if (x == 0u) val = (uint8_t)(0xA0u | (frame_number & 0x0Fu));
                else if (x == 1u) val = (uint8_t)((frame_number >> 4) & 0xFFu);
                else if (x == 2u) val = (uint8_t)((frame_number >> 12) & 0xFFu);
                else val = 0x5Au;
            } else if (y >= ramp_y0) {
                val = (w > 1u) ? (uint8_t)((x * 255u) / (w - 1u)) : 128u;
            } else {
                uint32_t bar = (x * 8u) / w;
                if (bar > 7u) bar = 7u;
                val = kBarY[bar];
            }
            row[(size_t)x * y_px] = val;
        }
    }

    uint32_t cw = (w + 1u) / 2u;
    uint32_t ch = (h + 1u) / 2u;
    uint32_t ramp_cy0 = ramp_y0 / 2u;
    for (uint32_t cy = 0; cy < ch; cy++) {
        uint8_t* ur = u_base + (size_t)cy * u_row;
        uint8_t* vr = v_base + (size_t)cy * v_row;
        for (uint32_t cx = 0; cx < cw; cx++) {
            uint8_t uval, vval;
            if (cy >= ramp_cy0) {
                uval = 128u;
                vval = 128u;
            } else {
                uint32_t x = cx * 2u;
                uint32_t bar = (x * 8u) / w;
                if (bar > 7u) bar = 7u;
                uval = kBarU[bar];
                vval = kBarV[bar];
            }
            ur[(size_t)cx * u_px] = uval;
            vr[(size_t)cx * v_px] = vval;
        }
    }
}

JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_cameraSinkRegister(
        JNIEnv* env, jclass klass, jint streamId, jobject surface, jint width, jint height) {
    (void)klass;
    if (!surface) return -EINVAL;
    pthread_mutex_lock(&g_cam_lock);
    int rc = cam_load_api();
    if (rc != 0) {
        pthread_mutex_unlock(&g_cam_lock);
        return rc;
    }
    ANativeWindow* anw = g_cam_api.fromSurface(env, surface);
    if (!anw) {
        pthread_mutex_unlock(&g_cam_lock);
        LOG("camera-sink: ANativeWindow_fromSurface returned NULL for stream %d", (int)streamId);
        return -EINVAL;
    }
    int conn_rc = cam_anw_connect(anw);
    if (conn_rc != 0) {
        LOG("camera-sink: stream %d connect(CAMERA) -> %d", (int)streamId, conn_rc);
    }
    {
        int trc = cam_anw_set_dequeue_timeout(anw, RAYDO_CAM_DEQUEUE_TIMEOUT_NS);
        if (trc != 0) {
            LOG("camera-sink: stream %d setDequeueTimeout -> %d (a full queue can block a delivery)",
                (int)streamId, trc);
        }
    }
    if (g_cam_api.setUsage) {
        (void)g_cam_api.setUsage(anw, RAYDO_AHB_USAGE_CPU_WRITE_OFTEN);
    }
    int w = g_cam_api.getWidth ? g_cam_api.getWidth(anw) : (int)width;
    int h = g_cam_api.getHeight ? g_cam_api.getHeight(anw) : (int)height;
    int fmt = g_cam_api.getFormat ? g_cam_api.getFormat(anw) : (int)RAYDO_FMT_YUV_420_888;
    /* HAL_PIXEL_FORMAT_BLOB (0x21) buffers MUST have height == 1 on BufferQueue
     * (ImageReader.getLockedImageInfo asserts buffer->height == 1), with width = maxBlobBytes. */
    if (fmt == (int)RAYDO_FMT_BLOB) {
        int32_t max_blob = (width > 0 && height > 0) ? (width * height * 2) : (256 * 1024);
        if (max_blob < 262144) max_blob = 262144;
        if (g_cam_api.setDims) {
            (void)g_cam_api.setDims(anw, max_blob, 1);
            w = max_blob;
            h = 1;
        }
    } else if (width > 0 && height > 0 && (w != width || h != height) && g_cam_api.setDims) {
        (void)g_cam_api.setDims(anw, width, height);
        w = width;
        h = height;
    }
    /* SurfaceView / SurfaceTexture preview streams default to IMPLEMENTATION_DEFINED/YV12;
     * force RGBA_8888 so Raydo surface_client::capture_composite can composite the BLAST layer. */
    if (fmt != (int)RAYDO_FMT_BLOB && fmt != (int)RAYDO_FMT_YUV_420_888 && g_cam_api.setFormat) {
        (void)g_cam_api.setFormat(anw, (int32_t)RAYDO_FMT_RGBA_8888);
        fmt = (int)RAYDO_FMT_RGBA_8888;
    }
    int slot = -1;
    for (int i = 0; i < RAYDO_MAX_CAM_STREAMS; i++) {
        if (g_cam_streams[i].active && g_cam_streams[i].stream_id == streamId) {
            cam_close_slot_locked(i);
            slot = i;
            break;
        }
    }
    if (slot < 0 || g_cam_streams[slot].active) {
        slot = -1;
        for (int i = 0; i < RAYDO_MAX_CAM_STREAMS; i++) {
            if (!g_cam_streams[i].active) { slot = i; break; }
        }
    }
    if (slot < 0) {
        cam_anw_disconnect(anw);
        g_cam_api.release(anw);
        pthread_mutex_unlock(&g_cam_lock);
        return -ENOMEM;
    }
    g_cam_streams[slot].active = 1;
    g_cam_streams[slot].closing = 0;
    g_cam_streams[slot].inflight = 0;
    g_cam_streams[slot].drops = 0;
    g_cam_streams[slot].stream_id = (int)streamId;
    g_cam_streams[slot].anw = anw;
    g_cam_streams[slot].width = w;
    g_cam_streams[slot].height = h;
    g_cam_streams[slot].format = fmt;
    pthread_mutex_unlock(&g_cam_lock);
    LOG("camera-sink: registered stream %d (%dx%d fmt=0x%x)", (int)streamId, w, h, (unsigned)fmt);
    return 0;
}

JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_cameraSinkDeliver(
        JNIEnv* env, jclass klass, jint streamId, jint width, jint height,
        jlong frameNumber, jlong timestampNs, jint patternId) {
    (void)env; (void)klass; (void)patternId;
    int req_w = (int)width;
    int req_h = (int)height;
    int slot = -1;
    int lerr = 0;
    ANativeWindow* anw = cam_stream_begin((int)streamId, &req_w, &req_h, &slot, &lerr);
    if (!anw) {
        if (lerr == -ENOENT) LOG("camera-sink: deliver unknown stream %d", (int)streamId);
        return lerr;
    }

    if (g_cam_api.setTimestamp) {
        (void)g_cam_api.setTimestamp(anw, (int64_t)timestampNs);
    }
    ANativeWindowBuffer* buf = NULL;
    int fence_fd = -1;
    int rc = g_cam_api.dequeue(anw, &buf, &fence_fd);
    if (fence_fd >= 0) close(fence_fd);
    if (rc != 0 || !buf) {
        rc = rc ? cam_dequeue_failed(slot, (int)streamId, "", rc) : -EIO;
        cam_stream_end(slot);
        return rc;
    }

    AHardwareBuffer* ahb = g_cam_api.getAHB(buf);
    if (!ahb) {
        if (g_cam_api.cancel) g_cam_api.cancel(anw, buf, -1);
        cam_stream_end(slot);
        return -EINVAL;
    }
    raydo_ahb_desc_t desc;
    memset(&desc, 0, sizeof(desc));
    g_cam_api.describe(ahb, &desc);
    uint32_t w = desc.width ? desc.width : (uint32_t)req_w;
    uint32_t h = desc.height ? desc.height : (uint32_t)req_h;

    if (desc.format == RAYDO_FMT_YUV_420_888) {
        raydo_ahb_planes_t planes;
        memset(&planes, 0, sizeof(planes));
        rc = g_cam_api.lockPlanes(ahb, RAYDO_AHB_USAGE_CPU_WRITE_OFTEN, -1, NULL, &planes);
        if (rc != 0 || planes.planeCount < 3u) {
            LOG("camera-sink: lockPlanes failed rc=%d count=%u", rc, planes.planeCount);
            if (rc == 0) g_cam_api.unlock(ahb, NULL);
            if (g_cam_api.cancel) g_cam_api.cancel(anw, buf, -1);
            cam_stream_end(slot);
            return rc ? rc : -EINVAL;
        }
        fill_yuv420_colorbars(&planes, w, h, (uint64_t)frameNumber);
        g_cam_api.unlock(ahb, NULL);
    } else if (g_cam_api.lock) {
        void* vaddr = NULL;
        rc = g_cam_api.lock(ahb, RAYDO_AHB_USAGE_CPU_WRITE_OFTEN, -1, NULL, &vaddr);
        if (rc != 0 || !vaddr) {
            if (g_cam_api.cancel) g_cam_api.cancel(anw, buf, -1);
            cam_stream_end(slot);
            return rc ? rc : -EIO;
        }
        if (desc.format == RAYDO_FMT_BLOB) {
            uint8_t* dst = (uint8_t*)vaddr;
            size_t cap = (size_t)w * (size_t)(h ? h : 1u);
            if (cap >= 24u) {
                memcpy(dst, "RAYDOBLOB", 8);
                uint64_t fn = (uint64_t)frameNumber;
                uint64_t ts = (uint64_t)timestampNs;
                memcpy(dst + 8, &fn, 8);
                memcpy(dst + 16, &ts, 8);
            }
        } else {
            /* Little-endian RGBA_8888: byte0=R, byte1=G, byte2=B, byte3=A -> 0xAABBGGRR. */
            static const uint32_t kBarRgba[8] = {
                0xFFFFFFFFu, /* 0: White   (255,255,255) */
                0xFF00FFFFu, /* 1: Yellow  (255,255,0)   */
                0xFFFFFF00u, /* 2: Cyan    (0,255,255)   */
                0xFF00FF00u, /* 3: Green   (0,255,0)     */
                0xFFFF00FFu, /* 4: Magenta (255,0,255)   */
                0xFF0000FFu, /* 5: Red     (255,0,0)     */
                0xFFFF0000u, /* 6: Blue    (0,0,255)     */
                0xFF000000u, /* 7: Black   (0,0,0)       */
            };
            uint32_t stride = desc.stride ? desc.stride : w;
            uint32_t ramp_y0 = (h * 3u) / 4u;
            uint32_t* px = (uint32_t*)vaddr;
            for (uint32_t y = 0; y < h; y++) {
                for (uint32_t x = 0; x < w; x++) {
                    uint32_t color;
                    if (y == 0 && x < 4u) {
                        uint8_t tag = 0;
                        if (x == 0u) tag = (uint8_t)(0xA0u | (frameNumber & 0x0Full));
                        else if (x == 1u) tag = (uint8_t)((frameNumber >> 4) & 0xFFull);
                        else if (x == 2u) tag = (uint8_t)((frameNumber >> 12) & 0xFFull);
                        else tag = 0x5Au;
                        color = 0xFF000000u | ((uint32_t)tag << 16) | ((uint32_t)tag << 8) | tag;
                    } else if (y >= ramp_y0) {
                        uint8_t l = (w > 1u) ? (uint8_t)((x * 255u) / (w - 1u)) : 128u;
                        color = 0xFF000000u | ((uint32_t)l << 16) | ((uint32_t)l << 8) | l;
                    } else {
                        uint32_t bar = (x * 8u) / w;
                        if (bar > 7u) bar = 7u;
                        color = kBarRgba[bar];
                    }
                    px[(size_t)y * stride + x] = color;
                }
            }
        }
        g_cam_api.unlock(ahb, NULL);
    }

    rc = g_cam_api.queue(anw, buf, -1);
    cam_stream_end(slot);
    if (rc != 0) {
        LOG("camera-sink: queueBuffer(stream=%d) failed rc=%d", (int)streamId, rc);
    }
    return rc;
}

JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_cameraSinkDeliverFd(
        JNIEnv* env, jclass klass, jint streamId, jint width, jint height,
        jlong frameNumber, jlong timestampNs, jint patternId, jint fd) {
    (void)env; (void)klass; (void)frameNumber; (void)patternId;
    if (fd < 0) return -EINVAL;
    struct stat st;
    if (fstat((int)fd, &st) != 0 || st.st_size < (off_t)sizeof(raydo_cam_frame_blob_t)) {
        return -EINVAL;
    }
    size_t map_len = (size_t)st.st_size;
    void* mapped = mmap(NULL, map_len, PROT_READ, MAP_SHARED, (int)fd, 0);
    if (mapped == MAP_FAILED) {
        return -errno;
    }
    const raydo_cam_frame_blob_t* hdr = (const raydo_cam_frame_blob_t*)mapped;
    if (hdr->magic != RAYDO_FRAME_BLOB_MAGIC || hdr->version != RAYDO_FRAME_BLOB_VERSION ||
        hdr->width == 0u || hdr->height == 0u) {
        munmap(mapped, map_len);
        return -EINVAL;
    }
    if ((size_t)hdr->rgba_offset + (size_t)hdr->rgba_size > map_len ||
        (size_t)hdr->yuv_offset + (size_t)hdr->yuv_size > map_len ||
        (size_t)hdr->jpeg_offset + (size_t)hdr->jpeg_size > map_len) {
        munmap(mapped, map_len);
        return -EINVAL;
    }

    int req_w = (int)width;
    int req_h = (int)height;
    int slot = -1;
    int lerr = 0;
    ANativeWindow* anw = cam_stream_begin((int)streamId, &req_w, &req_h, &slot, &lerr);
    if (!anw) {
        munmap(mapped, map_len);
        if (lerr == -ENOENT) LOG("camera-sink: deliverFd unknown stream %d", (int)streamId);
        return lerr;
    }
    if (g_cam_api.setTimestamp) {
        (void)g_cam_api.setTimestamp(anw, (int64_t)timestampNs);
    }
    ANativeWindowBuffer* buf = NULL;
    int fence_fd = -1;
    int rc = g_cam_api.dequeue(anw, &buf, &fence_fd);
    if (fence_fd >= 0) close(fence_fd);
    if (rc != 0 || !buf) {
        rc = rc ? cam_dequeue_failed(slot, (int)streamId, "deliverFd ", rc) : -EIO;
        cam_stream_end(slot);
        munmap(mapped, map_len);
        return rc;
    }

    AHardwareBuffer* ahb = g_cam_api.getAHB(buf);
    if (!ahb) {
        if (g_cam_api.cancel) g_cam_api.cancel(anw, buf, -1);
        cam_stream_end(slot);
        munmap(mapped, map_len);
        return -EINVAL;
    }
    raydo_ahb_desc_t desc;
    memset(&desc, 0, sizeof(desc));
    g_cam_api.describe(ahb, &desc);
    uint32_t w = desc.width ? desc.width : (uint32_t)req_w;
    uint32_t h = desc.height ? desc.height : (uint32_t)req_h;
    const uint8_t* blob_bytes = (const uint8_t*)mapped;

    if (desc.format == RAYDO_FMT_YUV_420_888) {
        uint32_t sw = hdr->width;
        uint32_t sh = hdr->height;
        uint32_t scw = (sw + 1u) / 2u;
        uint32_t sch = (sh + 1u) / 2u;
        size_t need_yuv = (size_t)sw * (size_t)sh + 2u * ((size_t)scw * (size_t)sch);
        if (hdr->yuv_size < need_yuv) {
            if (g_cam_api.cancel) g_cam_api.cancel(anw, buf, -1);
            cam_stream_end(slot);
            munmap(mapped, map_len);
            return -EINVAL;
        }
        raydo_ahb_planes_t planes;
        memset(&planes, 0, sizeof(planes));
        rc = g_cam_api.lockPlanes(ahb, RAYDO_AHB_USAGE_CPU_WRITE_OFTEN, -1, NULL, &planes);
        if (rc != 0 || planes.planeCount < 3u) {
            if (rc == 0) g_cam_api.unlock(ahb, NULL);
            if (g_cam_api.cancel) g_cam_api.cancel(anw, buf, -1);
            cam_stream_end(slot);
            munmap(mapped, map_len);
            return rc ? rc : -EINVAL;
        }
        uint32_t cw_dst = (w < sw) ? w : sw;
        uint32_t ch_dst = (h < sh) ? h : sh;
        const uint8_t* src_y = blob_bytes + hdr->yuv_offset;
        const uint8_t* src_u = src_y + (size_t)sw * (size_t)sh;
        const uint8_t* src_v = src_u + (size_t)scw * (size_t)sch;

        uint8_t* y_base = (uint8_t*)planes.planes[0].data;
        uint32_t y_px = planes.planes[0].pixelStride ? planes.planes[0].pixelStride : 1u;
        uint32_t y_row = planes.planes[0].rowStride ? planes.planes[0].rowStride : w;
        for (uint32_t y = 0; y < ch_dst; y++) {
            uint8_t* dst_r = y_base + (size_t)y * y_row;
            const uint8_t* src_r = src_y + (size_t)y * sw;
            if (y_px == 1u) {
                memcpy(dst_r, src_r, cw_dst);
            } else {
                for (uint32_t x = 0; x < cw_dst; x++) {
                    dst_r[(size_t)x * y_px] = src_r[x];
                }
            }
        }

        uint32_t ccw = ((w + 1u) / 2u < scw) ? (w + 1u) / 2u : scw;
        uint32_t cch = ((h + 1u) / 2u < sch) ? (h + 1u) / 2u : sch;
        uint8_t* u_base = (uint8_t*)planes.planes[1].data;
        uint32_t u_px = planes.planes[1].pixelStride ? planes.planes[1].pixelStride : 1u;
        uint32_t u_row = planes.planes[1].rowStride ? planes.planes[1].rowStride : ((w + 1u) / 2u);
        uint8_t* v_base = (uint8_t*)planes.planes[2].data;
        uint32_t v_px = planes.planes[2].pixelStride ? planes.planes[2].pixelStride : 1u;
        uint32_t v_row = planes.planes[2].rowStride ? planes.planes[2].rowStride : ((w + 1u) / 2u);
        for (uint32_t cy = 0; cy < cch; cy++) {
            uint8_t* du = u_base + (size_t)cy * u_row;
            uint8_t* dv = v_base + (size_t)cy * v_row;
            const uint8_t* su = src_u + (size_t)cy * scw;
            const uint8_t* sv = src_v + (size_t)cy * scw;
            if (u_px == 1u && v_px == 1u) {
                memcpy(du, su, ccw);
                memcpy(dv, sv, ccw);
            } else {
                for (uint32_t cx = 0; cx < ccw; cx++) {
                    du[(size_t)cx * u_px] = su[cx];
                    dv[(size_t)cx * v_px] = sv[cx];
                }
            }
        }
        g_cam_api.unlock(ahb, NULL);
    } else if (g_cam_api.lock) {
        void* vaddr = NULL;
        rc = g_cam_api.lock(ahb, RAYDO_AHB_USAGE_CPU_WRITE_OFTEN, -1, NULL, &vaddr);
        if (rc != 0 || !vaddr) {
            if (g_cam_api.cancel) g_cam_api.cancel(anw, buf, -1);
            cam_stream_end(slot);
            munmap(mapped, map_len);
            return rc ? rc : -EIO;
        }
        if (desc.format == RAYDO_FMT_BLOB) {
            uint8_t* dst = (uint8_t*)vaddr;
            size_t cap = (size_t)w * (size_t)(h ? h : 1u);
            if (hdr->jpeg_size == 0u || (size_t)hdr->jpeg_size + 8u > cap) {
                g_cam_api.unlock(ahb, NULL);
                if (g_cam_api.cancel) g_cam_api.cancel(anw, buf, -1);
                cam_stream_end(slot);
                munmap(mapped, map_len);
                LOG("camera-sink: BLOB capacity %zu too small for jpeg %u", cap, hdr->jpeg_size);
                return -ENOSPC;
            }
            memcpy(dst, blob_bytes + hdr->jpeg_offset, hdr->jpeg_size);
            /* camera3_jpeg_blob trailer at end of buffer: { u16 jpeg_blob_id=0x00FF, u16 pad=0, u32 jpeg_size }. */
            uint32_t trailer[2];
            trailer[0] = RAYDO_CAMERA3_JPEG_BLOB_ID;
            trailer[1] = hdr->jpeg_size;
            memcpy(dst + cap - 8u, trailer, 8u);
        } else {
            uint32_t stride = desc.stride ? desc.stride : w;
            uint32_t cw_dst = (w < hdr->width) ? w : hdr->width;
            uint32_t ch_dst = (h < hdr->height) ? h : hdr->height;
            if (hdr->rgba_size >= (size_t)hdr->width * (size_t)hdr->height * 4u) {
                const uint8_t* src_rgba = blob_bytes + hdr->rgba_offset;
                uint8_t* dst = (uint8_t*)vaddr;
                for (uint32_t y = 0; y < ch_dst; y++) {
                    memcpy(dst + (size_t)y * stride * 4u,
                           src_rgba + (size_t)y * hdr->width * 4u,
                           (size_t)cw_dst * 4u);
                }
            }
        }
        g_cam_api.unlock(ahb, NULL);
    }

    rc = g_cam_api.queue(anw, buf, -1);
    cam_stream_end(slot);
    munmap(mapped, map_len);
    if (rc != 0) {
        LOG("camera-sink: deliverFd queueBuffer(stream=%d) failed rc=%d", (int)streamId, rc);
    }
    return rc;
}

JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_cameraSinkRelease(
        JNIEnv* env, jclass klass, jint streamId) {
    (void)env; (void)klass;
    pthread_mutex_lock(&g_cam_lock);
    int released = 0;
    for (int i = 0; i < RAYDO_MAX_CAM_STREAMS; i++) {
        if (g_cam_streams[i].active && (streamId < 0 || g_cam_streams[i].stream_id == streamId)) {
            cam_close_slot_locked(i);
            released++;
        }
    }
    pthread_mutex_unlock(&g_cam_lock);
    LOG("camera-sink: released stream=%d count=%d", (int)streamId, released);
    return released;
}

/// Native half of android.view.TextureViewOverlay (tools/build/framework-overlay).
/// It takes buffers from a SurfaceTexture with the same libnativedisplay functions
/// as hwui's DeferredLayerUpdater and copies them with the CPU. It uses no EGL
/// context and no render thread.
typedef struct ASurfaceTexture ASurfaceTexture;
typedef int (*fn_create_fence)(int use_fence_sync, void** egl_fence, void** display,
                               int* release_fence, void* handle);
typedef int (*fn_fence_wait)(int fence, void* handle);

static struct {
    ASurfaceTexture* (*from_java)(JNIEnv*, jobject);
    void (*release)(ASurfaceTexture*);
    void (*take)(ASurfaceTexture*);
    void (*give_back)(ASurfaceTexture*);
    AHardwareBuffer* (*dequeue)(ASurfaceTexture*, int* slot, int32_t* dataspace, int* hdr_type,
                                void* cta861_3, void* smpte2086, float matrix[16],
                                uint32_t* transform, _Bool* new_content, fn_create_fence,
                                fn_fence_wait, void* handle, raydo_arect_t* crop);
    void (*buffer_release)(AHardwareBuffer*);
    int (*lock_pixels)(JNIEnv*, jobject, void**);
    int (*unlock_pixels)(JNIEnv*, jobject);
    int (*bitmap_info)(JNIEnv*, jobject, void*);
} g_texture_api;

static int texture_no_release_fence(int use_fence_sync, void** egl_fence, void** display,
                                    int* release_fence, void* handle) {
    (void)use_fence_sync;
    (void)display;
    (void)handle;
    *egl_fence = NULL;
    *release_fence = -1;
    return 0;
}

static int texture_fence_wait(int fence, void* handle) {
    (void)handle;
    if (fence >= 0) {
        struct pollfd wait = {.fd = fence, .events = POLLIN};
        poll(&wait, 1, 3000);
    }
    return 0;
}

static ASurfaceTexture* texture_of(JNIEnv* env, jobject texture) {
    return g_texture_api.from_java(env, texture);
}

static void JNICALL texture_attach(JNIEnv* env, jclass klass, jobject texture) {
    (void)klass;
    ASurfaceTexture* st = texture_of(env, texture);
    if (!st) return;
    g_texture_api.take(st);
    g_texture_api.release(st);
}

static void JNICALL texture_detach(JNIEnv* env, jclass klass, jobject texture) {
    (void)klass;
    ASurfaceTexture* st = texture_of(env, texture);
    if (!st) return;
    g_texture_api.give_back(st);
    g_texture_api.release(st);
}

static jlong JNICALL texture_acquire(JNIEnv* env, jclass klass, jobject texture, jintArray info) {
    (void)klass;
    ASurfaceTexture* st = texture_of(env, texture);
    if (!st) return 0;
    int slot = -1;
    int32_t dataspace = 0;
    int hdr_type = 0;
    float hdr_cta861_3[2];
    float hdr_smpte2086[10];
    float matrix[16];
    uint32_t transform = 0;
    _Bool new_content = 0;
    raydo_arect_t crop = {0, 0, 0, 0};
    AHardwareBuffer* buffer = g_texture_api.dequeue(
            st, &slot, &dataspace, &hdr_type, hdr_cta861_3, hdr_smpte2086, matrix, &transform,
            &new_content, texture_no_release_fence, texture_fence_wait, NULL, &crop);
    g_texture_api.release(st);
    if (!buffer) return 0;
    raydo_ahb_desc_t desc;
    g_cam_api.describe(buffer, &desc);
    jint values[7] = {(jint)desc.width, (jint)desc.height, crop.left, crop.top,
                      crop.right,       crop.bottom,       (jint)transform};
    (*env)->SetIntArrayRegion(env, info, 0, 7, values);
    return (jlong)(intptr_t)buffer;
}

static uint8_t texture_channel(int value) {
    return (uint8_t)(value < 0 ? 0 : value > 255 ? 255 : value);
}

/// The BT.601 integer conversion that the Session Controller uses for the YUV
/// buffer of a SurfaceView (surface_client.rs, yuv_to_rgba), so that both views
/// give equal pixels.
static void texture_copy_yuv(const raydo_ahb_planes_t* p, uint32_t w, uint32_t h, uint8_t* out,
                             uint32_t out_stride) {
    for (uint32_t row = 0; row < h; row++) {
        const uint8_t* y = (const uint8_t*)p->planes[0].data + (size_t)row * p->planes[0].rowStride;
        size_t chroma = (size_t)(row / 2);
        const uint8_t* cb = (const uint8_t*)p->planes[1].data + chroma * p->planes[1].rowStride;
        const uint8_t* cr = (const uint8_t*)p->planes[2].data + chroma * p->planes[2].rowStride;
        uint8_t* dst = out + (size_t)row * out_stride;
        for (uint32_t col = 0; col < w; col++, dst += 4) {
            int c = 298 * ((int)y[col * p->planes[0].pixelStride] - 16);
            int d = (int)cb[(col / 2) * p->planes[1].pixelStride] - 128;
            int e = (int)cr[(col / 2) * p->planes[2].pixelStride] - 128;
            dst[0] = texture_channel((c + 409 * e + 128) >> 8);
            dst[1] = texture_channel((c - 100 * d - 208 * e + 128) >> 8);
            dst[2] = texture_channel((c + 516 * d + 128) >> 8);
            dst[3] = 255;
        }
    }
}

static int texture_copy_locked(const raydo_ahb_desc_t* desc, const raydo_ahb_planes_t* p,
                               uint8_t* out, uint32_t out_stride) {
    if (p->planeCount == 3) {
        texture_copy_yuv(p, desc->width, desc->height, out, out_stride);
        return 1;
    }
    int opaque = desc->format == RAYDO_FMT_RGBX_8888;
    if (p->planeCount != 1 || (desc->format != RAYDO_FMT_RGBA_8888 && !opaque)) return 0;
    for (uint32_t row = 0; row < desc->height; row++) {
        uint8_t* dst = out + (size_t)row * out_stride;
        memcpy(dst, (const uint8_t*)p->planes[0].data + (size_t)row * p->planes[0].rowStride,
               (size_t)desc->width * 4);
        for (uint32_t col = 0; opaque && col < desc->width; col++) dst[col * 4 + 3] = 255;
    }
    return 1;
}

static jboolean JNICALL texture_copy(JNIEnv* env, jclass klass, jlong handle, jobject bitmap) {
    (void)klass;
    AHardwareBuffer* buffer = (AHardwareBuffer*)(intptr_t)handle;
    raydo_ahb_desc_t desc;
    g_cam_api.describe(buffer, &desc);
    struct {
        uint32_t width, height, stride;
        int32_t format;
        uint32_t flags;
    } info = {0, 0, 0, 0, 0};
    void* pixels = NULL;
    int copied = 0;
    if (g_texture_api.bitmap_info(env, bitmap, &info) == 0 && info.width == desc.width &&
        info.height == desc.height && g_texture_api.lock_pixels(env, bitmap, &pixels) == 0) {
        raydo_ahb_planes_t planes;
        memset(&planes, 0, sizeof(planes));
        if (g_cam_api.lockPlanes(buffer, RAYDO_AHB_USAGE_CPU_READ_OFTEN, -1, NULL, &planes) == 0) {
            copied = texture_copy_locked(&desc, &planes, pixels, info.stride);
            g_cam_api.unlock(buffer, NULL);
        }
        g_texture_api.unlock_pixels(env, bitmap);
    }
    if (!copied) {
        LOG("texture-view: cannot copy a %ux%u buffer of format 0x%x", desc.width, desc.height,
            desc.format);
    }
    g_texture_api.buffer_release(buffer);
    return copied ? JNI_TRUE : JNI_FALSE;
}

/// Bind the natives of the overlay class. Returns 1 on success, 0 when the sysroot
/// has no TextureView overlay, -1 when a symbol is missing.
JNIEXPORT jint JNICALL Java_dev_acos_art_RenderNat_registerTextureView(JNIEnv* env, jclass klass) {
    (void)klass;
    jclass overlay = (*env)->FindClass(env, "android/view/TextureViewOverlay");
    if (!overlay) {
        (*env)->ExceptionClear(env);
        return 0;
    }
    void* display = dlopen("libnativedisplay.so", RTLD_LAZY | RTLD_LOCAL);
    void* graphics = dlopen("libjnigraphics.so", RTLD_LAZY | RTLD_LOCAL);
    void* window = dlopen("libnativewindow.so", RTLD_LAZY | RTLD_LOCAL);
    if (!display || !graphics || !window || cam_load_api() != 0) return -1;
    g_texture_api.from_java = dlsym(display, "ASurfaceTexture_fromSurfaceTexture");
    g_texture_api.release = dlsym(display, "ASurfaceTexture_release");
    g_texture_api.take =
            dlsym(display, "_ZN7android37ASurfaceTexture_takeConsumerOwnershipEP15ASurfaceTexture");
    g_texture_api.give_back = dlsym(
            display, "_ZN7android40ASurfaceTexture_releaseConsumerOwnershipEP15ASurfaceTexture");
    g_texture_api.dequeue =
            dlsym(display,
                  "_ZN7android29ASurfaceTexture_dequeueBufferEP15ASurfaceTexturePiP19android_"
                  "dataspace_tP16AHdrMetadataTypeP25android_cta861_3_metadataP26android_smpte2086_"
                  "metadataPfPjPbPFibPPvSF_S2_SE_EPFiiSE_ESE_P5ARect");
    g_texture_api.buffer_release = dlsym(window, "AHardwareBuffer_release");
    g_texture_api.lock_pixels = dlsym(graphics, "AndroidBitmap_lockPixels");
    g_texture_api.unlock_pixels = dlsym(graphics, "AndroidBitmap_unlockPixels");
    g_texture_api.bitmap_info = dlsym(graphics, "AndroidBitmap_getInfo");
    if (!g_texture_api.from_java || !g_texture_api.release || !g_texture_api.take ||
        !g_texture_api.give_back || !g_texture_api.dequeue || !g_texture_api.buffer_release ||
        !g_texture_api.lock_pixels || !g_texture_api.unlock_pixels || !g_texture_api.bitmap_info) {
        LOG("texture-view: missing SurfaceTexture/Bitmap symbol(s)");
        return -1;
    }
    const JNINativeMethod methods[] = {
            {"attach", "(Landroid/graphics/SurfaceTexture;)V", (void*)texture_attach},
            {"detach", "(Landroid/graphics/SurfaceTexture;)V", (void*)texture_detach},
            {"acquire", "(Landroid/graphics/SurfaceTexture;[I)J", (void*)texture_acquire},
            {"copy", "(JLandroid/graphics/Bitmap;)Z", (void*)texture_copy},
    };
    return (*env)->RegisterNatives(env, overlay, methods, 4) == JNI_OK ? 1 : -1;
}

/*
 * media.playback codec bridge.
 *
 * The stock media libraries are linked before the app runs, so the functions
 * the bridge replaces need an owner in the preload set. Each stub below owns
 * one of them and jumps, with the arguments untouched, to the bridge or to the
 * stock function:
 *
 *   stub -> raydo_media_target -> bridge staged?  yes: libacos_media.so
 *                                                no:  stock library
 *
 * The Session Controller stages the bridge file only when `media.playback`
 * attaches as real, so the file is also the attached flag. A stub marked
 * `use` first makes one IAudioFlingerService call, which is the call that lets
 * the controller attach the module; without the module nothing is loaded. The
 * call is synchronous on every thread: `AudioSystem` hands a second thread its
 * service before the first thread's registration has been answered.
 */
#define RAYDO_MEDIA_BRIDGE "/data/media-bridge/libacos_media.so"
#define RAYDO_SWCODEC_LIBS "/apex/com.android.media.swcodec/lib64"

extern int __system_property_set(const char* name, const char* value);
void* raydo_empty_codec_list(void** out_sp);

#define RAYDO_CODEC2(rest) "_ZN7android12Codec2Client" rest
#define RAYDO_STR "RKNSt3__112basic_stringIcNS1_11char_traitsIcEENS1_9allocatorIcEEEE"

enum { RAYDO_MEDIA_QUIET = 0, RAYDO_MEDIA_USE = 1 };

#define RAYDO_LOCAL_CODEC_LIST 1
#define AUDIO_UNIQUE_ID_USE_SESSION 1

#define RAYDO_MEDIA_STUBS(X) \
    X(0, RAYDO_MEDIA_USE, "libstagefright.so", "_ZN7android14MediaCodecList11getInstanceEv") \
    X(1, RAYDO_MEDIA_USE, "libstagefright.so", "_ZN7android14MediaCodecList16getLocalInstanceEv") \
    X(2, RAYDO_MEDIA_USE, "libstagefright.so", "_ZN7android21MediaExtractorFactory6CreateERKNS_2spINS_10DataSourceEEEPKc") \
    X(3, RAYDO_MEDIA_USE, "libstagefright.so", "_ZN7android21MediaExtractorFactory17CreateFromServiceERKNS_2spINS_10DataSourceEEEPKc") \
    X(4, RAYDO_MEDIA_USE, "libmedia.so", "_ZN7android19IMediaDeathNotifier21getMediaPlayerServiceEv") \
    X(5, RAYDO_MEDIA_USE, "libmedia.so", "_ZN7android22MediaMetadataRetriever10getServiceEv") \
    X(6, RAYDO_MEDIA_QUIET, "libhidlbase.so", "_ZN7android8hardware7details21getRawServiceInternalERKNSt3__112basic_stringIcNS2_11char_traitsIcEENS2_9allocatorIcEEEESA_bb") \
    X(7, RAYDO_MEDIA_USE, "libcodec2_client.so", RAYDO_CODEC2("15GetServiceNamesEv")) \
    X(8, RAYDO_MEDIA_USE, "libcodec2_client.so", RAYDO_CODEC2("16_CreateFromIndexEm")) \
    X(9, RAYDO_MEDIA_USE, "libcodec2_client.so", RAYDO_CODEC2("17CreateFromServiceEPKcb")) \
    X(10, RAYDO_MEDIA_USE, "libcodec2_client.so", RAYDO_CODEC2("21CreateFromAllServicesEv")) \
    X(11, RAYDO_MEDIA_USE, "libcodec2_client.so", RAYDO_CODEC2("14ForAllServicesE" RAYDO_STR "mNS1_8functionIF11c2_status_tRKNS1_10shared_ptrIS0_EEEEE")) \
    X(12, RAYDO_MEDIA_USE, "libcodec2_client.so", RAYDO_CODEC2("14ListComponentsEv")) \
    X(13, RAYDO_MEDIA_USE, "libcodec2_client.so", RAYDO_CODEC2("21CreateComponentByNameEPKcRKNSt3__110shared_ptrINS0_8ListenerEEEPNS4_INS0_9ComponentEEEPNS4_IS0_EEm")) \
    X(14, RAYDO_MEDIA_USE, "libcodec2_client.so", RAYDO_CODEC2("21CreateInterfaceByNameEPKcPNSt3__110shared_ptrIS0_EEm")) \
    X(15, RAYDO_MEDIA_USE, "libcodec2_client.so", RAYDO_CODEC2("18CreateInputSurfaceEPKc")) \
    X(16, RAYDO_MEDIA_QUIET, "libcodec2_client.so", "_ZNK7android12Codec2Client14getServiceNameEv") \
    X(17, RAYDO_MEDIA_QUIET, "libandroid_runtime.so", "_ZN7android14AndroidRuntime9getJNIEnvEv") \
    X(18, RAYDO_MEDIA_QUIET, "libmediaplayerservice.so", "_ZN7android18MediaPlayerService6Client6notifyEiiiPKNS_6ParcelE")

struct raydo_media_stub {
    const char* symbol;
    const char* library;
    int use;
    void* bridged;
};

#define RAYDO_MEDIA_ROW(id, use, lib, sym) [id] = {sym, lib, use, NULL},
static struct raydo_media_stub g_media_stubs[] = {RAYDO_MEDIA_STUBS(RAYDO_MEDIA_ROW)};

static pthread_mutex_t g_media_lock = PTHREAD_MUTEX_INITIALIZER;
static void* g_media_bridge = NULL;

/* The bridge handle, loaded once after the module attached, or NULL. */
static void* raydo_media_bridge(int use) {
    void* bridge = __atomic_load_n(&g_media_bridge, __ATOMIC_ACQUIRE);
    if (bridge) return bridge;
    if (access(RAYDO_MEDIA_BRIDGE, R_OK) != 0) {
        if (!use) return NULL;
        int (*new_unique_id)(int) = (int (*)(int))dlsym(
            RTLD_DEFAULT, "_ZN7android11AudioSystem16newAudioUniqueIdE21audio_unique_id_use_t");
        if (new_unique_id) new_unique_id(AUDIO_UNIQUE_ID_USE_SESSION);
        if (access(RAYDO_MEDIA_BRIDGE, R_OK) != 0) return NULL;
    }
    pthread_mutex_lock(&g_media_lock);
    bridge = g_media_bridge;
    if (!bridge) {
        void* dl = dlopen("libdl_android.so", RTLD_NOW);
        void (*set_paths)(const char*) =
            dl ? (void (*)(const char*))dlsym(dl, "android_update_LD_LIBRARY_PATH") : NULL;
        if (set_paths) {
            const char* env = getenv("LD_LIBRARY_PATH");
            char paths[1024];
            snprintf(paths, sizeof(paths), "%s%s%s", env ? env : "", env && *env ? ":" : "",
                     RAYDO_SWCODEC_LIBS);
            set_paths(paths);
        }
        __system_property_set("debug.stagefright.c2-poolmask", "917504");
        __system_property_set("media.stagefright.extractremote", "false");
        bridge = dlopen(RAYDO_MEDIA_BRIDGE, RTLD_NOW | RTLD_GLOBAL);
        if (!bridge) LOG("media bridge: %s", dlerror());
        __atomic_store_n(&g_media_bridge, bridge, __ATOMIC_RELEASE);
    }
    pthread_mutex_unlock(&g_media_lock);
    return bridge;
}

/* The function stub `id` jumps to; the stock one is found past this library. */
__attribute__((used, visibility("hidden"))) void* raydo_media_target(int id) {
    struct raydo_media_stub* stub = &g_media_stubs[id];
    void* target = __atomic_load_n(&stub->bridged, __ATOMIC_ACQUIRE);
    if (target) return target;
    void* bridge = raydo_media_bridge(stub->use);
    if (bridge && (target = dlsym(bridge, stub->symbol)) != NULL) {
        __atomic_store_n(&stub->bridged, target, __ATOMIC_RELEASE);
        return target;
    }
    if (id == RAYDO_LOCAL_CODEC_LIST) return (void*)raydo_empty_codec_list;
    void* library = dlopen(stub->library, RTLD_NOW);
    target = library ? dlsym(library, stub->symbol) : NULL;
    if (!target) {
        LOG("media stub: %s has no %s", stub->library, stub->symbol);
        abort();
    }
    return target;
}

#define RAYDO_MEDIA_ASM(id, use, lib, sym) \
    __asm__(".text\n.globl " sym "\n.type " sym ",@function\n" sym ":\n" \
            "push %rdi\npush %rsi\npush %rdx\npush %rcx\npush %r8\npush %r9\nsub $8,%rsp\n" \
            "mov $" #id ",%edi\ncall raydo_media_target\nmov %rax,%r11\n" \
            "add $8,%rsp\npop %r9\npop %r8\npop %rcx\npop %rdx\npop %rsi\npop %rdi\n" \
            "jmp *%r11\n.size " sym ",.-" sym "\n");
RAYDO_MEDIA_STUBS(RAYDO_MEDIA_ASM)

typedef void* (*raydo_op_new_fn)(size_t);
typedef void (*raydo_mcl_ctor_fn)(void*, const void*);
typedef void (*raydo_inc_strong_fn)(const void*, const void*);

static pthread_mutex_t g_mcl_lock = PTHREAD_MUTEX_INITIALIZER;
static void* g_empty_mcl = NULL;

/* `MediaCodecList::getLocalInstance` without the module: a list of 0 codecs. */
void* raydo_empty_codec_list(void** out_sp) {
    raydo_inc_strong_fn inc = (raydo_inc_strong_fn)dlsym(
        RTLD_DEFAULT, "_ZNK7android7RefBase9incStrongEPKv");
    if (!inc) {
        *out_sp = NULL;
        return out_sp;
    }
    pthread_mutex_lock(&g_mcl_lock);
    void* obj = g_empty_mcl;
    if (!obj) {
        raydo_op_new_fn op_new = (raydo_op_new_fn)dlsym(RTLD_DEFAULT, "_Znwm");
        raydo_mcl_ctor_fn ctor = (raydo_mcl_ctor_fn)dlsym(
            RTLD_NEXT,
            "_ZN7android14MediaCodecListC1ENSt3__16vectorIPNS_25MediaCodecListBuilderBaseENS1_9allocatorIS4_EEEE");
        if (op_new && ctor) {
            void* mem = op_new(0x58);
            if (mem) {
                void* empty_vec[3] = {NULL, NULL, NULL};
                ctor(mem, empty_vec);
                *(int32_t*)((char*)mem + 0x20) = 0;
                void* vtable = *(void**)mem;
                int64_t vbase_off = *(const int64_t*)((const char*)vtable - 0x18);
                inc((char*)mem + vbase_off, &g_empty_mcl);
                g_empty_mcl = mem;
                obj = mem;
            }
        }
    }
    *out_sp = obj;
    if (obj) {
        void* vtable = *(void**)obj;
        int64_t vbase_off = *(const int64_t*)((const char*)vtable - 0x18);
        inc((char*)obj + vbase_off, out_sp);
    }
    pthread_mutex_unlock(&g_mcl_lock);
    return out_sp;
}
