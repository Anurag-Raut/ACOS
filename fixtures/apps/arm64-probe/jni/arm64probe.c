#include <jni.h>
#include <EGL/egl.h>
#include <GLES2/gl2.h>
#include <SLES/OpenSLES.h>
#include <SLES/OpenSLES_Android.h>
#include <aaudio/AAudio.h>
#include <android/log.h>
#include <camera/NdkCameraManager.h>
#include <camera/NdkCameraMetadata.h>
#include <media/NdkMediaCodec.h>
#include <media/NdkMediaFormat.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <unistd.h>
#include <android/native_window.h>
#include <android/native_window_jni.h>

static int append_text(char *dst, size_t cap, const char *line) {
    size_t len = strlen(dst);
    if (len >= cap - 1) return 0;
    int n = snprintf(dst + len, cap - len, "%s\n", line);
    if (n < 0 || (size_t)n >= cap - len) return 0;
    return 1;
}

static int has_ext_token(const char *exts, const char *token) {
    if (!exts) return 0;
    size_t n = strlen(token);
    const char *p = exts;
    while (*p) {
        while (*p == ' ') p++;
        if (!*p) break;
        const char *s = p;
        while (*p && *p != ' ') p++;
        if ((size_t)(p - s) == n && memcmp(s, token, n) == 0) return 1;
    }
    return 0;
}

static int maps_has(const char *needle) {
    FILE *f = fopen("/proc/self/maps", "r");
    if (!f) return 0;
    char line[512];
    int found = 0;
    while (fgets(line, sizeof(line), f)) {
        if (strstr(line, needle)) {
            found = 1;
            break;
        }
    }
    fclose(f);
    return found;
}

