<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/hero-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./assets/hero-light.svg" />
  <img alt="oplus-ultra — Native Linux Wayland daemon and GTK4 client for ColorOS" src="./assets/hero-dark.svg" width="100%" />
</picture>

<br />

Clean-room Rust daemon and native GTK4 + Libadwaita client for OPPO and OnePlus (ColorOS / OxygenOS) continuity on Linux Wayland.

[![Release](https://img.shields.io/github/v/release/hbtungg/oplus-ultra?style=flat-square&label=release&color=334155&labelColor=0f172a)](https://github.com/hbtungg/oplus-ultra/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/hbtungg/oplus-ultra/ci.yml?style=flat-square&label=ci&color=334155&labelColor=0f172a)](https://github.com/hbtungg/oplus-ultra/actions/workflows/ci.yml)
[![Rust 2024](https://img.shields.io/badge/rust-2024-334155?style=flat-square&labelColor=0f172a)](./Cargo.toml)
[![License: MIT](https://img.shields.io/badge/license-MIT-334155?style=flat-square&labelColor=0f172a)](./LICENSE)

[Install](#quick-install) · [Architecture](#architecture--media-pipeline) · [Performance](#performance--footprint) · [Security](#usage--security-model) · [Protocol](./docs/protocol/01-discovery-and-transport.md)

</div>

<!--
Demo Showcase: drop a verified screen recording or screenshot here when ready.
<p align="center">
  <img src="./assets/demo.gif" alt="oplus-ultra running on Linux Wayland" width="880" />
</p>
-->

---

## Why Native Rust + GTK4

Most cross-device companions ship an embedded Chromium runtime, rely on software video decode, or route signaling through vendor cloud accounts. `oplus-ultra` compiles the full protocol stack, media pipeline, and desktop UI to native binaries talking directly over LAN or USB.

| Dimension | `oplus-ultra` (Rust + GTK4) | Typical Electron / Wrapper Client |
| :--- | :--- | :--- |
| **Runtime** | Native `systemd --user` daemon (`~17 MB` RSS) + GTK4 + Libadwaita UI | Bundled Chromium + Node.js (`150–350+ MB` RSS) |
| **Video Decode** | FFmpeg VA-API hardware decode (H.264/H.265) on a dedicated worker thread | Browser/WebView software decode on shared render process |
| **Audio Path** | Direct PipeWire + Opus (`48 kHz` stereo, `10 ms` quantum, `<= 150 ms` cap) | WebAudio abstraction layered over Pulse/PipeWire bridge |
| **File Transport** | Direct mTLS HTTPS/WSS (`:46890`) with streaming ZIP / `folder-stream` | Buffered uploads or cloud-assisted transfer relays |
| **Privacy & Account** | Local LAN / USB only · UKEY2 + KSC pairing · zero vendor cloud login | Account sign-in, telemetry, or external signaling servers |

---

## Architecture & Media Pipeline

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/architecture-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./assets/architecture-light.svg" />
  <img alt="oplus-ultra system architecture and media pipeline" src="./assets/architecture-dark.svg" width="100%" />
</picture>

- **Dual-Peer `str0m` WebRTC Receiver:** Video and audio run on isolated sans-I/O `str0m` peers so audio playback never stalls behind video keyframe recovery. RTCP PLI requests are throttled to `500 ms` (`PLI_MIN_INTERVAL`).
- **Off-Loop Hardware Decode:** Synchronous H.264/H.265 FFmpeg VA-API decoding (`OPLUS_VAAPI_DEVICE` overridable, automatic software fallback) runs on a dedicated `oplus-video-decoder` thread off the UDP/STUN/NACK loop, uploading frames via `gdk::MemoryTexture`.
- **Direct OShare & Recent-File Push:** File browsing, off-thread WebP thumbnails, and PC-to-phone transfers run over local mTLS HTTPS/WSS (`:46890`) paired with ColorOS `app:oshare.win.agent` notifications.
- **Atomic-Save Live-Edit:** Phone files opened locally are tracked via stat polling with a 2-tick (`~1.5 s`) debounce so editors that perform atomic write-and-rename (Vim, LibreOffice) sync back cleanly without broken watches.

---

## Performance & Footprint

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/perf-strip-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./assets/perf-strip-light.svg" />
  <img alt="oplus-ultra verified performance and footprint metrics" src="./assets/perf-strip-dark.svg" width="100%" />
</picture>

| Metric | Value | Source / Method |
| :--- | :--- | :--- |
| **Daemon Live RSS** | `~17 MB` (`17,276 KB`) | Measured via `ps` on Arch/CachyOS · Hyprland (LAN SDP, BLE, USB ADB, Panta/DBR, OShare mTLS, D-Bus tray active) |
| **Daemon Release Binary** | `7.7 MB` | Measured (`target/release/oplus-ultra-daemon`, `opt-level = "s"`, thin LTO, stripped) |
| **GUI Release Binary** | `13 MB` | Measured (`target/release/oplus-ultra-gui`, GTK4 + Libadwaita + `str0m` + FFmpeg + PipeWire) |
| **PipeWire Audio Ring** | `200 ms` (`9600` frames), cap `<= 150 ms` | Design constant (`crates/gui/native/linux/pipewire_media.c`, `480/48000` `10 ms` quantum) |
| **RTCP PLI Throttle** | `500 ms` | Design constant (`PLI_MIN_INTERVAL` in `crates/gui/src/cast_media/engine.rs`) |
| **Live-Edit Debounce** | `~1.5 s` (2 matching stat ticks) | Design constant (`crates/daemon/src/file_share/live_edit.rs`) |
| **Test Suite & Lint** | `326` PASS · `0` clippy warnings | Measured (`cargo test --workspace` — `30` core-proto in `0.01 s`, `244` daemon, `52` gui; `cargo clippy --workspace --all-targets -- -D warnings`) |

---

## Capabilities & Current Scope

| Subsystem | Implemented Behavior |
| :--- | :--- |
| **Discovery & Auto-Connect** | LAN SDP, BLE discovery, and USB ADB tunnel; startup auto-connect combines preloaded KSC keys, `last_ip` fast-dial, and SDP fallback while respecting manual disconnect |
| **Screen Mirroring & Input** | WebRTC (`str0m`) H.264/H.265 VA-API decode, PipeWire Opus audio, automatic portrait/landscape aspect snapping, and UIBC touch/mouse/keyboard input over SCTP `OdmfDataChannel` |
| **OShare & Photo Gallery** | Phone storage and album browser with off-thread WebP thumbnails, drag-and-drop PC → Phone streaming, instant Phone → PC receiving, and Live-Edit sync-back |
| **DataBus Continuity** | Bidirectional Wayland clipboard (`wl-clipboard-rs`), desktop notifications with Smart OTP extraction, incoming call status, and app relay events |
| **Desktop Integration** | Native GTK4 + Libadwaita UI, single-instance focus, D-Bus StatusNotifierItem + DBusMenu tray (Waybar / KDE / GNOME), and SemVer 2.0 self-updater with `.bak` rollback |

**Known Limitations & Non-Goals:**
- Targets Linux Wayland desktops (tested on Arch/CachyOS + Hyprland); X11 is best-effort and not the primary target.
- No OPPO Cloud account sync, remote internet relay, or telemetry by design.
- Screen mirroring decodes via VA-API into `gdk::MemoryTexture` rather than zero-copy DMA-BUF import; software decode is used automatically when VA-API is unavailable.

---

## Quick Install

### Arch Linux / CachyOS

```bash
sudo pacman -S --needed base-devel pkgconf rust gtk4 libadwaita ffmpeg pipewire libopus bluez-utils wl-clipboard curl tar
git clone https://github.com/hbtungg/oplus-ultra.git
cd oplus-ultra
./scripts/install.sh
```

`./scripts/install.sh` compiles the workspace (`cargo build --release --workspace`), atomically installs `oplus-ultra-daemon` and `oplus-ultra-gui` into `~/.local/bin/`, registers the `.desktop` entry and icon, and enables `oplus-ultra.service` under `systemd --user` without modifying existing pairing credentials in `~/.config/oplus-ultra/`.

<details>
<summary>Debian / Ubuntu, Fedora dependencies &amp; prebuilt Linux x86_64 binaries</summary>

**Debian / Ubuntu:**
```bash
sudo apt update && sudo apt install -y \
  build-essential pkg-config libgtk-4-dev libadwaita-1-dev \
  libavcodec-dev libavutil-dev libswscale-dev libpipewire-0.3-dev \
  libopus-dev libdbus-1-dev libclang-dev wl-clipboard curl tar
```

**Fedora:**
```bash
sudo dnf install -y \
  gcc pkgconf-pkg-config gtk4-devel libadwaita-devel \
  ffmpeg-free-devel pipewire-devel opus-devel dbus-devel \
  wl-clipboard curl tar
```

**Prebuilt `x86_64` tarball (verify `SHA256SUMS` before extracting):**
Download the latest release archive and `SHA256SUMS` from [GitHub Releases](https://github.com/hbtungg/oplus-ultra/releases/latest), then run:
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

</details>

---

## Usage & Security Model

Control the running daemon directly from a terminal or compositor keybinds:

```bash
oplus-ultra-daemon --ctl status                 # Daemon health & active state
oplus-ultra-daemon --ctl devices                # Connected paired devices
oplus-ultra-daemon --ctl connect <ip> [pdid]    # Dial a paired device
oplus-ultra-daemon --ctl disconnect             # Disconnect (pauses auto-connect for session)
oplus-ultra-daemon --ctl auto_connect on|off    # Toggle startup auto-connect
oplus-ultra-daemon --ctl check_update           # Check GitHub Releases (SemVer 2.0)
oplus-ultra-daemon --ctl apply_update           # Verify SHA256SUMS & atomic binary swap
```

- **Key Storage & Cert Pinning:** Pairing keys and configuration in `$XDG_CONFIG_HOME/oplus-ultra/` are written with `0600` permissions; OShare TLS connections enforce per-transfer SHA-256 server certificate pinning (TOFU).
- **IP-Locked File Server:** The local PC-to-phone TLS listener on TCP `46890` rejects connections from any source IP other than the currently authenticated peer.
- **Owner-Only UDS IPC:** Daemon sockets reside in an `0700` directory under `$XDG_RUNTIME_DIR` with `0600` file mode and kernel `SO_PEERCRED` UID verification on every connection.
- **Local Transport & Verified Updates:** All traffic stays on LAN or USB (`HMAC-SHA512` + `AES-128-GCM` for DBRouter; `P-256 ECDH` + `AES-256-GCM` for Cast ODMF). Self-updates require a matching `SHA256SUMS` digest prior to extraction and roll back from `.bak` on failure.

---

<details>
<summary>Contributor, Debugging, Hyprland Rules &amp; Clean-Room Details</summary>

### Workspace Layout

| Crate | Responsibility |
| :--- | :--- |
| [`crates/core-proto`](./crates/core-proto) | Zero-I/O protocol framing, state machines, UKEY2/SCP/Panta/DBR/OShare/Cast codecs, fixture tests (`30` tests) |
| [`crates/daemon`](./crates/daemon) | `oplus-ultra-daemon` — discovery, auto-connect, DataBus, OShare, Live-Edit, UDS IPC, `--ctl` CLI, SNI tray, self-updater (`244` tests) |
| [`crates/gui`](./crates/gui) | `oplus-ultra-gui` — GTK4 + Libadwaita UI, `str0m` dual-peer WebRTC, FFmpeg VA-API, PipeWire Opus, UIBC input (`52` tests) |

Protocol documentation lives in [`docs/protocol/`](./docs/protocol/01-discovery-and-transport.md).

### Build, Test & Logs

```bash
# Run full lint and test suite
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Follow live daemon logs
journalctl --user -u oplus-ultra.service -f

# Override VA-API render node if needed
OPLUS_VAAPI_DEVICE=/dev/dri/renderD128 oplus-ultra-gui
```

### Optional Hyprland Window Rules

Include [`packaging/hyprland/oplus-ultra.conf`](./packaging/hyprland/oplus-ultra.conf) in `~/.config/hypr/hyprland.conf` for floating centered window sizing.

### Uninstall

```bash
./scripts/uninstall.sh                # Keeps ~/.config/oplus-ultra/ pairing data
./scripts/uninstall.sh --purge-config # Removes pairing data as well
```

### Clean-Room Notice & License

Independent Rust implementation written against clean-room protocol notes in [`docs/protocol/`](./docs/protocol/01-discovery-and-transport.md). Contains no proprietary APKs, firmware, or vendor binaries. Distributed under the [MIT License](./LICENSE).

</details>
