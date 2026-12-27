%global debug_package %{nil}
%global _build_id_links none
%global __os_install_post %{nil}
%global __provides_exclude_from ^/usr/share/io.github.denizomer10.PenguDroidPackager/.*$
%global __requires_exclude_from ^/usr/share/io.github.denizomer10.PenguDroidPackager/.*$

AutoReqProv:    no
Name:           io.github.denizomer10.PenguDroidPackager
Version:        0.3.23
# tools/build-aurora-packager.sh passes --define "packager_release N".
Release:        %{?packager_release}%{!?packager_release:1}
Summary:        Builds Aurora OS RPM packages with the PenguDroid runtime from Android APKs
License:        Apache-2.0
URL:            https://github.com/denizomer10/PenguDroid
Source0:        pengudroid-packager.tar.gz

%description
PenguDroid Packager is a Silica application that turns an Android APK into an
installable Aurora OS RPM: it adds the PenguDroid multi-call binary, the
compatibility shims, the de-bionic'd Android library set, the minimized
Android 17 runtime, the application's own native libraries, a desktop entry and
launcher icons, and signs the result. Everything runs on the device; no
rpmbuild, Python or developer workstation is needed.

The package bundles the PSDK rpmsign-external tool and the public regular
developer test key for signing.

%prep
%setup -q -n pengudroid-packager

%build
# Contains the cross-compiled Silica application and the prebuilt template.

%install
mkdir -p %{buildroot}
cp -a usr %{buildroot}/

%files
/usr/bin/io.github.denizomer10.PenguDroidPackager
/usr/share/io.github.denizomer10.PenguDroidPackager/
/usr/share/applications/io.github.denizomer10.PenguDroidPackager.desktop
/usr/share/icons/hicolor/*/apps/io.github.denizomer10.PenguDroidPackager.png

%changelog
* Mon Dec 28 2026 PenguDroid contributors - 0.3.23-1
- Bundle PenguDroid 0.3.15 with the ARMv7 process startup fix.
- Restore the caller window after returning from an activity launched for a result.
* Sun Dec 27 2026 PenguDroid contributors - 0.3.22-1
- Request system keep-alive and prevent display blanking during GUI RPM builds.
* Sun Dec 27 2026 PenguDroid contributors - 0.3.21-1
- Bundle PenguDroid 0.3.14 with a shared Hybris allocator and reduced bitmap descriptor usage.
- Preserve data URIs in explicit broadcast PendingIntent identities for download notifications.
* Sun Dec 27 2026 PenguDroid contributors - 0.3.20-1
- Keep the host personality when launching the ARM32 AOT compiler under Sailjail.
* Sun Dec 27 2026 PenguDroid contributors - 0.3.19-1
- Parallelize dex2oat method compilation, with automatic and manual thread limits.
* Sun Dec 27 2026 PenguDroid contributors - 0.3.18-1
- Use stateless Bionic getentropy for dex2oat on kernels without MADV_WIPEONFORK.
- Bundle PenguDroid 0.3.13.
* Sun Dec 27 2026 PenguDroid contributors - 0.3.17-1
- Bundle PenguDroid 0.3.12 with updated Qt lifecycle, rendering and local accounts.
- Offer per-app dex2oat compilation and show template and launch capabilities.
* Tue Dec 22 2026 PenguDroid contributors - 0.3.16-1
- Bundle PenguDroid 0.3.11 with improved app class loading and native library compatibility.
- Reject incompatible APK architectures and preserve non-ELF data stored as .so files.
- Keep Android framework crypto libraries separate from those supplied by APKs.
* Mon Dec 21 2026 PenguDroid contributors - 0.3.15-1
- Bundle PenguDroid 0.3.10 with Hybris hardware bitmap support.
- Preserve Binder replies until release and report stable status bar insets to Android.
* Sun Dec 20 2026 PenguDroid contributors - 0.3.14-1
- Bundle PenguDroid 0.3.9 with improved Android ELF loading and Bionic compatibility.
* Sun Dec 20 2026 PenguDroid contributors - 0.3.13-1
- Bundle PenguDroid 0.3.8 with capability-based launch defaults and ART, graphics and codec diagnostics.
- Show Android ID, storage and memory usage and allow cache and data clearing without changing the ID.
- Configure per-APK launch settings from the Qt host without repackaging.
* Sun Dec 20 2026 PenguDroid contributors - 0.3.12-1
- Open local APKs and XAPKs from the Aurora file manager via OpenURI.
* Sat Dec 19 2026 PenguDroid contributors - 0.3.11-1
- Read each Android resource configuration separately and skip transparent launcher icons.
- Fall back to the adaptive icon when the raster alternatives cannot be decoded (e.g. Yandex Go).
* Sat Dec 19 2026 PenguDroid contributors - 0.3.10-1
- Bundle PenguDroid 0.3.7 with Android fullscreen support in the Qt host.
- Derive readable Aurora package IDs from Android manifests, with an explicit legacy ID for upgrades.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.9-1
- Bundle PenguDroid 0.3.6 with Android-compatible errors for closing a null library handle.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.8-1
- Bundle PenguDroid 0.3.5 with ARM mutex attribute compatibility for explicit default mutexes.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.7-4
- Show native guest aborts from the current launch log without waiting for process exit.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.7-3
- Stay within Sailjail's 80-character package ID limit, including for hashed IDs.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.7-2
- Use a deterministic Aurora ID if the manifest organization contains uppercase letters.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.7-1
- Accept XAPK split packages and install the original APKs without repacking them.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.6-1
- Allow Packager pages and file pickers to rotate with the system.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.5-1
- Bundle PenguDroid 0.3.3 with lazy WebView enabled by default for packaged Qt guests.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.4-1
- Derive the application name, package ID and version from the APK in the GUI; keep RPM release editable.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.3-1
- Track RPM releases per Android package and name Documents subdirectories after the APK package ID.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.2-2
- Ship the compact Android runtime and split, separately signed WebView provider.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.2-1
- Bundle PenguDroid 0.3.2, which prepares the WebView provider on first use.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.1-2
- Show startup information and a refreshable session log preview on the guest information page.
* Fri Dec 18 2026 PenguDroid contributors - 0.3.1-1
- Add guest information, detailed startup and error screens, and log export.
* Mon Dec 07 2026 PenguDroid contributors - 0.3.0-1
- Actions moved from pulley menus to the Aurora AppBar and buttons.
- The APK is chosen with the system file picker instead of a directory scan.
- Packages are written to ~/Documents/PenguDroid/<application name>/ and
  handed to the system installer when ready.
* Mon Dec 07 2026 PenguDroid contributors - 0.2.1-1
- First release of the on-device APK to RPM packager.
