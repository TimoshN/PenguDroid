# Experimental Aurora OS / AArch64 port

This tree contains an experimental Aurora OS / AArch64 port. The ARM64 ART VM,
NewPipe's Application, a minimal View Activity, and a Jetpack Compose Activity
initialize under QEMU. Both fixtures render through HWUI/EGL and present through
shared memory in the headless test. Compose button clicks and text input also
update the rendered UI. On a physical Dialog-S the same Compose Activity renders
into a visible Lipstick `wl_shell` window, and real Wayland/audb pointer input
changes its button counter. Vulkan has not been tested.

The `aurora-qt` branch adds an alternative presentation path where a
Silica (Qt/QML) application owns the visible window and imports each guest
gralloc frame as an EGL-image texture — see
[AURORA_QT_HOST.md](AURORA_QT_HOST.md).

## Implemented in this stage

- The complete Rust workspace, including the Slint GUI, cross-checks for
  `aarch64-unknown-linux-gnu`.
- Release binaries and shim libraries cross-link against an Aurora AArch64
  sysroot. The resulting CLI runs under QEMU with that sysroot.
- `tools/prepare-android17.py --arch arm64` downloads/validates the pinned ARM64
  Android 17 GSI and prepares `android17-arm64`; x86_64 remains the default.
- Runtime inspection recognizes `framework/arm64` and AArch64 ART ELF files.
  Cross-architecture execution is rejected rather than attempted accidentally.
- APK native-library selection uses the host ABI (`arm64-v8a` on AArch64), and
  Android CPU properties match the host runtime architecture.
- `tools/build-aurora-rpm.sh` creates an unsigned AArch64 RPM without AppImage,
  FUSE, a bundled Android image, Python, or Berberis.
- GUI, CLI, and daemon share one multi-call executable. Its CLI mode and daemon
  start/status/stop lifecycle have also been exercised under QEMU.
- An AArch64 NativeActivity fixture completes its lifecycle and render loop
  under QEMU, including EGL initialization and shared-memory presentation.
- A pinned Android 17 ARM64 GSI has been prepared offline. ARM64 `libart.so`
  loads, `JNI_CreateJavaVM` returns `JNI_OK`, and the framework native groups
  register successfully.
- AArch64 Bionic jump buffers, 16-byte `sem_t`, and 40-byte `pthread_mutex_t`
  are translated without writing glibc's larger objects into guest memory.
  Condition waits use the corresponding host mutex, including recursive and
  error-checking static initializers. This fixed the former heap corruption.
- NewPipe now completes `handleBindApplication`: its `App` class, ACRA,
  Room/WorkManager, resources, and main Looper initialize. Its MainActivity
  reaches creation but currently stops in the native skia/png path; this is a
  separate failure from the completed framework bind.
- `fixtures/simple-activity` builds a dependency-free Java APK with one
  `TextView`. On AArch64 the framework's `performLaunchActivity` is used
  directly because the full `handleLaunchActivity` prefix stalls. The fixture
  reaches `onCreate`, content-view installation, `onResume`, and
  `onAttachedToWindow`, creates a valid BLAST surface, completes the first
  `ViewRootImpl` traversal, and presents EGL frames with `PresentShm`. Three
  timed text/background updates produce four swaps and distinct rendered frames
  in both 720x1280 and 1280x720. `PENGUDROID_DUMP_FRAME_AT=0` or
  `PENGUDROID_DUMP_FRAME_EVERY=1` verifies the actual pixels.
- `fixtures/compose-activity` builds a multi-dex AndroidX/Jetpack Compose APK
  with a Material 3 text field and button. Under AArch64 QEMU it completes the
  Activity lifecycle and renders through EGL. A synthetic button tap changes its
  counter, and synthetic key input updates both the field and its reflected
  text; the resulting pixels have been checked.
- A physical Dialog-S (Aurora 5.2.1.200, AArch64) was exercised through audb.
  A separately signed test package with package-owned prepared ART libraries
  reaches `JNI_OK`, native registration, Compose `onCreate/onResume`, BLAST and
  the main Looper. The Hybris loader recursion is fixed by loading host EGL and
  GLES into one `dlmopen` namespace; generated AArch64 tail-call forwarders
  expose the host GLES API to HWUI. Hosted display/timestamp/vsync entry points
  avoid mixing the two Android binder stacks on RenderThread.
- Lipstick does not provide `xdg_wm_base`; the daemon now falls back to its
  `wl_shell` v1. Compose is visibly rendered at 1080x2460 through `PresentShm`,
  survives continuous frames, and an `audb tap` increments the button counter.
  Verified screenshots are `target/aurora/device-compose-wl-shell.png`,
  `target/aurora/device-compose-audb-input.png`, and the pixel dump
  `target/aurora/device-compose-interactive.png`.
- MAX 26.40.1 (`ru.oneme.app`, `one.me.android.MainActivity`) also runs on the
  phone from the original, unmodified APK. Its vendor manifest explicitly sets
  `android:enabled="false"` on DpsInitProvider; the manifest parser now honours
  that flag instead of incorrectly invoking the disabled provider. The earlier
  no-DPS diagnostic copy is no longer needed for startup.
  `PENGUDROID_NATIVE_LIB_DIR` supports an exec-capable package-owned library
  directory, and a typed `InstallSourceInfo` reply fixed its PackageManager
  failure. Bionic condition variables now use aligned host objects: their size
  already matched glibc, but Bionic's 4-byte alignment caused BUS_ADRALN in
  RenderScript helpers on AArch64. Host libpng16's 312-byte jmpbuf capacity is
  adapted from the guest's 256-byte PNG size while non-local jumps still use
  the Bionic longjmp boundary. MAX renders its login screen through EGL/wl_shell,
  survives thousands of presents, and an `audb tap` on the country flag opens
  the interactive country selector. Screenshots: `max-visible-fixed.png` and
  `max-country-selector.png` under `target/aurora/`.
- Host and guest pthread ABIs are separated by ELF symbol version on AArch64.
  Unversioned/default-`LIBC` Android calls use Bionic translation, while host
  Mesa/GLVND/LLVM `GLIBC_2.17`/`2.30`/`2.34` calls go directly to glibc. This fixes the
  former RenderThread deadlock in host LLVM during `eglInitialize`.

## ARMv7hl bring-up (development only)

`tools/build-aurora-rpm.sh --arch armv7hl` builds the same workspace for
`armv7-unknown-linux-gnueabihf` without changing the default AArch64 build.
The pinned ARM64 GSI is multilib: `--arch arm` validates and selects its
32-bit `lib/` and `framework/arm/` view as `android17-arm`; no separate GSI is
downloaded. ARM32 support includes Bionic jump buffers, stat and pthread
layouts, signal sets/actions, mmap2 offsets, Hybris pthread keys, and explicit
softfp-to-hard-float GLES/libm boundaries.

On ARMv7, glibc's startup code pops `argc` and overwrites that word with
`stack_end`. Native libraries walking the initial argument and environment
vectors from the Linux stack base then see a pointer instead of a count.
Both runtime executables wrap the call to `__libc_start_main` on armhf:
when the arguments overlap, they move the three stack arguments down by
eight bytes and restore the count, preserving the original argv and auxv.
AArch64 passes stack_end in a register and uses its stock entry point.
With `PENGUDROID_AURORA_SDK` set, run
`bash crates/pengudroid-cli/tests/initial_stack.sh` to check both SDK loaders.

On the ARMv7hl test device, the development MAX RPM now
reaches a pixel-verified interactive login UI after a cold phone reboot. The
ordinary APM/desktop launch needs no device-global `setprop`: gleshim logs
`configured Hybris SDR properties before host EGL`, and ART/EGL continue through
activity creation. The initial ARM32 touch path produced correct host
coordinates but garbage inside Android's `MotionEvent`: JNI `SetFloatField` was
being called with the host hard-float convention while Android ARM32 uses
AAPCS softfp. ARM32 wrappers now pass/return float bits in the softfp core
registers for `SetFloatField`, `GetFloatField` and `CallFloatMethodA`. Real
physical DOWN/UP events retain their coordinates and open the country selector,
not merely the host-assisted editor focus. Evidence:
`target/aurora/armv7hl/reboot-softfp-fix-country.png` and
`target/aurora/armv7hl/reboot-softfp-physical-final.log`. ARMv7hl packages remain
development artifacts; this does not claim complete MAX authentication or
compatibility with every application.

`tools/build-aurora-maxnext-armv7hl.sh --release N [--apk FILE]` assembles the
development MAX package for these phones from the same pieces as the AArch64
build: the ARMv7hl binaries, the `android17-armv7` runtime installed as
`runtime/android17-arm` (the name `runtime::RUNTIME_DIR` looks for; the legacy
tree under `~/Documents` is on a noexec mount and aborts ART when a public
library is preloaded from it), the AArch64 MAX/ART closure taken from the
32-bit view of the multilib GSI and de-bionic'd, the Conscrypt BoringSSL pair
cross-built for the host glibc (`tools/build-aurora-host-boringssl.sh --arch
armv7hl`), and the APK. The APK must carry `armeabi-v7a` libraries — the
arm64 APK has none; the default is `~/max_app_armv7.apk`. Differences from
AArch64 that matter: `libaaudio.so` and `libOpenSLES.so` are the shim (Android's
own need AudioFlinger and `libaaudio.so` is a public library preloaded at VM
start), `libwebviewchromium_plat_support.so` comes from the GSI because the
32-bit APK does not ship it, and four libraries of the arm64 closure do not
exist in 32 bits (`libnetworkstats`, `libservice-connectivity`,
`libservice-thread-jni`, `libservice-wifi-jni`). The result is about 240 MB;
`audb package install` rejects the `armv7hl`/`arm` alias, so push it and call
APM as shown below.

The APK is ahead-of-time compiled for arm by
`tools/aot-compile-apk.sh --arch arm` (`PENGUDROID_AOT=0` skips it,
`PENGUDROID_AOT_ODEX=DIR` installs an existing output): the 32-bit
`dex2oat32` of the multilib GSI runs through Android's `linker` under
`qemu-arm-static`, imageless like the runtime, with the same per-element
class loader contexts as on arm64, and lands in `apps/oat/arm/<APK stem>/`
(`apk::precompiled_odex_dir` follows the ISA). Two things are specific to the
32-bit tool: Bionic's 32-bit `pthread_mutex_t` keeps the owning pid in 16
bits and the host numbers its processes far above 65535, so the compile runs
in a private PID namespace (`unshare -r -m -f -p --mount-proc`, required for
`--arch arm`); and with twelve compiler threads the larger DEX files died with
nested fatal signals inside ART's own fault handler under the emulator, so arm
compiles single-threaded by default (`PENGUDROID_AOT_JOBS`): 37 + 50 + 27 s
for MAX's three DEX files, 80 MB of odex/vdex. On `.50` ART reports all three
odex `kOatUpToDate` for the application's class loader (the app's own
secondary loader over `classes.dex`, parent the application loader, gets
`kOatContextOutOfDate` as expected). Cold start to the resumed activity fell
from 42.6 to 32.8 s: binding the application 8.4 → 3.5 s, building the
application info 4.3 → 2.0 s, creating the activity 3.5 → 1.7 s, loading the
activity class 1.1 → 0.13 s. What remains is the imageless boot class path
(`JNI_CreateJavaVM` 11 s cold, 3.2 s warm) and, on the first launch only, the
8.9 s unpack of the DEX files; a warm launch with the odex reaches the resumed
activity in 15.2 s.

### Guest pthread key isolation

On ARMv7 and AArch64 `libpengudroid_shim.so` isolates Android pthread keys by
default when the launcher sets `PENGUDROID_HYBRIS_BIONIC_PRELOAD=1`. Override
with `PENGUDROID_GUEST_TLS=1` or `0` in the prefix's `pengudroid.env` before
launch. Restart the guest to change modes. This is separate from EGL fence
support and does not isolate compiler TLS, change the CPU thread pointer or
replace the host pthread implementation.

Android's unversioned and `LIBC` pthread key imports use a 256-entry key
space with Bionic's allocated bit. Each thread holds its own values. A key
generation invalidates stale values on deletion. One glibc key schedules
destructor passes without storing a guest pointer. Host `GLIBC_*` calls and
Hybris' versioned bridge bindings remain with glibc. The graphics shim asks
the loaded preload whether isolation is active; if so it skips **all** legacy
Binder, HIDL and EGL key rewrites, including their offset probes. Expect
`isolated guest pthread TLS; skipping Binder/HIDL/EGL rekey` in the launch log.
The older workarounds below describe legacy mode.

Run the real preload ABI test with an ARMv7 release shim (use the corresponding
compiler, emulator, sysroot and target for AArch64):

```sh
src=crates/pengudroid-shim/tests/pthread_tls.c
shim="$PWD/target/armv7-unknown-linux-gnueabihf/release/libpengudroid_shim.so"
tmp=$(mktemp -d)
arm-linux-gnueabihf-gcc -DGUEST -shared -fPIC -nostdlib "$src" -o "$tmp/guest.so"
arm-linux-gnueabihf-gcc "$src" -o "$tmp/host" -pthread -ldl
for mode in 1 0; do
    qemu-arm-static -L /usr/arm-linux-gnueabihf -E LD_PRELOAD="$shim" \
        -E PENGUDROID_HYBRIS_BIONIC_PRELOAD=1 -E PENGUDROID_GUEST_TLS="$mode" \
        "$tmp/host" "$tmp/guest.so" "$mode"
done
```

### Hybris pthread preload

The launcher enables the Bionic pthread preload for packaged ARMv7 and
AArch64 apps on Hybris when both bridge libraries are installed. Bionic's ARM32
`pthread_getspecific` reads its TLS slot through the thread pointer, which is
meaningless on a glibc thread: the gleshim's asynchronous presenter (a plain
Rust thread that calls `eglClientWaitSyncKHR` and `eglDestroySyncKHR`) died at
its first EGL call in `android::egl_tls_t::getError+30` with `tls = 0x1`, while
the same package rendered and reached the login screen on AArch64. With
`PENGUDROID_HYBRIS_BIONIC_PRELOAD=1` (`0` restores the plain bridge) every
pthread key operation in Hybris' namespace reaches base glibc
through the relocation hooks, and the launcher puts the droid-hybris system
directories and the package library directory on `HYBRIS_LD_LIBRARY_PATH`
itself (the preload is only loaded when the package library directory is on
it; the system directories must come first, or Hybris picks up the gleshim's
`libEGL.so` as the vendor driver and RenderThread jumps to a null pointer).
Release 477 on `.50` (MT6762, eight Cortex-A53, so nothing to pin to) draws its
first frame, presents through `android_wlegl`, reaches the login screen about
38 s after launch (interpreter and JIT only, no odex) and stays up.

Hosted ART launches log one `runtime-env` line before application binding:
whether the host process runs as UID 0, and the guest's `ro.debuggable`,
`ro.secure`, and `ro.build.tags` values. This read-only report does not call
app-specific root checks and is not an integrity verdict. Disable it in the
app's `pengudroid.env` with `PENGUDROID_ENV_DIAGNOSTICS=0`.

## Build

Requirements on the build host:

- Rust toolchain 1.93 with the `aarch64-unknown-linux-gnu` standard library;
- `aarch64-linux-gnu-gcc` and `aarch64-linux-gnu-ar`;
- `rpmbuild`;
- an Aurora Platform SDK AArch64 target (automatically discovered below
  `~/AuroraPlatformSDK-*`), or an explicit `--sysroot`;
- `ffmpeg` is optional and only generates the four launcher icon sizes.

```sh
rustup target add --toolchain 1.93 aarch64-unknown-linux-gnu
tools/build-aurora-rpm.sh
```

To select a particular SDK target:

```sh
tools/build-aurora-rpm.sh \
  --sysroot "$HOME/AuroraPlatformSDK-5.2.0.180/targets/AuroraOS-5.2.0.180-base-aarch64"
```

The RPM is written under:

```text
target/aurora/rpm/RPMS/aarch64/
```

It is unsigned. Use Aurora's normal signing flow before installation. Basic
QEMU smoke testing on the build host:

```sh
SYSROOT="$HOME/AuroraPlatformSDK-5.2.0.180/targets/AuroraOS-5.2.0.180-base-aarch64"
qemu-aarch64-static -L "$SYSROOT" \
  target/aarch64-unknown-linux-gnu/release/pengudroid --version
```

## Package an existing APK as an Aurora application

The following flow creates a standalone development application RPM. It keeps
the input APK unchanged and uses the same multi-call executable for the GUI,
CLI and daemon. Replace the example package/application names with your own.
The Android package ID inside the APK and the Aurora RPM package name are
separate identifiers.

Requirements in addition to the ordinary build requirements:

- an APK containing `arm64-v8a` native libraries for AArch64 or
  `armeabi-v7a` libraries for ARMv7, unless it is DEX-only;
- `rpmbuild` and an Aurora PSDK signing key/certificate;
- for a self-contained data-only runtime package, the matching minimized
  runtime archive and a complete prepared executable ART library directory.

### 1. Select the package and architecture

```sh
export PKG=org.example.myandroidapp
export APP_NAME=MyAndroidApp
export APK_NAME=MyAndroidApp.apk
export APK="$PWD/MyAndroidApp.apk"
export ARCH=aarch64                 # or armv7hl

# For ARMv7, install the matching Rust standard library and use
# arm-linux-gnueabihf-gcc/ar in addition to the AArch64 tools:
#   rustup target add --toolchain 1.93 armv7-unknown-linux-gnueabihf

export PENGUDROID_AURORA_PACKAGE="$PKG"
tools/build-aurora-rpm.sh --arch "$ARCH" --no-rpm

case "$ARCH" in
  aarch64)
    TRIPLE=aarch64-unknown-linux-gnu
    RPM_TARGET=aarch64-linux
    RUNTIME_NAME=android17-arm64
    STAGE="$PWD/target/aurora/package/pengudroid-aurora"
    ;;
  armv7hl)
    TRIPLE=armv7-unknown-linux-gnueabihf
    RPM_TARGET=armv7hl-linux
    RUNTIME_NAME=android17-arm
    STAGE="$PWD/target/aurora/armv7hl/package/pengudroid-aurora"
    ;;
esac
WORK="$PWD/target/aurora/custom-apk-rpm-$ARCH"
mkdir -p "$WORK/rpm/SOURCES" "$WORK/rpm/BUILD"
```

