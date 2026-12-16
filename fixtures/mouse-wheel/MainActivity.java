// Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
package org.pengudroid.wheelprobe;

import android.app.Activity;
import android.app.Dialog;
import android.content.res.Configuration;
import android.os.Bundle;
import android.util.Log;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.view.ViewGroup;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

/** Exercise Android's own ScrollView, not an emulated drag or custom scrolling. */
public class MainActivity extends Activity {
    private static final String TAG = "WheelProbe";

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout row = new LinearLayout(this);
        row.addView(list("left"), new LinearLayout.LayoutParams(0, -1, 3));
        TextView open = new TextView(this);
        open.setText("Wheel here to open a dialog");
        open.setOnGenericMotionListener((v, event) -> {
            if (event.getActionMasked() != MotionEvent.ACTION_SCROLL) return false;
            Dialog dialog = new Dialog(this);
            dialog.setTitle("Wheel in the dialog");
            dialog.setContentView(list("dialog"));
            dialog.show();
            dialog.getWindow().setLayout(row.getWidth() * 2 / 3, row.getHeight() * 2 / 3);
            Log.i(TAG, "dialog open");
            return true;
        });
        row.addView(open, new LinearLayout.LayoutParams(0, -1, 1));
        setContentView(row);
    }

    @Override public void onConfigurationChanged(Configuration config) {
        super.onConfigurationChanged(config);
        Log.i(TAG, "configuration " + config.screenWidthDp + "x" + config.screenHeightDp
                + " dp, bounds=" + getWindowManager().getCurrentWindowMetrics().getBounds());
    }

    @Override public boolean dispatchTouchEvent(MotionEvent event) {
        if (event.getActionMasked() == MotionEvent.ACTION_DOWN
                || event.getActionMasked() == MotionEvent.ACTION_UP) {
            Log.i(TAG, "click " + event.getActionMasked() + " xy=" + event.getX() + ","
                    + event.getY() + " display=" + getWindowManager().getCurrentWindowMetrics().getBounds());
        }
        return super.dispatchTouchEvent(event);
    }

    private ScrollView list(String name) {
        ScrollView scroll = new ScrollView(this) {
            @Override public boolean onGenericMotionEvent(MotionEvent event) {
                if (event.getActionMasked() != MotionEvent.ACTION_SCROLL)
                    return super.onGenericMotionEvent(event);
                int before = getScrollY();
                boolean handled = super.onGenericMotionEvent(event);
                boolean mouse = event.isFromSource(InputDevice.SOURCE_MOUSE)
                        && event.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE;
                Log.i(TAG, name + " mouse=" + mouse
                        + " xy=" + event.getX() + "," + event.getY()
                        + " h=" + event.getAxisValue(MotionEvent.AXIS_HSCROLL)
                        + " v=" + event.getAxisValue(MotionEvent.AXIS_VSCROLL)
                        + " scrollY=" + before + "->" + getScrollY());
                return handled;
            }
        };
        TextView text = new TextView(this);
        text.setTextSize(24);
        StringBuilder rows = new StringBuilder();
        for (int i = 1; i <= 160; i++) rows.append(name).append(" row ").append(i).append('\n');
        text.setText(rows);
        scroll.addView(text, ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        return scroll;
    }
}
