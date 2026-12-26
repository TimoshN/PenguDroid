package org.pengudroid.visibility;

import android.app.Activity;
import android.graphics.Canvas;
import android.os.Bundle;
import android.os.Handler;
import android.util.Log;
import android.view.View;

/** Keep requesting UI work even when hidden; Android, not this fixture, must gate drawing. */
public final class MainActivity extends Activity {
    private final Handler main = new Handler();
    private int ticks, draws;
    private View view;

    private void report(String event) {
        Log.i("VisibilityProbe", "visibility-probe " + event + " ticks=" + ticks + " draws=" + draws);
    }

    private final Runnable tick = new Runnable() {
        public void run() {
            view.invalidate();
            if (++ticks % 10 == 0) report("tick");
            main.postDelayed(this, 100);
        }
    };

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        report("create");
        view = new View(this) {
            @Override protected void onDraw(Canvas canvas) {
                canvas.drawColor(0xff13446e + ((++draws % 120) << 8));
            }
            @Override protected void onWindowVisibilityChanged(int visibility) {
                super.onWindowVisibilityChanged(visibility);
                report(visibility == VISIBLE ? "visible" : "hidden");
            }
        };
        setContentView(view);
        main.post(tick);
    }

    @Override public void onStart() { super.onStart(); report("start"); }
    @Override public void onResume() { super.onResume(); report("resume"); }
    @Override public void onPause() { super.onPause(); report("pause"); }
    @Override public void onStop() { super.onStop(); report("stop"); }
    @Override public void onRestart() { super.onRestart(); report("restart"); }
    @Override public void onDestroy() {
        main.removeCallbacks(tick);
        report("destroy");
        super.onDestroy();
    }
}
