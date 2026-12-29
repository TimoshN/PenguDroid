# Standalone Android 17 Bionic process (experimental)

`pengudroid bionic` is separate from the desktop and Aurora Qt launchers.
It starts the Android dynamic linker in a **different process** with a
private filesystem view. The supervisor uses glibc; the guest uses the
Android linker, libc, libm, libdl, ART and native loader from the same
multilib Android 17 GSI. There is no host shim, de-bionic pass, manual
relocation, native bridge, or fallback to the glibc launcher.

This is a way to run Android PIE programs and Java entry points with JNI,
not an Activity launcher. A launcher Activity is **not** a Java main class.

## Requirements

- Linux with unprivileged user, mount and PID namespaces and
  `/usr/bin/bwrap`. The process also gets a private network namespace.
  Use only trusted inputs: this is not Android's per-UID security model.
- A matching ARMv7 or AArch64 Linux build for direct execution. On an
  x86-64 development machine explicitly select `--qemu` and install
  `/usr/bin/qemu-arm-static` and/or `/usr/bin/qemu-aarch64-static`.
- A full, freshly extracted **CP2A.260605.012** multilib ARM GSI, not a Qt
  RPM's data-only sysroot, an ABI-rewritten library directory, or the
  device's vendor tree. See [runtime setup](ANDROID17.md). Review the
  image license before downloading; Android files are not in this repo.
  Extraction requires debugfs and a version of fsck.erofs supporting
  `--extract=DIR` and `--no-preserve-owner`.

```sh
root="$PWD/.toolchain/bionic-api37"
python3 -B tools/prepare-android17.py --arch arm64 --output "$root" --download
cargo build -p pengudroid-cli
pd=target/debug/pengudroid

# An Android PIE with the appropriate /system/bin/linker[64] interpreter:
"$pd" bionic --sysroot "$root" --arch arm64 --qemu \
  --exec "$root/system/bin/toybox" -- uname -m

# APK(s) in installation order; list the selected ABI's dependencies.
"$pd" bionic --sysroot "$root" --arch arm --qemu --apk base.apk --list

# DEX, DEX-containing JARs, base or split APKs with a Java main(String[]).
"$pd" bionic --sysroot "$root" --arch arm64 --qemu \
  --classpath base.apk --classpath split.apk --main example.Main -- arg1 'arg 2'
```

Omit `--qemu` on a matching native build. No authorization, account or
package installation is performed. `--list` invokes Android linker's
own dependency listing on each DSO. A successful listing does not prove
relocation, constructor execution, JNI registration or app startup.

## Process boundary

The supervisor validates the API level and the guest ELF class/machine.
[SHA-256 pins](../crates/pengudroid-cli/src/bionic/CP2A.260605.012.sha256)
cover the selected linker, Bionic libraries, dalvikvm and libart extracted
from the pinned runtime and ART APEXes. These are consistency checks, not
verification of every file in an untrusted sysroot. The two ABIs have
different pins, ELF layouts, entry points and library paths. Do not repair
a mismatched image in place; prepare another tree.

The supervisor mounts the system tree and input files read-only, with
`/apex` referring to the extracted system APEXes. It generates a private
`/linkerconfig/ld.config.txt`. The default platform namespace is visible;
the named boot-JAR namespaces share its platform libraries. This is a
minimal standalone configuration, not the complete device linker policy.
Only the guest class path contains the supplied APKs. Selected APK DSOs
are extracted byte-for-byte, checked for ABI and duplicate names and
mounted at `/app/lib`. Only dependency listing adds that directory to
`LD_LIBRARY_PATH`; ART uses its class loader and `java.library.path`.
The guest sees neither the user's home nor the host environment. Its
`/data` and `/tmp` are disposable tmpfs mounts. The private PID namespace
also avoids overflowing 32-bit Bionic's 16-bit mutex owner IDs on Linux
hosts with large PIDs. Do not change the host PID limit.

## Validation

```sh
cargo test -p pengudroid-cli --lib bionic::tests
R8_JAR=/path/to/r8.jar bash fixtures/bionic/run.sh "$root" "$pd"
```

