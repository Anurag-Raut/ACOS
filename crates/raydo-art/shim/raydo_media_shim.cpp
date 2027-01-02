#include <android/log.h>
#include <dlfcn.h>
#include <elf.h>
#include <jni.h>
#include <link.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

#include <functional>
#include <memory>
#include <string>
#include <vector>

enum c2_status_t : int32_t {
    C2_OK = 0,
    C2_NOT_FOUND = 2,
    C2_CANNOT_DO = 95,
};

namespace android {

struct C2Component {
    struct Traits {
        std::string name;
        uint32_t domain;
        uint32_t kind;
        uint32_t rank;
        std::string mediaType;
        std::vector<std::string> aliases;
    };
};

struct Codec2Client {
    struct Listener;
    struct Component;
    struct Interface;
    struct InputSurface;
    struct ComponentTraits {
        std::string name;
        uint32_t domain;
        uint32_t kind;
        uint32_t rank;
        std::string mediaType;
        std::string owner;
        std::vector<std::string> aliases;
    };

    static const std::vector<std::string>& GetServiceNames();
    static std::shared_ptr<Codec2Client> _CreateFromIndex(size_t index);
    static std::shared_ptr<Codec2Client> CreateFromService(const char* name, bool waitForService);
    static std::vector<std::shared_ptr<Codec2Client>> CreateFromAllServices();
    static c2_status_t ForAllServices(
        const std::string& key,
        size_t numberOfRetryLeft,
        std::function<c2_status_t(const std::shared_ptr<Codec2Client>&)> fn);
    static const std::vector<ComponentTraits>& ListComponents();
    static int32_t CreateComponentByName(
        const char* componentName,
        const std::shared_ptr<Listener>& listener,
        std::shared_ptr<Component>* component,
        std::shared_ptr<Codec2Client>* outputClient,
        size_t numberOfRetryLeft);
    static std::shared_ptr<Interface> CreateInterfaceByName(
        const char* interfaceName,
        std::shared_ptr<Codec2Client>* outputClient,
        size_t numberOfRetryLeft);
    static std::shared_ptr<InputSurface> CreateInputSurface(const char* serviceName);
    const std::string& getServiceName() const;
};

namespace hardware {
namespace media {
namespace c2 {
namespace V1_0 {
struct IComponentStore {
    int32_t registerAsService(const std::string& serviceName);
};
}
namespace V1_1 {
struct IComponentStore {
    int32_t registerAsService(const std::string& serviceName);
};
}
namespace V1_2 {
struct IComponentStore {
    int32_t registerAsService(const std::string& serviceName);
};
}
}
}
}

}

