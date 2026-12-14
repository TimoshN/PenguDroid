package org.pengudroid.telecomprobe;

import android.telecom.Connection;
import android.telecom.ConnectionRequest;
import android.telecom.ConnectionService;
import android.telecom.DisconnectCause;
import android.telecom.PhoneAccountHandle;
import android.util.Log;

/** A synthetic self-managed call: no audio, signalling, SIM or real number. */
public final class ProbeConnectionService extends ConnectionService {
    static final String LOG = "TelecomProbe";
    static ProbeCall live;

    @Override public Connection onCreateIncomingConnection(PhoneAccountHandle account, ConnectionRequest request) {
        return newCall(request, true);
    }

    @Override public Connection onCreateOutgoingConnection(PhoneAccountHandle account, ConnectionRequest request) {
        return newCall(request, false);
    }

    private Connection newCall(ConnectionRequest request, boolean incoming) {
        Log.i(LOG, incoming ? "created incoming connection" : "created outgoing connection");
        live = new ProbeCall();
        live.setConnectionProperties(128); // PROPERTY_SELF_MANAGED
        live.setConnectionCapabilities(3); // HOLD | SUPPORT_HOLD
        live.setAddress(request.getAddress(), 1);
        live.setCallerDisplayName("PenguDroid VoIP test", 1);
        live.setInitialized();
        if (incoming) live.setRinging(); else live.setDialing();
        return live;
    }

    static final class ProbeCall extends Connection {
        @Override public void onAnswer() { Log.i(LOG, "legacy answer"); setActive(); }
        @Override public void onReject() { Log.i(LOG, "legacy reject"); onDisconnect(); }
        @Override public void onDisconnect() {
            Log.i(LOG, "legacy disconnect");
            setDisconnected(new DisconnectCause(DisconnectCause.LOCAL));
            destroy();
            if (live == this) live = null;
        }
        @Override public void onHold() { Log.i(LOG, "legacy hold"); setOnHold(); }
        @Override public void onUnhold() { Log.i(LOG, "legacy unhold"); setActive(); }
    }
}
