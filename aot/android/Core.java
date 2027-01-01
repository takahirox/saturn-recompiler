package io.github.takahirox.recompiler;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;

final class Core {
    static { System.loadLibrary("orbit_bridge"); }
    static final int PCM = 735*4, VIDEO = 0x182400, PIXELS = 704*512*4;
    static ByteBuffer buffer(int n) {
        return ByteBuffer.allocateDirect(n).order(ByteOrder.LITTLE_ENDIAN);
    }
    static native String open(int disc, int bios, String cache, boolean inspect);
    static native boolean flush();
    static native void close();
    static native void cancel(boolean stop);
    static native int stage();
    static native int stat(int index);
    static native int field(int frame, int pad, ByteBuffer pcm);
    static native int snapshot(ByteBuffer video,int slot);
    static native int present(android.view.Surface surface,int generation,int width,int height,ByteBuffer video,int dirty,long lag);
    static native boolean parallelAudio();
    static native void detach();
    static native int draw(ByteBuffer video, ByteBuffer pixels);
}
