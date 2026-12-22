#!/usr/bin/env bash
# GitHub Actions runs this in a native amd64 Bionic container. Keep the host
# tools native and the target libraries on the same glibc baseline as Sciter.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
export PATH="/opt/rust/bin:$PATH"
export VCPKG_ROOT=/opt/vcpkg
target=armv7-unknown-linux-gnueabihf
sysroot=/opt/armhf

echo "::group::Install native tools and the ARM hard-float cross compiler"
apt-get -o Acquire::Retries=5 update
apt-get -o Acquire::Retries=5 install -y --no-install-recommends \
    build-essential ca-certificates clang curl file git libclang-dev libssl-dev \
    gcc-arm-linux-gnueabihf g++-arm-linux-gnueabihf libc6-dev-armhf-cross \
    ninja-build pkg-config python3 python3.7 unzip wget xz-utils zip
ln -sf /usr/bin/python3.7 /usr/local/bin/python3
curl -fsSL --retry 5 -o /tmp/nasm.deb \
    https://deb.debian.org/debian/pool/main/n/nasm/nasm_2.15.05-1_amd64.deb
echo 'c860caec653b865d5b83359452d97b11f1b3ba5b18b07cac554cf72550b3bfc9  /tmp/nasm.deb' | sha256sum -c -
dpkg -i /tmp/nasm.deb
rustc --version
arm-linux-gnueabihf-gcc --version
echo "::endgroup::"

# Resolve a clean armhf package set with Ubuntu's signed index. Extract it
# without executing target postinst scripts or replacing the host's Python.
echo "::group::Extract Ubuntu 18.04 armhf development libraries"
mkdir -p /tmp/armhf-debs/partial /tmp/armhf-lists/partial "$sysroot"
touch /tmp/armhf-status
for suite in bionic bionic-updates bionic-security; do
    echo "deb [arch=armhf] http://ports.ubuntu.com/ubuntu-ports $suite main universe restricted multiverse"
done > /tmp/armhf.list
arm_apt=(apt-get -o Acquire::Retries=5 -o APT::Architecture=armhf
    -o Dir::Etc::sourcelist=/tmp/armhf.list -o Dir::Etc::sourceparts=-
    -o Dir::State::status=/tmp/armhf-status -o Dir::State::lists=/tmp/armhf-lists
    -o Dir::Cache::archives=/tmp/armhf-debs)
"${arm_apt[@]}" update
"${arm_apt[@]}" install -y --download-only --no-install-recommends \
    libc6-dev libayatana-appindicator3-dev libasound2-dev libdbus-1-dev \
    libglib2.0-dev libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
    libgtk-3-dev liblzma-dev libpulse-dev libva-dev \
    libxcb-randr0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxdo-dev libxfixes-dev
for deb in /tmp/armhf-debs/*.deb; do
    # Cargo builds vendored OpenSSL 3. Do not let Bionic's 1.1 headers or
    # archives shadow it, even if a future -dev package pulls them in.
    case "${deb##*/}" in libssl-dev_*) continue ;; esac
    dpkg-deb -x "$deb" "$sysroot"
done
# Some shared objects and linker scripts use absolute multiarch paths.
cp -a "$sysroot/lib/arm-linux-gnueabihf" /lib/
cp -a "$sysroot/usr/lib/arm-linux-gnueabihf" /usr/lib/
pc="$sysroot/usr/lib/arm-linux-gnueabihf/pkgconfig:$sysroot/usr/share/pkgconfig"
PKG_CONFIG_LIBDIR="$pc" PKG_CONFIG_SYSROOT_DIR="$sysroot" pkg-config --print-errors --exists gtk+-3.0 alsa dbus-1
for dir in /usr/lib/arm-linux-gnueabihf "$sysroot/usr/lib/arm-linux-gnueabihf"; do
    for archive in libssl.a libcrypto.a; do
        if [[ -f "$dir/$archive" ]]; then
            echo "::error::Unexpected system OpenSSL archive $dir/$archive"
            exit 1
        fi
    done
done
echo "::endgroup::"

