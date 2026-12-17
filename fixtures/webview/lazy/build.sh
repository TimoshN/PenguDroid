#!/bin/sh
set -eu
cd "$(dirname "$0")"
: "${ANDROID_JAR:?set ANDROID_JAR to an Android platform jar}"
: "${R8_JAR:?set R8_JAR to the R8 jar}"
output=${1:?pass an absolute output directory}
mkdir -p "$output"
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
mkdir "$build/classes" "$build/dex"
"${JAVAC:-javac}" --release 8 -cp "$ANDROID_JAR" -d "$build/classes" LazyWebViewProbe.java
"${JAVA:-java}" -cp "$R8_JAR" com.android.tools.r8.D8 --release --min-api 26 \
    --lib "$ANDROID_JAR" --output "$build/dex" "$build/classes/org/pengudroid/webviewprobe/"*.class
for mode in Feature Provider Cookies Rejected; do
    case $mode in Feature) class=.LazyWebViewProbe;; *) class=".LazyWebViewProbe\$$mode";; esac
    printf '%s\n' "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\" package=\"org.pengudroid.webviewprobe\"><application android:name=\"$class\"/></manifest>" > "$build/AndroidManifest.xml"
    apk="$output/$mode.apk"
    "${AAPT2:-aapt2}" link -o "$apk" -I "$ANDROID_JAR" \
        --manifest "$build/AndroidManifest.xml" --min-sdk-version 26 --target-sdk-version 37
    zip -q -j "$apk" "$build/dex/classes.dex"
done
