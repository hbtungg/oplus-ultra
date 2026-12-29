//! SCP 12-byte wire framing and lightweight protobuf codec for `ScpWrapData`.

use crate::scp::{SCP_HEADER_LEN, ScpFrameHeader};
use crate::{ProtoError, Result};

/// Hard ceiling of `u16::MAX` imposed by the 2-byte SCP payload length field.
pub const MAX_SCP_PAYLOAD_LEN: usize = u16::MAX as usize;
/// Default safe control-frame payload cap checked before buffer allocation.
pub const DEFAULT_MAX_SCP_PAYLOAD: usize = 16 * 1024;
/// `ScpSync.key_type` bitmask values negotiated during SCP `Sync`.
pub const SCP_KEY_TYPE_NONE: u32 = 0;
pub const SCP_KEY_TYPE_UKEY2: u32 = 1;
pub const SCP_KEY_TYPE_OOBKEY: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScpMsgType {
    Hello,
    Sync,
    SyncSecure,
    Ukey2Init,
    Ukey2Finished,
    Disconnect,
    Error,
    Unknown(i32),
}

impl From<i32> for ScpMsgType {
    fn from(v: i32) -> Self {
        match v {
            0 => Self::Hello,
            1 => Self::Sync,
            2 => Self::SyncSecure,
            3 => Self::Ukey2Init,
            4 => Self::Ukey2Finished,
            7 => Self::Disconnect,
            65535 => Self::Error,
            other => Self::Unknown(other),
        }
    }
}

