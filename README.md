<p align="center">
  <img src="res/logo-header.svg" width="260" alt="iDesk"><br>
  <a href="https://github.com/OEM-OSS/iDesk/actions/workflows/quick-win-android.yml">Quick Build</a> ·
  <a href="flutter/README.md#server-settings">Server settings</a> ·
  <a href="PRIVACY.md">Privacy</a> ·
  <a href="LICENCE">License</a>
</p>

[<a href="docs/README-UA.md">Українська</a>] | [<a href="docs/README-CS.md">česky</a>] | [<a href="docs/README-ZH.md">中文</a>] | [<a href="docs/README-HU.md">Magyar</a>] | [<a href="docs/README-ES.md">Español</a>] | [<a href="docs/README-FA.md">فارسی</a>] | [<a href="docs/README-FR.md">Français</a>] | [<a href="docs/README-DE.md">Deutsch</a>] | [<a href="docs/README-PL.md">Polski</a>] | [<a href="docs/README-ID.md">Indonesian</a>] | [<a href="docs/README-FI.md">Suomi</a>] | [<a href="docs/README-ML.md">മലയാളം</a>] | [<a href="docs/README-JP.md">日本語</a>] | [<a href="docs/README-NL.md">Nederlands</a>] | [<a href="docs/README-IT.md">Italiano</a>] | [<a href="docs/README-RU.md">Русский</a>] | [<a href="docs/README-PTPT.md">Português (Portugal)</a>] | [<a href="docs/README-PTBR.md">Português (Brasil)</a>] | [<a href="docs/README-EO.md">Esperanto</a>] | [<a href="docs/README-KR.md">한국어</a>] | [<a href="docs/README-AR.md">العربي</a>] | [<a href="docs/README-VN.md">Tiếng Việt</a>] | [<a href="docs/README-DA.md">Dansk</a>] | [<a href="docs/README-GR.md">Ελληνικά</a>] | [<a href="docs/README-TR.md">Türkçe</a>] | [<a href="docs/README-NO.md">Norsk</a>] | [<a href="docs/README-RO.md">Română</a>] | [<a href="docs/README-KA.md">ქართული</a>]

## Remote access with iDesk

iDesk is an independent remote desktop client for Windows, Android, macOS, iOS and Linux.
Only connect to devices you own or have permission to manage. Never give access to an
unexpected caller. Check the identity of the person connecting before accepting a session.

### Choose a server

Set the same ID service on both devices. Get the relay address, API URL and server
public key from the administrator. The [settings guide](flutter/README.md) also covers
screen sharing and system permissions. The default deployment for this source tree
is `idesk.snoss.cc`. Anyone can configure a different deployment. A distributor can supply
`RENDEZVOUS_SERVER`, `API_SERVER` and `RS_PUB_KEY` when packaging a client.

### Installing alongside another client

iDesk uses its own settings and requests a separate device ID on first use.
Existing credentials, unattended access settings and permissions are not imported.
The application ID is `com.idesk.tunnel`. Direct IP connections default to TCP
`21218` when enabled. For other ports enter the address and port explicitly.
Local discovery uses UDP `21219`. These local defaults do not change the ports
used by your ID or relay server.

