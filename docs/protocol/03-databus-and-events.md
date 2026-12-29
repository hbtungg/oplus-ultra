# 03 — DataBus (DBRouter), Encryption & Business Events

> Clean-room protocol specification for `oplus-ultra`, verified on **OPPO Find X8 (`PKB110`, ColorOS 17)**.

---

## 1. DBRouter Framing & AES-128-GCM Encryption

### 1.1 OAF 2-Byte Transport Header
```text
wire[0] = ((sid >> 6) & 0x0f) | (hasControlHeader << 4) | (version << 5)
wire[1] = ((sid & 0x3f) << 2) | control
```

### 1.2 Plaintext DBR Frame (61-Byte Header + UTF-8 JSON)

| Offset | Size | Field |
| ---: | ---: | --- |
| `0` | `2` | OAF transport header (10-bit `sessionId`) |
| `2` | `1` | DBR flags (`0x00` for plaintext) |
| `3` | `6` | Sender device ID (6 bytes) |
| `9` | `8` | `delivery_seq` (`u64 BE`) — **strictly monotonic per frame**; reusing a value causes silent replay-drop |
| `17` | `6` | Sender device ID (6 bytes) |
| `23` | `6` | Peer device ID (6 bytes) |
| `29` | `32` | Route block (`route[0]` typically `0x52` or `0x2a`) |
| `61` | `N` | Plaintext DBS JSON envelope |

### 1.3 Encrypted Business Frame
Layout: `transport(2 B) + flags(1 B, bit 0x04 set) + enc_seq(8 B, frame[3..11]) + ciphertext_and_16B_tag(frame[11..])`.

Key schedule per frame:
```text
digest = HMAC-SHA512(KSC, client_rc2 || server_rc2 || frame[3..11])
key    = digest[0..16]   # AES-128-GCM key
iv     = digest[16..28]  # 12-byte nonce
aad    = digest[28..48]  # 20-byte AAD
```

Decrypting yields the inner DBR header + UTF-8 JSON envelope. When scanning for the JSON envelope boundary inside decrypted payloads, validate a complete outer JSON object so binary prefix bytes containing `0x7b` (`{`) do not misalign parsing.

### 1.4 DBS Envelope Schema

```json
{
  "dbs_msg_topic": {
    "dbs_topic_name": "Oplus_MacConnect",
    "dbs_topic_tag": 0
  },
  "dbs_msg_type": "msg_normal_topic_data",
  "dbs_msg_encrypt": 0,
  "dbs_msg_payload": "{\"key\":\"...\",\"value\":{...}}"
}
```

Note: `dbs_msg_payload` is typically a JSON-encoded string containing the inner topic payload.

---

## 2. Clipboard (`Oplus_MacConnect`)

- **Topics & Keys:**
  - `Oplus_MacConnect.switchStatus` — synchronizes feature toggle states (`Notice_ClipBoard`, `Notice_CrossDevice`, etc.).
  - `Oplus_MacConnect.clipboard_state_first_time` — initial capability handshake (version `1200` / `1000`).
  - `Oplus_MacConnect.clipboard_data` — bidirectional **text-only** JSON payload (version `"1000"`).
- **Text Payload Structure:**
  ```json
  {
    "key": "clipboard_data",
    "version": "1000",
    "data": {
      "text": {
        "content": "Copied text from phone"
      }
    }
  }
  ```
- **Native Wayland Integration & Anti-Echo:**
  - Uses Wayland `ext-data-control-v1` / `zwlr_data_control_manager_v1` directly (no X11 fallback).
  - Daemon computes a short-lived hash/fingerprint of the last remote text written to Wayland clipboard and suppresses re-broadcasting identical content back to the phone.

---

## 3. Notifications, Smart OTP, Calls & App Relay

### 3.1 Notification Subscription
- Subscribe to `Oplus_HeySynergy_PcConnect_SyncNotification_Publisher`.
- Activate phone push by sending 3 bootstrap messages on `Oplus_HeySynergy_PcConnect_SyncNotification_Subscriber` in order: `Delete` → `Add` → `Error`.
- Incoming events:
  - `HeySynergy_Notification_Add`: extracts `notification.key`, `contractedChild.contractedTitle`, `contractedChild.contractedContent`, and optional `headerView.smallIconByteStr` (Base64 PNG).
  - `HeySynergy_Notification_Delete`: cancels pending coalesced notifications for `notification.key`.
- Coalesce rapid updates per `notification.key` within a 3-second window.

### 3.2 Smart OTP Extraction
Triggered on explicit `VerificationCode` events **and** on `HeySynergy_Notification_Add` bodies matching OTP heuristics:
- **Code Pattern:** 4–8 consecutive digits (`\b\d{4,8}\b`).
- **Context Keywords (case-insensitive):**
  - Vietnamese: `mã xác`, `xác thực`, `mã bảo mật`, `mã otp`
  - English: `otp`, `verification`, `passcode`, `security code`
  - Chinese: `验证码`
- **False-Positive Rejection:** Exclude date formats (`2026-12-28`, `28/12/2026`), timestamps (`16:06:32`), currency amounts, and phone numbers (`09xx`, `+84`, `10+` digit sequences, hyphenated phone patterns).
- **Linux D-Bus Presentation (`org.freedesktop.Notifications` via `zbus`):**
  - Action button: `Copy <code>` (`ActionInvoked` writes `<code>` directly to Wayland clipboard).

### 3.3 Incoming Call (`incallui_info`)
- Dispatches a D-Bus notification with `Hint::Urgency(Critical)` (value `2`).
- Includes caller name/number and action button **Copy Number**.

### 3.4 App Relay & Material Flow (`Notice_AppRelay` / `Notice_MaterialFlow`)
- Extracts shared URL / deep link and title.
- Dispatches a D-Bus notification with two actions:
  - **Open** — invokes `xdg-desktop-portal` `OpenURI` (fallback `xdg-open`).
  - **Copy Link** — writes URL to Wayland clipboard.
