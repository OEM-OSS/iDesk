Name:       idesk
Version:    1.5.5
Release:    0
Summary:    iDesk remote desktop client
License:    GPL-3.0
URL:        https://github.com/OEM-OSS/iDesk
Vendor:     OEM-OSS
Requires:   gtk3 libxcb libXfixes alsa-lib libva2 gstreamer1-plugins-base
Recommends: libayatana-appindicator-gtk3 libxdo

# https://docs.fedoraproject.org/en-US/packaging-guidelines/Scriptlets/

%description
iDesk is an open-source remote desktop client.

%prep
# we have no source, so nothing here

%build
# we have no source, so nothing here

%global __python %{__python3}

%install
mkdir -p %{buildroot}/usr/bin/
mkdir -p %{buildroot}/usr/share/idesk/
mkdir -p %{buildroot}/usr/share/idesk/files/
mkdir -p %{buildroot}/usr/share/icons/hicolor/256x256/apps/
mkdir -p %{buildroot}/usr/share/icons/hicolor/scalable/apps/
install -m 755 $HBB/target/release/idesk %{buildroot}/usr/bin/idesk
install $HBB/libsciter-gtk.so %{buildroot}/usr/share/idesk/libsciter-gtk.so
install $HBB/res/idesk.service %{buildroot}/usr/share/idesk/files/
install $HBB/res/128x128@2x.png %{buildroot}/usr/share/icons/hicolor/256x256/apps/idesk.png
install $HBB/res/scalable.svg %{buildroot}/usr/share/icons/hicolor/scalable/apps/idesk.svg
install $HBB/res/idesk.desktop %{buildroot}/usr/share/idesk/files/
install $HBB/res/idesk-link.desktop %{buildroot}/usr/share/idesk/files/

%files
/usr/bin/idesk
/usr/share/idesk/libsciter-gtk.so
/usr/share/idesk/files/idesk.service
/usr/share/icons/hicolor/256x256/apps/idesk.png
/usr/share/icons/hicolor/scalable/apps/idesk.svg
/usr/share/idesk/files/idesk.desktop
/usr/share/idesk/files/idesk-link.desktop
/usr/share/idesk/files/__pycache__/*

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
    rm /usr/share/applications/idesk.desktop || true
    rm /usr/share/applications/idesk-link.desktop || true
    update-desktop-database
  ;;
  1)
    # for upgrade
  ;;
esac