static void probe_gles(char *out, size_t cap, char *line, size_t lcap) {
    EGLDisplay dpy = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    EGLint maj = 0, min = 0;
    EGLBoolean init = eglInitialize(dpy, &maj, &min);
    const EGLint cfg_attr[] = {
        EGL_SURFACE_TYPE, EGL_PBUFFER_BIT,
        EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
        EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8,
        EGL_NONE
    };
    EGLConfig cfg = NULL;
    EGLint ncfg = 0;
    EGLBoolean choose = eglChooseConfig(dpy, cfg_attr, &cfg, 1, &ncfg);
    const EGLint pb_attr[] = {EGL_WIDTH, 16, EGL_HEIGHT, 16, EGL_NONE};
    EGLSurface surf = cfg ? eglCreatePbufferSurface(dpy, cfg, pb_attr) : EGL_NO_SURFACE;
    const EGLint ctx_attr[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    EGLContext ctx = cfg ? eglCreateContext(dpy, cfg, EGL_NO_CONTEXT, ctx_attr) : EGL_NO_CONTEXT;
    EGLBoolean mc = (surf != EGL_NO_SURFACE && ctx != EGL_NO_CONTEXT)
        ? eglMakeCurrent(dpy, surf, surf, ctx) : EGL_FALSE;
    unsigned char px[4] = {0, 0, 0, 0};
    GLenum glerr = GL_NO_ERROR;
    const char *vendor = "";
    const char *renderer = "";
    const char *version = "";
    const char *extensions = "";
    if (mc == EGL_TRUE) {
        glViewport(0, 0, 16, 16);
        glClearColor(1.0f, 0.0f, 0.25f, 1.0f);
        glClear(GL_COLOR_BUFFER_BIT);
        glFinish();
        glReadPixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px);
        glerr = glGetError();
        vendor = (const char *)glGetString(GL_VENDOR);
        renderer = (const char *)glGetString(GL_RENDERER);
        version = (const char *)glGetString(GL_VERSION);
        extensions = (const char *)glGetString(GL_EXTENSIONS);
        if (!vendor) vendor = "";
        if (!renderer) renderer = "";
        if (!version) version = "";
        if (!extensions) extensions = "";
    }
    int ext_multi_draw = has_ext_token(extensions, "GL_ANGLE_multi_draw");
    int ext_base_vertex = has_ext_token(extensions, "GL_ANGLE_base_vertex_base_instance");
    int ext_bind_uniform = has_ext_token(extensions, "GL_CHROMIUM_bind_uniform_location");
    unsigned long proc_hwcap = 0;
    unsigned long proc_hwcap2 = 0;
    {
        FILE *f = fopen("/proc/self/auxv", "rb");
        if (f) {
            unsigned long pair[2];
            while (fread(pair, sizeof(unsigned long), 2, f) == 2) {
                if (pair[0] == 16) proc_hwcap = pair[1];
                if (pair[0] == 26) proc_hwcap2 = pair[1];
                if (pair[0] == 0) break;
            }
            fclose(f);
        }
    }
    snprintf(line, lcap,
        "gles init=%d ver=%d.%d choose=%d cfg=%d surf=%d ctx=%d makecurrent=%d pixel=%u,%u,%u,%u glerr=%u vendor=%s renderer=%s version=%s maps_egl=%d maps_gles=%d hwcap=0x%lx hwcap2=0x%lx proc_hwcap=0x%lx proc_hwcap2=0x%lx ext_multi_draw=%d ext_base_vertex=%d ext_bind_uniform=%d",
        init ? 1 : 0, maj, min, choose ? 1 : 0, ncfg,
        surf != EGL_NO_SURFACE ? 1 : 0, ctx != EGL_NO_CONTEXT ? 1 : 0,
        mc == EGL_TRUE ? 1 : 0, px[0], px[1], px[2], px[3], (unsigned)glerr,
        vendor, renderer, version,
        maps_has("libndk_translation_proxy_libEGL.so"),
        maps_has("libndk_translation_proxy_libGLESv2.so"),
        getauxval(AT_HWCAP), getauxval(AT_HWCAP2),
        proc_hwcap, proc_hwcap2,
        ext_multi_draw, ext_base_vertex, ext_bind_uniform);
    append_text(out, cap, line);
    if (mc == EGL_TRUE) eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    if (ctx != EGL_NO_CONTEXT) eglDestroyContext(dpy, ctx);
    if (surf != EGL_NO_SURFACE) eglDestroySurface(dpy, surf);
    if (init == EGL_TRUE) eglTerminate(dpy);
}

static void probe_aaudio(char *out, size_t cap, char *line, size_t lcap) {
    AAudioStreamBuilder *b = NULL;
    aaudio_result_t rc_build = AAudio_createStreamBuilder(&b);
    aaudio_result_t rc_open = AAUDIO_ERROR_INVALID_STATE;
    aaudio_result_t rc_start = AAUDIO_ERROR_INVALID_STATE;
    aaudio_result_t rc_write = AAUDIO_ERROR_INVALID_STATE;
    aaudio_result_t rc_close = AAUDIO_ERROR_INVALID_STATE;
    int64_t frames = 0;
    int64_t state = -1;
    if (b) {
        AAudioStreamBuilder_setDirection(b, AAUDIO_DIRECTION_OUTPUT);
        AAudioStreamBuilder_setPerformanceMode(b, AAUDIO_PERFORMANCE_MODE_NONE);
        AAudioStreamBuilder_setFormat(b, AAUDIO_FORMAT_PCM_I16);
        AAudioStreamBuilder_setSampleRate(b, 16000);
        AAudioStreamBuilder_setChannelCount(b, 1);
        AAudioStream *s = NULL;
        rc_open = AAudioStreamBuilder_openStream(b, &s);
        if (s) {
            rc_start = AAudioStream_requestStart(s);
            int16_t samples[320];
            memset(samples, 0, sizeof(samples));
            rc_write = AAudioStream_write(s, samples, 160, 200000000LL);
            state = (int64_t)AAudioStream_getState(s);
            rc_close = AAudioStream_close(s);
        }
        AAudioStreamBuilder_delete(b);
    }
    snprintf(line, lcap,
        "aaudio build=%d open=%d start=%d write=%d frames=%lld state=%lld close=%d maps=%d",
        (int)rc_build, (int)rc_open, (int)rc_start, (int)rc_write, (long long)frames,
        (long long)state, (int)rc_close,
        maps_has("libndk_translation_proxy_libaaudio.so"));
    append_text(out, cap, line);
}