The smoke test needs a JDK, D8, zip, clang and LLD. Override `JAVA`,
`JAVAC`, `CLANG` or `LLD` as needed. It builds an APK-layout ZIP from
source, loads two dependent Android libraries via System.loadLibrary,
checks JNI_OnLoad, thread-local state, per-thread TIDs, floating-point
calls and actual libc/ART/guest mappings. To additionally resolve a
trusted APK's declared Application and factory classes without initializing
them, append `APK ApplicationClass [FactoryClass]` after the binary path.
The probe DEX is supplied separately and never added to the original APK.

## Not yet integrated

This process does not boot Android init, property service, system_server
or zygote. The hosted Binder broker, Qt windows, input and rendering are
not connected to the guest. The standalone VM uses dalvikvm, not the
framework JNI registration path of app_process. The latter requires a
real Android property area (including the product ABI lists). Merely
mounting build.prop does not provide it.

## Compare native providers from two local RPMs

[The comparison fixture](../fixtures/bionic/compare/run.sh) accepts trusted
RPMs for the **same architecture**: a hosted Qt build with original APK
libraries and separate guest providers, and a portable framework build. It
runs an identical independent NDK DSO on both paths in QEMU and does not
extract or execute the application. In addition to the portable test tools
it needs rpm2cpio, cpio, the matching GNU cross compiler and Aurora sysroot
(`AURORA_SYSROOT`, defaults to the 5.1.3.85 PSDK target).

```sh
export ANDROID_NDK_HOME=/path/to/android-ndk-r27c
bash fixtures/bionic/compare/run.sh hosted.rpm portable.rpm
bash fixtures/bionic/compare/run.sh --current-platform hosted.rpm portable.rpm
```

By default both sides use the packaged binaries. The second command
recompiles only the portable platform adapter in a disposable copy and
requires all path probes to pass. It never writes to the original packages.
The probe compares identical framework and core JARs before opening them
through their Android paths, including absolute paths with a non-directory
fd and creation relative to a real directory fd.

The last two columns are hosted and portable. `loader` checks constructors,
dladdr and program-header enumeration. `api` reads back device and target
SDKs (target 34 in the test). `nonempty` reports only whether a property
returns a nonempty string, not the value. `ndk` tests one symbol per public
library in the pinned GSI, excluding the optional HWASan runtime: 1 means
load and lookup succeeded, 0 means load failed, -1 means lookup failed.
`provider` checks availability of the selected platform DSOs. `relative`
checks DT_STRTAB, DT_SYMTAB and hash pointers in memory: 1 means relative,
0 not enumerated, -1 invalid or incomplete, -2 multiple matches. This is
a native namespace comparison, not a test of Java class-loader visibility,
hardware services or the result of an application's JNI_OnLoad.

## Aurora: measure inside the app sandbox

The [regular-profile probe](../tools/diagnostics/aurora-bionic-probe/)
runs separately from the Qt app, without optional permissions. Launch it
through Aurora's application manager, not SSH. Build locally with the
Aurora 5.2.0.180 PSDK, a regular development certificate, NDK r27c
(`ANDROID_NDK_HOME`) and the stock tree above. Only opt into the additional
AArch64 test on a multilib device with a 64-bit kernel:

```sh
PROBE_MULTILIB=1 bash tools/diagnostics/aurora-bionic-probe/build.sh armv7hl
bash tools/diagnostics/aurora-bionic-probe/build.sh aarch64
```

These local test RPMs contain Android runtime files; do not redistribute.
The app writes `~/.local/share/io.github.denizomer10/PenguDroidBionicProbe/report.txt`
and exits. Check that the report was replaced and ends in `complete`.
Each test is a separate child: a signal is a failure of that test, not
evidence that the program reached main. File access flags alone do not
prove Binder or property service functionality. The probe never requests
a property change, mounts a filesystem or starts a VM.

Observed with the ARMv7hl RPM on a 4.9.190 AArch64 kernel (not a native
AArch64 Aurora installation), release 1.0-8:

- The launcher applied seccomp mode 2 with no effective capabilities.
  User namespaces returned EINVAL; new mount and PID namespaces returned
  EPERM. There was no bubblewrap. Shared file and memfd mappings across
  fork and a local socket pair worked. Shared memory does not redirect
  Bionic's fixed `/dev/__properties__` path.
