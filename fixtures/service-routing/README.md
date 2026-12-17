# API 37 service routing regression

`RoutingApp.onCreate` queues four binds before the service worker starts:
two clients of a Messenger service, one client of a different database
service, and one cancelled database binding. The fixture checks the component,
Binder descriptor, main thread and callback count. It requires no display,
network, device, or third-party APK.

From the repository root, set `ANDROID_JAR`, `R8_JAR`, `JAVA`, `JAVAC` and
`AAPT2` as for [simple-activity](../simple-activity/). The bridge DEX is checked
in; run `runtime/services/build.sh` again if its Java source changes.

```sh
fixtures/service-routing/build.sh
cargo build --offline -p pengudroid-cli -p pengudroid-shim -p pengudroid-gleshim
PENGUDROID_DATA_ROOT="$PWD/target/service-routing/data" \
PENGUDROID_PREFIX="$PWD/target/service-routing/prefix" \
timeout 30 target/debug/pengudroid art-test \
  --sysroot "$PWD/.toolchain/sysroot-android17" \
  --classpath "$PWD/fixtures/service-routing/ServiceRouting.apk" \
  --main android.app.ActivityThread --bind-app \
  --register-natives libandroid_runtime.so,libhwui.so \
  --vm-option -Xint --vm-option -Xcheck:jni
```

Expect `ServiceRouting: PASS: three targeted callbacks, one cancelled` and
exit status 0. The unsigned fixture is for the local ART harness only.
