#!/bin/sh
# Build the standalone Android power probe.
set -eu
cd "$(dirname "$0")"
: "${ANDROID_JAR:?set ANDROID_JAR to an Android platform jar}"
: "${R8_JAR:?set R8_JAR to the R8 jar}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/classes" "$work/dex"
"${JAVAC:-javac}" --release 8 -classpath "$ANDROID_JAR" -d "$work/classes" MainActivity.java
"${JAVA:-java}" -cp "$R8_JAR" com.android.tools.r8.D8 --release --min-api 23 \
    --lib "$ANDROID_JAR" --output "$work/dex" "$work/classes/org/pengudroid/powerprobe/"*.class
"${AAPT2:-aapt2}" link -o PowerProbe.apk -I "$ANDROID_JAR" --manifest AndroidManifest.xml \
    --min-sdk-version 23 --target-sdk-version 37
zip -qj PowerProbe.apk "$work/dex/classes.dex"