static void probe_opensl(char *out, size_t cap, char *line, size_t lcap) {
    SLObjectItf eng_obj = NULL;
    SLresult r_eng = slCreateEngine(&eng_obj, 0, NULL, 0, NULL, NULL);
    SLresult r_real_eng = SL_RESULT_UNKNOWN_ERROR;
    SLresult r_mix = SL_RESULT_UNKNOWN_ERROR;
    SLresult r_player = SL_RESULT_UNKNOWN_ERROR;
    SLresult r_real_player = SL_RESULT_UNKNOWN_ERROR;
    SLresult r_play = SL_RESULT_UNKNOWN_ERROR;
    SLuint32 play_state = 0;
    if (r_eng == SL_RESULT_SUCCESS && eng_obj) {
        r_real_eng = (*eng_obj)->Realize(eng_obj, SL_BOOLEAN_FALSE);
        SLEngineItf eng = NULL;
        if (r_real_eng == SL_RESULT_SUCCESS) {
            (*eng_obj)->GetInterface(eng_obj, SL_IID_ENGINE, &eng);
        }
        SLObjectItf mix = NULL;
        if (eng) {
            r_mix = (*eng)->CreateOutputMix(eng, &mix, 0, NULL, NULL);
            if (r_mix == SL_RESULT_SUCCESS) {
                (*mix)->Realize(mix, SL_BOOLEAN_FALSE);
            }
            SLDataLocator_AndroidSimpleBufferQueue bq_loc = {
                SL_DATALOCATOR_ANDROIDSIMPLEBUFFERQUEUE, 2
            };
            SLDataFormat_PCM pcm = {
                SL_DATAFORMAT_PCM, 1, SL_SAMPLINGRATE_16,
                SL_PCMSAMPLEFORMAT_FIXED_16, SL_PCMSAMPLEFORMAT_FIXED_16,
                SL_SPEAKER_FRONT_CENTER, SL_BYTEORDER_LITTLEENDIAN
            };
            SLDataSource src = {&bq_loc, &pcm};
            SLDataLocator_OutputMix mix_loc = {SL_DATALOCATOR_OUTPUTMIX, mix};
            SLDataSink sink = {&mix_loc, NULL};
            SLInterfaceID ids[] = {SL_IID_BUFFERQUEUE};
            SLboolean req[] = {SL_BOOLEAN_TRUE};
            SLObjectItf player = NULL;
            if (mix) {
                r_player = (*eng)->CreateAudioPlayer(eng, &player, &src, &sink, 1, ids, req);
            }
            if (r_player == SL_RESULT_SUCCESS && player) {
                r_real_player = (*player)->Realize(player, SL_BOOLEAN_FALSE);
                if (r_real_player == SL_RESULT_SUCCESS) {
                    SLAndroidSimpleBufferQueueItf bq = NULL;
                    SLPlayItf play = NULL;
                    (*player)->GetInterface(player, SL_IID_BUFFERQUEUE, &bq);
                    (*player)->GetInterface(player, SL_IID_PLAY, &play);
                    int16_t samples[320];
                    memset(samples, 0, sizeof(samples));
                    if (bq) (*bq)->Enqueue(bq, samples, sizeof(samples));
                    if (play) {
                        r_play = (*play)->SetPlayState(play, SL_PLAYSTATE_PLAYING);
                        usleep(30000);
                        (*play)->GetPlayState(play, &play_state);
                    }
                }
                (*player)->Destroy(player);
            }
            if (mix) (*mix)->Destroy(mix);
        }
        if (eng_obj) (*eng_obj)->Destroy(eng_obj);
    }
    snprintf(line, lcap,
        "opensl engine=%d realize=%d mix=%d player=%d player_realize=%d play=%d state=%u maps=%d",
        (int)r_eng, (int)r_real_eng, (int)r_mix, (int)r_player, (int)r_real_player,
        (int)r_play, (unsigned)play_state,
        maps_has("libndk_translation_proxy_libOpenSLES.so"));
    append_text(out, cap, line);
}

