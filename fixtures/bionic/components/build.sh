#!/usr/bin/env bash
# Build the independent fixture with an existing Android debug keystore.
set -euo pipefail
src=$(cd "$(dirname "$0")" && pwd)
out=$(realpath -m "${1:?output APK path}")
[[ ! -e $out && ! -L $out ]]
ndk=${ANDROID_NDK_HOME:?}/toolchains/llvm/prebuilt/linux-x86_64/bin
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cd "$tmp"
mkdir -p lib/{armeabi-v7a,arm64-v8a} classes
"$ndk/armv7a-linux-androideabi29-clang" -shared -fPIC "$src/component.c" -ldl -o lib/armeabi-v7a/libcomponents.so
"$ndk/aarch64-linux-android29-clang" -shared -fPIC "$src/component.c" -ldl -o lib/arm64-v8a/libcomponents.so
javac --release 8 -cp "${ANDROID_JAR:?}" -d classes "$src/Components.java"
java -cp "${R8_JAR:?}" com.android.tools.r8.D8 --min-api 29 --lib "$ANDROID_JAR" --release \
    --output . classes/org/pengudroid/components/*.class
"${AAPT2:-aapt2}" link -I "$ANDROID_JAR" --manifest "$src/AndroidManifest.xml" \
    --min-sdk-version 29 --target-sdk-version 34 -o unsigned.apk
zip -q -r unsigned.apk classes.dex lib
java -jar "${APKSIGNER_JAR:?}" sign --ks "${DEBUG_KEYSTORE:-$HOME/.android/debug.keystore}" \
    --ks-pass pass:android --out "$out" unsigned.apk
java -jar "$APKSIGNER_JAR" verify "$out"
