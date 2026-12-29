# Báo cáo Dự án `oplus-ultra`

> **Ngày cập nhật:** 29/12/2026  
> **Nhánh:** `main`  
> **Thiết bị kiểm chứng thực tế:** OPPO Find X8 (`PKB110`, ColorOS 17)  
> **Môi trường Linux:** Arch/Hyprland (Wayland), GTK4 `4.24.2`, Libadwaita `1.10.0`, PipeWire `1.6.12`, FFmpeg `libavcodec 63.24.100`, Opus `1.6.1`, AMD VA-API (`/dev/dri/renderD128`)

---

## 1. Tổng quan & Nguyên tắc Thiết kế

`oplus-ultra` là bộ ứng dụng kết nối hệ sinh thái OPPO/OnePlus (ColorOS) **thuần Linux / Wayland** viết bằng **Rust** theo quy trình **clean-room tuyệt đối**, dựa trên bộ đặc tả giao thức nội bộ trong `docs/protocol/01..05-*.md`.

### Kiến trúc Workspace (3 crates)

| Crate | Đường dẫn | Vai trò |
| --- | --- | --- |
| `oplus-core-proto` | `crates/core-proto` | Giao thức thuần không I/O: SDP, SCP, UKEY2, Panta/OAF, DBRouter AES-128-GCM, DataBus, OShare TL-mode-2 & RPC, Cast ODMF/UIBC |
| `oplus-ultra-daemon` | `crates/daemon` | Dịch vụ nền bất đồng bộ (`tokio`): Discovery (SDP/BLE/USB ADB), SCP/Panta, DataBus (Wayland Clipboard, D-Bus Notifications), OShare mTLS `46890` + Live-Edit `inotify`, WebRTC `str0m` + PipeWire Opus, Unix IPC socket `0600` |
| `oplus-ultra-gui` | `crates/gui` | Giao diện gốc GTK4 + Libadwaita Liquid Glass cho Hyprland: Quản lý thiết bị & công tắc DataBus, File Browser OShare đầy đủ, Cửa sổ Screen Cast VA-API DMA-BUF zero-copy |

---

## 2. Lịch sử Phát triển & Các Mốc Đã Hoàn Thành

| Commit | Hạng mục | Trạng thái |
| --- | --- | --- |
| `9453cd6` | **Phase 1:** Discovery (SDP/BLE/USB), SCP + UKEY2 + SyncSecure + Panta EPI + KSC mutual auth + OAF Unite → `Ready` (`dbr_ready: true`) | Live-verified Find X8 |
| `141ca76` | **Phase 2:** DataBus Clipboard 2 chiều Wayland (`wl-copy`/`wl-paste`), D-Bus Notifications (`zbus`), Smart OTP (VI/EN/ZH), Incoming Call, App Relay | Live-verified Find X8 |
| `46efc10` | **Phase 3:** OShare RPC builders, dual-channel `[104, 110]`, `file.monitor` 2-frame WebP→PNG thumbnail pipeline, `--ctl recent_files` | Live-verified Find X8 |
| `709edf2` | **Phase 4:** Cast `Oplus_Cast` signaling, ODMF TCP server (raw 32B P-256 ECDH + AES-256-GCM), UDP Time Sync, UIBC binary encoder (`28B`/`39B`/`42B`, lock-screen `displayId = 996`) | Live-verified Find X8 |
| `9adc309` | **Phase 5:** Native GTK4 + Libadwaita Liquid Glass GUI + systemd user service + desktop entry + Hyprland rules | Live-verified |
| `6b24e33` | **Chặng 1:** Panta keepalive + epoch auto-reconnect, OShare TL-mode-2 (`BLOCK_ACK`, 64-bit replay window, gzip uplink), `init.connected` mTLS (`0600`) + TOFU SHA-256 pinning, file server mTLS `46890` (stored ZIP & `folder-stream`), Live-Edit `inotify`, D-Bus Copy/Open/Download thật, Drag-to-Cast | Live-verified Find X8 |
| `85f1f17` | **Chặng 2:** OShare File Browser đầy đủ (Albums/Categories/Storage/Thumbnails, pagination fallback `25000`, lọc UUID dir), Grid/List toggle, `GtkPopoverMenu` chuột phải, thẻ nổi **Mới trên điện thoại**, công tắc DataBus `Oplus_MacConnect.switchStatus`, giải mã `smallIconByteStr` hiển thị icon app gốc | Live-verified Find X8 |
| `06efddd` | **Chặng 3:** WebRTC `str0m` dual-peer (Video H.264/H.265 + SCTP `OdmfDataChannel` + RTCP PLI throttle `500ms`; Audio Opus `PT 111` cô lập), FFmpeg VA-API `/dev/dri/renderD128` → zero-copy DMA-BUF (`GdkDmabufTextureBuilder` + fallback `GdkMemoryTexture`), PipeWire + `libopus` ring `150ms`, cửa sổ Cast GTK4 (touch/scroll/phím tắt/dynamic resize `SET_PARAMETER`/Drag-to-Cast) | Live-verified Find X8 |

---

## 3. Chi tiết Kỹ thuật & Điểm Tinh Chỉnh Thực Chiến (ColorOS 17)