static void probe_camera(char *out, size_t cap, char *line, size_t lcap) {
    ACameraManager *mgr = ACameraManager_create();
    ACameraIdList *ids = NULL;
    camera_status_t rc = ACAMERA_ERROR_UNKNOWN;
    int count = -1;
    char id0[64] = "";
    int tags = -1;
    if (mgr) rc = ACameraManager_getCameraIdList(mgr, &ids);
    if (rc == ACAMERA_OK && ids) {
        count = ids->numCameras;
        if (count > 0) snprintf(id0, sizeof(id0), "%s", ids->cameraIds[0]);
        ACameraMetadata *meta = NULL;
        ACameraMetadata *m2 = NULL;
        camera_status_t rc2 = ACameraManager_getCameraCharacteristics(mgr, count > 0 ? ids->cameraIds[0] : "", &m2);
        if (rc2 == ACAMERA_OK && m2) {
            meta = m2;
            int32_t ntags = 0;
            ACameraMetadata_getAllTags(meta, &ntags, NULL);
            tags = (int)ntags;
            ACameraMetadata_free(meta);
        }
        ACameraManager_deleteCameraIdList(ids);
    }
    if (mgr) ACameraManager_delete(mgr);
    snprintf(line, lcap,
        "camera rc=%d count=%d id0=%s tags=%d maps=%d",
        (int)rc, count, id0, tags,
        maps_has("libndk_translation_proxy_libcamera2ndk.so"));
    append_text(out, cap, line);
}

static void probe_media(char *out, size_t cap, char *line, size_t lcap) {
    AMediaCodec *dec = AMediaCodec_createDecoderByType("audio/mp4a-latm");
    AMediaCodec *enc = AMediaCodec_createEncoderByType("audio/mp4a-latm");
    AMediaFormat *fmt = AMediaFormat_new();
    int fmt_ok = 0;
    if (fmt) {
        AMediaFormat_setString(fmt, AMEDIAFORMAT_KEY_MIME, "audio/mp4a-latm");
        const char *mime = NULL;
        fmt_ok = AMediaFormat_getString(fmt, AMEDIAFORMAT_KEY_MIME, &mime) &&
            mime && strcmp(mime, "audio/mp4a-latm") == 0;
        AMediaFormat_delete(fmt);
    }
    if (dec) AMediaCodec_delete(dec);
    if (enc) AMediaCodec_delete(enc);
    snprintf(line, lcap,
        "media decoder=%d encoder=%d format=%d maps=%d",
        dec ? 1 : 0, enc ? 1 : 0, fmt_ok,
        maps_has("libndk_translation_proxy_libmediandk.so"));
    append_text(out, cap, line);
}

__attribute__((noinline)) static void arm_crash(void) {
    volatile int *p = (volatile int *)0;
    *p = 0x1234;
    __builtin_unreachable();
}

JNIEXPORT jstring JNICALL
Java_dev_acos_fixtures_arm64probe_MainActivity_probeGles3(JNIEnv *env, jobject thiz);

