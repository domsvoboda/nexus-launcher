<div align="center">

<img src="assets/icon.png" width="96" alt="Nexus Launcher" />

# Nexus Launcher

Your Microsoft Store PC games, on Linux.

[![Native CI](https://github.com/domsvoboda/nexus-launcher/actions/workflows/native-ci.yml/badge.svg?branch=main)](https://github.com/domsvoboda/nexus-launcher/actions/workflows/native-ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Discord](https://img.shields.io/badge/Discord-Join-5865F2?logo=discord&logoColor=white)](https://discord.gg/uu8ZfxFhm4)

**[Help translate Nexus Launcher on Tolgee](https://app.tolgee.io/projects/36162)**

</div>

Nexus is a native Rust/Slint launcher for supported Microsoft Store PC games. Browse the Store, download games you own or can access through a subscription, and launch them with a managed runtime. Xbox features and cloud saves depend on the title.

> [!NOTE]
> Nexus is an independent project built on [Xodus](https://github.com/xodus-gaming/xodus). It is not an official Xodus, Microsoft, or Xbox product. Report Nexus issues in the [Nexus Launcher repository](https://github.com/domsvoboda/nexus-launcher/issues).

![Nexus Launcher demo: Xbox profile and recently played games, Age of Empires II with Play, last played date and achievements, the Store, and the Downloads tab with Avowed in progress](docs/screenshots/demo.gif)

## Install

Use an x86-64 Linux desktop with glibc 2.36 or newer and a web browser for Microsoft sign-in.

Open a terminal and run:

```sh
curl -fsSL https://raw.githubusercontent.com/domsvoboda/nexus-launcher/main/scripts/install.sh -o install.sh && chmod +x install.sh && ./install.sh
```

Choose **Install**, **Upgrade**, or **Uninstall** from the menu. Run as your regular user and quit Nexus before upgrading or uninstalling. The script manages the AppImage in `~/.local/opt/nexus-launcher/` or, for a new installation when that path is shared, in `~/.nexus-appimage/nexus-launcher/`. It leaves existing desktop entries alone. Uninstall keeps your games, saves, runtimes and settings.

For updates from a launcher that supports AppImage updates, open **Settings → Check for updates**, choose **Update all**, then restart Nexus when prompted. On an older launcher, or if the AppImage is not in a writable location, use the installer or replace the AppImage manually.

### Manual download

From the latest stable native release on [Releases](https://github.com/domsvoboda/nexus-launcher/releases), download `Nexus-x86_64.AppImage` and `Nexus-x86_64.AppImage.sha512sum`. In the download folder, run:

```sh
sha512sum -c Nexus-x86_64.AppImage.sha512sum &&
  chmod +x Nexus-x86_64.AppImage &&
  ./Nexus-x86_64.AppImage
```

If the verified AppImage cannot mount via FUSE, run it with `--appimage-extract-and-run`.

On first start, choose a games folder and sign in with Microsoft using a browser offered by Nexus. The launcher downloads and verifies **Nexus Backend** when needed. In **Settings**, install **Standard Runtime** before playing. An eligible PC title and a valid purchase or subscription are required.

Nexus uses your standard user data location, even when your own `.local` and `.local/share` directories are group-writable. Existing profiles are not moved.

### Moving from the Electron release

Download the native AppImage separately. It is not an in-app upgrade from Electron. Keep your old AppImage, games, prefixes and saves intact during the transition. To remove a manually downloaded copy, quit Nexus and remove just that AppImage, not your data folders.

## Use Nexus

- **My Library** shows games associated with your account and games already installed. Use **Store** or search to find a supported PC title. Game details can show Xbox achievements and activity when available.
- Choose **Install** on an eligible game and follow **Install Queue**. Supported downloads can be paused and resumed, including after restarting Nexus. **Manage content** is available for supported licensed add-ons.
- **Settings** manages the backend and installed runtimes. **CachyOS Runtime** is optional and can be selected per game. Updating a runtime within the same family keeps its existing prefix and saves.
- **Add to Steam** can create a non-Steam shortcut for an installed game. Follow the launcher prompt if it needs Steam to close before writing the shortcut.

### In-game overlay and offline play

Enable **Settings → Nexus Overlay** and set a shortcut to open the native overlay while playing. Shortcut registration and fullscreen behavior depend on your desktop and display session.
Party voice also needs system GStreamer plugins for WebRTC, ICE (libnice), Opus and PulseAudio-compatible audio.

For eligible titles, **Settings → Offline permissions** shows whether offline play can be enabled. Designate the PC while online and follow the launcher prompts. Offline play depends on a valid Microsoft-issued license and compatible runtime; online-only games still need their servers.

### Compatibility and support

An available download is not proof that a game will run. See the [game compatibility reports](https://github.com/domsvoboda/nexus-launcher/wiki/Compatibility) for individual titles and tested setups. Reports are not blanket compatibility guarantees for this release.

DayZ (Microsoft Store 1.30.89.0) ran online with BattlEye for a few minutes on a local Standard candidate only. The published runtime and clean shutdown remain unverified.

If Nexus reports a Microsoft Store device limit, review devices for the same account on [Microsoft’s device management page](https://account.microsoft.com/devices/content). Unlink only a device you no longer use. For other problems, use the [documentation](https://github.com/domsvoboda/nexus-launcher/wiki) or [report an issue](https://github.com/domsvoboda/nexus-launcher/issues). Review any diagnostic information before sharing it.

## Known issues

### Nexus Backend fails to install on Fedora 45

If Nexus Backend cannot be installed or verified on Fedora 45, install the OpenSSL 3 compatibility package:

```sh
sudo dnf install openssl3-libs
```

Quit and reopen Nexus Launcher to retry the backend installation.

### Proton fails to initialize a game prefix on Fedora 45, Arch Linux, or Linux Mint 22.3

If the launch log says `/lib/ld-linux.so.2: could not open`, install the 32-bit glibc package:

- **Fedora 45:** `sudo dnf install glibc.i686`
- **Arch Linux:** `sudo pacman -S lib32-glibc` (requires the `multilib` repository)
- **Linux Mint 22.3:** `sudo apt update && sudo apt install libc6:i386`

Then select **Play** again. You do not need to delete the prefix or reinstall the game.

### Store license could not be verified

If a game you own or can play through a subscription shows a license error while downloading or when you select **Play**, open **Settings → Advanced → Store region**. **Neutral** uses your Linux locale, which may not match your Microsoft Store region. Enter the two-letter code for the region where you bought the PC edition or use your subscription, then save and retry. Examples: `DE` (Germany), `GB` (United Kingdom), `US` (United States).

## How it works

| Component | Role |
| --- | --- |
| Nexus Launcher | Native desktop interface for the Store, library, downloads and launching games. |
| [Nexus Backend](https://github.com/domsvoboda/nexus-backend) | Xodus-based backend for Microsoft account sign-in, license checks and package downloads. |
| [Standard Runtime](https://github.com/domsvoboda/nexus-runtime) and [CachyOS Runtime](https://github.com/domsvoboda/nexus-runtime-cachyos) | Managed runtime families combining Proton-derived components, [Nexus Wine](https://github.com/domsvoboda/nexus-wine) and [Nexus XGameRuntime](https://github.com/domsvoboda/nexus-xgameruntime). Install a runtime family, not the individual forks. |

## Build from source

Install rootless [Podman](https://podman.io/docs/installation) on x86-64 Linux. From a clean source checkout or an extracted source ZIP, run `bash build-appimage.sh`. The script uses a pinned Debian 12 builder and does not publish its output.

## License

The launcher is MIT-licensed. See [LICENSE](LICENSE) and the [Lucide notices](assets/icons/LICENSE-lucide.txt). Nexus Backend retains the upstream GPLv3 license and ships corresponding source. Runtime components, including [FFmpeg](https://ffmpeg.org/), retain their upstream license and source notices.
