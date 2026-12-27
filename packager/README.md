# PenguDroid Packager (`io.github.denizomer10.PenguDroidPackager`)

A standalone Silica application (Qt 5.6 / C++14 / QML, no Rust, no Python) for
Aurora OS that turns an Android APK or a split XAPK into a signed Aurora OS RPM
that carries the PenguDroid Qt host and Android runtime, so the app can be
installed and launched as an ordinary Aurora application. System WebView is
included by default; permission-dependent bridges are enabled per APK. Optional
`--aot` runs the bundled Android 17 dex2oat before writing the RPM. The
application receives ODEX/VDEX pairs, not the compiler.

Select an APK or XAPK in the app, or use **Open with → PenguDroid Packager**
in Aurora's file manager. Both routes lead to the same build settings.
Aurora also lists the app for ZIP files because it detects XAPK as ZIP;
only APK and XAPK filenames are accepted for external opening.

Everything happens on the device:

1. The APK is read (`src/zipreader.cpp`, binary manifest in `src/axml.cpp`,
   resources in `src/resources.cpp`). For XAPK the base is identified by its
   Android manifest and the relevant splits are kept as unchanged APKs.
2. The launcher icon is selected and rendered, including adaptive and vector
   icons (`src/iconrenderer.cpp`, `src/drawable.cpp`).
3. The APK's `.so` files for the Packager ABI are extracted. The bundled
   PenguDroid multi-call binary adapts ELF libraries; non-ELF data files are
   kept unchanged in the application's native library directory. APKs that
   ship native files but don't include the Packager ABI cannot be built.
   With WebView on, two libraries from the signed provider APK are also prepared.
4. The runtime and library files are streamed from the installed `template.tar`
   into the new payload without unpacking a temporary runtime tree. The RPM
   is written directly (`src/rpmwriter.cpp`: lead, headers, cpio, gzip and
   SHA-256/MD5/SHA-1 digests) — no `rpmbuild` is needed.
5. The result is signed with the bundled Platform SDK `rpmsign-external` and the
   public regular developer test key.

The same executable is the worker: the GUI runs it as a child process with
`--tool …` and reads JSON lines, so the heavy work cannot stall or crash the UI.

```
packager/
  io.github.denizomer10.PenguDroidPackager.pro   qmake project (CONFIG += auroraapp)
  qml/                                          Silica UI (file picker, configure, build, result pages;
                                                actions in the Aurora.Controls AppBar and buttons)
  src/                                          C++ sources
rpm/aurora/packager.spec, packager.desktop, icons/   packaging of the application itself
tools/build-aurora-packager.sh                  build host orchestration
```

See `docs/PACKAGER.md` for the package layout, the build and the device flow.
