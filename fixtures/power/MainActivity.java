package org.pengudroid.powerprobe;

import android.app.Activity;
import android.app.Dialog;
import android.os.Bundle;
import android.os.PowerManager;
import android.util.Log;
import android.view.Gravity;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;

public final class MainActivity extends Activity {
    private static final String TAG = "PowerProbe";
    private PowerManager.WakeLock first;
    private PowerManager.WakeLock second;
    private PowerManager.WakeLock timed;
    private boolean windowFlag;
    private boolean viewFlag;
    private TextView status;

    @Override public void onCreate(Bundle state) {
        setTheme(android.R.style.Theme_Light_NoTitleBar);
        super.onCreate(state);
        PowerManager manager = (PowerManager) getSystemService(POWER_SERVICE);
        first = manager.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "probe:first");
        second = manager.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "probe:second");
        timed = manager.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "probe:timed");
        LinearLayout layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        layout.setGravity(Gravity.CENTER);
        status = new TextView(this);
        status.setGravity(Gravity.CENTER);
        layout.addView(status);
        add(layout, "Acquire first (ref-counted)", () -> first.acquire());
        add(layout, "Release first", () -> { if (first.isHeld()) first.release(); });
        add(layout, "Toggle second", () -> { if (second.isHeld()) second.release(); else second.acquire(); });
        add(layout, "Timed acquire (5 seconds)", () -> timed.acquire(5000));
        add(layout, "Toggle window flag", () -> {
            windowFlag = !windowFlag;
            if (windowFlag) getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            else getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        });
        add(layout, "Toggle keepScreenOn on View", () -> status.setKeepScreenOn(viewFlag = !viewFlag));
        add(layout, "Show keep-screen-on dialog", this::showDialog);
        setContentView(layout);
        report("ready");
    }

    private void add(LinearLayout layout, String label, Runnable action) {
        Button button = new Button(this);
        button.setText(label);
        button.setOnClickListener(v -> {
            action.run();
            report(label);
            if (timed.isHeld()) status.postDelayed(() -> report("timeout check"), 5300);
        });
        layout.addView(button, new LinearLayout.LayoutParams(-1, -2));
    }

    private void showDialog() {
        Dialog dialog = new Dialog(this);
        Button close = new Button(this);
        close.setText("Dismiss dialog");
        close.setOnClickListener(v -> dialog.dismiss());
        dialog.setContentView(close);
        dialog.getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        dialog.show();
    }

    private void report(String event) {
        String state = "First: " + first.isHeld() + "  Second: " + second.isHeld() + "  Timed: " + timed.isHeld()
                + "  Window: " + windowFlag + "  View: " + viewFlag;
        status.setText(state);
        Log.i(TAG, event + " | " + state);
    }
}
