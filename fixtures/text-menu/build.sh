#!/bin/sh
# Requires JDK, R8 and Android SDK build tools (like fixtures/simple-activity).
set -eu
cd "$(dirname "$0")"
: "${ANDROID_JAR:?set ANDROID_JAR to an Android platform jar}"
: "${R8_JAR:?set R8_JAR to the R8 jar}"
rm -rf build
mkdir -p build/classes build/dex
"${JAVAC:-javac}" --release 8 -classpath "$ANDROID_JAR" -d build/classes MainActivity.java
"${JAVA:-java}" -cp "$R8_JAR" com.android.tools.r8.D8 --release --min-api 35 \
    --classpath "$ANDROID_JAR" --output build/dex build/classes/org/pengudroid/textmenuprobe/*.class
"${AAPT2:-aapt2}" link -o build/TextMenuProbe.apk -I "$ANDROID_JAR" \
    --manifest AndroidManifest.xml --min-sdk-version 35 --target-sdk-version 37
zip -qj build/TextMenuProbe.apk build/dex/classes.dex