namespace {

typedef void (*inc_strong_fn_t)(const void*, const void*);
typedef void (*dec_strong_fn_t)(const void*, const void*);
typedef void (*register_codec_services_fn_t)();
typedef std::shared_ptr<void> (*get_platform_store_fn_t)();
typedef void (*set_preferred_store_fn_t)(std::shared_ptr<void>);
typedef std::vector<std::shared_ptr<const android::C2Component::Traits>> (*c2_list_components_fn_t)(void*);
typedef void (*hidl_store_ctor_fn_t)(void*, const std::shared_ptr<void>&);
typedef void (*hidl_get_cfg_fn_t)(void*, const void*);
typedef void (*codec2_client_ctor_fn_t)(void*, void* const*, void* const*, size_t);
typedef int32_t (*client_create_comp_fn_t)(
    void*,
    const std::string&,
    const std::shared_ptr<android::Codec2Client::Listener>&,
    std::shared_ptr<android::Codec2Client::Component>*);
typedef int32_t (*client_create_iface_fn_t)(
    void*,
    const std::string&,
    std::shared_ptr<android::Codec2Client::Interface>*);
typedef int32_t (*client_create_input_surf_fn_t)(
    void*,
    std::shared_ptr<android::Codec2Client::InputSurface>*);
typedef void* (*sp_ret_fn_t)(void**);
typedef void* (*extractor_create_fn_t)(void**, void* const*, const char*);
typedef void (*load_extractors_fn_t)();
typedef void (*mps_ctor_fn_t)(void*);

pthread_mutex_t g_init_lock = PTHREAD_RECURSIVE_MUTEX_INITIALIZER_NP;
pthread_mutex_t g_traits_lock = PTHREAD_MUTEX_INITIALIZER;
pthread_mutex_t g_extract_lock = PTHREAD_RECURSIVE_MUTEX_INITIALIZER_NP;
pthread_mutex_t g_mps_lock = PTHREAD_RECURSIVE_MUTEX_INITIALIZER_NP;
pthread_mutex_t g_dl_init_lock = PTHREAD_MUTEX_INITIALIZER;
pthread_mutex_t g_stagefright_lock = PTHREAD_RECURSIVE_MUTEX_INITIALIZER_NP;

bool g_codec2_ready = false;
bool g_extractors_loaded = false;
void* g_hidl_store = nullptr;
std::shared_ptr<android::Codec2Client>* g_client_sp = nullptr;
std::vector<android::Codec2Client::ComponentTraits>* g_traits_cache = nullptr;
void* g_mps = nullptr;
void* g_stagefright = nullptr;

inc_strong_fn_t g_inc_strong = nullptr;
dec_strong_fn_t g_dec_strong = nullptr;

bool g_dl_helpers_ready = false;

struct MediaLibAbi {
    const char* name;
    const char* build_id;
};

const MediaLibAbi kSystemAbis[] = {
    {"libcodec2_client.so", "e73680f47016c57340f8d24dc276209f"},
    {"libsfplugin_ccodec.so", "319c37bf945aceae1478959dc0b6d49c"},
    {"libstagefright.so", "6c214aca8dacd25bd90c7c47ffbe7eda"},
};

const MediaLibAbi kApexAbis[] = {
    {"libcodec2_hidl@1.2.so", "1275d38a752c323bb16c52b95743dd74"},
};

bool g_system_abi_ok = false;
bool g_abi_apex_checked = false;
bool g_abi_ok = false;

bool elf_build_id(uintptr_t base, char* out, size_t size) {
    const Elf64_Ehdr* elf = reinterpret_cast<const Elf64_Ehdr*>(base);
    const Elf64_Phdr* segments =
        reinterpret_cast<const Elf64_Phdr*>(base + elf->e_phoff);
    for (int i = 0; i < elf->e_phnum; ++i) {
        if (segments[i].p_type != PT_NOTE) continue;
        uintptr_t at = base + segments[i].p_vaddr;
        uintptr_t end = at + segments[i].p_memsz;
        while (at + sizeof(Elf64_Nhdr) <= end) {
            const Elf64_Nhdr* note = reinterpret_cast<const Elf64_Nhdr*>(at);
            const char* name = reinterpret_cast<const char*>(note + 1);
            const uint8_t* id = reinterpret_cast<const uint8_t*>(name) +
                                ((note->n_namesz + 3) & ~3u);
            if (note->n_type == NT_GNU_BUILD_ID && note->n_namesz == 4 &&
                memcmp(name, "GNU", 4) == 0 && note->n_descsz * 2 < size) {
                for (uint32_t k = 0; k < note->n_descsz; ++k) {
                    sprintf(out + 2 * k, "%02x", id[k]);
                }
                return true;
            }
            at = reinterpret_cast<uintptr_t>(id) +
                 ((note->n_descsz + 3) & ~3u);
        }
    }
    return false;
}

struct BuildIdSearch {
    const char* name;
    char* out;
    size_t size;
    bool found;
};

bool find_loaded_build_id(const char* name, char* out, size_t size) {
    BuildIdSearch search{name, out, size, false};
    dl_iterate_phdr(
        [](struct dl_phdr_info* info, size_t, void* data) -> int {
            BuildIdSearch* s = static_cast<BuildIdSearch*>(data);
            if (!info->dlpi_name) return 0;
            const char* base = strrchr(info->dlpi_name, '/');
            base = base ? base + 1 : info->dlpi_name;
            if (strcmp(base, s->name) != 0) return 0;
            if (elf_build_id(info->dlpi_addr, s->out, s->size)) {
                s->found = true;
                return 1;
            }
            return 0;
        },
        &search);
    return search.found;
}

bool check_abi_list(const MediaLibAbi* list, size_t count) {
    bool ok = true;
    for (size_t i = 0; i < count; ++i) {
        char id[65];
        if (!find_loaded_build_id(list[i].name, id, sizeof(id))) {
            __android_log_print(ANDROID_LOG_ERROR, "RaydoMedia",
                                "unsupported: %s is not loaded", list[i].name);
            ok = false;
        } else if (strcmp(id, list[i].build_id) != 0) {
            __android_log_print(ANDROID_LOG_ERROR, "RaydoMedia",
                                "unsupported: %s build %s (expected %s)",
                                list[i].name, id, list[i].build_id);
            ok = false;
        }
    }
    return ok;
}

inc_strong_fn_t inc_strong_fn() {
    return __atomic_load_n(&g_inc_strong, __ATOMIC_ACQUIRE);
}

dec_strong_fn_t dec_strong_fn() {
    return __atomic_load_n(&g_dec_strong, __ATOMIC_ACQUIRE);
}

void init_dl_helpers() {
    if (__atomic_load_n(&g_dl_helpers_ready, __ATOMIC_ACQUIRE)) return;
    pthread_mutex_lock(&g_dl_init_lock);
    if (!__atomic_load_n(&g_dl_helpers_ready, __ATOMIC_ACQUIRE)) {
        if (!inc_strong_fn()) {
            __atomic_store_n(
                &g_inc_strong,
                reinterpret_cast<inc_strong_fn_t>(
                    dlsym(RTLD_DEFAULT, "_ZNK7android7RefBase9incStrongEPKv")),
                __ATOMIC_RELEASE);
        }
        if (!dec_strong_fn()) {
            __atomic_store_n(
                &g_dec_strong,
                reinterpret_cast<dec_strong_fn_t>(
                    dlsym(RTLD_DEFAULT, "_ZNK7android7RefBase9decStrongEPKv")),
                __ATOMIC_RELEASE);
        }
        if (inc_strong_fn() && dec_strong_fn()) {
            __atomic_store_n(&g_dl_helpers_ready, true, __ATOMIC_RELEASE);
        }
    }
    pthread_mutex_unlock(&g_dl_init_lock);
}

void inc_strong_obj(void* obj, const void* id) {
    inc_strong_fn_t inc = inc_strong_fn();
    if (!obj || !inc) return;
    void* vtable = *reinterpret_cast<void**>(obj);
    int64_t vbase_off = *reinterpret_cast<const int64_t*>(
        reinterpret_cast<const char*>(vtable) - 0x18);
    inc(reinterpret_cast<char*>(obj) + vbase_off, id);
}

void dec_strong_obj(void* obj, const void* id) {
    dec_strong_fn_t dec = dec_strong_fn();
    if (!obj || !dec) return;
    void* vtable = *reinterpret_cast<void**>(obj);
    int64_t vbase_off = *reinterpret_cast<const int64_t*>(
        reinterpret_cast<const char*>(vtable) - 0x18);
    dec(reinterpret_cast<char*>(obj) + vbase_off, id);
}

typedef void (*client_notify_fn_t)(void*, int, int, int, const void*);
typedef void (*set_position_fn_t)(const void*, size_t);

client_notify_fn_t real_client_notify() {
    static client_notify_fn_t fn = reinterpret_cast<client_notify_fn_t>(
        dlsym(RTLD_NEXT, "_ZN7android18MediaPlayerService6Client6notifyEiiiPKNS_6ParcelE"));
    return fn;
}

// Bigger than sizeof(android::Parcel) on API 34, whose header is not in the NDK.
constexpr size_t kParcelStorage = 512;

void* copy_parcel(const void* source, size_t size) {
    typedef void (*construct_fn_t)(void*);
    typedef int (*append_fn_t)(void*, const void*, size_t, size_t);
    static construct_fn_t construct = reinterpret_cast<construct_fn_t>(
        dlsym(RTLD_DEFAULT, "_ZN7android6ParcelC1Ev"));
    static append_fn_t append = reinterpret_cast<append_fn_t>(
        dlsym(RTLD_DEFAULT, "_ZN7android6Parcel10appendFromEPKS0_mm"));
    static set_position_fn_t set_position = reinterpret_cast<set_position_fn_t>(
        dlsym(RTLD_DEFAULT, "_ZNK7android6Parcel15setDataPositionEm"));
    if (!construct || !append || !set_position) return nullptr;
    void* copy = calloc(1, kParcelStorage);
    if (!copy) return nullptr;
    construct(copy);
    append(copy, source, 0, size);
    set_position(copy, 0);
    return copy;
}

void free_parcel(void* parcel) {
    typedef void (*destroy_fn_t)(void*);
    static destroy_fn_t destroy = reinterpret_cast<destroy_fn_t>(
        dlsym(RTLD_DEFAULT, "_ZN7android6ParcelD1Ev"));
    if (!parcel) return;
    if (destroy) destroy(parcel);
    free(parcel);
}

struct PendingClientNotify {
    void* self;
    int msg;
    int ext1;
    int ext2;
    void* parcel;
    PendingClientNotify* next;
};

pthread_mutex_t g_notify_lock = PTHREAD_MUTEX_INITIALIZER;
pthread_cond_t g_notify_cond = PTHREAD_COND_INITIALIZER;
pthread_once_t g_notify_once = PTHREAD_ONCE_INIT;
PendingClientNotify* g_notify_head = nullptr;
PendingClientNotify* g_notify_tail = nullptr;

void* client_notify_worker(void*) {
    for (;;) {
        pthread_mutex_lock(&g_notify_lock);
        while (!g_notify_head) {
            pthread_cond_wait(&g_notify_cond, &g_notify_lock);
        }
        PendingClientNotify* item = g_notify_head;
        g_notify_head = item->next;
        if (!g_notify_head) g_notify_tail = nullptr;
        pthread_mutex_unlock(&g_notify_lock);
        client_notify_fn_t fn = real_client_notify();
        if (fn) fn(item->self, item->msg, item->ext1, item->ext2, item->parcel);
        free_parcel(item->parcel);
        dec_strong_obj(item->self, item);
        delete item;
    }
    return nullptr;
}

void start_client_notify_worker() {
    pthread_t thread;
    if (pthread_create(&thread, nullptr, client_notify_worker, nullptr) == 0) {
        pthread_detach(thread);
    }
}

void queue_client_notify(void* self, int msg, int ext1, int ext2, void* parcel) {
    pthread_once(&g_notify_once, start_client_notify_worker);
    PendingClientNotify* item = new PendingClientNotify();
    item->self = self;
    item->msg = msg;
    item->ext1 = ext1;
    item->ext2 = ext2;
    item->parcel = parcel;
    item->next = nullptr;
    inc_strong_obj(self, item);
    pthread_mutex_lock(&g_notify_lock);
    if (g_notify_tail) {
        g_notify_tail->next = item;
    } else {
        g_notify_head = item;
    }
    g_notify_tail = item;
    pthread_cond_signal(&g_notify_cond);
    pthread_mutex_unlock(&g_notify_lock);
}

void* stagefright_handle() {
    void* handle = __atomic_load_n(&g_stagefright, __ATOMIC_ACQUIRE);
    if (handle) return handle;
    pthread_mutex_lock(&g_stagefright_lock);
    handle = __atomic_load_n(&g_stagefright, __ATOMIC_ACQUIRE);
    if (!handle) {
        handle = dlopen("/system/lib64/libstagefright.so", RTLD_NOW | RTLD_GLOBAL);
        __atomic_store_n(&g_stagefright, handle, __ATOMIC_RELEASE);
    }
    pthread_mutex_unlock(&g_stagefright_lock);
    return handle;
}

struct WeakComponentBase {
    virtual ~WeakComponentBase() {}
};

struct WeakComponent : WeakComponentBase,
                       std::enable_shared_from_this<WeakComponent> {};

struct WeakComponentEntry {
    void* component;
    std::shared_ptr<WeakComponent> keep;
};

pthread_mutex_t g_weak_component_lock = PTHREAD_MUTEX_INITIALIZER;
std::vector<WeakComponentEntry>* g_weak_components = nullptr;

void enable_component_shared_from_this(void* component) {
    if (!component) return;
    pthread_mutex_lock(&g_weak_component_lock);
    if (!g_weak_components) {
        g_weak_components = new std::vector<WeakComponentEntry>();
    }
    for (const auto& entry : *g_weak_components) {
        if (entry.component == component) {
            pthread_mutex_unlock(&g_weak_component_lock);
            return;
        }
    }
    std::shared_ptr<WeakComponent> kept(
        reinterpret_cast<WeakComponent*>(component),
        [](WeakComponent*) {});
    g_weak_components->push_back(WeakComponentEntry{component, kept});
    pthread_mutex_unlock(&g_weak_component_lock);
}

void drop_component_shared_from_this(void* client_component) {
    if (!client_component) return;
    void* server_component =
        *reinterpret_cast<void**>(static_cast<char*>(client_component) + 0x20);
    if (!server_component) return;
    pthread_mutex_lock(&g_weak_component_lock);
    if (g_weak_components) {
        auto& entries = *g_weak_components;
        for (auto it = entries.begin(); it != entries.end(); ++it) {
            if (it->component == server_component) {
                entries.erase(it);
                break;
            }
        }
    }
    pthread_mutex_unlock(&g_weak_component_lock);
}

pthread_mutex_t g_runtime_lock = PTHREAD_MUTEX_INITIALIZER;
void* g_runtime = nullptr;
JavaVM* g_detach_vm = nullptr;
pthread_key_t g_detach_key;
pthread_once_t g_detach_key_once = PTHREAD_ONCE_INIT;

void* android_runtime_handle() {
    void* handle = __atomic_load_n(&g_runtime, __ATOMIC_ACQUIRE);
    if (handle) return handle;
    pthread_mutex_lock(&g_runtime_lock);
    handle = __atomic_load_n(&g_runtime, __ATOMIC_ACQUIRE);
    if (!handle) {
        handle = dlopen("/system/lib64/libandroid_runtime.so", RTLD_NOW | RTLD_GLOBAL);
        if (!handle) handle = dlopen("libandroid_runtime.so", RTLD_NOW | RTLD_GLOBAL);
        __atomic_store_n(&g_runtime, handle, __ATOMIC_RELEASE);
    }
    pthread_mutex_unlock(&g_runtime_lock);
    return handle;
}

void detach_current_thread(void*) {
    JavaVM* vm = __atomic_load_n(&g_detach_vm, __ATOMIC_ACQUIRE);
    if (!vm) return;
    JNIEnv* env = nullptr;
    if (vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6) == JNI_OK) {
        vm->DetachCurrentThread();
    }
}