impl From<ScpMsgType> for i32 {
    fn from(v: ScpMsgType) -> Self {
        match v {
            ScpMsgType::Hello => 0,
            ScpMsgType::Sync => 1,
            ScpMsgType::SyncSecure => 2,
            ScpMsgType::Ukey2Init => 3,
            ScpMsgType::Ukey2Finished => 4,
            ScpMsgType::Disconnect => 7,
            ScpMsgType::Error => 65535,
            ScpMsgType::Unknown(code) => code,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScpFrame {
    pub header: ScpFrameHeader,
    pub payload: Vec<u8>,
}

/// Encode a complete 12-byte SCP header + payload with strict size validation.
pub fn encode_scp_frame(raw1_flags: u8, payload: &[u8], max_payload_len: usize) -> Result<Vec<u8>> {
    let limit = max_payload_len.min(MAX_SCP_PAYLOAD_LEN);
    if payload.len() > limit {
        return Err(ProtoError::FrameTooLarge {
            len: payload.len(),
            max: limit,
        });
    }
    let header = ScpFrameHeader::new(raw1_flags, payload.len() as u16);
    let mut out = Vec::with_capacity(SCP_HEADER_LEN + payload.len());
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Decode a single SCP frame from `buf`, enforcing `max_payload_len` before allocation.
/// Returns `(frame, bytes_consumed)`.
pub fn decode_scp_frame(buf: &[u8], max_payload_len: usize) -> Result<(ScpFrame, usize)> {
    let header = ScpFrameHeader::decode(buf)?;
    let payload_len = usize::from(header.payload_len);
    let limit = max_payload_len.min(MAX_SCP_PAYLOAD_LEN);
    if payload_len > limit {
        return Err(ProtoError::FrameTooLarge {
            len: payload_len,
            max: limit,
        });
    }
    let total = SCP_HEADER_LEN + payload_len;
    if buf.len() < total {
        return Err(ProtoError::MalformedFrame(format!(
            "SCP payload truncated: have {}, need {total}",
            buf.len()
        )));
    }
    let payload = buf[SCP_HEADER_LEN..total].to_vec();
    Ok((ScpFrame { header, payload }, total))
}

/// Validate only the 12-byte SCP header and check `payload_len <= max_payload_len`
/// prior to reading or allocating a payload buffer from a TCP stream.
pub fn validate_scp_header(header_bytes: &[u8], max_payload_len: usize) -> Result<ScpFrameHeader> {
    let header = ScpFrameHeader::decode(header_bytes)?;
    let payload_len = usize::from(header.payload_len);
    let limit = max_payload_len.min(MAX_SCP_PAYLOAD_LEN);
    if payload_len > limit {
        return Err(ProtoError::FrameTooLarge {
            len: payload_len,
            max: limit,
        });
    }
    Ok(header)
}

// ---------------------------------------------------------------------------
// Minimal wire-level protobuf helpers (zero external codegen dependencies)
// ---------------------------------------------------------------------------

pub(crate) fn pb_write_varint(out: &mut Vec<u8>, mut val: u64) {
    loop {
        let mut byte = (val & 0x7f) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

pub(crate) fn pb_read_varint(buf: &[u8], pos: &mut usize) -> Result<u64> {
    let mut result: u64 = 0;
    let mut shift = 0u32;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        if shift >= 64 {
            return Err(ProtoError::MalformedFrame(
                "protobuf varint overflow".into(),
            ));
        }
        result |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err(ProtoError::MalformedFrame(
        "truncated protobuf varint".into(),
    ))
}

pub(crate) fn pb_write_tag(out: &mut Vec<u8>, field_num: u32, wire_type: u8) {
    pb_write_varint(
        out,
        (u64::from(field_num) << 3) | u64::from(wire_type & 0x07),
    );
}

pub(crate) fn pb_read_tag(buf: &[u8], pos: &mut usize) -> Result<(u32, u8)> {
    let key = pb_read_varint(buf, pos)?;
    let field_num = (key >> 3) as u32;
    let wire_type = (key & 0x07) as u8;
    if field_num == 0 {
        return Err(ProtoError::MalformedFrame(
            "protobuf field number 0 is invalid".into(),
        ));
    }
    Ok((field_num, wire_type))
}

pub(crate) fn pb_write_bytes(out: &mut Vec<u8>, field_num: u32, data: &[u8]) {
    pb_write_tag(out, field_num, 2);
    pb_write_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

pub(crate) fn pb_write_str(out: &mut Vec<u8>, field_num: u32, s: &str) {
    pb_write_bytes(out, field_num, s.as_bytes());
}

pub(crate) fn pb_read_bytes<'a>(buf: &'a [u8], pos: &mut usize) -> Result<&'a [u8]> {
    let len = pb_read_varint(buf, pos)? as usize;
    let end = pos
        .checked_add(len)
        .ok_or_else(|| ProtoError::MalformedFrame("protobuf length overflow".into()))?;
    if end > buf.len() {
        return Err(ProtoError::MalformedFrame(format!(
            "truncated protobuf length-delimited field: need {len}, have {}",
            buf.len().saturating_sub(*pos)
        )));
    }
    let slice = &buf[*pos..end];
    *pos = end;
    Ok(slice)
}

pub(crate) fn pb_skip_field(buf: &[u8], pos: &mut usize, wire_type: u8) -> Result<()> {
    match wire_type {
        0 => {
            let _ = pb_read_varint(buf, pos)?;
            Ok(())
        }
        1 => {
            if *pos + 8 > buf.len() {
                return Err(ProtoError::MalformedFrame("truncated 64-bit field".into()));
            }
            *pos += 8;
            Ok(())
        }
        2 => {
            let _ = pb_read_bytes(buf, pos)?;
            Ok(())
        }
        5 => {
            if *pos + 4 > buf.len() {
                return Err(ProtoError::MalformedFrame("truncated 32-bit field".into()));
            }
            *pos += 4;
            Ok(())
        }
        other => Err(ProtoError::MalformedFrame(format!(
            "unsupported protobuf wire type: {other}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// ScpWrapData & inner SCP control messages
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScpWrapData {
    pub msg_type: i32,
    pub data: Vec<u8>,
}

impl ScpWrapData {
    pub fn new(msg_type: ScpMsgType, data: Vec<u8>) -> Self {
        Self {
            msg_type: msg_type.into(),
            data,
        }
    }

    pub fn kind(&self) -> ScpMsgType {
        ScpMsgType::from(self.msg_type)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.data.len() + 12);
        if self.msg_type != 0 {
            pb_write_tag(&mut out, 1, 0);
            pb_write_varint(&mut out, self.msg_type as u64);
        }
        if !self.data.is_empty() {
            pb_write_bytes(&mut out, 2, &self.data);
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut pos = 0;
        let mut msg_type: i32 = 0;
        let mut data = Vec::new();
        while pos < buf.len() {
            let (field, wt) = pb_read_tag(buf, &mut pos)?;
            match (field, wt) {
                (1, 0) => msg_type = pb_read_varint(buf, &mut pos)? as i32,
                (2, 2) => data = pb_read_bytes(buf, &mut pos)?.to_vec(),
                (_, other) => pb_skip_field(buf, &mut pos, other)?,
            }
        }
        Ok(Self { msg_type, data })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScpHello {
    pub sequence_no: u32,
    pub service_name: String,
    pub namespace: String,
    pub channel: String,
    pub extra: String,
}

impl ScpHello {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.sequence_no != 0 {
            pb_write_tag(&mut out, 1, 0);
            pb_write_varint(&mut out, u64::from(self.sequence_no));
        }
        if !self.service_name.is_empty() {
            pb_write_str(&mut out, 2, &self.service_name);
        }
        if !self.namespace.is_empty() {
            pb_write_str(&mut out, 3, &self.namespace);
        }
        if !self.channel.is_empty() {
            pb_write_str(&mut out, 4, &self.channel);
        }
        if !self.extra.is_empty() {
            pb_write_str(&mut out, 5, &self.extra);
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut pos = 0;
        let mut out = Self {
            sequence_no: 0,
            service_name: String::new(),
            namespace: String::new(),
            channel: String::new(),
            extra: String::new(),
        };
        while pos < buf.len() {
            let (field, wt) = pb_read_tag(buf, &mut pos)?;
            match (field, wt) {
                (1, 0) => out.sequence_no = pb_read_varint(buf, &mut pos)? as u32,
                (2, 2) => {
                    out.service_name =
                        String::from_utf8_lossy(pb_read_bytes(buf, &mut pos)?).into_owned()
                }
                (3, 2) => {
                    out.namespace =
                        String::from_utf8_lossy(pb_read_bytes(buf, &mut pos)?).into_owned()
                }
                (4, 2) => {
                    out.channel =
                        String::from_utf8_lossy(pb_read_bytes(buf, &mut pos)?).into_owned()
                }
                (5, 2) => {
                    out.extra = String::from_utf8_lossy(pb_read_bytes(buf, &mut pos)?).into_owned()
                }
                (_, other) => pb_skip_field(buf, &mut pos, other)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScpSync {
    pub device_name: String,
    /// Echo peer value; omitted on wire when `0`.
    pub key_type: u32,
    pub custom_data: Vec<u8>,
    pub device_type: u32,
    /// Protocol/sync version flag (`f5`, observed `1` on ColorOS 17).
    pub sync_flag: u32,
    pub model_id: String,
    /// `1` = WLAN, `2` = CLOUD (`f7`).
    pub link_type: u32,
}

impl ScpSync {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.device_name.is_empty() {
            pb_write_str(&mut out, 1, &self.device_name);
        }
        if self.key_type != 0 {
            pb_write_tag(&mut out, 2, 0);
            pb_write_varint(&mut out, u64::from(self.key_type));
        }
        if !self.custom_data.is_empty() {
            pb_write_bytes(&mut out, 3, &self.custom_data);
        }
        if self.device_type != 0 {
            pb_write_tag(&mut out, 4, 0);
            pb_write_varint(&mut out, u64::from(self.device_type));
        }
        if self.sync_flag != 0 {
            pb_write_tag(&mut out, 5, 0);
            pb_write_varint(&mut out, u64::from(self.sync_flag));
        }
        if !self.model_id.is_empty() {
            pb_write_str(&mut out, 6, &self.model_id);
        }
        if self.link_type != 0 {
            pb_write_tag(&mut out, 7, 0);
            pb_write_varint(&mut out, u64::from(self.link_type));
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut pos = 0;
        let mut out = Self {
            device_name: String::new(),
            key_type: 0,
            custom_data: Vec::new(),
            device_type: 0,
            sync_flag: 0,
            model_id: String::new(),
            link_type: 0,
        };
        while pos < buf.len() {
            let (field, wt) = pb_read_tag(buf, &mut pos)?;
            match (field, wt) {
                (1, 2) => {
                    out.device_name =
                        String::from_utf8_lossy(pb_read_bytes(buf, &mut pos)?).into_owned()
                }
                (2, 0) => out.key_type = pb_read_varint(buf, &mut pos)? as u32,
                (3, 2) => out.custom_data = pb_read_bytes(buf, &mut pos)?.to_vec(),
                (4, 0) => out.device_type = pb_read_varint(buf, &mut pos)? as u32,
                (5, 0) => out.sync_flag = pb_read_varint(buf, &mut pos)? as u32,
                (6, 2) => {
                    out.model_id =
                        String::from_utf8_lossy(pb_read_bytes(buf, &mut pos)?).into_owned()
                }
                (7, 0) => out.link_type = pb_read_varint(buf, &mut pos)? as u32,
                (_, other) => pb_skip_field(buf, &mut pos, other)?,
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScpSyncSecure {
    pub device_id: String,
    pub ksc: [u8; 16],
    pub ksc_alias: [u8; 6],
}

impl ScpSyncSecure {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(48);
        pb_write_str(&mut out, 1, &self.device_id.to_ascii_uppercase());
        pb_write_bytes(&mut out, 2, &self.ksc);
        pb_write_bytes(&mut out, 3, &self.ksc_alias);
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut pos = 0;
        let mut device_id: Option<String> = None;
        let mut ksc: Option<[u8; 16]> = None;
        let mut ksc_alias: Option<[u8; 6]> = None;

        while pos < buf.len() {
            let (field, wt) = pb_read_tag(buf, &mut pos)?;
            match (field, wt) {
                (1, 2) => {
                    device_id = Some(
                        String::from_utf8_lossy(pb_read_bytes(buf, &mut pos)?).to_ascii_uppercase(),
                    );
                }
                (2, 2) => {
                    let raw = pb_read_bytes(buf, &mut pos)?;
                    let arr: [u8; 16] = raw.try_into().map_err(|_| ProtoError::InvalidField {
                        field: "ksc",
                        detail: format!("expected 16 bytes, got {}", raw.len()),
                    })?;
                    ksc = Some(arr);
                }
                (3, 2) => {
                    let raw = pb_read_bytes(buf, &mut pos)?;
                    let arr: [u8; 6] = raw.try_into().map_err(|_| ProtoError::InvalidField {
                        field: "ksc_alias",
                        detail: format!("expected 6 bytes, got {}", raw.len()),
                    })?;
                    ksc_alias = Some(arr);
                }
                (_, other) => pb_skip_field(buf, &mut pos, other)?,
            }
        }

        Ok(Self {
            device_id: device_id.ok_or(ProtoError::MissingField("device_id"))?,
            ksc: ksc.ok_or(ProtoError::MissingField("ksc"))?,
            ksc_alias: ksc_alias.ok_or(ProtoError::MissingField("ksc_alias"))?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScpError {
    /// Failed SCP message type (`f1`, e.g., `3` = `Ukey2Init`).
    pub failed_msg_type: i32,
    /// Protocol error code (`f2`, e.g., `2502`, `2516`).
    pub code: u32,
    /// Error detail (`f3`; UTF-8 text or hex fallback if non-text).
    pub message: String,
}

impl ScpError {
    pub fn failed_kind(&self) -> ScpMsgType {
        ScpMsgType::from(self.failed_msg_type)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.failed_msg_type != 0 {
            pb_write_tag(&mut out, 1, 0);
            pb_write_varint(&mut out, self.failed_msg_type as u64);
        }
        if self.code != 0 {
            pb_write_tag(&mut out, 2, 0);
            pb_write_varint(&mut out, u64::from(self.code));
        }
        if !self.message.is_empty() {
            pb_write_str(&mut out, 3, &self.message);
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut pos = 0;
        let mut failed_msg_type = 0i32;
        let mut code = 0u32;
        let mut message = String::new();
        while pos < buf.len() {
            let (field, wt) = pb_read_tag(buf, &mut pos)?;
            match (field, wt) {
                (1, 0) => failed_msg_type = pb_read_varint(buf, &mut pos)? as i32,
                (2, 0) => code = pb_read_varint(buf, &mut pos)? as u32,
                (3, 2) => {
                    let raw = pb_read_bytes(buf, &mut pos)?;
                    message = decode_text_or_hex(raw);
                }
                (_, other) => pb_skip_field(buf, &mut pos, other)?,
            }
        }
        Ok(Self {
            failed_msg_type,
            code,
            message,
        })
    }
}

fn decode_text_or_hex(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s)
            if !s
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) =>
        {
            s.to_string()
        }
        _ => format!("hex:{}", hex_prefix(raw, 128)),
    }
}

/// Format up to `max_bytes` of `buf` as lowercase hex for diagnostic logging.
pub fn hex_prefix(buf: &[u8], max_bytes: usize) -> String {
    let take = buf.len().min(max_bytes);
    let mut out = String::with_capacity(take * 2 + 16);
    for b in &buf[..take] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    if buf.len() > take {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "...(+{}B)", buf.len() - take);
    }
    out
}

/// Inspect top-level protobuf `(field_num:wire_type)` tags in `buf` for diagnostics.
pub fn summarize_pb_fields(buf: &[u8]) -> String {
    let mut pos = 0usize;
    let mut parts = Vec::new();
    while pos < buf.len() && parts.len() < 16 {
        let Ok((field, wt)) = pb_read_tag(buf, &mut pos) else {
            parts.push(format!("parse_err@{pos}"));
            break;
        };
        match wt {
            0 => match pb_read_varint(buf, &mut pos) {
                Ok(v) => parts.push(format!("f{field}:varint={v}")),
                Err(_) => {
                    parts.push(format!("f{field}:varint_err"));
                    break;
                }
            },
            2 => match pb_read_bytes(buf, &mut pos) {
                Ok(b) => parts.push(format!("f{field}:bytes({})", b.len())),
                Err(_) => {
                    parts.push(format!("f{field}:bytes_err"));
                    break;
                }
            },
            other => {
                if pb_skip_field(buf, &mut pos, other).is_err() {
                    parts.push(format!("f{field}:wt{other}_err"));
                    break;
                }
                parts.push(format!("f{field}:wt{other}"));
            }
        }
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scp::{SCP_FLAG_ENCRYPTED, SCP_FLAG_RESPONSE};

    #[test]
    fn scp_frame_roundtrip_and_oversize_rejection() {
        let wrap = ScpWrapData::new(
            ScpMsgType::Hello,
            ScpHello {
                sequence_no: 7,
                service_name: "active_connection".into(),
                namespace: "com.heytap.accessory".into(),
                channel: "wlan".into(),
                extra: String::new(),
            }
            .encode(),
        );
        let payload = wrap.encode();
        let wire = encode_scp_frame(SCP_FLAG_RESPONSE | SCP_FLAG_ENCRYPTED, &payload, 1024)
            .expect("encode");
        let (decoded, consumed) = decode_scp_frame(&wire, 1024).expect("decode");
        assert_eq!(consumed, wire.len());
        assert!(decoded.header.is_response());
        assert!(decoded.header.is_encrypted());

        let wrap_dec = ScpWrapData::decode(&decoded.payload).expect("wrap decode");
        assert_eq!(wrap_dec.kind(), ScpMsgType::Hello);
        let hello_dec = ScpHello::decode(&wrap_dec.data).expect("hello decode");
        assert_eq!(hello_dec.sequence_no, 7);
        assert_eq!(hello_dec.service_name, "active_connection");
        assert_eq!(hello_dec.namespace, "com.heytap.accessory");

        // Oversize header rejected before allocating payload.
        let mut fake_hdr = ScpFrameHeader::new(0, 4096).encode().to_vec();
        fake_hdr.extend_from_slice(&[0u8; 4]);
        let err = decode_scp_frame(&fake_hdr, 1024).unwrap_err();
        assert!(matches!(
            err,
            ProtoError::FrameTooLarge {
                len: 4096,
                max: 1024
            }
        ));
    }

    #[test]
    fn scp_frame_truncated_and_sync_secure_roundtrip() {
        let payload = ScpSyncSecure {
            device_id: "a1b2c3d4e5f6".into(),
            ksc: [0x11; 16],
            ksc_alias: [0x22; 6],
        }
        .encode();
        let dec = ScpSyncSecure::decode(&payload).expect("decode sync secure");
        assert_eq!(dec.device_id, "A1B2C3D4E5F6");
        assert_eq!(dec.ksc, [0x11; 16]);
        assert_eq!(dec.ksc_alias, [0x22; 6]);

        // Truncated wire frame must fail cleanly.
        let wire = encode_scp_frame(0, &payload, 1024).expect("encode");
        assert!(decode_scp_frame(&wire[..wire.len() - 1], 1024).is_err());

        // Sync with key_type = 0 omits field 2 and matches ColorOS 17 field numbers (f5/f6/f7).
        let sync = ScpSync {
            device_name: "CachyOS".into(),
            key_type: 0,
            custom_data: b"port=46888".to_vec(),
            device_type: 6,
            sync_flag: 1,
            model_id: "Linux".into(),
            link_type: 1,
        };
        let sync_bytes = sync.encode();
        let sync_dec = ScpSync::decode(&sync_bytes).expect("decode sync");
        assert_eq!(sync_dec, sync);

        // Verify ColorOS 17 phone Sync layout (f1=8B, f2=3, f4=8, f5=1, f6="PKB110", f7=1).
        let phone_sync = ScpSync {
            device_name: "TestDev1".into(),
            key_type: 3,
            custom_data: Vec::new(),
            device_type: 8,
            sync_flag: 1,
            model_id: "PKB110".into(),
            link_type: 1,
        };
        let ps_bytes = phone_sync.encode();
        assert_eq!(
            summarize_pb_fields(&ps_bytes),
            "f1:bytes(8), f2:varint=3, f4:varint=8, f5:varint=1, f6:bytes(6), f7:varint=1"
        );
        assert_eq!(
            ScpSync::decode(&ps_bytes).expect("decode phone sync"),
            phone_sync
        );
    }

    #[test]
    fn scp_wrap_unknown_fields_and_error_code() {
        let mut raw = ScpWrapData::new(
            ScpMsgType::Error,
            ScpError {
                failed_msg_type: 3,
                code: 2502,
                message: "ukey2 client init failed: invalid state or payload".into(),
            }
            .encode(),
        )
        .encode();
        // Append unknown field 99 (varint) to verify forward compatibility.
        pb_write_tag(&mut raw, 99, 0);
        pb_write_varint(&mut raw, 12345);
        let decoded = ScpWrapData::decode(&raw).expect("decode with unknown field");
        assert_eq!(decoded.kind(), ScpMsgType::Error);
        let err_msg = ScpError::decode(&decoded.data).expect("decode error");
        assert_eq!(err_msg.failed_msg_type, 3);
        assert_eq!(err_msg.failed_kind(), ScpMsgType::Ukey2Init);
        assert_eq!(err_msg.code, 2502);
        assert_eq!(
            err_msg.message,
            "ukey2 client init failed: invalid state or payload"
        );

        // Non-UTF-8 f3 bytes fall back cleanly to hex.
        let mut bin_err = Vec::new();
        pb_write_tag(&mut bin_err, 1, 0);
        pb_write_varint(&mut bin_err, 3);
        pb_write_tag(&mut bin_err, 2, 0);
        pb_write_varint(&mut bin_err, 2502);
        pb_write_bytes(&mut bin_err, 3, &[0xff, 0x00, 0xfe]);
        let dec_bin = ScpError::decode(&bin_err).expect("decode binary error");
        assert_eq!(dec_bin.code, 2502);
        assert_eq!(dec_bin.message, "hex:ff00fe");
    }
}
