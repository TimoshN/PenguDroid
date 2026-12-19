# pthread calls while glibc's loader lock is held

`probe.c` builds both a small test process and the DSO it loads. The DSO's
constructor holds the loader lock on one thread. The other thread must be able
to use fresh Bionic static mutex and condition-variable objects via the shim,
including a timed wait and notification. Each run has an independent 5-second
timeout (exit 124). The fixture uses no game binaries or data.

From the repository root, set `CC` to the SDK cross-compiler, and `SHIM` to the
absolute path of the matching `libpengudroid_shim.so`. On the target, run the
result with `LD_PRELOAD="$SHIM"`; from a host with QEMU user mode, use the SDK
loader as below (`SDK_ROOT` is the target sysroot, `QEMU` is
`qemu-aarch64-static` or `qemu-arm-static`, and `LOADER` is
`ld-linux-aarch64.so.1` or `ld-linux-armhf.so.3`).

```sh
out=$(mktemp -d)
src=fixtures/pthread-loader-lock/probe.c
"$CC" -fPIC -shared -DLOADER_FIXTURE -Wl,-z,now -o "$out/fixture.so" "$src"
"$CC" -pthread -Wl,-z,now -rdynamic -o "$out/probe" "$src" -ldl
"$QEMU" -L "$SDK_ROOT" "$SDK_ROOT/lib/$LOADER" \
  --library-path "$SDK_ROOT/lib:$SDK_ROOT/usr/lib" --preload "$SHIM" \
  "$out/probe" "$out/fixture.so"
```
