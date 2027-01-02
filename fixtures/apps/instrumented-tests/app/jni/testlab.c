#include <jni.h>

JNIEXPORT jstring JNICALL
Java_dev_acos_fixtures_testlab_Greeter_nativeArch(JNIEnv *env, jobject thiz) {
    (void)thiz;
#ifdef __aarch64__
    return (*env)->NewStringUTF(env, "aarch64");
#else
    return (*env)->NewStringUTF(env, "x86_64");
#endif
}
