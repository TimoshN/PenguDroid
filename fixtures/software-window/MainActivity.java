package org.pengudroid.windowprobe;

import android.app.Activity;
import android.app.Dialog;
import android.os.Bundle;
import android.util.Log;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.widget.Button;
import android.widget.FrameLayout;

public final class MainActivity extends Activity implements SurfaceHolder.Callback {
    private static final String TAG = "WindowProbe";
    private Dialog viewer, modal;
    private static native int draw(Surface surface, int frame);

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        FrameLayout root = new FrameLayout(this);
        setContentView(root);
        root.post(() -> {
            viewer = new Dialog(this, android.R.style.Theme_Material_NoActionBar_Fullscreen);
            viewer.getWindow().setType(99);
            SurfaceView video = new SurfaceView(this);
            video.getHolder().addCallback(this);
            viewer.setContentView(video);
            viewer.show();
            viewer.getWindow().setLayout(-1, -1);
            video.postDelayed(this::showModal, 5400);
        });
    }

    private void showModal() {
        modal = new Dialog(this, android.R.style.Theme_Material_NoActionBar_Fullscreen);
        modal.getWindow().setType(2);
        Button button = new Button(this);
        button.setText("Tap to close");
        button.setOnClickListener(v -> {
            Log.i(TAG, "DIALOG PASS");
            modal.dismiss();
        });
        modal.setContentView(button);
        modal.show();
        modal.getWindow().setLayout(-1, -1);
        Log.i(TAG, "dialog shown");
    }

    @Override public void surfaceCreated(SurfaceHolder holder) {
        try {
            System.loadLibrary("windowprobe");
            // Let the viewer submit its transparent SurfaceView hole before
            // sampling. Alternate quadrants through several BufferQueue cycles.
            getWindow().getDecorView().postDelayed(() -> postFrame(holder, 0), 650);
        } catch (Throwable ex) {
            Log.e(TAG, "native test failed", ex);
        }
    }

    private void postFrame(SurfaceHolder holder, int frame) {
        if (!holder.getSurface().isValid()) return;
        int result = draw(holder.getSurface(), frame);
        if (result != 0) {
            Log.e(TAG, "draw failed at " + frame + " rc=" + result);
        } else if (frame == 23) {
            Log.i(TAG, "POST PASS");
        } else {
            getWindow().getDecorView().postDelayed(() -> postFrame(holder, frame + 1), 65);
        }
    }

    @Override public void surfaceChanged(SurfaceHolder h, int f, int w, int height) {}
    @Override public void surfaceDestroyed(SurfaceHolder h) {}
}
