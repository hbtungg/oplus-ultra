//! DBRouter (DBR) 61-byte header, HMAC-SHA512 key schedule, and AES-128-GCM frame cipher.

use crate::panta::OafTransportHeader;
use crate::{ProtoError, Result};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes128Gcm, Nonce};
use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha512;

type HmacSha512 = Hmac<Sha512>;

pub const DBR_HEADER_LEN: usize = 61;
pub const DBR_FLAG_PLAINTEXT: u8 = 0x00;
pub const DBR_FLAG_ENCRYPTED: u8 = 0x04;
pub const DBR_ENC_PREFIX_LEN: usize = 11; // transport(2) + flags(1) + enc_seq(8)
pub const DBR_DEFAULT_ROUTE_BYTE: u8 = 0x52;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbrPlainHeader {
    pub transport: OafTransportHeader,
    pub flags: u8,
    pub sender_id: [u8; 6],
    pub delivery_seq: u64,
    pub sender_id_dup: [u8; 6],
    pub peer_id: [u8; 6],
    pub route: [u8; 32],
}

impl DbrPlainHeader {
    pub fn new(
        transport: OafTransportHeader,
        sender_id: [u8; 6],
        peer_id: [u8; 6],
        delivery_seq: u64,
    ) -> Self {
        Self::with_route_head(transport, sender_id, peer_id, delivery_seq, DBR_DEFAULT_ROUTE_BYTE)
    }

    /// Build a DBR 61-byte header with the exact ColorOS routing block (`0x2a`/`0x52` data vs `0x03`/`0x51` control)
    /// and `peer_id` placed at `route[22..28]`.
    pub fn with_route_head(
        transport: OafTransportHeader,
        sender_id: [u8; 6],
        peer_id: [u8; 6],
        delivery_seq: u64,
        route_head: u8,
    ) -> Self {
        const ROUTE_DATA: [u8; 32] = [
            0x2a, 0x05, 0x00, 0x00, 0xff, 0x00, 0x00, 0x00, 0xff, 0x00, 0x00, 0x00, 0xff, 0x00,
            0x00, 0x00, 0xff, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00,
        ];
        const ROUTE_CONTROL: [u8; 32] = [
            0x03, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0x00, 0x00, 0x00, 0xff, 0x00,
            0x00, 0x00, 0xff, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00,
        ];
        let mut route = if matches!(route_head, 0x2a | 0x52) {
            ROUTE_DATA
        } else {
            ROUTE_CONTROL
        };
        route[0] = route_head;
        route[22..28].copy_from_slice(&peer_id);
        Self {
            transport,
            flags: DBR_FLAG_PLAINTEXT,
            sender_id,
            delivery_seq,
            sender_id_dup: sender_id,
            peer_id,
            route,
        }
    }

    pub fn encode(&self) -> Result<[u8; DBR_HEADER_LEN]> {
        let mut out = [0u8; DBR_HEADER_LEN];
        let tr = self.transport.encode()?;
        out[0..2].copy_from_slice(&tr);
        out[2] = self.flags;
        out[3..9].copy_from_slice(&self.sender_id);
        out[9..17].copy_from_slice(&self.delivery_seq.to_be_bytes());
        out[17..23].copy_from_slice(&self.sender_id_dup);
        out[23..29].copy_from_slice(&self.peer_id);
        out[29..61].copy_from_slice(&self.route);
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        if buf.len() < DBR_HEADER_LEN {
            return Err(ProtoError::MalformedFrame(format!(
                "DBR header truncated: {} < {DBR_HEADER_LEN}",
                buf.len()
            )));
        }
        Ok(Self {
            transport: OafTransportHeader::decode([buf[0], buf[1]]),
            flags: buf[2],
            sender_id: buf[3..9].try_into().unwrap(),
            delivery_seq: u64::from_be_bytes(buf[9..17].try_into().unwrap()),
            sender_id_dup: buf[17..23].try_into().unwrap(),
            peer_id: buf[23..29].try_into().unwrap(),
            route: buf[29..61].try_into().unwrap(),
        })
    }
}

