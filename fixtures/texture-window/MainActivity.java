// SPDX-License-Identifier: Apache-2.0
package org.pengudroid.texturewindow;

import android.app.Activity;
import android.graphics.Bitmap;
import android.graphics.Color;
import android.graphics.SurfaceTexture;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLSurface;
import android.opengl.GLES20;
import android.os.Bundle;
import android.util.Log;
import android.view.Surface;
import android.view.TextureView;
import android.widget.FrameLayout;

/** A synthetic EGL video sink, independent of the camera and network. */
public final class MainActivity extends Activity {
    private static void report(String event) {
        Log.i("TextureProbe", "texture-probe " + event);
    }

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().setDecorFitsSystemWindows(false);
        FrameLayout root = new FrameLayout(this);
        setContentView(root);
        root.post(() -> {
            int w = getResources().getDisplayMetrics().widthPixels;
            int h = getResources().getDisplayMetrics().heightPixels;
            new Sink(root, "full", w, h);
            new Sink(root, "small", 248, 375);
        });
    }

    private static final class Sink implements TextureView.SurfaceTextureListener {
        final TextureView view;
        final int width, height;
        final String label;
        int updates, red, green;
        volatile boolean gone;

        Sink(FrameLayout root, String label, int w, int h) {
            this.label = label;
            width = w;
            height = h;
            view = new TextureView(root.getContext());
            view.setSurfaceTextureListener(this);
            root.addView(view, w, h);
        }

        public void onSurfaceTextureAvailable(SurfaceTexture texture, int w, int h) {
            texture.setDefaultBufferSize(width, height);
            Surface surface = new Surface(texture);
            new Thread(() -> render(surface), "SyntheticSink").start();
        }

        public void onSurfaceTextureUpdated(SurfaceTexture texture) {
            updates++;
            Bitmap b = view.getBitmap(8, 8);
            if (b == null) return;
            int c = b.getPixel(4, 4);
            b.recycle();
            if (Color.red(c) > 200 && Color.green(c) < 40) red++;
            if (Color.green(c) > 200 && Color.red(c) < 40) green++;
        }

        public boolean onSurfaceTextureDestroyed(SurfaceTexture texture) { gone = true; return true; }
        public void onSurfaceTextureSizeChanged(SurfaceTexture texture, int w, int h) {}

        private void render(Surface surface) {
            EGLDisplay d = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
            EGLContext ctx = EGL14.EGL_NO_CONTEXT;
            EGLSurface win = EGL14.EGL_NO_SURFACE;
            int swaps = 0;
            try {
                int[] n = new int[2];
                if (!EGL14.eglInitialize(d, n, 0, n, 1)) return;
                int[] config = {EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
                    EGL14.EGL_SURFACE_TYPE, EGL14.EGL_WINDOW_BIT, EGL14.EGL_NONE};
                EGLConfig[] choices = new EGLConfig[1];
                if (!EGL14.eglChooseConfig(d, config, 0, choices, 0, 1, n, 0) || n[0] == 0) return;
                ctx = EGL14.eglCreateContext(d, choices[0], EGL14.EGL_NO_CONTEXT,
                        new int[]{EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE}, 0);
                win = EGL14.eglCreateWindowSurface(d, choices[0], surface, new int[]{EGL14.EGL_NONE}, 0);
                if (!EGL14.eglMakeCurrent(d, win, win, ctx)) return;
                EGL14.eglQuerySurface(d, win, EGL14.EGL_WIDTH, n, 0);
                EGL14.eglQuerySurface(d, win, EGL14.EGL_HEIGHT, n, 1);
                report(label + " size=" + n[0] + "x" + n[1] + " expected=" + width + "x" + height);
                for (; swaps < 12 && !gone; swaps++) {
                    GLES20.glClearColor(1 - swaps % 2, swaps % 2, 0, 1);
                    GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT);
                    if (!EGL14.eglSwapBuffers(d, win)) break;
                    Thread.sleep(150);
                }
            } catch (InterruptedException stopped) {
                Thread.currentThread().interrupt();
            } finally {
                EGL14.eglMakeCurrent(d, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT);
                if (win != EGL14.EGL_NO_SURFACE) EGL14.eglDestroySurface(d, win);
                if (ctx != EGL14.EGL_NO_CONTEXT) EGL14.eglDestroyContext(d, ctx);
                EGL14.eglReleaseThread();
                EGL14.eglTerminate(d);
                surface.release();
                int count = swaps;
                view.postDelayed(() -> report(label + " swaps=" + count + " updates=" + updates
                        + " red=" + red + " green=" + green), 500);
            }
        }
    }
}
