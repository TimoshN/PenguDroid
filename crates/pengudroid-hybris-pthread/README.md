# pengudroid-hybris-pthread

Bionic `LIBC` pthread boundary for PenguDroid's Hybris integration. Its purpose
is to make Hybris use the **base process' glibc key allocator** rather than
unrelated Bionic or namespace-local glibc allocators. Android guest libraries
now have a separate pthread key space in `pengudroid-shim`; see
[guest TLS isolation](../../docs/AURORA.md#guest-pthread-key-isolation).

## Components and coverage

- `libpengudroid_hybris_pthread.so` is the small host-side DSO. It exports the
  five pthread entry points, diagnostics and a versioned shared-state table.
- `libpengudroid_hybris_pthread_bionic.so` is built by `bionic_preload.c`. It is
  freestanding: no `DT_NEEDED`, glibc/Rust runtime, libc getenv or outlined
  atomic helper is used. Direct Linux syscalls read the per-PID shared-state
  file without mutating the environment after ART threads have started.
- gleshim loads this companion through `hybris_dlopen()` before vendor EGL/GLES.
  It uses Bionic's LP32 flag values on ARMv7 (`RTLD_NOW=0`, `RTLD_GLOBAL=2`);
  passing glibc's `2 | 0x100` there is rejected as `invalid flags to dlopen`.
  `HYBRIS_LD_PRELOAD` alone is insufficient: Hybris parses that list in
  `android_linker_init`, but does not perform the real executable startup which
  would load it.
- `hybris_set_hook_callback()` supplies the five preload addresses while Hybris
  relocates undefined symbols. This covers both versioned and unversioned
  references without patching Bionic libc's text. Merely loading the companion
  with `RTLD_GLOBAL` does not win against the already loaded Bionic libc.
- `__pengudroid_hybris_pthread_bind_host()` binds the table to base-glibc
  addresses resolved by gleshim. Without this step, a dlmopen'd bridge can call
  a second glibc from its own namespace and still reproduce the TLS collision.

The DSO intentionally exports no EGL/GLES functions. Guest destructor callbacks
are registered with the host key and run by the host at thread exit. Owner
attribution stores only a return address on the allocation path; `dladdr` is
deferred until a diagnostic snapshot is requested.

`__pengudroid_hybris_pthread_self_test()` checks create/set/get/delete through
the forwarded host allocator. `__pengudroid_hybris_pthread_preload_loads()`
proves that the Bionic constructor reached shared state, while the create/get/
set counters measure actual relocated calls.

## Aurora integration

The Aurora launcher defaults to the Bionic preload for all packaged ARMv7
and AArch64 apps on Hybris when both bridge libraries are installed. The
selection does not depend on the Android package name. Standalone runs can
opt in with `PENGUDROID_HYBRIS_BIONIC_PRELOAD=1`; `0` restores the plain bridge.
Explicit preload and linker path settings take precedence over launcher defaults.
`PENGUDROID_HYBRIS_TLS_BRIDGE=1` enables bridge diagnostics and bypasses the
HIDL rekey. `PENGUDROID_HYBRIS_DISABLE_REKEY=1` is a separate test-only switch
which disables every legacy Binder/EGL/HIDL rekey.

The canonical package library directory must already be present in
`HYBRIS_LD_LIBRARY_PATH` before `android_linker_init`, for example:

```sh
HYBRIS_LD_LIBRARY_PATH=/usr/libexec/droid-hybris/system/lib64:/system/lib64:/odm/lib64:/vendor/lib64:/opt/app/io.github.denizomer10.MaxNext/0.2.1-404.aurora/data/lib
```

Do not call `hybris_update_LD_LIBRARY_PATH()` later: on the tested stack its
namespace data is already read-only. `/usr/share/<package>/lib` may contain
per-file symlinks, so use the canonical `/opt/app/<package>/<release>/data/lib`
directory accepted by the internal linker. A memfd is not a substitute: Aurora
rejected its executable mapping.

`bionic_probe.c` is a separate test-only DSO source with intentionally external
pthread symbols. When built as `libpengudroid_hybris_pthread_probe.so`, placed in
that directory and enabled with `PENGUDROID_HYBRIS_BIONIC_PROBE=1`, its zero
result verifies create/get/set/delete through the relocated host boundary. The
probe is not included in normal package library lists.

The bridge is loaded only when gleshim detects Hybris. Aurora devices without
Hybris retain their normal host EGL/GLES path and do not load either DSO.

## Host-side validation

The tests use real glibc pthread keys on the build host. They cover independent
per-thread values, destructor execution, concurrent `pthread_once`, the
roundtrip self-test, deferred owner snapshots and the freestanding preload's
shared-state calls. They do not emulate a vendor Hybris stack.

```sh
cargo test --offline -p pengudroid-hybris-pthread

# Building the cdylib needs LLD: GNU ld cannot combine rustc's anonymous
# export map with the Android LIBC version map. The Aurora build driver already
# supplies these flags.
LLD_DIR="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | awk '/^host:/ {print $2}')/bin/gcc-ld"
RUSTFLAGS="-C link-arg=-B$LLD_DIR -C link-arg=-fuse-ld=lld" \
  cargo build --offline -p pengudroid-hybris-pthread

CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-B$LLD_DIR -C link-arg=-fuse-ld=lld" \
  cargo build --offline -p pengudroid-hybris-pthread --target aarch64-unknown-linux-gnu

CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc \
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_RUSTFLAGS="-C link-arg=-B$LLD_DIR -C link-arg=-fuse-ld=lld" \
  cargo build --offline -p pengudroid-hybris-pthread --target armv7-unknown-linux-gnueabihf
```

The x86_64 build exists for host-side ABI testing. Aurora production targets
remain AArch64 and ARMv7; return-address attribution is implemented for those
two architectures. Both release targets have now received real-device
validation with PSB Mobile, as detailed below; host tests alone were not used
as evidence of vendor-linker coverage.

## Aurora `.110` evidence

Aurora 5.2.1.200 AArch64 with Hybris was tested first with a standalone headless
harness and then with MAX. Early candidates demonstrated the expected failure
boundaries: no preload coverage, a namespace path rejection, a denied executable
memfd and a remaining collision when rekey was removed while using a
namespace-local glibc.

The final release 404 used the preload, relocation hooks and base-glibc binding
with **all legacy rekey mechanisms disabled**. The external-symbol probe returned
0. During real HIDL/gralloc activity the shared counters reached values including
`create=8`, `get=1494`, `once=20`, with `bionic_preloads=1`. Chats, Calls, five
menu open/dismiss cycles and opening the video viewer produced no fatal signal,
`flushCommands` failure or TLS diagnostic. The video image remained black, which
is a separate existing rendering defect and is not attributed to this work.

Direct calls made through the older host-side entry points also use this bound
table, so they do not retain a namespace-local allocator after binding.

Evidence is `target/aurora/tls110-preload404.log` and the adjacent screenshots.
The temporary headless package was removed, MAX was stopped after the test, and
its diagnostic environment was cleared.

## PSB Mobile ARMv7 and AArch64 evidence

Full `0.2.1-406.aurora` PSB Mobile RPMs were installed on the ARMv7-userland
`.50` device and the AArch64 `.108` device. Fresh launches on both used the
Bionic preload and relocation hooks with **every legacy rekey disabled**. Both
processes remained running and reached
`psb.com.mbanking.feature.no_auth.container.presentation.MainNoAuthActivity`.
The ARMv7 run reported `bionic_preloads=1` and live shared counters including
`create=22`, `get=2382`, `set=15`, `once=18`; AArch64 reported
`bionic_preloads=1` and counters including `create=5`, `get=5946`, `set=6`,
`once=15`. Neither final log contains a guest fatal exit, `flushCommands`
crash, SIGSEGV/SIGABRT or ART crash. Separate stop/start cycles also passed
on both architectures during bring-up.

PSB's ARM32 native libraries additionally required Bionic's `_tolower_tab_`,
`_toupper_tab_` and floating-point classification imports. The latter use
softfp-compatible integer bit containers on ARMv7; a hard-float Rust `f64`
parameter would have the wrong calling convention even if linking succeeded.

Activity lifetime alone was not sufficient visual evidence on ARMv7: release
406 initially discarded frames which arrived before `visible=true`. Release 410
keeps the latest unresolved native frame, replays it on visibility, and resolves
the HWUI/BLAST alias with the architecture-correct two-pointer delta (+8 on
ARM32, +16 on LP64). Its log shows actual `android_wlegl` buffer creation and
presentation with layer routing enabled, and the interface was then visually
confirmed on `.50`.

Evidence: `target/aurora/tls50-psb406.log`,
`target/aurora/tls108-psb406.log` and `target/aurora/tls50-psb410.log`. These
are positive results for two specific vendor stacks, not proof of universal
Hybris coverage. These tests predate guest key isolation. Legacy rekey is now used only
without isolation, for example with `PENGUDROID_GUEST_TLS=0`.