/// Encode a plaintext DBR frame (61-byte header + UTF-8 JSON payload).
pub fn encode_plain_dbr_frame(header: &DbrPlainHeader, json_payload: &str) -> Result<Vec<u8>> {
    let hdr = header.encode()?;
    let mut out = Vec::with_capacity(DBR_HEADER_LEN + json_payload.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(json_payload.as_bytes());
    Ok(out)
}

/// Decode a plaintext DBR frame into `(header, json_payload)`.
pub fn decode_plain_dbr_frame(buf: &[u8]) -> Result<(DbrPlainHeader, &str)> {
    let header = DbrPlainHeader::decode(buf)?;
    let json_str = std::str::from_utf8(&buf[DBR_HEADER_LEN..])
        .map_err(|e| ProtoError::MalformedFrame(format!("DBR payload not valid UTF-8: {e}")))?;
    Ok((header, json_str))
}

// ---------------------------------------------------------------------------
// Per-Frame AES-128-GCM Key Schedule & Cipher
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DbrKeyMaterial {
    pub key: [u8; 16],
    pub iv: [u8; 12],
    pub aad: [u8; 20],
}

/// Derive AES-128-GCM `(key, iv, aad)` for a single DBR frame using `HMAC-SHA512`.
pub fn derive_dbr_frame_keys(
    ksc: &[u8; 16],
    client_rc2: &[u8; 8],
    server_rc2: &[u8; 8],
    enc_seq: &[u8; 8],
) -> DbrKeyMaterial {
    let mut mac = <HmacSha512 as Mac>::new_from_slice(ksc).expect("HMAC accepts any key length");
    mac.update(client_rc2);
    mac.update(server_rc2);
    mac.update(enc_seq);
    let digest = mac.finalize().into_bytes();

    let mut key = [0u8; 16];
    let mut iv = [0u8; 12];
    let mut aad = [0u8; 20];
    key.copy_from_slice(&digest[0..16]);
    iv.copy_from_slice(&digest[16..28]);
    aad.copy_from_slice(&digest[28..48]);
    DbrKeyMaterial { key, iv, aad }
}

/// Encrypt an inner DBR payload into an encrypted business frame:
/// `transport(2) + flags(1, bit 0x04) + enc_seq(8) + ciphertext_and_16B_tag`.
pub fn encrypt_dbr_frame_with_seq(
    ksc: &[u8; 16],
    client_rc2: &[u8; 8],
    server_rc2: &[u8; 8],
    transport: OafTransportHeader,
    enc_seq: u64,
    inner_plaintext: &[u8],
) -> Result<Vec<u8>> {
    let tr = transport.encode()?;
    let seq_bytes = enc_seq.to_be_bytes();
    let km = derive_dbr_frame_keys(ksc, client_rc2, server_rc2, &seq_bytes);

    let cipher = Aes128Gcm::new_from_slice(&km.key)
        .map_err(|e| ProtoError::Crypto(format!("AES-128-GCM key init: {e}")))?;
    let ct = cipher
        .encrypt(
            &Nonce::from(km.iv),
            Payload {
                msg: inner_plaintext,
                aad: &km.aad,
            },
        )
        .map_err(|_| ProtoError::Crypto("DBR AES-128-GCM encrypt failed".into()))?;

    let mut out = Vec::with_capacity(DBR_ENC_PREFIX_LEN + ct.len());
    out.extend_from_slice(&tr);
    out.push(DBR_FLAG_ENCRYPTED);
    out.extend_from_slice(&seq_bytes);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Decrypt an encrypted DBR business frame, returning `(transport, enc_seq, inner_plaintext)`.
pub fn decrypt_dbr_frame(
    ksc: &[u8; 16],
    client_rc2: &[u8; 8],
    server_rc2: &[u8; 8],
    wire: &[u8],
) -> Result<(OafTransportHeader, u64, Vec<u8>)> {
    if wire.len() < DBR_ENC_PREFIX_LEN + 16 {
        return Err(ProtoError::MalformedFrame(format!(
            "encrypted DBR frame truncated: {} < {}",
            wire.len(),
            DBR_ENC_PREFIX_LEN + 16
        )));
    }
    if (wire[2] & DBR_FLAG_ENCRYPTED) == 0 {
        return Err(ProtoError::InvalidField {
            field: "dbr.flags",
            detail: format!("expected encrypted bit 0x04, got 0x{:02x}", wire[2]),
        });
    }
    let transport = OafTransportHeader::decode([wire[0], wire[1]]);
    let seq_bytes: [u8; 8] = wire[3..11].try_into().unwrap();
    let enc_seq = u64::from_be_bytes(seq_bytes);
    let km = derive_dbr_frame_keys(ksc, client_rc2, server_rc2, &seq_bytes);

    let cipher = Aes128Gcm::new_from_slice(&km.key)
        .map_err(|e| ProtoError::Crypto(format!("AES-128-GCM key init: {e}")))?;
    let pt = cipher
        .decrypt(
            &Nonce::from(km.iv),
            Payload {
                msg: &wire[DBR_ENC_PREFIX_LEN..],
                aad: &km.aad,
            },
        )
        .map_err(|_| ProtoError::Crypto("DBR AES-128-GCM authentication tag mismatch".into()))?;
    Ok((transport, enc_seq, pt))
}

/// Stateful per-connection DBR cipher ensuring strictly monotonic `delivery_seq` and `enc_seq`.
#[derive(Debug, Clone)]
pub struct DbrCipherState {
    ksc: [u8; 16],
    client_rc2: [u8; 8],
    server_rc2: [u8; 8],
    next_delivery_seq: u64,
    next_enc_seq: u64,
}

impl DbrCipherState {
    pub fn new(ksc: [u8; 16], client_rc2: [u8; 8], server_rc2: [u8; 8]) -> Self {
        Self {
            ksc,
            client_rc2,
            server_rc2,
            next_delivery_seq: 1,
            next_enc_seq: 1,
        }
    }

    /// Encode a plaintext 61-byte DBR DataBus frame (`flags=0x00`, exact ColorOS route block)
    /// with strictly monotonic `delivery_seq` for `app:unite.oplus.onet`.
    pub fn encode_plaintext_databus_json(
        &mut self,
        transport: OafTransportHeader,
        sender_id: [u8; 6],
        peer_id: [u8; 6],
        route_head: u8,
        json_payload: &str,
    ) -> Result<Vec<u8>> {
        let dseq = self.next_delivery_seq;
        self.next_delivery_seq = self.next_delivery_seq.wrapping_add(1).max(1);
        let hdr = DbrPlainHeader::with_route_head(transport, sender_id, peer_id, dseq, route_head);
        encode_plain_dbr_frame(&hdr, json_payload)
    }

    pub fn encrypt_business_json(
        &mut self,
        transport: OafTransportHeader,
        sender_id: [u8; 6],
        peer_id: [u8; 6],
        json_payload: &str,
    ) -> Result<Vec<u8>> {
        let dseq = self.next_delivery_seq;
        self.next_delivery_seq = self.next_delivery_seq.wrapping_add(1).max(1);
        let eseq = self.next_enc_seq;
        self.next_enc_seq = self.next_enc_seq.wrapping_add(1).max(1);

        let inner_hdr = DbrPlainHeader::new(transport, sender_id, peer_id, dseq);
        let inner = encode_plain_dbr_frame(&inner_hdr, json_payload)?;
        encrypt_dbr_frame_with_seq(
            &self.ksc,
            &self.client_rc2,
            &self.server_rc2,
            transport,
            eseq,
            &inner,
        )
    }

    /// Encrypt a raw control payload (e.g., OShare TL-mode-2 `BLOCK_ACK`) with monotonic `enc_seq`.
    pub fn encrypt_control_bytes(
        &mut self,
        transport: OafTransportHeader,
        control_payload: &[u8],
    ) -> Result<Vec<u8>> {
        let eseq = self.next_enc_seq;
        self.next_enc_seq = self.next_enc_seq.wrapping_add(1).max(1);
        encrypt_dbr_frame_with_seq(
            &self.ksc,
            &self.client_rc2,
            &self.server_rc2,
            transport,
            eseq,
            control_payload,
        )
    }

    pub fn decrypt_business_frame(
        &self,
        wire: &[u8],
    ) -> Result<(OafTransportHeader, u64, Vec<u8>)> {
        decrypt_dbr_frame(&self.ksc, &self.client_rc2, &self.server_rc2, wire)
    }
}

/// Locate and validate the outer UTF-8 JSON object inside a decrypted DBR payload.
/// Safely skips any binary header bytes (even if they contain `0x7b` `'{'`).
pub fn extract_json_envelope(decrypted: &[u8]) -> Result<&str> {
    let mut idx = 0;
    while idx < decrypted.len() {
        if decrypted[idx] == b'{'
            && let Ok(candidate) = std::str::from_utf8(&decrypted[idx..])
        {
            let trimmed = candidate.trim_end_matches('\0').trim();
            if let Some(end) = find_balanced_json_object_end(trimmed) {
                let obj = &trimmed[..end];
                if serde_json::from_str::<serde_json::Value>(obj).is_ok() {
                    return Ok(obj);
                }
            }
        }
        idx += 1;
    }
    Err(ProtoError::MalformedFrame(
        "no valid outer JSON envelope found in decrypted DBR payload".into(),
    ))
}

fn find_balanced_json_object_end(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, ch) in s.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i + ch.len_utf8());
                }
            }
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Proactive ColorOS 17 DBR Bootstrap Payloads
// ---------------------------------------------------------------------------

