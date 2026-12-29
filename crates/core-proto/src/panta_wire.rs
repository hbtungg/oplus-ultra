//! Panta data channel framing: EPI Offer/Answer TLV, KSC mutual auth (`0x10`/`0x11`/`0x12`),
//! profile/agent registration (`0x0008`), multi-channel port (`0x0010`), and OAF sessions (`0x0004`).

use crate::panta::{
    OAF_SESSION_MAX, OAF_SESSION_MIN, OafTransportHeader, PROFILE_FILETRANSFER, PROFILE_OSHARE,
    PROFILE_STREAMTRANSFER, PROFILE_UNITE, is_valid_dynamic_session_id,
};
use crate::{ProtoError, Result};
use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::Sha512;
use std::collections::HashSet;

type HmacSha512 = Hmac<Sha512>;

pub const MAX_PANTA_BODY_LEN: usize = u16::MAX as usize;

pub const EPI_MSG_OFFER: u8 = 0x01;
pub const EPI_MSG_ANSWER: u8 = 0x02;
pub const EPI_HEADER_LEN: usize = 41; // 1 + 2 + 36 + 1 + 1

pub const KSC_AUTH_REQ_TYPE: u8 = 0x10;
pub const KSC_AUTH_RESP_TYPE: u8 = 0x11;
pub const KSC_AUTH_CONFIRM_TYPE: u8 = 0x12;
pub const KSC_AUTH_REQ_LEN: usize = 38;
pub const KSC_AUTH_RESP_LEN: usize = 27;
pub const KSC_AUTH_CONFIRM_LEN: usize = 11;

pub const PANTA_CTRL_OAF_SESSION: [u8; 2] = [0x00, 0x04];
pub const PANTA_CTRL_PROFILE_AGENT: [u8; 2] = [0x00, 0x08];
pub const PANTA_CTRL_MULTICHANNEL: [u8; 2] = [0x00, 0x10];

/// Encode a Panta frame (`u16 BE body_len + body`) enforcing `max_body_len`.
pub fn encode_panta_frame(body: &[u8], max_body_len: usize) -> Result<Vec<u8>> {
    let limit = max_body_len.min(MAX_PANTA_BODY_LEN);
    if body.len() > limit {
        return Err(ProtoError::FrameTooLarge {
            len: body.len(),
            max: limit,
        });
    }
    let mut out = Vec::with_capacity(2 + body.len());
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

/// Decode a single Panta frame from `buf`, validating `body_len <= max_body_len` before allocating.
pub fn decode_panta_frame(buf: &[u8], max_body_len: usize) -> Result<(Vec<u8>, usize)> {
    if buf.len() < 2 {
        return Err(ProtoError::MalformedFrame(
            "Panta frame truncated before 2-byte length".into(),
        ));
    }
    let body_len = usize::from(u16::from_be_bytes([buf[0], buf[1]]));
    let limit = max_body_len.min(MAX_PANTA_BODY_LEN);
    if body_len > limit {
        return Err(ProtoError::FrameTooLarge {
            len: body_len,
            max: limit,
        });
    }
    let total = 2 + body_len;
    if buf.len() < total {
        return Err(ProtoError::MalformedFrame(format!(
            "Panta frame truncated: have {}, need {total}",
            buf.len()
        )));
    }
    Ok((buf[2..total].to_vec(), total))
}

// ---------------------------------------------------------------------------
// Frame Classification (Resolves `0x02` EPI Answer vs OAF Transport Demux Hazard)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PantaFrameKind {
    EpiOffer,
    EpiAnswer,
    KscAuthRequest,
    KscAuthResponse,
    KscAuthConfirm,
    ProfileOrAgent(u8),
    OafSession(u8),
    MultichannelPort,
    OafData { session_id: u16 },
    Unknown,
}

