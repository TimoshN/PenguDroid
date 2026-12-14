#!/bin/sh
# Build only the benign payload, with an Android SDK installed on the host.
set -eu
sources=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$sources/../../.." && pwd)
out="$root/target/aurora/isolated-service/java/art-isolation-probe.jar"
: "${ANDROID_JAR:?set ANDROID_JAR to an Android platform jar}"
: "${R8_JAR:?set R8_JAR to d8.jar or r8.jar}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$(dirname -- "$out")" "$work/classes" "$work/dex"
"${JAVAC:-javac}" --release 8 -classpath "$ANDROID_JAR" -d "$work/classes" \
    "$sources/ArtIsolationProbe.java" "$sources/BinderIsolationProbe.java" "$sources/WidgetEngineProbe.java"
"${JAVA:-java}" -cp "$R8_JAR" com.android.tools.r8.D8 --min-api 29 \
    --lib "$ANDROID_JAR" --output "$work/dex" "$work/classes/"*.class
zip -qj "$work/art-isolation-probe.jar" "$work/dex/classes.dex"
install -m 0644 "$work/art-isolation-probe.jar" "$out"
printf '%s\n' "$out"
