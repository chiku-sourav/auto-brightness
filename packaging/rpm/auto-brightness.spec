%global debug_package %{nil}

Name:           auto-brightness
Version:        %{?app_version}%{!?app_version:0.1.0}
Release:        1%{?dist}
Summary:        Cross-platform webcam ambient screen brightness and color controller

License:        MIT OR Apache-2.0
URL:            https://github.com/chiku-sourav/auto-brightness

Requires:       systemd-libs
Recommends:     i2c-tools
Suggests:       ddcutil

%description
Auto-Brightness periodically samples ambient room light using your laptop
webcam, computes exposure-aware luminance and a customizable PCHIP calibration
curve, and smoothly adjusts built-in laptop panels (systemd-logind/sysfs),
external DDC/CI monitors, and optional color temperature or dimming overlays.

%prep
# Sources are staged by scripts/build-rpm.sh into %%{_sourcedir}

%build
# Built via Cargo before invoking rpmbuild

%install
install -Dm755 "%{_sourcedir}/auto-brightness" "%{buildroot}%{_bindir}/auto-brightness"
install -Dm644 "%{_sourcedir}/io.autobrightness.app.desktop" "%{buildroot}%{_datadir}/applications/io.autobrightness.app.desktop"
install -Dm644 "%{_sourcedir}/io.autobrightness.app.svg" "%{buildroot}%{_datadir}/icons/hicolor/scalable/apps/io.autobrightness.app.svg"
install -Dm644 "%{_sourcedir}/io.autobrightness.app.metainfo.xml" "%{buildroot}%{_datadir}/metainfo/io.autobrightness.app.metainfo.xml"
install -Dm644 "%{_sourcedir}/45-auto-brightness-i2c.rules" "%{buildroot}%{_udevrulesdir}/45-auto-brightness-i2c.rules"
install -Dm644 "%{_sourcedir}/auto-brightness.service" "%{buildroot}%{_userunitdir}/auto-brightness.service"
install -Dm644 "%{_sourcedir}/README.md" "%{buildroot}%{_docdir}/%{name}/README.md"

%check
if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate %{buildroot}%{_datadir}/applications/io.autobrightness.app.desktop
fi
if command -v appstreamcli >/dev/null 2>&1; then
  appstreamcli validate --no-net %{buildroot}%{_datadir}/metainfo/io.autobrightness.app.metainfo.xml
fi

%post
udevadm control --reload-rules >/dev/null 2>&1 || :

%files
%doc %{_docdir}/%{name}/README.md
%{_bindir}/auto-brightness
%{_datadir}/applications/io.autobrightness.app.desktop
%{_datadir}/icons/hicolor/scalable/apps/io.autobrightness.app.svg
%{_datadir}/metainfo/io.autobrightness.app.metainfo.xml
%{_udevrulesdir}/45-auto-brightness-i2c.rules
%{_userunitdir}/auto-brightness.service

%changelog
* Tue Dec 08 2026 Auto-Brightness Contributors <auto-brightness@users.noreply.github.com> - 0.1.0-1
- Initial Fedora RPM package
