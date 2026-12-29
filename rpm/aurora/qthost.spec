%global debug_package %{nil}
%global _build_id_links none
%global __os_install_post %{nil}
%global pkg %{?qthost_package}%{!?qthost_package:io.github.denizomer10.MaxNext}
%global __provides_exclude_from ^/usr/share/%{pkg}/lib/.*$
%global __requires_exclude_from ^/usr/share/%{pkg}/lib/.*$

AutoReqProv:    no
Name:           %{pkg}
Version:        %{?qthost_version}%{!?qthost_version:0.3.0}
Release:        %{?qthost_release}%{!?qthost_release:1}%{?qthost_release_suffix}%{!?qthost_release_suffix:.aurora}
Summary:        Experimental Android compatibility layer for Aurora OS (Silica Qt host)
License:        %{?qthost_license}%{!?qthost_license:Apache-2.0}
URL:            https://github.com/denizomer10/PenguDroid
Source0:        pengudroid-aurora.tar.gz

%description
PenguDroid hosts Android applications as ordinary Linux processes.
This is an experimental AArch64/Aurora OS package that presents guest
frames through a Silica (Qt/QML) application instead of the daemon's own
Wayland window: the Qt host owns the window, imports each Android gralloc
buffer as an EGL image texture and forwards touch/keys to the guest.
The guest's files, the APK and the runtime live under /usr/share/<package>;
the daemon runs as a child of the Silica application.
The Android 17 ARM64 runtime must be prepared separately on a build host.
Regular/store validation still needs to be repeated for each target release.

%prep
%setup -q -n pengudroid-aurora

%build
# Contains the cross-compiled Silica application and the prebuilt template.

%install
mkdir -p %{buildroot}
cp -a usr %{buildroot}/

%files
/usr/bin/%{pkg}
%if 0%{?qthost_libexec}
/usr/libexec/%{pkg}/
%endif
/usr/share/%{pkg}/
/usr/share/applications/%{pkg}.desktop
/usr/share/icons/hicolor/*/apps/%{pkg}.png

%changelog
* Thu Dec 10 2026 PenguDroid contributors - 0.3.0-1.aurora
- The Silica (Qt) presentation host replaces the daemon's own Wayland
  window: the Qt application owns the window, imports the Android gralloc
  buffers and forwards touch, keyboard and the system file picker.
- Keyboard is produced by the host (QInputMethod) on the daemon's request;
  the keyboard no longer resizes the guest surface.
* Wed Dec 10 2026 PenguDroid contributors - 0.1.0-1.qt
- First aurora-qt build as a standalone package: Silica host owns the
  window, daemon forwards frames.
