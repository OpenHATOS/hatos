%global debug_package %{nil}

Name:           hatos-imager
Version:        %{?_version}%{!?_version:0.1.0}
Release:        1%{?dist}
Summary:        Create and verify bootable HATOS SD cards and target media

License:        MIT OR Apache-2.0
URL:            https://github.com/kerryhatcher/hatos
Source0:        hatos-imager-%{version}.tar.gz

Requires:       polkit

%description
HATOS Imager is a Rust host-side media creation suite (CLI and Iced GUI)
for writing and verifying bootable HATOS images, starting with Raspberry Pi
3 Model B microSD cards and extensible to future hardware targets.

%prep
%autosetup -n hatos-imager-%{version}

%build
# Binaries are prebuilt with `cargo build --locked --release` by scripts/package-imager-rpm.sh.

%install
install -Dm0755 bin/hatos-imager %{buildroot}%{_bindir}/hatos-imager
install -Dm0755 bin/hatos-imager-gui %{buildroot}%{_bindir}/hatos-imager-gui
install -Dm0644 share/applications/io.github.kerryhatcher.HatosImager.desktop \
    %{buildroot}%{_datadir}/applications/io.github.kerryhatcher.HatosImager.desktop
install -Dm0644 share/metainfo/io.github.kerryhatcher.HatosImager.metainfo.xml \
    %{buildroot}%{_datadir}/metainfo/io.github.kerryhatcher.HatosImager.metainfo.xml
install -Dm0644 share/icons/hicolor/scalable/apps/io.github.kerryhatcher.HatosImager.svg \
    %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/io.github.kerryhatcher.HatosImager.svg
install -Dm0644 share/polkit-1/actions/io.github.kerryhatcher.hatos-imager.policy \
    %{buildroot}%{_datadir}/polkit-1/actions/io.github.kerryhatcher.hatos-imager.policy

%files
%license LICENSE-MIT LICENSE-APACHE
%{_bindir}/hatos-imager
%{_bindir}/hatos-imager-gui
%{_datadir}/applications/io.github.kerryhatcher.HatosImager.desktop
%{_datadir}/metainfo/io.github.kerryhatcher.HatosImager.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/io.github.kerryhatcher.HatosImager.svg
%{_datadir}/polkit-1/actions/io.github.kerryhatcher.hatos-imager.policy

%changelog
* Sun Dec 06 2026 HATOS Project <hatos@example.invalid> - 0.1.0-1
- Initial RPM package for hatos-imager CLI and GUI
