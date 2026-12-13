#!/bin/sh
# Build a signed, local-test APK without Gradle.
set -eu
if [ "$#" -ne 1 ]; then
    echo "usage: $0 OUTPUT.apk" >&2
    exit 2
fi
: "${ANDROID_HOME:?set ANDROID_HOME to the Android SDK}"
src=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
platform=${ANDROID_JAR:-$ANDROID_HOME/platforms/android-35/android.jar}
bt=${ANDROID_BUILD_TOOLS:-$ANDROID_HOME/build-tools/34.0.0}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/classes" "$work/dex"
javac --release 8 -classpath "$platform" -d "$work/classes" "$src/ProbeActivity.java"
"$bt/d8" --min-api 33 --lib "$platform" --output "$work/dex" \
    "$work/classes/org/pengudroid/nfcprobe/ProbeActivity.class"
"$bt/aapt2" link -I "$platform" --manifest "$src/AndroidManifest.xml" -o "$work/unsigned.apk"
(cd "$work/dex" && zip -q "$work/unsigned.apk" classes.dex)
"$bt/zipalign" -f 4 "$work/unsigned.apk" "$work/aligned.apk"
keytool -genkeypair -keystore "$work/probe.p12" -storetype PKCS12 -storepass android \
    -alias probe -keyalg RSA -keysize 2048 -validity 365 -dname 'CN=PenguDroid Local NFC Probe' >/dev/null
"$bt/apksigner" sign --ks "$work/probe.p12" --ks-pass pass:android --v4-signing-enabled false \
    --out "$1" "$work/aligned.apk"
"$bt/apksigner" verify "$1"