`--no-rpm` is intentional: it creates the architecture-specific staging tree,
so the APK and desktop resources can be added before the final RPM is made.
Do not build the two architectures into the same staging tree.

### 2. Add the original APK, desktop entry and icon

```sh
install -Dm0644 "$APK" \
  "$STAGE/usr/share/$PKG/apps/$APK_NAME"

# The input and packaged APK must remain byte-identical.
sha256sum "$APK" "$STAGE/usr/share/$PKG/apps/$APK_NAME"

cat > "$STAGE/usr/share/applications/$PKG.desktop" <<EOF
[Desktop Entry]
Type=Application
X-Nemo-Application-Type=silica-qt5
Name=$APP_NAME
Comment=Android application hosted by PenguDroid
Exec=$PKG --cli launch $APK_NAME --backend art --log $APP_NAME.launch.log
Icon=$PKG
Terminal=false
Categories=Utility;System;
MimeType=application/vnd.android.package-archive;
X-Nemo-Single-Instance=yes

[X-Application]
Permissions=Internet;Audio;Downloads;Documents
OrganizationName=$PKG
ApplicationName=$APP_NAME

[X-Aurora-Application]
Orientation=All
IconMode=Scale
EOF
```

Replace the generated fallback icon at every existing size with the desired
PNG. For example:

```sh
ICON="$PWD/MyAndroidApp.png"
find "$STAGE/usr/share/icons/hicolor" -type f -name "$PKG.png" \
  -exec install -m0644 "$ICON" '{}' \;
```

### 3. Choose external or packaged runtime provisioning

**External runtime:** no additional package files are required. Provision the
matching full runtime on the device before launch:

```text
/home/defaultuser/Documents/PenguDroid/runtime/android17-arm64   # AArch64
/home/defaultuser/Documents/PenguDroid/runtime/android17-arm     # ARMv7
```

**Self-contained development package:** add the matching data-only archive and
prepared executable libraries. For the minimized trees produced for this
project the archive names are:

```text
android_runtime/android17-aarch64.tar.gz
android_runtime/android17-armv7.tar.gz
```

For example, for AArch64:

```sh
RUNTIME_ARCHIVE="$PWD/android_runtime/android17-aarch64.tar.gz"
PREPARED_LIBS="$PWD/target/aurora/prepared-arm64-libs"

# ARMv7 instead uses android17-armv7.tar.gz, android17-arm and an ARM32
# PREPARED_LIBS directory. Never reuse AArch64 libraries for ARMv7.
test -f "$PREPARED_LIBS/libart.so"
install -Dm0644 "$RUNTIME_ARCHIVE" \
  "$STAGE/usr/share/$PKG/runtime/$RUNTIME_NAME.tar.gz"
cp -a "$PREPARED_LIBS/." "$STAGE/usr/share/$PKG/lib/"
```

A data-only archive has `"data_only": true` and intentionally contains no
executable `libart.so`. At launch the package supplies
`PENGUDROID_ART_LIBS=/opt/app/<package>/current/data/lib`; native code therefore
loads from package-owned executable storage while Documents remains `noexec`.
Use a complete known prepared set, not only a recursive `DT_NEEDED` closure:
ART and applications also load libraries through `dlopen`/JNI (for example,
`libstats_jni.so`).

If prepared libraries were copied from an older package, restore the newly
built shims afterwards:

```sh
ARTIFACTS="$PWD/target/$TRIPLE/release"
for library in libpengudroid_shim.so libpengudroid_gleshim.so \
               libpengudroid_hybris_pthread.so libpengudroid_hybris_pthread_bionic.so libpengudroid_vkshim.so; do
  install -m0644 "$ARTIFACTS/$library" "$STAGE/usr/share/$PKG/lib/$library"
done
install -m0644 "$STAGE/usr/share/$PKG/lib/libpengudroid_gleshim.so" \
  "$STAGE/usr/share/$PKG/lib/libEGL.so"
```

For WebView, retain the original signed `webview.apk` inside the runtime
archive. Do not remove or replace native entries in that APK. If its provider
libraries are supplied separately, place the matching prepared payload under
`usr/share/$PKG/lib/<android-application-package>/`; this lets the provider
load native code from `/opt/app` without modifying the signed APK.

### 4. Build the RPM

Create an application-specific spec from the development template and replace
its package ID. Increase `Release` on every rebuild; APM rejects downgrades.

```sh
install -m0644 rpm/aurora/pengudroid.spec "$WORK/app.spec"
sed -i "s/io.github.denizomer10.MaxNext/$PKG/g" "$WORK/app.spec"

tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
  -C "$(dirname "$STAGE")" \
  -czf "$WORK/rpm/SOURCES/pengudroid-aurora.tar.gz" pengudroid-aurora

rpmbuild -bb "$WORK/app.spec" \
  --target "$RPM_TARGET" \
  --define "_topdir $WORK/rpm" \
  --define "_builddir $WORK/rpm/BUILD"

RPM="$WORK/rpm/RPMS/$ARCH/$PKG-0.2.1-1.aurora.$ARCH.rpm"
ls -lh "$RPM"
```

### 5. Sign, install and launch

Sign with the regular development certificate through the installed PSDK:

```sh
PSDK_CHROOT=$(echo "$HOME"/AuroraPlatformSDK-*/sdks/aurora_psdk/sdk-chroot)
"$PSDK_CHROOT" rpmsign-external sign --force \
  --key="$HOME/.aurora-cli/keys/regular_key.pem" \
  --cert="$HOME/.aurora-cli/keys/regular_cert.pem" \
  "$RPM"
sha256sum "$RPM"
```

For a matching device architecture, the audb installer uses `ru.omp.APM` and
waits for the new version to register:

```sh
audb -d phone package install "$RPM" --timeout 900 --command-timeout 1200
audb -d phone launch "$PKG"
```

Some ARMv7 devices report RPM architecture `arm` while the build is named
`armv7hl`; audb's local string comparison rejects that alias before APM. To
use APM directly with a long installation timeout:

```sh
audb -d phone push "$RPM" /tmp/myandroidapp.rpm --command-timeout 600
ssh defaultuser@<device-ip> \
  'gdbus call --system --timeout 1400 \
   --dest ru.omp.APM --object-path /ru/omp/APM \
   --method ru.omp.APM.Install /tmp/myandroidapp.rpm "{}"'
audb -d phone launch "$PKG"
```

The launch log is written below the application's cache directory using the
name from the desktop entry. Run `audb app list-running`, inspect that log and
verify actual pixels/UI lifetime; `JNI_OK` alone is not application validation.
APK compatibility, WebView, media and store/regular validation still need to be
checked separately for every application and target device.

### PenguDroid Packager: building these packages on the device

[`docs/PACKAGER.md`](PACKAGER.md) documents `io.github.denizomer10.PenguDroidPackager`,
a standalone Silica application (Qt/C++/QML) that performs the whole flow above
on the phone: it reads an APK, de-bionic's its native libraries with the bundled
multi-call binary, writes the RPM itself (cpio/gzip payload, SHA-256 file
digests, signature header), signs it with the bundled Platform SDK
`rpmsign-external` and the regular test key, leaves a signed, APM-accepted
package in `~/Documents/PenguDroid/<application name>/` and hands it to the
system installer. `tools/build-aurora-packager.sh`
builds the application RPM. The template binary it ships is compiled without a
package-specific library directory; the runtime derives
`/usr/share/<package>/lib` (and the per-user directories) from the executable
name instead, so one binary serves every generated package.

### PSB Mobile against the minimized runtime (AArch64 and ARMv7hl)

`tools/build-aurora-psb.sh` packages `io.github.denizomer10.PsbMobile` from
start to finish for one or both architectures, using the minimized data-only
Android 17 runtime instead of an externally provisioned full runtime:

```sh
tools/build-aurora-psb.sh --arch all --release 2
# --apk FILE      use another APK (default: the documented no-DGis copy,
#                 target/aurora/psbmobile-nodgis.apk)
# --pack-only     reuse an already assembled staging tree
# --skip-build    reuse existing cross-compiled binaries
# --no-sign       leave the RPM unsigned
```

For each architecture the script:

1. regenerates the minimized runtime with
   `tools/prepare-aurora-minimal-runtime.sh` (`arm64` or `arm`);
2. cross-builds the multi-call executable and shims with
   `tools/build-aurora-rpm.sh --arch ... --no-rpm`;
3. installs the APK unchanged under `usr/share/<pkg>/apps/` and its native
   libraries for the package's ABI under `usr/share/<pkg>/lib/logo.com.mbanking/`;
4. rebuilds the prepared library set from the pinned GSI with the host build's
   `de-bionic` (Android symbol versions stripped, packed relocations expanded),
   skipping the shim sonames, then overlays the freshly built shims plus
   `libEGL.so` (gleshim), `libaaudio.so` and `libOpenSLES.so` (shim);
5. copies the minimized runtime tree to `usr/share/<pkg>/runtime/android17-*`,
   which the launcher uses in place — nothing is extracted on first launch;
6. packs, signs with the regular PSDK certificate and prints the SHA-256.

Because a data-only runtime carries no executable libraries, the package-owned
library directory is mandatory: the launcher exports
`PENGUDROID_ART_LIBS=/opt/app/<pkg>/current/data/lib` and
`PENGUDROID_NATIVE_LIB_DIR=/opt/app/<pkg>/current/data/lib/logo.com.mbanking`
for it, and `Documents` stays non-executable. The ARM32 library set is taken
from the same pinned multilib GSI (`system/lib`, `apex/*/lib`), never from the
AArch64 set.

Build outputs:

```text
target/aurora/psb-rpm/rpm/RPMS/aarch64/
target/aurora/armv7hl/psb-rpm/rpm/RPMS/armv7hl/
```

Verified on the build host (2026-11-29, Release `2.aurora`): both RPMs build
and sign, the packaged APK is byte-identical to the input
(`f097652c…9698`), `libart.so` and the ABI-specific app libraries are present
in the package library directory, the runtime tree contains
`system/framework/framework.jar` and no `services.jar`/`boot.art`, and both
`usr/bin/<pkg> --version` binaries run under `qemu-aarch64`/`qemu-arm` with the
Aurora 5.2.0.180 sysroot. The runtime checker still reports the boot image as
missing, which is expected: the minimal runtime is imageless.
Neither package has been installed or launched on a device from this build;
the Dialog-S and ARMv7 test phones were offline, and PSB's DGis blocker and the
absence of a completed login flow are unchanged.

## Prepare the ARM64 Android runtime

Preparation currently stays on the development host because it needs Python,
`debugfs`, `fsck.erofs`, and at least 12 GiB free space. Review Google's GSI
license before obtaining the image. The regular runtime-free RPM does not
redistribute it; a self-contained development package requires the appropriate
redistribution rights for every bundled runtime file.

```sh
python3 tools/prepare-android17.py --arch arm64 --download --cache
```

The verified tree is placed at
`$XDG_CACHE_HOME/pengudroid/runtime/android17-arm64`, or under
`~/.cache/pengudroid/runtime/android17-arm64`. For an on-device experiment it
must be transferred to the equivalent application-accessible location or
selected explicitly with `PENGUDROID_SYSROOT`. A packaged data-only archive is
provisioned on device by the launcher's internal Rust extractor; preparing and
minimizing that archive remains a host-side operation.

Inspect a prepared tree with an AArch64 build:

```sh
pengudroid sysroot /path/to/sysroot-android17-arm64
```

## NativeActivity and graphics

The existing `fixtures/native-game` has been built for AArch64 and run through
the multi-call executable under QEMU. Its activity creation, EGL setup, frame
production, and clean shutdown pass. Set `PENGUDROID_FORCE_SHM=1` on drivers
where dma-buf export is broken or unavailable: the GLES shim then reads the
current FBO and uses the daemon's `PresentShm` protocol instead of
`PresentDmabuf`. This is an explicit CPU fallback; the default zero-copy path
is unchanged.

QEMU's test-only Mesa 23.2 surfaceless driver crashes inside
`eglExportDMABUFImageMESA`, so SHM was required for this smoke test. The test
Mesa packages live under `target/` and are **not included in the RPM**. Hardware
EGL/GBM/dma-buf behavior still has to be checked on each real device.

## RPM validation status

Run:

```sh
aurora-cli psdk --validate "$PWD/target/aurora/rpm/RPMS/aarch64/io.github.denizomer10.PenguDroid-0.2.1-1.aurora.aarch64.rpm"
```

The PSDK 5.2.0.180 validator was run directly in a `bwrap` PSDK/target mount
namespace (the `aurora-cli` wrapper can return zero even when `sb2` rejects its
target). Its current `harbour` suite still returns **FAILED** for the regular
package: the pre-existing package name, `1.aurora` release and APK MimeType
`Provides` do not match that suite. The combined development package also
reports the bundled Android libraries' link/location errors. The desktop entry
itself passes the relevant sandbox check; in particular, a bare
`launch MaxNext.apk` removed the former hardcoded `/home/defaultuser` error.
These suite results must not be reported as successful validation. The signed
combined test RPM is nevertheless accepted by the device's APM profile.
Full logs are kept under `/tmp/maxnext-*-rpmvalidation.log`.

The single executable accepts ordinary CLI arguments, `--cli ...`, and the
hidden `__daemon` entry point. Only private `.so` files remain in its library
directory. The launcher currently declares `X-Nemo-Application-Type=silica-qt5`
for Lipstick compatibility even though the manager itself is not QML/Silica.

## Device provisioning notes

Aurora denies executable mappings for pushed user libraries, and its home mount
is `noexec`. `PENGUDROID_ART_LIBS=/absolute/package/lib` lets `art-test` reuse a
read-only, already de-bionic'd library directory containing `libart.so` instead
of copying libraries into an unexecutable scratch directory. For an APK's own
native code, `PENGUDROID_NATIVE_LIB_DIR=/absolute/package/lib` similarly selects
an exec-capable directory; its ARM64 libraries still need de-bionic/version
processing. APK files used as
DEX classpaths must be read-only (`chmod 0444`), otherwise ART aborts with
`Writable dex file ... is not allowed`.

`PENGUDROID_EGL_ONLY=1` omits vkshim and host Vulkan from `LD_PRELOAD`.
`PENGUDROID_LAZY_HOST_GL=1` and `PENGUDROID_HOST_GL_NAMESPACE=1` remain explicit
diagnostic switches. On Aurora they are no longer required: Hybris detection
automatically selects isolated host GL and lazy loading. SurfaceFlinger's SDR
properties are set through libhybris-common, and HWUI's optional disk shader
cache is disabled on this path. The usual non-isolated QEMU/Mesa render still
passes.

The regular application RPM still contains neither GSI nor the test Mesa stack.
The combined package used for the phone experiment is generated under `target/`
and is not the regular distributable artifact.

## MaxNext desktop launcher on the phone

The desktop entry now executes the multi-call binary as:

```ini
Exec=io.github.denizomer10.MaxNext --cli launch MaxNext.apk --backend art --width 1080 --height 2460 --signature-apk /opt/app/io.github.denizomer10.MaxNext/current/data/apps/MaxOriginal.apk --log MaxNext.launch.log
```

A bare APK name is resolved from the package's read-only
`/opt/app/io.github.denizomer10.PenguDroid/current/data/apps/` directory. The
combined development package supplies the original `MaxNext.apk`, prepared
ART libraries and MAX's processed ARM64 libraries; `~/max_app.apk` is not
changed. PackageManager replies contain the real certificate chain obtained
through Android's ApkSignatureVerifier instead of an empty SigningInfo. An
optional `--signature-apk` remains available for explicitly diagnostic,
modified APK copies, but is not needed for the original MAX package. This also
fixed CallsSdkInitializer.initializeSessionSeed's GetArrayLength(null) abort.
The original APK now logs `skipping disabled provider
ru.trace_flow.dps.internal.DpsInitProvider`, verifies one scheme-3 certificate,
and reaches the interactive login screen without a DPS patch. Evidence:
`target/aurora/maxnext-dps-final.log` and
`target/aurora/maxnext-dps-final.png`. Server acceptance or completion
of phone authentication is not implied. Runtime files for this device test live in
`~/Documents/PenguDroid/runtime/android17-arm64`, accessible through the
existing `Documents` permission. Private prefixes use Aurora's
`~/.local/share/io.github.denizomer10/PenguDroid` and
`~/.cache/io.github.denizomer10/PenguDroid` directories. The launcher log is
written to `/srv/shared/io.github.denizomer10/PenguDroid/cache/MaxNext.launch.log`.

On Hybris/AArch64 the GLES shim loads `libhybris-common.so.1` first and sets
`ro.surface_flinger.has_wide_color_display=false`,
`ro.surface_flinger.has_HDR_display=false`, and
`ro.surface_flinger.use_context_priority=false` **before** loading host
EGL/GLES. The daemon's application-owned property broker carries the same
three defaults, so cold-boot provisioning needs no device-global
`/usr/bin/setprop` and no manual SSH command. This is required because
libEGL's initializer can query configstore immediately; setting the
properties after `dlopen(libEGL)` was too late and caused `Process may not
make oneway calls` on RenderThread. The ordinary non-Hybris/QEMU path is
unchanged.

TrustPhone T1 (MT6771) reaches the same fatal message through a different,
earlier path: host `eglGetDisplay` initializes the Wayland/gralloc wrapper and
makes a synchronous graphics-allocator HIDL query before `eglInitialize`.
Guest Binder TLS separation therefore now runs before host `eglGetDisplay`.
It resolves `android::IPCThreadState::self()` and `selfOrNull()` with `dlsym`,
decodes the accessor's ADRP/LDR (or Thumb literal) sequence to locate private
`gTLS`, and accepts that address only if it is writable and
`pthread_getspecific(old_key)` returns the same object as `selfOrNull()`.
This replaces the guest Binder's per-build ELF offsets on both AArch64 and
ARMv7. On release 184 the MT6771 device logged `separated guest Binder TLS key
2 -> 16 by symbol` and passed EGL/gralloc initialization without the former
RenderThread SIGABRT (`target/aurora/diagnostics-108/symbolic184-trace.log`).
The subsequent WLEGL daemon failure was a separate double-free on this
MediaTek stack: its gralloc import consumes the source `native_handle_t`, so
the daemon now transfers the words with `ManuallyDrop` instead of freeing them
again after import. Release 189 survives the first EGL present and continues
through desktop frames (`target/aurora/diagnostics-108/wlegl-final189.log`).

