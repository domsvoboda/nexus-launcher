<div align="center">

<img src="assets/icon.png" width="96" alt="Nexus Launcher" />

# Nexus Launcher

Your Microsoft Store PC games, on Linux.

[![Native CI](https://github.com/domsvoboda/nexus-launcher/actions/workflows/native-ci.yml/badge.svg?branch=main)](https://github.com/domsvoboda/nexus-launcher/actions/workflows/native-ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Discord](https://img.shields.io/badge/Discord-Join-5865F2?logo=discord&logoColor=white)](https://discord.gg/uu8ZfxFhm4)

[![Help translate Nexus](https://img.shields.io/badge/Help_translate_Nexus-Weblate-126B52?style=for-the-badge)](https://hosted.weblate.org/projects/nexus-launcher/launcher/)

</div>

Nexus is a native launcher written in Rust for supported Microsoft Store PC games. Browse the Store, download games you own or can access through a subscription, and launch them with a managed runtime. Xbox features and cloud saves depend on the title.

![Nexus Launcher 0.6.5 demo: Home, Age of Empires II achievements, the Store and an example Avowed download](docs/screenshots/demo.gif)

## Get started

You need x86-64 Linux, glibc 2.36 or newer and a browser for Microsoft sign-in. Run this as your regular user:

```sh
curl -fsSL https://raw.githubusercontent.com/domsvoboda/nexus-launcher/main/scripts/install.sh -o install.sh && chmod +x install.sh && ./install.sh
```

1. Choose **Install**, open Nexus and pick a games folder.
2. Sign in with Microsoft and install **Standard Runtime** in **Settings → Runtime**.
3. Pick a game in **My Library**, select **Install**, then **Play**.

For updates, open **Settings → Launcher → Check for updates** and select **Update all**. You can also quit Nexus and rerun the installer to upgrade or uninstall. Your games and saves stay in place.

<details>
<summary>Download and verify the AppImage manually</summary>

Download `Nexus-x86_64.AppImage` and `Nexus-x86_64.AppImage.sha512sum` from the latest stable [release](https://github.com/domsvoboda/nexus-launcher/releases). In the download folder, run:

```sh
sha512sum -c Nexus-x86_64.AppImage.sha512sum &&
  chmod +x Nexus-x86_64.AppImage &&
  ./Nexus-x86_64.AppImage
```

If FUSE cannot mount the verified AppImage, run `./Nexus-x86_64.AppImage --appimage-extract-and-run`.

</details>

## Manage your games

- **Add-ons:** In **My Library**, open the game's menu and choose **Manage content**.
- **Downloads:** Pause or resume a download in **Install Queue**.
- **Cloud saves:** Sync your progress across devices in supported games. You can turn off Xbox cloud saves for individual games in **Game settings**.
- **Steam shortcuts:** Choose **Add to Steam** from an installed game's menu.

### Play offline

Only one PC per account can play offline. In **Settings → Offline play**, turn on **Use this device to play games offline**. Then launch each supported game once while you're still online.

## Social

- **People & chats:** Send messages to Xbox friends.
- **Party:** Start a voice party or accept an invitation to join one.
- **Invite to game:** Ask an online friend to join your session in a supported multiplayer game.

## Nexus Overlay

Reply to messages, adjust party audio and accept invites without leaving your game. Before you play, check that **Nexus Overlay** is on under **Settings → Controllers & Overlay**.

- **Keyboard:** Press **Super + G** or the shortcut assigned by your desktop.
- **Controller or handheld:** Hold **View** (two overlapping squares) and **Menu** (three lines) together for half a second, then release both. These buttons may be labeled **Back** and **Start**.

## How it works

Nexus Launcher installs and verifies [Nexus Backend](https://github.com/domsvoboda/nexus-backend), which handles Microsoft sign-in, license checks and game downloads.

Choose [Standard Runtime](https://github.com/domsvoboda/nexus-runtime) (default) or [CachyOS Runtime](https://github.com/domsvoboda/nexus-runtime-cachyos) per game. Both use [Nexus Wine](https://github.com/domsvoboda/nexus-wine) and [Nexus XGameRuntime](https://github.com/domsvoboda/nexus-xgameruntime) to run games inside **Steam Linux Runtime 4**, which Nexus downloads from Valve when needed.

## Help

[Documentation](https://github.com/domsvoboda/nexus-launcher/wiki) · [Discord](https://discord.gg/uu8ZfxFhm4) · [Report an issue](https://github.com/domsvoboda/nexus-launcher/issues)

Help translate Nexus on [Weblate](https://hosted.weblate.org/projects/nexus-launcher/launcher/).

<details>
<summary>Troubleshooting: party audio, licenses and missing libraries</summary>

- **Party voice:** Install the GStreamer plugins for WebRTC, ICE (libnice), Opus and PulseAudio-compatible audio.
- **License error:** In **Settings → Advanced → Store region**, enter the two-letter region for your purchase or subscription, then retry.
- **Device limit:** Review your [Microsoft devices](https://account.microsoft.com/devices/content). Unlink only a device you no longer use.
- **Backend installation fails on Fedora 45:** Run `sudo dnf install openssl3-libs` and restart Nexus.
- **`/lib/ld-linux.so.2: could not open`:** Install 32-bit glibc, then select **Play** again. No reinstall is needed.
  - Fedora 45: `sudo dnf install glibc.i686`
  - Arch Linux with `multilib`: `sudo pacman -S lib32-glibc`
  - Linux Mint 22.3: `sudo apt update && sudo apt install libc6:i386`

</details>

<details>
<summary>Build from source</summary>

Install rootless [Podman](https://podman.io/docs/installation) on x86-64 Linux and run `bash build-appimage.sh` from the source directory.

</details>

## License

Nexus is an independent project built on [Xodus](https://github.com/xodus-gaming/xodus), not an official Xodus, Microsoft or Xbox product.

The launcher uses the [MIT license](LICENSE). See the [Lucide notices](assets/icons/LICENSE-lucide.txt). Nexus Backend retains the upstream GPLv3 license and ships corresponding source. Runtime components, including [FFmpeg](https://ffmpeg.org/), retain their upstream license and source notices.
