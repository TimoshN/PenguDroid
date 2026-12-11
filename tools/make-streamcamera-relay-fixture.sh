#!/bin/sh
# AVC input for PENGUDROID_PROBE_STREAMCAMERA_RELAY (not player media).
set -eu
out=${1:-sc-relay-bars.h264}
filters="hflip=enable='gte(mod(n,24),12)',drawbox=x=0:y=160:w=320:h=32:c=black:t=fill"
for bit in 0 1 2 3 4 5; do
    x=$((10 + 50 * bit))
    half=$((1 << bit))
    full=$((2 * half))
    filters="$filters,drawbox=x=$x:y=160:w=40:h=32:c=white:t=fill:enable='gte(mod(n+1,$full),$half)'"
done
"${FFMPEG:-ffmpeg}" -y -f lavfi -i smptebars=size=320x192:rate=25 \
    -vf "$filters" -frames:v 48 -pix_fmt yuv420p -c:v libx264 -preset ultrafast \
    -tune zerolatency -x264-params aud=1:keyint=48:scenecut=0:bframes=0 -f h264 "$out"
