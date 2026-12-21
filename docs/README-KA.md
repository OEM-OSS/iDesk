<p align="center">
  <a href="../README.md"><img src="../res/logo-header.svg" alt="iDesk"></a>
</p>

# iDesk · ქართული

iDesk გაძლევთ დისტანციურ სამუშაო მაგიდასთან წვდომისა და ფაილების გადაცემის საშუალებას. დაუკავშირდით მხოლოდ იმ მოწყობილობებს, რომლებზეც წვდომის უფლება გაქვთ.

[გამოშვებები](https://github.com/OEM-OSS/iDesk/releases) · [სერვერის პარამეტრები](../flutter/README.md#server-settings) · [English](../README.md)

[OEM-OSS/iDesk](https://github.com/OEM-OSS/iDesk) · [RustDesk (upstream)](https://github.com/rustdesk/rustdesk) · [GNU AGPL v3](../LICENCE)

iDesk იყენებს Flutter-ს. გამოშვებები მზადდება GitHub Actions-ის საშუალებით. ქვემოთ მოცემული მაგალითები ეხება Sciter-ის ძველ ინტერფეისს.

[Quick Build](../.github/workflows/quick-win-android.yml) · [Flutter](../.github/workflows/flutter-build.yml)

<details>
<summary>Sciter SDK · Linux · Docker</summary>

## დამოკიდებულებები

Sciter SDK

[Windows](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.win/x64/sciter.dll) |
[Linux](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.lnx/x64/libsciter-gtk.so) |
[macOS](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.osx/libsciter.dylib)

## აწყობის ძირითადი ნაბიჯები

- მოამზადეთ Rust-ის დეველოპმენტის გარემო და C++-ის აწყობის გარემო

- დააინსტალირეთ [vcpkg](https://github.com/microsoft/vcpkg) და სწორად მიუთითეთ გარემოს ცვლადი `VCPKG_ROOT`

  - Windows: vcpkg install libvpx:x64-windows-static libyuv:x64-windows-static opus:x64-windows-static aom:x64-windows-static
  - Linux/macOS: vcpkg install libvpx libyuv opus aom

- გაუშვით `cargo run`

## როგორ ავაწყოთ Linux-ზე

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

### vcpkg-ის ინსტალაცია

```sh
git clone https://github.com/microsoft/vcpkg
cd vcpkg
git checkout 2023.04.15
cd ..
vcpkg/bootstrap-vcpkg.sh
export VCPKG_ROOT=$HOME/vcpkg
vcpkg/vcpkg install libvpx libyuv opus aom
```

### libvpx-ის გასწორება (Fedora-სთვის)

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

### აწყობა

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

## როგორ ავაწყოთ Docker-ით

დაიწყეთ რეპოზიტორიის კლონირებით და Docker-კონტეინერის აწყობით:

```sh
git clone https://github.com/OEM-OSS/iDesk
cd iDesk
docker build -t "idesk-builder" .
```

შემდეგ, ყოველ ჯერზე, როცა აპლიკაციის აწყობა დაგჭირდებათ, გაუშვით ეს ბრძანება:

```sh
docker run --rm -it -v "$PWD:/home/user/idesk" -v idesk-git-cache:/home/user/.cargo/git -v idesk-registry-cache:/home/user/.cargo/registry -e PUID="$(id -u)" -e PGID="$(id -g)" idesk-builder
```

გაითვალისწინეთ, რომ პირველ აწყობას შეიძლება მეტი დრო დასჭირდეს, სანამ დამოკიდებულებები დაქეშდება; შემდგომი აწყობები უფრო სწრაფი იქნება. გარდა ამისა, თუ აწყობის ბრძანებისთვის სხვა არგუმენტების მითითება გჭირდებათ, ამის გაკეთება შეგიძლიათ ბრძანების ბოლოს, `<OPTIONAL-ARGS>` პოზიციაზე. მაგალითად, თუ ოპტიმიზებული რელიზ-ვერსიის აწყობა გსურთ, გაუშვით ზემოთ მოცემული ბრძანება და ბოლოში მიუწერეთ `--release`. მიღებული შესრულებადი ფაილი თქვენს სისტემაში target საქაღალდეში იქნება ხელმისაწვდომი და მისი გაშვება ასე შეიძლება:

```sh
target/debug/idesk
```

ან, თუ რელიზის შესრულებად ფაილს უშვებთ:

```sh
target/release/idesk
```

გთხოვთ, დარწმუნდეთ, რომ ამ ბრძანებებს iDesk-ის რეპოზიტორიის ძირეული საქაღალდიდან უშვებთ, წინააღმდეგ შემთხვევაში აპლიკაციამ შეიძლება ვერ იპოვოს საჭირო რესურსები. ასევე გაითვალისწინეთ, რომ cargo-ს სხვა ქვებრძანებები, როგორიცაა `install` ან `run`, ამ მეთოდით ამჟამად არ არის მხარდაჭერილი, რადგან ისინი პროგრამას დააინსტალირებდნენ ან გაუშვებდნენ კონტეინერის შიგნით და არა ჰოსტზე.
</details>

## ფაილების სტრუქტურა

- **[libs/hbb_common](../libs/hbb_common)** — კონფიგურაცია და ქსელი (TCP/UDP, [rendezvous.proto](../libs/hbb_common/protos/rendezvous.proto))
- **[libs/base](../libs/base)** — protobuf, ფაილური სისტემის ფუნქციები ფაილების გადასაცემად, კლავიატურისა და პლატფორმის კოდი, რომელსაც მხოლოდ ეს აპლიკაცია იყენებს
- **[libs/scrap](../libs/scrap)** — ეკრანის გადაღება და ვიდეოკოდეკები ([codec.rs](../libs/scrap/src/common/codec.rs))
- **[libs/enigo](../libs/enigo)** — კლავიატურის/მაუსის მართვა კონკრეტული პლატფორმისთვის
- **[libs/clipboard](../libs/clipboard)** — ფაილების კოპირებისა და ჩასმის რეალიზაცია Windows-ის, Linux-ისა და macOS-ისთვის.
- **[src/ui](../src/ui)** — ძველი Sciter UI (მოძველებული)
- **[src/server](../src/server)** — აუდიოს/გაცვლის ბუფერის/შეყვანის/ვიდეოს სერვისები და ქსელური კავშირები
- **[src/client.rs](../src/client.rs)** — peer-კავშირის დაწყება
- **[src/rendezvous_mediator.rs](../src/rendezvous_mediator.rs)** — კავშირი [iDesk-Server](../flutter/README.md#server-settings)-თან, ელოდება დისტანციურ პირდაპირ (TCP hole punching) ან რელეით გადაცემულ კავშირს
- **[src/platform](../src/platform)** — პლატფორმაზე დამოკიდებული კოდი
- **[flutter](../flutter)** — Flutter-ის კოდი დესკტოპისა და მობილურისთვის

---

[العربية](README-AR.md) · [Čeština](README-CS.md) · [Dansk](README-DA.md) · [Deutsch](README-DE.md) · [Esperanto](README-EO.md) · [Español](README-ES.md) · [فارسی](README-FA.md) · [Suomi](README-FI.md) · [Français](README-FR.md) · [Ελληνικά](README-GR.md) · [Magyar](README-HU.md) · [Bahasa Indonesia](README-ID.md) · [Italiano](README-IT.md) · [日本語](README-JP.md) · [한국어](README-KR.md) · [മലയാളം](README-ML.md) · [Nederlands](README-NL.md) · [Norsk](README-NO.md) · [Polski](README-PL.md) · [Português (Brasil)](README-PTBR.md) · [Português (Portugal)](README-PTPT.md) · [Română](README-RO.md) · [Русский](README-RU.md) · [Türkçe](README-TR.md) · [Українська](README-UA.md) · [Tiếng Việt](README-VN.md) · [中文](README-ZH.md)
