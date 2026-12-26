# Sourced by the APK and boot image builders. The caller supplies ROOT,
# ARCH, TOOLCHAIN, LIBDIR and a private WORK directory.
LIBS=$(find "$TOOLCHAIN" -type d -name "$LIBDIR" -not -path "*/bootstrap/*" -not -path "*/hwasan/*" | tr '\n' ':')
export ANDROID_ROOT="$TOOLCHAIN"
export ANDROID_DATA="$WORK/data"
export ANDROID_RUNTIME_ROOT="$TOOLCHAIN/apex/com.android.runtime"
export ANDROID_ART_ROOT="$TOOLCHAIN/apex/com.android.art"
export ANDROID_I18N_ROOT="$TOOLCHAIN/apex/com.android.i18n"
export ANDROID_TZDATA_ROOT="$TOOLCHAIN/apex/com.android.tzdata"
mkdir -p "$ANDROID_DATA"

# liblog only writes to logd. In a private user+mount namespace /dev gets a
# tmpfs with a fake logdw socket whose datagrams aot-fake-logd.py prints, so
# dex2oat's diagnostics (and its usage errors) are not lost. Without user
# namespaces the compile still runs, only silently.
# Bionic's 32-bit pthread_mutex_t keeps the owning pid in 16 bits, and the
# host numbers its processes far above 65535: the ARM32 dex2oat aborts at its
# first lock ("32-bit pthread_mutex_t only supports pids <= 65535"). A private
# PID namespace numbers the compile from 1.
PIDNS=""
if unshare -r -m -f -p --mount-proc true 2>/dev/null; then
    PIDNS="-f -p --mount-proc"
fi
if [ "$ARCH" = arm ] && [ -z "$PIDNS" ]; then
    echo "error: --arch arm needs user, mount and pid namespaces (unshare -r -m -f -p --mount-proc)" >&2
    exit 1
fi
LOGD=""
if [ "${PENGUDROID_AOT_LOGD:-1}" != 0 ] && unshare -r -m true 2>/dev/null && command -v python3 >/dev/null; then
    LOGD=$WORK/logd
    mkdir -p "$LOGD"
fi
run_command_file() {
    if [ -n "$LOGD" ]; then
        # shellcheck disable=SC2086
        unshare -r -m $PIDNS bash -c '
            set -eu
            mount -t tmpfs tmpfs "$1"
            mkdir -p "$1/socket"
            for node in null zero random urandom; do
                : > "$1/$node"
                mount --bind "/dev/$node" "$1/$node"
            done
            mount --bind "$1" /dev
            python3 "$2" /dev/socket/logdw >> "$3" 2>&1 &
            logd=$!
            trap "kill \$logd 2>/dev/null" EXIT
            sleep 0.3
            LD_LIBRARY_PATH="$4" bash "$5"
            rc=$?
            exit $rc' bash "$LOGD" "$ROOT/tools/aot-fake-logd.py" "$WORK/dex2oat.log" "$LIBS" "$1"
    elif [ -n "$PIDNS" ]; then
        # shellcheck disable=SC2086
        unshare -r -m $PIDNS bash -c 'LD_LIBRARY_PATH="$1" bash "$2"' bash "$LIBS" "$1"
    else
        LD_LIBRARY_PATH="$LIBS" bash "$1"
    fi
}
