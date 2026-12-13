package org.pengudroid.nfcprobe;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.Intent;
import android.nfc.NfcAdapter;
import android.nfc.Tag;
import android.nfc.tech.MifareClassic;
import android.os.Bundle;
import android.util.Log;
import android.view.Gravity;
import android.view.WindowManager;
import android.widget.TextView;

import java.io.IOException;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/** Exercises the public Android foreground-dispatch and Classic connect API. */
public final class ProbeActivity extends Activity {
    private static final String LOG = "PD-NfcProbe";
    private final ExecutorService worker = Executors.newSingleThreadExecutor();
    private NfcAdapter adapter;
    private TextView status;
    private boolean registered;
    private int presentation;

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        status = new TextView(this);
        status.setTextSize(22);
        status.setGravity(Gravity.CENTER);
        setContentView(status);
        adapter = NfcAdapter.getDefaultAdapter(this);
    }

    @Override protected void onResume() {
        super.onResume();
        if (adapter == null || !adapter.isEnabled()) {
            report(adapter == null ? "No NFC adapter" : "Enable NFC in Aurora Settings", presentation);
            return;
        }
        Intent target = new Intent(this, ProbeActivity.class).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
        PendingIntent sender = PendingIntent.getActivity(this, 0, target, PendingIntent.FLAG_MUTABLE);
        adapter.enableForegroundDispatch(this, sender, null,
                new String[][] {{ MifareClassic.class.getName() }});
        registered = true;
        if (presentation == 0) report("Hold a MIFARE Classic card against the phone", presentation);
    }

    @Override protected void onPause() {
        if (registered) adapter.disableForegroundDispatch(this);
        registered = false;
        super.onPause();
    }

    @Override protected void onDestroy() {
        worker.shutdownNow();
        super.onDestroy();
    }

    @Override protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        if (!NfcAdapter.ACTION_TECH_DISCOVERED.equals(intent.getAction())) return;
        Tag tag = intent.getParcelableExtra(NfcAdapter.EXTRA_TAG, Tag.class);
        int attempt = ++presentation;
        report("Foreground tag intent received", attempt);
        worker.execute(() -> check(tag, attempt));
    }

    private void check(Tag tag, int attempt) {
        try (MifareClassic card = tag == null ? null : MifareClassic.get(tag)) {
            if (card == null) {
                report("No MIFARE Classic technology", attempt);
                return;
            }
            card.connect();
            report("MIFARE Classic connect OK", attempt);
        } catch (IOException | RuntimeException e) {
            report("MIFARE Classic I/O failed: " + e.getClass().getSimpleName(), attempt);
        }
    }

    private void report(String text, int attempt) {
        Log.i(LOG, text);
        runOnUiThread(() -> {
            if (presentation == attempt && !isDestroyed()) status.setText(text);
        });
    }
}