### 3.1 Kết nối Bền & Vận chuyển Panta
- **Khắc phục rớt sau 45s:** Bỏ timeout đọc cứng `45s` trên phiên đã xác thực KSC; kết hợp TCP keepalive (`15s/5s/3`) với heartbeat DBR định kỳ mỗi `20s`. Kiểm chứng thực tế giữ `Ready` liên tục quá 2 phút không rớt.
- **Auto-reconnect sạch theo epoch:** Tự động kết nối lại theo exponential backoff (`2s → 4s → 8s → 15s → 30s`) khi mất kênh Panta ngoài ý muốn, tự hủy khi người dùng bấm ngắt kết nối thủ công hoặc có epoch mới.
- **Định dạng dây thật OShare trên ColorOS 17:**
  - `0x0004 sub=01` mở dual-channel `[104, 110]` sử dụng bố cục **columnar** (`[sid1, sid2], [ch1, ch2], [qos1, qos2]`), chọn provider handle theo `role & 3 == 0` (trên Find X8: `handle=0xcb6d, role=0x04`).
  - Khung OShare TL-mode-2 mang 2 byte `tl_seq` (`u16 BE`) ngay sau 2-byte `OafTransportHeader` và payload bên trong AES-128-GCM là JSON thô (hoặc gzip uplink, không kẹp header DBR 61 byte).
  - Phản hồi `album.list` của ColorOS 17 lồng dữ liệu trong chuỗi JSON `result.AlbumFileResult` (đã hỗ trợ song song với `result.data`/`result.list`).

### 3.2 Truyền Tệp mTLS (`46890`) & Live-Edit (`inotify`)
- **Bảo mật & Cách ly:** Chứng chỉ/khóa mTLS và TOFU SHA-256 peer pin lưu nguyên tử tại `$XDG_CONFIG_HOME/oplus-ultra/oshare_mtls.json` với quyền `0600`. Cổng `46890` (fallback ephemeral) khóa chặt chỉ chấp nhận IP của thiết bị đang kết nối (hoặc loopback cho ADB/test).
- **Truyền file 2 chiều:**
  - Phone → PC: `action:2:downloadRequest` + `/bigmessage` (chunked/streamed), lọc ký tự độc hại/path traversal/BiDi và tự động đánh số chống trùng tên.
  - PC → Phone: `action:0:sendRequest`, đóng gói stored ZIP (`/download/<id>`) cho file thường và `folder-stream` (`/folder-stream/<id>`) cho thư mục khi `fileMgrVersion >= 2000` (Find X8 xác nhận `file_mgr_version = 2000`).
- **Live-Edit:** Kiểm tra freshness (`file.info.search`), bảo toàn đuôi file từ `remotePath`, gắn Linux `inotify` vào thư mục cha (bắt được atomic-save của Vim/VSCode/LibreOffice, debounce `400ms`), đẩy ngược kèm `opFilepath`/`uptStamp`/`targetPath` + `sync.file.state` + chặn thông báo lặp `30s`.

### 3.3 Screen Cast Media Pipeline (WebRTC + VA-API DMA-BUF + PipeWire)
- **WebRTC (`str0m 0.14`):** Video peer và Audio peer chạy hai thực thể `Rtc` và socket UDP tách biệt hoàn toàn. Video peer bơm khung Annex-B H.264/H.265 qua `$XDG_RUNTIME_DIR/oplus-ultra/cast-video.sock` (`0600`) tới GUI; mọi sự kiện chuột/chạm/cuộn/phím tắt UIBC đi thẳng qua SCTP `OdmfDataChannel`.
- **Video Decode Zero-Copy:** C shim `crates/gui/src/vaapi_shim.c` liên kết trực tiếp `libavcodec 63.24.100`, mở phần cứng VA-API `/dev/dri/renderD128`, ánh xạ `AV_PIX_FMT_DRM_PRIME` xuất FD DMA-BUF sang `GdkDmabufTextureBuilder` (fallback `GdkMemoryTexture` RGBA khi cần).
- **Audio Native PipeWire:** C shim `crates/daemon/src/pw_audio_shim.c` liên kết `libopus` + `libpipewire-0.3`, giải mã 48 kHz stereo vào ring buffer cứng tối đa `150ms` (`14400` mẫu `i16`).

---

## 4. Trạng thái Kiểm thử & Chất lượng Mã nguồn

- **Biên dịch & Lint:** `cargo clippy --workspace --all-targets -- -D warnings` — **0 warnings**.
- **Unit & Integration Tests:** **39/39 PASS**:
  - `oplus-core-proto`: 25 unit tests + 5 fixture tests PASS.
  - `oplus-ultra-daemon`: 8 unit tests PASS (bao gồm `pipewire_opus_player_handles_invalid_packet_safely`, TOFU pinning `0600`, stored ZIP & `folder-stream`, UDP Time Sync, lock-screen UIBC `displayId=996`).
  - `oplus-ultra-gui`: 1 unit test PASS (`vaapi_decoder_initializes_on_amd_render_node` xác nhận mở phần cứng AMD VA-API `/dev/dri/renderD128`).
- **Kiểm chứng giao diện GTK4:** Chạy trực tiếp trên Hyprland Wayland không có `Gtk-WARNING`, kết nối Find X8 `Ready`, đồng bộ clipboard Wayland 2 chiều hoạt động.

---

## 5. Hướng dẫn Build & Vận hành Nhanh

```bash
# Build bản release tối ưu
cargo build --release --workspace

# Chạy toàn bộ test và kiểm tra cảnh báo
cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace

# Chạy daemon nền và mở giao diện GUI
./target/release/oplus-ultra-daemon &
./target/release/oplus-ultra-gui

# Một số lệnh điều khiển nhanh qua CLI (--ctl)
./target/release/oplus-ultra-daemon --ctl status
./target/release/oplus-ultra-daemon --ctl connect 192.0.2.36
./target/release/oplus-ultra-daemon --ctl oshare_status
./target/release/oplus-ultra-daemon --ctl oshare_albums
./target/release/oplus-ultra-daemon --ctl cast_start high
./target/release/oplus-ultra-daemon --ctl cast_stop
```
