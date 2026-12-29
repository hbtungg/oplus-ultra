//! Screen Mirroring (Cast) signaling (`Oplus_Cast`), ODMF TCP framing & ECDH/AES-256-GCM
//! encryption, UDP time sync, WebRTC SDP normalization, and UIBC binary input encoding.

use crate::{ProtoError, Result};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use p256::PublicKey;
use p256::ecdh::EphemeralSecret;
use p256::elliptic_curve::sec1::ToEncodedPoint;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

pub const TOPIC_OPLUS_CAST: &str = "Oplus_Cast";
pub const ODMF_ENCRYPTED_MAGIC: u8 = 0x01;
pub const ODMF_AAD_LEN: usize = 13;
pub const ODMF_IV_LEN: usize = 12;
pub const ODMF_TAG_LEN: usize = 16;
pub const MAX_ODMF_FRAME_LEN: usize = u16::MAX as usize;

pub const UIBC_PREFIX: [u8; 4] = [0x81, 0x03, 0x01, 0x07];
pub const UIBC_CATEGORY_KEY: u8 = 0;
pub const UIBC_CATEGORY_TOUCH: u8 = 2;
pub const UIBC_CATEGORY_SCROLL: u8 = 3;
pub const UIBC_KEY_WIRE_LEN: usize = 28;
pub const UIBC_TOUCH_WIRE_LEN: usize = 42;
pub const UIBC_SCROLL_WIRE_LEN: usize = 39;

/// Lock-screen virtual display ID when `SyncLockStatus` reports `Lock_Status: "1"`.
pub const LOCK_SCREEN_DISPLAY_ID: u32 = 996;
/// Android wake keycode allowed on locked screen.
pub const WAKE_KEYCODE: u32 = 338;

/// Cast audio routing (`pc_devicetype_supportodmf.audioPath`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum CastAudioPath {
    /// Play audio on Linux PC (`audioPath = 0`).
    Pc = 0,
    /// Keep audio on phone (`audioPath = 1`).
    Phone = 1,
}

impl CastAudioPath {
    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Target quality / bitrate preset for `send_image_quality`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CastQualityPreset {
    Smooth,
    Balanced,
    High,
    Ultra,
}

impl CastQualityPreset {
    pub fn quality_code(self) -> u8 {
        match self {
            Self::Smooth => 0,
            Self::Balanced => 1,
            Self::High => 2,
            Self::Ultra => 3,
        }
    }

    pub fn target_bitrate_kbps(self) -> u32 {
        match self {
            Self::Smooth => 3_000,
            Self::Balanced => 6_000,
            Self::High => 10_000,
            Self::Ultra => 16_000,
        }
    }
}

/// Dual ODMF peer role derived from `PairRequest.local_transportbus_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OdmfPeerRole {
    Video,
    Audio,
}

/// Classify ODMF peer role by `local_transportbus_id`:
/// 13 chars starting with `"0000"` -> `Audio`, otherwise `Video`.
pub fn classify_odmf_peer_role(local_transportbus_id: &str) -> OdmfPeerRole {
    if local_transportbus_id.len() == 13 && local_transportbus_id.starts_with("0000") {
        OdmfPeerRole::Audio
    } else {
        OdmfPeerRole::Video
    }
}

// ---------------------------------------------------------------------------
// 1. Panta `Oplus_Cast` Signaling Builders & Lock Status Parser
// ---------------------------------------------------------------------------

/// 26-byte ASN.1 SubjectPublicKeyInfo DER header for uncompressed P-256 (`secp256r1`) public keys.
const P256_SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

fn build_cast_envelope(command: &str, body: String) -> Value {
    let message = json!({
        "client_id": -1,
        "msg_body": body,
        "msg_cmd": command,
        "msg_type": 0,
        "msg_value": 0,
    });
    let payload = json!({
        "key": "cast_ability_sync",
        "value": message.to_string(),
    })
    .to_string();
    let dbs = crate::databus::topic_data_json(TOPIC_OPLUS_CAST, &payload);
    serde_json::from_str(&dbs).expect("valid Oplus_Cast DataBus envelope")
}

