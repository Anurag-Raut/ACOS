#include <jni.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

typedef struct Token {
    uint64_t magic;
} Token;

#define TOKEN_MAGIC 0x5153544652454555ULL

static Token g_token = {TOKEN_MAGIC};
static volatile int g_freed;
static volatile int g_bad;

static void fixture_free(void* ptr) {
    if (ptr == NULL) {
        g_bad++;
        return;
    }
    Token* token = (Token*)ptr;
    if (token != &g_token || token->magic != TOKEN_MAGIC) {
        g_bad++;
        return;
    }
    token->magic = 0;
    g_freed++;
}

static int free_function_is_nonexec(void) {
    uintptr_t target = (uintptr_t)&fixture_free;
    FILE* maps = fopen("/proc/self/maps", "r");
    if (maps == NULL) return 0;
    char line[512];
    int nonexec = -1;
    while (fgets(line, sizeof(line), maps) != NULL) {
        unsigned long start = 0;
        unsigned long end = 0;
        char perms[8];
        if (sscanf(line, "%lx-%lx %7s", &start, &end, perms) != 3) continue;
        if (target < (uintptr_t)start || target >= (uintptr_t)end) continue;
        nonexec = strchr(perms, 'x') == NULL ? 1 : 0;
        break;
    }
    fclose(maps);
    return nonexec == 1 ? 1 : 0;
}

JNIEXPORT jlong JNICALL
Java_dev_acos_fixtures_guestfreeprobe_MainActivity_nativeFreeFunction(
        JNIEnv* env, jclass klass) {
    (void)env;
    (void)klass;
    return (jlong)(uintptr_t)&fixture_free;
}

JNIEXPORT jlong JNICALL
Java_dev_acos_fixtures_guestfreeprobe_MainActivity_nativeAllocToken(
        JNIEnv* env, jclass klass) {
    (void)env;
    (void)klass;
    g_token.magic = TOKEN_MAGIC;
    return (jlong)(uintptr_t)&g_token;
}

JNIEXPORT jint JNICALL
Java_dev_acos_fixtures_guestfreeprobe_MainActivity_nativeFreedCount(
        JNIEnv* env, jclass klass) {
    (void)env;
    (void)klass;
    return (jint)g_freed;
}

JNIEXPORT jint JNICALL
Java_dev_acos_fixtures_guestfreeprobe_MainActivity_nativeBadFreeCount(
        JNIEnv* env, jclass klass) {
    (void)env;
    (void)klass;
    return (jint)g_bad;
}

JNIEXPORT jint JNICALL
Java_dev_acos_fixtures_guestfreeprobe_MainActivity_nativeFreeFunctionNonExec(
        JNIEnv* env, jclass klass) {
    (void)env;
    (void)klass;
    return (jint)free_function_is_nonexec();
}