JNIEXPORT jstring JNICALL
Java_dev_acos_fixtures_arm64probe_MainActivity_probeNative(JNIEnv *env, jobject thiz) {
    (void)thiz;
    char out[4096];
    char line[2048];
    memset(out, 0, sizeof(out));
    const char *abi =
#ifdef __aarch64__
        "aarch64";
#else
        "other";
#endif
    snprintf(line, sizeof(line), "abi=%s probe_maps=%d",
        abi, maps_has("libndk_translation_proxy_libc.so"));
    append_text(out, sizeof(out), line);
    probe_gles(out, sizeof(out), line, sizeof(line));
    probe_opensl(out, sizeof(out), line, sizeof(line));
    probe_aaudio(out, sizeof(out), line, sizeof(line));
    probe_camera(out, sizeof(out), line, sizeof(line));
    probe_media(out, sizeof(out), line, sizeof(line));
    jstring g3 = Java_dev_acos_fixtures_arm64probe_MainActivity_probeGles3(env, thiz);
    if (g3) {
        const char *g3s = (*env)->GetStringUTFChars(env, g3, NULL);
        if (g3s) {
            append_text(out, sizeof(out), g3s);
            (*env)->ReleaseStringUTFChars(env, g3, g3s);
        }
        (*env)->DeleteLocalRef(env, g3);
    }
    return (*env)->NewStringUTF(env, out);
}

JNIEXPORT void JNICALL
Java_dev_acos_fixtures_arm64probe_MainActivity_crashNative(JNIEnv *env, jobject thiz) {
    (void)env;
    (void)thiz;
    arm_crash();
}


JNIEXPORT jstring JNICALL
Java_dev_acos_fixtures_arm64probe_MainActivity_probeSurface(JNIEnv *env, jobject thiz, jobject surface) {
    (void)thiz;
    char out[1024];
    ANativeWindow *w = ANativeWindow_fromSurface(env, surface);
    EGLDisplay dpy = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    EGLint maj = 0, min = 0;
    EGLBoolean init = eglInitialize(dpy, &maj, &min);
    const EGLint cfg_attr[] = {
        EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
        EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
        EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8,
        EGL_NONE
    };
    EGLConfig cfg = NULL;
    EGLint ncfg = 0;
    EGLBoolean choose = eglChooseConfig(dpy, cfg_attr, &cfg, 1, &ncfg);
    EGLSurface surf = (cfg && w) ? eglCreateWindowSurface(dpy, cfg, w, NULL) : EGL_NO_SURFACE;
    const EGLint ctx_attr[] = {EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE};
    EGLContext ctx = cfg ? eglCreateContext(dpy, cfg, EGL_NO_CONTEXT, ctx_attr) : EGL_NO_CONTEXT;
    EGLBoolean mc = (surf != EGL_NO_SURFACE && ctx != EGL_NO_CONTEXT)
        ? eglMakeCurrent(dpy, surf, surf, ctx) : EGL_FALSE;
    EGLint err = eglGetError();
    unsigned char px[4] = {0, 0, 0, 0};
    GLenum glerr = GL_NO_ERROR;
    if (mc == EGL_TRUE) {
        glViewport(0, 0, 16, 16);
        glClearColor(0.0f, 1.0f, 0.0f, 1.0f);
        glClear(GL_COLOR_BUFFER_BIT);
        glFinish();
        glReadPixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px);
        glerr = glGetError();
        eglSwapBuffers(dpy, surf);
    }
    snprintf(out, sizeof(out),
        "surface_window=%d w=%d h=%d init=%d choose=%d surf=%d ctx=%d mc=%d egl_err=0x%x pixel=%u,%u,%u,%u glerr=%u",
        w ? 1 : 0, w ? ANativeWindow_getWidth(w) : -1, w ? ANativeWindow_getHeight(w) : -1,
        init ? 1 : 0, choose ? 1 : 0, surf != EGL_NO_SURFACE ? 1 : 0,
        ctx != EGL_NO_CONTEXT ? 1 : 0, mc == EGL_TRUE ? 1 : 0, (unsigned)err,
        px[0], px[1], px[2], px[3], (unsigned)glerr);
    if (mc == EGL_TRUE) eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    if (ctx != EGL_NO_CONTEXT) eglDestroyContext(dpy, ctx);
    if (surf != EGL_NO_SURFACE) eglDestroySurface(dpy, surf);
    if (init == EGL_TRUE) eglTerminate(dpy);
    if (w) ANativeWindow_release(w);
    return (*env)->NewStringUTF(env, out);
}


