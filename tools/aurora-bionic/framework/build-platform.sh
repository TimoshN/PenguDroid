#!/usr/bin/env bash
# Build the same adapter for the RPM and standalone comparison fixture.
set -euo pipefail
src=$(cd "$(dirname "$0")" && pwd)
cc=${1:?NDK compiler}
lib=${2:?Binder library directory}
out=${3:?output shared object}

# Only exact logical locations may be mapped to flat boot JAR basenames.
# Use the staging manifest, never the application's class path.
jars=$(awk '
    !/^\/(system\/framework|apex\/[a-zA-Z0-9._-]+\/javalib)\/[a-zA-Z0-9._-]+\.jar$/ { exit 1 }
    { printf "\"%s\",", $0 }
    END { if (!NR) exit 1 }
' "$src/../framework-api37.bcp")
"$cc" -std=gnu11 -Wall -Wextra -Werror -fPIC -shared -O2 -Wl,-z,defs,-z,now,-z,relro \
    "-DPD_BOOT_JARS=$jars" "$src/platform.c" -L"$lib" -lpengudroid_bionic_binder -ldl \
    -Wl,-soname,libpdplatform.so,--version-script="$src/platform.map" -o "$out"
