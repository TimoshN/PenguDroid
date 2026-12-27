#!/bin/sh
# Build the independent Activity visibility test APK with Android SDK tools.
set -eu
cd "$(dirname "$0")"
: "${ANDROID_JAR:?set ANDROID_JAR to an Android SDK platform jar}"
: "${R8_JAR:?set R8_JAR to a D8 or R8 jar}"
: "${DEBUG_KEYSTORE:=$HOME/.android/debug.keystore}"
out=${1:-../../target/activity-visibility/apk}
mkdir -p "$out"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/classes" "$tmp/dex"
javac --release 8 -classpath "$ANDROID_JAR" -d "$tmp/classes" MainActivity.java ResultActivity.java
java -cp "$R8_JAR" com.android.tools.r8.D8 --release --min-api 26 \
    --lib "$ANDROID_JAR" --output "$tmp/dex" "$tmp/classes/org/pengudroid/visibility/"*.class
"${AAPT2:-aapt2}" link -I "$ANDROID_JAR" -o "$tmp/base.apk" --manifest AndroidManifest.xml \
    --min-sdk-version 26 --target-sdk-version 37
zip -q -j "$tmp/base.apk" "$tmp/dex/classes.dex"
"${APKSIGNER:-apksigner}" sign --ks "$DEBUG_KEYSTORE" --ks-pass pass:android \
    --out "$out/Visibility.apk" "$tmp/base.apk"
"${APKSIGNER:-apksigner}" verify "$out/Visibility.apk"