- The system property index opened read-only. The device's getprop and
  the probe's own AArch64 NDK executable both read SDK 29, both ABI lists
  and native bridge 0. The latter used the platform linker and Bionic.
  With the device runtime APEX library directory in its child-only search
  path, it loaded the device's libart.so and resolved JNI_CreateJavaVM.
  No VM was created. The usual core JAR, framework.jar and app_process
  paths were absent. This is not a complete Android installation.
- The same ARM32 NDK program aborted in the device linker querying the
  process personality. A separate read-only personality query was denied.
- Both unmodified API-37 linkers aborted before guest main on
  MADV_WIPEONFORK; a separate anonymous private page test returned EINVAL.
  A mount namespace alone would not fix this kernel incompatibility.
  The [Packager compiler](PACKAGER.md) has its own adaptations; this probe
  does not apply them to the Android runtime.

## Portability requirement for Aurora

The device Android layer is **diagnostic only**, never a prerequisite or
fallback. Some Aurora devices have no Android files at all. The backend
must supply a matched linker, Bionic, ART, boot classes, framework and
guest property storage for each ABI. It must not import device Android
properties or rely on vendor APEX paths. Keep testing with no host Android
installation, including when host environment variables point elsewhere.

## Aurora portable prototype (separate diagnostic RPM)

This opt-in experiment does **not** use the desktop namespace setup.
It executes a bundled NDK program and, optionally, a core Java/JNI
fixture using bundled Android 17 ART. The Qt launcher and Packager are
unchanged. This is not a full AOSP rebuild, an Activity launcher, a
virtual filesystem, or a security boundary for untrusted code.

Prepare the multilib GSI above. For the build-time property writer use
the matching AOSP Bionic sources; the build checks the commit and the
tracked libc tree. The toolchain also needs both GNU cross GCC/binutils
toolchains, qemu-aarch64-static, and, for the DEX fixture, a JDK and D8.
The RPM test uses Linux bubblewrap and static QEMU binaries on the build
machine only.

```sh
git clone --depth 1 -b android-17.0.0_r1 \
  https://android.googlesource.com/platform/bionic .toolchain/bionic-aosp-17
export ANDROID_NDK_HOME=/path/to/android-ndk-r27c R8_JAR=/path/to/r8.jar
probe=tools/diagnostics/aurora-bionic-probe
PROBE_ART=1 PROBE_MULTILIB=1 bash "$probe/build.sh" armv7hl 11
PROBE_ART=1 bash "$probe/build.sh" aarch64 11
for arch in armv7hl aarch64; do
    bash "$probe/test-portable.sh" target/aurora/bionic-probe/"$arch"/rpm/RPMS/"$arch"/*-1.0-11."$arch".rpm
done
python3 -B tools/test_aurora_bionic.py
```

Use `PROBE_PORTABLE=1` instead of `PROBE_ART=1` for the NDK-only test.
Omit `PROBE_MULTILIB` on a 32-bit-only target. Use distinct release numbers
for different test payloads. Without either portable flag the historical
device capability probe runs instead. Do not redistribute test RPMs.

[Staging](../tools/stage-aurora-bionic.py) verifies the source files and
works only on new private copies. The linker and libc use the same pinned
kernel compatibility changes as the compiler, plus private paths for the
linker config and property store. The isolated default linker namespace
searches the packaged ABI directory. The supervisor reserves fd 198 for
that read-only directory before exec. The directory must remain open and
its files must be root-owned and not group/world writable, as installed by
APM. No root privileges are needed by the running app. This convention is
for controlled child processes; it is not transparent to programs that
close or repurpose inherited descriptors.

The build compiles AOSP prop_area.cpp and prop_info.cpp with the NDK.
[The writer](../tools/aurora-bionic/properties.cpp) builds an immutable,
single-file Bionic property area. It includes the verified GSI's build ID,
date, release, primary ABI, native bridge setting and CPU ABI lists, not a
copy of the device property
database. Both linker and libc use Bionic's existing read-only
ContextsPreSplit reader. There is no writable property service. The ART
payload uses [pinned unmodified ART binaries and boot JARs](../tools/aurora-bionic/art-api37.sha256)
and interpreted execution without a boot image. Optional system metadata
lookups by ART may still fail; tests run without any host Android tree.

