<p align="center">
  <a href="../README.md"><img src="../res/logo-header.svg" alt="iDesk"></a>
</p>

# iDesk · Esperanto

Per iDesk vi povas atingi foran labortablon kaj transdoni dosierojn. Konektu vin nur al aparatoj, kiujn vi rajtas uzi.

[Eldonoj](https://github.com/OEM-OSS/iDesk/releases) · [Agordoj de la servilo](../flutter/README.md#server-settings) · [English](../README.md)

[OEM-OSS/iDesk](https://github.com/OEM-OSS/iDesk) · [RustDesk (upstream)](https://github.com/rustdesk/rustdesk) · [GNU AGPL v3](../LICENCE)

iDesk uzas Flutter. Ni kreas la eldonojn per GitHub Actions. La sekvaj ekzemploj rilatas al la pli malnova interfaco Sciter.

[Quick Build](../.github/workflows/quick-win-android.yml) · [Flutter](../.github/workflows/flutter-build.yml)

<details>
<summary>Sciter SDK · Linux · Docker</summary>

## Dependantaĵoj

Sciter SDK

[Windows](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.win/x64/sciter.dll) |
[Linux](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.lnx/x64/libsciter-gtk.so) |
[MacOS](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.osx/libsciter.dylib)

## Paŝoj por kompili

- Preparu vian medion de programado Rust kaj vian medion de kompilado C++

- Instalu [vcpkg](https://github.com/microsoft/vcpkg), kaj agordu la medivariablon `VCPKG_ROOT` korekte

  - Windows: vcpkg install libvpx:x64-windows-static libyuv:x64-windows-static opus:x64-windows-static aom:x64-windows-static
  - Linux/MacOS: vcpkg install libvpx libyuv opus aom

- Plenumu `cargo run`

## Kiel kompili sur Linukso

### Ubuntu 18 (Debian 10)

```sh
sudo apt install -y g++ gcc git curl wget nasm yasm libgtk-3-dev clang libxcb-randr0-dev libxdo-dev libxfixes-dev libxcb-shape0-dev libxcb-xfixes0-dev libasound2-dev libpulse-dev cmake
```

### Fedora 28 (CentOS 8)

```sh
sudo yum -y install gcc-c++ git curl wget nasm yasm gcc gtk3-devel clang libxcb-devel libxdo-devel libXfixes-devel pulseaudio-libs-devel cmake alsa-lib-devel
```

### Arch (Manjaro)

```sh
sudo pacman -Syu --needed unzip git cmake gcc curl wget yasm nasm zip make pkg-config clang gtk3 xdotool libxcb libxfixes alsa-lib pipewire
```

### Instali vcpkg

```sh
git clone https://github.com/microsoft/vcpkg
cd vcpkg
git checkout 2023.04.15
cd ..
vcpkg/bootstrap-vcpkg.sh
export VCPKG_ROOT=$HOME/vcpkg
vcpkg/vcpkg install libvpx libyuv opus aom
```

### Ripari libvpx (Por Fedora)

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

### Kompili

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

## Kiel kompili kun Docker

Komencu klonante la deponejon kaj kompilu la konteneron Docker:

```sh
git clone https://github.com/OEM-OSS/iDesk
cd iDesk
docker build -t "idesk-builder" .
```

Tiam, ĉiuj fojoj, kiuj vi bezonas kompili la programon, plenumu tiun komandon:

```sh
docker run --rm -it -v "$PWD:/home/user/idesk" -v idesk-git-cache:/home/user/.cargo/git -v idesk-registry-cache:/home/user/.cargo/registry -e PUID="$(id -u)" -e PGID="$(id -g)" idesk-builder
```

Notu, ke la unua kompilado povas daŭri longe, antaŭ ke la dependantaĵoj estu kaŝitaj, sekvaj kompiladoj estos pli rapidaj. Aldone, se vi bezonas specifi diferentajn argumentojn por la kompilkomando, vi povas fari ĝin en la fine de la komando, en la posicio `<OPTIONAL-ARGS>`. Ekzemple, se vi volas kompili version de eldono optimigita, vi plenumus la komandon supre, kun `--release`. La plenumebla dosiero disponeblos en la cela dosierujo sur via sistemo, kaj povos esti plenumita kun:

```sh
target/debug/idesk
```

Aŭ, se vi plenumas eldonan plenumeblan dosieron:

```sh
target/release/idesk
```

Bonvolu certigi, ke vi plenumas tiujn komandojn el la radiko de la deponejo iDesk, alie la programo povus esti nekapabla de trovi la devigajn resursojn. Ankaŭ notu, ke la aliaj subkomandoj de cargo kiel `install` aŭ `run` momente ne estas subtenitaj per tiu metodo, ĉar instalus aŭ plenumus la programon en la kontenero anstataŭ de la gastiganto.
</details>

## Dosierstrukturo

- **[libs/hbb_common](../libs/hbb_common)** — Agordoj kaj reto (TCP/UDP, [rendezvous.proto](../libs/hbb_common/protos/rendezvous.proto))
- **[libs/base](../libs/base)** — Mesaĝoj kaj dosiertransigo ([message.proto](../libs/base/protos/message.proto), [fs.rs](../libs/base/src/fs.rs))
- **[libs/scrap](../libs/scrap)** — Ekrankaptado kaj videaj kodekoj ([codec.rs](../libs/scrap/src/common/codec.rs))
- **[libs/enigo](../libs/enigo)** — operaciumspecifa kontrolo de klavaro/muso
- **[src/ui](../src/ui)** — interfaco
- **[src/server](../src/server)** — aŭdio/poŝo/enigo/videa servoj, kaj retkonektoj
- **[src/client.rs](../src/client.rs)** — starti konekto kun samtavolo
- **[src/rendezvous_mediator.rs](../src/rendezvous_mediator.rs)** — komuniki kun [iDesk-Server](../flutter/README.md#server-settings), atendi foran direktan (TCP hole punching) aŭ relajsatan konekton
- **[src/platform](../src/platform)** — operaciumspecifa kodo
- **[flutter](../flutter)** — [Dart](../flutter/lib) · [Android](../flutter/android) · [iOS](../flutter/ios) · [Windows](../flutter/windows) · [Linux](../flutter/linux) · [macOS](../flutter/macos)

---

[العربية](README-AR.md) · [Čeština](README-CS.md) · [Dansk](README-DA.md) · [Deutsch](README-DE.md) · [Español](README-ES.md) · [فارسی](README-FA.md) · [Suomi](README-FI.md) · [Français](README-FR.md) · [Ελληνικά](README-GR.md) · [Magyar](README-HU.md) · [Bahasa Indonesia](README-ID.md) · [Italiano](README-IT.md) · [日本語](README-JP.md) · [ქართული](README-KA.md) · [한국어](README-KR.md) · [മലയാളം](README-ML.md) · [Nederlands](README-NL.md) · [Norsk](README-NO.md) · [Polski](README-PL.md) · [Português (Brasil)](README-PTBR.md) · [Português (Portugal)](README-PTPT.md) · [Română](README-RO.md) · [Русский](README-RU.md) · [Türkçe](README-TR.md) · [Українська](README-UA.md) · [Tiếng Việt](README-VN.md) · [中文](README-ZH.md)