void create_detach_key() {
    pthread_key_create(&g_detach_key, detach_current_thread);
}

JavaVM* runtime_java_vm(void* runtime) {
    auto get_vm = reinterpret_cast<JavaVM* (*)()>(
        dlsym(runtime, "_ZN7android14AndroidRuntime9getJavaVMEv"));
    if (get_vm) {
        JavaVM* vm = get_vm();
        if (vm) return vm;
    }
    auto get_vms = reinterpret_cast<jint (*)(JavaVM**, jsize, jsize*)>(
        dlsym(runtime, "JNI_GetCreatedJavaVMs"));
    if (!get_vms) return nullptr;
    JavaVM* vm = nullptr;
    jsize count = 0;
    if (get_vms(&vm, 1, &count) != JNI_OK || count < 1) return nullptr;
    return vm;
}

void preload_swcodec_apex() {
    static const char* const kLibs[] = {
        "/apex/com.android.media.swcodec/lib64/libcodec2.so",
        "/apex/com.android.media.swcodec/lib64/libsfplugin_ccodec_utils.so",
        "/apex/com.android.media.swcodec/lib64/libcodec2_vndk.so",
        "/apex/com.android.media.swcodec/lib64/libcodec2_soft_common.so",
        "/apex/com.android.media.swcodec/lib64/libstagefright_bufferqueue_helper_novndk.so",
        "/apex/com.android.media.swcodec/lib64/libstagefright_enc_common.so",
        "/apex/com.android.media.swcodec/lib64/libstagefright_amrnb_common.so",
        "/apex/com.android.media.swcodec/lib64/libstagefright_flacdec.so",
        "/apex/com.android.media.swcodec/lib64/libopus.so",
        "/apex/com.android.media.swcodec/lib64/libvpx.so",
        "/apex/com.android.media.swcodec/lib64/libcodec2_hidl@1.0.so",
        "/apex/com.android.media.swcodec/lib64/libcodec2_hidl@1.1.so",
        "/apex/com.android.media.swcodec/lib64/libcodec2_hidl@1.2.so",
        "/apex/com.android.media.swcodec/lib64/libmedia_codecserviceregistrant.so",
    };
    for (const char* path : kLibs) {
        dlopen(path, RTLD_NOW | RTLD_GLOBAL);
    }
}

void ensure_registered() {
    if (__atomic_load_n(&g_codec2_ready, __ATOMIC_ACQUIRE)) return;
    pthread_mutex_lock(&g_init_lock);
    if (g_codec2_ready) {
        pthread_mutex_unlock(&g_init_lock);
        return;
    }
    preload_swcodec_apex();
    if (!g_abi_apex_checked) {
        g_abi_apex_checked = true;
        g_abi_ok = g_system_abi_ok &&
                   check_abi_list(kApexAbis, sizeof(kApexAbis) / sizeof(kApexAbis[0]));
    }
    if (!g_abi_ok) {
        __android_log_print(ANDROID_LOG_ERROR, "RaydoMedia",
                            "media bridge disabled: unsupported library build");
        __atomic_store_n(&g_codec2_ready, true, __ATOMIC_RELEASE);
        pthread_mutex_unlock(&g_init_lock);
        return;
    }

    auto reg_fn = reinterpret_cast<register_codec_services_fn_t>(
        dlsym(RTLD_DEFAULT, "RegisterCodecServices"));
    if (reg_fn) {
        reg_fn();
    }

    if (!g_hidl_store) {
        auto get_store = reinterpret_cast<get_platform_store_fn_t>(
            dlsym(RTLD_DEFAULT, "_ZN7android31GetCodec2PlatformComponentStoreEv"));
        auto set_pref = reinterpret_cast<set_preferred_store_fn_t>(
            dlsym(RTLD_DEFAULT, "_ZN7android32SetPreferredCodec2ComponentStoreENSt3__110shared_ptrI16C2ComponentStoreEE"));
        auto store_ctor = reinterpret_cast<hidl_store_ctor_fn_t>(
            dlsym(RTLD_DEFAULT, "_ZN7android8hardware5media2c24V1_25utils14ComponentStoreC1ERKNSt3__110shared_ptrI16C2ComponentStoreEE"));
        if (get_store && store_ctor) {
            std::shared_ptr<void> c2_store = get_store();
            if (c2_store) {
                if (set_pref) {
                    set_pref(c2_store);
                }
                void* mem = ::operator new(0x140);
                memset(mem, 0, 0x140);
                store_ctor(mem, c2_store);
                inc_strong_obj(mem, &g_hidl_store);
                g_hidl_store = mem;
            }
        }
    }

    if (g_hidl_store && !g_client_sp) {
        auto get_cfg = reinterpret_cast<hidl_get_cfg_fn_t>(
            dlsym(RTLD_DEFAULT, "_ZN7android8hardware5media2c24V1_25utils14ComponentStore15getConfigurableEv"));
        auto client_ctor = reinterpret_cast<codec2_client_ctor_fn_t>(
            dlsym(RTLD_DEFAULT, "_ZN7android12Codec2ClientC1ERKNS_2spINS_8hardware5media2c24V1_015IComponentStoreEEERKNS1_INS5_13IConfigurableEEEm"));
        if (get_cfg && client_ctor) {
            alignas(16) unsigned char ret_buf[64];
            memset(ret_buf, 0, sizeof(ret_buf));
            get_cfg(ret_buf, g_hidl_store);
            ret_buf[0x20] = 1;
            void* cfg = *reinterpret_cast<void**>(ret_buf + 0x28);
            if (cfg) {
                inc_strong_obj(cfg, &cfg);
            }
            void* client_mem = ::operator new(0x80);
            memset(client_mem, 0, 0x80);
            client_ctor(client_mem, &g_hidl_store, &cfg, 0);
            g_client_sp = new std::shared_ptr<android::Codec2Client>(
                reinterpret_cast<android::Codec2Client*>(client_mem),
                [](android::Codec2Client*) {});
        }
    }

    __atomic_store_n(&g_codec2_ready, true, __ATOMIC_RELEASE);
    pthread_mutex_unlock(&g_init_lock);
}

