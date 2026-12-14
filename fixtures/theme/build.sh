#!/bin/sh
# Build the Android night-mode resource and configuration callback probe.
set -eu
cd "$(dirname "$0")"
: "${ANDROID_JAR:?set ANDROID_JAR to an Android platform jar}"
: "${R8_JAR:?set R8_JAR to the R8 jar}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/classes" "$work/dex" "$work/java"
"${AAPT2:-aapt2}" compile --dir res -o "$work/res.zip"
"${AAPT2:-aapt2}" link -o "$work/ThemeProbe.apk" -I "$ANDROID_JAR" --manifest AndroidManifest.xml \
    --java "$work/java" --min-sdk-version 23 --target-sdk-version 37 "$work/res.zip"
"${JAVAC:-javac}" --release 8 -classpath "$ANDROID_JAR" -d "$work/classes" \
    MainActivity.java ThemeApplication.java "$work/java/org/pengudroid/themeprobe/R.java"
"${JAVA:-java}" -cp "$R8_JAR" com.android.tools.r8.D8 --release --min-api 23 \
    --lib "$ANDROID_JAR" --output "$work/dex" "$work/classes/org/pengudroid/themeprobe/"*.class
zip -qj "$work/ThemeProbe.apk" "$work/dex/classes.dex"
cp "$work/ThemeProbe.apk" ThemeProbe.apk
