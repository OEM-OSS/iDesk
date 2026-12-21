Name:       idesk
Version:    1.5.5
Release:    0
Summary:    iDesk remote desktop client
License:    GPL-3.0
URL:        https://github.com/OEM-OSS/iDesk
Vendor:     OEM-OSS
Requires:   gtk3 libxcb1 libXfixes3 alsa-utils libXtst6 libva2 gstreamer-plugins-base gstreamer-plugin-pipewire
Recommends: libayatana-appindicator3-1 xdotool libdrm.so.2()(64bit) libEGL.so.1()(64bit) libGLESv2.so.2()(64bit)
Provides:   libdesktop_drop_plugin.so()(64bit), libdesktop_multi_window_plugin.so()(64bit), libfile_selector_linux_plugin.so()(64bit), libflutter_custom_cursor_plugin.so()(64bit), libflutter_linux_gtk.so()(64bit), libscreen_retriever_plugin.so()(64bit), libtray_manager_plugin.so()(64bit), liburl_launcher_linux_plugin.so()(64bit), libwindow_manager_plugin.so()(64bit), libwindow_size_plugin.so()(64bit), libtexture_rgba_renderer_plugin.so()(64bit)
# libdrmtap is dlopen-ed by the root service only when DRM capture is on, and falls back if it cannot
# load, so its own dependencies (newer glibc, EGL, libdrm) must not become requirements of the package.
%global __requires_exclude_from ^/usr/lib/idesk/.*$
%global __provides_exclude_from ^/usr/lib/idesk/.*$

# https://docs.fedoraproject.org/en-US/packaging-guidelines/Scriptlets/

%description
iDesk is an open-source remote desktop client.

%prep
# we have no source, so nothing here

%build
# we have no source, so nothing here

# %global __python %{__python3}

%install

mkdir -p "%{buildroot}/usr/share/idesk" && cp -r ${HBB}/flutter/build/linux/x64/release/bundle/* -t "%{buildroot}/usr/share/idesk"
mkdir -p "%{buildroot}/usr/bin"
install -Dm 644 $HBB/res/idesk.service -t "%{buildroot}/usr/share/idesk/files"
install -Dm 644 $HBB/res/idesk.desktop -t "%{buildroot}/usr/share/idesk/files"
install -Dm 644 $HBB/res/idesk-link.desktop -t "%{buildroot}/usr/share/idesk/files"
install -Dm 644 $HBB/res/128x128@2x.png "%{buildroot}/usr/share/icons/hicolor/256x256/apps/idesk.png"
install -Dm 644 $HBB/res/scalable.svg "%{buildroot}/usr/share/icons/hicolor/scalable/apps/idesk.svg"
mkdir -p "%{buildroot}/usr/lib/idesk"
so=$(find "${DRMTAP_PREBUILT_DIR:-${HBB}/third_party/libdrmtap/build-pkg}" -maxdepth 1 -type f -name 'libdrmtap.so.0.*' 2>/dev/null || true)
if [ -n "$so" ]; then install -Dm 755 "$so" -t "%{buildroot}/usr/lib/idesk"; ln -s "$(basename "$so")" "%{buildroot}/usr/lib/idesk/libdrmtap.so.0"; fi

%files
/usr/share/idesk/*
/usr/lib/idesk
/usr/share/idesk/files/idesk.service
/usr/share/icons/hicolor/256x256/apps/idesk.png
/usr/share/icons/hicolor/scalable/apps/idesk.svg
/usr/share/idesk/files/idesk.desktop
/usr/share/idesk/files/idesk-link.desktop

%changelog
# let's skip this for now

%pre
# can do something for centos7
case "$1" in
  1)
    # for install
  ;;
  2)
    # for upgrade
    systemctl stop idesk || true
  ;;
esac

%post
cp /usr/share/idesk/files/idesk.service /etc/systemd/system/idesk.service
cp /usr/share/idesk/files/idesk.desktop /usr/share/applications/
cp /usr/share/idesk/files/idesk-link.desktop /usr/share/applications/
ln -sf /usr/share/idesk/idesk /usr/bin/idesk
systemctl daemon-reload
systemctl enable idesk
systemctl start idesk
update-desktop-database

%preun
case "$1" in
  0)
    # for uninstall
    systemctl stop idesk || true
    systemctl disable idesk || true
    rm /etc/systemd/system/idesk.service || true
  ;;
  1)
    # for upgrade
  ;;
esac

%postun
case "$1" in
  0)
    # for uninstall
    rm /usr/bin/idesk || true
    rmdir /usr/lib/idesk || true
    rmdir /usr/local/idesk || true
    rmdir /usr/share/idesk || true
    rm /usr/share/applications/idesk.desktop || true
    rm /usr/share/applications/idesk-link.desktop || true
    update-desktop-database
  ;;
  1)
    # for upgrade
    rmdir /usr/lib/idesk || true
    rmdir /usr/local/idesk || true
  ;;
esac