static GLuint compile_sh(GLenum type, const char *src, char *logbuf, size_t logcap) {
    GLuint sh = glCreateShader(type);
    glShaderSource(sh, 1, &src, NULL);
    glCompileShader(sh);
    GLint ok = 0;
    glGetShaderiv(sh, GL_COMPILE_STATUS, &ok);
    if (!ok) {
        glGetShaderInfoLog(sh, (GLsizei)logcap, NULL, logbuf);
        return 0;
    }
    return sh;
}

JNIEXPORT jstring JNICALL
Java_dev_acos_fixtures_arm64probe_MainActivity_probeGles3(JNIEnv *env, jobject thiz) {
    (void)thiz;
    char out[2048];
    char logbuf[256] = "";
    memset(out, 0, sizeof(out));
    EGLDisplay dpy = eglGetDisplay(EGL_DEFAULT_DISPLAY);
    EGLint maj = 0, min = 0;
    EGLBoolean init = eglInitialize(dpy, &maj, &min);
    EGLBoolean bind = eglBindAPI(EGL_OPENGL_ES_API);
    const EGLint cfg_attr3[] = {
        EGL_SURFACE_TYPE, EGL_PBUFFER_BIT,
        EGL_RENDERABLE_TYPE, 0x0040,
        EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8,
        EGL_NONE
    };
    EGLConfig cfg = NULL;
    EGLint ncfg = 0;
    EGLBoolean choose3 = eglChooseConfig(dpy, cfg_attr3, &cfg, 1, &ncfg);
    if (!choose3 || ncfg == 0) {
        const EGLint cfg_attr2[] = {
            EGL_SURFACE_TYPE, EGL_PBUFFER_BIT,
            EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
            EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8,
            EGL_NONE
        };
        choose3 = eglChooseConfig(dpy, cfg_attr2, &cfg, 1, &ncfg);
    }
    const EGLint pb_attr[] = {EGL_WIDTH, 32, EGL_HEIGHT, 32, EGL_NONE};
    EGLSurface surf = cfg ? eglCreatePbufferSurface(dpy, cfg, pb_attr) : EGL_NO_SURFACE;
    const EGLint ctx_attr[] = {EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE};
    EGLContext ctx = cfg ? eglCreateContext(dpy, cfg, EGL_NO_CONTEXT, ctx_attr) : EGL_NO_CONTEXT;
    EGLBoolean mc = (surf != EGL_NO_SURFACE && ctx != EGL_NO_CONTEXT)
        ? eglMakeCurrent(dpy, surf, surf, ctx) : EGL_FALSE;
    EGLint err = eglGetError();
    unsigned char px[4] = {0, 0, 0, 0};
    GLenum glerr = GL_NO_ERROR;
    const char *ver = "";
    const char *slver = "";
    const char *ren = "";
    int shaders_ok = 0;
    GLuint prog = 0;
    if (mc == EGL_TRUE) {
        ver = (const char *)glGetString(GL_VERSION);
        slver = (const char *)glGetString(GL_SHADING_LANGUAGE_VERSION);
        ren = (const char *)glGetString(GL_RENDERER);
        if (!ver) ver = "";
        if (!slver) slver = "";
        if (!ren) ren = "";
        static const char *vs_src =
            "attribute vec2 p; varying vec2 v;\n"
            "void main() { v = p; gl_Position = vec4(p, 0.0, 1.0); }\n";
        static const char *fs_src =
            "precision mediump float; varying vec2 v;\n"
            "void main() { gl_FragColor = vec4(1.0, 0.5, 0.0, 1.0); }\n";
        GLuint vs = compile_sh(GL_VERTEX_SHADER, vs_src, logbuf, sizeof(logbuf));
        GLuint fs = compile_sh(GL_FRAGMENT_SHADER, fs_src, logbuf, sizeof(logbuf));
        if (vs && fs) {
            prog = glCreateProgram();
            glAttachShader(prog, vs);
            glAttachShader(prog, fs);
            glBindAttribLocation(prog, 0, "p");
            glLinkProgram(prog);
            GLint ok = 0;
            glGetProgramiv(prog, GL_LINK_STATUS, &ok);
            if (ok) {
                shaders_ok = 1;
                glUseProgram(prog);
                static const GLfloat verts[] = {-1.f, -1.f, 3.f, -1.f, -1.f, 3.f};
                glViewport(0, 0, 32, 32);
                glClearColor(0.f, 0.f, 0.f, 1.f);
                glClear(GL_COLOR_BUFFER_BIT);
                glEnableVertexAttribArray(0);
                glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, verts);
                glDrawArrays(GL_TRIANGLES, 0, 3);
                glFinish();
                glReadPixels(16, 16, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px);
                glerr = glGetError();
            } else {
                glGetProgramInfoLog(prog, sizeof(logbuf), NULL, logbuf);
            }
        }
    }
    snprintf(out, sizeof(out),
        "gles3 init=%d bind=%d choose3=%d cfg=%d surf=%d ctx=%d mc=%d egl_err=0x%x shaders=%d pixel=%u,%u,%u,%u glerr=%u ver=%s sl=%s ren=%s log=%s",
        init ? 1 : 0, bind ? 1 : 0, choose3 ? 1 : 0, ncfg,
        surf != EGL_NO_SURFACE ? 1 : 0, ctx != EGL_NO_CONTEXT ? 1 : 0,
        mc == EGL_TRUE ? 1 : 0, (unsigned)err, shaders_ok,
        px[0], px[1], px[2], px[3], (unsigned)glerr, ver, slver, ren, logbuf);
    if (prog) glDeleteProgram(prog);
    if (mc == EGL_TRUE) eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    if (ctx != EGL_NO_CONTEXT) eglDestroyContext(dpy, ctx);
    if (surf != EGL_NO_SURFACE) eglDestroySurface(dpy, surf);
    if (init == EGL_TRUE) eglTerminate(dpy);
    return (*env)->NewStringUTF(env, out);
}

