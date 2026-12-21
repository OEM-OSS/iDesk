<p align="center">
  <a href="../README.md"><img src="../res/logo-header.svg" alt="iDesk"></a>
</p>

# iDesk · Français

Avec iDesk, vous pouvez accéder à un bureau à distance et transférer des fichiers. Connectez-vous uniquement aux appareils pour lesquels vous disposez d’une autorisation.

[Téléchargements](https://github.com/OEM-OSS/iDesk/releases) · [Configuration du serveur](../flutter/README.md#server-settings) · [English](../README.md)

[OEM-OSS/iDesk](https://github.com/OEM-OSS/iDesk) · [RustDesk (upstream)](https://github.com/rustdesk/rustdesk) · [GNU AGPL v3](../LICENCE)

iDesk utilise Flutter. Les versions publiées sont compilées avec GitHub Actions. Les exemples suivants concernent l’ancienne interface Sciter.

[Quick Build](../.github/workflows/quick-win-android.yml) · [Flutter](../.github/workflows/flutter-build.yml)

<details>
<summary>Sciter SDK · Linux · Docker</summary>

## Dépendances

Sciter SDK

[Windows](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.win/x64/sciter.dll) |
[Linux](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.lnx/x64/libsciter-gtk.so) |
[macOS](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.osx/libsciter.dylib)

## Étapes de compilation de base

- Préparez votre environnement de développement Rust et votre environnement de compilation C++

- Installez [vcpkg](https://github.com/microsoft/vcpkg) et définissez correctement la variable d'environnement `VCPKG_ROOT`

  - Windows : vcpkg install libvpx:x64-windows-static libyuv:x64-windows-static opus:x64-windows-static aom:x64-windows-static
  - Linux/macOS : vcpkg install libvpx libyuv opus aom

- Lancez `cargo run`

## Comment compiler sous Linux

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

### Installer vcpkg

```sh
git clone https://github.com/microsoft/vcpkg
cd vcpkg
git checkout 2023.04.15
cd ..
vcpkg/bootstrap-vcpkg.sh
export VCPKG_ROOT=$HOME/vcpkg
vcpkg/vcpkg install libvpx libyuv opus aom
```

### Corriger libvpx (pour Fedora)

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

### Compiler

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

## Comment compiler avec Docker

Commencez par cloner le dépôt et construire le conteneur Docker :

```sh
git clone https://github.com/OEM-OSS/iDesk
cd iDesk
docker build -t "idesk-builder" .
```

Ensuite, chaque fois que vous devez compiler l'application, exécutez la commande suivante :

```sh
docker run --rm -it -v "$PWD:/home/user/idesk" -v idesk-git-cache:/home/user/.cargo/git -v idesk-registry-cache:/home/user/.cargo/registry -e PUID="$(id -u)" -e PGID="$(id -g)" idesk-builder
```

Notez que la première compilation peut être plus longue, le temps de mettre les dépendances en cache ; les compilations suivantes seront plus rapides. Si vous devez passer d'autres arguments à la commande de compilation, ajoutez-les à la fin de la commande, à la position `<OPTIONAL-ARGS>`. Par exemple, pour compiler une version release optimisée, exécutez la commande ci-dessus suivie de `--release`. L'exécutable produit se trouve dans le dossier `target` de votre système et peut être lancé avec :

```sh
target/debug/idesk
```

Ou, s'il s'agit d'un exécutable release :

```sh
target/release/idesk
```

Veillez à exécuter ces commandes depuis la racine du dépôt iDesk, sinon l'application risque de ne pas trouver les ressources nécessaires. Notez également que les autres sous-commandes de cargo, comme `install` ou `run`, ne sont pas prises en charge par cette méthode : elles installeraient ou lanceraient le programme dans le conteneur et non sur l'hôte.
</details>

## Structure du projet

- **[libs/hbb_common](../libs/hbb_common)** — Configuration et réseau (TCP/UDP, [rendezvous.proto](../libs/hbb_common/protos/rendezvous.proto))
- **[libs/base](../libs/base)** — protobuf, fonctions de système de fichiers pour le transfert de fichiers, code clavier et code de plateforme utilisés uniquement par cette application
- **[libs/scrap](../libs/scrap)** — Capture d’écran et codecs vidéo ([codec.rs](../libs/scrap/src/common/codec.rs))
- **[libs/enigo](../libs/enigo)** — contrôle du clavier et de la souris, spécifique à chaque plateforme
- **[libs/clipboard](../libs/clipboard)** — copier-coller de fichiers pour Windows, Linux et macOS
- **[src/ui](../src/ui)** — ancienne interface Sciter (obsolète)
- **[src/server](../src/server)** — services audio, presse-papiers, entrées et vidéo, et connexions réseau
- **[src/client.rs](../src/client.rs)** — établir une connexion avec un pair
- **[src/rendezvous_mediator.rs](../src/rendezvous_mediator.rs)** — communiquer avec [iDesk-Server](../flutter/README.md#server-settings), attendre une connexion distante directe (TCP hole punching) ou relayée
- **[src/platform](../src/platform)** — code spécifique à chaque plateforme
- **[flutter](../flutter)** — code Flutter pour les versions de bureau et mobile

---

[العربية](README-AR.md) · [Čeština](README-CS.md) · [Dansk](README-DA.md) · [Deutsch](README-DE.md) · [Esperanto](README-EO.md) · [Español](README-ES.md) · [فارسی](README-FA.md) · [Suomi](README-FI.md) · [Ελληνικά](README-GR.md) · [Magyar](README-HU.md) · [Bahasa Indonesia](README-ID.md) · [Italiano](README-IT.md) · [日本語](README-JP.md) · [ქართული](README-KA.md) · [한국어](README-KR.md) · [മലയാളം](README-ML.md) · [Nederlands](README-NL.md) · [Norsk](README-NO.md) · [Polski](README-PL.md) · [Português (Brasil)](README-PTBR.md) · [Português (Portugal)](README-PTPT.md) · [Română](README-RO.md) · [Русский](README-RU.md) · [Türkçe](README-TR.md) · [Українська](README-UA.md) · [Tiếng Việt](README-VN.md) · [中文](README-ZH.md)