Release 1.0-11 ran under the regular profile with no optional permissions
on the same ARMv7hl phone. The signed multilib package ran native 32- and
64-bit guests on the phone's 64-bit kernel. Both passed the API-37
property, dlopen, floating-point, TLS, DEX and two-thread CheckJNI tests.
The Java fixture verifies actual ART and libc mappings. The native AArch64
Aurora RPM was only tested via QEMU. Neither 1.0-11 test launches an APK or installs providers.

## Framework, hosted Binder and Qt (API 37 fixture)

`PROBE_FRAMEWORK=1` adds [app_process](../tools/aurora-bionic/framework/),
the framework boot JARs, system resources, a small set of fonts, the
platform compatibility metadata and the native dependency closure. Both
[the input hashes](../tools/aurora-bionic/framework-api37.sha256) and
[the logical boot class path](../tools/aurora-bionic/framework-api37.bcp)
are specific to this multilib GSI. The host JAR is a trusted bootstrap;
the APK itself is **not** on the boot class path. libnativeloader sees
the named platform namespaces, linked to the private ABI directory.

`PROBE_WINDOW=1` also builds a Qt diagnostic presenter. In addition to
the core prerequisites set `ANDROID_JAR` to an Android SDK android.jar
(tested with android-34). Install the Rust 1.93 standard libraries for
`armv7-linux-androideabi` and `aarch64-linux-android` and fetch the
workspace dependencies before running the offline build. The host and the
Android support libraries intentionally use **different** toolchains.

```sh
probe=tools/diagnostics/aurora-bionic-probe
PROBE_WINDOW=1 PROBE_MULTILIB=1 bash "$probe/build.sh" armv7hl 17
PROBE_WINDOW=1 bash "$probe/build.sh" aarch64 17
for arch in armv7hl aarch64; do
    bash "$probe/test-portable.sh" target/aurora/bionic-probe/"$arch"/rpm/RPMS/"$arch"/*-1.0-17."$arch".rpm
done
```

The QEMU test requires Pillow and checks the **offscreen** frame,
three shared-memory transfers and stopping with a frame in flight, not
the Qt window. To test presentation launch the regular RPM through the
Aurora application manager. The diagnostic has no optional permissions.
By default it runs the packaged [SimpleActivity](../fixtures/simple-activity/)
APK, not a user-installed application. The label inside that fixture says
“AArch64” on both ABIs; use the process logs, not the label, for ABI checks.

- Android's own app_process initializes the VM and registers framework
  natives. Its private platform adapter maps framework files into the RPM,
  creates memfd-backed shared memory and connects libbinder to the
  [Android build of the shared PenguDroid Binder driver](../crates/pengudroid-bionic-binder/).
  It is not a full device filesystem, real system_server or hardware HAL.
- The bootstrap reads transaction IDs from the API-37 Stubs, prepares a
  virtual display, parses the archive, publishes the fixture metadata and
  sends BIND_APPLICATION through ActivityThread.H. The main Looper dispatches
  bind before the Activity callback. ActivityThread.performLaunchActivity
  uses the LoadedApk and manifest factory for creation; Instrumentation
  runs the rest of the offscreen lifecycle. This is not a complete
  ActivityTaskManager/WindowManager stack.
- The bootstrap installs the AndroidKeyStore JCA provider normally registered
  by ZygoteInit. Its hosted Keystore2 store is per package and software-only,
  not a TEE. When the host has no notification channels or Wi-Fi displays,
  the respective queries return a typed empty list and an unavailable
  WifiDisplayStatus, rather than null. The public NDK list includes the
  pinned platform libjnigraphics and libOpenSLES on both ABIs.
- On systems without the Android nice limit, ART/libutils priority hints
  for local threads are bounded by the current nice value and RLIMIT_NICE.
  Bionic performs the actual operation and reports failures. Direct NDK
  priority calls from application libraries aren't remapped.
