<div align="center">

<img src="assets/icons/io.github.hbtungg.OplusUltra.svg" alt="Oplus Ultra Logo" width="112" height="112" />

# Oplus Ultra

**Native Linux Wayland ecosystem integration for OPPO & OnePlus (ColorOS / OxygenOS)**  
*Written in Rust · GTK4 + Libadwaita Liquid Glass UI · WebRTC + VA-API + PipeWire*

[![Release](https://img.shields.io/github/v/release/hbtungg/oplus-ultra?style=flat-square&color=10b981&label=Release)](https://github.com/hbtungg/oplus-ultra/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/hbtungg/oplus-ultra/ci.yml?style=flat-square&label=CI)](https://github.com/hbtungg/oplus-ultra/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-3b82f6?style=flat-square)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Linux%20Wayland-8b5cf6?style=flat-square&logo=linux&logoColor=white)](#installation)
[![Rust](https://img.shields.io/badge/Rust-2024-f97316?style=flat-square&logo=rust&logoColor=white)](Cargo.toml)

[Features](#-features) • [Performance](#-built-for-speed--efficiency) • [Installation](#-installation) • [Hyprland Setup](#-hyprland-liquid-glass-rules) • [CLI (`--ctl`)](#-cli-control---ctl) • [Architecture](#-architecture) • [Security](#-security--clean-room-guarantee)

<br/>

<img src="assets/screenshots/dashboard.png" alt="Oplus Ultra GTK4 Liquid Glass Dashboard on Hyprland Wayland" width="840" />

</div>

---

**Oplus Ultra** brings seamless PC–Phone continuity for OPPO and OnePlus devices natively to Linux Wayland desktops (Arch/CachyOS, Hyprland, GNOME, KDE) — no Wine, no Electron bloat, no cloud relay. Everything runs locally over your LAN or USB at native speed.

---

## ⚡ Built for Speed & Efficiency

No bundled Chromium, no Node.js runtime, no background memory hogs. Every layer — from wire-level cryptography (`UKEY2`, `AES-GCM`, `mTLS`) to WebRTC (`str0m`), hardware video decode (`VA-API`), and `GTK4` UI — is compiled straight to native machine code.

| Metric | Oplus Ultra (Rust + GTK4) | Typical Electron Companion |
| :--- | :---: | :---: |
| **Background Daemon RAM** | **`~16 MB` RSS** (`< 0.5%` CPU) | `150 – 350+ MB` RAM |
| **Daemon Binary Size** | **`7.7 MB`** (LTO + stripped) | `120 – 250+ MB` bundle |
| **GUI Binary Size** | **`13 MB`** (GTK4 + WebRTC + VA-API + PipeWire) | `150 – 300+ MB` bundle |
| **Daemon Cold Start (IPC Ready)** | **`< 50 ms`** | `1.5 – 4 s` |
| **Full Auto-Connect (SDP → Panta + OShare)** | **`~3 s`** after boot/restart | Manual reconnect / `10+ s` |
| **Screen Cast Pipeline** | **Hardware VA-API (H.264/H.265)** + **PipeWire Opus** | Software / WebView decode |
| **Core Protocol Test Suite** | **30 wire/fixture tests in `10 ms`** (`326` total) | — |

> *Measured live on Arch/CachyOS + Hyprland Wayland with `oplus-ultra v1.0.1` actively maintaining LAN SDP, BLE discovery, USB ADB monitor, Panta/DBR sync, OShare mTLS, and Waybar DBusMenu tray.*

---

## ✨ Features

| Category | What You Get |
| :--- | :--- |
| **🖥️ Hardware-Accelerated Screen Cast** | Low-latency WebRTC (`str0m`) mirroring with **H.264 / H.265 VA-API** hardware decoding, **PipeWire Opus** audio streaming, automatic aspect-ratio snapping, and full mouse/keyboard/IME input forwarding (UIBC). |
| **📁 2-Way OShare & Photo Gallery** | Browse phone photos, albums, and storage in a responsive square-tile gallery with off-thread WebP thumbnails. Drag-and-drop PC → Phone sending and instant Phone → PC receiving over mTLS HTTPS/WSS. |
| **📋 DataBus Live Sync** | Bidirectional Wayland clipboard sync (`wl-clipboard-rs`), native desktop notifications with **Smart OTP** extraction, incoming call status, and app relay events. |
| **⚡ Smart Auto-Connect** | Automatically reconnects paired devices on login/reboot by combining preloaded KSC credentials, `last_ip` fast-dial, and SDP discovery (handles DHCP IP changes seamlessly). Respects manual Disconnect. |
| **🫧 Liquid Glass GTK4 UI & System Tray** | Adaptive GTK4 + Libadwaita interface with dark glassmorphism, plus a native **StatusNotifierItem + DBusMenu** tray icon for Waybar / KDE / GNOME (left-click focuses single-instance window; right-click opens quick actions). |
| **🔄 Built-in Self-Updater** | Checks GitHub Releases via SemVer 2.0, verifies mandatory `SHA256SUMS` before extraction, runs pre-flight compatibility checks, and performs atomic binary replacement with `.bak` rollback. |

---

## 🚀 Installation

### Option 1: Install from Source (Recommended)

#### 1. Install system dependencies

<details open>
<summary><b>Arch Linux / CachyOS</b></summary>

```bash
sudo pacman -S --needed base-devel pkgconf rust gtk4 libadwaita ffmpeg pipewire libopus bluez-utils wl-clipboard curl tar
```
</details>

<details>
<summary><b>Debian / Ubuntu</b></summary>

```bash
sudo apt update && sudo apt install -y \
  build-essential pkg-config libgtk-4-dev libadwaita-1-dev \
  libavcodec-dev libavutil-dev libswscale-dev libpipewire-0.3-dev \
  libopus-dev libdbus-1-dev wl-clipboard curl tar
```
</details>

<details>
<summary><b>Fedora</b></summary>

```bash
sudo dnf install -y \
  gcc pkgconf-pkg-config gtk4-devel libadwaita-devel \
  ffmpeg-free-devel pipewire-devel opus-devel dbus-devel \
  wl-clipboard curl tar
```
</details>

#### 2. Clone & run the installer

```bash
git clone https://github.com/hbtungg/oplus-ultra.git
cd oplus-ultra
./scripts/install.sh
```

What `./scripts/install.sh` sets up automatically:
- Builds optimized release binaries (`oplus-ultra-daemon` & `oplus-ultra-gui`) and installs them atomically into `~/.local/bin/`.
- Installs the `.desktop` entry and SVG app icon (`io.github.hbtungg.OplusUltra`).
- Installs, enables, and starts the `systemd --user` service (`oplus-ultra.service`) with Wayland, PipeWire, and D-Bus environment variables imported.
- **Never touches** existing pairing data in `~/.config/oplus-ultra/`.

### Option 2: Prebuilt Linux `x86_64` Release

Download the latest `oplus-ultra-*-linux-x86_64.tar.gz` and `SHA256SUMS` from [**GitHub Releases**](https://github.com/hbtungg/oplus-ultra/releases/latest), verify the checksum, and copy the binaries into `~/.local/bin/`:

```bash
sha256sum -c SHA256SUMS --ignore-missing
tar -xzf oplus-ultra-*-linux-x86_64.tar.gz
cd oplus-ultra-*-linux-x86_64
install -Dm755 oplus-ultra-daemon ~/.local/bin/oplus-ultra-daemon
install -Dm755 oplus-ultra-gui ~/.local/bin/oplus-ultra-gui
install -Dm644 io.github.hbtungg.OplusUltra.svg ~/.local/share/icons/hicolor/scalable/apps/io.github.hbtungg.OplusUltra.svg
install -Dm644 io.github.hbtungg.OplusUltra.desktop ~/.local/share/applications/io.github.hbtungg.OplusUltra.desktop
install -Dm644 oplus-ultra.service ~/.config/systemd/user/oplus-ultra.service
systemctl --user daemon-reload && systemctl --user enable --now oplus-ultra.service
```

---

## 🪟 Hyprland Liquid Glass Rules

For an optional translucent floating window effect on Hyprland, include [`packaging/hyprland/oplus-ultra.conf`](packaging/hyprland/oplus-ultra.conf) in your `~/.config/hypr/hyprland.conf`:

```ini
windowrulev2 = float, class:^(io\.github\.hbtungg\.OplusUltra)$
windowrulev2 = size 640 720, class:^(io\.github\.hbtungg\.OplusUltra)$
windowrulev2 = center, class:^(io\.github\.hbtungg\.OplusUltra)$
windowrulev2 = opacity 0.96 0.90, class:^(io\.github\.hbtungg\.OplusUltra)$
```

---

## ⌨️ CLI Control (`--ctl`)

You can control the running background daemon directly from your terminal or scripts:

```bash
# Inspect daemon health, connected devices & settings
oplus-ultra-daemon --ctl status
oplus-ultra-daemon --ctl devices
oplus-ultra-daemon --ctl settings

# Toggle auto-connect on startup
oplus-ultra-daemon --ctl auto_connect on
oplus-ultra-daemon --ctl auto_connect off

# Manual connect / disconnect (manual disconnect pauses auto-connect for this session)
oplus-ultra-daemon --ctl connect <phone-ip> [pdid]
oplus-ultra-daemon --ctl disconnect

# Check & apply updates from GitHub Releases
oplus-ultra-daemon --ctl check_update
oplus-ultra-daemon --ctl apply_update
oplus-ultra-daemon --ctl update_status
```

---

## 🏗️ Architecture

```mermaid
flowchart LR
    Phone["OPPO / OnePlus Phone<br/>(ColorOS / OxygenOS)"] <-->|"LAN SDP / SCP / UKEY2<br/>Panta / DBR / OShare mTLS / WebRTC"| Daemon["oplus-ultra-daemon<br/>(systemd --user)"]
    Daemon <-->|"Owner-only UDS IPC<br/>($XDG_RUNTIME_DIR)"| GUI["oplus-ultra-gui<br/>(GTK4 + Libadwaita)"]
    Daemon <-->|"D-Bus SNI + DBusMenu"| Tray["Waybar / Desktop Tray"]
    Core["oplus-core-proto<br/>(Zero-I/O Codecs & Specs)"] -.-> Daemon
    Core -.-> GUI
```

| Crate | Purpose |
| :--- | :--- |
| [`crates/core-proto`](crates/core-proto) | Pure, zero-I/O protocol framing, state machines, UKEY2/SCP/Panta/DBR/OShare/Cast codecs & fixture tests |
| [`crates/daemon`](crates/daemon) | `oplus-ultra-daemon` — background service, SDP/BLE/USB discovery, auto-connect, UDS IPC, `--ctl` CLI, SNI tray, self-updater |
| [`crates/gui`](crates/gui) | `oplus-ultra-gui` — GTK4 + Libadwaita Liquid Glass desktop client with WebRTC, VA-API, and PipeWire Opus |

---

## 🔒 Security & Clean-Room Guarantee

- **100% Local & Private:** All pairing, clipboard sync, file transfers, and screen casting stay strictly on your local LAN or USB tunnel. No third-party servers or telemetry.
- **Strict File Permissions:** Pairing keys and settings in `$XDG_CONFIG_HOME/oplus-ultra/` are stored with owner-only `0600` permissions; IPC sockets live in an owner-only `0700` runtime directory with `SO_PEERCRED` verification.
- **Verified Self-Updates:** Every release download is checked against `SHA256SUMS` before extraction and validated before atomic replacement.
- **Clean-Room Open Source:** Independent Rust implementation based on clean-room protocol documentation in [`docs/protocol/`](docs/protocol/). Contains no proprietary APKs, binaries, or firmware.

---

## 🗑️ Uninstall

```bash
./scripts/uninstall.sh
```

Your pairing credentials in `~/.config/oplus-ultra/` are preserved by default so reinstalling doesn't require re-pairing. Pass `--purge-config` to remove configuration files as well.

---

## 📄 License

Distributed under the [**MIT License**](LICENSE). Crafted by **hb.tungg**.
