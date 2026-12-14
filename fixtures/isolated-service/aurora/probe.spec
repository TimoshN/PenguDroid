%global debug_package %{nil}
%global _build_id_links none
%global __os_install_post %{nil}

Name: %{probe_name}
Version: 1.0
Release: %{probe_release}
Summary: Test the Aurora RuntimeManager worker isolation boundary
License: Apache-2.0
AutoReqProv: no

%description
A developer-only RuntimeManager worker probe with optional synthetic ART and Binder RPC tests. It does not launch guest applications.

%install
install -Dm755 %{probe_binary} %{buildroot}/usr/bin/%{name}
install -Dm644 %{probe_desktop} %{buildroot}/usr/share/applications/%{name}.desktop
for size in 86 108 128 172; do
    install -Dm644 "%{probe_icons}/${size}x${size}/apps/io.github.denizomer10.PenguDroidPackager.png" \
        "%{buildroot}/usr/share/icons/hicolor/${size}x${size}/apps/%{name}.png"
done
%if 0%{?probe_with_art}
install -d %{buildroot}/usr/share/%{name}
cp -a %{probe_art_stage}/. %{buildroot}/usr/share/%{name}/
%if 0%{?probe_with_widget}
install -d %{buildroot}/usr/share/%{name}/widget-fixture
cp -a %{probe_widget_stage}/. %{buildroot}/usr/share/%{name}/widget-fixture/
%endif
%endif

%files
/usr/bin/%{name}
/usr/share/applications/%{name}.desktop
/usr/share/icons/hicolor/*/apps/%{name}.png
%if 0%{?probe_with_art}
/usr/share/%{name}/
%endif
