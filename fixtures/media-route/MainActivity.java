package org.pengudroid.mediaroute;

import android.app.Activity;
import android.media.MediaRouter;
import android.os.Bundle;
import android.util.Log;
import android.view.Gravity;
import android.widget.TextView;

/** Exercise the real touch pipeline and lazy media-router initialization. */
public final class MainActivity extends Activity {
    private static final String TAG = "MediaRouteProbe";

    @Override public void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        TextView view = new TextView(this);
        view.setGravity(Gravity.CENTER);
        view.setBackgroundColor(0xff174a68);
        view.setTextColor(0xffffffff);
        view.setText("Tap to initialize MediaRouter");
        view.setOnLongClickListener(v -> {
            Log.i(TAG, "LONG");
            view.setText("Long press");
            return true;
        });
        view.setOnClickListener(v -> {
            try {
                MediaRouter router = (MediaRouter) getSystemService(MEDIA_ROUTER_SERVICE);
                if (router == null || router.getDefaultRoute() == null) {
                    throw new IllegalStateException("Missing local route");
                }
                Log.i(TAG, "TAP PASS");
                view.setText("Local route ready");
            } catch (RuntimeException e) {
                Log.e(TAG, "TAP FAIL", e);
                view.setText("MediaRouter initialization failed");
            }
        });
        setContentView(view);
    }
}
