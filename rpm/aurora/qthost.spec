%global debug_package %{nil}
%global _build_id_links none
%global __os_install_post %{nil}
%global __provides_exclude_from ^/usr/share/io.github.denizomer10.PenguDroidQtHost/lib/.*$
%global __requires_exclude_from ^/usr/share/io.github.denizomer10.PenguDroidQtHost/lib/.*$

AutoReqProv:    no
Name:           io.github.denizomer10.PenguDroidQtHost
Version:        0.1.0
Release:        %{?qthost_release}%{!?qthost_release:1}.qt
Summary:        Experimental Android compatibility layer for Aurora OS (Silica Qt host)
License:        Apache-2.0
URL:            https://github.com/denizomer10/PenguDroid
Source0:        pengudroid-aurora.tar.gz

%description
PenguDroid hosts Android applications as ordinary Linux processes.
This is an experimental AArch64/Aurora OS package that presents guest
frames through a Silica (Qt/QML) application instead of the daemon's own
Wayland window: the Qt host owns the window, imports each Android gralloc
buffer as an EGL image texture and forwards touch/keys to the guest.
This package is intentionally separate from io.github.denizomer10.MaxNext
so both presentation paths can be installed side by side.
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
/usr/bin/io.github.denizomer10.PenguDroidQtHost
/usr/share/io.github.denizomer10.PenguDroidQtHost/
/usr/share/applications/io.github.denizomer10.PenguDroidQtHost.desktop
/usr/share/icons/hicolor/*/apps/io.github.denizomer10.PenguDroidQtHost.png

%changelog
* Wed Dec 10 2026 PenguDroid contributors - 0.1.0-1.qt
- First aurora-qt build as a standalone package: Silica host owns the
  window, daemon forwards frames.
