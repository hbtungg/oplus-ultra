# 01 — Discovery, Network Ports, USB/ADB Tunnel & BLE Signals

> Clean-room protocol specification for `oplus-ultra` (`x86_64-unknown-linux-gnu`), verified against **OPPO Find X8 (`PKB110`, ColorOS 17)** and macOS O+Connect 17.100.15 behavioral audit.

---

## 1. Port Matrix

| Protocol / Role | Transport | Port(s) | Direction & Notes |
| --- | --- | --- | --- |
| mDNS (optional peer hint) | UDP | `5353` | Multicast `224.0.0.251` |
| SDP Discovery Query | UDP | `10150` | Multicast `239.255.255.250:10150` (and subnet broadcast) |
| SDP Discovery Announce | UDP | `10151` | Fixed source port for PC `ANNOUNCE` replies |
| SCP Control & TCP SDP | TCP | `10150`, `10152`, `10155` | PC listens; also answers TCP `QUERY * HTTP/1.1`; phone listens on `10152` for PC-initiated dial |
| Phone Reachability Probe | TCP | `10153` | PC probes phone WLAN reachability after business interaction |
| Panta Data Channel | TCP | `46888`, `46999`, `47888`, `47999`, `48888`, `48999` | PC listens; port advertised in SCP `custom_data` |
| OShare File Transfer (mTLS) | TCP | `46890` | PC listens for PC→Phone HTTPS/WSS (`OPLUS_FILE_PORT`, fallback ephemeral) |
| ExpandCast ODMF (Tablet) | TCP | `7239` | PC listens for tablet secondary display |
| Phone Screen Mirroring ODMF | TCP | Dynamic | PC binds ephemeral LAN port, advertised via `Oplus_Cast` |
| ADB Server (USB Tunneling) | TCP | `127.0.0.1:5037` | Local `adb` daemon (`host:track-devices`) |

Firewall (`ufw`) must permit inbound TCP `7239, 10150, 10152, 10155, 46888, 46890, 46999, 47888, 47999, 48888, 48999` and UDP `5353, 10150, 10151` on LAN interfaces.

---

## 2. SDP (Service Discovery Protocol)

SDP uses HTTP/1.1-like header frames over UDP and TCP (`\r\n` delimited, empty body).

### 2.1 Passive & Active UDP Discovery
- **Passive:** Phone multicasts `QUERY * HTTP/1.1` with `NS: scp.device` to `239.255.255.250:10150`. PC **must** reply with `ANNOUNCE * HTTP/1.1` sent from **source port UDP `10151`** directly to the sender's `(ip, port)`.
- **Active:** PC binds `IP_MULTICAST_IF` per active private IPv4 interface and sends `QUERY * HTTP/1.1` to `239.255.255.250:10150` (and directed subnet broadcast). The `QUERY` **must** carry the full identity headers (`MAN`, `NS`, `DSP`, `CSP`, `DMS`, `PDID`, `AD`, `DT`, `DN`, `VIRTUAL_IP`) — stripped-down `QUERY` frames are silently dropped by ColorOS.
- **Peer IP Resolution:** Always use the UDP packet source IP when parsing a phone's `ANNOUNCE`; the phone's `VIRTUAL_IP` header may contain a virtual/tun interface address.

### 2.2 TCP HTTP SDP Query
- Some devices connect directly to the PC's `CSP` TCP port (`10150`/`10152`/`10155`) and send `QUERY * HTTP/1.1`. The PC must detect the ASCII prefix `QUERY ` before SCP framing and reply with `ANNOUNCE * HTTP/1.1` on the same TCP stream.

### 2.3 Header Reference

| Header | Example | Meaning |
| --- | --- | --- |
| `MAN` | `"sdp/1"` | Protocol version |
| `NS` | `scp.device` | Namespace |
| `DSP` | `10151` | Discovery UDP port |
| `CSP` | `10152` | SCP TCP control port |
| `DMS` | `0` | Discovery mode / status |
| `PDID` | `A1B2C3D4E5F6` | 12-hex-char persistent device ID (6 bytes) |
| `AD` | `00000000` | Short account digest |
| `DT` | `6` / `8` / `10` | Device type: `6` = PC, `8` = Phone, `10` = Tablet |
| `DN` | `OPPO Find X8` | Friendly device name (UTF-8) |
| `VIRTUAL_IP` | `192.168.1.42` | Advertised interface IP |

> **Persistence:** PC `PDID` (6 bytes / 12 uppercase hex chars) and paired `KSC` (16 bytes) must be persisted in `$XDG_CONFIG_HOME/oplus-ultra/` with `0600` permissions.

---

## 3. USB / ADB Tunneling (Event-Driven)

Native protocol traffic can traverse USB via ADB port forwarding without falling back to `scrcpy` or `adb push/pull`.

- **USB Identification:** Vendor ID `22d9` (OPPO / OnePlus / realme), udev rule `51-oplus-ultra-adb.rules`.
- **Event-Driven Tracking:** Connect directly to local ADB server at `127.0.0.1:5037` using the ADB wire protocol (`0012host:track-devices`) instead of polling `adb devices -l`.
- **Device Metadata:** Query `ro.vendor.oplus.market.name` (fallback `ro.product.model`) over ADB transport to display human-readable model name (e.g., `OPPO Find X8` for `PKB110`).
- **Port Forwarding & Reverse Tunnel:**
  - **Forward (PC → Phone SCP):** `adb forward tcp:<port> tcp:10152` choosing an unused port in `10162..=10177`.
  - **Reverse (Phone → PC Data & OShare):** `adb reverse tcp:<p> tcp:<p>` for each of:
    `10150`, `46888`, `46890`, `46999`, `47888`, `47999`, `48888`, `48999`.
- **Clean Unplug:** When `host:track-devices` reports device removal, tear down only the USB forward/reverse mappings for that serial. **Do not** drop an active Wi-Fi Panta session for the same `PDID`.

---

## 4. BLE Discovery (Event-Driven BlueZ)

- **Manufacturer Company IDs:**
  - `0x079A` — OPPO
  - `0x08A9` — OnePlus
- **Native Linux Implementation (`zbus`):**
  - Subscribe to BlueZ `org.freedesktop.DBus.ObjectManager.InterfacesAdded` and `org.freedesktop.DBus.Properties.PropertiesChanged` signals on `org.bluez`.
  - Filter `org.bluez.Device1.ManufacturerData` for keys `0x079A` and `0x08A9`.
  - **Never poll** `GetManagedObjects` in a timer loop.
  - **Radio Hygiene:** Automatically call `Adapter1.StopDiscovery()` once a phone reaches `Ready` state, and resume `StartDiscovery()` only when returning to `Disconnected` / `Discovering`.

---

## 5. XDG Paths & Security Boundaries (Linux Native)

| Path | Permission | Contents |
| --- | --- | --- |
| `$XDG_CONFIG_HOME/oplus-ultra/` | `0700` | `identity.json` (`PDID`, paired `KSC`, mTLS certs `0600`) |
| `$XDG_DATA_HOME/oplus-ultra/` | `0700` | Persistent app data, device history |
| `$XDG_CACHE_HOME/oplus-ultra/notify-thumbs/` | `0700` | Notification thumbnails (auto-prune: max 50 files / 7 days) |
| `$XDG_CACHE_HOME/oplus-ultra/live-edit/` | `0700` | Live-Edit working copies (auto-prune: >14 days unwatched) |
| `$XDG_RUNTIME_DIR/oplus-ultra/daemon.sock` | dir `0700`, sock `0600` | Local Unix Domain Socket IPC between daemon and GUI |