echo "::group::Build ARMv7 static codecs using native vcpkg"
git init -q "$VCPKG_ROOT"
git -C "$VCPKG_ROOT" remote add origin https://github.com/microsoft/vcpkg
git -C "$VCPKG_ROOT" fetch --depth 1 origin "$ARMV7_VCPKG_COMMIT_ID"
git -C "$VCPKG_ROOT" checkout -q --detach FETCH_HEAD
test "$(git -C "$VCPKG_ROOT" rev-parse HEAD)" = "$ARMV7_VCPKG_COMMIT_ID"
"$VCPKG_ROOT/bootstrap-vcpkg.sh" -disableMetrics
# This target has no hwcodec. Use the repository ports but avoid rebuilding
# host copies and unused FFmpeg components from the all-platform manifest.
export USE_AOM_391=1
for attempt in 1 2 3; do
    if "$VCPKG_ROOT/vcpkg" install --classic --triplet arm-linux \
        --overlay-ports="$PWD/res/vcpkg" aom libjpeg-turbo libvpx libyuv opus; then
        break
    fi
    if [ "$attempt" = 3 ]; then
        find "$VCPKG_ROOT/buildtrees" -name '*-err.log' -size +0 -exec tail -n 50 {} +
        exit 1
    fi
    sleep 5
done
echo "::endgroup::"

echo "::group::Cross-compile iDesk Sciter"
git config --global --add safe.directory "$PWD"
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc
export CC_armv7_unknown_linux_gnueabihf=arm-linux-gnueabihf-gcc
export CXX_armv7_unknown_linux_gnueabihf=arm-linux-gnueabihf-g++
export AR_armv7_unknown_linux_gnueabihf=arm-linux-gnueabihf-ar
export CFLAGS_armv7_unknown_linux_gnueabihf="-isystem $sysroot/usr/include/arm-linux-gnueabihf -isystem $sysroot/usr/include"
export CXXFLAGS_armv7_unknown_linux_gnueabihf="$CFLAGS_armv7_unknown_linux_gnueabihf"
export PKG_CONFIG_ALLOW_CROSS=1
export PKG_CONFIG_LIBDIR_armv7_unknown_linux_gnueabihf="$pc"
export PKG_CONFIG_SYSROOT_DIR_armv7_unknown_linux_gnueabihf="$sysroot"
export BINDGEN_EXTRA_CLANG_ARGS_armv7_unknown_linux_gnueabihf="--target=arm-linux-gnueabihf --sysroot=$sysroot -I$sysroot/usr/include/arm-linux-gnueabihf"
# Let Cargo order its native search paths. rpath-link only resolves indirect shared dependencies.
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_RUSTFLAGS="-C link-arg=-Wl,-rpath-link,/usr/lib/arm-linux-gnueabihf -C link-arg=-Wl,-rpath-link,/lib/arm-linux-gnueabihf"
export CARGO_INCREMENTAL=0 CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
python3.7 ./res/inline-sciter.py
cargo build --locked --release --target "$target" --bin idesk --features inline,unix-file-copy-paste
echo "::endgroup::"

mkdir -p Release
install -m 755 "target/$target/release/idesk" Release/idesk
curl -fsSL --retry 5 -o Release/libsciter-gtk.so \
    https://raw.githubusercontent.com/c-smile/sciter-sdk/f33df075d9eb2f8d252cb88f1b2c8096e56197ed/bin.lnx/arm32/libsciter-gtk.so
echo 'e68092ef9182ab42c69f0954de5709ccc9266a2e73af47dc1eeab3a5114fe435  Release/libsciter-gtk.so' | sha256sum -c -
for binary in Release/idesk Release/libsciter-gtk.so; do
    readelf -h "$binary" | grep -E 'Machine: +ARM$'
    readelf -h "$binary" | grep 'hard-float ABI'
done
DEB_ARCH=armhf python3.7 ./build.py --package ./Release
deb="idesk-$VERSION-armv7-sciter.deb"
mv "idesk-$VERSION.deb" "$deb"
test "$(dpkg-deb -f "$deb" Architecture)" = armhf
dpkg-deb -c "$deb" > /tmp/armhf-contents
grep '/usr/share/idesk/idesk$' /tmp/armhf-contents
grep '/usr/share/idesk/libsciter-gtk\.so$' /tmp/armhf-contents
