#define _GNU_SOURCE
#include <jni.h>
#include <dlfcn.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define LOG(...)                         \
    do {                                 \
        dprintf(2, "[guest-free] ");     \
        dprintf(2, __VA_ARGS__);         \
        dprintf(2, "\n");                \
    } while (0)

#include "guest_free_slice.inc"

#define CHECK(cond, ...)                                                   \
    do {                                                                   \
        if (!(cond)) {                                                     \
            dprintf(2, "CHECK FAILED %s:%d: %s: ", __FILE__, __LINE__,     \
                    #cond);                                                \
            dprintf(2, __VA_ARGS__);                                       \
            dprintf(2, "\n");                                              \
            exit(1);                                                       \
        }                                                                  \
    } while (0)

static int g_host_calls;
static uintptr_t g_host_arg;

static void host_free(void* arg) {
    g_host_calls++;
    g_host_arg = (uintptr_t)arg;
}

static int g_add_calls;
static int g_run_calls;
static uint64_t g_expected_arg;
static void* g_expected_fn;

static void fake_add_arg64(void* self, uint64_t value) {
    g_add_calls++;
    int32_t* count = (int32_t*)self;
    *count = *count + 1;
    memcpy((char*)self + 0x18 + (size_t)(*count - 1) * 8, &value, sizeof(value));
}

static void fake_run_void(void* self, uint64_t fn) {
    g_run_calls++;
    CHECK(*(int32_t*)self == 1, "arg count=%d", *(int32_t*)self);
    uint64_t arg = 0;
    memcpy(&arg, (char*)self + 0x18, sizeof(arg));
    CHECK(arg == g_expected_arg, "arg mismatch got=%llu expected=%llu",
          (unsigned long long)arg, (unsigned long long)g_expected_arg);
    CHECK(*(int32_t*)((char*)self + 8) == 0, "fp count not zero");
    CHECK(*(int32_t*)((char*)self + 0x10) == 0, "extra count not zero");
    CHECK((void*)(uintptr_t)fn == g_expected_fn, "guest fn mismatch");
}

static void case_host_pointer_calls_direct(void) {
    CHECK(raydo_pointer_mapping_is_executable((uintptr_t)&host_free) == 1,
          "host code mapping is not executable");
    g_host_calls = 0;
    g_host_arg = 0;
    raydo_apply_free_function(NULL, NULL, (jlong)(intptr_t)&host_free,
                             (jlong)(intptr_t)0x12345678ULL);
    CHECK(g_host_calls == 1, "host free calls=%d", g_host_calls);
    CHECK(g_host_arg == 0x12345678ULL, "host arg=%lx", (unsigned long)g_host_arg);
}

static void case_guest_pointer_routes_through_guest_call(void) {
    void* page = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(page != MAP_FAILED, "mmap failed");
    void* guest_fn = (char*)page + 0x40;
    CHECK(raydo_pointer_mapping_is_executable((uintptr_t)guest_fn) == 0,
          "non-exec mapping classified as executable");
    g_guest_call_add_arg64 = fake_add_arg64;
    g_guest_call_run_void = fake_run_void;
    g_guest_call_resolved = 1;
    g_add_calls = 0;
    g_run_calls = 0;
    g_expected_arg = 0x1122334455667788ULL;
    g_expected_fn = guest_fn;
    raydo_apply_free_function(NULL, NULL, (jlong)(intptr_t)guest_fn,
                             (jlong)(intptr_t)g_expected_arg);
    CHECK(g_add_calls == 1, "add arg calls=%d", g_add_calls);
    CHECK(g_run_calls == 1, "run calls=%d", g_run_calls);
    CHECK(munmap(page, 4096) == 0, "munmap failed");
}

int main(int argc, char** argv) {
    alarm(10);
    if (argc < 2) return 2;
    if (!strcmp(argv[1], "host_pointer_calls_direct")) {
        case_host_pointer_calls_direct();
    } else if (!strcmp(argv[1], "guest_pointer_routes_through_guest_call")) {
        case_guest_pointer_routes_through_guest_call();
    } else {
        return 2;
    }
    printf("PASS %s\n", argv[1]);
    return 0;
}
