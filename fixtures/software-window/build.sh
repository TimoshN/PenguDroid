#!/bin/sh
set -eu
cd "$(dirname "$0")"
: "${ANDROID_JAR:?set ANDROID_JAR to an Android platform jar}"
: "${R8_JAR:?set R8_JAR to the R8 jar}"
mkdir -p build/classes build/dex
"${JAVAC:-javac}" --release 8 -classpath "$ANDROID_JAR" -d build/classes MainActivity.java
"${JAVA:-java}" -cp "$R8_JAR" com.android.tools.r8.D8 --release --min-api 35 \
    --classpath "$ANDROID_JAR" --output build/dex build/classes/org/pengudroid/windowprobe/*.class
"${AAPT2:-aapt2}" link -o build/WindowProbe.apk -I "$ANDROID_JAR" \
    --manifest AndroidManifest.xml --min-sdk-version 35 --target-sdk-version 37
zip -qj build/WindowProbe.apk build/dex/classes.dex
mkdir -p build/lib/armeabi-v7a
"${CC:-arm-linux-gnueabihf-gcc}" -shared -fPIC -nostdlib -O2 -Wall -Werror \
    -Wl,-soname,libwindowprobe.so -o build/lib/armeabi-v7a/libwindowprobe.so windowprobe.c
(cd build && zip -q WindowProbe.apk lib/armeabi-v7a/libwindowprobe.so)