/// Classify a Panta frame body safely.
///
/// Once EPI has completed, confirmed OAF session transport headers (e.g., session `140` = `02 30`)
/// are matched **before** checking `body[0] == 0x02` as an EPI Answer.
pub fn classify_panta_frame(
    body: &[u8],
    epi_completed: bool,
    known_sessions: &HashSet<u16>,
) -> PantaFrameKind {
    if body.is_empty() {
        return PantaFrameKind::Unknown;
    }

    // 1. After EPI completes, prioritize confirmed OAF data sessions to avoid `0x02` demux collision.
    if epi_completed && body.len() >= 2 {
        let hdr = OafTransportHeader::decode([body[0], body[1]]);
        if known_sessions.contains(&hdr.session_id) {
            return PantaFrameKind::OafData {
                session_id: hdr.session_id,
            };
        }
    }

    // 2. Exact-length KSC mutual auth frames.
    if body[0] == KSC_AUTH_REQ_TYPE && body.len() == KSC_AUTH_REQ_LEN {
        return PantaFrameKind::KscAuthRequest;
    }
    if body[0] == KSC_AUTH_RESP_TYPE && body.len() == KSC_AUTH_RESP_LEN {
        return PantaFrameKind::KscAuthResponse;
    }
    if body[0] == KSC_AUTH_CONFIRM_TYPE && body.len() == KSC_AUTH_CONFIRM_LEN {
        return PantaFrameKind::KscAuthConfirm;
    }

    // 3. Control frames with 2-byte prefix (`0x0004`, `0x0008`, `0x0010`).
    if body.len() >= 3 {
        match [body[0], body[1]] {
            PANTA_CTRL_OAF_SESSION => return PantaFrameKind::OafSession(body[2]),
            PANTA_CTRL_PROFILE_AGENT => return PantaFrameKind::ProfileOrAgent(body[2]),
            PANTA_CTRL_MULTICHANNEL => return PantaFrameKind::MultichannelPort,
            _ => {}
        }
    }

    // 4. EPI Offer / Answer (only match Answer before EPI completes, or when not a known session).
    if body.len() >= EPI_HEADER_LEN {
        if body[0] == EPI_MSG_OFFER {
            return PantaFrameKind::EpiOffer;
        }
        if !epi_completed && body[0] == EPI_MSG_ANSWER {
            return PantaFrameKind::EpiAnswer;
        }
    }

    PantaFrameKind::Unknown
}

