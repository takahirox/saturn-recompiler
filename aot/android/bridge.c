// Thin JNI boundary. All analysis, compilation and execution are Rust.
#include <jni.h>
#include <stdint.h>
#include <stdbool.h>
#include <stddef.h>

int orbit_open(int, int, const char *, bool, char *);
void orbit_close(void);
void orbit_cancel(bool);
uint32_t orbit_field(uint32_t, uint32_t, int16_t *);
#include <android/native_window_jni.h>
uint32_t orbit_snapshot(uint8_t *, size_t);
int orbit_present(ANativeWindow *,int,uint32_t,uint32_t,const uint8_t *,uint32_t,int64_t);
bool orbit_parallel_audio(void);
void orbit_detach(void);
uint32_t orbit_draw(const uint8_t *, uint32_t *);
uint32_t orbit_stat(size_t);
uint32_t orbit_stage(void);
#define JNI(name) Java_io_github_takahirox_recompiler_Core_##name
#define ARGS JNIEnv *env, jclass owner
static void *buffer(JNIEnv *env, jobject b, int size) {
    if (!b || (*env)->GetDirectBufferCapacity(env, b) < size) return NULL;
    return (*env)->GetDirectBufferAddress(env, b);
}
JNIEXPORT jstring JNICALL JNI(open)(ARGS, jint fd, jint bios, jstring cache, jboolean inspect) {
    const char *path = (*env)->GetStringUTFChars(env, cache, NULL);
    if (!path) return NULL;
    char error[128] = {0};
    int code = orbit_open(fd, bios, path, inspect, error);
    (*env)->ReleaseStringUTFChars(env, cache, path);
    return code ? (*env)->NewStringUTF(env, error) : NULL;
}
JNIEXPORT void JNICALL JNI(close)(ARGS) { orbit_close(); }
JNIEXPORT void JNICALL JNI(cancel)(ARGS, jboolean stop) { orbit_cancel(stop); }
JNIEXPORT jint JNICALL JNI(stage)(ARGS) { return orbit_stage(); }
JNIEXPORT jint JNICALL JNI(stat)(ARGS, jint n) { return orbit_stat(n); }
JNIEXPORT jint JNICALL JNI(field)(ARGS, jint frame, jint pad, jobject audio) {
    void *p = buffer(env, audio, 2940);
    return p ? orbit_field(frame, pad, p) : -1;
}
JNIEXPORT jint JNICALL JNI(snapshot)(ARGS, jobject video, jint slot) {
    void *p = buffer(env, video, 0x182400);
    return p ? orbit_snapshot(p,slot) : 0;
}
JNIEXPORT jboolean JNICALL JNI(parallelAudio)(ARGS) {return orbit_parallel_audio();}
JNIEXPORT void JNICALL JNI(detach)(ARGS) { orbit_detach(); }
JNIEXPORT jint JNICALL JNI(present)(ARGS, jobject surface, jint generation, jint w, jint h, jobject video, jint dirty, jlong lag) {
    void *p = buffer(env, video, 0x182400);
    if (!p || w<=0 || h<=0) return 0;
    ANativeWindow *window=ANativeWindow_fromSurface(env,surface);
    if (!window) return 0;
    int result=orbit_present(window,generation,w,h,p,dirty,lag);
    ANativeWindow_release(window);
    return result;
}
JNIEXPORT jint JNICALL JNI(draw)(ARGS, jobject video, jobject pixels) {
    void *v = buffer(env, video, 0x182400);
    void *p = buffer(env, pixels, 704*512*4);
    return v && p ? orbit_draw(v,p) : 0;
}
bool orbit_flush(void);
JNIEXPORT jboolean JNICALL JNI(flush)(ARGS) { return orbit_flush(); }
