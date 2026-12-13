# Aurora NFC reader bridge

PenguDroid loads `classes.dex` into the guest ART process for a Qt-host launch
whose APK declares `android.permission.NFC` and whose Aurora sandbox can reach
`nfcd`. The Aurora desktop entry must include the `NFC` permission. The bridge
publishes a local `INfcAdapter` / `INfcTag` and uses the real Aurora adapter
state; it does not turn on NFC itself. The application must register reader
mode or foreground dispatch, and the Qt window must be active before the
bridge requests reader mode or acquires a tag. Backgrounding or closing the
application releases the session.

The first backend is limited to NFC-A MIFARE Classic detection, authentication
and block reads on tags which `nfcd` exposes as `TagClassic`. It does not expose
raw NFC-A I/O, block writes, NDEF writing, ISO-DEP, card emulation, or payments.
Authentication and read commands are forwarded to `nfcd`. The bridge uses a
reservation without RF presence probes (`Acquire`, not `Acquire2`) while a
Classic tag is connected, so a background probe cannot interrupt an authenticated
session. Firmware support for each real card needs to be verified on device.
The guest log distinguishes
adapter/session startup, Classic tag discovery, foreground intent delivery, and
connect/authentication/read results. Failures use fixed category labels instead
of forwarding D-Bus error text. The bridge does not log the UID, keys, or block
contents; the guest log also drops the Troika SDK tag that dumps card sectors.

Rebuild the checked-in DEX with a JDK, an Android platform jar and D8:

```sh
ANDROID_JAR="$ANDROID_HOME/platforms/android-35/android.jar" \
R8_JAR="$ANDROID_HOME/build-tools/34.0.0/lib/d8.jar" runtime/nfc/build.sh
```

To isolate foreground dispatch from an APK's own code, build the local test
APK and package it as a separate Qt-host app with the Aurora `NFC` permission:

```sh
runtime/nfc/probe/build.sh /tmp/nfc-probe.apk
```

The probe reports whether it receives a Classic tag intent and can connect
through the public Android API. It does not authenticate, read blocks, write,
log card identifiers, or use the network.

On an Fplus R570E running Aurora 5.1.5.105, this probe received and connected
to a physical Troika card. The Troika app also reached authentication, but
`nfcd` returned an RF transmission failure. A successful connect alone does
not verify authenticated reads or balance retrieval.