/// Build the `odmf_auth_info` JSON object advertised inside `rsp_odmf_key`.
pub fn build_odmf_auth_info(identity_id: &[u8; 8], pubkey_sec1: &[u8]) -> Value {
    let mut spki_der = Vec::with_capacity(P256_SPKI_PREFIX.len() + pubkey_sec1.len());
    spki_der.extend_from_slice(&P256_SPKI_PREFIX);
    spki_der.extend_from_slice(pubkey_sec1);
    json!({
        "auth_version": 1,
        "id": B64.encode(identity_id),
        "public_key": B64.encode(&spki_der),
        "timestamp": "28703",
    })
}

/// Publish local LAN IP, ephemeral ODMF TCP port, and ephemeral P-256 SPKI auth info.
pub fn build_rsp_odmf_key(
    local_ip: &str,
    odmf_port: u16,
    identity_id: &[u8; 8],
    pubkey_sec1: &[u8],
) -> Value {
    let auth_info = build_odmf_auth_info(identity_id, pubkey_sec1);
    build_cast_envelope(
        "rsp_odmf_key",
        json!({
            "client_id": 1,
            "odmf_auth_info": auth_info.to_string(),
            "port": odmf_port,
            "privacyProtect": false,
            "server_ip": local_ip,
        })
        .to_string(),
    )
}

/// Announce PC device support for ODMF and requested audio routing (`0` = PC, `1` = phone).
pub fn build_pc_devicetype_supportodmf(audio_path: CastAudioPath) -> Value {
    build_cast_envelope(
        "pc_devicetype_supportodmf",
        json!({
            "audioPath": audio_path.as_u8(),
            "castComponent": "",
            "castMode": 0,
            "device_type": "Win",
            "mirageFrom": 1,
            "notifyKey": "",
            "pc_support_odmf": true,
        })
        .to_string(),
    )
}

/// Send target image quality / bitrate preset.
pub fn build_send_image_quality(preset: CastQualityPreset) -> Value {
    let code = match preset {
        CastQualityPreset::Smooth => "2",
        CastQualityPreset::Balanced => "1",
        CastQualityPreset::High | CastQualityPreset::Ultra => "0",
    };
    build_cast_envelope("send_image_quality", code.to_string())
}

/// Notify phone whether the Cast viewport is currently in the foreground.
pub fn build_send_is_front_scene(is_front: bool) -> Value {
    build_cast_envelope(
        "send_is_front_scene",
        if is_front { "0" } else { "1" }.to_string(),
    )
}

/// Notify phone to tear down the active Screen Cast session.
pub fn build_screen_cast_disconnect(_reason: &str) -> Value {
    build_cast_envelope(
        "screen_cast_disconnect",
        json!({
            "deviceType": "Win",
            "screenNumber": 0,
        })
        .to_string(),
    )
}