void ensure_extractors_loaded() {
    pthread_mutex_lock(&g_extract_lock);
    if (!g_extractors_loaded) {
        void* sf = stagefright_handle();
        auto load_fn = reinterpret_cast<load_extractors_fn_t>(
            sf ? dlsym(sf, "_ZN7android21MediaExtractorFactory14LoadExtractorsEv")
               : dlsym(RTLD_DEFAULT, "_ZN7android21MediaExtractorFactory14LoadExtractorsEv"));
        if (load_fn) {
            load_fn();
        }
        g_extractors_loaded = true;
    }
    pthread_mutex_unlock(&g_extract_lock);
}

void* ensure_mps() {
    pthread_mutex_lock(&g_mps_lock);
    if (g_mps) {
        pthread_mutex_unlock(&g_mps_lock);
        return g_mps;
    }
    ensure_registered();
    ensure_extractors_loaded();
    init_dl_helpers();
    dlopen("/system/lib64/libmediaplayerservice.so", RTLD_NOW | RTLD_GLOBAL);
    auto ctor = reinterpret_cast<mps_ctor_fn_t>(
        dlsym(RTLD_DEFAULT, "_ZN7android18MediaPlayerServiceC1Ev"));
    if (ctor) {
        void* mem = ::operator new(0x200);
        memset(mem, 0, 0x200);
        ctor(mem);
        inc_strong_obj(mem, &g_mps);
        g_mps = mem;
    }
    pthread_mutex_unlock(&g_mps_lock);
    return g_mps;
}

}

extern "C" void* raydo_mcl_get_instance(void** out_sp)
    __asm__("_ZN7android14MediaCodecList11getInstanceEv");
extern "C" void* raydo_mcl_get_instance(void** out_sp) {
    ensure_registered();
    void* sf = stagefright_handle();
    auto fn = reinterpret_cast<sp_ret_fn_t>(
        sf ? dlsym(sf, "_ZN7android14MediaCodecList16getLocalInstanceEv")
           : dlsym(RTLD_NEXT, "_ZN7android14MediaCodecList16getLocalInstanceEv"));
    if (fn) {
        return fn(out_sp);
    }
    if (out_sp) *out_sp = nullptr;
    return out_sp;
}

extern "C" void* raydo_mcl_get_local_instance(void** out_sp)
    __asm__("_ZN7android14MediaCodecList16getLocalInstanceEv");
extern "C" void* raydo_mcl_get_local_instance(void** out_sp) {
    ensure_registered();
    void* sf = stagefright_handle();
    auto fn = reinterpret_cast<sp_ret_fn_t>(
        sf ? dlsym(sf, "_ZN7android14MediaCodecList16getLocalInstanceEv")
           : dlsym(RTLD_NEXT, "_ZN7android14MediaCodecList16getLocalInstanceEv"));
    if (fn) {
        return fn(out_sp);
    }
    if (out_sp) *out_sp = nullptr;
    return out_sp;
}

extern "C" void* raydo_extractor_create(void** out_sp, void* const* source, const char* mime)
    __asm__("_ZN7android21MediaExtractorFactory6CreateERKNS_2spINS_10DataSourceEEEPKc");
extern "C" void* raydo_extractor_create(void** out_sp, void* const* source, const char* mime) {
    ensure_extractors_loaded();
    void* sf = stagefright_handle();
    auto fn = reinterpret_cast<extractor_create_fn_t>(
        sf ? dlsym(sf, "_ZN7android21MediaExtractorFactory6CreateERKNS_2spINS_10DataSourceEEEPKc")
           : dlsym(RTLD_NEXT, "_ZN7android21MediaExtractorFactory6CreateERKNS_2spINS_10DataSourceEEEPKc"));
    if (fn) {
        return fn(out_sp, source, mime);
    }
    if (out_sp) *out_sp = nullptr;
    return out_sp;
}

extern "C" void* raydo_extractor_create_from_service(void** out_sp, void* const* source, const char* mime)
    __asm__("_ZN7android21MediaExtractorFactory17CreateFromServiceERKNS_2spINS_10DataSourceEEEPKc");
extern "C" void* raydo_extractor_create_from_service(void** out_sp, void* const* source, const char* mime) {
    ensure_extractors_loaded();
    void* sf = stagefright_handle();
    auto fn = reinterpret_cast<extractor_create_fn_t>(
        sf ? dlsym(sf, "_ZN7android21MediaExtractorFactory17CreateFromServiceERKNS_2spINS_10DataSourceEEEPKc")
           : dlsym(RTLD_NEXT, "_ZN7android21MediaExtractorFactory17CreateFromServiceERKNS_2spINS_10DataSourceEEEPKc"));
    if (fn) {
        return fn(out_sp, source, mime);
    }
    if (out_sp) *out_sp = nullptr;
    return out_sp;
}

extern "C" void* raydo_get_mps(void** out_sp)
    __asm__("_ZN7android19IMediaDeathNotifier21getMediaPlayerServiceEv");
extern "C" void* raydo_get_mps(void** out_sp) {
    void* mps = ensure_mps();
    if (out_sp) {
        *out_sp = mps;
        if (mps) {
            init_dl_helpers();
            inc_strong_obj(mps, out_sp);
        }
    }
    return out_sp;
}

extern "C" void* raydo_mmr_get_service(void** out_sp)
    __asm__("_ZN7android22MediaMetadataRetriever10getServiceEv");
extern "C" void* raydo_mmr_get_service(void** out_sp) {
    void* mps = ensure_mps();
    if (out_sp) {
        *out_sp = mps;
        if (mps) {
            init_dl_helpers();
            inc_strong_obj(mps, out_sp);
        }
    }
    return out_sp;
}

extern "C" void* raydo_hidl_get_raw_service(void** out_sp, const std::string* descriptor,
                                           const std::string* instance, bool, bool)
    __asm__("_ZN7android8hardware7details21getRawServiceInternalERKNSt3__112basic_stringIcNS2_11char_traitsIcEENS2_9allocatorIcEEEESA_bb");
extern "C" void* raydo_hidl_get_raw_service(void** out_sp, const std::string* descriptor,
                                           const std::string* instance, bool, bool) {
    __android_log_print(ANDROID_LOG_WARN, "RaydoMedia", "hidl service %s/%s requested: no hwservicemanager",
                        descriptor ? descriptor->c_str() : "?", instance ? instance->c_str() : "?");
    if (out_sp) *out_sp = nullptr;
    return out_sp;
}

extern "C" int raydo_player_invoke(void* self, const void* request, void* reply)
    __asm__("_ZN7android18MediaPlayerService6Client6invokeERKNS_6ParcelEPS2_");
extern "C" int raydo_player_invoke(void* self, const void* request, void* reply) {
    typedef bool (*enforce_fn_t)(const void*, const char16_t*, size_t, void*);
    typedef int (*invoke_fn_t)(void*, const void*, void*);
    static const char16_t kDescriptor[] = u"android.media.IMediaPlayer";
    auto enforce = reinterpret_cast<enforce_fn_t>(
        dlsym(RTLD_DEFAULT, "_ZNK7android6Parcel16enforceInterfaceEPKDsmPNS_14IPCThreadStateE"));
    auto fn = reinterpret_cast<invoke_fn_t>(
        dlsym(RTLD_NEXT, "_ZN7android18MediaPlayerService6Client6invokeERKNS_6ParcelEPS2_"));
    if (!fn) return -38;
    typedef int (*set_pos_fn_t)(const void*, size_t);
    auto set_pos = reinterpret_cast<set_pos_fn_t>(dlsym(RTLD_DEFAULT, "_ZNK7android6Parcel15setDataPositionEm"));
    if (set_pos) set_pos(request, 0);
    if (enforce && !enforce(request, kDescriptor, sizeof(kDescriptor) / sizeof(char16_t) - 1, nullptr)) {
        return -1;
    }
    return fn(self, request, reply);
}

