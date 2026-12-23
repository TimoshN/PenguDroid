#!/bin/sh
# Rebuild the guest account bridge embedded by pengudroid-cli.
set -eu
cd "$(dirname "$0")"
: "${ANDROID_JAR:?set ANDROID_JAR to an Android platform jar (API 33 or later)}"
: "${R8_JAR:?set R8_JAR to the R8 jar}"
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
mkdir "$build/classes" "$build/dex"
output=classes.dex
if [ "$#" -ne 0 ]; then
    [ "$#" = 2 ] && [ "$1" = --fixture ] && [ "${2#/}" != "$2" ] || {
        echo 'usage: build.sh [--fixture /absolute/output.dex]' >&2
        exit 2
    }
    output=$2
    set -- tests/AccountFixture.java
fi
"${JAVAC:-javac}" --release 8 -classpath "$ANDROID_JAR" \
    -d "$build/classes" src/org/pengudroid/runtime/*.java "$@"
"${JAVA:-java}" -cp "$R8_JAR" com.android.tools.r8.D8 --release --min-api 26 \
    --lib "$ANDROID_JAR" --output "$build/dex" "$build/classes/org/pengudroid/runtime/"*.class
cp "$build/dex/classes.dex" "$output"