The isolated Hybris namespace also used to load its own Bionic `libc.so`.
Bionic and glibc independently allocated the same pthread key; on MAX's
`OneVideoRenderT`, Hybris `eglGetError` consequently received Android
libbinder's `IPCThreadState*` as its EGL error record and overwrote `mProcess`
with `EGL_SUCCESS`. A later `flushCommands()` crashed. The development package
loads `libpengudroid_hybris_pthread.so` before `libhybris-common`: its five
Bionic `LIBC` pthread-key/once exports branch to explicitly versioned
`GLIBC_2.34` implementations for callers whose symbol resolution reaches the
bridge. No EGL API is intercepted. This does not guarantee coverage of DSOs
loaded later by Hybris' internal Android linker, so it is not treated as a
replacement for the explicit Binder/Hybris TLS separation.

`PENGUDROID_HYBRIS_TLS_BRIDGE=1` is an opt-in diagnostic that bypasses only the
HIDL rekey and reports allocation-free bridge counters. On the release-163
AArch64 probe, repeated successful gralloc allocations still reported
`create=0 get=0 set=0 once=0`, proving that this particular internal-linker
path bypassed the bridge. The same run worked because guest Binder had already
released the colliding key, but that is not enough evidence to remove the
fallback on other Hybris builds. The default therefore retains the verified
HIDL rekey; ordinary launches never enable the diagnostic bypass. Evidence:
`target/aurora/so-usage/aarch64-163-bridge.log`.

A later release-404 experiment added the freestanding
`libpengudroid_hybris_pthread_bionic.so`, loaded it explicitly through
`hybris_dlopen`, installed the five pthread relocation hooks with
`hybris_set_hook_callback`, and bound them to base-glibc rather than a second
namespace-local glibc. With every legacy rekey disabled, MAX reached Chats and
survived Calls, five menu cycles and video-viewer entry without a fatal signal;
the external-symbol probe returned 0 and real HIDL/gralloc calls reached the
shared counters. The canonical package library directory must be present in
`HYBRIS_LD_LIBRARY_PATH` before linker initialization. See
`crates/pengudroid-hybris-pthread/README.md` and
`target/aurora/tls110-preload404.log`.

