package org.pengudroid.themeprobe;

import android.app.Application;
import android.content.res.Configuration;
import android.content.res.Resources;
import android.util.Log;

public final class ThemeApplication extends Application {
    @Override public void onCreate() {
        super.onCreate();
        report("Application.onCreate", getResources(), getResources().getConfiguration());
    }

    @Override public void onConfigurationChanged(Configuration config) {
        super.onConfigurationChanged(config);
        report("Application.onConfigurationChanged", getResources(), config);
    }

    static void report(String event, Resources res, Configuration config) {
        Configuration active = res.getConfiguration();
        Log.i("ThemeProbe", event + " uiMode=" + (config.uiMode & 0x30)
                + " resources=" + (active.uiMode & 0x30) + " qualifier=" + res.getString(R.string.scheme)
                + " density=" + res.getDisplayMetrics().densityDpi
                + " screen=" + active.screenWidthDp + "x" + active.screenHeightDp);
    }
}
