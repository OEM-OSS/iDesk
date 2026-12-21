<p align="center">
  <a href="../README.md"><img src="../res/logo-header.svg" alt="iDesk"></a>
</p>

# iDesk · فارسی

با iDesk می‌توانید از راه دور به دسکتاپ دسترسی داشته باشید و فایل منتقل کنید. فقط به دستگاه‌هایی متصل شوید که اجازهٔ دسترسی به آن‌ها را دارید.

[نسخه‌ها](https://github.com/OEM-OSS/iDesk/releases) · [تنظیمات سرور](../flutter/README.md#server-settings) · [English](../README.md)

[OEM-OSS/iDesk](https://github.com/OEM-OSS/iDesk) · [RustDesk (upstream)](https://github.com/rustdesk/rustdesk) · [GNU AGPL v3](../LICENCE)

رابط کاربری iDesk از Flutter استفاده می‌کند. نسخه‌های انتشار با GitHub Actions ساخته می‌شوند. نمونه‌های زیر مربوط به رابط قدیمی Sciter هستند.

[Quick Build](../.github/workflows/quick-win-android.yml) · [Flutter](../.github/workflows/flutter-build.yml)

<details>
<summary>Sciter SDK · Linux · Docker</summary>

## وابستگی ها

Sciter SDK

- [ویندوز](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.win/x64/sciter.dll)
- [لینوکس](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.lnx/x64/libsciter-gtk.so)
- [مک](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.osx/libsciter.dylib)

نسخه های همراه از Flutter استفاده می کنند. نسخه‌ی رومیزی را هم از Sciter به Flutter منتقل خواهیم کرد.

## نیازمندی‌های ساخت

- محیط توسعه نرم افزار Rust و محیط ساخت ++C خود را آماده کنید

- نرم افزار [vcpkg](https://github.com/microsoft/vcpkg) را نصب کنید و متغیر `VCPKG_ROOT` را به درستی تنظیم کنید.
- بسته‌های vcpkg مورد نیاز را نصب کنید:
  - ویندوز: `vcpkg install libvpx:x64-windows-static libyuv:x64-windows-static opus:x64-windows-static aom:x64-windows-static`
  - مک و لینوکس: `vcpkg install libvpx libyuv opus aom`
- این دستور را اجرا کنید: `cargo run`

## نحوه ساخت بر روی لینوکس

### ساخت بر روی (Ubuntu 18 (Debian 10

```sh
sudo apt install -y g++ gcc git curl wget nasm yasm libgtk-3-dev clang libxcb-randr0-dev libxdo-dev libxfixes-dev libxcb-shape0-dev libxcb-xfixes0-dev libasound2-dev libpulse-dev cmake
```

### ساخت بر روی (Fedora 28 (CentOS 8

```sh
sudo yum -y install gcc-c++ git curl wget nasm yasm gcc gtk3-devel clang libxcb-devel libxdo-devel libXfixes-devel pulseaudio-libs-devel cmake alsa-lib-devel
```

### ساخت بر روی (Arch (Manjaro

```sh
sudo pacman -Syu --needed unzip git cmake gcc curl wget yasm nasm zip make pkg-config clang gtk3 xdotool libxcb libxfixes alsa-lib pipewire
```

### نرم افزار vcpkg را نصب کنید

```sh
git clone https://github.com/microsoft/vcpkg
cd vcpkg
git checkout 2023.04.15
cd ..
vcpkg/bootstrap-vcpkg.sh
export VCPKG_ROOT=$HOME/vcpkg
vcpkg/vcpkg install libvpx libyuv opus aom
```

### رفع ایراد libvpx (برای فدورا)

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

### ساخت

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

## نحوه ساخت با داکر

این مخزن Git را دریافت کنید و کانتینر را به روش زیر بسازید

```sh
git clone https://github.com/OEM-OSS/iDesk
cd iDesk
docker build -t "idesk-builder" .
```

سپس، هر بار که نیاز به ساخت نرم‌افزار داشتید، دستور زیر را اجرا کنید:

```sh
docker run --rm -it -v "$PWD:/home/user/idesk" -v idesk-git-cache:/home/user/.cargo/git -v idesk-registry-cache:/home/user/.cargo/registry -e PUID="$(id -u)" -e PGID="$(id -g)" idesk-builder
```

توجه داشته باشید که نخستین ساخت ممکن است به دلیل محلی نبودن وابستگی‌ها بیشتر طول بکشد. اما دفعات بعدی سریعتر خواهند بود. علاوه بر این، اگر نیاز به تعیین آرگومان های مختلف برای دستور ساخت دارید، می توانید این کار را در انتهای دستور ساخت و از طریق `<OPTIONAL-ARGS>` انجام دهید. به عنوان مثال، اگر می خواهید یک نسخه نهایی بهینه سازی شده ایجاد کنید، دستور بالا را تایپ کنید و در انتها  `release--` را اضافه کنید. فایل اجرایی به دست آمده در پوشه مقصد در سیستم شما در دسترس خواهد بود و می تواند با دستور:

```sh
target/debug/idesk
```

یا برای نسخه بهینه سازی شده دستور زیر را اجرا کنید:

```sh
target/release/idesk
```

لطفاً اطمینان حاصل کنید که این دستورات را از پوشه مخزن iDesk اجرا می کنید، در غیر این صورت ممکن است برنامه نتواند منابع مورد نیاز را پیدا کند. همچنین توجه داشته باشید که سایر دستورات فرعی Cargo مانند `install` یا `run` در حال حاضر از طریق این روش پشتیبانی نمی شوند زیرا برنامه به جای سیستم عامل میزبان, در داخل کانتینر نصب و اجرا میشود.
</details>

## ساختار پوشه ها

- **[libs/hbb_common](../libs/hbb_common)** — پیکربندی و شبکه (TCP/UDP, [rendezvous.proto](../libs/hbb_common/protos/rendezvous.proto))
- **[libs/base](../libs/base)** — پیام‌ها و انتقال فایل ([message.proto](../libs/base/protos/message.proto), [fs.rs](../libs/base/src/fs.rs))
- **[libs/scrap](../libs/scrap)** — ضبط صفحه و کدک‌های ویدئویی ([codec.rs](../libs/scrap/src/common/codec.rs))
- **[libs/enigo](../libs/enigo)** — platform specific keyboard/mouse control
- **[src/ui](../src/ui)** — GUI
- **[src/server](../src/server)** — audio/clipboard/input/video services, and network connections
- **[src/client.rs](../src/client.rs)** — start a peer connection
- **[src/rendezvous_mediator.rs](../src/rendezvous_mediator.rs)** — Communicate with [iDesk-Server](../flutter/README.md#server-settings), wait for remote direct (TCP hole punching) or relayed connection
- **[src/platform](../src/platform)** — platform specific code
- **[flutter](../flutter)** — Flutter code for mobile

---

[العربية](README-AR.md) · [Čeština](README-CS.md) · [Dansk](README-DA.md) · [Deutsch](README-DE.md) · [Esperanto](README-EO.md) · [Español](README-ES.md) · [Suomi](README-FI.md) · [Français](README-FR.md) · [Ελληνικά](README-GR.md) · [Magyar](README-HU.md) · [Bahasa Indonesia](README-ID.md) · [Italiano](README-IT.md) · [日本語](README-JP.md) · [ქართული](README-KA.md) · [한국어](README-KR.md) · [മലയാളം](README-ML.md) · [Nederlands](README-NL.md) · [Norsk](README-NO.md) · [Polski](README-PL.md) · [Português (Brasil)](README-PTBR.md) · [Português (Portugal)](README-PTPT.md) · [Română](README-RO.md) · [Русский](README-RU.md) · [Türkçe](README-TR.md) · [Українська](README-UA.md) · [Tiếng Việt](README-VN.md) · [中文](README-ZH.md)