extern "C" void raydo_player_notify(void* self, int msg, int ext1, int ext2, const void* obj)
    __asm__("_ZN7android18MediaPlayerService6Client6notifyEiiiPKNS_6ParcelE");
extern "C" void raydo_player_notify(void* self, int msg, int ext1, int ext2, const void* obj) {
    typedef size_t (*parcel_data_size_fn_t)(const void*);
    static parcel_data_size_fn_t parcel_data_size = reinterpret_cast<parcel_data_size_fn_t>(
        dlsym(RTLD_DEFAULT, "_ZNK7android6Parcel8dataSizeEv"));
    size_t size = (obj && parcel_data_size) ? parcel_data_size(obj) : 0;
    void* parcel = size > 0 ? copy_parcel(obj, size) : nullptr;
    if (size > 0 && !parcel) {
        client_notify_fn_t fn = real_client_notify();
        if (fn) fn(self, msg, ext1, ext2, obj);
        return;
    }
    init_dl_helpers();
    queue_client_notify(self, msg, ext1, ext2, parcel);
}

namespace android {

int32_t hardware::media::c2::V1_0::IComponentStore::registerAsService(const std::string&) {
    return 0;
}

int32_t hardware::media::c2::V1_1::IComponentStore::registerAsService(const std::string&) {
    return 0;
}

int32_t hardware::media::c2::V1_2::IComponentStore::registerAsService(const std::string&) {
    if (!g_hidl_store) {
        init_dl_helpers();
        inc_strong_obj(this, &g_hidl_store);
        g_hidl_store = this;
    }
    return 0;
}

const std::vector<std::string>& Codec2Client::GetServiceNames() {
    ensure_registered();
    static std::vector<std::string>* names = new std::vector<std::string>{"software"};
    return *names;
}

std::shared_ptr<Codec2Client> Codec2Client::_CreateFromIndex(size_t index) {
    ensure_registered();
    if (index == 0 && g_client_sp) {
        return *g_client_sp;
    }
    return nullptr;
}

std::shared_ptr<Codec2Client> Codec2Client::CreateFromService(const char* name, bool) {
    ensure_registered();
    if (!g_client_sp) return nullptr;
    if (!name || strcmp(name, "software") == 0 || strcmp(name, "default") == 0) {
        return *g_client_sp;
    }
    return nullptr;
}

std::vector<std::shared_ptr<Codec2Client>> Codec2Client::CreateFromAllServices() {
    ensure_registered();
    std::vector<std::shared_ptr<Codec2Client>> out;
    if (g_client_sp && *g_client_sp) {
        out.push_back(*g_client_sp);
    }
    return out;
}

c2_status_t Codec2Client::ForAllServices(
    const std::string&,
    size_t,
    std::function<c2_status_t(const std::shared_ptr<Codec2Client>&)> fn) {
    ensure_registered();
    if (!g_abi_ok) {
        return C2_CANNOT_DO;
    }
    if (!g_client_sp || !*g_client_sp) {
        return C2_NOT_FOUND;
    }
    return fn(*g_client_sp);
}

const std::vector<Codec2Client::ComponentTraits>& Codec2Client::ListComponents() {
    ensure_registered();
    static std::vector<ComponentTraits>* empty_link = new std::vector<ComponentTraits>();
    if (!g_abi_ok) {
        return *empty_link;
    }
    pthread_mutex_lock(&g_traits_lock);
    if (!g_traits_cache) {
        auto* list = new std::vector<ComponentTraits>();
        auto get_store = reinterpret_cast<get_platform_store_fn_t>(
            dlsym(RTLD_DEFAULT, "_ZN7android31GetCodec2PlatformComponentStoreEv"));
        auto list_fn = reinterpret_cast<c2_list_components_fn_t>(
            dlsym(RTLD_DEFAULT, "_ZN7android24C2PlatformComponentStore14listComponentsEv"));
        if (get_store && list_fn) {
            std::shared_ptr<void> store = get_store();
            if (store) {
                auto items = list_fn(store.get());
                list->reserve(items.size());
                for (const auto& t : items) {
                    if (!t) continue;
                    ComponentTraits ct;
                    ct.name = t->name;
                    ct.domain = t->domain;
                    ct.kind = t->kind;
                    ct.rank = t->rank;
                    ct.mediaType = t->mediaType;
                    ct.owner = "software";
                    ct.aliases = t->aliases;
                    list->push_back(std::move(ct));
                }
            }
        }
        g_traits_cache = list;
    }
    pthread_mutex_unlock(&g_traits_lock);
    return *g_traits_cache;
}

int32_t Codec2Client::CreateComponentByName(
    const char* componentName,
    const std::shared_ptr<Listener>& listener,
    std::shared_ptr<Component>* component,
    std::shared_ptr<Codec2Client>* outputClient,
    size_t) {
    ensure_registered();
    if (!g_abi_ok) {
        __android_log_print(ANDROID_LOG_ERROR, "RaydoMedia",
                            "createComponent(%s) refused: unsupported library build",
                            componentName ? componentName : "?");
        return C2_CANNOT_DO;
    }
    if (!g_client_sp || !*g_client_sp || !componentName) return C2_NOT_FOUND;
    auto fn = reinterpret_cast<client_create_comp_fn_t>(
        dlsym(RTLD_DEFAULT, "_ZN7android12Codec2Client15createComponentERKNSt3__112basic_stringIcNS1_11char_traitsIcEENS1_9allocatorIcEEEERKNS1_10shared_ptrINS0_8ListenerEEEPNSA_INS0_9ComponentEEE"));
    if (!fn) return C2_CANNOT_DO;
    if (outputClient) {
        *outputClient = *g_client_sp;
    }
    int32_t res =
        fn(g_client_sp->get(), std::string(componentName), listener, component);
    if (res == C2_OK && component && *component) {
        char* client_component = reinterpret_cast<char*>(component->get());
        void* server_component =
            *reinterpret_cast<void**>(client_component + 0x20);
        enable_component_shared_from_this(server_component);
    }
    return res;
}

std::shared_ptr<Codec2Client::Interface> Codec2Client::CreateInterfaceByName(
    const char* interfaceName,
    std::shared_ptr<Codec2Client>* outputClient,
    size_t) {
    ensure_registered();
    std::shared_ptr<Interface> iface;
    if (!g_client_sp || !*g_client_sp || !interfaceName) return iface;
    auto fn = reinterpret_cast<client_create_iface_fn_t>(
        dlsym(RTLD_DEFAULT, "_ZN7android12Codec2Client15createInterfaceERKNSt3__112basic_stringIcNS1_11char_traitsIcEENS1_9allocatorIcEEEEPNS1_10shared_ptrINS0_9InterfaceEEE"));
    if (!fn) return iface;
    if (outputClient) {
        *outputClient = *g_client_sp;
    }
    fn(g_client_sp->get(), std::string(interfaceName), &iface);
    return iface;
}

static const char kH2bV2Vtable[] =
    "_ZTVN7android8hardware8graphics11bufferqueue4V2_05utils24H2BGraphicBufferProducerE";
static const char kH2bV2ConsumerUsage[] =
    "_ZNK7android8hardware8graphics11bufferqueue4V2_05utils24H2BGraphicBufferProducer16getConsumerUsageEPm";
static const char kLibguiBuildId[] = "d4ca860e89075dece3ed37c3c094027e";

int32_t raydo_h2b_v2_get_consumer_usage(const void*, uint64_t* outUsage) {
    if (outUsage) {
        *outUsage = 0x3ull;
    }
    return 0;
}

struct RelroSearch {
    uintptr_t start;
    uintptr_t end;
};

static int find_libgui_relro(struct dl_phdr_info* info, size_t, void* data) {
    RelroSearch* search = static_cast<RelroSearch*>(data);
    if (!info->dlpi_name) return 0;
    const char* base = strrchr(info->dlpi_name, '/');
    base = base ? base + 1 : info->dlpi_name;
    if (strcmp(base, "libgui.so") != 0) return 0;
    for (int i = 0; i < info->dlpi_phnum; ++i) {
        const Elf64_Phdr& ph = info->dlpi_phdr[i];
        if (ph.p_type == PT_GNU_RELRO) {
            search->start = info->dlpi_addr + ph.p_vaddr;
            search->end = search->start + ph.p_memsz;
            return 1;
        }
    }
    return 0;
}

static void patch_h2b_v2_consumer_usage() {
    static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
    static bool done = false;
    pthread_mutex_lock(&lock);
    if (done) {
        pthread_mutex_unlock(&lock);
        return;
    }
    done = true;
    char build_id[65];
    if (!find_loaded_build_id("libgui.so", build_id, sizeof(build_id)) ||
        strcmp(build_id, kLibguiBuildId) != 0) {
        __android_log_print(ANDROID_LOG_ERROR, "RaydoMedia",
                            "unsupported: libgui.so build %s (expected %s)",
                            find_loaded_build_id("libgui.so", build_id, sizeof(build_id))
                                ? build_id : "not loaded",
                            kLibguiBuildId);
        pthread_mutex_unlock(&lock);
        return;
    }
    void* vtable = dlsym(RTLD_DEFAULT, kH2bV2Vtable);
    void* real = dlsym(RTLD_DEFAULT, kH2bV2ConsumerUsage);
    if (!vtable || !real) {
        pthread_mutex_unlock(&lock);
        return;
    }
    uintptr_t slot = reinterpret_cast<uintptr_t>(vtable) + 0x108;
    if (*reinterpret_cast<uintptr_t*>(slot) != reinterpret_cast<uintptr_t>(real)) {
        pthread_mutex_unlock(&lock);
        return;
    }
    RelroSearch relro{0, 0};
    dl_iterate_phdr(find_libgui_relro, &relro);
    long page_size = sysconf(_SC_PAGESIZE);
    if (page_size <= 0) {
        pthread_mutex_unlock(&lock);
        return;
    }
    uintptr_t page = slot & ~(static_cast<uintptr_t>(page_size) - 1);
    if (mprotect(reinterpret_cast<void*>(page), static_cast<size_t>(page_size),
                 PROT_READ | PROT_WRITE) == 0) {
        *reinterpret_cast<uintptr_t*>(slot) =
            reinterpret_cast<uintptr_t>(&raydo_h2b_v2_get_consumer_usage);
        bool in_relro = slot >= relro.start && slot < relro.end;
        mprotect(reinterpret_cast<void*>(page), static_cast<size_t>(page_size),
                 in_relro ? PROT_READ : (PROT_READ | PROT_WRITE));
    }
    pthread_mutex_unlock(&lock);
}

std::shared_ptr<Codec2Client::InputSurface> Codec2Client::CreateInputSurface(const char*) {
    ensure_registered();
    patch_h2b_v2_consumer_usage();
    std::shared_ptr<InputSurface> surface;
    if (!g_abi_ok || !g_client_sp || !*g_client_sp) return surface;
    auto fn = reinterpret_cast<client_create_input_surf_fn_t>(
        dlsym(RTLD_DEFAULT, "_ZN7android12Codec2Client18createInputSurfaceEPNSt3__110shared_ptrINS0_12InputSurfaceEEE"));
    if (!fn) return surface;
    fn(g_client_sp->get(), &surface);
    return surface;
}

extern "C" JNIEnv* raydo_android_get_jni_env()
    __asm__("_ZN7android14AndroidRuntime9getJNIEnvEv");
extern "C" JNIEnv* raydo_android_get_jni_env() {
    void* runtime = android_runtime_handle();
    if (!runtime) return nullptr;
    auto real = reinterpret_cast<JNIEnv* (*)()>(
        dlsym(runtime, "_ZN7android14AndroidRuntime9getJNIEnvEv"));
    JNIEnv* env = real ? real() : nullptr;
    if (env) return env;
    JavaVM* vm = runtime_java_vm(runtime);
    if (!vm) return nullptr;
    if (vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6) == JNI_OK) return env;
    if (vm->AttachCurrentThread(&env, nullptr) != JNI_OK) return nullptr;
    __atomic_store_n(&g_detach_vm, vm, __ATOMIC_RELEASE);
    pthread_once(&g_detach_key_once, create_detach_key);
    pthread_setspecific(g_detach_key, reinterpret_cast<void*>(1));
    return env;
}

