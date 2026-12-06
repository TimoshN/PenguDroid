%global debug_package %{nil}
%global _build_id_links none
%global __os_install_post %{nil}
%global __provides_exclude_from ^/usr/share/io.github.denizomer10.PsbMobile/lib/.*$

AutoReqProv:    no
Name:           io.github.denizomer10.PsbMobile
Version:        0.2.1
# The build script passes --define "psb_release N"; APM rejects downgrades.
Release:        %{?psb_release}%{!?psb_release:1}.aurora
Summary:        PSB Mobile through PenguDroid for Aurora OS
License:        Apache-2.0
URL:            https://github.com/denizomer10/PenguDroid
Source0:        pengudroid-aurora.tar.gz

%description
Standalone development build of PSB Mobile hosted by PenguDroid.
Includes the user-supplied APK, the de-bionic'd native libraries it ships for
this architecture, the prepared Android library set in an executable package
directory, and the minimized data-only Android 17 runtime as a read-only tree.
No runtime has to be provisioned under Documents.

%prep
%setup -q -n pengudroid-aurora

%build
# Contains binaries cross-compiled by build-aurora-rpm.sh.

%install
mkdir -p %{buildroot}
cp -a usr %{buildroot}/

%files
/usr/bin/io.github.denizomer10.PsbMobile
/usr/share/io.github.denizomer10.PsbMobile/
/usr/share/applications/io.github.denizomer10.PsbMobile.desktop
/usr/share/icons/hicolor/*/apps/io.github.denizomer10.PsbMobile.png

%changelog
* Sat Nov 29 2026 PenguDroid contributors - 0.2.1-2.aurora
- Package the minimized data-only Android runtime for AArch64 and ARMv7hl.
- Prepare the library set and the APK's own native libraries at build time.
* Thu Nov 19 2026 PenguDroid contributors - 0.2.1-1.aurora
- Standalone PSB Mobile development application.
