<p align="center">
  <a href="../README.md"><img src="../res/logo-header.svg" alt="iDesk"></a>
</p>

# iDesk · Italiano

Con iDesk puoi accedere a un desktop remoto e trasferire file. Collegati solo ai dispositivi per cui disponi dell’autorizzazione.

[Versioni](https://github.com/OEM-OSS/iDesk/releases) · [Impostazioni del server](../flutter/README.md#server-settings) · [English](../README.md)

[OEM-OSS/iDesk](https://github.com/OEM-OSS/iDesk) · [RustDesk (upstream)](https://github.com/rustdesk/rustdesk) · [GNU AGPL v3](../LICENCE)

iDesk usa Flutter. Le versioni distribuite vengono compilate con GitHub Actions. Gli esempi seguenti riguardano la precedente interfaccia Sciter.

[Quick Build](../.github/workflows/quick-win-android.yml) · [Flutter](../.github/workflows/flutter-build.yml)

<details>
<summary>Sciter SDK · Linux · Docker</summary>

## Dipendenze

Sciter SDK

[Windows](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.win/x64/sciter.dll) |
[Linux](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.lnx/x64/libsciter-gtk.so) |
[MacOS](https://raw.githubusercontent.com/c-smile/sciter-sdk/master/bin.osx/libsciter.dylib)

## Passaggi per la compilazione

- Prepara l'ambiente per lo sviluppo e compilazione in Rust e C++

- Installa [vcpkg](https://github.com/microsoft/vcpkg), e imposta correttamente la variabile d'ambiente `VCPKG_ROOT`

  - Windows: vcpkg install libvpx:x64-windows-static libyuv:x64-windows-static opus:x64-windows-static aom:x64-windows-static
  - Linux/MacOS: vcpkg install libvpx libyuv opus aom

- Esegui `cargo run`

## Come compilare in Linux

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
sudo yum -y install gcc-c++ git curl wget nasm yasm gcc gtk3-devel clang libxcb-devel libxdo-devel libXfixes-devel pulseaudio-libs-devel cmake alsa-lib-devel
```

### Arch (Manjaro)

```sh
sudo pacman -Syu --needed unzip git cmake gcc curl wget yasm nasm zip make pkg-config clang gtk3 xdotool libxcb libxfixes alsa-lib pipewire
```

### Installa vcpkg

```sh
git clone https://github.com/microsoft/vcpkg
cd vcpkg
git checkout 2023.04.15
cd ..
vcpkg/bootstrap-vcpkg.sh
export VCPKG_ROOT=$HOME/vcpkg
vcpkg/vcpkg install libvpx libyuv opus aom
```

### Correzione libvpx (per Fedora)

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

### Compilazione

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

## Come compilare con Docker

Clona il repository e compila i container docker:

```sh
git clone https://github.com/OEM-OSS/iDesk
cd iDesk
docker build -t "idesk-builder" .
```

Quindi, ogni volta che devi compilare l'applicazione, esegui il seguente comando:

```sh
docker run --rm -it -v "$PWD:/home/user/idesk" -v idesk-git-cache:/home/user/.cargo/git -v idesk-registry-cache:/home/user/.cargo/registry -e PUID="$(id -u)" -e PGID="$(id -g)" idesk-builder
```

Tieni presente che la prima build potrebbe richiedere più tempo prima che le dipendenze vengano memorizzate nella cache, le build successive saranno più veloci. Inoltre, se hai bisogno di specificare argomenti diversi per il comando build, puoi farlo alla fine del comando nella posizione `<OPTIONAL-ARGS>`. Ad esempio, se vuoi creare una versione di rilascio ottimizzata, esegui il comando precedentemente indicato seguito da `--release`. L'eseguibile generato sarà creato nella cartella destinazione del sistema e può essere eseguito con:

```sh
target/debug/idesk
```

Oppure, se stai avviando un eseguibile di rilascio:

```sh
target/release/idesk
```

Assicurati di eseguire questi comandi dalla radice del repository iDesk, altrimenti l'applicazione potrebbe non essere in grado di trovare le risorse richieste. Nota inoltre che altri sottocomandi cargo come `install` o `run` non sono attualmente supportati tramite questo metodo poiché installerebbero o eseguirebbero il programma all'interno del container anziché nell'host.
</details>

## Struttura dei file

- **[libs/hbb_common](../libs/hbb_common)** — Configurazione e rete (TCP/UDP, [rendezvous.proto](../libs/hbb_common/protos/rendezvous.proto))
- **[libs/base](../libs/base)** — Messaggi e trasferimento di file ([message.proto](../libs/base/protos/message.proto), [fs.rs](../libs/base/src/fs.rs))
- **[libs/scrap](../libs/scrap)** — Acquisizione dello schermo e codec video ([codec.rs](../libs/scrap/src/common/codec.rs))
- **[libs/enigo](../libs/enigo)** — controllo tastiera/mouse specifico della piattaforma
- **[libs/clipboard](../libs/clipboard)** — implementazione del copia e incolla dei file per Windows, Linux, macOS.
- **[src/ui](../src/ui)** — Sciter UI obsoleto (deprecato)
- **[src/server](../src/server)** — servizi audio/appunti/input/video e connessioni di rete
- **[src/client.rs](../src/client.rs)** — avvio di una connessione peer
- **[src/rendezvous_mediator.rs](../src/rendezvous_mediator.rs)** — comunica con [iDesk-Server](../flutter/README.md#server-settings), attende la connessione remota diretta (TCP hole punching) oppure indiretta (relayed)
- **[src/platform](../src/platform)** — codice specifico della piattaforma
- **[flutter](../flutter)** — codice Flutter per desktop e mobile

---

[العربية](README-AR.md) · [Čeština](README-CS.md) · [Dansk](README-DA.md) · [Deutsch](README-DE.md) · [Esperanto](README-EO.md) · [Español](README-ES.md) · [فارسی](README-FA.md) · [Suomi](README-FI.md) · [Français](README-FR.md) · [Ελληνικά](README-GR.md) · [Magyar](README-HU.md) · [Bahasa Indonesia](README-ID.md) · [日本語](README-JP.md) · [ქართული](README-KA.md) · [한국어](README-KR.md) · [മലയാളം](README-ML.md) · [Nederlands](README-NL.md) · [Norsk](README-NO.md) · [Polski](README-PL.md) · [Português (Brasil)](README-PTBR.md) · [Português (Portugal)](README-PTPT.md) · [Română](README-RO.md) · [Русский](README-RU.md) · [Türkçe](README-TR.md) · [Українська](README-UA.md) · [Tiếng Việt](README-VN.md) · [中文](README-ZH.md)