const std::string& Codec2Client::getServiceName() const {
    static std::string* s = new std::string("software");
    return *s;
}

}

static int current_tid() {
    return static_cast<int>(syscall(SYS_gettid));
}

typedef int (*gbs_on_input_emptied_fn_t)(void*, int, int);

struct DeferredEmptied {
    void* self;
    int buffer_id;
    int fence_fd;
};

static pthread_mutex_t g_deferred_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_deferred_cond = PTHREAD_COND_INITIALIZER;
static std::vector<DeferredEmptied>* g_deferred_queue = nullptr;
static bool g_deferred_thread_started = false;
static pthread_once_t g_deferred_once = PTHREAD_ONCE_INIT;
static thread_local int g_in_submit_tid = 0;

static void* deferred_emptied_worker(void* arg) {
    (void)arg;
    gbs_on_input_emptied_fn_t real_fn = reinterpret_cast<gbs_on_input_emptied_fn_t>(
        dlsym(RTLD_NEXT, "_ZN7android19GraphicBufferSource20onInputBufferEmptiedEii"));
    if (!real_fn) {
        return nullptr;
    }
    for (;;) {
        DeferredEmptied item{};
        pthread_mutex_lock(&g_deferred_lock);
        while (g_deferred_queue->empty()) {
            pthread_cond_wait(&g_deferred_cond, &g_deferred_lock);
        }
        item = g_deferred_queue->front();
        g_deferred_queue->erase(g_deferred_queue->begin());
        pthread_mutex_unlock(&g_deferred_lock);
        (void)real_fn(item.self, item.buffer_id, item.fence_fd);
    }
    return nullptr;
}

static void start_deferred_worker() {
    if (!g_deferred_queue) {
        g_deferred_queue = new std::vector<DeferredEmptied>();
    }
    if (!g_deferred_thread_started) {
        g_deferred_thread_started = true;
        pthread_t thread;
        if (pthread_create(&thread, nullptr, deferred_emptied_worker, nullptr) == 0) {
            pthread_detach(thread);
        }
    }
}

extern "C" int raydo_gbs_on_input_emptied(void* self, int buffer_id, int fence_fd)
    __asm__("_ZN7android19GraphicBufferSource20onInputBufferEmptiedEii");
extern "C" int raydo_gbs_on_input_emptied(void* self, int buffer_id, int fence_fd) {
    if (g_in_submit_tid == current_tid()) {
        pthread_once(&g_deferred_once, start_deferred_worker);
        pthread_mutex_lock(&g_deferred_lock);
        g_deferred_queue->push_back(DeferredEmptied{self, buffer_id, fence_fd});
        pthread_mutex_unlock(&g_deferred_lock);
        pthread_cond_signal(&g_deferred_cond);
        return 0;
    }
    static gbs_on_input_emptied_fn_t fn = reinterpret_cast<gbs_on_input_emptied_fn_t>(
        dlsym(RTLD_NEXT, "_ZN7android19GraphicBufferSource20onInputBufferEmptiedEii"));
    return fn ? fn(self, buffer_id, fence_fd) : -999;
}

static pthread_mutex_t g_gbs_binding_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_mutex_t g_create_surface_lock = PTHREAD_MUTEX_INITIALIZER;
static void* g_pending_media_codec = nullptr;

struct GbsBinding {
    void* media_codec;
    void* gbs;
};

static std::vector<GbsBinding>* g_gbs_bindings = nullptr;

