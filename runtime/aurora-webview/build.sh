#!/bin/sh
# Build the opt-in Aurora framework bridge; no target-specific native code.
set -eu
cd "$(dirname "$0")"
: "${ANDROID_JAR:?Android SDK platform jar required}"
: "${R8_JAR:?D8 jar required}"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/classes" "$tmp/dex"
"${JAVAC:-javac}" --release 8 -classpath "$ANDROID_JAR" -d "$tmp/classes" src/org/pengudroid/runtime/*.java
"${JAVA:-java}" -cp "$R8_JAR" com.android.tools.r8.D8 --release --min-api 26 \
    --lib "$ANDROID_JAR" --output "$tmp/dex" "$tmp/classes/org/pengudroid/runtime/"*.class
cp "$tmp/dex/classes.dex" classes.dex
