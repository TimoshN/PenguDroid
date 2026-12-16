#!/bin/sh
# Private test against a signed MaxNext runtime, never the active audio sink.
# Usage: sh run-aurora-audio-phone.sh DATA_DIR tone
#        sh run-aurora-audio-phone.sh DATA_DIR aac FIXTURE_DIR
#        sh run-aurora-audio-phone.sh DATA_DIR opus FIXTURE_DIR
# Opus uses fixture.ogg and read-only codec2-opus-decode-probe.jar (see
# Codec2OpusDecodeProbe.java). AAC uses fixture.packets and the read-only
# codec2-aac-playback-probe.jar (D8 classes.dex from Codec2AacPlaybackProbe.java).
set -eu
base=${1:?signed MaxNext data directory required}
mode=${2:?tone, aac or opus required}
case "$mode" in tone) rate=44100 ;; aac|opus) rate=48000 ;; *) exit 2 ;; esac
r=$(mktemp -d /tmp/pd-audio-probe.XXXXXX)
chmod 700 "$r"
pa= rec= app= bus=
cleanup() {
    for pid in "$app" "$rec" "$pa" "$bus"; do
        [ -z "$pid" ] || kill "$pid" 2>/dev/null || true
    done
}
trap cleanup EXIT

export PULSE_RUNTIME_PATH="$r/pulse-runtime" PULSE_STATE_PATH="$r/pulse-state"
export PULSE_SERVER="unix:$r/pulse-native" PULSE_CLIENTCONFIG="$r/client.conf"
export PULSE_LATENCY_MSEC=40
export XDG_CACHE_HOME="$r/cache" XDG_DATA_HOME="$r/data"
mkdir -p "$PULSE_RUNTIME_PATH" "$PULSE_STATE_PATH" "$XDG_CACHE_HOME" "$XDG_DATA_HOME"
printf '%s\n' 'enable-shm = no' 'enable-memfd = no' >"$PULSE_CLIENTCONFIG"
printf '%s\n' "load-module module-native-protocol-unix socket=$r/pulse-native auth-anonymous=1" \
    "load-module module-null-sink sink_name=isolated rate=$rate channels=2" \
    'set-default-sink isolated' >"$r/pulse.pa"
dbus-daemon --session --fork --print-address=1 --print-pid=1 >"$r/bus"
{
    read -r audio_bus
    read -r bus
} <"$r/bus"
DBUS_SESSION_BUS_ADDRESS="$audio_bus" pulseaudio --daemonize=no --use-pid-file=no \
    --exit-idle-time=-1 --disable-shm=yes --log-level=debug -n -F "$r/pulse.pa" >"$r/pulse.log" 2>&1 &
pa=$!
for i in 1 2 3 4 5; do [ -S "$r/pulse-native" ] && break; sleep 1; done
if [ ! -S "$r/pulse-native" ]; then tail -18 "$r/pulse.log"; exit 2; fi
parec --device=isolated.monitor --raw --rate="$rate" --channels=2 --format=s16le >"$r/captured.pcm" 2>"$r/parec.log" &
rec=$!

export PENGUDROID_SELF_EXE="$base/runtime-bin/pengudroid" PENGUDROID_SPAWN_LOADER=/lib/ld-linux-armhf.so.3
export PENGUDROID_ART_LIBS="$base/lib" PENGUDROID_SOCKET="$r/no-daemon.sock"
export PENGUDROID_TRACE_AUDIO37=1 PENGUDROID_AUDIO_BACKEND=pulseaudio
case "$mode" in
    aac|opus)
        data=${3:?fixture directory required}
        export PENGUDROID_NO_CODEC2_SERVICE=0 PENGUDROID_CODEC2_ARM32=1 PENGUDROID_CODEC2_AAC=1
        export PENGUDROID_STREAMCAMERA=0 PENGUDROID_CODEC2_AVC=0 PENGUDROID_PROBE_MAIN_THREAD=1
        if [ "$mode" = opus ]; then
            export PENGUDROID_PROBE_OPUS_FIXTURE="$data/fixture.ogg" PENGUDROID_PROBE_OPUS_PLAYBACK=1
            set -- --classpath "$data/codec2-opus-decode-probe.jar" --main Codec2OpusDecodeProbe
        else
            export PENGUDROID_PROBE_AAC_FIXTURE="$data/fixture.packets"
            set -- --classpath "$data/codec2-aac-playback-probe.jar" --main Codec2AacPlaybackProbe
        fi
        ;;
    tone)
        export PENGUDROID_NO_CODEC2_SERVICE=1 PENGUDROID_PROBE_AUDIO_API37=1
        set --
        ;;
esac
"$PENGUDROID_SPAWN_LOADER" "$PENGUDROID_SELF_EXE" --cli art-test --sysroot "$base/runtime/android17-arm" \
    --register-natives libandroid_runtime.so,libhwui.so --vm-option -Xint --vm-option -Xcheck:jni "$@" >"$r/art.log" 2>&1 &
app=$!
for i in $(seq 1 45); do kill -0 "$app" 2>/dev/null || break; sleep 1; done
rc=0
if kill -0 "$app" 2>/dev/null; then rc=124; else wait "$app" || rc=$?; app=; fi
sleep 1
kill "$rec" 2>/dev/null || true
wait "$rec" || true
rec=
printf 'private probe logs=%s rc=%s\n' "$r" "$rc"
grep -E 'audio37:|audio: (API-37 AudioTrack initialized|API37 setup|host sink)|AAC→|AAC format|Opus decoder:|Ogg/Opus decoded:|Opus→' "$r/art.log" | tail -40
if [ "$rc" -ne 0 ]; then tail -24 "$r/art.log"; exit "$rc"; fi
python3 - "$r/captured.pcm" "$mode" <<'PY'
import array, sys
s = array.array('h')
s.frombytes(open(sys.argv[1], 'rb').read())
counts = [sum(x != 0 for x in s[i::2]) for i in range(2)]
peaks = [max((abs(x) for x in s[i::2]), default=0) for i in range(2)]
print('PulseAudio nonzero samples L/R=', counts, 'peak L/R=', peaks)
if sys.argv[2] == 'tone':
    assert min(counts) >= 9000 and 5900 <= peaks[0] <= 6100 and 3900 <= peaks[1] <= 4100, \
        'expected separate JNI stereo gains'
elif sys.argv[2] == 'opus':
    assert min(counts) >= 45000 and 3000 <= min(peaks) and max(peaks) <= 6000, \
        'expected decoded mono Opus tone on both channels of the isolated sink'
else:
    assert min(counts) >= 17000 and 7500 <= min(peaks) and 8500 <= max(peaks) <= 15000, \
        'expected both decoded AAC channels in the isolated sink'
PY