static unsigned long long self_start_ticks(void) {
    FILE *f = fopen("/proc/self/stat", "r");
    if (!f) return 0;
    char buf[1024];
    size_t n = fread(buf, 1, sizeof(buf) - 1, f);
    fclose(f);
    buf[n] = 0;
    char *p = strrchr(buf, ')');
    if (!p || p[1] != ' ') return 0;
    p += 2;
    char *sp = strchr(p, ' ');
    if (!sp) return 0;
    p = sp + 1;
    unsigned long long start = 0;
    for (int field = 4; field <= 22; field++) {
        char *end = NULL;
        unsigned long long v = strtoull(p, &end, 10);
        if (!end || end == p) return 0;
        if (field == 22) start = v;
        p = *end ? end + 1 : end;
    }
    return start;
}

JNIEXPORT jlong JNICALL
Java_dev_acos_fixtures_arm64probe_MainActivity_selfStartTicks(JNIEnv *env, jobject thiz) {
    (void)env;
    (void)thiz;
    return (jlong)self_start_ticks();
}

JNIEXPORT jstring JNICALL
Java_dev_acos_fixtures_arm64probe_IsolatedService_isolatedInfo(JNIEnv *env, jobject thiz) {
    (void)thiz;
    char out[160];
    const char *abi =
#ifdef __aarch64__
        "aarch64";
#else
        "other";
#endif
    snprintf(out, sizeof(out), "pid=%d uid=%u start=%llu abi=%s",
             (int)getpid(), (unsigned)getuid(), self_start_ticks(), abi);
    return (*env)->NewStringUTF(env, out);
}
