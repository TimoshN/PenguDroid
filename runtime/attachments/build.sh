#!/bin/sh
# Rebuild the small guest-side provider bundled by pengudroid-cli.
set -eu
cd "$(dirname "$0")"
: "${ANDROID_JAR:?set ANDROID_JAR to an Android platform jar}"
: "${R8_JAR:?set R8_JAR to the R8 jar}"
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
mkdir "$build/classes" "$build/dex"
"${JAVAC:-javac}" --release 8 -classpath "$ANDROID_JAR" -d "$build/classes" \
    src/org/pengudroid/runtime/AttachmentProvider.java
"${JAVA:-java}" -cp "$R8_JAR" com.android.tools.r8.D8 --release --min-api 26 \
    --lib "$ANDROID_JAR" --output "$build/dex" \
    "$build/classes/org/pengudroid/runtime/AttachmentProvider.class"
cp "$build/dex/classes.dex" classes.dex
