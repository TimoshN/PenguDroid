package org.pengudroid.telecomprobe;

import android.app.Activity;
import android.content.ComponentName;
import android.net.Uri;
import android.os.Bundle;
import android.os.OutcomeReceiver;
import android.telecom.CallAttributes;
import android.telecom.CallControl;
import android.telecom.CallControlCallback;
import android.telecom.CallEventCallback;
import android.telecom.CallException;
import android.telecom.CallEndpoint;
import android.telecom.DisconnectCause;
import android.telecom.PhoneAccount;
import android.telecom.PhoneAccountHandle;
import android.telecom.TelecomManager;
import android.util.Log;
import android.view.Gravity;
import android.widget.Button;
import android.widget.LinearLayout;
import java.util.List;
import java.util.function.Consumer;

public final class MainActivity extends Activity {
    private static final String LOG = ProbeConnectionService.LOG;
    private static final Uri SAMPLE = Uri.parse("sip:probe.invalid");
    private TelecomManager telecom;
    private PhoneAccountHandle legacy;
    private PhoneAccountHandle modern;
    private CallControl active;

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        telecom = (TelecomManager) getSystemService("telecom");
        ComponentName service = new ComponentName(this, ProbeConnectionService.class);
        legacy = new PhoneAccountHandle(service, "probe-legacy");
        modern = new PhoneAccountHandle(service, "probe-modern");
        telecom.registerPhoneAccount(PhoneAccount.builder(legacy, "Telecom Probe")
                .setCapabilities(PhoneAccount.CAPABILITY_SELF_MANAGED).addSupportedUriScheme("sip").build());
        telecom.registerPhoneAccount(PhoneAccount.builder(modern, "Telecom Probe")
                .setCapabilities(PhoneAccount.CAPABILITY_SUPPORTS_TRANSACTIONAL_OPERATIONS).build());
        LinearLayout form = new LinearLayout(this);
        form.setGravity(Gravity.CENTER);
        form.setOrientation(LinearLayout.VERTICAL);
        button(form, "Legacy incoming", () -> {
            boolean allowed = telecom.isIncomingCallPermitted(legacy);
            Log.i(LOG, "incoming permitted=" + allowed);
            if (allowed) {
                Bundle extras = new Bundle();
                extras.putParcelable(TelecomManager.EXTRA_INCOMING_CALL_ADDRESS, SAMPLE);
                telecom.addNewIncomingCall(legacy, extras);
            }
        });
        button(form, "Legacy outgoing", () -> {
            if (telecom.isOutgoingCallPermitted(legacy)) {
                Bundle extras = new Bundle();
                extras.putParcelable(TelecomManager.EXTRA_PHONE_ACCOUNT_HANDLE, legacy);
                telecom.placeCall(SAMPLE, extras);
            }
        });
        button(form, "Transactional incoming", () -> {
            CallAttributes attrs = new CallAttributes.Builder(modern, CallAttributes.DIRECTION_INCOMING,
                    "Transactional VoIP test", SAMPLE).setCallCapabilities(CallAttributes.SUPPORTS_SET_INACTIVE).build();
            telecom.addCall(attrs, Runnable::run, new OutcomeReceiver<CallControl, CallException>() {
                @Override public void onResult(CallControl control) { active = control; Log.i(LOG, "transactional created"); }
                @Override public void onError(CallException error) { Log.e(LOG, "transactional call failed", error); }
            }, new CallControlCallback() {
                @Override public void onSetActive(Consumer<Boolean> result) { Log.i(LOG, "transactional active"); result.accept(true); }
                @Override public void onSetInactive(Consumer<Boolean> result) { Log.i(LOG, "transactional hold"); result.accept(true); }
                @Override public void onAnswer(int type, Consumer<Boolean> result) { Log.i(LOG, "transactional answer"); result.accept(true); }
                @Override public void onDisconnect(DisconnectCause reason, Consumer<Boolean> result) {
                    Log.i(LOG, "transactional disconnect"); active = null; result.accept(true);
                }
                @Override public void onCallStreamingStarted(Consumer<Boolean> result) { result.accept(false); }
            }, new CallEventCallback() {
                @Override public void onCallEndpointChanged(CallEndpoint endpoint) { }
                @Override public void onAvailableCallEndpointsChanged(List<CallEndpoint> endpoints) { }
                @Override public void onMuteStateChanged(boolean muted) { }
                @Override public void onCallStreamingFailed(int reason) { }
                @Override public void onEvent(String event, Bundle extras) { }
            });
        });
        button(form, "End legacy call locally", () -> {
            if (ProbeConnectionService.live != null) ProbeConnectionService.live.onDisconnect();
        });
        setContentView(form);
    }

    private void button(LinearLayout form, String label, Runnable action) {
        Button btn = new Button(this);
        btn.setText(label);
        btn.setOnClickListener(v -> action.run());
        form.addView(btn, new LinearLayout.LayoutParams(-1, -2));
    }
}
