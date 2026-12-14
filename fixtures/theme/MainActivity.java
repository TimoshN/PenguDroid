package org.pengudroid.themeprobe;

import android.app.Activity;
import android.content.res.Configuration;
import android.os.Bundle;
import android.view.Gravity;
import android.widget.TextView;

public final class MainActivity extends Activity {
    private TextView label;

    @Override public void onCreate(Bundle state) {
        setTheme(android.R.style.Theme_Light_NoTitleBar);
        super.onCreate(state);
        label = new TextView(this) {
            @Override protected void onConfigurationChanged(Configuration config) {
                super.onConfigurationChanged(config);
                ThemeApplication.report("View.onConfigurationChanged", getResources(), config);
            }
        };
        label.setGravity(Gravity.CENTER);
        label.setTextSize(24);
        setContentView(label);
        redraw("Activity.onCreate", getResources().getConfiguration());
    }

    @Override public void onConfigurationChanged(Configuration config) {
        super.onConfigurationChanged(config);
        redraw("Activity.onConfigurationChanged", config);
    }

    private void redraw(String event, Configuration config) {
        ThemeApplication.report(event, getResources(), config);
        label.setText(getString(R.string.scheme));
        label.setTextColor(getResources().getColor(R.color.foreground));
        label.setBackgroundColor(getResources().getColor(R.color.background));
    }
}
