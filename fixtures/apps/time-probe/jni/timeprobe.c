#include <jni.h>
#include <sys/time.h>
#include <time.h>

JNIEXPORT jlong JNICALL
Java_dev_acos_fixtures_timeprobe_MainActivity_nativeTime(JNIEnv *env, jobject thiz) {
    (void) env;
    (void) thiz;
    return (jlong) time(NULL) * 1000LL;
}

JNIEXPORT jlong JNICALL
Java_dev_acos_fixtures_timeprobe_MainActivity_nativeGettimeofdayMs(JNIEnv *env, jobject thiz) {
    (void) env;
    (void) thiz;
    struct timeval tv;
    if (gettimeofday(&tv, NULL) != 0) {
        return -1;
    }
    return (jlong) tv.tv_sec * 1000LL + (jlong) (tv.tv_usec / 1000);
}

JNIEXPORT jlong JNICALL
Java_dev_acos_fixtures_timeprobe_MainActivity_nativeClockRealtimeMs(JNIEnv *env, jobject thiz) {
    (void) env;
    (void) thiz;
    struct timespec ts;
    if (clock_gettime(CLOCK_REALTIME, &ts) != 0) {
        return -1;
    }
    return (jlong) ts.tv_sec * 1000LL + (jlong) (ts.tv_nsec / 1000000L);
}

JNIEXPORT jlong JNICALL
Java_dev_acos_fixtures_timeprobe_MainActivity_nativeClockMonotonicMs(JNIEnv *env, jobject thiz) {
    (void) env;
    (void) thiz;
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        return -1;
    }
    return (jlong) ts.tv_sec * 1000LL + (jlong) (ts.tv_nsec / 1000000L);
}
