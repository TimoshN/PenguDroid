%global debug_package %{nil}
%global _build_id_links none
%global __os_install_post %{nil}
Name: io.github.denizomer10.PenguDroidBionicProbe
Version: 1.0
Release: %{probe_release}
Summary: Local diagnostic for the standalone Android runtime on Aurora
License: Apache-2.0 and BSD
AutoReqProv: no

%description
Developer-only, local diagnostic. Framework builds run a bundled APK in a
private runtime without installing it into Android.

%install
install -Dm755 %{probe_work}/host %{buildroot}/usr/bin/%{name}
install -Dm644 %{probe_desktop} %{buildroot}/usr/share/applications/%{name}.desktop
install -Dm755 %{probe_work}/guest %{buildroot}/usr/libexec/%{name}/pd-guest
%if 0%{?probe_multilib}
install -Dm755 %{probe_work}/guest64 %{buildroot}/usr/libexec/%{name}/pd-guest64
%endif
%if 0%{?probe_portable}
install_portable() {
    install -Dm755 "%{probe_runtime}/$1/ld-android.so" "%{buildroot}/usr/libexec/%{name}/pd-linker$2"
    for file in "%{probe_runtime}/$1/"*.so "%{probe_runtime}/$1/p" "%{probe_runtime}/$1/ld"; do
        test "${file##*/}" != ld-android.so || continue
        install -Dm644 "$file" "%{buildroot}/usr/share/%{name}/lib$3/${file##*/}"
    done
%if 0%{?probe_art}
%if 0%{?probe_framework}
    install -Dm755 "%{probe_runtime}/$1/process" "%{buildroot}/usr/libexec/%{name}/pd-process$2"
%endif
    install -Dm755 "%{probe_runtime}/$1/vm" "%{buildroot}/usr/libexec/%{name}/pd-vm$2"
%endif
}
%if 0%{?probe_art}
install -d "%{buildroot}/usr/share/%{name}/boot"
cp -R "%{probe_runtime}/boot/." "%{buildroot}/usr/share/%{name}/boot/"
%if 0%{?probe_framework}
# APM may omit empty directories. Preserve nativeLibraryDir for DEX-only
# applications without adding any shared library to the payload.
for abi in armeabi-v7a arm64-v8a; do
    dir="%{buildroot}/usr/share/%{name}/boot/app/$abi"
    if test -d "$dir" && test -z "$(ls -A "$dir")"; then
        echo "$abi" > "$dir/abi.txt"
    fi
done
%endif
%endif
install_portable %{probe_isa} '' ''
%if 0%{?probe_multilib}
install_portable arm64 64 /arm64
%endif
%else
install -Dm755 %{probe_runtime}/bin/%{probe_linker} %{buildroot}/usr/libexec/%{name}/pd-linker
%if 0%{?probe_multilib}
install -Dm755 %{probe_runtime}/bin/linker64 %{buildroot}/usr/libexec/%{name}/pd-linker64
for lib in libc libdl libm; do
    install -Dm644 "%{probe_runtime}/lib64/bionic/$lib.so" "%{buildroot}/usr/share/%{name}/lib/arm64/$lib.so"
done
%endif
for lib in libc libdl libm; do
    install -Dm644 "%{probe_runtime}/%{probe_lib}/bionic/$lib.so" "%{buildroot}/usr/share/%{name}/lib/$lib.so"
done
%endif
for size in 86 108 128 172; do
    install -Dm644 "%{probe_icons}/${size}x${size}/apps/io.github.denizomer10.PenguDroidPackager.png" \
        "%{buildroot}/usr/share/icons/hicolor/${size}x${size}/apps/%{name}.png"
done

%files
/usr/bin/%{name}
/usr/libexec/%{name}/
/usr/share/%{name}/
/usr/share/applications/%{name}.desktop
/usr/share/icons/hicolor/*/apps/%{name}.png
