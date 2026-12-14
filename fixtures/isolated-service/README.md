# Aurora isolation probe for hosted Android services

This fixture measures the prerequisites for `android:isolatedProcess` on
Aurora. It is not a general Android service host. The access check uses only a
synthetic canary in the controller's private data directory. Optional ART and
Binder RPC tests run fixed, bundled DEX code. A separate opt-in test loads only
Telegram's `WidgetEngineService` from one pinned original APK in the restricted
companion, without launching Telegram's application or accessing an account.

The controller has Aurora `Internet` permission and compares two helpers:

- A same-application RuntimeManager `worker` with no task permissions. It
  receives a challenge over `TaskMessaging` and returns observations.
- A separate Regular-profile companion RPM with no permissions or file
  sharing. RuntimeManager starts it via an explicit, same-organization intent
  and returns a challenge-bound JSON reply. The handler accepts no filenames,
  commands or file capabilities.

Both helpers report native UID, PID/mount/network namespace identities, and
whether the canary and IPv4/IPv6/Unix sockets can be opened. No network
connection or request is made. Neither helper uses root, changes Sailjail
policy, or modifies an installed Android guest.

## Run on a developer device

Build inside the Aurora Platform SDK using the regular developer signing key:

```sh
release=2
fixtures/isolated-service/aurora/build.sh "$release"
# To include the ART smoke test instead: use an Android platform jar and
# d8.jar/r8.jar from your SDK, plus an already-built aarch64 Packager template.
# release=3
# dex=$(ANDROID_JAR=/path/to/android.jar R8_JAR=/path/to/d8.jar \
#     fixtures/isolated-service/aurora/build-art-dex.sh)
# PENGUDROID_PROBE_DEX="$dex" fixtures/isolated-service/aurora/build.sh "$release"
# To include Binder RPC, ship the test runtime in both packages:
# release=4
# PENGUDROID_PROBE_DEX="$dex" PENGUDROID_PROBE_RPC_JNI_INCLUDE=/path/to/ndk/sysroot/usr/include \
#     fixtures/isolated-service/aurora/build.sh "$release"
# To test the original WidgetEngineService (13.4.6 build 74219, arm64):
# release=8
# PENGUDROID_PROBE_DEX="$dex" PENGUDROID_PROBE_RPC_JNI_INCLUDE=/path/to/ndk/sysroot/usr/include \
#     PENGUDROID_PROBE_WIDGET_APK=/path/to/official/Telegram.apk \
#     fixtures/isolated-service/aurora/build.sh "$release"
rpm_dir="$PWD/target/aurora/isolated-service/rpm/RPMS/aarch64"
for name in PenguDroidIsolationCompanion PenguDroidIsolationProbe; do
    audb -d phone package install "$rpm_dir/io.github.denizomer10.$name-1.0-$release.aarch64.rpm"
done
# Grant only the diagnostic controller's declared permissions. On release 4
# wait until permission list shows the exported companion interface as well as
# Internet (Sailjail refreshes application metadata after installation).
audb -d phone permission list io.github.denizomer10.PenguDroidIsolationProbe
audb -d phone permission grant io.github.denizomer10.PenguDroidIsolationProbe --all-requested --disable-prompt
audb -d phone app launch io.github.denizomer10.PenguDroidIsolationProbe
```

Once the controller exits, collect and check the report (use the actual home
of the device user):

```sh
report="$PWD/target/aurora/isolated-service/report.json"
audb -d phone pull /home/defaultuser/.local/share/io.github.denizomer10/PenguDroidIsolationProbe/probe-report.json "$report"
python3 fixtures/isolated-service/aurora/check-report.py "$report"
# For release 3 with the DEX bundled:
python3 fixtures/isolated-service/aurora/check-report.py "$report" --require-art
# For release 4 with Binder RPC bundled:
python3 fixtures/isolated-service/aurora/check-report.py "$report" --require-binder
# For release 8 with the WidgetEngineService session test:
python3 fixtures/isolated-service/aurora/check-report.py "$report" --require-widget-session
# For historical release 7 reports (transport only), use --require-widget-stream.
```

## Dialog-S result (Aurora 5.2.1.200, Linux 4.19.191)

| Process | Native UID | Private canary | IPv4/IPv6 sockets | Reply |
| --- | --- | --- | --- | --- |
| Controller, Internet granted | 100000 | open | open | — |
| Same-app unprivileged worker | 100000 | open | denied (`EOPNOTSUPP`) | Yes |
| Separate companion, no permissions | 100000 | not visible (`ENOENT`) | denied (`EOPNOTSUPP`) | Yes |

Both helpers have separate mount, PID and network namespaces from the
controller. `CONFIG_USER_NS` is disabled on this device, so an ordinary
process cannot create its own nested user namespace to arrange this. A
RuntimeManager task can drop networking but retains the parent application's
private files. The distinct companion identity is the viable starting point
for an Aurora-backed isolation backend: it uses the platform's filesystem and
network isolation, not a separate native UID. These checks are a smoke test,
not a security audit or an Android `isolatedProcess` compatibility claim.

