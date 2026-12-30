<h1 align="center">HyperConnect</h1>

<p align="center">Control a Xiaomi phone from Windows, play phone audio on your PC, and share files and clipboard content.</p>

<p align="center"><a href="README.md" lang="zh-CN">简体中文</a> · <strong>English</strong></p>

<p align="center">
  <a href="https://github.com/ALittlePandaMan/HyperConnect/actions/workflows/ci.yml"><img alt="Windows build" src="https://github.com/ALittlePandaMan/HyperConnect/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="LICENSE"><img alt="MIT code license" src="https://img.shields.io/badge/code-MIT-0e7490"></a>
  <img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-2563eb">
</p>

<p align="center"><a href="#build-from-source"><strong>Build from source</strong></a> · <a href="#connect-a-phone">Connect a phone</a> · <a href="docs/DEVELOPMENT.md">Development (中文)</a> · <a href="https://github.com/ALittlePandaMan/HyperConnect/issues">Issues</a></p>

HyperConnect is an independent Windows desktop client for Xiaomi devices, built with Rust and GPUI. The app includes its own MiPlay receiver. It works without Xiaomi PC Manager or a separate receiver process.

**Source only. No official installer has been published.** The main workflows were tested on Windows x64 with a Xiaomi 14. Other phones, tablets and HyperOS versions may expose different features.

## Features

- Mirror your phone, launch recent apps and pin the projection window above other windows.
- Select the PC from MiPlay and adjust the volume on the phone. Closing a projection preserves audio that was already playing through MiPlay.
- Send files by drag and drop and open the destination folder from a receipt notification.
- Enable clipboard sharing between connected devices.
- Browse Xiaomi Cloud albums and recently deleted items, edit formatted notes with images, and locate devices when account permissions allow.

## Build from source

Use Windows 10 or 11 x64, [stable Rust for MSVC](https://rustup.rs/) and [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with the Desktop development with C++ workload and Windows SDK.

```powershell
git clone https://github.com/ALittlePandaMan/HyperConnect.git
cd HyperConnect
cargo build --locked --release -p hc-app
.\target\release\hc-app.exe
```

## Connect a phone

1. Put the devices on the same local network. The PC can use Ethernet while the phone uses Wi-Fi. Client isolation can prevent discovery.
2. Enable interconnectivity on the phone, unlock it, then scan the desktop QR code and confirm sign-in with the same Xiaomi account.
3. Wait for the LAN connection and open the projection window. Supported phones can also start projection from Device Center.
4. For independent audio playback, play media recognized by the phone's system controls and select the Windows computer name in MiPlay. Some apps restrict audio sharing.

Use the tray menu to fully quit. Settings includes startup preferences and a manual check for GitHub releases. Downloads open in the browser after confirmation.

Local data lives under `%LOCALAPPDATA%\HyperConnect-RS`. Cloud actions can change account data. When reporting a problem, include OS versions, model, network type and reproduction steps. Remove sign-in codes, tokens, personal data and sensitive logs.

## License and credits

Original project code is licensed under [MIT](LICENSE). Thanks to [mi-hyperconnect-lite](https://github.com/Aurum807/mi-hyperconnect-lite), [HyperClix](https://github.com/ZeroFormStudio/HyperClix) and [MiAirPlay](https://github.com/Luqijian/miair-play).

HyperConnect is independent of Xiaomi. Xiaomi artwork, device images, trademarks and other third-party assets remain the property of their respective owners and are excluded from the project's MIT grant. See [third-party notices](THIRD_PARTY_NOTICES.md).