static void bind_pending_gbs(void* gbs) {
    void* media_codec =
        __atomic_load_n(&g_pending_media_codec, __ATOMIC_ACQUIRE);
    if (!media_codec || !gbs) return;
    pthread_mutex_lock(&g_gbs_binding_lock);
    if (!g_gbs_bindings) {
        g_gbs_bindings = new std::vector<GbsBinding>();
    }
    bool updated = false;
    for (auto& binding : *g_gbs_bindings) {
        if (binding.media_codec == media_codec) {
            binding.gbs = gbs;
            updated = true;
            break;
        }
    }
    if (!updated) {
        g_gbs_bindings->push_back(GbsBinding{media_codec, gbs});
    }
    pthread_mutex_unlock(&g_gbs_binding_lock);
}

static void unbind_gbs(void* gbs) {
    if (!gbs) return;
    pthread_mutex_lock(&g_gbs_binding_lock);
    if (g_gbs_bindings) {
        auto& bindings = *g_gbs_bindings;
        for (auto it = bindings.begin(); it != bindings.end();) {
            if (it->gbs == gbs) {
                it = bindings.erase(it);
            } else {
                ++it;
            }
        }
    }
    pthread_mutex_unlock(&g_gbs_binding_lock);
}

static void* gbs_for_media_codec(void* media_codec) {
    void* gbs = nullptr;
    pthread_mutex_lock(&g_gbs_binding_lock);
    if (g_gbs_bindings) {
        for (const auto& binding : *g_gbs_bindings) {
            if (binding.media_codec == media_codec) {
                gbs = binding.gbs;
                break;
            }
        }
    }
    pthread_mutex_unlock(&g_gbs_binding_lock);
    return gbs;
}

extern "C" int raydo_gbs_start(void* self)
    __asm__("_ZN7android19GraphicBufferSource5startEv");
extern "C" int raydo_gbs_start(void* self) {
    typedef int (*fn_t)(void*);
    static fn_t fn = reinterpret_cast<fn_t>(
        dlsym(RTLD_NEXT, "_ZN7android19GraphicBufferSource5startEv"));
    bind_pending_gbs(self);
    return fn ? fn(self) : -999;
}

extern "C" int raydo_gbs_on_input_buffer_added(void* self, int buffer_id)
    __asm__("_ZN7android19GraphicBufferSource18onInputBufferAddedEi");
extern "C" int raydo_gbs_on_input_buffer_added(void* self, int buffer_id) {
    typedef int (*fn_t)(void*, int);
    static fn_t fn = reinterpret_cast<fn_t>(
        dlsym(RTLD_NEXT, "_ZN7android19GraphicBufferSource18onInputBufferAddedEi"));
    bind_pending_gbs(self);
    return fn ? fn(self, buffer_id) : -999;
}

extern "C" int raydo_gbs_stop(void* self)
    __asm__("_ZN7android19GraphicBufferSource4stopEv");
extern "C" int raydo_gbs_stop(void* self) {
    typedef int (*fn_t)(void*);
    static fn_t fn = reinterpret_cast<fn_t>(
        dlsym(RTLD_NEXT, "_ZN7android19GraphicBufferSource4stopEv"));
    unbind_gbs(self);
    return fn ? fn(self) : -999;
}

extern "C" int raydo_gbs_release(void* self)
    __asm__("_ZN7android19GraphicBufferSource7releaseEv");
extern "C" int raydo_gbs_release(void* self) {
    typedef int (*fn_t)(void*);
    static fn_t fn = reinterpret_cast<fn_t>(
        dlsym(RTLD_NEXT, "_ZN7android19GraphicBufferSource7releaseEv"));
    unbind_gbs(self);
    return fn ? fn(self) : -999;
}

extern "C" int raydo_gbs_submit_buffer(void* self, const void* item)
    __asm__("_ZN7android19GraphicBufferSource14submitBuffer_lERKNS0_11VideoBufferE");
extern "C" int raydo_gbs_submit_buffer(void* self, const void* item) {
    typedef int (*fn_t)(void*, const void*);
    static fn_t fn = reinterpret_cast<fn_t>(
        dlsym(RTLD_NEXT, "_ZN7android19GraphicBufferSource14submitBuffer_lERKNS0_11VideoBufferE"));
    int saved = g_in_submit_tid;
    g_in_submit_tid = current_tid();
    int r = fn ? fn(self, item) : -999;
    g_in_submit_tid = saved;
    return r;
}

struct C2Work {
    uint64_t opaque[16];
};

static const char kCCodecOnWorkDone[] =
    "_ZN7android19CCodecBufferChannel10onWorkDoneENSt3__110unique_ptrI6C2WorkNS1_14default_deleteIS3_EEEERKNS_2spINS_8AMessageEEEPKN13C2StreamParamI6C2Info19C2SimpleValueStructIA_hELi2057EvE6outputE";
static const char kMediaCodecSetParameters[] =
    "_ZN7android10MediaCodec13setParametersERKNS_2spINS_8AMessageEEE";

struct CCodecHook {
    uintptr_t base;
    uintptr_t real;
};

static CCodecHook g_ccodec_hooks[8];
static int g_ccodec_hook_count;

extern "C" void raydo_ccodec_on_work_done(void* self, std::unique_ptr<C2Work> work, const void* format, const void* initData)
    __asm__("_ZN7android19CCodecBufferChannel10onWorkDoneENSt3__110unique_ptrI6C2WorkNS1_14default_deleteIS3_EEEERKNS_2spINS_8AMessageEEEPKN13C2StreamParamI6C2Info19C2SimpleValueStructIA_hELi2057EvE6outputE");
extern "C" void raydo_ccodec_on_work_done(void* self, std::unique_ptr<C2Work> work, const void* format, const void* initData) {
    if (work && g_abi_ok) {
        uint64_t* words = reinterpret_cast<uint64_t*>(work.get());
        uint64_t ts = words[3];
        uint64_t co = words[5];
        if (co == 0 && ts != 0) {
            words[5] = ts;
        }
    }
    uintptr_t real = 0;
    Dl_info info;
    if (dladdr(__builtin_extract_return_addr(__builtin_return_address(0)), &info)) {
        for (int i = 0; i < g_ccodec_hook_count; ++i) {
            if (g_ccodec_hooks[i].base == reinterpret_cast<uintptr_t>(info.dli_fbase)) {
                real = g_ccodec_hooks[i].real;
                break;
            }
        }
    }
    if (!real) {
        void* raw = dlsym(RTLD_NEXT, kCCodecOnWorkDone);
        real = reinterpret_cast<uintptr_t>(raw);
    }
    if (real) {
        typedef void (*fn_t)(void*, std::unique_ptr<C2Work>, const void*, const void*);
        fn_t fn = reinterpret_cast<fn_t>(real);
        fn(self, std::move(work), format, initData);
    }
}

static uintptr_t g_set_parameters_real;
static uintptr_t g_create_input_surface_real;
static uintptr_t g_component_dtor_real;
static uintptr_t g_set_parameters_symbol;
static uintptr_t g_create_input_surface_symbol;

extern "C" int32_t raydo_media_codec_set_parameters(void* self, const void* params) {
    if (params) {
        void* msg = *reinterpret_cast<void* const*>(params);
        if (msg) {
            typedef bool (*find_int64_fn_t)(const void*, const char*, int64_t*);
            static find_int64_fn_t find_int64 = nullptr;
            if (!find_int64) {
                find_int64 = reinterpret_cast<find_int64_fn_t>(
                    dlsym(RTLD_DEFAULT, "_ZNK7android8AMessage9findInt64EPKcPl"));
            }
            int64_t start_us = -1;
            if (find_int64 && find_int64(msg, "skip-frames-before", &start_us) && start_us >= 0) {
                void* gbs = gbs_for_media_codec(self);
                if (gbs) {
                    typedef int32_t (*set_start_fn_t)(void*, int64_t);
                    static set_start_fn_t set_start = nullptr;
                    if (!set_start) {
                        set_start = reinterpret_cast<set_start_fn_t>(
                            dlsym(RTLD_NEXT, "_ZN7android19GraphicBufferSource14setStartTimeUsEl"));
                    }
                    if (set_start) {
                        (void)set_start(gbs, start_us);
                    }
                }
            }
        }
    }
    uintptr_t real = __atomic_load_n(&g_set_parameters_real, __ATOMIC_ACQUIRE);
    if (real) {
        typedef int32_t (*fn_t)(void*, const void*);
        fn_t fn = reinterpret_cast<fn_t>(real);
        return fn(self, params);
    }
    return -1;
}

