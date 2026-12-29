# 02 — SCP Handshake, Panta Data Channel & Connection State Machine

> Clean-room protocol specification for `oplus-ultra`.

---

## 1. SCP (Secure Connection Protocol) over TCP

### 1.1 Wire Frame (12-Byte Header + Payload)

```text
Offset  Size  Field
0       1     raw0         = 0x40
1       1     raw1         = 0x30 | flags_lo4
2       2     payload_len  = u16 BE (excludes 12-byte header)
4       2     flags        = u16 BE
6       2     reserved     = u16 BE
8       4     tail         = 7b 08 <varint 2349> (fixed 4-byte marker)
12      N     payload      = protobuf ScpWrapData
```

`raw1` low nibble bitmask:
- `0x01`: business channel
- `0x04`: response
- `0x08`: encrypted

Typical `raw1` values: `0x30`, `0x34`, `0x38`, `0x39`, `0x3c`, `0x3d`.

### 1.2 `ScpWrapData` Protobuf & Message Types

```protobuf
message ScpWrapData {
  int32 msg_type = 1;
  bytes data = 2;
}
```

| `msg_type` | Name | Summary |
| ---: | --- | --- |
| `0` | `Hello` | `f1: int32 sequence_no`, `f2: string service_name` (`active_connection`), `f3: string namespace` (`com.heytap.accessory`), `f4: string channel`, `f5: string extra` |
| `1` | `Sync` | `f1: string device_name`, `f2: int32 key_type` (bitmask: `1`=UKEY2, `2`=OOBKEY, `3`=both; echo on server), `f3: bytes custom_data` (optional protobuf; omit if unused), `f4: int32 device_type`, `f5: int32 sync_flag` (`1`), `f6: string model_id` (6-char ID, e.g. `"000001"`), `f7: int32 link_type` (`1` = WLAN, `2` = CLOUD) |
| `2` | `SyncSecure` | Encrypted exchange of `f1: string device_id` (uppercase hex), `f2: bytes ksc` (16 B), `f3: bytes ksc_alias` (6 B) |
| `3` | `Ukey2Init` | Direct `Ukey2Message` (`f1: int32 message_type` `ClientInit=2`/`ServerInit=3`/`Alert=1`, `f2: bytes message_data`); `Ukey2ClientInit` (`f1: int32 version`, `f2: bytes random`, `f3: repeated CipherCommitment` with `P256_SHA512=100`, `f4: string next_protocol`) |
| `4` | `Ukey2Finished` | Direct `Ukey2Message` (`f1: int32 message_type=4`, `f2: bytes message_data`); `Ukey2ClientFinished` (`f1: bytes public_key` with non-negative two's-complement P-256 `x`/`y`, `f2: bytes iv_spec` — first 12 B = AES-256-GCM nonce) |
| `7` | `Disconnect` | Graceful disconnect reason |
| `65535` | `Error` | `f1: int32 failed_msg_type`, `f2: int32 code` (e.g., `2502` = parse/wire error, `2516` = user rejected), `f3: string message` |

### 1.3 UKEY2 Key Derivation & SCP Encryption
- When PC initiates UKEY2, `next_protocol` **must** be `"AES_256_CBC-HMAC_SHA256"`.
- Channel key derivation (HKDF-SHA256):
  ```text
  prk = HKDF-SHA256(
      ikm  = SHA-256(ecdh_shared_secret),
      salt = b"UKEY2 v1 next",
      info = raw_client_init_bytes || raw_server_init_bytes,
  )
  scp_key = HKDF-SHA256(
      ikm  = prk,
      salt = SHA-256(b"D2D"),
      info = b"client",
      len  = 32,
  )
  ```
- Cipher: **AES-256-GCM** (empty AAD, 16-byte tag appended), 12-byte nonce = `ClientFinished.field2[0..12]`.
- **Security invariant:** Commit the 16-byte `KSC` **only** after UKEY2 completes and encrypted `SyncSecure` decrypts cleanly. Reject plaintext or pre-handshake `SyncSecure`.
- **Business interaction:** Following `SyncSecure`, peer sends encrypted `interact hello` / `reconnect interact hello`; PC replies encrypted `accept`. Phone then closes the SCP control socket and connects to the PC's Panta data port.

---

## 2. Panta Data Channel

All Panta frames use `u16 BE body_len + body` framing (`body_len` excludes the 2-byte length prefix).

### 2.1 EPI Offer / Answer
- PC sends Offer (`body[0] = 0x01`, 109 bytes); peer replies Answer (`body[0] = 0x02`, ~104 bytes; may have 2 trailing bytes after `tlvCount` TLVs—ignore after parsing `tlvCount`).
- Layout: `msgType(1) + const(2) + endpointId(36, "OAFP_M...", process-wide OnceLock) + flags(1, 0x20) + tlvCount(1, 0x0d) + TLVs`.
- Key TLVs: `apdu(1)=0x00100000`, `ssdu(2)=0xfffb`, `max_session(3)=0x03fe`, `sl_timeout(4)=0x2710`, `tl_window(5)=0x000a`, `product(6)`, `manufacturer(7)`, `friendlyName(8)`, `device_category(10: 0x06=PC, 0x0a=Tablet)`, `compression(11)=0x02`, `profile_count(12)`, `multichannel(13)=0x01`, `opaque(14)`.
- **Demux Hazard:** An encrypted business frame's 2-byte OAF transport header can start with `0x02` (e.g., session `140` encodes as `02 30`). Once EPI completes, dispatch by checking confirmed session IDs and transport flags **before** matching `0x02` as EPI.

### 2.2 KSC Mutual Authentication (`0x10` / `0x11` / `0x12`)
Exact frame length validation is mandatory:

| Type | Direction | Exact Len | Fields |
| --- | --- | ---: | --- |
| `0x10` | Peer → PC | 38 B | `type(1), platform(1), client_rc2(8), client_fc(u64 BE), client_mac(8), device_id(6), alias(6)` |
| `0x11` | PC → Peer | 27 B | `type(1), platform(1), reserved(1), server_rc2(8 ASCII digits), server_time(u64 BE), server_mac(8)` |
| `0x12` | Peer → PC | 11 B | `type(1), platform(1), reserved(1), confirm_mac(8)` |

MAC formulas (first 8 bytes of `HMAC-SHA512(KSC, ...)`; note `u64` inputs are **little-endian** in HMAC):
```text
request_mac  = HMAC-SHA512(KSC, client_rc2 || LE64(client_fc))[0..8]
response_mac = HMAC-SHA512(KSC, client_rc2 || server_rc2 || LE64(server_time))[0..8]
confirm_mac  = HMAC-SHA512(KSC, server_rc2 || LE64(client_fc))[0..8]
```

> Normalize `device_id` hex casing (uppercase in SCP `SyncSecure`, lowercase in `0x10` frame) before table lookup.

### 2.3 Profile, Agent Registration & OAF Sessions
- `0x0008 sub=0x01`: Advertise profiles:
  - `system:filetransfer` (channel 0)
  - `system:streamtransfer` (channel 2)
  - `app:unite.oplus.onet` (DataBus / Cast / Clipboard / Notifications)
  - `app:oshare.win.agent` (OShare File Transfer)
- `0x0008 sub=0x02`: Register 2-byte agent handles. Dynamically learn peer's `unite` and `oshare` handles from peer's `0x0008 sub=02`.
- `0x0010`: Multi-channel port negotiation (`type(1) + status(1) + "port;"`).
- `0x0004`: OAF session lifecycle:
  - `sub=0x01` Request: `00 04 01 | acceptorId(u16 BE) | initiatorId(u16 BE) | profile("...;") | infoCount(u16 BE) | [sessionId(u16 BE), channelId(u16 BE), qos(3B)]`
  - `sub=0x02` Confirm: `00 04 02 | acceptorId(u16 BE) | initiatorId(u16 BE) | profile("...;") | status(u8, 0=OK) | count(u16 BE) | sessionId[]`
  - `sub=0x05` (bind) and `sub=0x06` (auth data) carry no session list.
- **Session ID Allocation:** Randomly allocate `sessionId` in `32..=1023` per connection (`0..=31` are reserved and rejected with `status=3`). Retry up to 3 times on rejection. Confirmed sessions are bidirectional; receiver must accept all locally confirmed and peer-announced session IDs.

---

## 3. Explicit Connection State Machine & ColorOS 17 DBR Quirk

To eliminate handshake race conditions (especially early Cast clicks on ColorOS 17), `daemon` models each peer connection with an explicit state machine:

```text
Disconnected ──(SDP / BLE / USB)──▶ Discovering
     ▲                                   │
     │                            (SCP / TCP dial)
     │                                   ▼
     ├──────────────────────────── Handshaking
     │                        (SCP + UKEY2 + SyncSecure
     │                         + EPI + 0x10/11/12 + OAF 0x0004)
     │                                   │
     │                        (unite session confirmed)
     │                                   ▼
     ├───────────────────────────── DbrPending
     │                        (Wait ~350ms for peer DBR HELLO;
     │                         if absent OR Cast requested on-demand,
     │                         proactively send DBR handshake once:
     │                         link_info + pcAbility + clipboard)
     │                                   │
     │                        (DBR ready / acknowledged)
     │                                   ▼
     └────(last Panta channel)─────── Ready
               closed
```

### ColorOS 17 `DBR HELLO` Quirk (Verified on OPPO Find X8 `PKB110`)
- ColorOS 17 frequently **does not proactively send `DBR HELLO`** immediately after `app:unite.oplus.onet` session confirmation.
- If the user clicks **Cast** before the DataBus is initialized, the data channel reports not-ready.
- **Mitigation in `DbrPending`:**
  1. Schedule a single one-shot timer (`300–400ms`, default `350ms`) after unite session confirmation.
  2. Guard with a per-session atomic/boolean flag (`dbr_handshake_sent`) to prevent duplicate handshakes.
  3. On timer expiry (or immediately if GUI triggers an on-demand Cast/action request), transmit the proactive DBR bootstrap sequence (`link_info`, `pcAbility`, `clipboard` state).
  4. Provide an async `wait_for_dbr_ready(timeout)` barrier so on-demand GUI requests seamlessly wait for transition `DbrPending → Ready` instead of failing early.
- **Online Liveness:** Device online state is strictly tied to active Panta data channels. Closing SCP after `SyncSecure` is normal and must **not** transition the peer to `Disconnected`.
