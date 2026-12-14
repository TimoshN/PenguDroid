# Synthetic Telecom/Call API probe

This fixture never places a network or SIM call. It registers two local
Android VoIP accounts and exposes buttons for a legacy `ConnectionService`
incoming/outgoing call and a transactional incoming `TelecomManager.addCall`.

1. Build with `ANDROID_JAR`, `R8_JAR`, JDK 17 and `aapt2` (see `build.sh`).
2. Launch it in a Qt-host RPM with `--calls` in `Exec` and `Call` in the
   Aurora permissions. In the Qt log, look for `Aurora Call API registered`.
3. Press **Legacy incoming** and answer/reject on Aurora's Phone screen.
   Check the guest log for `TelecomProbe: legacy answer/reject/disconnect`.
4. Check **Legacy outgoing** and **Transactional incoming**. The system UI
   should reflect each guest call's direction and state. No application
   audio or real phone number is involved.
5. End the probe and check that its calls disappear from the system UI.
