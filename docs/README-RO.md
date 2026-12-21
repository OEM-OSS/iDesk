<p align="center">
  <a href="../README.md"><img src="../res/logo-header.svg" alt="iDesk"></a>
</p>

# iDesk · Română

Cu iDesk puteți accesa un desktop la distanță și transfera fișiere. Conectați-vă doar la dispozitivele pentru care aveți permisiune de acces.

[Versiuni](https://github.com/OEM-OSS/iDesk/releases) · [Setările serverului](../flutter/README.md#server-settings) · [English](../README.md)

[OEM-OSS/iDesk](https://github.com/OEM-OSS/iDesk) · [RustDesk (upstream)](https://github.com/rustdesk/rustdesk) · [GNU AGPL v3](../LICENCE)

iDesk utilizează Flutter. Versiunile sunt compilate cu GitHub Actions. Exemplele de mai jos se referă la vechea interfață Sciter.

[Quick Build](../.github/workflows/quick-win-android.yml) · [Flutter](../.github/workflows/flutter-build.yml)

<details>
<summary>Sciter SDK · Linux · Docker</summary>

## Dependențe

Sciter SDK

[Windows](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.win/x64/sciter.dll) |
[Linux](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.lnx/x64/libsciter-gtk.so) |
[macOS](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.osx/libsciter.dylib)

## Pași pentru construire (Raw Steps to build)

- Pregătește mediul de dezvoltare Rust și mediul de construire C++

- Instalează [vcpkg](https://github.com/microsoft/vcpkg) și setează corect variabila de mediu `VCPKG_ROOT`

  - Windows: vcpkg install libvpx:x64-windows-static libyuv:x64-windows-static opus:x64-windows-static aom:x64-windows-static
  - Linux/macOS: vcpkg install libvpx libyuv opus aom

- rulează `cargo run`

## Cum se construiește pe Linux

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

### Instalează vcpkg

```sh
git clone https://github.com/microsoft/vcpkg
cd vcpkg
git checkout 2023.04.15
cd ..
vcpkg/bootstrap-vcpkg.sh
export VCPKG_ROOT=$HOME/vcpkg
vcpkg/vcpkg install libvpx libyuv opus aom
```

### Repară libvpx (Pentru Fedora)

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
git clone https://github.com/OEM-OSS/iDesk
cd iDesk
mkdir -p target/debug
wget https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.lnx/x64/libsciter-gtk.so
mv libsciter-gtk.so target/debug
VCPKG_ROOT=$HOME/vcpkg cargo run
```

## Cum să construiești cu Docker

Începe prin clonarea repository-ului și construirea imaginii Docker:

```sh
git clone https://github.com/OEM-OSS/iDesk
cd iDesk
docker build -t "idesk-builder" .
```

Apoi, de fiecare dată când trebuie să construiești aplicația, rulează comanda următoare:

```sh
docker run --rm -it -v "$PWD:/home/user/idesk" -v idesk-git-cache:/home/user/.cargo/git -v idesk-registry-cache:/home/user/.cargo/registry -e PUID="$(id -u)" -e PGID="$(id -g)" idesk-builder
```

Reține că prima construire poate dura mai mult până când dependențele sunt în cache; construirile ulterioare vor fi mai rapide. De asemenea, dacă trebuie să specifici argumente diferite comenzii de build, le poți adăuga la finalul comenzii în poziția `<OPTIONAL-ARGS>`. De exemplu, pentru a construi o versiune optimizată de release, adaugă `--release`. Executabilul rezultat va fi disponibil în folderul `target` pe sistemul tău, și poate fi rulat cu:

```sh
target/debug/idesk
```

Sau, dacă rulezi un executabil release:

```sh
target/release/idesk
```

Asigură-te că rulezi aceste comenzi din rădăcina repository-ului iDesk, altfel aplicația poate să nu găsească resursele necesare. De asemenea, reține că alte subcomenzi cargo, cum ar fi `install` sau `run`, nu sunt acceptate în prezent prin această metodă, deoarece ar instala sau rula programul în interiorul containerului în loc de gazdă.
</details>

## Structura fișierelor

- **[libs/hbb_common](../libs/hbb_common)** — Configurare și rețea (TCP/UDP, [rendezvous.proto](../libs/hbb_common/protos/rendezvous.proto))
- **[libs/base](../libs/base)** — Mesaje și transfer de fișiere ([message.proto](../libs/base/protos/message.proto), [fs.rs](../libs/base/src/fs.rs))
- **[libs/scrap](../libs/scrap)** — Captură de ecran și codecuri video ([codec.rs](../libs/scrap/src/common/codec.rs))
- **[libs/enigo](../libs/enigo)** — control tastatură/mouse specific platformei
- **[libs/clipboard](../libs/clipboard)** — implementare copy/paste pentru fișiere pentru Windows, Linux, macOS.
- **[src/ui](../src/ui)** — interfață Sciter învechită (depreciată)
- **[src/server](../src/server)** — servicii audio/clipboard/input/video și conexiuni de rețea
- **[src/client.rs](../src/client.rs)** — inițiază o conexiune peer
- **[src/rendezvous_mediator.rs](../src/rendezvous_mediator.rs)** — comunică cu [iDesk-Server](../flutter/README.md#server-settings), așteaptă conexiune directă remote (TCP hole punching) sau prin relay
- **[src/platform](../src/platform)** — cod specific platformei
- **[flutter](../flutter)** — cod Flutter pentru desktop și mobil

---

[العربية](README-AR.md) · [Čeština](README-CS.md) · [Dansk](README-DA.md) · [Deutsch](README-DE.md) · [Esperanto](README-EO.md) · [Español](README-ES.md) · [فارسی](README-FA.md) · [Suomi](README-FI.md) · [Français](README-FR.md) · [Ελληνικά](README-GR.md) · [Magyar](README-HU.md) · [Bahasa Indonesia](README-ID.md) · [Italiano](README-IT.md) · [日本語](README-JP.md) · [ქართული](README-KA.md) · [한국어](README-KR.md) · [മലയാളം](README-ML.md) · [Nederlands](README-NL.md) · [Norsk](README-NO.md) · [Polski](README-PL.md) · [Português (Brasil)](README-PTBR.md) · [Português (Portugal)](README-PTPT.md) · [Русский](README-RU.md) · [Türkçe](README-TR.md) · [Українська](README-UA.md) · [Tiếng Việt](README-VN.md) · [中文](README-ZH.md)
