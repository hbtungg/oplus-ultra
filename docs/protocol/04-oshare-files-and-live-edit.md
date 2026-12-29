# 04 — OShare File Transfer, Browser APIs, Live-Edit & Recent Files

> Clean-room protocol specification for `oplus-ultra`, verified on **OPPO Find X8 (`PKB110`, ColorOS 17)**.

---

## 1. Panta OShare Channel & mTLS Transport

- **Panta Agent:** Select peer's `app:oshare.win.agent` provider handle (`role & 3 == 0`) from `0x0008 sub=02`, respond to `sub=05` auth, and open dual channels `[104, 110]` with QoS `(5,1)/(4,1)` via columnar `0x0004 sub=01`.
- **Reliable Transport:** Business frames use TL-mode-2 (`BLOCK_ACK`, 64-bit sliding replay window, AES-128-GCM; phone uplink payloads may be gzip-compressed).
- **`init.connected`:** Phone sends client certificate/private key and file manager metadata (`fileMgrVersion`, default directory). Persist mTLS credentials in `$XDG_CONFIG_HOME/oplus-ultra/` with `0600` permissions; pin peer certificate SHA-256 on first contact (TOFU).
- **Phone → PC Download (`action:2:downloadRequest`):**
  - Control route: `websocket.request { method: "serverstart", ip, port }`.
  - WebSocket control message format: `<kind>:<id>:<taskName>?<json>` (e.g., `action:2:downloadRequest?...`).
  - Large payloads use `/bigmessage` chunked endpoint.
  - Sanitize incoming filenames (strip path traversal `..`, null bytes, BiDi overrides) and auto-deduplicate collisions.
- **PC → Phone Upload (`action:0:sendRequest`):**
  - PC listens on TCP `46890` (`OPLUS_FILE_PORT`, fallback ephemeral) with self-signed P-256 TLS WebSocket + HTTPS server, restricted to authenticated peer IP.
  - Regular files transfer as stored ZIP; directories (`fileMgrVersion >= 2000`) use `folder-stream`. Timeout waiting for peer connect: 60s.

---

## 2. File Browser & Thumbnail APIs

All JSON RPC envelopes carry `api`, `header` (`clientVersion: "1.0.0"`, `apilevel: "1"`), `body`, and `sessionId`.

| API | Key Request Body Fields | Notes |
| --- | --- | --- |
| `file.root` | `deviceId` | Root categories & storage overview; `statusCode == 1001` means phone File Manager is uninstalled |
| `album.list` | `categoryId: 1`, `needThumbnail: false` | Photo albums list |
| `album.set` | `albumId`, `pageNo`, `pageSize` | Items inside a specific album |
| `file.category.query` | `categoryId`, `pageNo`, `pageSize`, `sortOrder` | Category browsing (`1`=Image, `2`=Audio, `4`=Video, `16`=APK) |
| `file.path.list` | `pageName: "sn"`, `sortOrder: 0`, `filePath`, `pageNo`, `pageSize` | Storage folder listing; filter out ColorOS temporary UUID directories |
| `file.select.path` | `filePath` | Directory-only listing |
| `/thumbnail` | `filePath` | Returns Base64-encoded image thumbnail |
| `file.info.search` | `list: [remotePath, ...]` | Queries current `lastModifyDate` / `fileSize` on phone |
| `sync.file.state` | `flag: "1"`, `data: [{ filePath, totalSize, uptStamp }]` | Best-effort notification to phone after Live-Edit pushback |
| `file.recently.list` | `body: { type: 1 }`, `sessionId: "toast_late"` | Subscribes to live phone file creation/modification stream |

> **Pagination Fallback:** If `pageSize > 25000` fails or times out, fall back to chunked pagination at `25000` items per page.

---

## 3. Live-Edit Workflow (Linux `inotify`)

1. **Freshness Check:** Before downloading a file for editing, call `file.info.search` and compare `lastModifyDate` against any cached copy in `$XDG_CACHE_HOME/oplus-ultra/live-edit/`.
2. **Preserve Extension:** ColorOS frequently truncates the file extension from `fileName`. Always derive the local cache filename's extension from `remotePath` so desktop apps (`xdg-desktop-portal` `OpenFile` / `xdg-open`) launch the right editor.
3. **Targeted `inotify` Watch:** Attach a Linux `notify` (`inotify`) watcher **only** while the file is actively open for Live-Edit. Handle atomic-save editors (rename-over-target) by watching the parent cache directory and debouncing `Modify`/`Create`/`Rename` events.
4. **Pushback to Phone:**
   - Upload modified file via `action:0:sendRequest` including `opFilepath`, `uptStamp` (milliseconds), and `targetPath`.
   - Follow up with best-effort `sync.file.state` (`flag: "1"`).
   - Suppress duplicate "New on Phone" notifications for this path for **30 seconds**.
5. **Cache Pruning:** Automatically prune unwatched files in `live-edit/` older than **14 days**.

---

## 4. Recent Files Push (`file.recently.list` / `file.monitor`)

### ColorOS 17 Quirks (Verified on OPPO Find X8 `PKB110`)
- ColorOS 17 **may omit `sessionId`** on incoming `file.monitor` push frames. Match by `api == "file.monitor"` even when `sessionId` is absent.
- `result.file` may arrive as a **single JSON object** (in addition to `result.files` array format).
- Events arrive as a **two-frame pair** per new photo/file:
  1. **`notify: 1` (Thumbnail Frame):** Contains `thumbnailData` as an array of **signed `i8` bytes** (encoding a WebP image: `RIFF....WEBP`).
     - Convert each signed `i8` to `u8` (`b as u8`), hold in a short-lived staging map (~15 seconds), and **do not** emit an empty notification yet.
  2. **`notify: 6` (Metadata Frame):** Contains `fileName`, `fileFormat`, `filePath`, `fileSize`, `lastModifyDate`, `fileType`.
     - Pair with the staged thumbnail (if available), transcode WebP → temporary PNG in `$XDG_CACHE_HOME/oplus-ultra/notify-thumbs/` (auto-prune: max ~50 files / 7 days).
     - Emit D-Bus notification (`org.freedesktop.Notifications`) with `Hint::ImagePath` pointing to the PNG and actions: **Copy**, **Open**, **Download**.
     - **`Copy` action:** Downloads original image via OShare, converts to PNG using `ffmpeg` (if needed), and writes `image/png` directly to Wayland clipboard.
  3. **`notify: 4` (File Deleted):** Ignore silently.
- **Deduplication:** Suppress duplicate notifications for the same `(filePath, lastModifyDate)` within **60 seconds**.

---

## 5. GUI File Browser UX Requirements (Phase 4 Reference)
- Native `GtkPopoverMenu` right-click context menu in both **Grid** and **List** views:
  - **Copy Image** (and **Copy Cover Photo** on Albums list)
  - **Open & Auto-Sync** (triggers Live-Edit)
  - **Download**
- Floating **New on Phone** banner/toast card with quick action buttons mirroring the Recent Files push.
