# 05 — Screen Mirroring (Cast), Media Pipeline, Input & Drag-to-Cast

> Clean-room protocol specification for `oplus-ultra` (`x86_64-unknown-linux-gnu`), targeting **FFmpeg VA-API (`/dev/dri/renderD128`) → zero-copy DMA-BUF (`GdkDmabufTextureBuilder`)** and native **PipeWire** audio.

---

## 1. Cast Signaling & ODMF Authentication

### 1.1 Panta Control Sequence (`Oplus_Cast`)
1. Ensure peer state is `Ready` (if in `DbrPending`, trigger on-demand DBR handshake and await readiness).
2. Bind ephemeral TCP port on LAN for ODMF server and generate ephemeral P-256 keypair.
3. Publish on `Oplus_Cast`:
   - `rsp_odmf_key` — local IP, ephemeral TCP port, P-256 public key.
   - `pc_devicetype_supportodmf` — includes `audioPath` (`0` = play on PC, `1` = keep on phone).
   - `send_image_quality` — target bitrate/quality preset.
   - `send_is_front_scene` — foreground focus state.
4. On stop: close sockets, send `screen_cast_disconnect`, revoke `Oplus_Cast` topic.

### 1.2 ODMF TCP Framing & Encryption
- Framing: `u16 BE length + body`.
- **Auth:** PC sends `OdmfAuthRequest`; phone replies `OdmfAuthResponse.auth_info`.
  - Compute P-256 ECDH **raw 32-byte shared secret** directly as AES-256-GCM key (**no** SHA-256 or HKDF).
  - Verify GCM tag and pre-announced identity ID, then return encrypted 32-byte transport key in `AuthSuccess`.
- **Encrypted Control Frames:** `0x01 || 13B AAD (ASCII ms timestamp) || 12B IV || AES-256-GCM ciphertext || 16B tag`.
  - `PairRequest` is encrypted; `PairSuccess` is plaintext echoing `remote_transportbus_id`.
  - Heartbeat `pong` mirrors the encryption state of the incoming `ping`.
  - Reject plaintext SDP/ICE after authentication completes.
- **Dual Peer Roles:** Phone opens separate connections for Video and Audio. Classify by `local_transportbus_id` (from encrypted `PairRequest`):
  - **13 chars starting with `0000`** → `Audio` peer
  - **Otherwise** → `Video` peer
  - Audio peer lifecycle is isolated from Video/Input so audio teardown never drops the video stream.
- **UDP Time Sync:** Reply with `{"client_request_time": <u64>, "server_response_time": <u64>}`.

---

## 2. WebRTC & Native Linux Media Pipeline

### 2.1 WebRTC SDP Rules (`str0m`)
- **Video Peer:** Negotiates H.264 (`PT 100`, `profile-level-id=42e01f`) or H.265 (`PT 35`, `tx-mode=SRST`) + SCTP `OdmfDataChannel`.
- **Audio Peer:** Negotiates Opus (`PT 111`, `minptime=10;sr=48000;stereo=1;useinbandfec=0`).
- **SDP Normalization:** Normalize outgoing offer port to `9`; preserve engine `a=mid`; always transmit offer before ICE candidates; candidate inner JSON includes `id` (mid) and `label` (m-line index).
- **Recovery:** Emit throttled RTCP PLI (min interval `500ms`) on packet loss or discontinuity.
- **Dynamic Resize:** Send `SET_PARAMETER` with target `width`, `fps`, and `height = 0` (preserve aspect ratio & allow rotation).

### 2.2 Video Decode: VA-API → Zero-Copy DMA-BUF into GTK4
- Decode H.264/H.265 via FFmpeg `libavcodec` using VA-API device `/dev/dri/renderD128` (AMD Ryzen 7 5800H VCN).
- **Zero-Copy Path (GTK4 >= 4.14):** Export decoded `AV_PIX_FMT_VAAPI` frame via `av_hwframe_map` / `AV_PIX_FMT_DRM_PRIME` (`AVDRMFrameDescriptor`) directly into `GdkDmabufTextureBuilder` (plane FDs, strides, offsets, DRM FourCC & modifier) without GPU→CPU readback.
- **Fallback Path:** If DMA-BUF import is unavailable for a modifier, fall back cleanly to VA-API transfer or single-slice software decode + `GdkMemoryTexture`.

### 2.3 Audio Playback: Native PipeWire
- Decode Opus via `libopus` (48 kHz stereo) into a bounded ring buffer (max `150ms` latency) feeding a native `libpipewire` `pw_stream`.

---

## 3. UIBC Input Injection, Lock Screen & Shortcuts

### 3.1 UIBC Binary Payload (`OdmfDataChannel`)
- Prefix: `81 03 01 07`
- Category byte: `0` = Key, `2` = Touch, `3` = Scroll wheel
- Trailing fields: `displayId (u32 BE)` + `timestamp_ms (u64 BE)`
- Total wire lengths: **Touch = 42 B**, **Key = 28 B**, **Scroll = 39 B**.
- **Lock Screen Handling:** When `SyncLockStatus` reports `Lock_Status: "1"`, route UIBC events to `displayId = 996` and allow wake via `keyCode = 338`.

### 3.2 Native Linux Keyboard Shortcuts (Cast Window)

| Shortcut | Action |
| --- | --- |
| `Alt+Left` | Android Back |
| `Alt+H` or `Ctrl+Home` | Android Home |
| `Alt+R` | Android Recents |
| `Ctrl+Up` / `Ctrl+Down` | Volume Up / Volume Down |
| `Ctrl+Shift+L` | Power / Screen Lock |

### 3.3 Drag-to-Cast
- The GTK4 Cast viewport registers a `GtkDropTarget` accepting `GdkFileList` (local files and directories).
- Dropping one or more items onto the active Cast window immediately dispatches them to the connected phone via the OShare upload queue (`action:0:sendRequest`), showing non-blocking transfer progress overlay.