Open a successful [Quick Build](https://github.com/OEM-OSS/iDesk/actions/workflows/quick-win-android.yml)
run to download the Windows x64 EXE or Android arm64 APK from its summary.
Sign in to GitHub to download the artifacts before they expire.

## Source tree

- [Rust core](src) handles networking, sessions and platform integration.
- [Shared code](libs/hbb_common) includes configuration and protocol definitions.
- [Flutter](flutter) provides desktop and mobile interfaces. [Sciter](src/ui) supports the legacy desktop interface.
- [Resources](res) include installers, packaging scripts and platform assets.
- [Quick Build](.github/workflows/quick-win-android.yml) packages Windows x64 and Android arm64.
  Other platforms remain in the source tree and are outside the current build matrix.

## Origin and license

iDesk is derived from [RustDesk 1.5.5](https://github.com/rustdesk/rustdesk/tree/1.5.5)
and includes modifications by the iDesk contributors. The client is distributed under the
[GNU Affero General Public License v3](LICENCE). Third-party components retain their
own credits and license terms.

<details>
<summary>Historical Linux, Sciter and Docker development examples</summary>

These examples reflect older toolchains. Refer to Quick Build for current dependency versions.

## How to Build on Linux

### Ubuntu 18 (Debian 10)

```sh
sudo apt install -y zip g++ gcc git curl wget nasm yasm libgtk-3-dev clang libxcb-randr0-dev libxdo-dev \
        libxfixes-dev libxcb-shape0-dev libxcb-xfixes0-dev libasound2-dev libpulse-dev cmake make \
        libclang-dev ninja-build libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev
```

### openSUSE Tumbleweed

```sh
sudo zypper install gcc-c++ git curl wget nasm yasm gcc gtk3-devel clang libxcb-devel libXfixes-devel cmake alsa-lib-devel gstreamer-devel gstreamer-plugins-base-devel xdotool-devel
```

### Fedora 28 (CentOS 8)

```sh
sudo yum -y install gcc-c++ git curl wget nasm yasm gcc gtk3-devel clang libxcb-devel libxdo-devel libXfixes-devel pulseaudio-libs-devel cmake alsa-lib-devel gstreamer1-devel gstreamer1-plugins-base-devel
```

### Arch (Manjaro)

```sh
sudo pacman -Syu --needed unzip git cmake gcc curl wget yasm nasm zip make pkg-config clang gtk3 xdotool libxcb libxfixes alsa-lib pipewire
```

### Install vcpkg

```sh
git clone https://github.com/microsoft/vcpkg
cd vcpkg
git checkout 2023.04.15
cd ..
vcpkg/bootstrap-vcpkg.sh
export VCPKG_ROOT=$HOME/vcpkg
vcpkg/vcpkg install libvpx libyuv opus aom
```

### Fix libvpx (For Fedora)

```sh
cd vcpkg/buildtrees/libvpx/src
cd *
./configure
sed -i 's/CFLAGS+=-I/CFLAGS+=-fPIC -I/g' Makefile
sed -i 's/CXXFLAGS+=-I/CXXFLAGS+=-fPIC -I/g' Makefile
make
cp libvpx.a $HOME/vcpkg/installed/x64-linux/lib/
cd
```

### Build

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source $HOME/.cargo/env
git clone --recurse-submodules https://github.com/OEM-OSS/iDesk
cd iDesk
mkdir -p target/debug
wget https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.lnx/x64/libsciter-gtk.so
mv libsciter-gtk.so target/debug
VCPKG_ROOT=$HOME/vcpkg cargo run
```

## How to build with Docker

Begin by cloning the repository and building the Docker container:

```sh
git clone https://github.com/OEM-OSS/iDesk
cd iDesk
git submodule update --init --recursive
docker build -t "idesk-builder" .
```

Then, each time you need to build the application, run the following command:

```sh
docker run --rm -it -v $PWD:/home/user/idesk -v idesk-git-cache:/home/user/.cargo/git -v idesk-registry-cache:/home/user/.cargo/registry -e PUID="$(id -u)" -e PGID="$(id -g)" idesk-builder
```

Note that the first build may take longer before dependencies are cached, subsequent builds will be faster. Additionally, if you need to specify different arguments to the build command, you may do so at the end of the command in the `<OPTIONAL-ARGS>` position. For instance, if you wanted to build an optimized release version, you would run the command above followed by `--release`. The resulting executable will be available in the target folder on your system, and can be run with:

```sh
target/debug/idesk
```

Or, if you're running a release executable:

```sh
target/release/idesk
```

Please ensure that you run these commands from the root of the iDesk repository, or the application may not find the required resources. Also note that other cargo subcommands such as `install` or `run` are not currently supported via this method as they would install or run the program inside the container instead of the host.

</details>
