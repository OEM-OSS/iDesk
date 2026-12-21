<p align="center">
  <a href="../README.md"><img src="../res/logo-header.svg" alt="iDesk"></a>
</p>

# iDesk · العربية

يتيح لك iDesk الوصول إلى سطح المكتب عن بُعد ونقل الملفات. لا تتصل بأي جهاز إلا بإذن صاحبه.

[الإصدارات](https://github.com/OEM-OSS/iDesk/releases) · [إعدادات الخادم](../flutter/README.md#server-settings) · [English](../README.md)

[OEM-OSS/iDesk](https://github.com/OEM-OSS/iDesk) · [RustDesk (upstream)](https://github.com/rustdesk/rustdesk) · [GNU AGPL v3](../LICENCE)

يستخدم iDesk واجهة Flutter. تُبنى الإصدارات عبر GitHub Actions. الأمثلة التالية مرجع لواجهة Sciter القديمة.

[Quick Build](../.github/workflows/quick-win-android.yml) · [Flutter](../.github/workflows/flutter-build.yml)

<details>
<summary>Sciter SDK · Linux · Docker</summary>

## التبعيات

Sciter SDK

[Windows](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.win/x64/sciter.dll) | [Linux](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.lnx/x64/libsciter-gtk.so) | [macOS](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.osx/libsciter.dylib)

## خطوات البناء الأساسية

- جهّز بيئة تطوير Rust وبيئة بناء &#x200E;C++&#x200E;.
- ثبّت [vcpkg](https://github.com/microsoft/vcpkg)، واضبط متغير البيئة `VCPKG_ROOT` بشكل صحيح.
  - على Windows:
    ```sh
    vcpkg install libvpx:x64-windows-static libyuv:x64-windows-static opus:x64-windows-static aom:x64-windows-static
    ```
  - على Linux وmacOS:
    ```sh
    vcpkg install libvpx libyuv opus aom
    ```
- شغّل الأمر `cargo run`.

## كيفية البناء على Linux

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

### تثبيت vcpkg

```sh
git clone https://github.com/microsoft/vcpkg
cd vcpkg
git checkout 2023.04.15
cd ..
vcpkg/bootstrap-vcpkg.sh
export VCPKG_ROOT=$HOME/vcpkg
vcpkg/vcpkg install libvpx libyuv opus aom
```

### إصلاح libvpx على Fedora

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

### البناء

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
## كيفية البناء باستخدام Docker

ابدأ باستنساخ المستودع وبناء صورة Docker:

```sh
git clone https://github.com/OEM-OSS/iDesk
cd iDesk
docker build -t "idesk-builder" .
```

بعد ذلك، شغّل الأمر التالي كلما احتجت إلى بناء التطبيق:

```sh
docker run --rm -it -v "$PWD:/home/user/idesk" -v idesk-git-cache:/home/user/.cargo/git -v idesk-registry-cache:/home/user/.cargo/registry -e PUID="$(id -u)" -e PGID="$(id -g)" idesk-builder
```

قد يستغرق البناء الأول وقتًا أطول حتى تُخزَّن التبعيات مؤقتًا، بينما تكون عمليات البناء اللاحقة أسرع. ويمكنك تمرير خيارات إضافية لأمر البناء بإضافتها في نهاية الأمر، في الموضع المخصّص لـ `<OPTIONAL-ARGS>`. على سبيل المثال، لبناء إصدار محسّن للأداء، أضف &#x200E;<code>--release</code>&#x200E; إلى نهاية الأمر السابق. سيتوفر الملف التنفيذي الناتج داخل مجلد `target` على جهازك، ويمكن تشغيله بالأمر:

```sh
target/debug/idesk
```

أما إذا بنيت إصدارًا باستخدام &#x200E;<code>--release</code>&#x200E;، فيمكنك تشغيله بالأمر:

```sh
target/release/idesk
```

تأكد من تشغيل هذه الأوامر من المجلد الجذري لمستودع iDesk، وإلا فقد يتعذر على التطبيق العثور على الموارد المطلوبة. كذلك، لا تدعم هذه الطريقة حاليًا أوامر cargo الفرعية الأخرى، مثل `install` أو`run`، لأنها ستثبّت البرنامج أو تشغّله داخل الحاوية بدلًا من الجهاز المضيف.
</details>

<h2 id="هيكل-الملفات" dir="rtl">هيكل الملفات</h2>

<ul dir="rtl">
  <li><strong><a href="../libs/hbb_common"><bdi dir="ltr">libs/hbb_common</bdi></a></strong>: الإعدادات، وطبقة تغليف لبروتوكولَي TCP وUDP، وبعض الدوال المساعدة المشتركة مع الخادم.</li>
  <li><strong><a href="../libs/base"><bdi dir="ltr">libs/base</bdi></a></strong>: ملفات protobuf، ودوال نظام الملفات لنقل الملفات، وشيفرة لوحة المفاتيح والمنصات الخاصة بهذا التطبيق.</li>
  <li><strong><a href="../libs/scrap"><bdi dir="ltr">libs/scrap</bdi></a></strong>: التقاط الشاشة وترميز الفيديو وفك ترميزه.</li>
  <li><strong><a href="../libs/enigo"><bdi dir="ltr">libs/enigo</bdi></a></strong>: التحكم بلوحة المفاتيح والفأرة حسب نظام التشغيل.</li>
  <li><strong><a href="../libs/clipboard"><bdi dir="ltr">libs/clipboard</bdi></a></strong>: تنفيذ نسخ الملفات ولصقها على Windows وLinux وmacOS.</li>
  <li><strong><a href="../src/ui"><bdi dir="ltr">src/ui</bdi></a></strong>: واجهة Sciter القديمة التي لم يعد يُنصح باستخدامها.</li>
  <li><strong><a href="../src/server"><bdi dir="ltr">src/server</bdi></a></strong>: خدمات الصوت والحافظة والإدخال والفيديو، واتصالات الشبكة.</li>
  <li><strong><a href="../src/client.rs"><bdi dir="ltr">src/client.rs</bdi></a></strong>: بدء اتصال بين طرفين.</li>
  <li><strong><a href="../src/rendezvous_mediator.rs"><bdi dir="ltr">src/rendezvous_mediator.rs</bdi></a></strong>: التواصل مع <a href="../flutter/README.md#server-settings"><bdi dir="ltr">iDesk-Server</bdi></a>، وانتظار اتصال مباشر بالطرف البعيد باستخدام تقنية اجتياز NAT عبر TCP ‏(TCP hole punching)، أو اتصال عبر خادم ترحيل.</li>
  <li><strong><a href="../src/platform"><bdi dir="ltr">src/platform</bdi></a></strong>: الشيفرة الخاصة بكل نظام تشغيل.</li>
  <li><strong><a href="../flutter"><bdi dir="ltr">flutter</bdi></a></strong>: شيفرة Flutter لإصدارات سطح المكتب والأجهزة المحمولة.</li>
</ul>

---

[Čeština](README-CS.md) · [Dansk](README-DA.md) · [Deutsch](README-DE.md) · [Esperanto](README-EO.md) · [Español](README-ES.md) · [فارسی](README-FA.md) · [Suomi](README-FI.md) · [Français](README-FR.md) · [Ελληνικά](README-GR.md) · [Magyar](README-HU.md) · [Bahasa Indonesia](README-ID.md) · [Italiano](README-IT.md) · [日本語](README-JP.md) · [ქართული](README-KA.md) · [한국어](README-KR.md) · [മലയാളം](README-ML.md) · [Nederlands](README-NL.md) · [Norsk](README-NO.md) · [Polski](README-PL.md) · [Português (Brasil)](README-PTBR.md) · [Português (Portugal)](README-PTPT.md) · [Română](README-RO.md) · [Русский](README-RU.md) · [Türkçe](README-TR.md) · [Українська](README-UA.md) · [Tiếng Việt](README-VN.md) · [中文](README-ZH.md)
