#include <jni.h>

JNIEXPORT jstring JNICALL
Java_dev_acos_fixtures_splitlab_MainActivity_nativeBanner(JNIEnv *env, jclass clazz) {
    (void)clazz;
#if defined(__x86_64__)
    return (*env)->NewStringUTF(env, "JNI_OK_X86_64");
#elif defined(__aarch64__)
    return (*env)->NewStringUTF(env, "JNI_OK_ARM64");
#else
    return (*env)->NewStringUTF(env, "JNI_OK_OTHER");
#endif
}