// ---------------------------------------------------------------------------
// EPI Offer / Answer TLV Codec
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpiTlv {
    pub tag: u8,
    pub value: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpiMessage {
    pub msg_type: u8,
    pub const_header: [u8; 2],
    pub endpoint_id: String,
    pub flags: u8,
    pub tlvs: Vec<EpiTlv>,
}

/// Fixed byte width for EPI tags that omit the 1-byte length prefix on the wire.
fn epi_fixed_tag_len(tag: u8) -> Option<usize> {
    match tag {
        1 => Some(4),             // apdu
        2..=5 => Some(2), // ssdu, max_session, sl_timeout, tl_window
        10..=13 => Some(1),       // device_category, compression, profile_count, multichannel
        _ => None,                // variable-length (6=product, 7=manufacturer, 8=friendlyName, 14=opaque)
    }
}

impl EpiMessage {
    /// Build a standard PC EPI Offer (`0x01`) with the 13 required TLVs.
    pub fn pc_offer(endpoint_id: &str, friendly_name: &str) -> Result<Self> {
        if endpoint_id.len() != 36 {
            return Err(ProtoError::InvalidField {
                field: "endpoint_id",
                detail: format!("must be 36 ASCII bytes, got {}", endpoint_id.len()),
            });
        }
        let tlvs = vec![
            EpiTlv {
                tag: 1,
                value: 0x0010_0000u32.to_be_bytes().to_vec(),
            },
            EpiTlv {
                tag: 2,
                value: 0xfffbu16.to_be_bytes().to_vec(),
            },
            EpiTlv {
                tag: 3,
                value: 0x03feu16.to_be_bytes().to_vec(),
            },
            EpiTlv {
                tag: 4,
                value: 0x2710u16.to_be_bytes().to_vec(),
            },
            EpiTlv {
                tag: 5,
                value: 0x000au16.to_be_bytes().to_vec(),
            },
            EpiTlv {
                tag: 6,
                value: b"OPlusUltra".to_vec(),
            },
            EpiTlv {
                tag: 7,
                value: b"Linux".to_vec(),
            },
            EpiTlv {
                tag: 8,
                value: friendly_name.as_bytes().to_vec(),
            },
            EpiTlv {
                tag: 10,
                value: vec![0x06],
            }, // PC
            EpiTlv {
                tag: 11,
                value: vec![0x02],
            }, // compression
            EpiTlv {
                tag: 12,
                value: vec![0x04],
            }, // profile_count
            EpiTlv {
                tag: 13,
                value: vec![0x01],
            }, // multichannel
            EpiTlv {
                tag: 14,
                value: vec![0x00],
            }, // opaque
        ];
        Ok(Self {
            msg_type: EPI_MSG_OFFER,
            const_header: [0x00, 0x01],
            endpoint_id: endpoint_id.to_string(),
            flags: 0x20,
            tlvs,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.endpoint_id.len() != 36 {
            return Err(ProtoError::InvalidField {
                field: "endpoint_id",
                detail: format!("must be 36 bytes, got {}", self.endpoint_id.len()),
            });
        }
        let mut out = Vec::with_capacity(128);
        out.push(self.msg_type);
        out.extend_from_slice(&self.const_header);
        out.extend_from_slice(self.endpoint_id.as_bytes());
        out.push(self.flags);
        out.push(self.tlvs.len() as u8);
        for tlv in &self.tlvs {
            if tlv.value.len() > usize::from(u8::MAX) {
                return Err(ProtoError::InvalidField {
                    field: "epi.tlv.len",
                    detail: format!("TLV value exceeds 255 bytes: {}", tlv.value.len()),
                });
            }
            out.push(tlv.tag);
            out.push(tlv.value.len() as u8);
            out.extend_from_slice(&tlv.value);
        }
        Ok(out)
    }

    /// Decode an EPI Offer or Answer. Supports both peer fixed-width TLV layout
    /// (ColorOS 17 Answer) and length-prefixed TLV layout, ignoring trailing padding bytes.
    pub fn decode(body: &[u8]) -> Result<Self> {
        if let Ok(msg) = Self::decode_fixed(body) {
            return Ok(msg);
        }
        Self::decode_length_prefixed(body)
    }

    fn decode_fixed(body: &[u8]) -> Result<Self> {
        if body.len() < EPI_HEADER_LEN {
            return Err(ProtoError::MalformedFrame(format!(
                "EPI frame truncated: {} < {EPI_HEADER_LEN}",
                body.len()
            )));
        }
        let msg_type = body[0];
        if msg_type != EPI_MSG_OFFER && msg_type != EPI_MSG_ANSWER {
            return Err(ProtoError::InvalidField {
                field: "epi.msg_type",
                detail: format!("unexpected 0x{msg_type:02x}"),
            });
        }
        let const_header = [body[1], body[2]];
        let endpoint_id = String::from_utf8_lossy(&body[3..39]).into_owned();
        let flags = body[39];
        let tlv_count = usize::from(body[40]);

        let mut pos = EPI_HEADER_LEN;
        let mut tlvs = Vec::with_capacity(tlv_count);
        for _ in 0..tlv_count {
            if pos >= body.len() {
                return Err(ProtoError::MalformedFrame(
                    "EPI TLV header truncated".into(),
                ));
            }
            let tag = body[pos];
            pos += 1;
            let len = if let Some(fixed_len) = epi_fixed_tag_len(tag) {
                fixed_len
            } else {
                if pos >= body.len() {
                    return Err(ProtoError::MalformedFrame(
                        "EPI TLV length truncated".into(),
                    ));
                }
                let l = usize::from(body[pos]);
                pos += 1;
                l
            };
            if pos + len > body.len() {
                return Err(ProtoError::MalformedFrame("EPI TLV value truncated".into()));
            }
            tlvs.push(EpiTlv {
                tag,
                value: body[pos..pos + len].to_vec(),
            });
            pos += len;
        }
        Ok(Self {
            msg_type,
            const_header,
            endpoint_id,
            flags,
            tlvs,
        })
    }

    fn decode_length_prefixed(body: &[u8]) -> Result<Self> {
        if body.len() < EPI_HEADER_LEN {
            return Err(ProtoError::MalformedFrame(format!(
                "EPI frame truncated: {} < {EPI_HEADER_LEN}",
                body.len()
            )));
        }
        let msg_type = body[0];
        if msg_type != EPI_MSG_OFFER && msg_type != EPI_MSG_ANSWER {
            return Err(ProtoError::InvalidField {
                field: "epi.msg_type",
                detail: format!("unexpected 0x{msg_type:02x}"),
            });
        }
        let const_header = [body[1], body[2]];
        let endpoint_id = String::from_utf8_lossy(&body[3..39]).into_owned();
        let flags = body[39];
        let tlv_count = usize::from(body[40]);

        let mut pos = EPI_HEADER_LEN;
        let mut tlvs = Vec::with_capacity(tlv_count);
        for _ in 0..tlv_count {
            if pos + 2 > body.len() {
                return Err(ProtoError::MalformedFrame(
                    "EPI TLV header truncated".into(),
                ));
            }
            let tag = body[pos];
            let len = usize::from(body[pos + 1]);
            pos += 2;
            if pos + len > body.len() {
                return Err(ProtoError::MalformedFrame("EPI TLV value truncated".into()));
            }
            tlvs.push(EpiTlv {
                tag,
                value: body[pos..pos + len].to_vec(),
            });
            pos += len;
        }
        Ok(Self {
            msg_type,
            const_header,
            endpoint_id,
            flags,
            tlvs,
        })
    }
}

// ---------------------------------------------------------------------------
// KSC Mutual Authentication (`0x10` / `0x11` / `0x12`)
// ---------------------------------------------------------------------------

fn hmac_sha512_8(ksc: &[u8; 16], parts: &[&[u8]]) -> [u8; 8] {
    let mut mac = <HmacSha512 as Mac>::new_from_slice(ksc).expect("HMAC accepts any key length");
    for part in parts {
        mac.update(part);
    }
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; 8];
    out.copy_from_slice(&result[..8]);
    out
}

fn ct_eq_8(a: &[u8; 8], b: &[u8; 8]) -> bool {
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

pub fn compute_ksc_request_mac(ksc: &[u8; 16], client_rc2: &[u8; 8], client_fc: u64) -> [u8; 8] {
    hmac_sha512_8(ksc, &[client_rc2, &client_fc.to_le_bytes()])
}

pub fn compute_ksc_response_mac(
    ksc: &[u8; 16],
    client_rc2: &[u8; 8],
    server_rc2: &[u8; 8],
    server_time: u64,
) -> [u8; 8] {
    hmac_sha512_8(ksc, &[client_rc2, server_rc2, &server_time.to_le_bytes()])
}

pub fn compute_ksc_confirm_mac(ksc: &[u8; 16], server_rc2: &[u8; 8], client_fc: u64) -> [u8; 8] {
    hmac_sha512_8(ksc, &[server_rc2, &client_fc.to_le_bytes()])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KscAuthRequest {
    pub platform: u8,
    pub client_rc2: [u8; 8],
    pub client_fc: u64,
    pub client_mac: [u8; 8],
    pub device_id: [u8; 6],
    pub alias: [u8; 6],
}

impl KscAuthRequest {
    pub fn decode(body: &[u8]) -> Result<Self> {
        if body.len() != KSC_AUTH_REQ_LEN || body[0] != KSC_AUTH_REQ_TYPE {
            return Err(ProtoError::MalformedFrame(format!(
                "invalid 0x10 KSC request: len={}, type=0x{:02x}",
                body.len(),
                body.first().copied().unwrap_or(0)
            )));
        }
        Ok(Self {
            platform: body[1],
            client_rc2: body[2..10].try_into().unwrap(),
            client_fc: u64::from_be_bytes(body[10..18].try_into().unwrap()),
            client_mac: body[18..26].try_into().unwrap(),
            device_id: body[26..32].try_into().unwrap(),
            alias: body[32..38].try_into().unwrap(),
        })
    }

    pub fn encode(&self) -> [u8; KSC_AUTH_REQ_LEN] {
        let mut out = [0u8; KSC_AUTH_REQ_LEN];
        out[0] = KSC_AUTH_REQ_TYPE;
        out[1] = self.platform;
        out[2..10].copy_from_slice(&self.client_rc2);
        out[10..18].copy_from_slice(&self.client_fc.to_be_bytes());
        out[18..26].copy_from_slice(&self.client_mac);
        out[26..32].copy_from_slice(&self.device_id);
        out[32..38].copy_from_slice(&self.alias);
        out
    }

    pub fn verify_mac(&self, ksc: &[u8; 16]) -> bool {
        let expected = compute_ksc_request_mac(ksc, &self.client_rc2, self.client_fc);
        ct_eq_8(&self.client_mac, &expected)
    }

    pub fn device_id_hex_upper(&self) -> String {
        self.device_id.iter().map(|b| format!("{b:02X}")).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KscAuthResponse {
    pub platform: u8,
    pub reserved: u8,
    pub server_rc2: [u8; 8],
    pub server_time: u64,
    pub server_mac: [u8; 8],
}

impl KscAuthResponse {
    pub fn build(
        platform: u8,
        ksc: &[u8; 16],
        client_rc2: &[u8; 8],
        server_rc2: [u8; 8],
        server_time: u64,
    ) -> Self {
        let server_mac = compute_ksc_response_mac(ksc, client_rc2, &server_rc2, server_time);
        Self {
            platform,
            reserved: 0,
            server_rc2,
            server_time,
            server_mac,
        }
    }

    pub fn encode(&self) -> [u8; KSC_AUTH_RESP_LEN] {
        let mut out = [0u8; KSC_AUTH_RESP_LEN];
        out[0] = KSC_AUTH_RESP_TYPE;
        out[1] = self.platform;
        out[2] = self.reserved;
        out[3..11].copy_from_slice(&self.server_rc2);
        out[11..19].copy_from_slice(&self.server_time.to_be_bytes());
        out[19..27].copy_from_slice(&self.server_mac);
        out
    }

    pub fn decode(body: &[u8]) -> Result<Self> {
        if body.len() != KSC_AUTH_RESP_LEN || body[0] != KSC_AUTH_RESP_TYPE {
            return Err(ProtoError::MalformedFrame(format!(
                "invalid 0x11 KSC response: len={}",
                body.len()
            )));
        }
        Ok(Self {
            platform: body[1],
            reserved: body[2],
            server_rc2: body[3..11].try_into().unwrap(),
            server_time: u64::from_be_bytes(body[11..19].try_into().unwrap()),
            server_mac: body[19..27].try_into().unwrap(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KscAuthConfirm {
    pub platform: u8,
    pub reserved: u8,
    pub confirm_mac: [u8; 8],
}

impl KscAuthConfirm {
    pub fn encode(&self) -> [u8; KSC_AUTH_CONFIRM_LEN] {
        let mut out = [0u8; KSC_AUTH_CONFIRM_LEN];
        out[0] = KSC_AUTH_CONFIRM_TYPE;
        out[1] = self.platform;
        out[2] = self.reserved;
        out[3..11].copy_from_slice(&self.confirm_mac);
        out
    }

    pub fn decode(body: &[u8]) -> Result<Self> {
        if body.len() != KSC_AUTH_CONFIRM_LEN || body[0] != KSC_AUTH_CONFIRM_TYPE {
            return Err(ProtoError::MalformedFrame(format!(
                "invalid 0x12 KSC confirm: len={}",
                body.len()
            )));
        }
        Ok(Self {
            platform: body[1],
            reserved: body[2],
            confirm_mac: body[3..11].try_into().unwrap(),
        })
    }

    pub fn verify_mac(&self, ksc: &[u8; 16], server_rc2: &[u8; 8], client_fc: u64) -> bool {
        let expected = compute_ksc_confirm_mac(ksc, server_rc2, client_fc);
        ct_eq_8(&self.confirm_mac, &expected)
    }
}

/// Generate 8 random ASCII digits (`'0'..='9'`) for `server_rc2`.
pub fn random_ascii_digits_8() -> [u8; 8] {
    let mut rng = rand::rngs::OsRng;
    let mut out = [0u8; 8];
    for b in &mut out {
        *b = b'0' + rng.gen_range(0..10);
    }
    out
}

// ---------------------------------------------------------------------------
// `0x0008` Profile / Agent Registration & `0x0010` Multichannel Port
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileEntry {
    pub profile: String,
    pub channel: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentEntry {
    pub handle: u16,
    pub profile: String,
    /// Agent role byte from the 5-byte metadata (`0x14` = provider `role & 3 == 0`, `0x15` = consumer).
    pub role: u8,
}

pub fn default_pc_profiles() -> Vec<ProfileEntry> {
    vec![
        ProfileEntry {
            profile: PROFILE_FILETRANSFER.into(),
            channel: 0,
        },
        ProfileEntry {
            profile: PROFILE_STREAMTRANSFER.into(),
            channel: 2,
        },
        ProfileEntry {
            profile: PROFILE_UNITE.into(),
            channel: 0,
        },
        ProfileEntry {
            profile: PROFILE_OSHARE.into(),
            channel: 0,
        },
    ]
}

pub fn encode_profile_advertise(entries: &[ProfileEntry]) -> Vec<u8> {
    let mut out = vec![0x00, 0x08, 0x01, 0x03, 0x00, 0x00, 0x00, 0x00, entries.len() as u8];
    for e in entries {
        out.extend_from_slice(e.profile.as_bytes());
        out.push(b';');
    }
    out
}

pub fn decode_profile_advertise(body: &[u8]) -> Result<Vec<ProfileEntry>> {
    if body.len() < 9 || body[0..3] != [0x00, 0x08, 0x01] {
        return Err(ProtoError::MalformedFrame("invalid 0x0008 sub=0x01".into()));
    }
    let count = usize::from(body[8]);
    let mut pos = 9;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let semi = body[pos..]
            .iter()
            .position(|&b| b == b';')
            .ok_or_else(|| ProtoError::MalformedFrame("missing ';' in profile entry".into()))?;
        let profile = String::from_utf8_lossy(&body[pos..pos + semi]).into_owned();
        pos += semi + 1;
        out.push(ProfileEntry {
            profile,
            channel: 0,
        });
    }
    Ok(out)
}

pub fn encode_agent_register(entries: &[AgentEntry]) -> Vec<u8> {
    let mut out = vec![
        0x00, 0x08, 0x02, // cmd=0x0008, sub=0x02
        0x03, // version/flags
        0x00, 0x00, 0x00, 0x00, // tag
        0x00, 0x01, // 1 package
    ];
    out.extend_from_slice(b"com.heytap.accessory;");
    out.extend_from_slice(b"00000000000000000000000000000000;");
    out.extend_from_slice(&(entries.len() as u16).to_be_bytes());
    let mut seen = HashSet::new();
    for e in entries {
        out.extend_from_slice(&e.handle.to_be_bytes());
        out.extend_from_slice(e.profile.as_bytes());
        out.push(b';');
        let role = if e.role != 0 {
            e.role
        } else if seen.insert(e.profile.as_str()) {
            0x14
        } else {
            0x15
        };
        out.extend_from_slice(&[0x01, 0x00, role, 0x00, 0x00]);
    }
    out
}

pub fn decode_agent_register(body: &[u8]) -> Result<Vec<AgentEntry>> {
    if body.len() < 10 || body[0..3] != [0x00, 0x08, 0x02] {
        return Err(ProtoError::MalformedFrame("invalid 0x0008 sub=0x02".into()));
    }
    let pkg_count = usize::from(u16::from_be_bytes([body[8], body[9]]));
    let mut pos = 10;
    let mut out = Vec::new();
    for _ in 0..pkg_count {
        // Package name ending with ';'
        let pkg_semi = body[pos..]
            .iter()
            .position(|&b| b == b';')
            .ok_or_else(|| ProtoError::MalformedFrame("missing ';' in agent package".into()))?;
        pos += pkg_semi + 1;

        // Package signature ending with ';'
        let sig_semi = body[pos..]
            .iter()
            .position(|&b| b == b';')
            .ok_or_else(|| ProtoError::MalformedFrame("missing ';' in agent signature".into()))?;
        pos += sig_semi + 1;

        if pos + 2 > body.len() {
            return Err(ProtoError::MalformedFrame(
                "truncated agent count in package".into(),
            ));
        }
        let agent_count = usize::from(u16::from_be_bytes([body[pos], body[pos + 1]]));
        pos += 2;

        for _ in 0..agent_count {
            if pos + 2 > body.len() {
                return Err(ProtoError::MalformedFrame("truncated agent entry".into()));
            }
            let handle = u16::from_be_bytes([body[pos], body[pos + 1]]);
            pos += 2;
            let semi = body[pos..]
                .iter()
                .position(|&b| b == b';')
                .ok_or_else(|| ProtoError::MalformedFrame("missing ';' in agent entry".into()))?;
            let profile = String::from_utf8_lossy(&body[pos..pos + semi]).into_owned();
            pos += semi + 1;
            if pos + 5 > body.len() {
                return Err(ProtoError::MalformedFrame(
                    "truncated agent metadata".into(),
                ));
            }
            let role = body[pos + 2];
            pos += 5;
            out.push(AgentEntry {
                handle,
                profile,
                role,
            });
        }
    }
    Ok(out)
}

pub fn encode_multichannel_port(status: u8, port: u16) -> Vec<u8> {
    let mut out = vec![0x00, 0x10, status];
    out.extend_from_slice(format!("{port};").as_bytes());
    out
}

// ---------------------------------------------------------------------------
// `0x0004` OAF Session Lifecycle
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OafSessionInfo {
    pub session_id: u16,
    pub channel_id: u16,
    pub qos: [u8; 3],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OafSessionRequest {
    pub acceptor_id: u16,
    pub initiator_id: u16,
    pub profile: String,
    pub infos: Vec<OafSessionInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OafSessionConfirm {
    pub acceptor_id: u16,
    pub initiator_id: u16,
    pub profile: String,
    pub status: u8,
    pub session_ids: Vec<u16>,
}

impl OafSessionRequest {
    pub fn encode(&self) -> Result<Vec<u8>> {
        for info in &self.infos {
            if !is_valid_dynamic_session_id(info.session_id) {
                return Err(ProtoError::InvalidField {
                    field: "session_id",
                    detail: format!(
                        "must be in {OAF_SESSION_MIN}..={OAF_SESSION_MAX}, got {}",
                        info.session_id
                    ),
                });
            }
        }
        let mut out = vec![0x00, 0x04, 0x01];
        out.extend_from_slice(&self.acceptor_id.to_be_bytes());
        out.extend_from_slice(&self.initiator_id.to_be_bytes());
        out.extend_from_slice(self.profile.as_bytes());
        out.push(b';');
        out.extend_from_slice(&(self.infos.len() as u16).to_be_bytes());
        // Columnar layout: all session_ids, then all channel_ids, then all 3-byte QoS tuples.
        for info in &self.infos {
            out.extend_from_slice(&info.session_id.to_be_bytes());
        }
        for info in &self.infos {
            out.extend_from_slice(&info.channel_id.to_be_bytes());
        }
        for info in &self.infos {
            out.extend_from_slice(&info.qos);
        }
        Ok(out)
    }

    pub fn decode(body: &[u8]) -> Result<Self> {
        if body.len() < 9 || body[0..3] != [0x00, 0x04, 0x01] {
            return Err(ProtoError::MalformedFrame("invalid 0x0004 sub=0x01".into()));
        }
        let acceptor_id = u16::from_be_bytes([body[3], body[4]]);
        let initiator_id = u16::from_be_bytes([body[5], body[6]]);
        let semi = body[7..].iter().position(|&b| b == b';').ok_or_else(|| {
            ProtoError::MalformedFrame("missing ';' in OAF request profile".into())
        })?;
        let profile = String::from_utf8_lossy(&body[7..7 + semi]).into_owned();
        let mut pos = 7 + semi + 1;
        if pos + 2 > body.len() {
            return Err(ProtoError::MalformedFrame(
                "missing infoCount in OAF request".into(),
            ));
        }
        let count = usize::from(u16::from_be_bytes([body[pos], body[pos + 1]]));
        pos += 2;
        if pos + count * 7 > body.len() {
            return Err(ProtoError::MalformedFrame(
                "truncated OAF session info list".into(),
            ));
        }
        let mut session_ids = Vec::with_capacity(count);
        for _ in 0..count {
            session_ids.push(u16::from_be_bytes([body[pos], body[pos + 1]]));
            pos += 2;
        }
        let mut channel_ids = Vec::with_capacity(count);
        for _ in 0..count {
            channel_ids.push(u16::from_be_bytes([body[pos], body[pos + 1]]));
            pos += 2;
        }
        let mut infos = Vec::with_capacity(count);
        for i in 0..count {
            let qos = [body[pos], body[pos + 1], body[pos + 2]];
            pos += 3;
            infos.push(OafSessionInfo {
                session_id: session_ids[i],
                channel_id: channel_ids[i],
                qos,
            });
        }
        Ok(Self {
            acceptor_id,
            initiator_id,
            profile,
            infos,
        })
    }
}

impl OafSessionConfirm {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![0x00, 0x04, 0x02];
        out.extend_from_slice(&self.acceptor_id.to_be_bytes());
        out.extend_from_slice(&self.initiator_id.to_be_bytes());
        out.extend_from_slice(self.profile.as_bytes());
        out.push(b';');
        out.push(self.status);
        out.extend_from_slice(&(self.session_ids.len() as u16).to_be_bytes());
        for &sid in &self.session_ids {
            out.extend_from_slice(&sid.to_be_bytes());
        }
        out
    }

    pub fn decode(body: &[u8]) -> Result<Self> {
        if body.len() < 10 || body[0..3] != [0x00, 0x04, 0x02] {
            return Err(ProtoError::MalformedFrame("invalid 0x0004 sub=0x02".into()));
        }
        let acceptor_id = u16::from_be_bytes([body[3], body[4]]);
        let initiator_id = u16::from_be_bytes([body[5], body[6]]);
        let semi = body[7..].iter().position(|&b| b == b';').ok_or_else(|| {
            ProtoError::MalformedFrame("missing ';' in OAF confirm profile".into())
        })?;
        let profile = String::from_utf8_lossy(&body[7..7 + semi]).into_owned();
        let mut pos = 7 + semi + 1;
        if pos + 3 > body.len() {
            return Err(ProtoError::MalformedFrame(
                "truncated OAF confirm status/count".into(),
            ));
        }
        let status = body[pos];
        let count = usize::from(u16::from_be_bytes([body[pos + 1], body[pos + 2]]));
        pos += 3;
        if pos + count * 2 > body.len() {
            return Err(ProtoError::MalformedFrame(
                "truncated OAF confirm session list".into(),
            ));
        }
        let mut session_ids = Vec::with_capacity(count);
        for _ in 0..count {
            session_ids.push(u16::from_be_bytes([body[pos], body[pos + 1]]));
            pos += 2;
        }
        Ok(Self {
            acceptor_id,
            initiator_id,
            profile,
            status,
            session_ids,
        })
    }
}

/// Randomly allocate a fresh OAF session ID in `32..=1023` not present in `used`.
pub fn allocate_session_id(used: &HashSet<u16>) -> Result<u16> {
    let mut rng = rand::rngs::OsRng;
    for _ in 0..64 {
        let candidate = rng.gen_range(OAF_SESSION_MIN..=OAF_SESSION_MAX);
        if !used.contains(&candidate) {
            return Ok(candidate);
        }
    }
    (OAF_SESSION_MIN..=OAF_SESSION_MAX)
        .find(|id| !used.contains(id))
        .ok_or_else(|| ProtoError::InvalidField {
            field: "session_id",
            detail: "no free OAF session IDs in 32..=1023".into(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epi_offer_answer_roundtrip_and_trailing_bytes_ignored() {
        let ep = "OAFP_M0123456789ABCDEF0123456789ABCD";
        assert_eq!(ep.len(), 36);
        let offer = EpiMessage::pc_offer(ep, "CachyOS").expect("pc_offer");
        let wire = offer.encode().expect("encode");
        let dec = EpiMessage::decode(&wire).expect("decode");
        assert_eq!(dec, offer);

        // Simulate peer Answer (`0x02`) with 2 trailing garbage bytes after tlvCount TLVs.
        let mut ans = offer.clone();
        ans.msg_type = EPI_MSG_ANSWER;
        let mut ans_wire = ans.encode().expect("encode ans");
        ans_wire.extend_from_slice(&[0xde, 0xad]);
        let ans_dec = EpiMessage::decode(&ans_wire).expect("decode ans with trailing bytes");
        assert_eq!(ans_dec, ans);
    }

    #[test]
    fn demux_0x02_hazard_prefers_confirmed_oaf_session() {
        // Session 140 with version=0, has_control_header=false, control=0 encodes to [0x02, 0x30].
        let hdr = OafTransportHeader {
            version: 0,
            has_control_header: false,
            session_id: 140,
            control: 0,
        }
        .encode()
        .expect("encode hdr");
        assert_eq!(hdr, [0x02, 0x30]);

        let mut frame = vec![hdr[0], hdr[1]];
        frame.extend_from_slice(&[0x04; 64]); // long enough to look like EPI if misclassified

        let mut sessions = HashSet::new();
        sessions.insert(140);

        // Before EPI completes, `0x02` is classified as EPI Answer.
        assert_eq!(
            classify_panta_frame(&frame, false, &HashSet::new()),
            PantaFrameKind::EpiAnswer
        );
        // After EPI completes with session 140 confirmed, it MUST dispatch as OafData.
        assert_eq!(
            classify_panta_frame(&frame, true, &sessions),
            PantaFrameKind::OafData { session_id: 140 }
        );
    }

    #[test]
    fn ksc_mutual_auth_deterministic_vector_and_length_checks() {
        let ksc = [0x42u8; 16];
        let client_rc2 = *b"12345678";
        let server_rc2 = *b"87654321";
        let client_fc = 0x0102_0304_0506_0708u64;
        let server_time = 1_735_000_000u64;

        let req = KscAuthRequest {
            platform: 1,
            client_rc2,
            client_fc,
            client_mac: compute_ksc_request_mac(&ksc, &client_rc2, client_fc),
            device_id: [0xa1, 0xb2, 0xc3, 0xd4, 0xe5, 0xf6],
            alias: [0x10; 6],
        };
        let req_wire = req.encode();
        assert_eq!(req_wire.len(), KSC_AUTH_REQ_LEN);
        let req_dec = KscAuthRequest::decode(&req_wire).expect("decode 0x10");
        assert!(req_dec.verify_mac(&ksc));
        assert_eq!(req_dec.device_id_hex_upper(), "A1B2C3D4E5F6");
        assert!(!req_dec.verify_mac(&[0x99u8; 16]));

        let resp = KscAuthResponse::build(1, &ksc, &client_rc2, server_rc2, server_time);
        let resp_wire = resp.encode();
        assert_eq!(resp_wire.len(), KSC_AUTH_RESP_LEN);
        assert_eq!(
            KscAuthResponse::decode(&resp_wire).expect("decode 0x11"),
            resp
        );

        let confirm = KscAuthConfirm {
            platform: 1,
            reserved: 0,
            confirm_mac: compute_ksc_confirm_mac(&ksc, &server_rc2, client_fc),
        };
        let conf_wire = confirm.encode();
        assert_eq!(conf_wire.len(), KSC_AUTH_CONFIRM_LEN);
        let conf_dec = KscAuthConfirm::decode(&conf_wire).expect("decode 0x12");
        assert!(conf_dec.verify_mac(&ksc, &server_rc2, client_fc));

        // Exact-length checks reject truncated or padded frames.
        assert!(KscAuthRequest::decode(&req_wire[..37]).is_err());
        assert!(KscAuthConfirm::decode(&conf_wire[..10]).is_err());
    }

    #[test]
    fn profile_agent_and_oaf_session_roundtrip_and_bounds() {
        let profiles = default_pc_profiles();
        let p_wire = encode_profile_advertise(&profiles);
        assert_eq!(p_wire.len(), 93);
        let decoded_profiles: Vec<String> = decode_profile_advertise(&p_wire)
            .expect("profiles")
            .into_iter()
            .map(|p| p.profile)
            .collect();
        let expected_profiles: Vec<String> = profiles.iter().map(|p| p.profile.clone()).collect();
        assert_eq!(decoded_profiles, expected_profiles);

        let agents = vec![
            AgentEntry {
                handle: 0x0001,
                profile: PROFILE_UNITE.into(),
                role: 0x14,
            },
            AgentEntry {
                handle: 0x0002,
                profile: PROFILE_OSHARE.into(),
                role: 0x14,
            },
        ];
        let a_wire = encode_agent_register(&agents);
        assert_eq!(decode_agent_register(&a_wire).expect("agents"), agents);

        let req = OafSessionRequest {
            acceptor_id: 1,
            initiator_id: 2,
            profile: PROFILE_OSHARE.into(),
            infos: vec![
                OafSessionInfo {
                    session_id: 140,
                    channel_id: 104,
                    qos: [5, 1, 0],
                },
                OafSessionInfo {
                    session_id: 141,
                    channel_id: 110,
                    qos: [4, 1, 0],
                },
            ],
        };
        let req_wire = req.encode().expect("encode oaf req");
        assert_eq!(
            OafSessionRequest::decode(&req_wire).expect("decode oaf req"),
            req
        );

        // Reserved session ID < 32 must be rejected.
        let bad_req = OafSessionRequest {
            acceptor_id: 1,
            initiator_id: 2,
            profile: PROFILE_UNITE.into(),
            infos: vec![OafSessionInfo {
                session_id: 31,
                channel_id: 0,
                qos: [0, 0, 0],
            }],
        };
        assert!(bad_req.encode().is_err());

        let conf = OafSessionConfirm {
            acceptor_id: 1,
            initiator_id: 2,
            profile: PROFILE_UNITE.into(),
            status: 0,
            session_ids: vec![140],
        };
        let conf_wire = conf.encode();
        assert_eq!(
            OafSessionConfirm::decode(&conf_wire).expect("decode conf"),
            conf
        );
    }
}
