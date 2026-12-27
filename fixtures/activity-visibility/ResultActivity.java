package org.pengudroid.visibility;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Canvas;
import android.os.Bundle;
import android.os.Handler;
import android.util.Log;
import android.view.View;

/** Launch a child before the caller has ever attached a window. */
public final class ResultActivity extends Activity {
    private boolean started, received, reported;

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        setContentView(new View(this) {
            @Override protected void onDraw(Canvas canvas) {
                canvas.drawColor(0xff13446e);
                if (received && !reported) {
                    reported = true;
                    Log.i("VisibilityProbe", "result-probe caller drawn");
                }
            }
        });
    }

    @Override public void onResume() {
        super.onResume();
        if (!started) {
            started = true;
            startActivityForResult(new Intent(this, Child.class), 42);
        }
    }

    @Override protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request != 42 || result != RESULT_OK || received)
            throw new AssertionError("Unexpected activity result");
        received = true;
        Log.i("VisibilityProbe", "result-probe result delivered");
    }

    public static final class Child extends Activity {
        @Override public void onCreate(Bundle state) {
            super.onCreate(state);
            setContentView(new View(this));
            new Handler(getMainLooper()).postDelayed(() -> {
                setResult(RESULT_OK);
                finish();
            }, 500);
        }
    }
}
