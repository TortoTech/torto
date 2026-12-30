Name:           torto
Version:        %{torto_version}
Release:        %{torto_revision}
Summary:        Native e-book reader with notes and highlights
License:        AGPL-3.0-only
URL:            https://github.com/TortoTech/torto
Source0:        torto.tar.gz
# The binary is already stripped by Cargo. Preserve it byte-for-byte.
%global debug_package %{nil}
%global __os_install_post %{nil}
Requires:       glibc >= 2.35
Requires:       shared-mime-info
# winit, wgpu and the file picker load these shared objects on demand.
Requires:       libvulkan.so.1()(64bit) libfontconfig.so.1()(64bit) libdbus-1.so.3()(64bit)
Requires:       libxkbcommon.so.0()(64bit) libxkbcommon-x11.so.0()(64bit)
Requires:       libwayland-client.so.0()(64bit) libwayland-cursor.so.0()(64bit)
Requires:       libX11.so.6()(64bit) libX11-xcb.so.1()(64bit) libxcb.so.1()(64bit)
Requires:       libXcursor.so.1()(64bit) libXi.so.6()(64bit) libXrandr.so.2()(64bit)
Recommends:     xdg-desktop-portal zenity xdg-utils ca-certificates

%description
Read EPUB, PDF, MOBI, AZW3, FB2, CBZ and CHM books in independent windows.

%install
mkdir -p "%{buildroot}/usr"
tar --strip-components=1 -xzf "%{SOURCE0}" -C "%{buildroot}/usr"
echo rpm > "%{buildroot}/usr/share/doc/torto/package-format"

%files
%defattr(-,root,root,-)
/usr/bin/torto
/usr/share/applications/org.tortotech.torto.desktop
/usr/share/metainfo/org.tortotech.torto.metainfo.xml
/usr/share/icons/hicolor/*/apps/org.tortotech.torto.png
%dir /usr/share/doc/torto
%license /usr/share/doc/torto/copyright
%license /usr/share/doc/torto/README_hyph_*.txt
/usr/share/doc/torto/package-format
%doc /usr/share/doc/torto/README.md