The same mechanism was subsequently tested with full PSB Mobile
`0.2.1-406.aurora` RPMs on the ARMv7-userland `.50` and AArch64 `.108` devices.
With the preload active and all legacy rekey disabled, both remained running
and reached `MainNoAuthActivity`; `bionic_preloads=1` and nonzero shared pthread
counters confirmed real Hybris coverage. ARMv7 required Bionic's LP32
`hybris_dlopen` flag values (`RTLD_NOW=0`, `RTLD_GLOBAL=2`) and softfp-compatible
implementations of its case-table and floating-point classification imports.
Evidence: `target/aurora/tls50-psb406.log` and
`target/aurora/tls108-psb406.log`. Reaching an activity did not by itself prove
visual output on ARMv7: the daemon initially dropped early unresolved frames.
Release 410 queues those frames for visibility and recognizes the HWUI/BLAST
alias two pointers apart (+8 on ARM32 rather than LP64's +16), after which
`target/aurora/tls50-psb410.log` records real `android_wlegl` buffer creation
and presentation with layer routing enabled; the interface was then visually
confirmed on `.50`. Those releases kept legacy rekey enabled: these results
do not establish universal coverage across vendor linkers.

The AArch64 MAX launcher also enables the shared pthread allocator. On the
TrustPhone T1 (`.108`), a call teardown faulted at address `0x10` in
`android::IPCThreadState::flushCommands` on `VoipGLRendererT`. Disassembly
shows a null `mProcess` read from the object passed to the Binder TLS
destructor, consistent with the earlier EGL/Binder TLS collision. The
launcher puts the canonical package directory after the vendor `lib64`
directories in `HYBRIS_LD_LIBRARY_PATH` before EGL initializes. Audio
capture and camera settings are unchanged. Release 123 was tested with real
`.110 → .108` audio calls and hang-up from both ends. The same guest process
on `.108` survived and released its PulseAudio capture stream after each
call. See `target/aurora/call-test/108-r123-caller-hangup.log` and
`target/aurora/call-test/108-r123-present-trace.log`.

The caller on `.110` had a separate vsync stall: the call screen stopped
updating and stayed visible after `.108` hung up. In the r124 diagnostic run,
Android's main thread was asleep in `MessageQueue.nativePollOnce`, not stuck
rendering. Sending a DisplayEvent without any input advanced the frozen timer
from `00:08` to `00:18`. After the remote hang-up, a second standalone event
returned the caller to Calls and stopped its PulseAudio capture and playback.
See `target/aurora/call-test/110-r124-pulse-only.log`.

The Binder broker used to publish a delayed vsync and clear its pending flag
in separate steps. A follow-up request after delivery could still see the
old pending flag and be silently coalesced into an event the guest had already
consumed. The r125 fix serializes delivery and clearing that flag against
new requests and paces each connection from its last send. It does not add
periodic pulses or depend on touch. In repeated `.110` → `.108` audio calls
with r125 on the caller, the timer advanced without touch, remote hang-up
returned `.110` to Calls, and both devices released their audio streams without
restarting. See `target/aurora/call-test/110-r125-paced-3-remote-hangup.png`
and the matching `.log` and `.state` files.

Launch the package normally:

```sh
audb launch io.github.denizomer10.PenguDroid
```

Package launches currently disable the unavailable Codec2 service so MAX's
background `MediaCodecList` discovery cannot dereference a null platform store.
The launcher creates one Wayland window immediately and the daemon animates a
loading spinner until ART presents. `PENGUDROID_SURFACE_ID` attaches HWUI to
that surface; attach establishes both present and input channels and transfers
surface ownership from the launcher to the ART process. Real `wl_touch`
down/up events are translated to Android `ACTION_DOWN`/`ACTION_UP`. A tap on the
country control now opens the actual country selector, rather than merely
showing a ripple. A repeated `audb launch` returns `ApplicationAlreadyRunning`
and does not create another daemon/window.

Evidence: `target/aurora/maxnext-loading-early.png` (loading placeholder),
`target/aurora/maxnext-owner-country.png` (real touch navigation), and
`target/aurora/maxnext-owner-input.log` (Wayland touch and Android actions).

## Graphics backends: Linux dma-buf and Hybris gralloc

Both backends are present in the same `libpengudroid_gleshim.so` binary on
AArch64 and ARMv7. Architecture alone does not select a backend. The active
host EGL driver and its runtime capabilities do.

| Property | Linux/Mesa dma-buf | Hybris native gralloc |
| --- | --- | --- |
| Implementation | `crates/pengudroid-gleshim/src/dmabuf.rs` | `crates/pengudroid-gleshim/src/gralloc.rs` |
| Required host API | `eglCreateImageKHR`, `eglDestroyImageKHR`, `eglExportDMABUFImageQueryMESA/EXT`, `eglExportDMABUFImageMESA/EXT` | isolated Hybris EGL/GLES namespace, `libgralloc.so.1`, native-buffer EGLImage and `glEGLImageTargetTexture2DOES` |
| Frame allocation | ordinary FBO texture | linear native BGRA buffer with render/texture/CPU-read usage |
| Export | texture → EGLImage → dma-buf plane 0 | native handle → mmap-able fd; GPU blit/flip where required |
| Daemon message | `Message::PresentDmabuf` | `Message::PresentShm` with `NATIVE_FD_FLAG` |
| Normal CPU readback | none | none |
| Legacy Hybris HIDL TLS workaround | never used | only with guest TLS isolation off and active Hybris gralloc |

The dma-buf path creates an EGLImage for the current FBO texture, queries its
format/modifier/planes, exports plane 0, closes unused plane descriptors and
passes the owned fd to the daemon with `SCM_RIGHTS`. It is intended for an
ordinary Linux/Mesa stack, but the same capability check is also valid for any
other driver that actually implements the export API.

The gralloc path is specific to the active Hybris stack. It resolves
`hybris_gralloc_initialize/allocate/release/deinitialize`, checks the returned
native handle and selects an mmap-able fd for wl_shm. HWUI renders into the
associated EGLImage texture/FBO. On Lipstick, a second native buffer and a GPU
blit provide the required Y-flip; `PENGUDROID_GRALLOC_ASYNC=1` optionally adds
two fenced output buffers. There is no normal `glReadPixels` frame copy.

Selection and fallback rules:

1. The Aurora package launcher requests gralloc on detected Hybris hosts unless
   the user overrides the graphics path.
2. gleshim loads/checks gralloc support and attempts allocation for the actual
   surface. An environment request without a successful allocation does not
   force gralloc presentation: the surface retains an ordinary texture and can
   continue through dma-buf.
3. `PENGUDROID_FORCE_DMABUF=1` excludes gralloc probing, allocation and its
   Hybris HIDL TLS workaround entirely.
4. Missing or failing dma-buf export falls back to explicit SHM readback.
   `PENGUDROID_FORCE_SHM=1` selects that fallback directly unless
   `FORCE_DMABUF` is also set.
5. `PENGUDROID_PROBE_GRALLOC=1` performs only the opt-in 64x64 native-buffer
   capability probe; it does not replace normal presentation.

Binder/Hybris TLS separation is in `hybris_tls.rs` with independent
`hybris_tls/aarch64.rs` and `hybris_tls/arm.rs` layouts. The common dma-buf path
does not call it. ARM never inherits AArch64 offsets or object sizes.

### Hardware bitmaps across EGL contexts

Frame presentation and HWUI bitmap storage are separate. For a single-layer
RGBA_8888 AHardwareBuffer with exactly GPU_SAMPLED_IMAGE usage, HWUI uploads
pixels on one thread and samples them on another. Creating a temporary
texture in the caller's current context cannot provide that storage.

* Linux: import the same DMA-heap fd for both operations.
* Hybris: allocate through host gralloc, clone the handle into a real guest
  GraphicBuffer, and import the original host handle with EGL_NO_CONTEXT.
  The private v2 allocator supports up to 128 opaque handle words (Dialog-S
  uses 3 fds and 76 words). This is not a Qt video frame: the 48-word video
  transport limit and the video zero-copy setting do not control bitmaps.
  Driver incRef/decRef callbacks pin the native client buffer when a texture
  survives its EGLImage.

Hybris gralloc is initialized once per graphics host, shared by window
targets, HWUI bitmaps and video. Release individual handles, not the
allocator, when a surface disappears. On ARMv7 PowerVR an early 1×1 surface
could be released before the real window appeared. Tearing down gralloc at
that point caused later window allocations to return 7 and HWUI to report
`Could not create EGL image` even though the image cache was populated.

A guest handle owns one copy of each vendor fd. Foreign clones are matched
against live copies under the handle registry lock; no additional identity
fds are held. At a 1024-fd soft limit the allocator stops accepting new
GPU-only bitmap requests at 896 open descriptors, leaving headroom for
SQLite, networking and temporary imports. This is a soft guard, not a
change to the process limit. Existing bitmap owners retain their handles.

Both shims must be updated together. CPU-mapped buffers, codec output and
other formats do not opt into this bitmap path.

### Static TLS surplus: host Hybris EGL on the tetris VM

On the tetris Aurora VM, PSB died immediately after the first
`ViewRootImpl` traversal with:

```text
[pengudroid-gleshim] could not dlopen libEGL.so.1
FATAL HWUI: Failed to get EGL_DEFAULT_DISPLAY! err=EGL_NOT_INITIALIZED
FATAL HWUI: assertion failed: mEglDisplay == EGL_NO_DISPLAY
  #05 EglManager::initialize
  #06 RenderThread::requireGlContext
  #07 SkiaOpenGLPipeline::setSurface
```

The abort came from HWUI, not from a bad Android library. A standalone probe
(`dlmopen`/`dlopen` of `/usr/lib/libEGL.so.1` as `defaultuser`) reproduced the
real error:

```text
/opt/libhybris-tetris/lib/libhybris-common.so.1:
    cannot allocate memory in static TLS block
```

Host Hybris is built with an initial-exec TLS segment, and its size is
stack-specific: `/opt/libhybris-tetris` on this VM needs 4240 bytes, while the
Dialog-S build needs 128. glibc's surplus static TLS covers 128 but not 4240, so
a process that already mapped the Android libraries can no longer load the host
EGL, and a process that loads it early (Aurora's own Qt apps, the daemon) can.
`GLIBC_TUNABLES=glibc.rtld.optional_static_tls=8192` already fixed the probe and
the guest; 32768 is used as the shipped default. The launcher now sets that value
in its own environment on detected Hybris hosts, so the daemon and the ART
helper inherit it (`ensure_hybris_static_tls_surplus` in
`crates/pengudroid-cli/src/launcher.rs`). An explicit `GLIBC_TUNABLES` is
extended, not replaced, and the daemon has to be restarted to pick it up.

Verified on the real package replacement binary: with no external tunable, the
launcher, `__daemon`, `art-test` and `__art` all carry the tunable, no
`libEGL`/HWUI failure appears, the daemon's EGL presenter initializes, PSB
reaches `MainNoAuthActivity` and one frame is presented.

A second defect is **not** specific to this VM. With the default WLEGL
presentation the first frame reaches the screen and every later one deadlocks.
`WAYLAND_DEBUG=1` traces from both the tetris VM and Dialog-S show the same
sequence: the daemon's Hybris EGL presentation binds
`android_wlegl` v2 and allocates each output buffer with
`android_wlegl.get_server_buffer_handle` (the compositor allocates the gralloc
buffer and returns 240 handle words, three fds and a `wl_buffer`), then
`wl_surface.attach` + `damage_buffer` + `commit`, then
`guest frames presented through daemon EGL (eglSwapBuffers)`. The traces contain
**zero `wl_buffer.release` events** — not for the attached buffer and not for
the extra buffers the driver pre-allocates. libhybris'
`WaylandNativeWindow::finishSwap` blocks in `wl_display_dispatch_queue` waiting
for exactly that event (gdb: daemon thread inside
`eglSwapBuffers` -> `finishSwap` -> `wl_display_dispatch_queue`), so the second
`eglSwapBuffers` never returns; the daemon stops answering present requests and
the guest's async present times out after 5 s with `async present failed:
gralloc present reply failed: socket i/o error: Resource temporarily
unavailable`, falls back, times out again, and the UI thread reports skipped
frames.

So the incompatibility is buffer *lifecycle*, not gralloc format or import: the
allocation, the `EGLImage` import and the first composite all succeed, and the
compositor never returns the compositor-allocated buffer. The manual transport
(`present_wlegl_buffer`, `android_wlegl.create_buffer` with a client-owned
handle) expects and gets one release per attach. It used to be ARM32-only, with
`eglSwapBuffers` on AArch64; that EGL presenter can therefore present exactly one
frame, which is invisible on a static screen (the Dialog-S PSB welcome screen
needs one frame) and immediate on the tetris VM, whose session asks for more. A
tap in the Dialog-S EGL run reproduced the same two `async present failed`
timeouts.

The manual transport was verified on the tetris VM with the replacement binary and no
environment overrides (`WAYLAND_DEBUG=1`): 22 `wl_surface.attach` and 21
`wl_buffer.release`, four `android_wlegl.create_buffer` allocations, zero
`async present failed` and zero handshake timeouts. That result did not carry
over to Dialog-S. On Dialog-S the client-buffer path attached two/three native
buffers, then Lipstick emitted `wl_surface.leave` and `wl_keyboard.leave`,
reported `UpdateWindowStatus(MaxNext, 0, 0, 0)` and RuntimeManager terminated
the application with SIGTERM. The compositor did not report a Wayland protocol
error. The same package with `PENGUDROID_WLEGL_EGL=1` stayed alive and produced
continuous EGL swaps and releases. EGL is therefore the AArch64 default again;
manual client buffers remain the ARM32 path and an AArch64 opt-in through
`PENGUDROID_WLEGL_CLIENT=1`. The launcher selects `PENGUDROID_WLEGL_BUFFER=0`
for EGL and `1` for manual presentation so the GPU Y-flip is performed exactly
once. Evidence: `target/aurora/maxnext-245-manual-wayland.log`,
`target/aurora/maxnext-246-egl-wayland.log` and
`target/aurora/maxnext-247-default30.png`.

### Per-application in-process broker (release 247)

`pengudroid launch` no longer starts a `__daemon` child. One desktop launcher
owns one Android package, so `crates/pengudroid-cli/src/broker.rs` binds
`<runtime>/pengudroid/<android-package>/daemon.sock` and runs the existing
`Daemon` accept loop in a thread of that launcher. ART, gleshim and the Bionic
shim still use the unchanged control protocol through `PENGUDROID_SOCKET`; only
the broker's process ownership changed. A live externally supplied daemon is
still accepted for `smoke_bundle.py` and other explicit-socket harnesses, which
remain its clients and never shut it down.

SIGTERM/SIGINT use `SA_SIGINFO`: the handler stops the accept loop, the broker
kills its registered guests, and the main thread joins the broker after
removing the loading surface. The reported `si_pid` is namespaced — on Aurora
an externally requested stop normally appears as pid 1 (`firejail`). A clean
RuntimeManager stop removes the per-package socket and leaves no launcher,
`art-test`, `__art` or `__daemon` process. Device evidence: 30-second default
launch with continuous EGL presentation and real touch navigation to Settings,
then stop/relaunch; logs and screenshots are `target/aurora/maxnext-247-*`.

## SHM performance and dma-buf status

`PENGUDROID_PROFILE_SHM=1` reports per-second guest readback, copy and IPC
timings. Before optimization a 1080×2460 MAX frame typically took 39–53 ms:
readback 6 ms, guest copy 10–16 ms, daemon/IPC 22–30 ms (about 17–19 FPS).
Full-frame RGBA `PresentShm` now imports the guest memfd directly as a
`wl_buffer` and retains its fd until `wl_buffer.release`; crop, resize and video
conversion still use the snapshot path. This reduced daemon/IPC to roughly
5–8 ms and the measured frame rate to about 20–24 swaps/s. The installed RPM
was launched through audb and touch still opens the country selector:
`target/aurora/maxnext-direct-shm-country-final2.png`.

The gleshim also tries the ABI-compatible `eglExportDMABUFImage*EXT` entry
points after the MESA ones. This device's Mali/Hybris EGL advertises neither:
`dma_query=false`, `dma_export=false`. Lipstick publishes neither
`zwp_linux_dmabuf_v1` nor legacy `wl_drm`, so the usual dma-buf transport is
unavailable on this device.

A separate native path solves this without CPU readback. The Aurora AArch64
package launcher detects Hybris and enables `PENGUDROID_GRALLOC=1` and
`PENGUDROID_GRALLOC_SHM=1` by default. An explicit `PENGUDROID_FORCE_SHM=1`
selects the readback fallback instead, while `PENGUDROID_FORCE_DMABUF=1`
preserves the ordinary dma-buf attempt. Manual non-package launches can still
set the two gralloc variables themselves. Both backends are compiled into the
same AArch64/ARMv7 gleshim: dma-buf requires the active EGL image/export entry
points, while gralloc additionally requires the active isolated Hybris stack,
`libgralloc.so.1` and native-buffer texture support. A requested gralloc path
is used only after allocation for the surface actually succeeded; otherwise
rendering continues with an ordinary dma-buf-capable texture. `FORCE_DMABUF`
excludes gralloc probing and its TLS workaround entirely. If dma-buf export is
unavailable or fails, SHM remains the compatibility fallback. QEMU and
ordinary Linux behavior is unchanged.

In this mode gleshim allocates a linear BGRA Hybris gralloc buffer with
SW_READ_OFTEN, wraps it as an EGLImage texture, and renders HWUI into its FBO. It selects the mmap-able native fd, converts the
gralloc stride from pixels to bytes, and presents that fd through `wl_shm`.
Lipstick ignores wl_shell buffer transforms, so a second gralloc buffer and
`glBlitFramebuffer` perform the Y-flip entirely on the GPU. The daemon imports
the fd directly as an `Xrgb8888` `wl_buffer` and retains it until release. No
`glReadPixels` or CPU frame copy occurs in this path.

The audb-launched result has correct orientation and colours, reaches about
42 FPS on the tested MAX login screen, and touch opens the country selector.
Evidence: `target/aurora/maxnext-gralloc-flip.png` and
`target/aurora/maxnext-gralloc-zerocopy-country.png`. The standalone desktop
RPM was also launched without any manual graphics environment: it selected
gralloc automatically, rendered the MAX login screen and sustained about
32–34 FPS (`target/aurora/maxnext-default-gralloc.png` and
`target/aurora/maxnext-default-gralloc.log`). Gralloc remains experimental and
specific to the detected Hybris device path; ordinary dma-buf and explicit
readback fallback remain available. Full resolution and vsync are retained.

`PENGUDROID_PROFILE_GRALLOC=1` adds per-second timing. On the measured MAX
login screen the sustained rate is 32–34 FPS: `glFinish` after HWUI takes about
13.0 ms, GPU Y-flip 3.7 ms, fd present/ACK 1.4 ms, and daemon
pool/buffer/commit 0.3–0.4 ms. Guest `eglSwapBuffers` itself takes about 21 ms;
the remaining inter-frame time is outside that function. One-time
allocation/EGLImage/texture setup varies from 1.4 to 14 ms per surface. Full
output: `target/aurora/maxnext-gralloc-profile.log`.

An alternative full-screen GLSL flip is available through
`PENGUDROID_GRALLOC_SHADER_FLIP=1`. It renders correctly but does not improve
performance: blit is about 3.7 ms versus 3.9 ms for the shader, with the same
32–34 FPS. Shader setup takes about 4.6 ms once. Blit therefore remains the
default and fallback. Comparison log: `target/aurora/maxnext-shader-flip-profile.log`.

## Dialog-S frame-rate measurements (release 413)

`target/aurora/fps110/` holds the measurement tooling and evidence of a
frame-rate investigation on Dialog-S (MaxNext 0.2.1-404 to
413, Aurora 5.2.1.200). `fps110-run.sh APP TAG SETTLE [ENV=VALUE ...]` launches
the installed desktop entry through audb with a temporary `pengudroid.env`,
samples the per-thread CPU of the ART process and the launcher, scrolls the
Chats list and copies the new part of the launch log;
`SAMPLE=1` adds a one-second CPU sampler. `chat-run.sh` opens a channel chat
and scrolls it. `build-rpm.sh RELEASE` assembles a MaxNext RPM from the
payload of release 404 plus the freshly cross-built executable and graphics
shim, and `install-rpm.sh RELEASE` installs it through APM.

`PENGUDROID_PROFILE_GRALLOC=1` now reports where RenderThread spends each
`eglSwapBuffers`: `pre` (entry until the FBO rebind), `bind`, `hud` (the opt-in
overlay), `mid`, `slot` (waiting for a presented buffer to be released),
`finish`, `flip` (the copy into the output buffer), `present` (fence, flush
and queue), `pace` (the reserved frame-slot sleep) and the remainder.
`PENGUDROID_PROFILE_EGL=1` adds one line per second from the daemon's EGL
presenter (`make_current`, `import`, `draw`, `swap`) and a histogram of the
compositor's repaint intervals; both variables are forwarded to the in-process
broker. The daemon also logs the window's EGL vendor, version and extensions
under that switch.

Measured on the Chats list (1080x2460, default environment, 58.5 swaps/s):
the main thread uses 50-70% of a core, RenderThread 31%, the Mali backend
14% and the presenter thread 3%. A static list draws no frames at all; the
low per-second values between two swipes are such idle periods, not stalls.

**The meter was part of the measurement.** The in-frame FPS card drew every
glyph pixel with its own scissored `glClear`, about 340 clears per frame. On
this Mali-G68 each clear breaks the guest's render pass: with the meter on,
MAX ran at 46 swaps/s instead of 58.5 and RenderThread's swap grew from 6.5 to
10.5 ms. `pengudroid-gleshim/src/hud.rs` batches backdrop, text and frametime
bars into one `glDrawArrays` through a private program, vertex array and
streaming buffer, querying and restoring every piece of GL state it touches
(program, VAO, array buffer, viewport, scissor, masks and the enabled tests).
The card costs 0.19 ms of CPU per frame now and MAX stays at 58.5 swaps/s with
the meter on. GLES 2 contexts and a rejected program keep the clear path;
`PENGUDROID_HUD_CLEAR=1` selects it explicitly. Evidence:
`target/aurora/fps110/hud.log` (before), `hud-fast.log`, `final-meter.log`.

**Why the guest stops at 58.5.** The presenter thread's loop is
fence wait (2-8 ms) plus the daemon's reply, and libhybris' Wayland window
implements `eglSwapBuffers` with a non-zero swap interval as "block until the
compositor's frame callback for the previous frame has fired". The reply that
releases the guest's output buffer is therefore sent 7-15 ms after the frame
reached the daemon (`swap` in the EGL profile), which serialises the guest to
one compositor repaint per frame. `PENGUDROID_EGL_SWAP_INTERVAL=N` is routed
by libhybris to the current window's `setSwapInterval` (the daemon calls it
while its surface is current; the Android driver's own refusal is ignored).
With 0 the daemon's swap drops to 2.5 ms and the guest reports exactly 60.0
swaps/s with 6 ms of pacer slack. It is not the default: the compositor's
repaint histogram shows 50 skipped repaints per 5 s instead of 14-26, and
fewer repaints in total (253 against 277-286 per 5 s), so more frames are
produced but fewer are displayed. Evidence: `si0.log`, `hist-si0.log`,
`hist-si1.log`.

**Rendering straight into the presented buffers** (`PENGUDROID_GRALLOC_RING=1`)
removes the per-frame full-frame copy. The asynchronous presenter already owns
three full-screen allocations per surface; on the ring the swap queues the
buffer HWUI just rendered behind its fence and makes the next one the
surface's default framebuffer (`ensure_fbo` and `glBindFramebuffer(…, 0)`
follow the current slot; each context gets its own FBO and depth renderbuffer
per slot). A buffer is reused two frames later and at most two frames are
outstanding, so it is never rendered into while the daemon or Lipstick still
read it. Verified for the Chats list and scrolling: correct pixels, `flip`
0.01 ms instead of 0.34 ms on the CPU and one complete frame write less on
the GPU. The compositor cadence of the list is unchanged because the lock-step
above bounds it; popups, video bubbles and other applications have not been
exercised on the ring yet, so it stays opt-in. Evidence: `ring.log`,
`ring-scrolled.png`.

**The frames themselves** are the only witness of what an animation really
showed. `PENGUDROID_FRAME_CAPTURE=<dir>` (gleshim `capture.rs`) notes every
frame RenderThread presents: its number, its time since the first captured
frame and `CLOCK_MONOTONIC` in `<dir>/frames.txt` and a
`[gleshim:capture] frame N at T ms` line in the launch log, on the input
trace's clock. With `PENGUDROID_FRAME_CAPTURE_SCALE` (default 2) it also blits
the frame into a small framebuffer and appends it as RGBA to
`<dir>/frames.rgba`, at about 5 ms per captured frame; `0` keeps only the
times and leaves the pacing untouched. `_COUNT` (60) bounds the capture and
`_TRIGGER` names a file whose existence starts it. The app sandbox sees
`/dev/shm` but not `/run/user/$UID`, so captures go to `/dev/shm/pdframes`.
The launch log reaches the file a few seconds late: read it after stopping the
app, or rely on `frames.txt`.

`tools/frame-rate-chart.py DIR --log LAUNCHLOG` is how often frames came:
per period (idle, the drag between `Down` and `Up`, the 1.5 s of fling after
it) the frames per second, median and worst gap, the frames that came more
than one and more than two refreshes late, and a page (`DIR/rate.html`) with
the gap before every frame and the rolling one-second rate. `tools/frame-capture-sheet.py DIR [--log LAUNCHLOG]`
writes every frame the right way up to `DIR/png/`, a contact sheet
(`DIR/sheet.png`: frame number, gap to the previous frame, share of changed
pixels) and `DIR/frames.mp4` at the real pacing; with the log of
`PENGUDROID_TRACE_INPUT_TIMING=1` it also lists the touch events dispatched
between consecutive frames.

Timing only, through two swipes (release 435): the drag runs at 51 per second
with a 194 ms stall right at `Down` and a p95 of 26 ms; the fling and the
animated rows after it at 58; and a list with nothing animating on screen
draws **no frame at all** — the capture only started at the first touch, and
ended when the second fling reached the top of the list. The "58.5 in idle"
of the earlier runs was the animated "live" badges in view, not a property of
the idle list. Evidence: `target/aurora/fps110/rate-timing/` (`rate.html`),
`rate-timing.log`.

One swipe through the Chats list (release 433, 70 frames at 270x615):
frames #0-#4 are identical before the touch; then no frame at all for 184 ms
while eight `Move` events are dispatched; frame #5 is still the old picture,
the list first moves in frame #9, and through the 450 ms drag every other
frame is a stale copy (#10, #11, #13, #16, #20 have new `Move` events between
them and 0% changed pixels): the main thread delivers a new scroll position
every second vsync. The fling that follows changes every frame (#24-#51,
about 55 new pictures per second); from #53 the app keeps swapping identical
frames for the animated "live" badges. The swap counter reported about 49
per second throughout. Evidence: `target/aurora/fps110/frames-scroll3/`
(`sheet.png`, `frames.mp4`, `png/`) and `frames-scroll3.log`.

**Do touch events queue up?** No. With `PENGUDROID_TRACE_INPUT_TIMING=1`
every single-pointer event prints how long `dispatchInputEvent` took to enqueue
it (0.2 ms; the pipeline runs it later on the main thread), 23-25 `Move` events
arrive per 400 ms swipe — about one per frame — and the drags of eight
consecutive swipes ran at 45-60 frames per second. Two other things cause the
hitches. The recurring ones (34-75 ms, a few per swipe) are the main thread
busy: `PENGUDROID_LATE_FRAME_MS=45` makes the launcher print the main thread's
Java stack *while* no frame has come for that long, and the stacks show
RecyclerView creating and binding the rows that scroll into view (`TextView`
constructors, `Paint.getTextBounds` in `onBoundsChange`, `RecyclerView.onLayout`)
and heavy `syncAndDrawFrame` passes. The first swipe after launch stalls for
120-270 ms with the main thread *idle* in `MessageQueue.nativePollOnce` while
other threads use 1.5 cores — the app waits for something asynchronous before
it starts scrolling, and no traversal is requested meanwhile.
`tools/guest-threads-sampler.py` (python3 exists on the device; copy it to
`/dev/shm`) samples the main thread, RenderThread and the process on
`CLOCK_MONOTONIC`, and `tools/stall-analysis.py LAUNCHLOG SAMPLES` lists each
frame gap of a drag with the threads' CPU and state during it. Evidence:
`target/aurora/fps110/stall4.log`, `stall2.log`.

**Fewer hitches: the main thread on the big cores.** MT6877 is two Cortex-A78
at 2.6 GHz (`cpu_capacity` 1024) and six Cortex-A55 at 2.0 GHz (266). The
scheduler places a thread by its load over the last few hundred
milliseconds, and the main thread of a list drawing 55 frames per second
looks lightly loaded: sampled over eight swipes, it spent 65% of its busy
time on the A55 cores, where the same row work takes about four times as
long. `PENGUDROID_BIG_CORES` (default `auto`) now pins the guest's main
thread to the fastest ARM part read from `/proc/cpuinfo` — the sandbox
refuses `sched_getaffinity` and hides `cpu_capacity` and cpufreq, but allows
`sched_setaffinity` — or to the CPUs listed (`6,7`, `4-7`); `0` leaves
placement to the kernel, nothing is pinned without ARM part numbers, and a
chip of nothing but efficiency cores (the MT6762 of the ARMv7hl phone is eight
Cortex-A53, all alike as far as `/proc/cpuinfo` tells) is left to the kernel
too; the last quarter is only the guess when some parts are unknown. The
TrustPhone T1 at `.108` (MT6771: four Cortex-A73, four Cortex-A53) runs the
same AArch64 RPM as Dialog-S and pins to `[4, 5, 6, 7]`.
Over 32 swipes each: hitches of two refreshes or more fell from 26 to 13 and
the time lost to them from 1306 to 843 ms; RenderThread already ran on the
big cores. The guest process is `__art`, so this is the main thread of
`loop_forever` and nothing else.

What did not help, measured the same way: a third frame in flight
(`PENGUDROID_ASYNC_DEPTH=3`, now slot-aware: a frame waits for its own output
buffer rather than for the second-oldest frame) — no difference, so it stays
opt-in; `PENGUDROID_EGL_SWAP_INTERVAL=0` — the compositor repaints 40-44
times per second instead of 55 and skips 17-20% of refreshes
(`tools/repaint-rate.py`); a framework warm-up — `PENGUDROID_WARMUP` (default
on) formats dates, numbers and `java.time` for the default locale and decodes
a `Uri` on a thread 1.5 s after the first frame, and builds and measures a
`TextView` on the main thread after it (`PENGUDROID_WARMUP_DELAY_MS`); it
removed ICU's 300 ms first-use cost from the stacks but the first swipe still
stalls for 110-150 ms. Three things remain: that first swipe, where the main
thread waits in `syncAndDrawFrame` for RenderThread, which waits for the
compositor's reply (the app itself idles meanwhile); 34-75 ms of RecyclerView
row creation and binding when rows scroll into view, inherent to the app's
Views on this CPU; and pauses where the app waits for its own data.
`tools/hitch-summary.py LAUNCHLOG...` counts the hitches per run.

**The first swipe: HWUI's shader disk cache.** The stall that opened the
first scroll of every launch (110–150 ms, 790 ms in the worst sample) was
sampled natively during the stall (`PENGUDROID_LATE_FRAME_RENDER=1` makes the
late-frame watchdog interrupt RenderThread, the presenter and the main thread
with a signal every 2 ms and print their program counters and frame-pointer
chains; `tools/symbolize-samples.py LAUNCHLOG --summary` resolves them against
the payload, droid-hybris, `/vendor` and the Android 17 sysroot, using the
`.gnu_debugdata` mini symbol tables). Three things made it up: the main thread
inflating rows with framework code that is still interpreted (text layout,
`TextView`, ICU charset registration; the boot class path has no ahead-of-time
code here, see below), RenderThread waiting in `cmpbe_v2_compile_multiple_shaders`
for the GPU driver to compile programs Skia had just produced, and
`ActivityThread` never enabling HWUI's shader disk cache: that happens inside
`if (getPackageManager().getPackagesForUid(uid) != null)`, and the binder
shim did not answer `getPackagesForUid` (API-37 code 20; read from the loaded
`IPackageManager$Stub`, defaulting to 20 because the call comes before the host
reads the field). It now answers with the hosted package, and the cache —
`<data>/device_protected/cache/com.android.skia.shaders_cache`, Skia's SkSL
programs keyed by the GL version string — is written back after the first scroll
and reused by every later launch: `PENGUDROID_SHADER_CACHE=0` disables it again
(the property used to be forced off on Hybris because `ShaderCache` faulted
while hashing the driver identity; that no longer happens on the Dialog-S).
The driver still compiles the GLSL it is handed at link time, so the first
scroll keeps a ~40 ms stall; what went away is the SkSL compilation and the
rest. Over 40 swipes after the cache was warm: hitches of two refreshes or
more 17, none over 64 ms, first swipe 0–40 ms (before: 110–150 ms).

`PENGUDROID_TRACE_COND=1` prints every Bionic condition-variable operation
with CLOCK_MONOTONIC time, thread, object and glibc's `wseq`, `g_refs`,
`g_size`, `wrefs` and `g_signals` words, to line up `DrawFrameTask::postAndWait`
on the main thread with `unblockUiThread` on RenderThread.
`tools/gap-threads.py LAUNCHLOG THREADS` lists the threads that ran during
the largest frame gap of a swipe (`tools/guest-threads-sampler.py` output).
The native sampler only interrupts a thread that is running or in a futex
wait: a signal that reaches a thread inside `epoll_wait` makes the syscall
fail on this kernel, and HWUI treats a failed RenderThread `Looper` poll as
fatal.

**JIT** (`PENGUDROID_ART_JIT=1`) lowers the main thread from 50-70% to 30-40%
in the Chats list. Scrolling a channel chat with images, the per-second rate
never fell below 50 swaps/s with JIT against 21.9 without it. These are
MAX measurements, not guaranteed rates for other apps.

The daemon's presenter no longer clears its back buffer before drawing the
guest texture: the opaque full-screen quad replaces it completely, and its
alpha is forced to 1 because the window is opaque.

## Ahead-of-time compiled DEX (release 431)

`tools/aot-compile-apk.sh APK OUTDIR` compiles an APK's DEX for arm64 on the
build host, and the package ships the result in
`apps/oat/arm64/<APK stem>/` (`000-classes.odex`, `.vdex`, `000-classes2.*`,
...). `tools/build-aurora-maxnext-test.sh` runs it by default
(`PENGUDROID_AOT=0` skips it); about 100 s for MAX's three DEX files with
`speed`, 79 MB of odex. The launcher links the files into the DEX cache it
unpacks (`oat/arm64/` beside the DEX files, where
`OatFileAssistant::DexLocationToOdexFilename` looks). The launcher requests JIT
by default, with or without these files. If present, ART can execute the
precompiled code and JIT the remaining methods. `PENGUDROID_ART_JIT=0` in the
environment or the app prefix's `pengudroid.env` forces the interpreter
(`-Xint`) even with precompiled files. `PENGUDROID_ART_VM_OPTIONS`
adds ART options for diagnostics (`-verbose:oat` shows whether an odex is
`kOatUpToDate` and `executable=1`; `-verbose:signals` the fault handler's work).

Omitting `-Xint` does not guarantee compilation. On KVADRA_T (.119), ART
could create the `jit-cache` memfd but not its shared executable mapping.
On AArch64 the shim now probes that mapping on the new fd before ART commits
to dual views. Only `EACCES` or `EPERM` triggers the fallback. Other memfds
and the host libc entry point are unaffected. ART decides whether it can use
its anonymous single-view cache (temporarily writable during code updates).
No device policy or application permissions are changed.

RuStore Android 1117100-8 on .119, without odex: the shim reported errno 13
and requested the fallback. The process had a `Jit thread pool` worker and
1,300 KiB of private dirty pages in the 32 MiB executable
`[anon:dalvik-jit-code-cache]`. Check these rather than the launcher's JIT
request alone. This verifies compilation, not a particular frame rate.

What it took to get there, in the order the device rejected the output:

* **Aurora 5 only executes what the package manager installed** (IMA
  appraisal, `security.ima` on every system binary; `/home` is `noexec`), so
  this workflow runs dex2oat on the host. Alternatively, [Packager](PACKAGER.md#optional-app-aot-in-packager)
  ships the compiler in its signed RPM and packages the results before installation.
* The x86_64 `libart.so` of `.toolchain/sysroot-android17` has no arm64 code
  generator ("Unknown InstructionSet: Arm64" in `JniCallingConvention::Create`),
  so `speed` runs the arm64 dex2oat of the full runtime tree under
  `qemu-aarch64-static -R 16G` (without `-R`, ART's low-4-GiB heap
  reservations depend on the host's mmap layout and fail at random); the
  native x86_64 dex2oat serves `verify` and `quicken`.
* liblog only writes to logd: the compile runs in a user and mount namespace
  whose `/dev/socket/logdw` is `tools/aot-fake-logd.py`, which prints ART's
  log (`OUTDIR/dex2oat.log`).
* No boot image exists, so `--boot-image` names the absent APEX location and
  dex2oat falls back to imageless running. The runtime's default heap reserves
  twice `-Xmx` below 4 GiB, hence `-Xmx1024m`. The read-barrier configuration
  must be the device runtime's default one; `-Xgc:CMC` produces
  "Read barrier state mismatch".
* For hosted apps the APK's `PathClassLoader` has the empty system
  `PathClassLoader` as its parent. The first DEX uses `PCL[];PCL[]`.
  Each subsequent DEX lists its predecessors in ZIP order, using the
  locations recorded by dex2oat, e.g.
  `PCL[code_cache/pengudroid-dex-v2/000-classes.dex*186693476];PCL[]`.
  Omitting the parent produces `ClassLoaderContext parent mismatch`.
  The launcher's `aot=N` counts installed pairs, **not** accepted code:
  check for executable mappings of the package's `.odex` files in the
  guest's `/proc/<pid>/maps`. Mapped `.vdex` files alone are insufficient.
* ART maps the odex text executable, which `/home` forbids ("Failed to map ELF
  file segment 2 ... Permission denied"); the launcher therefore *symlinks* the
  package's copies under `/opt/app`, which are mapped executable like the
  package's native libraries.
* The shim's `AddSpecialSignalHandlerFn` stub reported success without
  installing ART's compiled-code fault handlers. JIT code never needed them
  (its compiler options use explicit suspend checks), but dex2oat always emits
  implicit suspend checks (`ldr x21, [x21]`) and null checks for arm64, so the
  first suspend request killed the guest. The shim now emulates that part of
  libsigchain: a trampoline is the kernel-level handler for `SIGSEGV` (and
  `SIGBUS` with the userfaultfd collector), runs ART's handlers first and then
  the handler that was installed before, normally the pengudroid fault
  handler; `sigaction` from the guest below the trampoline replaces that
  fallback instead of the kernel-level handler.

Measured on MAX: ART loads all three odex files executable. Time to the first
traversal (sum of the launch stages) is 5.8–6.3 s against 7.0 s with the JIT
and 7.8 s with `-Xint`; `handleBindApplication` takes 0.95 s instead of 1.85 s
(interpreter 2.1 s). In the Chats list the main thread uses 36% of a core
(JIT 30%, interpreter 50%); the frame rate stays at the compositor's 58.5.
Evidence: `target/aurora/fps110/aot.log`, `aot5-list.png`.

## Lipstick extended-window integration

The daemon optionally binds `qt_surface_extension` and creates a
`qt_extended_surface` after the ordinary xdg/wl_shell role. It configures all
orientation bits, zero window flags, `BACKGROUND_VISIBLE=true`,
`WINDOW_OPACITY=1.0` and the Wayland `WINID` using QDataStream/QVariant
big-endian encoding. `Close` enters the existing surface/guest close path;
`OnscreenVisibility` and generic-property events are diagnosed. Extended objects
are dropped before their owning `wl_surface`. `STATUSBAR_VISIBLE=true` is sent
at creation and again when the window becomes visible. After the ordinary
`wl_shell_surface.set_toplevel`/`xdg_surface.get_toplevel` role and the first
configure/attach/commit cycle, the daemon sends `qt_extended_surface.raise` and
flushes it with a roundtrip. This prevents Lipstick from leaving a newly
launched Android app visible only as a small cover. Compositors without the
global keep the existing xdg/wl_shell behavior.

Lipstick draws the system bar. Before ART starts, the launcher reads
`statusbar/height`, `icon_size_small`, `padding_small` and `cutout_area/height`
through libdconf and resolves the status height exactly like aurora_embedder's
`GetStatusBarHeight()`: a positive `statusbar/height` wins; otherwise the height
is `2 * (2 * padding_small + padding_small) + icon_size_small` with the Silica
theme defaults 6 and 32, that is 68 px when nothing is configured. The status
height is used only when `statusbarAsInset=true`; a visible status bar selects
`max(statusbar, cutout)`, while an invisible one leaves only the cutout. A
missing cutout key contributes zero—there is no device-specific 132-pixel
fallback. Thus the Dialog-S configuration supplies 132 px, while the ARMv7 test
device, which has no height keys, now resolves to the embedder's 68 px
instead of zero (unit-tested; not yet re-measured on the device).
`PENGUDROID_STATUSBAR_HEIGHT` remains an explicit
override. A launcher-hosted DConfClient watches the silica, statusbar and cutout
directories; on `changed` it recalculates the value and forwards only the final
i32 through an inherited pipe to ART. The existing main-Looper waker then
redispatches WindowInsets and adjusts tracked fallback padding in both
directions. A device test without an app restart produced 0 → 96 → 0 px and
matching top padding 0 → 96 → 0. Evidence:
`target/aurora/armv7hl/dconf-watch-57-changes.log`. The separate IME inset and
bottom-padding lifecycle are unchanged. In Qt-host mode the same settings
pipe also carries [Aurora's light/dark theme](AURORA_QT_HOST.md#android-light-and-dark-mode).

The phone logs `qt_surface_extension enabled`, `surface 1 has
qt_extended_surface`, and `onscreen visibility=true`; MAX remains visible and
touch opens the country selector. See
`target/aurora/maxnext-qt-extended-device.png` and
`target/aurora/maxnext-qt-extended-country.png`. The protocol XML retains the
Qt BSD copyright in `crates/pengudroid-daemon/protocols/surface-extension.xml`.

## Focus-driven Maliit keyboard

The input pump checks the focused Android View with `findFocus()` and
`onCheckIsTextEditor()` every 500 ms and after window-focus changes. On an actual
text-focus transition it sends protocol-v8 `SetImeState`; there is no show call
on every redraw. The daemon lazily opens the persistent Maliit P2P connection at
`$XDG_RUNTIME_DIR/maliit-server/dbus-socket`, registers
`com.meego.inputmethod.inputcontext1`, and calls `activateContext`, orientation,
`updateWidgetInformation`, `showInputMethod`; focus loss and surface teardown
call `hideInputMethod`. Orientation is currently portrait angle 0.

The device log records `text input focus=true` and `IME visible=true`, and the
screenshot shows the real system keyboard:
`target/aurora/maxnext-ime-focus.png`. Protocol v9 carries commit, preedit and
finish-composing events without logging their contents. Android delivery uses
the focused View's `InputConnection`: `commitText`, `setComposingText` and
`finishComposingText`. Events are queued by the input pump and applied only on
the main Looper thread, with an explicit Handler wakeup; this avoids a
DynamicLayout race seen in the first direct-thread prototype. Maliit `keyEvent`
uses its actual seven-argument signature, and special keys take precedence over
control text. Actual device tests entered `123` and then verified Backspace
(`12` followed by Backspace produced `1`). Evidence:
`target/aurora/maxnext-textinput-main-123.png` and
`target/aurora/maxnext-textinput-backspace-verified.png`. Preedit is implemented
but was not exercised by this numeric keyboard test.

Maliit visibility also updates Android's real `WindowInsets.Type.ime` bottom
inset and visibility flag. The direct Wayland backend estimates the lower 3/8
of the surface (923 px at 2460 px); `PENGUDROID_IME_PANEL_TOP_PX` overrides
its top. The Qt host instead reports the actual bottom overlap; a focused
editor with only a physical keyboard has no IME inset. The status-bar dispatch remains
root-initial: repeating it with every IME update made Compose add a second top
inset.

**Who reserves the space follows Android's own rule** (release 421). The host
reads `PhoneWindow.mDecorFitsSystemWindows` and, for a window whose decor fits
system windows (legacy windows, dialogs; also when the flag cannot be read),
reserves after the app's layout what the app left unconsumed: the status bar
at the top and Maliit's panel at the bottom, as layout margins on
`android.R.id.content`, removed again when the keyboard hides. An edge-to-edge
window (`setDecorFitsSystemWindows(false)`, every app targeting Android 15 or
later) instead receives the real insets and pads itself; the host then adds
nothing. Before, the reservation was applied to both kinds of window, which
doubled the insets in MAX's chats: its Compose root padded the status bar and
its content view padded the keyboard, and on top of that the host shrank the
frame by 132 px and 923 px. In Chats → Favorites the input field ended up at
y=614, one keyboard height above Maliit, with the header pushed down by a
second status bar; now the field sits directly above the keyboard and the
header keeps its place. `PENGUDROID_SAFE_AREA_FALLBACK=1` restores the old
always-reserve behaviour. For an edge-to-edge app that ignores only the top
inset, `PENGUDROID_SAFE_AREA_FALLBACK=top` in the prefix's `pengudroid.env`
reserves missing top space with a dark background without forcing a keyboard
resize. Do not force this on apps that already pad their Compose content.

Android keeps the current and ignoring-visibility insets in separate maps.
RuStore 1.117.1.0, for example, disables decor fitting in MainActivity and
uses Compose `WindowInsets.statusBarsIgnoringVisibility` in its showcase
scaffold and status bar. Setting only `setInsets` and `setVisible` leaves
that query at zero. Each dispatch now also calls `setInsetsIgnoringVisibility`
for the status bar and cutout, never for IME. A hidden status source keeps its
frame in the relayout state, but contributes zero to visible bar insets.

`PENGUDROID_TRACE_INSETS=1` dumps the view tree's
frames, padding and margins at every inset dispatch (the dump that located the
app's own 923 px bottom padding on the Compose view). Evidence:
`target/aurora/fps110/ime1-ime.png` (before), `ime8-ime.png` (after),
`ime8.log`.

Kernel touchscreen slots are mapped to stable Android MotionEvent pointer IDs
1..31 (ID 0 remains the compositor/mouse pointer) and recycled after ACTION_UP.
The previous `100 + slot` mapping produced pointer ID 101 and aborted
VelocityTracker on the SMS-code screen. A subsequent original-APK device run
recorded simultaneous valid pointerId 0 and pointerId 1 events without a fatal
error or guest exit. Regression coverage also checks allocation, stability,
recycling and the 31-pointer hardware bound. Evidence:
`target/aurora/maxnext-pointer-fixed.log`.

Per-motion logging was also removed from the default device path: the previous
run wrote 13,878 VelocityTracker lines (73% of the entire log), which stalled
touch processing. VERBOSE/DEBUG now require `PENGUDROID_LOG_DEBUG=1`, and noisy
VelocityTracker messages below ERROR are suppressed unless that option is set.
The comparable low-latency run wrote 1,307 lines total and zero VelocityTracker
lines; INFO/WARN/ERROR/FATAL from other components remain enabled. Evidence:
`target/aurora/maxnext-low-latency.log`.

CLOCK_MONOTONIC instrumentation then showed that transport plus
dispatchInputEvent was normally only 1–15 ms, but every contact was dispatched
twice: once from evdev and once from wl_touch, with different coordinates and
Android pointer IDs. When a real hardware reader exists, evdev is now the single
multitouch source and compositor touch is deduplicated; the Wayland fallback is
unchanged where no hardware reader exists. The deduplicated device run has one
kernel pointer stream and no duplicate id=0 dispatch, while tap/swipe dispatch
returns in a few milliseconds. Timing logs are opt-in through
`PENGUDROID_TRACE_INPUT_TIMING=1`. Evidence:
`target/aurora/maxnext-dedup.log` and `target/aurora/maxnext-dedup.png`.

For visual touch/latency debugging, `PENGUDROID_TOUCH_DEBUG=1` renders the
latest contact directly into the Android surface FBO before eglSwapBuffers.
The pressed indicator is an orange ring/crosshair; release turns it cyan for
750 ms. It uses the existing state-preserving glScissor/glClear overlay path,
so Android shaders, textures and VAOs are untouched, and normal launches have
no overlay. Device screenshots: `target/aurora/maxnext-touch-debug-pressed.png`
and `target/aurora/maxnext-touch-debug-released.png`.

The touch overlay is frame-driven: its 750 ms release timeout is checked only
on a subsequent eglSwapBuffers. If no new frame is submitted, the last presented
pixels (including the old ring) can remain visible longer than 750 ms; this is
a diagnostic-overlay limitation, not a measurement of touch latency. The pale
filled circle seen beside the ring is not drawn by the overlay implementation
and must not be attributed to MAX versus the compositor without separate proof.

`PENGUDROID_TRACE_INPUT_TIMING=1` now also correlates the latest compositor
contact with the next eglSwapBuffers and PresentShm reply, and logs every swap
gap plus glFinish/flip/present costs. A 3718-frame MAX run with tap/swipe had:
swap-gap median 30 ms, maximum 83 ms, no gaps over 100 ms; touch-to-swap median
10 ms, maximum 29 ms; touch-to-PresentShm median 31 ms, maximum 54 ms.
glFinish was about 13 ms median, flip 4 ms, and PresentShm 1 ms. Thus this run
has no multi-second application/render stall; it does not measure physical
scanout and does not rule out a different stall during real-finger use.
Evidence: `target/aurora/maxnext-frame-trace.log` and
`target/aurora/maxnext-frame-trace-summary.txt`.

Swap timing alone does not prove visual responsiveness: unchanged pixels can
be resubmitted at normal FPS. `PENGUDROID_TRACE_CONTENT=1` therefore hashes a
small country-name strip after glFinish. In the open country list, two 1 s
swipes had their first changed-content frame 3172 ms and 2358 ms after down,
after 89 and 106 unchanged frames respectively. The list then flung for
several seconds. This confirms delayed Compose/ART gesture processing rather
than multi-second input transport or presentation. The readback probe is
opt-in and can itself affect timing. Evidence:
`target/aurora/maxnext-list-content.log`,
`target/aurora/maxnext-list-after-swipe1.png`, and
`target/aurora/maxnext-list-after-swipe2.png`.

Interpreting Kotlin/Compose with ART `-Xint` was a major performance
limitation for MAX. The former nterp failure was an implicit
null check at `nterp0_op_invoke_virtual+36`: ART's frame validations pass, but
the fault is not recovered through the generated-code handler. The AArch64
signal boundary now recognizes that exact PC, calls ART's own IsValidMethod and
IsValidReturnPc checks, and only then performs the stock arm64 NPE signal
recovery through art_quick_throw_null_pointer_exception_from_signal. Other
faults retain the normal handler chain. MAX survives repeated recovery and
renders with JIT; the measured Settings → Chats transition improved from about
810 ms to 490–530 ms, so residual route cost remains rather than being claimed
zero. `PENGUDROID_TRACE_NTERP=1` enables recovery diagnostics. Evidence:
`target/aurora/maxnext-nterp-recover5.log`,
`target/aurora/maxnext-jit-fixed.log`, and
`target/aurora/maxnext-jit-fixed-repeat.log`.

Release 412 extends the recovery to Android 17 ARM32 nterp. Instead of relying
on one copy's `nterp1_op_invoke_virtual+36` offset (the packaged libart contains
multiple copies), the handler verifies the Thumb receiver-resolution/null-load
sequence and the helper/trampoline entry opcodes. It then follows ART's ARM
`NullPointerHandler::Action`: validate the method, push the Thumb return PC, put
the null address in LR and enter
`art_quick_throw_null_pointer_exception_from_signal`. JIT now installs this
handler itself; recovery no longer depends on the unrelated
`PENGUDROID_CRASH_BT` switch. PSB Mobile release 412 reached
`MainNoAuthActivity` with JIT and presented frames on both ARMv7 `.50` and
AArch64 `.108`, with five recovered null checks in each final run. ARMv7 also
passed a separate cold restart. Evidence:
`target/aurora/nterp412-arm-recovery.log`,
`target/aurora/nterp412-arm-recovery-cold.log`, and
`target/aurora/nterp412-aarch64-recovery.log`. JIT was opt-in in release 412.

A controlled Chats-list scroll comparison used the same four 600 ms swipes on
the device. Interpreter-only execution delivered 30.2 swaps/s with a 34 ms
median frame gap; JIT delivered 33.2 swaps/s with a 30 ms median gap. JIT also
kept median touch-to-PresentShm near 31–35 ms. During scrolling RenderThread
used about 81% of one CPU core, main 56%, and a Mali worker 33%. In the
presentation part of the frame, glFinish took about 12 ms, full-surface Y-flip
3.4–3.6 ms, and PresentShm IPC about 1 ms. Raising the requested vsync rate to
60 Hz, using present-driven compatibility mode, and replacing the blit with
the existing shader flip did not produce a material FPS increase; those
experiments were removed. The clean JIT configuration remains at the normal
request-driven default. Evidence: `target/aurora/maxnext-chat-xint.log`,
`target/aurora/maxnext-chat-vsync60.log`,
`target/aurora/maxnext-chat-present-mode.log`,
`target/aurora/maxnext-chat-shader-flip.log`, and
`target/aurora/maxnext-chat-thread-cpu.raw`. Swap counts are not claimed as
unique visual frames; the opt-in content probe confirmed changing pixels but
its narrow readback strip is not a full-surface visual-FPS meter.

`PENGUDROID_GRALLOC_ASYNC=1` enables an experimental double-buffered gralloc
presentation path. It alternates two independent native output fd/FBO pairs,
issues the full-frame Y-flip without glFinish, creates a real host EGL fence,
and flushes it. A dedicated presenter thread performs eglClientWaitSync and
only then sends that buffer through PresentShm. At most two frames per EGL
surface may be outstanding; the wait for a free slot happens before the third
Y-flip so it cannot overwrite the oldest buffer. The worker receives only
metadata and an owned fd, never a SurfaceRec pointer. The final frame does not
need another swap to wake presentation. Fence/setup failure falls back to a
synchronous glFinish + native present; the async path adds no readback
fallback. The normal synchronous path remains the default.

On MAX Chats the async path delivered 70.6 swaps/s with a 14 ms median swap
gap and 1025/1025 successful fence-to-present operations. Median fence wait
was 12.1 ms off the RenderThread. Taking the first presented frame associated
with each input sequence gave about 30 ms median and 38 ms p90 touch-to-present
latency (later fling frames inherit the old sequence and are not new-input
latency measurements). Settings ↔ Chats and the final static list frame were
pixel-checked without a wake-up tap. Evidence:
`target/aurora/maxnext-async88-scroll.log`,
`target/aurora/maxnext-async88-scroll.png`,
`target/aurora/maxnext-async88-settings-final.png`, and
`target/aurora/maxnext-async88-chats-static.png`.

Follow-up latency checks used Settings specifically because it has no Chats-like
background redraw stream. A main-Looper marker showed that the background
pump's dispatchInputEvent return only posts MSG_DISPATCH_INPUT_EVENT; actual
View/Compose processing happens later on main. Early messages took 2–10 ms,
while individual MOVE messages could wait 40–84 ms during rendering. Kernel
SYN_REPORT samples were not batched by Android's native receiver: each became
a separate Handler message. The input pump now coalesces only accumulated MOVE
samples per slot while preserving DOWN/UP order, and uses a VecDeque plus a
Condvar wakeup instead of remove(0) plus an 8 ms empty-queue sleep.

The larger remaining scheduler defect was in the broker: explicit one-shot
requests were broadcast to every BitTube, while a free-running frame clock was
also active. This produced request/broadcast feedback loops. Each
createDisplayEventConnection now returns a unique Binder handle, the hosted
requestNextVsync override is removed, and the real transaction answers only
its own channel. The first request after idle is immediate. A request arriving
inside half a frame interval gets a guaranteed delayed targeted event rather
than being dropped; a newer sent event covers it. There is no production
free-running timer. Present-driven compatibility and 120 Hz experiments were
rejected; MAX currently uses 16666 us with async presentation. Clean release
101 survived idle → Settings and repeated gestures without fatal errors.
Evidence: `target/aurora/maxnext-settings-main91.log`,
`target/aurora/maxnext-settings-targeted99.log`,
`target/aurora/maxnext-settings-targeted100.log`, and
`target/aurora/maxnext-final101-settings.png`.

The original swap limiter also let concurrent RenderThreads compute sleeps from
the same last-call timestamp outside its mutex, so nominal 60 Hz pacing still
produced about 70 accepted buffers/s. Pacing now reserves monotonically ordered
frame slots while holding the map lock (`max(now, previous_next) + budget`),
then sleeps until the caller's reserved slot. Gralloc producers sharing a
Wayland surface id use one budget even if HWUI replaces its EGLSurface. After
idle the reservation is immediately due. Release 103 reports 59.5–60.3 FPS in
the sustained profile and 55.6–60.5 FPS during repeated Chats gestures; the
clean run stays capped at about 60 with no fatal errors. Evidence:
`target/aurora/maxnext-pacer103.log`,
`target/aurora/maxnext-pacer103-scroll.log`, and
`target/aurora/maxnext-pacer103-final.png`.

An experimental wl_surface.frame feedback path and latest-frame cancellation
were rejected on device: aggressive cancellation starved presentation, and the
current compositor feedback loop reduced throughput. Cancellation was removed
so native output buffers remain strictly FIFO. A separate target mismatch was
fixed: flip selects its read FBO by current GL context/share group, and both
async and synchronous gralloc present now select the output target by that
same group and its `flip.last` index rather than the last target in the list.
This prevents partial HWUI rendering in one context from presenting another
context's stale fd. Release 110 retains the 60 Hz reservation pacer and
repeated Chats gestures stay around 58–60 FPS. Evidence:
`target/aurora/maxnext-fbo110-final.png`.

Release 111 also fixes an accidentally enabled FPS widget: the launcher used
to export a non-empty `MANGOHUD_CONFIG` even when the meter was not requested,
and gleshim treats that configuration as enabling MangoHud. Configuration is
now exported only for an explicit `PENGUDROID_FPS_METER`/`MANGOHUD` request.
A device screenshot confirms that the normal launcher no longer draws it.
Evidence: `target/aurora/maxnext-no-fps111.png`.

A separate release-110 failure was a real ART process exit, not a stalled
renderer. A tap near the Settings tab was followed by
`Primitive char conversion on invalid type 3600`, `Runtime aborting`, and a
SIG11 helper exit on native `Thread-20`; it was not the recovered nterp null
check. The exact conversion call remains under investigation. Evidence:
`target/aurora/maxnext-crash110.log`.

Protocol v13 adds real ViewRoot/Surface metadata for Android windows. Apphost
publishes `mWindowAttributes.type`, visibility, root identity, and
`Surface.mNativeObject`; gleshim resolves the corresponding ANativeWindow (the
current runtime's ANativeWindow base is 16 bytes into the containing Surface).
New subwindows restore AttachInfo window visibility and the first-traversal
contract, then use one persistent ARGB wl_subsurface. Opaque Activity roots
retain the shared base surface. Unknown metadata is briefly awaited rather
than racing the first present. PresentShm carries the native window identity,
and the daemon rejects frames only from invisible or superseded application
roots. Calls → menu passed ten consecutive open/dismiss cycles and another
open after Calls → Chats → Calls without old-tab textures or fatal errors.
Evidence: `target/aurora/maxnext-layers126-menu-10.png`,
`target/aurora/maxnext-layers126-after-navigation.png`.

Release 259 makes this path the default for packaged ART launches
(`PENGUDROID_ANDROID_LAYERS=1`; explicit 0 retains the old behavior). Previously
Calls → menu produced a type-1000 ViewRoot but painted its full-screen surface
into the Activity's main surface, replacing Calls with an opaque black
background. With layers enabled it becomes an ARGB subsurface and the Calls UI
stays visible under the menu. On Dialog-S, destroying such a popup's
EGLSurface/wl_egl_window also crashed libGLES_mali on dismissal, so popup
`DestroySurface`/ViewRoot retirement now only attaches `None` and hides the
subsurface. The next popup on the same parent reuses that surface; actual
application teardown still destroys children recursively. Ten consecutive
open/dismiss cycles plus Calls → Chats → Calls → menu produced one allocation,
reused it on every later opening, and left the application alive. Evidence:
`target/aurora/maxnext-251-menu-after10.png` and
`target/aurora/maxnext-251-menu-after-navigation.png`; final smoke uses
`target/aurora/maxnext-257-calls-menu.png`.

The EGL presenter now also keys imports by the protocol's unique gralloc
`alloc_id`. Its former `ints + fd inode` key collided for same-size
`anon_inode:gralloc_extra` allocations and could sample an older window's
texture during a new popup/root transition. A regression test covers two
identical fd/int layouts with different allocation ids.

Gleshim reports `EGL_BUFFER_AGE_EXT = 0`, forcing complete HWUI redraws on
these synthetic FBO surfaces. This is a conservative correctness measure, not
by itself a fix for the route-content race: an earlier buffer-age experiment
did not resolve the missing labels.

For the opt-in Android WebView provider on Sailjail, `webview.apk` must be
read-only like an application APK. Its extracted native libraries cannot be
loaded from the noexec home prefix. Development MAX RPMs may therefore carry
`target/aurora/webview-provider-arm64` (prepared, unmodified-provider ARM64
payload) in the application's package-owned native library directory, and
webview.rs selects that directory under `/opt/app`. Generic desktop extraction
is unchanged. With release 129 the real provider reaches
`WebViewFactory: Loading com.android.webview 145.0.7632.218`, initializes the
single-process Chromium renderer, and constructs `CookieManager`; this is
provider initialization evidence, not yet a pixel-verified Channels page.

The previous MAX route-content race also bypassed stale-root rejection on the
active WLEGL transport: `native_window` was overloaded with a tagged 16-bit
allocation id, and only the SHM branch called `stale_window_frame`. Protocol
v14 now carries the real 64-bit `native_window` and full `alloc_id` separately.
Both SHM and fenced async WLEGL presents reject invisible/superseded roots, so
a late frame from the popup-time root cannot overwrite the replacement Chats
root. The older diagnostic screenshots remain
`target/aurora/maxnext-text-sync-chats-2.png` and
`target/aurora/maxnext-text127-chats-2.png`; release 259 verification uses
`target/aurora/maxnext-259-chats-context-dismiss.png`.

The EGL import cache is bounded to three stable GL texture ids per surface.
Adding/reusing a frame makes it most-recently-used. A fourth allocation rebinds
the least-recently-used texture with `glEGLImageTargetTexture2DOES`, then drops
the daemon's old gralloc reference. No GL texture deletion occurs during normal
root replacement: Dialog-S/Mali crashed on the first such deletion. Previously
`ReleaseSurfaceBuffers` cleared only the manual WLEGL map, so the EGL cache
retained every full-screen allocation from every root window replacement.
Device evidence must show `textures <= 3` after repeated Chats context-menu
cycles, alongside `recycled texture ... released old gralloc import` messages.

Release 260 kept that bound on Dialog-S (`textures=3`, recycling and no daemon
shutdown), but the missing-text defect reproduced on the first Chats menu
dismissal. Release 262 avoids dispatching an unchanged status-bar inset when
focus returns from a popup to the same application ViewRoot; this removes the
redundant relayout but did not fix the text. A guest-FBO diagnostic dump then
showed that the first frame of a replacement Chats root was already incomplete
before daemon import: counters and images were present while unchanged labels
were absent; later frames were complete. Evidence:
`target/aurora/maxnext-263-chats-root-contact.png` and
`target/aurora/maxnext-263-chats-root-dumps/`.

The gleshim now advertises `EGL_EXT_buffer_age` as well as returning zero from
`eglQuerySurface`; advertising it alone was insufficient in the release-264
device test. Release 265 additionally invalidates the full Android View on the
main Looper whenever a visible root gets a new native Surface, forcing HWUI to
produce a complete frame rather than carrying only dirty regions across the
replacement. Automated empty-env testing passed ten fully screenshot-verified
Chats context-menu cycles, preserved Calls text through the earlier failing
series, passed Calls → Chats → Calls → menu, and passed stop → launch. The EGL
cache remained at three textures and no new crash dump appeared. Evidence:
`target/aurora/maxnext-265-chats-menu-contact.png`,
`target/aurora/maxnext-265-chats-dismiss-contact.png`,
`target/aurora/maxnext-265-calls-after-navigation.png`, and
`target/aurora/maxnext-265-final.log`. These are positive device results, not
yet user confirmation that the intermittent text/status-bar visual defect is
fully resolved.

The release-265 user check confirmed that the status-bar jump was gone, but
the incomplete first frame still flashed for one frame and a new popup could
temporarily cover the main UI with black. Release 268 therefore suppresses the
first WLEGL present of every new Android-layer EGLSurface; the previous
Wayland buffer remains visible until apphost's full invalidation produces the
next frame. Chats and Calls smoke tests show the main UI under each menu and
complete text after dismissal, with nine suppressed transitional frames,
`textures=3`, and no shutdown. Evidence: `target/aurora/maxnext-268-chats-menu.png`,
`target/aurora/maxnext-268-chats-dismiss.png`,
`target/aurora/maxnext-268-calls-menu.png`, and
`target/aurora/maxnext-268-smoke.log`. An intermediate release-267 experiment
with forced traversals was reverted after an Android `RenderNode.getInverseMatrix`
NullPointerException ended the main Looper. Release 268 still requires a user
check for one-frame flashes and black popup content; it is not declared final.
The release-268 user check still saw the flash and the application terminated,
so first-frame suppression was removed rather than extended. Protocol v15 adds
a process-unique `presenter_serial` to `ResolveWindowLayer` and `PresentShm`.
The daemon remembers the latest EGLSurface serial for each native window and
drops late frames from an older serial even when Android reuses the same
`native_window` address for a replacement root. Release 269 also instruments
recycle import/rebind/gralloc-release boundaries to localize the native exit.
Its automated Chats/Calls runs stayed alive with `textures=3` and all 84
instrumented gralloc releases returned. No serial drop occurred in that run,
so both the stale-serial path and the user-visible flash still require manual
verification. Evidence: `target/aurora/maxnext-269-regression.log`.

A separate memory measurement showed ART Pss around 704 MiB and 661 open fds,
including 168 each of `anon_inode:gralloc_extra`, `/dmabuf:Gralloc` and
`/dev/ashmem` (about 56 full-screen allocations). The daemon's three-texture
LRU therefore does not bound the guest's BLASTBufferQueue lifetime. Experiments
with `ConsumerBase::abandon`, tracked-fd closing, a direct destructor, two
`decStrong` calls, and changed BBQ allocation/ownership were all rejected:
they either failed to reduce the allocations or caused SIGABRT/SIGSEGV/startup
failure. Release 276 restores the stable single-`decStrong` behavior and starts
normally. The BLAST/gralloc leak is documented but not fixed; do not reapply
those ownership changes without identifying the remaining strong reference.
Evidence: `target/aurora/maxnext-269-memory-user-report.txt`,
`target/aurora/maxnext-269-art-fd-links.txt`, and
`target/aurora/maxnext-276-initial.log`.

Release 290 addresses the measured guest-side growth without changing BLAST
strong-reference ownership. `pengudroid-gleshim` keeps at most two retired
gralloc-backed targets per `(GL share group, geometry)`, including their Mali
textures, FBOs and flip buffers. New roots reuse them; context destruction
invalidates dead pool entries. The old per-root deferred GL deletes were never
flushed on this Hybris stack, but forcing their deletion caused Mali SIGSEGV in
279/280 and is not used. BLAST heap-wide fd/pointer scans are now opt-in via
`PENGUDROID_TRACE_BLAST_LEAKS`; they previously perturbed allocator/timing on
every root.

Popup metadata is published directly by `BLASTBufferQueue.nativeGetSurface` on
the Android main thread: it finds the `ViewRootImpl` through its
`mBlastBufferQueue.mNativeObject` and sends the existing `RegisterWindowLayer`
before HWUI creates its EGLSurface. A transient type 0 is re-resolved at the
first present. This prevents a transparent popup root from being presented as
main surface 1. The apphost Looper also tolerates isolated Java dispatch
exceptions (four consecutive failures still terminate), covering the observed
transient `Matrix.ni()` NPE without hiding a persistent failure.

Device regression with an empty env: 10 Calls and 10 Chats popup cycles, all
ten Calls popups published as type 1000; main text and popup contents remained
visible in sampled frames. Guest allocations stayed at 9 (three 1x1 and six
full-screen buffers), with 23 target reuses after Calls and 44 after Chats,
18–20 dmabuf fds, daemon `textures=3`, no native/Java termination. ART Pss was
about 413 MiB after Calls and 465 MiB after Chats (versus 704 MiB plus 56
allocations in the original leak report). Host: proto 13, daemon 76 and gleshim
15 tests pass. The excluded gleshim host dmabuf test has a separate Mesa null
function-pointer crash; shim has 193 passes and one unrelated DNS-environment
failure (`EAI_NONAME`, expected 8 but host returned 2). The user manually
confirmed that one-frame flicker is gone on release 290. Evidence:
`maxnext-290-all-series.log`,
`maxnext-290-calls-menu-10.png`, `maxnext-290-chats-menu-10.png`.

Release 294 reduces the remaining ART/native footprint. Opt-in mmap/backtrace
diagnostics (`PENGUDROID_TRACE_MMAP`, optionally
`PENGUDROID_TRACE_MMAP_BACKTRACE`) showed that the growing unnamed anonymous
reservations belong to `libart`/`libdexfile`, not to additional Mali/gralloc
surfaces. After each window-root retirement the apphost now requests ART's
asynchronous `VMRuntime.requestConcurrentGC()` and
`VMRuntime.requestHeapTrim()`. This collects retired Java roots/native HWUI
owners and returns free heap pages without synchronous trim, forced renderer
teardown, or BLAST/EGL ownership changes. Set `PENGUDROID_TRIM_ON_ROOT=0` only
for A/B diagnosis; the final device run has an empty env.

The controlled 293 ten-Chats series kept unnamed anonymous growth to 3.7 MiB
and reduced Java heap by 9.6 MiB. Final 294 after visually verified Chats and
Calls popup cycles measures ART Pss 388413 kB (379.3 MiB), versus 740149 kB
(722.8 MiB) in the manually used 290 snapshot. Detailed Pss falls from 730.0
to 379.9 MiB: unnamed anonymous 362.5 -> 80.7 MiB, Java heap 85.8 -> 30.9 MiB,
process heap 31.8 -> 17.4 MiB. Gralloc remains bounded at nine allocations,
20 dmabuf fds and 229 total fds. Host proto 13, daemon 76 and gleshim 15 tests
pass. One-frame flicker needs a fresh manual check on 294. Extended non-strict
stress also exposed separate unresolved failures (control-socket EAGAIN/HWUI
abort and a daemon Mali SIGBUS); they are documented rather than claimed fixed.
See `target/aurora/SESSION_RESULT_294.md` and `maxnext-294-final.log`.

Release 302 temporarily uses a safe WebView stub for MaxNext Digital ID. The
real Chromium provider is not packaged or initialized; a Digital ID bottom-tab
press is consumed before `WebAppRootScreen` is constructed, preserving the
current working tab and application navigation. `PENGUDROID_WEBVIEW_REAL` is a
separate future opt-in and is absent from the final env. Device testing
confirmed two stub hits, no WebAppRootScreen/native Chromium load, and working
Calls/Chats navigation afterward. The experimental provider investigation did
fix Bionic's internal `egl_get_string_for_current_context` forwarding (empty
`GL_VERSION` previously caused Chromium's `gl_version_info.cc` FATAL), but the
remaining Chromium `strstr()` SIGSEGV is not claimed fixed.

The same release restores visible standalone ART lifecycle diagnostics.
Protocol v16 adds `SetSurfaceStatus`. The AArch64 loading text is CPU-painted
and uploaded through the existing EGL presenter instead of attaching an
incompatible wl_shm buffer; EGL current is released after swaps so connection
threads cannot strand surface affinity (`EGL_BAD_ACCESS`). The daemon remembers
the early surface's launcher creator and returns ownership to that living
launcher when ART dies. `art-test` preserves exit codes/signals, and the
launcher displays `ART CRASH: SIGSEGV 11 - SEE LAUNCH LOG` in the original
foreground window for ten seconds before guaranteed teardown. Ordinary
SIGKILL/SIGTERM shutdown does not wait. Loading, self-test crash, real Digital
ID crash and final closure were pixel-verified on device. See
`target/aurora/SESSION_RESULT_302.md`, `maxnext-296-loading-2s.png`,
`maxnext-300-digital-10s.png`, and `maxnext-302-stub.log`.

A later stuck-broker case showed that the cleanup itself could keep the CLI
alive after ART had exited: the main thread blocked forever reading the reply
to `SetSurfaceStatus` or `DestroySurface`. Final teardown requests and the
broker handshake/Shutdown pair now have a 500-ms socket timeout; the existing
bounded broker join remains the last resort. This preserves the ten-second
crash page when the broker answers, but an unresponsive broker can no longer
prevent process exit. PSB release 30 on Dialog-S was checked with an
induced ART SIGABRT: the crash page/cleanup completed and the CLI disappeared
after 12 seconds, with no PSB CLI, art-test or __art process left behind.
Evidence: `target/aurora/psb-phone110-release30-art-exit-check.log` and
`target/aurora/psb-phone110-release30-art-exit.log`.

Release 303 adds a memory-pressure trigger alongside root-retirement GC. A
worker reads the ART process's aggregate `Pss:` from
`/proc/self/smaps_rollup` every 15 seconds. At or above 512 MiB PSS it queues
the same asynchronous `requestConcurrentGC()` + `requestHeapTrim()` pair to the
main Handler, with a 60-second cooldown between memory-pressure requests.
`PENGUDROID_GC_MEMORY_MIB` overrides the threshold and `0` disables only this
trigger; `PENGUDROID_TRIM_ON_ROOT=0` independently disables root-triggered GC.
An empty env enables both. A device run with a temporary 1-MiB threshold proved
the complete path at 404 MiB PSS, including the main-thread ART request, while
root-triggered requests and UI navigation continued without a crash. The
override was then removed and the final app relaunched below the default
threshold. See `target/aurora/SESSION_RESULT_303.md`.

Releases 304–345 investigated the MaxNext video-bubble/background-network
failures. The historical 325 video-tap stub and 327
`maxvd<N>.okcdn.ru` DNS block were removed: independent `io-*`, `one-log-*`
and OkHttp threads still entered BoringSSL, so neither workaround addressed
the underlying defect. Codec2 remains disabled by default, but the failure
can occur before decoder creation.

Native stacks repeatedly reach `SSL_new`/`RAND_bytes` or
`EVP_DigestFinal_ex`, then `CRYPTO_set_thread_local` and
`pthread_mutex_lock`, followed by an ART `SuspendThreadByPeer` watchdog. The
problematic static BoringSSL destructor lock is `libcrypto.so+0x1adadc`.
Bionic LP64 mutexes occupy 40 bytes and glibc AArch64 mutexes 48, so the
normal production path keeps host mutexes in a side table and never writes a
glibc mutex into guest storage.

Releases 338/339 (dedicated host glibc mutex), 341 (diagnostic lock-free
A/B), 342 (Bionic's exact NORMAL futex algorithm on the 16-bit guest state)
and 344 (the same algorithm on independent host `AtomicU32` storage) were
all rejected. They either retained the watchdog, corrupted state, produced
a black UI, or caused severe rendering lag. In particular 342 later faulted
at `CTR_DRBG_generate+456` after `CRYPTO_get_thread_local(3)` returned
`0x6000003000` instead of a valid pointer; this is thread-local slot
corruption, not evidence that the DRBG cipher itself is the root cause.
Release 344 stayed alive briefly but skipped up to 784 frames with main in
`HardwareRenderer.nSyncAndDrawFrame`.

The TextureView/HWUI freeze is tracked separately: other SIGQUIT dumps show
main in `TextureLayer.nSetSurfaceTexture`, `nSyncAndDrawFrame`, or sleeping
in `nativePollOnce`. SurfaceTexture routing probes returned in 0 ms and did
not identify the wrapper as the hung operation. Bionic and glibc LP64
rwlocks both occupy 56 bytes; BoringSSL imports rwlock functions, which
remain part of the complete synchronization/TLS audit but are not a proven
overflow or culprit.

Release 345 is the clean rollback currently intended for ordinary use: the
general host side-table is restored, all BoringSSL special cases are absent,
and `pengudroid.env` is empty. The user manually confirmed that the severe
lag from the experimental builds disappeared after this rollback. Video-bubble
loading, background BoringSSL operations and intermittent HWUI hangs are
**not declared fixed**. A future
candidate must identify the lock owner/TLS writer and pass fresh-process
bubble loading, real playback, background network activity, popup cycles
and manual lag/flicker verification. See
`target/aurora/SESSION_RESULT_345.md` and the release-specific logs cited
there.

Releases 365–379 also proved a real but separate namespace hazard: a read-only
shadow caught Mali writing its thread-local object into a BoringSSL pointers
array. Mali rekey candidates were not accepted: they caused startup/early-native
failures before a valid playback test and were removed. Release 381 captured
both sides of a watchdog: the requester was collecting
`Thread::CreateInternalStackTrace`, while main and RenderThread were idle in
`Looper/epoll`. Thus HWUI was not the blocking party in that particular failure.
A system-vs-APEX crypto replacement in 382 retained the same watchdog and was
reverted.

Release 386 takes a different approach: keep the original Conscrypt APEX
`libjavacrypto.so`, but build `libcrypto.so` and `libssl.so` from the matching
`android17-release` BoringSSL source (commit
`0cd1f6a94b670e6b61af95a06e71e690ae8e3262`) against the existing system glibc.
Their GLIBC-versioned pthread imports use real host objects directly; no second
glibc, direct write into a 40-byte Bionic mutex, or lock-free workaround is
involved. `tools/build-aurora-host-boringssl.sh` performs the pinned cross-build
and verifies all 517 crypto/ssl symbols required by `libjavacrypto`.
`tools/build-aurora-maxnext-test.sh` installs this host-native pair.

Three fresh 386 processes passed Favorites → video viewer → back → Chats without
FATAL/watchdog and with an empty `pengudroid.env`. Calls/Chats popups reopened
and daemon textures stayed at or below three. The viewer's video channel remains
black; its controls and back navigation work, so this is **not** a claim that
video rendering is fixed. Manual lag/flicker confirmation is still required.
The mixed post-video/popup snapshot measured 468.3 MiB PSS, zero swap and 256 FD;
it is not a clean-start memory baseline. See
`target/aurora/SESSION_RESULT_386.md` and the run-specific logs cited there.

Release 388 addresses the one-frame black flash when a video bubble appears in
the message list. An opt-in guest-FBO capture proved that a new native root's
first frame was completely black before daemon import, with unresolved metadata
`root=0,type=0,visible=false`. The daemon now holds presentation of an unknown
root after Resolve until real `RegisterWindowLayer` metadata arrives; it ACKs the
frame without replacing the currently visible main surface. The hold understands
the existing `ANativeWindow`/`Surface.mNativeObject` 16-byte alias: BLAST normally
registers the lower address. The initial alias-unaware 387 held startup and was
rejected. Alias-aware 388 starts normally, passes video/back and Calls/Chats
popup checks without FATAL/watchdog, and retains `textures<=3`. Daemon tests pass
76/76, including registration and alias release of the hold. The user manually
confirmed on the device that the one-frame black flash is gone. Video rendering
and the independent HWUI defects are not thereby declared fixed; see
`target/aurora/SESSION_RESULT_388.md`.

Release 112 makes every ART exit terminate the complete standalone
application lifecycle. The launcher explicitly destroys the early/Wayland
surface, stops its package-owned daemon, and preserves a non-zero status for
an abnormal ART exit instead of leaving a black desktop window. A device test
terminated ART with SIGTERM: ART, daemon, and Firejail all disappeared and
Lipstick returned to the home screen. Evidence:
`target/aurora/maxnext-exit112-after.png`; 118 CLI tests passed.

The larger scroll-latency root cause was the vsync producer/consumer mismatch:
the broker emitted free-running 60 Hz DisplayEvents while the hosted HWUI
pipeline rendered about 30 FPS. Surplus events left Compose processing stale
frame timelines; the old run accumulated 657 DisplayEventDispatcher warnings.
A pure one-shot experiment stalled MAX (it does not continually issue
requestNextVsync), and SIOCOUTQ cannot inspect AF_UNIX seqpacket queues, so
neither experiment is retained. Instead `PENGUDROID_VSYNC_INTERVAL_US`
configures one consistent interval for the producer, event timeline and latest
vsync reply. Aurora/Hybris packages now default to 33333 us unless explicitly
overridden; QEMU and ordinary Linux keep the previous default.

With explicit 30 Hz vsync, two diagnostic swipes changed content after 14 ms
and 39 ms instead of 3172/2358 ms. With the automatic package default and no
PENGUDROID_VSYNC_INTERVAL_US override, two subsequent swipes changed content
after 281 ms and 290 ms, still eliminating the multi-second stall. The automatic
run had 41 dispatcher warnings over the whole log and no crash. Content hashes
measure pixel changes, not a semantic proof that every change is scroll rather
than a ripple, so the exact sub-frame/ripple components need separate analysis.
Evidence: `target/aurora/maxnext-vsync30.log`,
`target/aurora/maxnext-vsync-auto.log`, and
`target/aurora/maxnext-vsync-auto-after-swipes.png`.

The fixed 30 Hz producer was then replaced by true present-driven
backpressure. `eglSwapBuffers` calls
`__pengudroid_vsync_frame_presented()` only after successful presentation;
`PENGUDROID_VSYNC_ON_PRESENT=1` disables the free-running clock and emits one
following DisplayEvent per presented frame. The initial forced traversal and
requestNextVsync remain bootstrap paths. Explicit requests bypass the
producer's half-interval dedup: dropping one could freeze PIN/editor screens.
Present pulses are not gated on a new request because some MAX window
transitions do not issue one in time; gating them caused a one-frame regression.
Aurora/Hybris enables this mode by default while retaining the 33333 us
timeline interval and explicit overrides.
The explicit test had 3741 present notifications and zero dispatcher warnings.
The final automatic run had 3471 frames, zero dispatcher warnings, no crash,
and changed-content probes at 293/266 ms after down. Unlike the old
free-running modes, idle presentation no longer generates an independent vsync
backlog. Evidence: `target/aurora/maxnext-vsync-present.log` and
`target/aurora/maxnext-present-auto.log`.

The remaining PIN/static-page stall was later traced to a more fundamental
LIBGUI interposition bug: gleshim exported `BpDisplayEventConnection::
requestNextVsync` and `setVsyncRate` as aliases of a Status-only no-op stub.
Because libgui vtables are preemptible, native scheduling returned success
without sending `IDisplayEventConnection` request code 3. The hosted request
implementation now returns a real `binder::Status` and asks the PenguDroid
broker for a one-shot DisplayEvent directly. This avoids entering an
IPCThreadState on RenderThread after Hybris EGL has used the colliding Bionic/
glibc TLS slot. `PENGUDROID_VSYNC_ON_PRESENT=0` is the Aurora default; 1 retains
the previous present-pulse compatibility mode. On the device the hosted run
remained alive, PIN digits appeared without a second tap, and disabling the
very noisy vsync/gleshim traces restored the observed HUD rate from about 3
to 44 FPS. This verifies rendering and scheduling, not completion of MAX
authentication. The related `OneVideoRenderT → flushCommands` crash was the
same TLS collision. Since Hybris' internal DSO is not visible through the
wrapper's dlmopen handle, gleshim now finds the existing mappings through
`/proc/self/maps`, calls the real Bionic pthread functions by their verified
ELF offsets, and moves only libEGL's key to a separate Bionic slot (masked
index >= 16), migrating the current thread value. Android's key is unchanged.
The device accepted key 2 → 0x80000010, reached MAX's main UI and survived a
clean no-trace relaunch with ongoing frames and no new fatal signal.
Evidence: `target/aurora/maxnext-hosted-request.log`,
`target/aurora/maxnext-hosted-page-4s.png`, and
`target/aurora/maxnext-hosted-no-trace.png`.

An independent AArch64 startup crash can look like a vsync bug: the Android
`NativeDisplayEventReceiver::dispatchVsync` enters `GetReferent` with a small,
invalid `JNIEnv*`. On the GNU build, static TLS originally began at `TP+16`,
so ART's Bionic `Thread::Current()` slot at `TP+56` overlapped Rust's
`std::sync::mpmc::context` state. The CLI and GUI executables now link an
initialized 48-byte TLS prefix before `.tdata`. It reserves Bionic slots 2–7
without changing the two GNU TCB words. This must be real `PT_TLS` storage:
only raising the alignment could leave a gap that the GNU loader can reuse.
Verify with `readelf -lW` and `readelf -SW`: the 16-byte-aligned `PT_TLS` must
start at `.pengudroid_bionic_tls`, and other TLS data must follow that prefix.

A later Lipstick remap exposed a recovery case: the process stayed alive but
the last frame was old and the screen became black because pure on-present
had no producer to restart the loop. A bounded
`__pengudroid_vsync_input_wakeup()` now emits at most one pulse per 250 ms
when a real down arrives after at least 100 ms without a present. It does not
restart a free-running clock. Home/app-cover/resume was verified visibly;
`target/aurora/maxnext-wakeup-resumed.png` shows the restored UI.

MAX also has no root outside-click handler to clear editor focus. Optional
compatibility `PENGUDROID_CLEAR_FOCUS_ON_OUTSIDE=1` reads the focused editor's
global bounds on ACTION_DOWN, and defers View.clearFocus until after ACTION_UP
on the main Looper so the focus change cannot cancel the in-flight click. Aurora/Hybris enables it by default; an
explicit value of 0/false disables it. Verification:
`apphost: cleared text focus after outside tap`, `IME visible=false`, and the
full-height layout in `target/aurora/maxnext-outside-fix-after.png`.
The current MAX package default disables outside-tap hiding
(`PENGUDROID_CLEAR_FOCUS_ON_OUTSIDE=0`). Tapping an already focused editor
explicitly requests Maliit show; if host-initiated hiding left no focused
editor, a real editor hit-test is followed by `requestFocus()` on the main
Looper before showing IME. Statusbar dispatch is deduplicated by a global JNI
reference and `is_same_object`, not by the address of a temporary local
reference. Consequently repeated keyboard show requests do not repeatedly
apply the 132-px WindowInsets or DecorView fallback. Evidence:
`target/aurora/maxnext-statusbar-ime-final.log` contains one initial inset and
multiple subsequent IME show requests without another inset.

Persistent insets subsequently exposed a second MAX-specific geometry issue:
DecorView applied the 132-px status-bar inset and MAX's own toolbar listener
applied it again below `android.R.id.content`, while the host safe-area fallback
kept its margin. Release 390 measures the first visible app view below
full-content wrappers and suppresses/removes the host top fallback when that
view already starts at or below the requested safe area. The bottom/IME
fallback is unchanged. On Dialog-S, fresh launch and Chats, Calls and
Settings navigation all show one 132-px top inset instead of the previous
doubled gap; the process remains alive. Before/after evidence:
`target/aurora/maxnext-389-current.png` and
`target/aurora/maxnext-390-ready2.png`; navigation checks are
`target/aurora/maxnext-390-calls.png` and
`target/aurora/maxnext-390-settings.png`.

## Wayland output geometry and theme-derived Android density

Aurora package launches no longer hardcode 1080x2460 in their desktop entries.
Without explicit `--width/--height`, `CreateSurface(0,0)` selects the current
physical `wl_output.mode` with rotation applied. The launcher then reads the
actual `SurfaceGeometry` after the initial configure and exports those pixels
to Android. Explicit dimensions and `PENGUDROID_DISPLAY` remain overrides;
non-Aurora defaults are unchanged.

Independently, `dconf read /desktop/sailfish/silica/theme_pixel_ratio` is read
without modifying it, and Android gets
`densityDpi = round(theme_pixel_ratio * 1.5 * 160)` unless
`PENGUDROID_DENSITY_DPI` or `--density` is explicit. On Dialog-S the verified
values for MaxNext, PSB no-DGIS and Sberbank are Wayland 1080x2460, theme 1.75,
densityDpi 420 and DisplayMetrics.density/scaledDensity 2.625 (about 411x937
dp). Evidence: `target/aurora/maxnext-wayland-density.log`,
`target/aurora/psbmobile-wayland-density-nodgis2.log`, and
`target/aurora/sberbank-wayland-density.log`.

The same 1080x2460 / 420 dpi / 2.625 values are verified through the actual
Sailjail desktop-launch path for all three packages. Sailjail's `--private-bin`
hides the `dconf` executable, so the launcher uses `libdconf.so.1` and
`dconf_client_read()` in process instead of spawning `dconf`; the system setting
is still read-only. Evidence: `target/aurora/maxnext-sailjail-libdconf.log`,
`target/aurora/psbmobile-sailjail-libdconf.log`, and
`target/aurora/sberbank-sailjail-libdconf.log`.

The Aurora packaging script selects each package's own desktop file and source
icon (`maxnext.png`, `psbmobile.png`, or `sberbank.png`) before generating the
launcher sizes. A previous unconditional `maxnext.png` input was the reason all
three installed icons looked identical. `target/aurora/icons-home-after-fix.png`
shows the distinct MAX, PSB and Sberbank icons on their application covers.

MAX now uses the same theme-derived density as PSB and Sberbank; the temporary
`--density 320` override is removed. The former 420-dpi country route was created
correctly (visible, laid-out country views with alpha 1 and zero translation),
but its pixels remained stale only in the gralloc path. HWUI leaves its dirty
rectangle scissor enabled on some frames, and `glBlitFramebuffer` honors it.
The GPU Y-flip therefore copied only part of the frame. The flip now disables
`GL_SCISSOR_TEST` for its full-surface blit and restores the prior state; no CPU
readback is used. A real 420-dpi flag tap opens the populated country list with
correct flags and the 132-px statusbar/923-px IME safe areas. Evidence:
`target/aurora/maxnext-route420-realtap-open.png` and
`target/aurora/maxnext-route420-gralloc-fixed.log`.

Hardware evdev contacts which start inside the visible Maliit panel are
not dispatched to Android. The touch filter uses the same measured or
estimated bottom inset as layout. Gestures beginning above the panel retain their
move/up sequence. This prevents touches passing through the keyboard while
Maliit still receives the key. On the real country-list screen, a tap on `q`
produced exactly one IME commit and the expected Iraq/Qatar search results
without selecting an underlying country row:
`target/aurora/maxnext-final320-keyboard-filter.png`.

## Wayland clipboard

This section covers direct Wayland mode. The
[Qt host](AURORA_QT_HOST.md#fallback-text-selection-menu) uses `QClipboard`
instead.

Plain-text clipboard support connects Android `IClipboard` to Lipstick through
`wl_data_device`. Copy creates a `wl_data_source` offering `text/plain`,
`text/plain;charset=utf-8`, `UTF8_STRING` and `pid/<pid>`; selection serials are
tracked from real touch, pointer-button and keyboard presses. Source `send`
uses bounded writes, while paste selects a supported offer, calls `receive` with
a pipe, closes the local write end and reads with a 500 ms timeout. Selection
changes invalidate the read cache. Empty selections, invalid UTF-8 and oversized
payloads are handled without logging clipboard contents.

Android 17 operations include set/clear/get primary clip, description, has/hasText
and listener registration. The bounds-checked Parcel codec handles the native
interface header, typed-object presence, ClipDescription and plain CharSequence
items. Exact request ClipData bytes are retained for a subsequent get, preserving
label/timestamp/item layout byte-for-byte. Maliit Copy/Cut/Paste are explicit
protocol-v11 actions applied on the main Android Looper.

The opt-in `PENGUDROID_TEST_CLIPBOARD=1` smoke test uses the real Android
ClipboardManager set/get API. On the phone it reported a successful roundtrip,
selected the Wayland source, and Maliit Paste inserted `123` into MAX. Final
screenshot: `target/aurora/maxnext-clipboard-final.png`; log:
`target/aurora/maxnext-clipboard-final.log`. Status-bar/inset and IME changes
are deferred to the main thread, with no wrong-thread or DynamicLayout errors in
that run. Only plain text is currently supported; images, arbitrary MIME data
and primary-selection protocol remain future work.

## Android network smoke test

`PENGUDROID_TEST_NETWORK=1` starts a one-shot background diagnostic after the
first Android window appears. It uses the app's real Context and Android APIs to
check three distinct layers: `ConnectivityManager` active-network capabilities,
`InetAddress` DNS resolution, and an HTTPS GET to the fixed public
`https://www.google.com/generate_204` endpoint. Only capabilities, DNS success
and HTTP status are logged; application traffic is not captured. The UI thread
is not blocked. The flag is opt-in and has no effect during ordinary launches.

On Dialog-S the Android runtime reported INTERNET and VALIDATED capabilities,
successful DNS, and HTTPS status 204. This proves working TCP/TLS/HTTP, not just
the synthetic connectivity reply. The diagnostic also exposed and fixed Bionic
`getnameinfo` routing: numeric address/service formatting now uses local
`inet_ntop` formatting instead of an unnecessary reverse-DNS lookup. Result log:
`target/aurora/maxnext-network-final.log`.

## Android battery status under Qt-host

Qt-host reads the host battery level, charge status, and online power supply
from Linux `power_supply` sysfs. The guest exposes that snapshot through a
sticky `android.intent.action.BATTERY_CHANGED` reply to matching Android
receiver registrations, including queries with a null receiver. If there is no
readable system battery, no snapshot is invented. New queries can see changes
within two seconds; live broadcasts to existing receivers and the separate
`BatteryManager` property service are not implemented.

## Sberbank Online device probe

The user APK is `~/SberbankOnline.apk` (there is no `~/SberOnline.apk`), package
`ru.sberbankmobile` 17.15.0, with a launcher alias to `MainContainerActivity`,
15 DEX files and 32 ARM64 libraries. The original APK remained unchanged; a
read-only copy was pushed to the phone and de-bionic/version-stripped libraries
were added only to the development combined RPM under `target/`.

This probe fixed four generic launch issues: `<queries><provider>` entries no
longer require a component `android:name`; early ART helper provisioning now
honours `PENGUDROID_NATIVE_LIB_DIR` instead of always selecting noexec `/tmp`;
direct SSH launch falls back to a runtime-dir lock only when the privileged
shared-lock directory cannot be created; and Bionic `__fgets_chk` now uses its
correct `(buf, size, stream, buf_size)` argument order. The last fix removes a
libjpeg `/proc/cpuinfo` SIGSEGV caused by passing 0x400 as a glibc `FILE*`.

After these fixes `SbolApplication` and `MainContainerActivity` bound, launched,
resumed and rendered the visible Sber welcome/login screen. Screenshot:
`target/aurora/sberbank-after-fgets.png`; log:
`target/aurora/sberbank-after-fgets.log`. One run later called `System.exit(1)`
and closed its window (`sberbank-login-tap.png`); this was not proven to be a
button action. DEX analysis identifies the direct status-1 caller as
`nl/r.uncaughtException`: the Crashlytics branch calls System.exit only when the
default uncaught-exception handler is null. PenguDroid lacked RuntimeInit's
normal handler, so the original Throwable was not printed. The opt-in
`PENGUDROID_TRACE_EXIT=1` diagnostic installs RuntimeInit's logging/kill
handler to expose early application exceptions. The original Throwable has
not recurred in subsequent runs, so the underlying
exception remains unknown. SQLCipher also logs a missing `nativeOpen` JNI
method.

A separate signed `io.github.denizomer10.Sberbank` RPM now contains its own
executable, desktop entry, icons, original APK and prepared native libraries.
The currently installed development variant excludes four
`libcrashlytics*.so` files because their Bionic dependencies otherwise attempt
executable mappings from the noexec Documents runtime. The APK itself remains
unchanged; the full-native package is preserved separately under
`target/aurora/sberbank-rpm/`. With the three Hybris display properties set,
the clean standalone desktop launch renders the welcome/login screen through
automatic gralloc and remains alive. Evidence:
`target/aurora/sberbank-separate-clean-relaunch.png` and its `.log`. This is
still a development bundle, not a claim of full banking compatibility. 115 CLI
tests, the fortified-fgets regression and `git diff --check` passed.

## PSB Mobile device probe

`~/psbmobile.apk` is PSB Mobile 3.110.0 (versionCode 623), package
`logo.com.mbanking`, with launcher
`psb.com.mbanking.common.preloader.PreLoaderActivity`, 18 DEX files and 21
ARM64 libraries. Its original SHA-256 is
`a8757ee624455dc970590aebc22deea84ab3ae23eeb7dcc129d4a279118b6d50`.
The APK remains unchanged.

A separate signed `io.github.denizomer10.PsbMobile` development RPM contains
its own executable, `ПСБ` desktop entry, the APK's original icon, the original
APK and all 21 version-stripped ARM64 libraries. APM accepted and installed it
on Dialog-S. The first desktop launch reached application binding and provider
initialization, then died at PC 0 while loading CryptoPro native code.
`LD_DEBUG=files,reloc` isolated this to `libcspjni.so`: its 105-entry
`DT_INIT_ARRAY` has 104 relocated constructors followed by one unrelocated null
sentinel. Bionic skips that entry; glibc calls it. Native preprocessing now
trims trailing unrelocated null init-array entries while preserving relocated
zero entries. The device-verified `libcspjni.so` subsequently passed direct
`dlopen`, and the full app loaded both `libsupport.so` and `libcspjni.so` and
registered CryptoPro native methods. The ELF crate has regression coverage for
both cases (12 tests).

PenguDroid also performs the normal
`android.security.keystore2.AndroidKeyStoreProvider.install()` registration
from Zygote's JCA warmup before application binding. A real software Keystore2
AIDL backend now implements service/security-level/operation handles, app-scoped
AES-128/192/256 GCM key generation/import/get/list/delete, purpose checks,
nonce generation, AAD/update/finish/abort and service-specific errors. It uses
host OpenSSL EVP rather than a handwritten cipher and reports
`SECURITY_LEVEL_SOFTWARE`, never TEE/StrongBox. Persistent records use an atomic
app-private file below `$PENGUDROID_PREFIX/keystore2`; the device directory is
0700 and the file is 0600. This is OS-file-backed software key storage, not a
claim of hardware-backed banking security. Key/plaintext/ciphertext contents
are not logged.

The opt-in `PENGUDROID_TEST_KEYSTORE=1` JCA test passed the real Android
KeyGenerator/KeyStore/Cipher generate/get/encrypt/decrypt/delete path on the
phone. Unit tests cover descriptor/parameter Parcel roundtrips, the NIST
AES-256-GCM vector and modified-tag rejection. PSB then progressed through
AndroidX EncryptedSharedPreferences and Tink validation. Evidence:
`target/aurora/psbmobile-keystore2-keyid.log`.

The next independent startup blocker is DGis native code. A missing
`pthread_atfork` export was added and forwarded; DGis then entered native
`DGis.initialize` and crashed at `libdgismap-2.3.0.so+0x1147c0c`, in a loop
indexing the `_ctype_` table through a corrupted pointer. This is outside the
Keystore2 backend. Evidence: `target/aurora/psbmobile-atfork.log` and the
earlier native diagnostics `target/aurora/psbmobile-lddebug.log`.

DGis is used by the offices/ATMs map and is not required to reach the first
unauthenticated Activity. The target-only diagnostic
`target/aurora/psbmobile-nodgis.apk` changes only
`DgisInteractor.b(): void` in `classes5.dex` to `return-void`; the original APK
and regular RPM are unchanged. On the phone this copy completed `AppContainer`,
launched `PreLoaderActivity` and then `MainNoAuthActivity`, rendered through
gralloc and remained alive. A visible PSB splash/loading screen with its
spinner is captured in `target/aurora/psbmobile-nodgis.png` and
`target/aurora/psbmobile-nodgis-later.png`; lifecycle and rendering details are
in `target/aurora/psbmobile-nodgis.log`. With the subsequent automatic
`qt_extended_surface.raise`, the same diagnostic copy opened as a full-screen
window and showed the PSB welcome screen with Login and bank-onboarding
buttons: `target/aurora/psbmobile-raise.png` and
`target/aurora/psbmobile-raise.log`. This does not make the map feature usable
and does not prove the login flow. The no-DGIS copy is development evidence,
not a production banking package.

Network startup exposed three separate compatibility details. The real
`android:networkSecurityConfig` and `usesCleartextTraffic` values are now copied
from the manifest into `ApplicationInfo`; other applications do not inherit a
global cleartext exception. PSB's own config does not permit HTTP to
`nuc-cdp.voskhod.ru`, so that secondary request is still rejected correctly.
The visible offline banner had a different cause: its monitor starts in
DISCONNECT and waits for `CONNECTIVITY_CHANGE`. PenguDroid now supplies sticky
replies for both Android-17 registerReceiver transactions, an initial
`IMessenger` `CALLBACK_AVAILABLE` for modern NetworkCallbacks, and main-thread
sticky delivery through real LoadedApk ReceiverDispatchers whose
`getExpectedAction()` matches. The receiver then calls the published
`getActiveNetworkInfo().isConnected()` itself.

The red "Нет связи с сетью" banner is gone and the full bottom navigation is
visible in `target/aurora/psbmobile-network-direct.png`; the corresponding log
records delivery after both PreLoaderActivity and MainNoAuthActivity resumes,
without Binder/parcel failures. This is a verified connectivity-monitor fix,
not a claim that every bank endpoint or login succeeds. See
`target/aurora/psbmobile-network-direct.log`.

Opening the login pager then exposed a missing platform NFC initializer:
`NfcAdapter.getDefaultAdapter()` threw because `NfcServiceManager` itself was
null. PenguDroid now installs the ordinary framework NfcServiceManager but does
not publish an `nfc` Binder service or emulate hardware. Consequently the
adapter query returns null and Android logs `this device does not have NFC
support`, rather than throwing UnsupportedOperationException. The Login button
now reaches the card/login form and the process remains alive; see
`target/aurora/psbmobile-nfc-absent-login3.png` and
`target/aurora/psbmobile-nfc-absent.log`. No credentials or authenticated
banking operation have been tested.

The newer [Qt-host NFC reader bridge](../runtime/nfc/README.md) publishes an
adapter only to an APK declaring NFC when the Aurora sandbox also grants NFC
and a real `nfcd` adapter is available. The no-adapter behavior above remains
in effect for other launches.

## Runtime work still required

1. Run a native ARM64 `NativeActivity` fixture on the device as well; verify
   EGL/GBM/dma-buf and Firejail. The validated device Compose path uses SHM.
2. Audit the remaining AArch64 Bionic/glibc ABI boundaries on device. Successful
   cross-compilation does not prove those layouts or ART compatibility.
3. Validate audible PulseAudio output on the device. The shared audio backend
   now uses `libpulse-simple` first, with `pw-cat`/`aplay` fallback and
   `PENGUDROID_AUDIO_BACKEND=pulseaudio` for an explicit device test.
4. Re-test NewPipe through the fixed cond/PNG path. Add real text-input support;
   audb pointer input works, while `audb text` currently does not reach Compose.
   Vulkan remains outside this stage.
5. Implement native runtime provisioning and reduce its disk footprint.
6. Complete sandbox lifecycle and application-data tests. Developer signing,
   audb installation and the visible Compose lifecycle have passed only with
   the separate combined test package.

### Future goal: minimize and split the Android runtime image

Reduce the prepared multilib GSI into architecture-specific runtime packages
and remove files that the hosted runtime does not consume. Measurements below
come from the local Android 17 ARM64 runtime in `runtime.rpm`; they are a
packaging goal, not yet a validated minimized runtime. The baseline contains
2345.5 MiB of regular files and produces a 1140.2 MiB `tar.gz`.

| Experimental variant | Extracted regular files | gzip archive |
| --- | ---: | ---: |
| Current multilib tree | 2345.5 MiB | 1140.2 MiB |
| Drop packed APEX/CAPEX originals | 1863.2 MiB | 820.2 MiB |
| ARM64-only, without packed originals | 1691.0 MiB | 731.6 MiB |
| ARM32-only, without packed originals | 1301.9 MiB | 599.5 MiB |

Implement this in stages:

1. Delete the 310.9 MiB of `system/apex/*.apex|capex` and 171.4 MiB of
   `system/system_ext/apex/*.apex` after successful extraction and validation.
   The current launcher consumes expanded APEX directories, not these packed
   copies. `tools/art/unpack-apex.py` currently retains them deliberately.
2. Make `tools/prepare-android17.py --arch arm64|arm` prune the opposite ABI
   instead of merely selecting its validation view. Remove opposite-arch ELF
   files and matching `framework/{arm,arm64}`, framework/application OAT and
   ART paths. This removes 172.2 MiB of ARM32-specific files from the ARM64
   tree or 561.3 MiB of ARM64-specific files from the ARM32 tree. Preserve all
   selected-ABI ART images, boot-classpath JARs, ICU/tzdata, framework
   resources, fonts and required native-library closures.
3. Consider an aggressive, separately tested profile for preinstalled system
   APKs. There are 136 APKs other than WebView and `framework-res.apk`,
   occupying 561.6 MiB, plus 13.6 MiB of application OAT/ART artifacts. No
   direct hosted-runtime consumers were found for those APKs, but this needs
   application regression testing. Do not remove whole APEX directories:
   many modules still contribute boot-classpath JARs.
4. Move the 215.9 MiB WebView provider to an optional runtime package where
   possible. Its APK still contains 127.4 MiB of ARM64 and 73.8 MiB of ARM32
   native payload. Do not simply delete one ABI from the APK: doing so
   invalidates the signature verified by `webview.rs`. ABI-specific WebView
   requires a properly signed provider artifact.
5. Optionally hardlink identical expanded libraries during packaging. Exact
   duplicates account for 38.3 MiB in the measured ARM64-only tree; this
   overlaps with, and is not additive to, all other savings.

Validate any minimized image with sysroot detection, ART/CheckJNI startup,
Compose and NativeActivity rendering, WebView, audio/media and representative
ARM64 and ARM32 applications. Prefer collecting actual runtime file accesses
before enabling the aggressive APK/native-service pruning profile.

Do not distribute this package as a working Android compatibility layer yet.