pub fn build_dbr_bootstrap_envelopes(local_pdid: &str, device_name: &str) -> Vec<(u8, String)> {
    let our_hex = local_pdid.trim().to_ascii_uppercase();
    let link_info = format!(
        "{{\n\t\"mPayLoad\":\t{{\n\t\t\"mDeviceIdBondMap\":\t{{\n\t\t\t\"1\":\t\"{our_hex}\"\n\t\t}},\n\t\t\"mDeviceName\":\t\"{device_name}\",\n\t\t\"mLinkCost\":\t2,\n\t\t\"mLinkType\":\t16,\n\t\t\"mMprMode\":\t0,\n\t\t\"mOnetId\":\t\"{our_hex}\",\n\t\t\"mProtocol\":\t1\n\t}},\n\t\"mPayLoadType\":\t1\n}}"
    );
    let topic_sync = json!({
        "dbs_msg_to_device": "",
        "dbs_msg_priority": 1,
        "dbs_msg_type": "msg_topic_sync",
        "dbs_msg_encrypt": true,
        "dbs_msg_payload": {
            "pub": [
                { "dbs_topic_name": "Oplus_HeySynergy_PcConnect_SyncNotification_Subscriber", "dbs_topic_tag": 0 },
                { "dbs_topic_name": "Oplus_MacConnect", "dbs_topic_tag": 0 },
                { "dbs_topic_name": "Oplus_Cast", "dbs_topic_tag": 0 }
            ],
            "sub": [
                { "dbs_topic_name": "Oplus_HeySynergy_PcConnect_SyncNotification_Publisher", "dbs_topic_tag": 0 },
                { "dbs_topic_name": "Oplus_MacConnect", "dbs_topic_tag": 0 },
                { "dbs_topic_name": "Oplus_Cast", "dbs_topic_tag": 0 }
            ]
        }
    })
    .to_string();
    let screen_status = r#"{"data_sync_msg_encrypt":false,"data_sync_msg_id":"","data_sync_msg_module":15001,"data_sync_msg_payload":"{\"device_screen_status\":true}","data_sync_msg_priority":-1,"data_sync_msg_type":"15001"}"#.to_string();
    let pc_ability = json!({
        "PCVersion": "15.10.22",
        "CastAbility": 1000,
        "GameCastAbility": 1000,
        "Synergy_CastUnlock_Version": 2000,
        "crossdeviceClipboardVersion": 1200,
        "ScreenShareAbility": 1000,
        "Notice_ClipBoard": 0,
        "Notice_CrossDevice": 0,
        "Notice_MaterialFlow": 0,
        "ScreenShareArrange": 0,
        "Synergy_CastUnlock_Mode": "every",
        "OSType": "Windows",
        "OSVersion": "Windows 11",
    })
    .to_string();

    let mut out = vec![
        (0x03, link_info),
        (0x2a, topic_sync),
        (0x51, screen_status),
        (
            0x52,
            crate::databus::topic_data_json(
                "Oplus_MacConnect",
                r#"{"key":"MacClientVersion","value":"15.10.22"}"#,
            ),
        ),
        (
            0x52,
            crate::databus::topic_data_json(
                "Oplus_MacConnect",
                r#"{"key":"Notice_CrossDevice","type":20,"value":"1"}"#,
            ),
        ),
        (
            0x52,
            crate::databus::topic_data_json(
                "Oplus_MacConnect",
                &format!(r#"{{"key":"pcAbility","value":{pc_ability}}}"#),
            ),
        ),
        (
            0x52,
            crate::databus::topic_data_json(
                "Oplus_MacConnect",
                r#"{"key":"clipboard_state_first_time","value":"{\"crossdeviceClipboardVersion\":\"1200\",\"source\":\"windows\",\"state\":1}"}"#,
            ),
        ),
        (
            0x52,
            crate::databus::topic_data_json(
                "Oplus_MacConnect",
                r#"{"key":"clipboard_state_first_time","value":"{\"crossdeviceClipboardVersion\":\"1000\",\"source\":\"windows\",\"state\":1}"}"#,
            ),
        ),
        (
            0x52,
            crate::databus::topic_data_json(
                "Oplus_MacConnect",
                r#"{"key":"clipboard_state_active","type":20,"value":"{\"crossdeviceClipboardVersion\":\"1200\",\"state\":1,\"source\":\"windows\"}"}"#,
            ),
        ),
        (
            0x52,
            crate::databus::topic_data_json(
                "Oplus_MacConnect",
                r#"{"key":"Synergy_CastUnlock_Version","value":"2000"}"#,
            ),
        ),
        (
            0x52,
            crate::databus::topic_data_json(
                "Oplus_MacConnect",
                r#"{"key":"Synergy_CastUnlock_Mode","value":"every"}"#,
            ),
        ),
    ];
    for notif in crate::databus::build_notification_subscriber_bootstrap() {
        out.push((0x52, notif));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dbr_plain_header_61_byte_roundtrip() {
        let tr = OafTransportHeader {
            version: 0,
            has_control_header: false,
            session_id: 140,
            control: 0,
        };
        let hdr = DbrPlainHeader::new(tr, [1, 2, 3, 4, 5, 6], [6, 5, 4, 3, 2, 1], 42);
        let json = r#"{"dbs_msg_type":"msg_normal_topic_data"}"#;
        let wire = encode_plain_dbr_frame(&hdr, json).expect("encode plain");
        assert_eq!(wire.len(), DBR_HEADER_LEN + json.len());
        let (dec_hdr, dec_json) = decode_plain_dbr_frame(&wire).expect("decode plain");
        assert_eq!(dec_hdr, hdr);
        assert_eq!(dec_json, json);

        // Truncated header fails cleanly.
        assert!(DbrPlainHeader::decode(&wire[..60]).is_err());
    }

    #[test]
    fn dbr_aes128_gcm_deterministic_vector_and_tamper_rejection() {
        let ksc = [0x11u8; 16];
        let client_rc2 = *b"11223344";
        let server_rc2 = *b"55667788";
        let tr = OafTransportHeader {
            version: 0,
            has_control_header: false,
            session_id: 140,
            control: 0,
        };

        let km1 = derive_dbr_frame_keys(&ksc, &client_rc2, &server_rc2, &1u64.to_be_bytes());
        let km2 = derive_dbr_frame_keys(&ksc, &client_rc2, &server_rc2, &1u64.to_be_bytes());
        assert_eq!(km1, km2);

        let payload =
            b"inner-dbr-prefix\x7b{\"dbs_msg_type\":\"msg_normal_topic_data\",\"ok\":true}";
        let enc = encrypt_dbr_frame_with_seq(&ksc, &client_rc2, &server_rc2, tr, 1, payload)
            .expect("encrypt");
        let (dec_tr, dec_seq, dec_pt) =
            decrypt_dbr_frame(&ksc, &client_rc2, &server_rc2, &enc).expect("decrypt");
        assert_eq!(dec_tr, tr);
        assert_eq!(dec_seq, 1);
        assert_eq!(dec_pt, payload);

        // Binary prefix containing 0x7b ('{') must not misalign JSON extraction.
        let extracted = extract_json_envelope(&dec_pt).expect("extract json");
        assert_eq!(
            extracted,
            r#"{"dbs_msg_type":"msg_normal_topic_data","ok":true}"#
        );

        // Tampering with ciphertext or enc_seq fails GCM authentication.
        let mut tampered = enc.clone();
        tampered[DBR_ENC_PREFIX_LEN] ^= 0x01;
        assert!(decrypt_dbr_frame(&ksc, &client_rc2, &server_rc2, &tampered).is_err());

        // Truncated encrypted frame fails cleanly.
        assert!(decrypt_dbr_frame(&ksc, &client_rc2, &server_rc2, &enc[..20]).is_err());
    }

    #[test]
    fn dbr_cipher_state_monotonic_sequences() {
        let mut st = DbrCipherState::new([0x22; 16], *b"aaaaaaaa", *b"bbbbbbbb");
        let tr = OafTransportHeader {
            version: 0,
            has_control_header: false,
            session_id: 200,
            control: 0,
        };
        let f1 = st
            .encrypt_business_json(tr, [1; 6], [2; 6], r#"{"a":1}"#)
            .expect("f1");
        let f2 = st
            .encrypt_business_json(tr, [1; 6], [2; 6], r#"{"a":2}"#)
            .expect("f2");
        let (_, seq1, pt1) = st.decrypt_business_frame(&f1).expect("dec f1");
        let (_, seq2, pt2) = st.decrypt_business_frame(&f2).expect("dec f2");
        assert_eq!(seq1, 1);
        assert_eq!(seq2, 2);
        let (h1, _) = decode_plain_dbr_frame(&pt1).expect("h1");
        let (h2, _) = decode_plain_dbr_frame(&pt2).expect("h2");
        assert_eq!(h1.delivery_seq, 1);
        assert_eq!(h2.delivery_seq, 2);
    }
}