/// Parse `SyncLockStatus` payload from `Oplus_Cast` or DataBus JSON.
/// Returns `Some(true)` when `Lock_Status` is `"1"` (locked), `Some(false)` when `"0"`.
pub fn parse_sync_lock_status(raw_json: &str) -> Option<bool> {
    let v: Value = serde_json::from_str(raw_json).ok()?;
    let status = v
        .get("Lock_Status")
        .or_else(|| v.pointer("/payload/Lock_Status"))
        .or_else(|| v.pointer("/SyncLockStatus/Lock_Status"))?;
    match status {
        Value::String(s) => match s.as_str() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        },
        Value::Number(n) => n.as_u64().map(|x| x == 1),
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

/// Resolve the effective UIBC `displayId` given current phone lock status.
pub fn resolve_uibc_display_id(default_display_id: u32, phone_locked: bool) -> u32 {
    if phone_locked {
        LOCK_SCREEN_DISPLAY_ID
    } else {
        default_display_id
    }
}

// ---------------------------------------------------------------------------
// 2. ODMF TCP Framing (`u16 BE length + body`), ECDH Raw 32B Key & Control Codec
// ---------------------------------------------------------------------------

/// Encode an ODMF TCP frame: `u16 BE length + body`.
pub fn encode_odmf_tcp_frame(body: &[u8]) -> Result<Vec<u8>> {
    if body.len() > MAX_ODMF_FRAME_LEN {
        return Err(ProtoError::InvalidField {
            field: "odmf_frame_len",
            detail: format!("body {} exceeds u16::MAX", body.len()),
        });
    }
    let mut out = Vec::with_capacity(2 + body.len());
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

/// Decode one `u16 BE length + body` frame from `buf`, returning `(body, consumed_bytes)`.
pub fn decode_odmf_tcp_frame(buf: &[u8]) -> Result<Option<(&[u8], usize)>> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let body_len = u16::from_be_bytes([buf[0], buf[1]]) as usize;
    if buf.len() < 2 + body_len {
        return Ok(None);
    }
    Ok(Some((&buf[2..2 + body_len], 2 + body_len)))
}

/// Ephemeral P-256 keypair for a single Cast ODMF session.
pub struct OdmfEcdhKeypair {
    secret: EphemeralSecret,
    public_sec1: Vec<u8>,
}

impl OdmfEcdhKeypair {
    pub fn generate() -> Self {
        let secret = EphemeralSecret::random(&mut rand::rngs::OsRng);
        let public_sec1 = PublicKey::from(&secret)
            .to_encoded_point(false)
            .as_bytes()
            .to_vec();
        Self {
            secret,
            public_sec1,
        }
    }

    /// Uncompressed 65-byte SEC1 public key (`0x04 || X || Y`).
    pub fn public_key_sec1(&self) -> &[u8] {
        &self.public_sec1
    }

    /// Compute the **raw 32-byte P-256 ECDH shared secret** directly as AES-256-GCM key
    /// (no SHA-256 or HKDF per ODMF protocol specification).
    pub fn derive_raw_aes_key(&self, peer_pub_sec1: &[u8]) -> Result<[u8; 32]> {
        let peer_pk = PublicKey::from_sec1_bytes(peer_pub_sec1).map_err(|e| {
            ProtoError::InvalidField {
                field: "peer_public_key",
                detail: format!("invalid P-256 SEC1 key: {e}"),
            }
        })?;
        let shared = self.secret.diffie_hellman(&peer_pk);
        let raw = shared.raw_secret_bytes();
        let mut key = [0u8; 32];
        key.copy_from_slice(&raw[..]);
        Ok(key)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OdmfAuthRequest {
    pub identity_id: String,
    pub public_key_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OdmfAuthResponse {
    /// Hex-encoded `12B IV || AES-256-GCM(auth_key, identity_id_utf8) || 16B tag`.
    pub auth_info: String,
    pub peer_public_key_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OdmfAuthSuccess {
    /// Hex-encoded `12B IV || AES-256-GCM(auth_key, transport_key_32b) || 16B tag`.
    pub encrypted_transport_key: String,
}

/// Verify phone's `OdmfAuthResponse.auth_info` against the raw 32-byte ECDH key and expected
/// pre-announced `identity_id`, then encrypt a freshly generated 32-byte transport key for
/// `AuthSuccess`.
pub fn verify_odmf_auth_and_issue_transport_key(
    ecdh_key: &[u8; 32],
    expected_identity_id: &str,
    auth_info_hex: &str,
) -> Result<([u8; 32], OdmfAuthSuccess)> {
    let raw = decode_hex(auth_info_hex)?;
    if raw.len() < ODMF_IV_LEN + ODMF_TAG_LEN {
        return Err(ProtoError::MalformedFrame(format!(
            "auth_info truncated: need >= {}, got {}",
            ODMF_IV_LEN + ODMF_TAG_LEN,
            raw.len()
        )));
    }
    let (iv_slice, ct) = raw.split_at(ODMF_IV_LEN);
    let iv: [u8; ODMF_IV_LEN] = iv_slice.try_into().expect("iv len");
    let cipher = Aes256Gcm::new_from_slice(ecdh_key).map_err(|e| ProtoError::InvalidField {
        field: "ecdh_key",
        detail: e.to_string(),
    })?;
    let pt = cipher
        .decrypt(&Nonce::from(iv), ct)
        .map_err(|_| ProtoError::InvalidField {
            field: "auth_info",
            detail: "AES-256-GCM tag verification failed".into(),
        })?;
    let got_id = String::from_utf8(pt).map_err(|_| ProtoError::InvalidField {
        field: "auth_info",
        detail: "decrypted identity_id is not UTF-8".into(),
    })?;
    if got_id != expected_identity_id {
        return Err(ProtoError::InvalidField {
            field: "identity_id",
            detail: format!("expected {expected_identity_id}, got {got_id}"),
        });
    }

    let mut transport_key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut transport_key);
    let mut out_iv = [0u8; ODMF_IV_LEN];
    rand::rngs::OsRng.fill_bytes(&mut out_iv);
    let ct_key = cipher
        .encrypt(&Nonce::from(out_iv), transport_key.as_slice())
        .map_err(|e| ProtoError::InvalidField {
            field: "transport_key",
            detail: e.to_string(),
        })?;
    let mut blob = Vec::with_capacity(ODMF_IV_LEN + ct_key.len());
    blob.extend_from_slice(&out_iv);
    blob.extend_from_slice(&ct_key);
    Ok((
        transport_key,
        OdmfAuthSuccess {
            encrypted_transport_key: encode_hex_upper(&blob),
        },
    ))
}

/// Returns `true` if `body` starts with the ODMF encrypted control frame marker `0x01`.
pub fn is_encrypted_odmf_frame(body: &[u8]) -> bool {
    body.first().copied() == Some(ODMF_ENCRYPTED_MAGIC)
}

/// Encrypt an ODMF control frame:
/// `0x01 || 13B AAD (ASCII ms timestamp) || 12B IV || AES-256-GCM ciphertext || 16B tag`.
pub fn encrypt_odmf_control_frame(
    transport_key: &[u8; 32],
    timestamp_ms: u64,
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let aad_str = format!("{timestamp_ms:013}");
    let aad = &aad_str.as_bytes()[aad_str.len() - ODMF_AAD_LEN..];
    let mut iv = [0u8; ODMF_IV_LEN];
    rand::rngs::OsRng.fill_bytes(&mut iv);

    let cipher =
        Aes256Gcm::new_from_slice(transport_key).map_err(|e| ProtoError::InvalidField {
            field: "transport_key",
            detail: e.to_string(),
        })?;
    let ct = cipher
        .encrypt(
            &Nonce::from(iv),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|e| ProtoError::InvalidField {
            field: "odmf_control",
            detail: e.to_string(),
        })?;

    let mut out = Vec::with_capacity(1 + ODMF_AAD_LEN + ODMF_IV_LEN + ct.len());
    out.push(ODMF_ENCRYPTED_MAGIC);
    out.extend_from_slice(aad);
    out.extend_from_slice(&iv);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Decrypt an ODMF encrypted control frame, returning `(aad_timestamp_ascii, plaintext)`.
pub fn decrypt_odmf_control_frame(
    transport_key: &[u8; 32],
    frame: &[u8],
) -> Result<(String, Vec<u8>)> {
    let min_len = 1 + ODMF_AAD_LEN + ODMF_IV_LEN + ODMF_TAG_LEN;
    if frame.len() < min_len {
        return Err(ProtoError::MalformedFrame(format!(
            "odmf control frame truncated: need >= {min_len}, got {}",
            frame.len()
        )));
    }
    if frame[0] != ODMF_ENCRYPTED_MAGIC {
        return Err(ProtoError::InvalidField {
            field: "odmf_magic",
            detail: format!("expected 0x01, got 0x{:02x}", frame[0]),
        });
    }
    let aad = &frame[1..1 + ODMF_AAD_LEN];
    let iv: [u8; ODMF_IV_LEN] = frame[1 + ODMF_AAD_LEN..1 + ODMF_AAD_LEN + ODMF_IV_LEN]
        .try_into()
        .expect("iv len");
    let ct = &frame[1 + ODMF_AAD_LEN + ODMF_IV_LEN..];

    let cipher =
        Aes256Gcm::new_from_slice(transport_key).map_err(|e| ProtoError::InvalidField {
            field: "transport_key",
            detail: e.to_string(),
        })?;
    let pt = cipher
        .decrypt(&Nonce::from(iv), Payload { msg: ct, aad })
        .map_err(|_| ProtoError::InvalidField {
            field: "odmf_control",
            detail: "AES-256-GCM decryption failed".into(),
        })?;
    let aad_str = String::from_utf8_lossy(aad).into_owned();
    Ok((aad_str, pt))
}

/// Enforce post-auth security rule: reject plaintext SDP/ICE control frames after auth completes.
pub fn validate_post_auth_control_frame(is_encrypted: bool, payload: &Value) -> Result<()> {
    if is_encrypted {
        return Ok(());
    }
    let msg_type = payload
        .get("type")
        .or_else(|| payload.get("action"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let lower = msg_type.to_ascii_lowercase();
    if lower.contains("sdp")
        || lower.contains("offer")
        || lower.contains("answer")
        || lower.contains("ice")
        || lower.contains("candidate")
    {
        return Err(ProtoError::InvalidField {
            field: "odmf_control",
            detail: format!("plaintext SDP/ICE message '{msg_type}' rejected after auth"),
        });
    }
    Ok(())
}

/// Build plaintext `PairSuccess` echoing `remote_transportbus_id`.
pub fn build_pair_success(remote_transportbus_id: &str) -> Value {
    json!({
        "type": "PairSuccess",
        "remote_transportbus_id": remote_transportbus_id,
    })
}

/// Build heartbeat `pong` mirroring the encryption state of the incoming `ping`.
pub fn build_heartbeat_pong(
    transport_key: Option<&[u8; 32]>,
    incoming_was_encrypted: bool,
    timestamp_ms: u64,
) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(&json!({
        "type": "pong",
        "timestamp": timestamp_ms,
    }))
    .map_err(|e| ProtoError::InvalidField {
        field: "pong",
        detail: e.to_string(),
    })?;
    if incoming_was_encrypted {
        let key = transport_key.ok_or_else(|| ProtoError::InvalidField {
            field: "transport_key",
            detail: "encrypted ping received without transport key".into(),
        })?;
        encrypt_odmf_control_frame(key, timestamp_ms, &body)
    } else {
        Ok(body)
    }
}

/// Build UDP Time Sync response JSON:
/// `{"client_request_time": <u64>, "server_response_time": <u64>}`.
pub fn build_udp_time_sync_reply(client_request_time: u64, server_response_time: u64) -> Value {
    json!({
        "client_request_time": client_request_time,
        "server_response_time": server_response_time,
    })
}

// ---------------------------------------------------------------------------
// 3. WebRTC SDP Normalization & Dynamic Resize (`SET_PARAMETER`)
// ---------------------------------------------------------------------------

/// Normalize an outgoing WebRTC SDP offer:
/// - Set every `m=<media> <port> ...` port to `9`.
/// - Preserve all `a=mid:...` lines unchanged.
pub fn normalize_outgoing_sdp_offer(sdp: &str) -> String {
    let line_ending = if sdp.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = Vec::new();
    for line in sdp.lines() {
        if let Some(rest) = line.strip_prefix("m=") {
            let mut parts = rest.splitn(3, ' ');
            if let (Some(media), Some(_port), Some(tail)) =
                (parts.next(), parts.next(), parts.next())
            {
                out.push(format!("m={media} 9 {tail}"));
                continue;
            }
        }
        out.push(line.to_string());
    }
    let mut joined = out.join(line_ending);
    if sdp.ends_with('\n') {
        joined.push_str(line_ending);
    }
    joined
}

/// Build an ICE candidate inner JSON object containing `id` (`mid`) and `label` (`m-line` index).
pub fn build_ice_candidate_json(mid: &str, mline_index: u32, candidate: &str) -> Value {
    json!({
        "id": mid,
        "label": mline_index,
        "candidate": candidate,
    })
}

/// Build `SET_PARAMETER` dynamic resize payload with `height = 0` to preserve aspect ratio & rotation.
pub fn build_set_parameter_resize(width: u32, fps: u32) -> Value {
    json!({
        "type": "SET_PARAMETER",
        "width": width,
        "height": 0,
        "fps": fps,
    })
}

// ---------------------------------------------------------------------------
// 4. UIBC Binary Input Injection (`OdmfDataChannel`)
// ---------------------------------------------------------------------------

/// Android key action for UIBC Key events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum UibcKeyAction {
    Down = 0,
    Up = 1,
}

/// Android touch action for UIBC Touch events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum UibcTouchAction {
    Down = 0,
    Up = 1,
    Move = 2,
}

/// Built-in Cast window keyboard shortcuts mapped to Android keycodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastShortcut {
    /// `Alt+Left` -> Android Back (`KEYCODE_BACK = 4`).
    Back,
    /// `Alt+H` or `Ctrl+Home` -> Android Home (`KEYCODE_HOME = 3`).
    Home,
    /// `Alt+R` -> Android Recents (`KEYCODE_APP_SWITCH = 187`).
    Recents,
    /// `Ctrl+Up` -> Volume Up (`KEYCODE_VOLUME_UP = 24`).
    VolumeUp,
    /// `Ctrl+Down` -> Volume Down (`KEYCODE_VOLUME_DOWN = 25`).
    VolumeDown,
    /// `Ctrl+Shift+L` -> Power / Lock (`KEYCODE_POWER = 26`).
    PowerLock,
    /// Lock screen wake (`keyCode = 338`).
    Wake,
}

impl CastShortcut {
    pub fn android_keycode(self) -> u32 {
        match self {
            Self::Back => 4,
            Self::Home => 3,
            Self::Recents => 187,
            Self::VolumeUp => 24,
            Self::VolumeDown => 25,
            Self::PowerLock => 26,
            Self::Wake => WAKE_KEYCODE,
        }
    }
}

/// Encode a UIBC Key payload (exact wire length: **28 bytes**):
/// `81 03 01 07 | cat(0) | action(1B) | keycode(u32 BE) | meta(u32 BE) | repeat(u16 BE) | displayId(u32 BE) | timestamp_ms(u64 BE)`.
pub fn encode_uibc_key(
    action: UibcKeyAction,
    keycode: u32,
    meta_state: u32,
    repeat: u16,
    display_id: u32,
    timestamp_ms: u64,
) -> [u8; UIBC_KEY_WIRE_LEN] {
    let mut buf = [0u8; UIBC_KEY_WIRE_LEN];
    buf[0..4].copy_from_slice(&UIBC_PREFIX);
    buf[4] = UIBC_CATEGORY_KEY;
    buf[5] = action as u8;
    buf[6..10].copy_from_slice(&keycode.to_be_bytes());
    buf[10..14].copy_from_slice(&meta_state.to_be_bytes());
    buf[14..16].copy_from_slice(&repeat.to_be_bytes());
    buf[16..20].copy_from_slice(&display_id.to_be_bytes());
    buf[20..28].copy_from_slice(&timestamp_ms.to_be_bytes());
    buf
}

/// Encode a UIBC Touch payload (exact wire length: **42 bytes**):
/// `81 03 01 07 | cat(2) | action(1B) | pointer_count(1B) | pointer_id(1B) | x(f32 BE) | y(f32 BE) | width(u32 BE) | height(u32 BE) | pressure(f32 BE) | reserved(u16 BE) | displayId(u32 BE) | timestamp_ms(u64 BE)`.
#[allow(clippy::too_many_arguments)]
pub fn encode_uibc_touch(
    action: UibcTouchAction,
    pointer_id: u8,
    x: f32,
    y: f32,
    width: u32,
    height: u32,
    pressure: f32,
    display_id: u32,
    timestamp_ms: u64,
) -> [u8; UIBC_TOUCH_WIRE_LEN] {
    let mut buf = [0u8; UIBC_TOUCH_WIRE_LEN];
    buf[0..4].copy_from_slice(&UIBC_PREFIX);
    buf[4] = UIBC_CATEGORY_TOUCH;
    buf[5] = action as u8;
    buf[6] = 1; // pointer_count
    buf[7] = pointer_id;
    buf[8..12].copy_from_slice(&x.to_be_bytes());
    buf[12..16].copy_from_slice(&y.to_be_bytes());
    buf[16..20].copy_from_slice(&width.to_be_bytes());
    buf[20..24].copy_from_slice(&height.to_be_bytes());
    buf[24..28].copy_from_slice(&pressure.to_be_bytes());
    buf[28..30].copy_from_slice(&0u16.to_be_bytes());
    buf[30..34].copy_from_slice(&display_id.to_be_bytes());
    buf[34..42].copy_from_slice(&timestamp_ms.to_be_bytes());
    buf
}

/// Encode a UIBC Scroll wheel payload (exact wire length: **39 bytes**):
/// `81 03 01 07 | cat(3) | x(f32 BE) | y(f32 BE) | vscroll(f32 BE) | hscroll(f32 BE) | width(u16 BE) | height(u16 BE) | flags(u16 BE) | displayId(u32 BE) | timestamp_ms(u64 BE)`.
#[allow(clippy::too_many_arguments)]
pub fn encode_uibc_scroll(
    x: f32,
    y: f32,
    vscroll: f32,
    hscroll: f32,
    width: u16,
    height: u16,
    display_id: u32,
    timestamp_ms: u64,
) -> [u8; UIBC_SCROLL_WIRE_LEN] {
    let mut buf = [0u8; UIBC_SCROLL_WIRE_LEN];
    buf[0..4].copy_from_slice(&UIBC_PREFIX);
    buf[4] = UIBC_CATEGORY_SCROLL;
    buf[5..9].copy_from_slice(&x.to_be_bytes());
    buf[9..13].copy_from_slice(&y.to_be_bytes());
    buf[13..17].copy_from_slice(&vscroll.to_be_bytes());
    buf[17..21].copy_from_slice(&hscroll.to_be_bytes());
    buf[21..23].copy_from_slice(&width.to_be_bytes());
    buf[23..25].copy_from_slice(&height.to_be_bytes());
    buf[25..27].copy_from_slice(&0u16.to_be_bytes());
    buf[27..31].copy_from_slice(&display_id.to_be_bytes());
    buf[31..39].copy_from_slice(&timestamp_ms.to_be_bytes());
    buf
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn encode_hex_upper(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02X}");
    }
    s
}

pub fn decode_hex(hex: &str) -> Result<Vec<u8>> {
    let clean = hex.trim();
    if !clean.len().is_multiple_of(2) {
        return Err(ProtoError::InvalidField {
            field: "hex",
            detail: "odd hex length".into(),
        });
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    for chunk in clean.as_bytes().as_chunks::<2>().0 {
        let s = std::str::from_utf8(chunk).map_err(|_| ProtoError::InvalidField {
            field: "hex",
            detail: "non-ASCII hex".into(),
        })?;
        let b = u8::from_str_radix(s, 16).map_err(|_| ProtoError::InvalidField {
            field: "hex",
            detail: format!("invalid hex byte '{s}'"),
        })?;
        out.push(b);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_role_classification_rules() {
        assert_eq!(
            classify_odmf_peer_role("0000123456789"),
            OdmfPeerRole::Audio
        );
        assert_eq!(classify_odmf_peer_role("000012345678"), OdmfPeerRole::Video);
        assert_eq!(
            classify_odmf_peer_role("0001123456789"),
            OdmfPeerRole::Video
        );
        assert_eq!(
            classify_odmf_peer_role("video_bus_001"),
            OdmfPeerRole::Video
        );
    }

    #[test]
    fn odmf_tcp_frame_roundtrip() {
        let payload = br#"{"type":"PairSuccess"}"#;
        let wire = encode_odmf_tcp_frame(payload).expect("encode");
        assert_eq!(wire.len(), 2 + payload.len());
        let (decoded, consumed) = decode_odmf_tcp_frame(&wire).expect("decode").unwrap();
        assert_eq!(decoded, payload);
        assert_eq!(consumed, wire.len());
        assert!(decode_odmf_tcp_frame(&wire[..wire.len() - 1])
            .expect("partial")
            .is_none());
    }

    #[test]
    fn odmf_ecdh_raw_key_and_auth_success_roundtrip() {
        let pc = OdmfEcdhKeypair::generate();
        let phone = OdmfEcdhKeypair::generate();

        let pc_key = pc.derive_raw_aes_key(phone.public_key_sec1()).expect("pc");
        let phone_key = phone.derive_raw_aes_key(pc.public_key_sec1()).expect("phone");
        assert_eq!(pc_key, phone_key);

        let identity_id = "AABBCCDDEEFF";
        let cipher = Aes256Gcm::new_from_slice(&phone_key).unwrap();
        let iv = [0x42u8; ODMF_IV_LEN];
        let ct = cipher
            .encrypt(&Nonce::from(iv), identity_id.as_bytes())
            .unwrap();
        let mut blob = iv.to_vec();
        blob.extend_from_slice(&ct);

        let (transport_key, auth_ok) = verify_odmf_auth_and_issue_transport_key(
            &pc_key,
            identity_id,
            &encode_hex_upper(&blob),
        )
        .expect("verify auth");

        // Phone decrypts AuthSuccess.encrypted_transport_key with the same raw ECDH key.
        let enc_bytes = decode_hex(&auth_ok.encrypted_transport_key).unwrap();
        let dec_iv: [u8; 12] = enc_bytes[..12].try_into().unwrap();
        let dec_tk = cipher
            .decrypt(&Nonce::from(dec_iv), &enc_bytes[12..])
            .unwrap();
        assert_eq!(dec_tk.as_slice(), transport_key.as_slice());
    }

    #[test]
    fn odmf_encrypted_control_frame_and_post_auth_rejection() {
        let key = [0xABu8; 32];
        let ts = 1_765_000_123_456u64;
        let pt = br#"{"type":"PairRequest","local_transportbus_id":"0000999888777"}"#;
        let frame = encrypt_odmf_control_frame(&key, ts, pt).expect("encrypt");
        assert!(is_encrypted_odmf_frame(&frame));
        assert_eq!(frame.len(), 1 + 13 + 12 + pt.len() + 16);

        let (aad, dec) = decrypt_odmf_control_frame(&key, &frame).expect("decrypt");
        assert_eq!(aad, "1765000123456");
        assert_eq!(dec, pt);

        // Plaintext SDP/ICE must be rejected after auth.
        let sdp_val = json!({"type": "offer", "sdp": "v=0"});
        assert!(validate_post_auth_control_frame(false, &sdp_val).is_err());
        assert!(validate_post_auth_control_frame(true, &sdp_val).is_ok());

        // Heartbeat pong mirrors encryption state.
        let enc_pong = build_heartbeat_pong(Some(&key), true, ts).expect("enc pong");
        assert!(is_encrypted_odmf_frame(&enc_pong));
        let plain_pong = build_heartbeat_pong(Some(&key), false, ts).expect("plain pong");
        assert!(!is_encrypted_odmf_frame(&plain_pong));
    }

    #[test]
    fn sdp_normalization_and_resize_and_lock_status() {
        let sdp = "v=0\r\nm=video 54321 UDP/TLS/RTP/SAVPF 100\r\na=mid:0\r\nm=application 9000 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:1\r\n";
        let norm = normalize_outgoing_sdp_offer(sdp);
        assert!(norm.contains("m=video 9 UDP/TLS/RTP/SAVPF 100\r\n"));
        assert!(norm.contains("m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n"));
        assert!(norm.contains("a=mid:0\r\n"));
        assert!(norm.contains("a=mid:1\r\n"));

        let resize = build_set_parameter_resize(1080, 60);
        assert_eq!(resize["width"], 1080);
        assert_eq!(resize["height"], 0);
        assert_eq!(resize["fps"], 60);

        assert_eq!(
            parse_sync_lock_status(r#"{"Lock_Status":"1"}"#),
            Some(true)
        );
        assert_eq!(resolve_uibc_display_id(0, true), LOCK_SCREEN_DISPLAY_ID);
        assert_eq!(resolve_uibc_display_id(0, false), 0);
    }

    #[test]
    fn uibc_binary_wire_lengths_and_prefix() {
        let ts = 1_765_000_000_123u64;
        let key = encode_uibc_key(UibcKeyAction::Down, WAKE_KEYCODE, 0, 0, 996, ts);
        assert_eq!(key.len(), 28);
        assert_eq!(&key[0..4], &UIBC_PREFIX);
        assert_eq!(key[4], 0);
        assert_eq!(u32::from_be_bytes(key[16..20].try_into().unwrap()), 996);
        assert_eq!(u64::from_be_bytes(key[20..28].try_into().unwrap()), ts);

        let touch = encode_uibc_touch(
            UibcTouchAction::Down,
            0,
            540.0,
            1200.0,
            1080,
            2400,
            1.0,
            0,
            ts,
        );
        assert_eq!(touch.len(), 42);
        assert_eq!(&touch[0..4], &UIBC_PREFIX);
        assert_eq!(touch[4], 2);
        assert_eq!(u64::from_be_bytes(touch[34..42].try_into().unwrap()), ts);

        let scroll = encode_uibc_scroll(540.0, 1200.0, -3.0, 0.0, 1080, 2400, 0, ts);
        assert_eq!(scroll.len(), 39);
        assert_eq!(&scroll[0..4], &UIBC_PREFIX);
        assert_eq!(scroll[4], 3);
        assert_eq!(u64::from_be_bytes(scroll[31..39].try_into().unwrap()), ts);
    }
}