With the release 3 smoke test, ART created a JVM in the restricted companion,
executed the bundled DEX, confirmed denial of the private canary and an IP
socket from Java, and exited with status 0. No Android app or service was
started. The runtime and DEX were stored in the signed companion RPM; ART's
writable cache was in the companion's temporary directory.

## Binder link proof (release 4)

The controller creates a private Unix socketpair. RuntimeManager's intent
starts the companion and gives it a challenge. The controller sends the
second socket endpoint through the companion's declared D-Bus interface;
Sailjail grants access only with the explicit app permission. The companion
checks the one-shot challenge and the caller's signed executable identity
using `ru.omp.am.Identify` before accepting a connected `AF_UNIX` stream.
Android's bundled `libbinder_rpc_unstable` then uses that endpoint to establish
Binder RPC. There is no listening network port or shared Binder device.

Two runs on `.110` verified the Java Binder call and reply, a synchronous
callback, delivery of a pipe with a synthetic byte, and the client's death
notification when Binder RPC shuts down. The server's ART process still
could not read the canary or open an Internet socket. A run before the
controller had the exported D-Bus permission failed at the bootstrap.

This test only exchanges fixed synthetic data and one test pipe. The existing
hosted service path still creates services under the main `ActivityThread` and
passes local Java Binder objects. Production integration needs a companion
service host that instantiates the declared Android service, registers the
remote proxy with `ServiceConnection`, and handles binding lifetime and the
set of file descriptors the guest is allowed to receive. Keep rejecting
isolated Android service bindings until that integration is verified.

## Telegram WidgetEngineService (opt-in)

The build checks the SHA-256 of the official Telegram 13.4.6 build 74219 APK
and packages it unchanged only in the companion, together with a de-bionic'd
copy of `libtwidget.so`. The test uses a minimal context with the original
assets and a private scratch directory. It calls the non-zygote service's
`onCreate` and `onBind` directly; it never starts `ApplicationLoader` or changes
the vendor filter. The pinned APK's
`filterDone` and `unfiltered` flags distinguish an initialized service from
one that could not install its filter and only returned a stub Binder.

On `.110` releases 5 and 6, the native library loaded, `onBind` returned a
local `IWidgetEngine`, and the service reported its filter active. The client
had negotiated the private Binder RPC connection before `onBind`, but both
ends timed out while handing the engine Binder back. Release 6 reached
`WIDGET_RPC_REPLY_BEGIN`, not `WIDGET_RPC_REPLY_FILLED`. The waiter had received
the published service result, so the timeout was not the main-thread handoff.

Release 6 also compared two harmless calls before and after `onBind`: an
empty `sendmsg` to an invalid descriptor went from `EBADF` to `ENOSYS`, and
zero-timeout `ppoll` on zero descriptors went from success to `ENOSYS`. These
calls were blocked once the stock filter was active; no data was sent. The
socket-based Binder RPC implementation depends on such calls. This evidence
does not identify which operation inside reply construction stalled first.

Release 7 reuses the authenticated socket bootstrap, but the filtered process
exchanges fixed-size frames with Linux `read` and `write` only. In two runs on
`.110`, the controller's local shim queried the descriptor via `INTERFACE_TRANSACTION`
on the original service Binder. Before the result, the restricted process sent a
synthetic callback and verified its acknowledgement. Both ART processes exited
normally and the canary/network denials and post-filter `ENOSYS` checks passed.
The bootstrap still uses Aurora's D-Bus API before the filter is installed.

Release 8 additionally calls the original engine's `create()` with fixed,
text-free HTML, ticks the session, and requests teardown. The client receives
and acknowledges the byte count from Telegram's real `record()` callback; both
runs on `.110` reported a 24-byte display list. The probe does not transfer or
paint the display list itself. The companion disables glibc's optional rseq
registration at startup so engine threads do not attempt a syscall forbidden
by the original filter. The filter and APK remain intact.

This is not a general Binder bridge or a test of a widget in Telegram chat. It
does not grant files, transfer new FDs on the stream, forward arbitrary callbacks,
or integrate with `ServiceConnection`.

See the [Aurora sandbox documentation](https://developer.auroraos.ru/doc/5.2.1/sdk/app_development/work/sandbox)
[RuntimeManager background tasks](https://developer.auroraos.ru/doc/5.2.1/software_development/reference/system_utils/runtime_manager/client_api/background_tasks),
[exporting a D-Bus interface](https://developer.auroraos.ru/doc/5.2.1/software_development/guides/d_bus/d_bus)
and [application identification](https://developer.auroraos.ru/doc/5.2.1/software_development/reference/security_and_management/identification_service).
