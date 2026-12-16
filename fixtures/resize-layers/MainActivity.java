// Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
package org.pengudroid.resizelayers;

import android.app.Activity;
import android.content.res.Configuration;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.os.Bundle;
import android.util.Log;
import android.view.Gravity;
import android.view.View;
import android.widget.FrameLayout;

/** Fixed-size child layers must not retain the old viewport's pixels. */
public class MainActivity extends Activity {
    private static final String TAG = "ResizeLayers";
    private final class Tile extends View {
        final String label;
        final Paint paint = new Paint();

        Tile(String name, int layer) {
            super(MainActivity.this);
            label = name;
            setLayerType(layer, null);
            paint.setColor(Color.WHITE);
            paint.setTextSize(26);
        }

        @Override protected void onDraw(Canvas canvas) {
            int width = getResources().getDisplayMetrics().widthPixels;
            Log.i(TAG, label + " draw display=" + width + " local=" + getWidth() + "x" + getHeight());
            canvas.drawColor(width > 2100 ? 0xff1155cc : 0xff009944);
            canvas.drawText(label + " : " + width, 12, 100, paint);
        }
    }

    private FrameLayout root;

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        root = new FrameLayout(this);
        root.addView(new Tile("fill", View.LAYER_TYPE_NONE), -1, -1);
        tile("normal", View.LAYER_TYPE_NONE, 10);
        tile("hardware", View.LAYER_TYPE_HARDWARE, 350);
        tile("software", View.LAYER_TYPE_SOFTWARE, 700);
        View marker = new View(this);
        marker.setBackgroundColor(0xffcc1133);
        root.addView(marker, new FrameLayout.LayoutParams(100, -1, Gravity.RIGHT));
        setContentView(root);
    }

    private void tile(String name, int layer, int x) {
        FrameLayout.LayoutParams params = new FrameLayout.LayoutParams(330, 1100);
        params.leftMargin = x;
        root.addView(new Tile(name, layer), params);
    }

    @Override public void onConfigurationChanged(Configuration config) {
        super.onConfigurationChanged(config);
        Log.i(TAG, "configuration " + config.screenWidthDp + "x" + config.screenHeightDp);
        // Redrawing only the parent used to leave a cached child on screen.
        root.postDelayed(root::invalidate, 640);
    }
}
