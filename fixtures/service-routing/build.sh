#!/bin/sh
set -eu
cd "$(dirname "$0")"
: "${ANDROID_JAR:?set ANDROID_JAR to an Android platform jar}"
: "${R8_JAR:?set R8_JAR to the R8 jar}"
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
mkdir "$build/classes" "$build/dex"
"${JAVAC:-javac}" --release 8 -classpath "$ANDROID_JAR" -d "$build/classes" RoutingApp.java
"${JAVA:-java}" -cp "$R8_JAR" com.android.tools.r8.D8 --release --min-api 26 \
    --lib "$ANDROID_JAR" --output "$build/dex" "$build/classes/org/pengudroid/servicerouting/"*.class
"${AAPT2:-aapt2}" link -o "$build/ServiceRouting.apk" -I "$ANDROID_JAR" \
    --manifest AndroidManifest.xml --min-sdk-version 26 --target-sdk-version 37
zip -q -j "$build/ServiceRouting.apk" "$build/dex/classes.dex"
cp "$build/ServiceRouting.apk" .