- The software host uses an API-37 ViewRootImpl and its AttachInfo to
  dispatch attach before measure and detach before destruction. It skips
  the constructor's speculative gralloc prefetch because this runtime
  has no mapper HAL. The host still performs layout and draws into a
  480×720 bitmap, not a SurfaceFlinger window. Check
  `display/<package>/frame.png` (or `display64/<package>/frame.png` for a
  multilib build) next to report.txt. In window mode only the host ABI
  presents live: a socket pair grants a single outstanding write to a
  shared ARGB buffer. Qt copies it into a QQuickPaintedItem. This timed test
  closes after 15 seconds of presentation. The primary Qt pointer is
  translated from the letterboxed viewport into ACTION_DOWN/MOVE/UP/CANCEL
  on the main Looper. There is no multitouch, IME, hardware composition,
  accelerated TextureView or automatic WindowManager traversal.
- This remains separate from the normal Qt APK launcher. Use only a trusted
  test payload. The diagnostic ID owns its own data, not the data of any
  installed production package. All payloads in the same diagnostic ID
  share an OS security principal: per-package folders are not a sandbox.

Release 1.0-15: the regular ARMv7hl package completed both the AArch64
offscreen and ARMv7 Qt runs twice on the same multilib phone. The decoded
frames matched the QEMU fixture on both ABIs. The Qt window reported 62
and 61 submitted frames, then activity destruction and status 0. Unlike
1.0-14 the presenter queues a stop request and keeps the channel open
until the guest is reaped. The host-native AArch64 Qt window has **not**
been tested on an AArch64 Aurora installation.

Release 1.0-23: the original signed Telegram 13.4.6 APK reached its
welcome screen on both guest ABIs in QEMU and on the same multilib
Aurora ARMv7hl device. The device's two 480×720 PNGs matched byte for
byte, including the title, text, page indicator and start button. The
ARMv7 Qt window presented 59 frames before timed shutdown. The animated
TextureView was absent. No sign-in, networking or messaging was tested;
this is a first-screen result, not a production client.

Release 1.0-24: MAX 26.46.1 reached the phone-number screen on both
guest ABIs in QEMU and on the multilib ARMv7hl device. The device frames
matched byte for byte. No number was entered and no sign-in was attempted.
The QEMU run also logged missing RenderScript and media JNI libraries;
the login screen does not imply these features work.

## Single base APK on the portable framework

`pengudroid bionic stage-apk APP.apk NEW_DIRECTORY arm arm64` stages a
byte-for-byte copy and selects the enabled exported MAIN/LAUNCHER component
from the binary manifest. The launcher name is distinct from an alias's
target class. The staging command does not execute or authenticate the APK.
It rejects collisions, wrong ELF class/machine, missing requested ABIs and
split-only inputs. Use only the ABIs available in the APK.

The diagnostic builder invokes this command automatically. A supplied
`PROBE_APK` selects a signature-verifying guest build. Only the default,
unsigned repository fixture uses the unsigned test build; there is no
unsigned fallback on a verification error.

```sh
probe=tools/diagnostics/aurora-bionic-probe
apk=/absolute/path/to/trusted.apk
PROBE_FRAMEWORK=1 PROBE_MULTILIB=1 PROBE_APK="$apk" bash "$probe/build.sh" armv7hl 18
bash "$probe/test-portable.sh" \
    target/aurora/bionic-probe/armv7hl/rpm/RPMS/armv7hl/*-1.0-18.armv7hl.rpm "$apk"
```

With a supplied APK the QEMU test compares it with the original, runs
headless in private tmpfs, sends no gestures and reports failure if the
Activity does not render. The host can optionally build with
`PROBE_TRACE_STARTUP_EXCEPTION=1` for exception class names and the numeric
status of an ART JNI version error. The original throwable is rethrown;
no app messages, signatures or code are substituted. Never distribute
diagnostic packages containing private APKs.

Android's archive parser supplies ActivityInfo, ProviderInfo and
ApplicationInfo. ApkSignatureVerifier verifies the file against the
target SDK's minimum scheme before the guest class loader runs.
The host publishes PackageInfo/ApplicationInfo variants for metadata and
signing queries, registers provider authorities and supplies the selected
process's enabled providers in descending initOrder. Original APK libraries
are separate from platform libraries, resolved by Android's application
class-loader namespace. Split APKs, secondary processes and arbitrary
Activity transitions are not implemented here.