extern "C" int32_t raydo_media_codec_create_input_surface(void* self, void* out_producer) {
    uintptr_t real = __atomic_load_n(&g_create_input_surface_real, __ATOMIC_ACQUIRE);
    if (!real) return -1;
    pthread_mutex_lock(&g_create_surface_lock);
    __atomic_store_n(&g_pending_media_codec, self, __ATOMIC_RELEASE);
    typedef int32_t (*fn_t)(void*, void*);
    int32_t res = reinterpret_cast<fn_t>(real)(self, out_producer);
    __atomic_store_n(&g_pending_media_codec, nullptr, __ATOMIC_RELEASE);
    pthread_mutex_unlock(&g_create_surface_lock);
    return res;
}

extern "C" void raydo_client_component_dtor(void* self) {
    drop_component_shared_from_this(self);
    uintptr_t real = __atomic_load_n(&g_component_dtor_real, __ATOMIC_ACQUIRE);
    if (real) {
        typedef void (*fn_t)(void*);
        reinterpret_cast<fn_t>(real)(self);
    }
}

static const char kMediaCodecCreateInputSurface[] =
    "_ZN7android10MediaCodec18createInputSurfaceEPNS_2spINS_22IGraphicBufferProducerEEE";
static const char kComponentDtor[] =
    "_ZN7android12Codec2Client9ComponentD1Ev";

static void patch_got_slot(uintptr_t slot, uintptr_t replacement,
                           uintptr_t relro_start, uintptr_t relro_end) {
    long page_size = sysconf(_SC_PAGESIZE);
    if (page_size <= 0) {
        page_size = 4096;
    }
    uintptr_t page = slot & ~(static_cast<uintptr_t>(page_size) - 1);
    if (mprotect(reinterpret_cast<void*>(page), static_cast<size_t>(page_size),
                 PROT_READ | PROT_WRITE) == 0) {
        *reinterpret_cast<uintptr_t*>(slot) = replacement;
        bool in_relro = slot >= relro_start && slot < relro_end;
        mprotect(reinterpret_cast<void*>(page), static_cast<size_t>(page_size),
                 in_relro ? PROT_READ : (PROT_READ | PROT_WRITE));
    }
}

static int patch_ccodec_module(struct dl_phdr_info* info, size_t, void*) {
    if (!info->dlpi_name) {
        return 0;
    }
    const char* base_name = strrchr(info->dlpi_name, '/');
    base_name = base_name ? base_name + 1 : info->dlpi_name;
    bool is_sfplugin = strcmp(base_name, "libsfplugin_ccodec.so") == 0;
    bool is_client = strcmp(base_name, "libcodec2_client.so") == 0;
    uintptr_t base = info->dlpi_addr;
    const Elf64_Dyn* dyn = nullptr;
    uintptr_t relro_start = 0;
    uintptr_t relro_end = 0;
    for (int i = 0; i < info->dlpi_phnum; ++i) {
        const Elf64_Phdr& ph = info->dlpi_phdr[i];
        if (ph.p_type == PT_DYNAMIC) {
            dyn = reinterpret_cast<const Elf64_Dyn*>(base + ph.p_vaddr);
        } else if (ph.p_type == PT_GNU_RELRO) {
            relro_start = base + ph.p_vaddr;
            relro_end = relro_start + ph.p_memsz;
        }
    }
    if (!dyn) {
        return 0;
    }
    const Elf64_Sym* symtab = nullptr;
    const char* strtab = nullptr;
    const Elf64_Rela* jmprel = nullptr;
    size_t pltrelsz = 0;
    bool pltrel_ok = false;
    for (; dyn->d_tag != DT_NULL; ++dyn) {
        switch (dyn->d_tag) {
            case DT_SYMTAB:
                symtab = reinterpret_cast<const Elf64_Sym*>(base + dyn->d_un.d_ptr);
                break;
            case DT_STRTAB:
                strtab = reinterpret_cast<const char*>(base + dyn->d_un.d_ptr);
                break;
            case DT_JMPREL:
                jmprel = reinterpret_cast<const Elf64_Rela*>(base + dyn->d_un.d_ptr);
                break;
            case DT_PLTRELSZ:
                pltrelsz = dyn->d_un.d_val;
                break;
            case DT_PLTREL:
                pltrel_ok = (dyn->d_un.d_val == DT_RELA);
                break;
            default:
                break;
        }
    }
    if (!symtab || !strtab || !jmprel || pltrelsz == 0 || !pltrel_ok) {
        return 0;
    }
    size_t n = pltrelsz / sizeof(Elf64_Rela);
    for (size_t i = 0; i < n; ++i) {
        const Elf64_Rela& r = jmprel[i];
        if (ELF64_R_TYPE(r.r_info) != R_X86_64_JUMP_SLOT) {
            continue;
        }
        const Elf64_Sym& sym = symtab[ELF64_R_SYM(r.r_info)];
        const char* name = strtab + sym.st_name;
        uintptr_t replacement = 0;
        int kind = 0;
        if (is_sfplugin && strcmp(name, kCCodecOnWorkDone) == 0) {
            replacement = reinterpret_cast<uintptr_t>(&raydo_ccodec_on_work_done);
            kind = 1;
        } else if (strcmp(name, kMediaCodecSetParameters) == 0) {
            replacement = reinterpret_cast<uintptr_t>(&raydo_media_codec_set_parameters);
            kind = 2;
        } else if (strcmp(name, kMediaCodecCreateInputSurface) == 0) {
            replacement = reinterpret_cast<uintptr_t>(&raydo_media_codec_create_input_surface);
            kind = 3;
        } else if (is_client && strcmp(name, kComponentDtor) == 0) {
            replacement = reinterpret_cast<uintptr_t>(&raydo_client_component_dtor);
            kind = 4;
        } else {
            continue;
        }
        uintptr_t real = 0;
        if (sym.st_value != 0) {
            real = base + sym.st_value;
        } else if (strcmp(name, kMediaCodecSetParameters) == 0) {
            real = __atomic_load_n(&g_set_parameters_symbol, __ATOMIC_ACQUIRE);
        } else if (strcmp(name, kMediaCodecCreateInputSurface) == 0) {
            real = __atomic_load_n(&g_create_input_surface_symbol, __ATOMIC_ACQUIRE);
        }
        if (!real) {
            continue;
        }
        uintptr_t slot = base + r.r_offset;
        if (kind == 1) {
            if (g_ccodec_hook_count < 8) {
                g_ccodec_hooks[g_ccodec_hook_count].base = base;
                g_ccodec_hooks[g_ccodec_hook_count].real = real;
                ++g_ccodec_hook_count;
            }
        } else if (kind == 2) {
            __atomic_store_n(&g_set_parameters_real, real, __ATOMIC_RELEASE);
        } else if (kind == 3) {
            __atomic_store_n(&g_create_input_surface_real, real, __ATOMIC_RELEASE);
        } else {
            __atomic_store_n(&g_component_dtor_real, real, __ATOMIC_RELEASE);
        }
        patch_got_slot(slot, replacement, relro_start, relro_end);
    }
    return 0;
}

static void patch_loaded_media_modules() {
    __atomic_store_n(
        &g_set_parameters_symbol,
        reinterpret_cast<uintptr_t>(dlsym(RTLD_DEFAULT, kMediaCodecSetParameters)),
        __ATOMIC_RELEASE);
    __atomic_store_n(
        &g_create_input_surface_symbol,
        reinterpret_cast<uintptr_t>(dlsym(RTLD_DEFAULT, kMediaCodecCreateInputSurface)),
        __ATOMIC_RELEASE);
    dl_iterate_phdr(patch_ccodec_module, nullptr);
}

__attribute__((constructor)) static void raydo_media_shim_ctor() {
    g_system_abi_ok =
        check_abi_list(kSystemAbis, sizeof(kSystemAbis) / sizeof(kSystemAbis[0]));
    if (g_system_abi_ok) {
        patch_loaded_media_modules();
    }
}
