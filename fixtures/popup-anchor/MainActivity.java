package org.pengudroid.popupanchor;

import android.app.Activity;
import android.graphics.Color;
import android.graphics.PixelFormat;
import android.graphics.drawable.ColorDrawable;
import android.os.Bundle;
import android.util.Log;
import android.view.Gravity;
import android.view.View;
import android.view.WindowManager;
import android.widget.FrameLayout;
import android.widget.PopupWindow;

/** An anchored popup launches a separate full-screen panel, like a reaction picker. */
public final class MainActivity extends Activity {
    private static final String TAG = "PopupAnchorProbe";

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        FrameLayout activity = new FrameLayout(this);
        setContentView(activity);

        FrameLayout menu = new FrameLayout(this);
        menu.setBackgroundColor(Color.BLUE);
        View arrow = new View(this);
        arrow.setBackgroundColor(Color.YELLOW);
        FrameLayout.LayoutParams arrowParams = new FrameLayout.LayoutParams(dp(42), dp(36));
        arrowParams.leftMargin = dp(20);
        arrowParams.topMargin = dp(14);
        menu.addView(arrow, arrowParams);

        int width = dp(160), height = dp(72);
        int x = dp(28), y = dp(158);
        PopupWindow popup = new PopupWindow(menu, width, height, true);
        popup.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
        activity.postDelayed(() -> {
            popup.showAtLocation(activity, Gravity.TOP | Gravity.LEFT, x, y);
            activity.postDelayed(() -> {
                checkPicker(arrow, x, y, "initial", () -> {
                    popup.update(x + dp(9), y + dp(75), width, height);
                    activity.postDelayed(() -> checkPicker(arrow, x + dp(9), y + dp(75),
                            "moved", popup::dismiss), 120);
                });
            }, 400);
        }, 600);
    }

    private void checkPicker(View arrow, int x, int y, String stage, Runnable next) {
        int[] local = new int[2];
        arrow.getLocationInWindow(local);
        int[] screen = new int[2];
        arrow.getLocationOnScreen(screen);

        FrameLayout panel = new FrameLayout(this);
        View marker = new View(this);
        marker.setBackgroundColor(Color.MAGENTA);
        panel.addView(marker, new FrameLayout.LayoutParams(dp(42), dp(36)));
        WindowManager.LayoutParams params = new WindowManager.LayoutParams(
                -1, -1, WindowManager.LayoutParams.TYPE_APPLICATION_PANEL,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN
                        | WindowManager.LayoutParams.FLAG_LAYOUT_INSET_DECOR,
                PixelFormat.TRANSLUCENT);
        getWindowManager().addView(panel, params);
        panel.postDelayed(() -> {
            int[] panelOrigin = new int[2];
            panel.getLocationOnScreen(panelOrigin);
            marker.setTranslationX(screen[0] - panelOrigin[0]);
            marker.setTranslationY(screen[1] - panelOrigin[1]);
            int[] actual = new int[2];
            marker.getLocationOnScreen(actual);
            int expectedX = x + local[0], expectedY = y + local[1];
            boolean passed = screen[0] == expectedX && screen[1] == expectedY
                    && actual[0] == expectedX && actual[1] == expectedY;
            Log.i(TAG, stage + " " + (passed ? "PASS" : "FAIL")
                    + " expected=" + expectedX + "," + expectedY
                    + " anchor=" + screen[0] + "," + screen[1]
                    + " marker=" + actual[0] + "," + actual[1]);
            panel.postDelayed(() -> {
                getWindowManager().removeView(panel);
                next.run();
            }, 300);
        }, 120);
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }
}
