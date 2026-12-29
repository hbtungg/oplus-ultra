# Oplus Ultra

Native Linux Wayland integration for OPPO / OnePlus ColorOS & OxygenOS devices — written in Rust with a native GTK4 + Libadwaita Liquid Glass GUI.

> **Clean-Room Notice:** `oplus-ultra` is an independent, clean-room open-source implementation of the local LAN/USB/BLE companion protocol. It contains no proprietary binaries, APKs, dylibs, or firmware from OPPO/OnePlus.

## Features

- **Automatic Reconnect on Startup:** Preloads paired KSC credentials from `$XDG_CONFIG_HOME/oplus-ultra/identity.json`, combines `last_ip` fast-dial with SDP discovery matching exact PDID (handles DHCP IP changes), uses exponential backoff (`5s → 10s → 20s → 30s → 60s`), and respects manual Disconnect.
- **Screen Cast (WebRTC + VA-API + PipeWire):** Low-latency H.264/H.265 hardware-accelerated screen mirroring with PipeWire Opus audio playback and full mouse/keyboard/IME input forwarding (UIBC).
- **OShare 2-Way File Transfer & Gallery Browser:** Browse phone photos, albums, and storage with off-thread WebP thumbnail decoding, drag-and-drop PC → phone sending, and phone → PC receiving over mTLS HTTPS/WSS.
- **DataBus Live Sync:** Two-way Wayland clipboard sync, desktop notifications with Smart OTP extraction, and call/app relay events.
- **Built-in Self-Updater:** Checks GitHub Releases via SemVer 2.0, verifies `SHA256SUMS` integrity before extraction, performs atomic binary replacement with `.bak` rollback for `~/.local/bin` installs, and never touches user config files.

## Workspace Layout

| Crate | Binary / Role |
| :--- | :--- |
| `crates/core-proto` | Zero-I/O protocol framing, UKEY2/SCP/Panta/DBR/OShare/Cast codecs & fixtures |
| `crates/daemon` | `oplus-ultra-daemon` — background service, discovery, auto-connect, IPC, `--ctl` CLI, self-updater |
| `crates/gui` | `oplus-ultra-gui` — GTK4 + Libadwaita Liquid Glass desktop client |

## System Dependencies

### Arch Linux / CachyOS
```bash
sudo pacman -S --needed base-devel pkgconf rust gtk4 libadwaita ffmpeg pipewire libopus bluez-utils wl-clipboard curl tar
```

### Debian / Ubuntu
```bash
sudo apt install -y build-essential pkg-config libgtk-4-dev libadwaita-1-dev \
  libavcodec-dev libavutil-dev libswscale-dev libpipewire-0.3-dev libopus-dev \
  libdbus-1-dev wl-clipboard curl tar
```

### Fedora
```bash
sudo dnf install -y gcc pkgconf-pkg-config gtk4-devel libadwaita-devel \
  ffmpeg-free-devel pipewire-devel opus-devel dbus-devel wl-clipboard curl tar
```

## Build & Install

```bash
git clone https://github.com/hbtungg/oplus-ultra.git
cd oplus-ultra
./scripts/install.sh
```

What `scripts/install.sh` does:
1. Builds release binaries (`cargo build --release --workspace`).
2. Atomically installs `~/.local/bin/oplus-ultra-daemon` and `~/.local/bin/oplus-ultra-gui`.
3. Installs the SVG app icon and `.desktop` launcher (`io.github.hbtungg.OplusUltra`).
4. Installs and enables `~/.config/systemd/user/oplus-ultra.service` (importing Wayland/PipeWire/D-Bus environment variables).
5. Preserves `$XDG_CONFIG_HOME/oplus-ultra/identity.json` and `oshare_mtls.json`.

## Usage & CLI (`--ctl`)

```bash
# Check daemon status & connected devices
oplus-ultra-daemon --ctl status
oplus-ultra-daemon --ctl devices
oplus-ultra-daemon --ctl settings

# Toggle auto-connect on startup
oplus-ultra-daemon --ctl auto_connect on
oplus-ultra-daemon --ctl auto_connect off

# Manual connect / disconnect (manual disconnect pauses auto-connect for the current session)
oplus-ultra-daemon --ctl connect <phone-ip> [pdid]
oplus-ultra-daemon --ctl disconnect

# Self-updater commands
oplus-ultra-daemon --ctl check_update
oplus-ultra-daemon --ctl apply_update
oplus-ultra-daemon --ctl update_status
```

You can also toggle **Auto-Connect** and check/apply **Updates** directly from **Settings** in `oplus-ultra-gui`.

## Uninstall

```bash
./scripts/uninstall.sh
```

User pairing data in `~/.config/oplus-ultra/` is preserved by default. Pass `--purge-config` to remove it completely.

## License

Licensed under the [MIT License](LICENSE).