The private platform adapter maps the pinned boot JAR locations, not
arbitrary paths with matching filenames. It also maps the staged APEX
time-zone and ICU data subtrees to their private copies. File metadata
queries use the same path translation as open and openat, then delegate
to Bionic for flag, dirfd and ABI handling. This is not a virtual filesystem:
direct syscalls and directory enumeration are not covered by these checks.

The adapter maps logical /data paths to ANDROID_DATA and delegates
statfs/statvfs (including their 64-bit variants) to the guest libc. This
lets SQLiteGlobal obtain the actual block size through StatFs("/data").
The components fixture checks the block geometry against the app data
directory and exercises opening and writing a local SQLite database.

The portable process keeps its real Linux UID. The package service exposes
the installed package through getPackageUid, getNameForUid and
getPackagesForUid using that UID, not an invented Android application ID.
Queries for a missing package or a different user return INVALID_UID. This
one-package model does not provide Android user isolation or shared UIDs.
For the hosted package and current user, getInstallSourceInfo describes a
local file without an Android installer, initiator or update owner. Other
package names return a null typed object. JobScheduler's namespace and
snapshot queries return typed empty lists; this does not schedule jobs.

Each ABI keeps the original per-package directory for the default storage
context. A sibling directory backs the other context, selected according to
the framework's default-to-device-protected-storage flag. This separates
file namespaces, not encryption keys or lock state. Files written before
the separation remain in the original directory; no migration is attempted.

The independent [components fixture](../fixtures/bionic/components/) exercises
a non-launcher first Activity, launcher alias, manifest factory, provider
order and process isolation, JNI, target SDK propagation, the public NDK
library namespace, Binder UID and signing queries, separate storage
contexts, install source and pending jobs, AndroidKeyStore lookup,
notification channel enumeration, a
foreground HandlerThread, and view attachment and detachment. During
attachBaseContext it also loads its JNI library, reads a
framework string and checks the default display and user unlock query.
Its file checks cover framework resources, boot JARs, font configuration
and time-zone data. For each path the mask 1023 means all eight native
checks (access, faccessat, stat, lstat, fstatat, fstatat64, fopen, fopen64)
and both Java checks (FileInputStream and Os.stat) passed. Two nonexistent
JAR locations and a path with a missing parent must not resolve. Availability
of the settings provider is reported separately without reading or writing
any settings; the standalone backend does not currently register one.

Build with JDK, R8, NDK,
`ANDROID_JAR`, `AAPT2`, `APKSIGNER_JAR` and an Android debug keystore:
`bash fixtures/bionic/components/build.sh /tmp/Components.apk`.
Pass this test APK as `PROBE_APK` in the example above.

### Testing signed applications without installing an RPM

Use the same NDK, JDK, Android JAR, R8, pinned GSI and AOSP checkout as
the framework builder, plus bubblewrap, static QEMU and a static host C
toolchain. From the project root:

```sh
PROBE_TRACE_STARTUP_EXCEPTION=1 bash tools/diagnostics/aurora-bionic-probe/test-apks.sh \
  .toolchain/bionic-api37/system/priv-app/DocumentsUI/DocumentsUI.apk \
  /path/to/another-signed.apk
```

The runner builds the platform once and verifies each staged APK in
app_process. Each ABI runs separately with read-only inputs, private tmpfs
data and no network, gestures, device permissions or host Android. The
default timeout is 400 seconds per launch (override with `PROBE_TIMEOUT`).
Use only trusted APKs. An unsupported ABI or failed run does not skip the
remaining cases. The final status is nonzero if any case failed.

A pass requires the guest to acknowledge three 480×720 display requests
at least half a second apart, at least one frame with different visible
pixels on the same row, and normal Activity and process exit.
This rejects a blank screen with just a status-bar gradient. It is still a
heuristic, not proof of usable UI; a splash screen may also pass. No
images are exported. The optional exception trace prints types and numeric
JNI status, not application messages. A crash on a background thread can
end the guest without a main-thread exception report.
