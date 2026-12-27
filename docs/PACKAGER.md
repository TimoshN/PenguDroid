# PenguDroid Packager: APK → RPM on the device

`io.github.denizomer10.PenguDroidPackager` is a standalone Aurora OS application
(Qt 5.6 + QML + Silica, written in C++ only — no Rust and no Python) that builds
an installable, signed RPM from an Android APK or XAPK. By default the generated
package uses the [Qt presentation host](AURORA_QT_HOST.md). The original APKs
are included unchanged, their native libraries are de-bionic'd, and the package carries
PenguDroid, the minimized Android 17 runtime, and its own launcher entry and
icon. The gear on a generated app's cover opens information and log export;
leave `Documents` enabled to write a timestamped log there. The whole flow
runs on the phone; no build host or `rpmbuild` is needed.

- The Qt host provides the PenguDroid loading screen, Android window and input
  integration, and the Aurora file picker. Templates with the required libraries
  enable HIDL Codec2 (AVC and AAC; Opus is optional on ARMv7).
- A Qt host built with the RuntimeManager headers can receive [browser
  callbacks](AURORA_QT_HOST.md#returning-from-the-aurora-browser) via OpenURI.
  Rebuild the app RPM to register its literal routes; replacing the runtime
  binary alone does not change Aurora's desktop registration.
- System WebView is on by default and can be turned off in the form. It uses
  the original signed provider APK, separate prepared native libraries, and an
  **in-process renderer** (not an isolated Android renderer). ARMv7 can still
  show blank system-font text in WebView.
- Packager adds microphone and Camera2 launch options only if the Android APK
  requests those permissions and the corresponding Sailjail checkboxes are
  selected. Camera2 photo/preview uses a foreground grant; video additionally
  needs Codec2 AVC/AAC encoders and microphone access. This is not a full Android camera
  HAL or MediaRecorder implementation. NFC remains limited to the supported
  read-only bridge and requires the APK and Sailjail permissions.
- For foreground GPS, the APK must declare `ACCESS_FINE_LOCATION` and the
  package must request Aurora `Location` (`--permission Location`). See
  [Android LocationManager](AURORA_QT_HOST.md#android-locationmanager).
- ART JIT remains the default. Packager can also [compile the application's
  DEX ahead of time](#optional-app-aot-in-packager). In a generated app,
  open the cover gear → **Настройки запуска** to disable packaged AOT or
  select the interpreter for the next launch. Rebuild existing RPMs to
  update their embedded launcher and runtime.

## Opening a package from Files

Open a local APK or XAPK in Aurora's file manager and choose **PenguDroid
Packager**. The app handles RuntimeManager `OpenURI` as well as a local path
or `file:` URL supplied at launch. It selects the file for analysis and opens
the same configuration form as the built-in picker. No build starts until
you press **Собрать RPM**. If the worker is busy, the latest new selection
waits for it to finish.

Aurora 5.2 identifies XAPKs as `application/zip`. Packager therefore appears
in the archive chooser too; choose **Только сейчас** to keep your usual ZIP
handler. The worker accepts only readable local files with an `.apk` or
`.xapk` suffix, case-insensitively. The relevant folder permission (e.g.
Downloads) is still required.

## Saving APKs from RuStore

For the Android package `ru.vk.store`, keep the Aurora **Downloads** permission
enabled. The embedded [export bridge](../runtime/rustore/) receives the files
written by RuStore's installer worker. On commit it saves a single APK as
`~/Downloads/RuStore/<package>.apk` or keeps the APKs of a split package
together in `~/Downloads/RuStore/<package>/`. Existing names get a numeric
suffix. Metadata files such as `.dm` aren't exported.

This is file export, not installation. No APK is launched or registered. The
bridge reports installation as blocked by the export-only policy. Unlike an
aborted installation, this does not ask RuStore to retry the same session.
RuStore may show an installation error; check the saved file or the
`RuStoreExport: Saved` log entry.
The APKs are not re-signed or verified as trusted by the export step. Rebuild
the bridge with `ANDROID_JAR=… R8_JAR=… runtime/rustore/build.sh` before
rebuilding the launcher if you change the Java sources.

## What the application RPM contains

```
/usr/bin/io.github.denizomer10.PenguDroidPackager        the Silica application
/usr/share/applications/<packager>.desktop
/usr/share/icons/hicolor/{86x86,108x108,128x128,172x172,256x256}/apps/<packager>.png
/usr/share/<packager>/LICENSE
/usr/share/<packager>/template/qt-host                    Qt launcher for generated apps
/usr/share/<packager>/template/qt-host.open-uri           optional RuntimeManager capability marker
/usr/share/<packager>/template/qt-host-aurora             optional launcher linked to Aurora WebView
/usr/share/<packager>/template/pengudroid                 generic PenguDroid multi-call binary
/usr/share/<packager>/template/version, profile           runtime version and build profile
/usr/share/<packager>/aot/                                private Android linker, dex2oat, Bionic libraries, boot.txt
/usr/share/<packager>/template/LICENSE
/usr/share/<packager>/template.tar                       libraries, minimized runtime, WebView platform helpers
/usr/share/<packager>/template/webview/webview.apk        original signed provider, including its native libraries
/usr/share/<packager>/bin/rpmsign-external                 signing tool from the Platform SDK target
/usr/share/<packager>/keys/regular_key.pem, regular_cert.pem
```

The installed template and signing tool are non-executable files. The
packager runs the two ELF files through the dynamic loader
(`/lib/ld-linux-aarch64.so.1 <file> …`), which maps them regardless of the file
mode. The generated app installs the Qt host as `/usr/bin/<app>` and runs
`/usr/share/<app>/runtime-bin/pengudroid` through the dynamic loader. The
packager also uses that binary's `de-bionic` command for the APK's native
libraries. The worker seeks directly to each member of the uncompressed ustar
`template.tar` and streams it into the generated RPM's CPIO. It doesn't create
an unpacked runtime tree in the cache. With WebView on, it extracts only the
current ABI's `libwebviewchromium.so` and `libcrashpad_handler_trampoline.so`
from the signed provider APK, prepares them with `de-bionic` and includes them
alongside the two platform helpers in `lib/webview-provider/`. The provider APK
itself is copied unchanged. App RPMs still install normal files, with no TAR
or first-launch extraction. Older loose templates remain usable via `--template`.

`--tool build --standalone` explicitly selects the legacy launcher;
`--no-webview` leaves the Qt launcher in place but skips WebView preparation and
omits the provider files. With WebView included, PenguDroid 0.3.3 defaults to
preparing the provider on the first request, not unconditionally at launch.
An APK that uses WebView in its own startup code can still request it before
the first frame.

On AArch64 the packaged Bionic provider is `lib/pengudroid-bionic/libc.so`.
The launcher also accepts the old `lib/libpengudroid_shim.so` layout. Rebuild
the runtime binary and the provider together, then rebuild the application
RPM: updating Packager alone does not change installed applications.

The template builder gives the framework's private BoringSSL libraries distinct
ELF names (`pdtcrypto.so` and `pdtssl.so`). This keeps Android's Conscrypt
provider separate from a guest's own OpenSSL libraries on glibc. The original
APK is not edited. When binding the app, PenguDroid sets `VMRuntime` to the
same target SDK as `ApplicationInfo`, so ART uses the APK's compatibility
rules rather than the defaults for an unconfigured process.

### Experimental Aurora WebView (no Android Chromium in the app RPM)

Build Packager with `tools/build-aurora-packager.sh --arch armv7hl --aurora-webview`
or the equivalent `--arch aarch64` command. This adds an **alternate** Qt host,
not a new default. The SDK needs libaurorawebview, /usr/lib/cef/libcef.so,
and chrpath on the build host. On SDK targets without the devel metadata set
`PENGUDROID_WEBVIEW_HEADERS` to an Aurora SDK directory containing
`webenginecontext.h` and `ieglcontextdelegate.h`. The two architecture-independent
declarations from 5.1.3.85 were used for the device tests. Link to the target's
own libraries. The embedded Android adapter can be rebuilt with
`ANDROID_JAR=… R8_JAR=… runtime/aurora-webview/build.sh` before rebuilding Rust.

Select **WebView → Аврора (экспериментальный)** in Packager, pass
`--aurora-webview` to `--tool build`, or specify
`"webView":true,"auroraWebView":true` in the build JSON. The app RPM uses
`qt-host-aurora` as its sole launcher and omits the WebView provider APK and
`lib/webview-provider/`. Framework support libraries in the flat directory
are not the browser engine. The device must provide `ru.auroraos.WebView 1.0`.
Do not combine with `--standalone` or `--no-webview`. Ordinary Android WebView
builds still use the verified package path; this is never an automatic fallback
on a signature or initialization failure.

This is an experimental subset for controlled content, not a fully compatible
browser or an AndroidX WebKit implementation. See
[the bridge and device checks](../runtime/aurora-webview/README.md) before
selecting it for production applications or sign-in flows.

### Opt-in compact templates and split WebView

The layout above is the default. To build the smaller template for a known app:

```sh
export PENGUDROID_WEBVIEW_KEY=/path/to/provider.pk8    # Android PKCS#8 DER
export PENGUDROID_WEBVIEW_CERT=/path/to/provider.pem   # matching X.509 certificate
tools/build-aurora-packager.sh --arch aarch64 --release N --compact-runtime --split-webview
```

Use a dedicated Android identity, not the Aurora RPM signing key. Keep it outside
staging, reuse it for upgrades and put `apksigner` on PATH. The flags affect the
build host only. They do not change the guest app APK or require a signing key on
the phone for WebView.

* `--split-webview` verifies the pinned Android 17 GSI provider, prepares just the
  selected ABI's two native libraries and places them next to the two platform
  helpers in `template.tar`. It produces a **newly signed** `com.android.webview`
  APK without `lib/`, checks its signature, stored-entry alignment and all remaining
  entries against the original. This is not the original Android signing identity.
  The existing Packager worker takes all four prepared libraries directly from
  the archive. Keep the APK and libraries from the same build together; never
  install the compact APK by itself. Android provider verification stays enabled.
* `--compact-runtime` filters archive members without editing the GSI. It retains
  the measured baseline, public NDK APIs, media/graphics/WebView groups, all 52
  boot JARs, and native dependencies including literal `.so` references. It omits
  unselected libraries, non-boot system-server JARs outside the protected groups,
  their profiles and fs-verity sidecars. The per-architecture `runtime-exclusions.txt`
  in the RPM work directory lists exact paths. Computed library names or features
  in other applications may need more files. For an app-specific audit, pass
  `--trace` and `--extra` (APK and prepared DSOs) to `tools/aurora-runtime-exclusions.py`
  and compare its output with the template exclusions before deployment.
* `--lean-runtime` replaces `--compact-runtime` for an experimental smaller
  template on either architecture. It applies the compact filters and removes
  Android init scripts, selected daemons, shell command JARs, system-server
  configuration, GSI overlays, precompiled system_ext code and per-APEX build
  inputs. It does not change Aurora policies. It replaces both Android CA
  directories, the font files and their two XML configurations with a view
  generated on launch. The 53 hyphenation dictionaries stay; their notices are
  combined verbatim into `system/usr/hyphen-data/NOTICE.txt`. The launcher reads
  compatibility policy itself, so all 22 Android compatibility XML files are
  merged into `system/etc/compatconfig/pengudroid.xml`, not discarded. An audit
  keeps the original files unless their merged content matches. The archive omits
  newly empty directories except required paths such as the WebView target.
  Use `--profile lean` for an audit on the staged template. Without the combined
  notice the audit keeps the individual licenses. The original GSI and APK
  are unchanged.

Filtering the pinned Android 17 file lists produced 251 regular runtime files
on each architecture (156.57 MiB AArch64, 156.33 MiB ARMv7, uncompressed).
These figures exclude native libraries, the optional WebView provider and
application files. All 52 boot JARs retained their order.

On Dialog-S (.110, Aurora 5.2.1.200, AArch64), the first SimpleActivity probe
without compatibility metadata failed in WindowExtensionsHelper.initEmbedding:
the normally disabled OVERRIDE_ENABLE_VIRTUAL_GAMEPAD change was active.
With the merged policy, LeanProbe 0.1.0-2 disabled 88 changes at target SDK 37,
rendered all three text updates using system Liberation Sans and restarted
successfully. This offline probe did not exercise HTTPS, WebView or app AOT.
The merged and original policies gave identical disabled change lists for target
SDKs 1–37 on both architectures. ARMv7 still needs a device run.

The lean runtime requires a matching launcher and shim. At launch it links
installed Aurora Liberation or DejaVu faces and available fallback fonts from
`/usr/share/fonts` into a private directory. Glyph coverage, emoji and metrics
depend on the device. It reads `/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem`
and uses host OpenSSL to name one file per root for Conscrypt. Both Android
trust paths share this directory. The private view is rebuilt, not trusted
across launches. If Sailjail hides the bundle (e.g. no Internet permission),
the system CA directory is empty. Android certificate checks remain enabled.
A malformed bundle or missing base font fails startup with a diagnostic.
Rebuild with `--compact-runtime` to restore bundled Android fonts and CAs.

In the Telegram 13.4.6-35 test, the resource APK shrank from 215.98 to 14.68 MiB.
The template excluded another 111.52 MiB on AArch64 and 38.00 MiB on ARMv7.
Both QEMU Packager workers produced a fixture RPM with the compact APK and four
matching libraries. On the AArch64 phone `.110`, Android verified WebView
145.0.7632.218 inside Telegram, loaded the separate Chromium DSO and passed the
offline `tools/diagnostics/webview-fonts.html` probe. This is not a test of every
Telegram Mini App or an ARMv7 device test.

## Building the application

Install `chrpath` on the build host. The template builder removes qmake's
build-target RPATH from the ordinary Qt launcher because the final app ID
is assigned later. The optional Aurora WebView launcher keeps only `/usr/lib/cef`.

```sh
tools/build-aurora-packager.sh --arch aarch64
# --arch armv7hl        build for the 32-bit target instead
# --release N           RPM release (APM rejects downgrades)
# --skip-cargo          reuse the cross-compiled PenguDroid template
# --skip-qt             reuse the qmake builds of Packager and the Qt host
# --skip-runtime        reuse the minimized runtime tree
# --boot-image          add an experimental boot image for the selected ABI
# --no-embed-key        do not bundle the regular test key and certificate
# --no-sign             leave the application RPM unsigned
# PENGUDROID_AURORA_SDK=/path/to/AuroraPlatformSDK-X
#                       use that SDK generation (target, bundled rpmsign-external
#                       and signing tool) instead of the newest one; match the OS
#                       version of the device, e.g. 5.1.3.85 for a 5.1.x phone:
PENGUDROID_AURORA_SDK=~/AuroraPlatformSDK-5.1.3.85 tools/build-aurora-packager.sh --arch armv7hl
```

### Optional ART boot image

Add `--boot-image` to the Packager build, or build the three files alone:

```sh
export PENGUDROID_GSI_ROOT="$HOME/.cache/pengudroid/runtime/android17-arm64"
export PENGUDROID_AURORA_SDK="$HOME/AuroraPlatformSDK-5.1.3.85"
tools/aot-compile-boot.sh --arch arm target/boot-image/arm
# For AArch64: --arch arm64 target/boot-image/arm64
```

This needs the host CLI, an already prepared runtime (override with
`PENGUDROID_AOT_RUNTIME`), a matching multilib GSI and static cross GCC
support. The destination must not exist. The builder uses the matching
dex2oat and both ART and framework boot profiles, not an app APK. It checks
anonymous page discard under QEMU: version 6.2 returns success without zeroing
pages and can crash dex2oat after GC. The SDK's QEMU 8.1.1 worked on the build
host. Use `PENGUDROID_BOOT_QEMU` to select an emulator explicitly.

The packaged files live under `system/framework/pengudroid-boot/<isa>/`.
Enable them in the generated app's `pengudroid.env` with
`PENGUDROID_ART_BOOT_IMAGE=1` and restart the app. Remove the setting or set
it to 0 for the normal launch path. Check for an executable `boot.oat`
mapping, not just `JNI_OK`: ART can reject the image and fall back. The
launch profile's `aot` count refers only to the APK. Rebuild any app AOT
against the selected boot image; the linked measurements are for app JIT only.
See [ARMv7 startup measurements](AURORA_MAXNEXT_STARTUP.md#boot-image-art-arm32).

### ARMv7 multimedia

The multilib GSI lacks the 32-bit HIDL store and codec plugins. Both Aurora
builders pick up `target/aurora/codec2-armv7-runtime/` automatically, or accept
`--codec2-armv7-runtime DIR` / `PENGUDROID_CODEC2_ARMV7_RUNTIME`. Set
`PENGUDROID_GSI_ROOT` to the extracted multilib GSI root for Packager if not
using the default location. The codecs must match the runtime's API-37 ABI.

Use [the ARM32 source builder](../tools/build-android17-codec2-hidl-armv7.py)
with the [platform headers and GSI](AURORA_QT_HOST.md#armv7-qt-player-selection-and-h264-configuration),
`--creation-smoke-test --libavc PATH/TO/external/libavc --aac PATH/TO/external/aac`
and `--out target/aurora/codec2-armv7-runtime`. This builds the AVC and AAC
decoder/encoder pairs. Add `--opus PATH/TO/external/libopus` for Ogg/Opus
voice messages (see [libopus license](licenses/libopus.txt)). This also works
with `--playback-only`: the Opus decoder does not require either encoder.
Use the HIDL store and Opus plugin from the same build. The older AAC/AVC-only
store cannot register Opus just by copying a plugin into the package.
The Aurora staging tool
checks the 32-bit ELF and factory exports and prepares the libraries for glibc.
Do not substitute AArch64 plugins.

For the additional software decoders, pass `--extended-decoders AOSP_ROOT`.
The builder reads `external/{tremolo,flac,libhevc,libvpx,libdav1d}`,
`frameworks/av/media/module/codecs` and `system/media/audio_utils/include`
under that root. Use Android 17 sources including the generated architecture
configs shipped with libvpx and dav1d. The [binary notices](licenses/android-media-armv7.txt)
accompany these builds. This profile requires ARMv7 NEON. It adds MP3, Vorbis,
FLAC, HEVC, VP8, VP9 and AV1 (dav1d), not additional recording formats.
An AVC/AAC-only build does not depend on these trees. The shim uses only
registered components; do not combine new plugins with an older store.

With the matching ARMv7 SDK sysroot, staged library directory, ARM shim, raw
source build output and original GSI system directory, check native audio and
video, including the two encoders, without starting an APK:

```sh
python3 tools/diagnostics/check-codec2-extended.py SDK LIBDIR SHIM BUILD GSI_SYSTEM OUT
```

This compares synthetic decodes with FFmpeg (including exact I420 frames),
and decodes the resulting H.264 and AAC streams independently. It does not
test camera grants, the app's input surface, real-time speed or MP4 muxing.

Without a runtime, Packager warns and retains Camera2 photo/preview. With the
five playback libraries it adds `--media-codec2` even on non-MTK devices.
Only an updated ARM32 store and both encoders qualify for `--camera2-video`;
the runtime also checks that the actual components registered before exposing
recording profiles. An explicit video request in the Qt host builder fails
if the required set is missing. This does not grant capture to a player.

The result of the armv7hl build is written to
`target/aurora-packager/armv7hl/rpm/rpm/RPMS/armv7hl/` (path in
`target/aurora-packager/last-rpm-armv7hl`); its template carries the 32-bit
view of the pinned multilib GSI (`system/lib`, ART apex `lib/`) and the
`android17-arm` runtime. armv7hl Aurora images also run on 64-bit kernels,
where `uname -m` reports `aarch64`; the packager therefore takes the
architecture from its own build (`QSysInfo::buildCpuArchitecture()`), never
from the kernel, and the generated packages are `armv7hl`/`armeabi-v7a` on
such devices. `audb package install` refuses armv7hl RPMs on these devices
("RPM architecture 'armv7hl' does not match device 'arm'"); install them
through the system installer or APM instead.

The script:

1. cross-compiles the generic template with cargo (`PENGUDROID_AURORA_UNIFIED=1`
   and no package-specific paths; the runtime derives `/usr/share/<package>/lib`
   from the executable name), into `target/aurora-packager/cargo`;
2. materializes the minimized runtime with `tools/prepare-aurora-minimal-runtime.sh`;
3. builds the application and Qt host with the Platform SDK's qmake inside
   `sb2 -t <target> -m sdk-build`;
4. stages the unmodified WebView APK and prepares the two platform helpers
   from the pinned GSI. It packs the libraries, runtime data and helpers into
   an uncompressed `template.tar`, taking
   `rpmsign-external` from
   `~/AuroraPlatformSDK-*/targets/*/usr/bin/` and the keys from
   `~/.aurora-cli/keys/`;
5. packs `rpm/aurora/packager.spec` with `rpmbuild` and signs the result with
   `rpmsign-external`.

The aarch64 output is written to
`target/aurora-packager/rpm/rpm/RPMS/aarch64/io.github.denizomer10.PenguDroidPackager-<version>-<release>.aarch64.rpm`
(the path is also stored in `target/aurora-packager/last-rpm-aarch64`). Check
both the Packager RPM and representative generated RPMs with the Platform
SDK's `rpm-validator -p regular`.

The binary links `libauroraapp` directly instead of through pkg-config and uses
`-Wl,--as-needed`: the pkg-config chain would otherwise add
`libappmanifest-glib.so.1` to the direct dependencies, which is not allowed by
the regular profile and makes APM reject the package with
`BadPackageContent`.

## Using the application

The start page has one button, "Выбрать APK", which opens the system file
picker (Downloads, Documents and removable media). After a file is selected the
manifest is read and a form with the label, package id, version, orientation,
icon, category and permissions pre-filled from the APK is shown. "Собрать RPM"
(in the Aurora `AppBar` or at the end of the form) then:

1. renders the launcher icon at 86, 108, 128 and 172 px (raster, adaptive and
   vector icons are supported; a placeholder is used when the APK has none);
2. extracts and de-bionic's the APK's `lib/<abi>/*.so` and, with WebView
   enabled, its two provider libraries;
3. streams the payload (cpio inside gzip) while computing the per-file SHA-256
   digests;
4. writes lead, signature header and header, and rewrites the signature header
   with the final MD5 once the payload is stored;
5. verifies every digest of the finished file;
6. signs it with the bundled regular key (`rpmsign-external sign`) and records
   the key id. The signer runs from the output directory and receives only
   the RPM filename, so Cyrillic display names do not affect signing.

In the GUI the APK supplies the display name and RPM version, and its manifest
package ID supplies the Aurora ID under the Packager namespace. For example,
`com.kiloo.subwaysurf` becomes `io.github.denizomer10.com_kiloo_subwaysurf`.
Dots between Android segments become underscores, existing underscores
are doubled and case is preserved in the application name. Unusually long
or invalid names still have a bounded, deterministic hashed fallback.
The display name, package ID and version are read-only; the RPM release
stays editable.

A signed test RPM with the example ID passed Aurora SDK 5.2.0.180 validation
and was installed by APM on KVADRA_T; the probe was then removed. The APK
identity is unaffected. An RPM with a different Aurora ID is a separate
app: to update a previously installed dotted or hashed package in place,
pass its exact old ID with the CLI `--package` option. IDs must have at
least three dot-separated components starting with letters, a lowercase
organization and at most 80 characters.

The result is written to
`~/Documents/PenguDroid/<Android package>/<id>-<version>-<release>.<arch>.rpm`.
The folder name comes from `AndroidManifest.xml`, not the translated display
name or the chosen Aurora ID. The next RPM release is suggested automatically
and saved per Android package across Packager restarts and APK version changes.
Older RPMs with the same Aurora ID in Documents also count, including those
in the former display-name folders; existing files are not moved. Set a
release manually if the earlier RPM is elsewhere. When the result page
appears, the package is handed to the system
installer with `Qt.openUrlExternally()`: Aurora registers
`sailfish-installationhandler` for `application/x-rpm`, which shows the usual
installation dialog. The "Установить" button repeats this; the page also lists
the size, SHA-256 and signature details of the package. Building MAX (42 MB
APK, 2395 packaged files, 661 MB of content) takes about 80 seconds on a
Dialog-S.

All actions are buttons and `AppBar` controls from `Aurora.Controls`; there are
no pulley menus. The Packager pages and file pickers follow Aurora's screen
rotation setting. This does not change the orientation chosen for the generated
Android app. The generated package is a regular PenguDroid application: its
desktop entry runs `<id> --cli launch <name>.apk --backend art --log
<Name>.launch.log`, its private directories are
`~/.local/share/<Organization>/<Application>` and the shims are found in
`/usr/share/<id>/lib` by the executable name.

### Command line

The same binary is the worker used by the GUI; it can be run over ssh:

```sh
/usr/bin/io.github.denizomer10.PenguDroidPackager --tool info
/usr/bin/io.github.denizomer10.PenguDroidPackager --tool analyze --apk ~/Downloads/app.apk
/usr/bin/io.github.denizomer10.PenguDroidPackager --tool build \
    --apk ~/Downloads/app.apk [--release N] [--orientation Portrait] [--permission Internet …] \
    [--icon ~/Pictures/icon.png] [--output-dir DIR] [--level 6] [--aot] [--no-sign] [--no-verify]
    # default release: next for the Android package
    # default output: ~/Documents/PenguDroid/<Android package>/
/usr/bin/io.github.denizomer10.PenguDroidPackager --tool sign --rpm FILE [--key PEM --cert PEM]
/usr/bin/io.github.denizomer10.PenguDroidPackager --tool inspect --rpm FILE [--no-verify]
```

For a split XAPK, pass the whole archive to `--apk` (or select it in the GUI).
The Packager uses the base APK's Android manifest for identity, even when the
archive has no `manifest.json` or lists an asset pack first. For example,
`com.miHoYo.GenshinImpact` becomes `io.github.denizomer10.com_miHoYo_GenshinImpact`;
the capital letters are in `ApplicationName`, not `OrganizationName`. The
RPM includes the base, splits for the target ABI and non-native splits (including assets) as
original APKs. They are read from `apps/<name>.apk` and `apps/<name>.splits/`
below the installed application's data path; the archive is unpacked in
Packager scratch space, not during startup. The RPM signature is separate from
the APK signatures and does not attest to the publisher of the input archive.

The CLI defaults to the same APK-derived identity as the GUI. Explicit
`--package`, `--name` and `--version` options are still available for legacy
packages and automation.

Every command prints one compact JSON object per line (`progress`, `log`,
`warning`, `analysis`, `result` or `error`). `--tool dump --apk FILE --entry NAME`
and `--tool dump --apk FILE --id 0x7f…` are debugging aids that print a binary
XML resource or the configurations of a resource id.

## Power during an RPM build

The GUI requests both `Nemo.KeepAlive.KeepAlive` and
`DisplayBlanking.preventBlanking` for the whole build, including optional
AOT, verification and signing. The requests follow the worker, not a page or
a progress timer. Finishing, failing or cancelling a build releases both.
APK analysis, the file picker and standalone CLI invocations do not request
either lock. Aurora's power settings are not modified.

## Optional app AOT in Packager

Enable **Компилировать DEX заранее (AOT)** for an APK/XAPK, pass `--aot` to
`--tool build`, or use `"aot":true` in build JSON. The default is off.
**О приложении** and `--tool info` show the runtime version, profile and
available components. The option needs the Qt host, a template with
`aotAvailable` and application DEX. It is independent of the WebView choice.

The Packager RPM installs the Android 17 linker (`ld-android.so`), dex2oat32
or dex2oat64 and their own Bionic libraries from the same multilib GSI. The
worker stages the 52 boot JARs from the actual template in launcher order.
It compiles root `classes*.dex` in ZIP order, base first then selected splits,
with the hosted class loader context (`speed`, 768 MiB ART heap limit,
no boot image). Large inputs need substantial RAM, free scratch space and
time. Nonstandard DEX preceding application code,
duplicate DEX names, or compiler errors stop the build; retry without AOT.
On ARM32 Bionic requires thread IDs below 65536.

Since 0.3.19, **Потоки AOT** controls parallel method compilation inside
one dex2oat process. Auto uses up to four CPU threads. A single ART heap
keeps memory use down, and DEX files retain their original classpath order.
If the compiler crashes in parallel auto mode, the worker discards the
partial pair, retries that DEX with one thread and stays serial for the
rest of the build. Normal compilation errors are not retried.
Use `--aot --aot-jobs N` or `"aot":true,"aotJobs":N`: 0 means auto,
1 restores serial compilation, and 2–8 request a fixed thread count
limited to the CPUs available to Packager. Explicit modes do not retry.

Packager 0.3.18 supports kernels without `MADV_WIPEONFORK` (e.g. 4.9.190).
The stock Android 17 loader aborts even on `--help` on these kernels, before
the first DEX is read. During staging, the compiler's private loader and
libc use stateless calls to Bionic `getentropy` instead of caching random
state across calls. No memory advice is faked. The build checks both
input hashes for each ABI and uses the matching cross GCC and binutils;
a different GSI needs a compatibility review. The source GSI and guest
libraries are unchanged. Run `PENGUDROID_GSI_ROOT=… python3 tools/test_aurora_dex2oat.py`
to compare the original and staged loader syscalls under QEMU. Compiler
errors are also recorded in Packager's `ui.log`.

On ARM32 the stock linker also requests `PER_LINUX32` during program startup.
Sailjail denies even its initial `personality(0xffffffff)` query. Since 0.3.20
the pinned compiler loader keeps the inherited personality instead; dex2oat's
ISA is explicitly `arm` regardless of the machine name returned by uname.
No sandbox permissions are added. The AArch64 linker does not make this
request. The GUI checks the installed loader asynchronously with
`--list dex2oat` inside the app sandbox and logs the result to `ui.log`.
This tests dependency loading, not compilation. Neither `--help` (which
returns earlier) nor a successful SSH build tests this path. CLI
`--tool info` still reports the files present without executing a template.

Only the original APKs and matching ODEX/VDEX pairs go into the guest alongside
the normal runtime. Each APK's pairs live in its sibling
`oat/<isa>/<APK stem>/` directory. They are never executed from the Packager
cache. The launch settings report the shipped pair count, not a guarantee
that ART accepted the code. Check the launch log and executable mappings.
Do not enable the experimental ART boot image with these imageless pairs.

## Precompile an existing Qt-host RPM on the build host

Use this for a locally built, single-APK Qt package whose launch log shows
`dex-cache: unpacked` or `dex-cache: using cached DEX/resources`. ART loads
these ODEX files beside extracted DEX, not directly from an aligned APK.
Choose a higher release number and point `PENGUDROID_AOT_TOOLCHAIN` at the matching Android 17 multilib GSI's
`system` directory. Select the SDK that signs packages for the target device:

```sh
PENGUDROID_AURORA_SDK="$HOME/AuroraPlatformSDK-5.1.3.85" \
PENGUDROID_AOT_TOOLCHAIN="$HOME/.cache/pengudroid/runtime/android17-arm64/system" \
    tools/build-aurora-apk-qt-host.sh --aot-only app-1.0-1.armv7hl.rpm 2
```

This runs [dex2oat](../tools/aot-compile-apk.sh) under QEMU against the RPM's
own boot class path. It replaces `apps/oat/<isa>/<APK stem>/` and refreshes
the pair count in app metadata when present, preserving the original signed APK, Qt launcher and flags. No boot
image is built. For an RPM already carrying the optional single boot image,
select that exact image rather than the default imageless compilation:

```sh
export PENGUDROID_AURORA_SDK="$HOME/AuroraPlatformSDK-5.1.3.85"
export PENGUDROID_AOT_TOOLCHAIN="$HOME/.cache/pengudroid/runtime/android17-arm64/system"
PENGUDROID_AOT_BOOT_IMAGE=packaged \
    tools/build-aurora-apk-qt-host.sh --aot-only app-1.0-2.armv7hl.rpm 3
```

The packaged mode requires the complete ART v119 image for the RPM's ISA
and checks every ODEX for the image checksum, including the number of boot
JARs. Enable `PENGUDROID_ART_BOOT_IMAGE=1` in the app prefix on the device.
Check executable mappings for both `boot.oat` and the app's `.odex` files:
`aot=N` alone only counts installed pairs. JIT remains available for other
code. Compare repeated launches after the update, not just the first cache fill.

## Notes and limitations

- On Aurora 5.1.x devices APM refuses `ru.omp.APM.Install` calls made from an
  ssh session (`BadPackage`) for every local package; open the file with the
  system installer instead (`audb -d <device> open file:///path/pkg.rpm`,
  then confirm "Установить" on the device) and wait for the asynchronous
  installation to finish; it may take a few minutes for a large RPM.
- Qt and QML diagnostics of the application are appended to
  `~/.cache/io.github.denizomer10/PenguDroidPackager/packager/ui.log` (the
  journal is not readable without developer mode); the worker log is shown
  in the application with "Показать журнал".

- XAPK packaging supports base + split APKs. XAPKs with separate `.obb`
  files, APKM/APKS inputs and isolated Android split loaders are not supported
  by this Packager flow. A successful RPM build does not guarantee app
  compatibility. Large XAPKs need additional temporary disk space during builds.
- The package is signed with the public regular developer test key, so it
  installs only on devices with developer mode enabled. A personal certificate
  can be passed with `--key`/`--cert` on the command line.
- The application requests `Internet` only so that `/etc/ssl` is visible inside
  the sandbox, which the GOST signing tool needs; it does not use the network.
- The generated RPM carries the complete prepared library set (about 325 MB)
  and the minimized runtime (233 MB), like the PSB Mobile package built on a
  host; each generated package is therefore about 280 MB.
- The Aurora `rpm-validator` reports the same warnings for generated packages
  as for host-built ones (empty rpath, no Silica in the launcher binary); they
  are accepted by APM.
