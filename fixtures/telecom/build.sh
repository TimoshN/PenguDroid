#!/bin/sh
# Build the standalone Telecom probe with the Android SDK (platform 34+).
set -eu
cd "$(dirname "$0")"
: "${ANDROID_JAR:?set ANDROID_JAR to an Android platform jar (API 34 or later)}"
: "${R8_JAR:?set R8_JAR to the R8 jar}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/classes" "$work/dex"
"${JAVAC:-javac}" --release 8 -classpath "$ANDROID_JAR" -d "$work/classes" MainActivity.java ProbeConnectionService.java
"${JAVA:-java}" -cp "$R8_JAR" com.android.tools.r8.D8 --release --min-api 34 \
    --lib "$ANDROID_JAR" --output "$work/dex" "$work/classes/org/pengudroid/telecomprobe/"*.class
"${AAPT2:-aapt2}" link -o TelecomProbe.apk -I "$ANDROID_JAR" --manifest AndroidManifest.xml \
    --min-sdk-version 34 --target-sdk-version 37
zip -qj TelecomProbe.apk "$work/dex/classes.dex"
