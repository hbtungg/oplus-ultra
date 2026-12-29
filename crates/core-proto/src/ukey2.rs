//! UKEY2 P-256 ECDH, HKDF-SHA256 key derivation, and AES-256-GCM for SCP `SyncSecure`.

use crate::scp_wire::{
    pb_read_bytes, pb_read_tag, pb_read_varint, pb_skip_field, pb_write_bytes, pb_write_str,
    pb_write_tag, pb_write_varint,
};
use crate::{ProtoError, Result};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use p256::ecdh::diffie_hellman;
use p256::elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
use p256::{EncodedPoint, PublicKey, SecretKey};
use rand::RngCore;
use sha2::{Digest, Sha256, Sha512};

pub const UKEY2_NEXT_PROTOCOL: &str = "AES_256_CBC-HMAC_SHA256";
pub const UKEY2_HANDSHAKE_CIPHER_P256_SHA512: i32 = 100;

pub const UKEY2_MSG_ALERT: i32 = 1;
pub const UKEY2_MSG_CLIENT_INIT: i32 = 2;
pub const UKEY2_MSG_SERVER_INIT: i32 = 3;
pub const UKEY2_MSG_CLIENT_FINISH: i32 = 4;

/// P-256 keypair used during a single UKEY2 handshake.
#[derive(Clone)]
pub struct Ukey2KeyPair {
    secret: SecretKey,
    public: PublicKey,
}

impl Ukey2KeyPair {
    pub fn generate() -> Self {
        let secret = SecretKey::random(&mut rand::rngs::OsRng);
        let public = secret.public_key();
        Self { secret, public }
    }

    /// Construct deterministically from a 32-byte P-256 scalar (for test vectors).
    pub fn from_secret_bytes(bytes: &[u8; 32]) -> Result<Self> {
        let secret = SecretKey::from_slice(bytes)
            .map_err(|e| ProtoError::Crypto(format!("invalid P-256 secret scalar: {e}")))?;
        let public = secret.public_key();
        Ok(Self { secret, public })
    }

    pub fn public_xy(&self) -> Result<([u8; 32], [u8; 32])> {
        let pt = self.public.to_encoded_point(false);
        let x_arr = pt
            .x()
            .ok_or_else(|| ProtoError::Crypto("missing P-256 x coordinate".into()))?;
        let y_arr = pt
            .y()
            .ok_or_else(|| ProtoError::Crypto("missing P-256 y coordinate".into()))?;
        let mut x = [0u8; 32];
        let mut y = [0u8; 32];
        x.copy_from_slice(&x_arr[..]);
        y.copy_from_slice(&y_arr[..]);
        Ok((x, y))
    }

    pub fn diffie_hellman_raw(&self, peer_public: &PublicKey) -> [u8; 32] {
        let shared = diffie_hellman(self.secret.to_nonzero_scalar(), peer_public.as_affine());
        let mut out = [0u8; 32];
        out.copy_from_slice(shared.raw_secret_bytes());
        out
    }
}

/// Normalize a protobuf big-endian unsigned/signed coordinate byte slice to 32 bytes.
fn normalize_coord_32(raw: &[u8]) -> Result<[u8; 32]> {
    let trimmed = if raw.len() == 33 && raw[0] == 0x00 {
        &raw[1..]
    } else {
        raw
    };
    if trimmed.len() > 32 {
        return Err(ProtoError::Crypto(format!(
            "P-256 coordinate too long: {} bytes",
            trimmed.len()
        )));
    }
    let mut out = [0u8; 32];
    out[32 - trimmed.len()..].copy_from_slice(trimmed);
    Ok(out)
}

pub fn public_key_from_xy(x: &[u8], y: &[u8]) -> Result<PublicKey> {
    let x32 = normalize_coord_32(x)?;
    let y32 = normalize_coord_32(y)?;
    let pt = EncodedPoint::from_affine_coordinates(&x32.into(), &y32.into(), false);
    Option::<PublicKey>::from(PublicKey::from_encoded_point(&pt))
        .ok_or_else(|| ProtoError::Crypto("invalid P-256 public key point".into()))
}

// ---------------------------------------------------------------------------
// UKEY2 Wire Protobuf Structures
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ukey2Message {
    pub message_type: i32,
    pub message_data: Vec<u8>,
}

impl Ukey2Message {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.message_data.len() + 12);
        pb_write_tag(&mut out, 1, 0);
        pb_write_varint(&mut out, self.message_type as u64);
        if !self.message_data.is_empty() {
            pb_write_bytes(&mut out, 2, &self.message_data);
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut pos = 0;
        let mut message_type = 0i32;
        let mut message_data = Vec::new();
        while pos < buf.len() {
            let (field, wt) = pb_read_tag(buf, &mut pos)?;
            match (field, wt) {
                (1, 0) => message_type = pb_read_varint(buf, &mut pos)? as i32,
                (2, 2) => message_data = pb_read_bytes(buf, &mut pos)?.to_vec(),
                (_, other) => pb_skip_field(buf, &mut pos, other)?,
            }
        }
        if message_type == 0 {
            return Err(ProtoError::MissingField("ukey2.message_type"));
        }
        Ok(Self {
            message_type,
            message_data,
        })
    }

    /// Extract the 12-byte AES-256-GCM nonce from field 2 (`message_data[0..12]`)
    /// of a `ClientFinished` outer `Ukey2Message`.
    pub fn gcm_nonce(&self) -> Result<[u8; 12]> {
        if self.message_data.len() < 12 {
            return Err(ProtoError::InvalidField {
                field: "Ukey2Message.message_data",
                detail: format!(
                    "need >= 12 bytes for GCM nonce, got {}",
                    self.message_data.len()
                ),
            });
        }
        let mut nonce = [0u8; 12];
        nonce.copy_from_slice(&self.message_data[..12]);
        Ok(nonce)
    }
}

/// Decoded UKEY2 Alert (`Ukey2Message.message_type == 1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ukey2Alert {
    pub alert_type: i32,
    pub error_message: String,
}

impl Ukey2Alert {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.alert_type != 0 {
            pb_write_tag(&mut out, 1, 0);
            pb_write_varint(&mut out, self.alert_type as u64);
        }
        if !self.error_message.is_empty() {
            pb_write_str(&mut out, 2, &self.error_message);
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut pos = 0;
        let mut alert_type = 0i32;
        let mut error_message = String::new();
        while pos < buf.len() {
            let (field, wt) = pb_read_tag(buf, &mut pos)?;
            match (field, wt) {
                (1, 0) => alert_type = pb_read_varint(buf, &mut pos)? as i32,
                (2, 2) => {
                    error_message =
                        String::from_utf8_lossy(pb_read_bytes(buf, &mut pos)?).into_owned()
                }
                (_, other) => pb_skip_field(buf, &mut pos, other)?,
            }
        }
        Ok(Self {
            alert_type,
            error_message,
        })
    }
}

fn check_ukey2_type(msg: &Ukey2Message, expected: i32, expected_name: &str) -> Result<()> {
    if msg.message_type == UKEY2_MSG_ALERT {
        let detail = match Ukey2Alert::decode(&msg.message_data) {
            Ok(a) => format!(
                "UKEY2 Alert(type={}, msg='{}')",
                a.alert_type, a.error_message
            ),
            Err(_) => "UKEY2 Alert(malformed body)".to_string(),
        };
        return Err(ProtoError::InvalidField {
            field: "ukey2.message_type",
            detail,
        });
    }
    if msg.message_type != expected {
        return Err(ProtoError::InvalidField {
            field: "ukey2.message_type",
            detail: format!(
                "expected {expected_name} ({expected}), got {}",
                msg.message_type
            ),
        });
    }
    Ok(())
}

/// Encode a 32-byte unsigned big-endian P-256 coordinate as a non-negative two's-complement
/// byte array (matching Java `BigInteger.toByteArray()` expected by Android UKEY2).
fn encode_signed_be_coord(coord: &[u8; 32]) -> Vec<u8> {
    if coord[0] & 0x80 != 0 {
        let mut out = Vec::with_capacity(33);
        out.push(0x00);
        out.extend_from_slice(coord);
        out
    } else {
        coord.to_vec()
    }
}

fn encode_generic_p256_key(x: &[u8; 32], y: &[u8; 32]) -> Vec<u8> {
    let x_be = encode_signed_be_coord(x);
    let y_be = encode_signed_be_coord(y);
    let mut ec = Vec::with_capacity(x_be.len() + y_be.len() + 8);
    pb_write_bytes(&mut ec, 1, &x_be);
    pb_write_bytes(&mut ec, 2, &y_be);

    let mut generic = Vec::with_capacity(ec.len() + 8);
    pb_write_tag(&mut generic, 1, 0);
    pb_write_varint(&mut generic, 1); // EC_P256
    pb_write_bytes(&mut generic, 2, &ec);
    generic
}

fn decode_generic_p256_key(buf: &[u8]) -> Result<PublicKey> {
    let mut pos = 0;
    let mut key_type = 0u64;
    let mut ec_bytes: Option<&[u8]> = None;
    while pos < buf.len() {
        let (field, wt) = pb_read_tag(buf, &mut pos)?;
        match (field, wt) {
            (1, 0) => key_type = pb_read_varint(buf, &mut pos)?,
            (2, 2) => ec_bytes = Some(pb_read_bytes(buf, &mut pos)?),
            (_, other) => pb_skip_field(buf, &mut pos, other)?,
        }
    }
    if key_type != 1 {
        return Err(ProtoError::InvalidField {
            field: "GenericPublicKey.type",
            detail: format!("expected EC_P256 (1), got {key_type}"),
        });
    }
    let ec = ec_bytes.ok_or(ProtoError::MissingField("ec_p256_public_key"))?;
    let mut epos = 0;
    let mut x: Option<&[u8]> = None;
    let mut y: Option<&[u8]> = None;
    while epos < ec.len() {
        let (field, wt) = pb_read_tag(ec, &mut epos)?;
        match (field, wt) {
            (1, 2) => x = Some(pb_read_bytes(ec, &mut epos)?),
            (2, 2) => y = Some(pb_read_bytes(ec, &mut epos)?),
            (_, other) => pb_skip_field(ec, &mut epos, other)?,
        }
    }
    public_key_from_xy(
        x.ok_or(ProtoError::MissingField("ec_p256.x"))?,
        y.ok_or(ProtoError::MissingField("ec_p256.y"))?,
    )
}

pub fn encode_client_finished(keypair: &Ukey2KeyPair) -> Result<Vec<u8>> {
    let mut iv_spec = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut iv_spec);
    encode_client_finished_with_iv(keypair, &iv_spec)
}

/// Encode `Ukey2Message(CLIENT_FINISH, Ukey2ClientFinished { f1: public_key, f2: iv_spec })`.
pub fn encode_client_finished_with_iv(
    keypair: &Ukey2KeyPair,
    iv_spec: &[u8; 12],
) -> Result<Vec<u8>> {
    let (x, y) = keypair.public_xy()?;
    let gpk = encode_generic_p256_key(&x, &y);
    let mut inner = Vec::with_capacity(gpk.len() + iv_spec.len() + 8);
    pb_write_bytes(&mut inner, 1, &gpk);
    pb_write_bytes(&mut inner, 2, iv_spec);
    Ok(Ukey2Message {
        message_type: UKEY2_MSG_CLIENT_FINISH,
        message_data: inner,
    }
    .encode())
}

pub fn decode_client_finished(raw_ukey2_msg: &[u8]) -> Result<PublicKey> {
    let (pk, _) = decode_client_finished_with_iv(raw_ukey2_msg)?;
    Ok(pk)
}

/// Decode `Ukey2ClientFinished`, returning `(peer_public_key, gcm_nonce)`.
/// Uses `Ukey2ClientFinished.iv_spec[0..12]` (`f2`) when present, falling back to
/// `Ukey2Message.message_data[0..12]`.
pub fn decode_client_finished_with_iv(raw_ukey2_msg: &[u8]) -> Result<(PublicKey, [u8; 12])> {
    let msg = Ukey2Message::decode(raw_ukey2_msg)?;
    check_ukey2_type(&msg, UKEY2_MSG_CLIENT_FINISH, "ClientFinished")?;
    let mut pos = 0;
    let mut gpk: Option<&[u8]> = None;
    let mut iv_spec: Option<&[u8]> = None;
    while pos < msg.message_data.len() {
        let (field, wt) = pb_read_tag(&msg.message_data, &mut pos)?;
        match (field, wt) {
            (1, 2) => gpk = Some(pb_read_bytes(&msg.message_data, &mut pos)?),
            (2, 2) => iv_spec = Some(pb_read_bytes(&msg.message_data, &mut pos)?),
            (_, other) => pb_skip_field(&msg.message_data, &mut pos, other)?,
        }
    }
    let pk =
        decode_generic_p256_key(gpk.ok_or(ProtoError::MissingField("ClientFinished.public_key"))?)?;
    let nonce = match iv_spec {
        Some(iv) if iv.len() >= 12 => {
            let mut n = [0u8; 12];
            n.copy_from_slice(&iv[..12]);
            n
        }
        _ => msg.gcm_nonce()?,
    };
    Ok((pk, nonce))
}

pub fn encode_client_init(random: &[u8; 32], raw_client_finished: &[u8]) -> Vec<u8> {
    let commitment = Sha512::digest(raw_client_finished);
    let mut cc = Vec::with_capacity(72);
    pb_write_tag(&mut cc, 1, 0);
    pb_write_varint(&mut cc, UKEY2_HANDSHAKE_CIPHER_P256_SHA512 as u64);
    pb_write_bytes(&mut cc, 2, &commitment);

    let mut inner = Vec::with_capacity(140);
    pb_write_tag(&mut inner, 1, 0);
    pb_write_varint(&mut inner, 1); // f1: version = 1
    pb_write_bytes(&mut inner, 2, random); // f2: random (32B)
    pb_write_bytes(&mut inner, 3, &cc); // f3: cipher_commitments
    pb_write_str(&mut inner, 4, UKEY2_NEXT_PROTOCOL); // f4: next_protocol

    Ukey2Message {
        message_type: UKEY2_MSG_CLIENT_INIT,
        message_data: inner,
    }
    .encode()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedClientInit {
    pub version: u32,
    pub random: [u8; 32],
    pub p256_commitment: Vec<u8>,
    pub next_protocol: String,
}

pub fn decode_client_init(raw_ukey2_msg: &[u8]) -> Result<DecodedClientInit> {
    let msg = Ukey2Message::decode(raw_ukey2_msg)?;
    check_ukey2_type(&msg, UKEY2_MSG_CLIENT_INIT, "ClientInit")?;
    let mut pos = 0;
    let mut version = 0u32;
    let mut random: Option<[u8; 32]> = None;
    let mut p256_commitment: Option<Vec<u8>> = None;
    let mut next_protocol = String::new();

    while pos < msg.message_data.len() {
        let (field, wt) = pb_read_tag(&msg.message_data, &mut pos)?;
        match (field, wt) {
            (1, 0) => version = pb_read_varint(&msg.message_data, &mut pos)? as u32,
            (2, 2) => {
                let raw = pb_read_bytes(&msg.message_data, &mut pos)?;
                let arr: [u8; 32] = raw.try_into().map_err(|_| ProtoError::InvalidField {
                    field: "ClientInit.random",
                    detail: format!("expected 32 bytes, got {}", raw.len()),
                })?;
                random = Some(arr);
            }
            (3, 2) => {
                let cc = pb_read_bytes(&msg.message_data, &mut pos)?;
                let mut cpos = 0;
                let mut cipher = 0i32;
                let mut comm = Vec::new();
                while cpos < cc.len() {
                    let (cf, cwt) = pb_read_tag(cc, &mut cpos)?;
                    match (cf, cwt) {
                        (1, 0) => cipher = pb_read_varint(cc, &mut cpos)? as i32,
                        (2, 2) => comm = pb_read_bytes(cc, &mut cpos)?.to_vec(),
                        (_, other) => pb_skip_field(cc, &mut cpos, other)?,
                    }
                }
                if cipher == UKEY2_HANDSHAKE_CIPHER_P256_SHA512 {
                    p256_commitment = Some(comm);
                }
            }
            (4, 2) => {
                next_protocol =
                    String::from_utf8_lossy(pb_read_bytes(&msg.message_data, &mut pos)?)
                        .into_owned();
            }
            (_, other) => pb_skip_field(&msg.message_data, &mut pos, other)?,
        }
    }

    Ok(DecodedClientInit {
        version,
        random: random.ok_or(ProtoError::MissingField("ClientInit.random"))?,
        p256_commitment: p256_commitment
            .ok_or(ProtoError::MissingField("ClientInit.p256_commitment"))?,
        next_protocol,
    })
}

pub fn encode_server_init(random: &[u8; 32], keypair: &Ukey2KeyPair) -> Result<Vec<u8>> {
    let (x, y) = keypair.public_xy()?;
    let gpk = encode_generic_p256_key(&x, &y);
    let mut inner = Vec::with_capacity(140);
    pb_write_tag(&mut inner, 1, 0);
    pb_write_varint(&mut inner, 1); // version = 1
    pb_write_bytes(&mut inner, 2, random);
    pb_write_tag(&mut inner, 3, 0);
    pb_write_varint(&mut inner, UKEY2_HANDSHAKE_CIPHER_P256_SHA512 as u64);
    pb_write_bytes(&mut inner, 4, &gpk);

    Ok(Ukey2Message {
        message_type: UKEY2_MSG_SERVER_INIT,
        message_data: inner,
    }
    .encode())
}

pub fn decode_server_init(raw_ukey2_msg: &[u8]) -> Result<PublicKey> {
    let msg = Ukey2Message::decode(raw_ukey2_msg)?;
    check_ukey2_type(&msg, UKEY2_MSG_SERVER_INIT, "ServerInit")?;
    let mut pos = 0;
    let mut gpk: Option<&[u8]> = None;
    while pos < msg.message_data.len() {
        let (field, wt) = pb_read_tag(&msg.message_data, &mut pos)?;
        match (field, wt) {
            (4, 2) => gpk = Some(pb_read_bytes(&msg.message_data, &mut pos)?),
            (_, other) => pb_skip_field(&msg.message_data, &mut pos, other)?,
        }
    }
    decode_generic_p256_key(gpk.ok_or(ProtoError::MissingField("ServerInit.public_key"))?)
}

// ---------------------------------------------------------------------------
// HKDF-SHA256 Key Derivation & AES-256-GCM Cipher
// ---------------------------------------------------------------------------

/// Derive the 32-byte SCP AES-256-GCM key from the raw P-256 ECDH shared secret
/// and raw `ClientInit` / `ServerInit` wire bytes.
pub fn derive_scp_key(
    ecdh_shared_secret: &[u8],
    raw_client_init: &[u8],
    raw_server_init: &[u8],
) -> Result<[u8; 32]> {
    let ikm = Sha256::digest(ecdh_shared_secret);
    let hk1 = Hkdf::<Sha256>::new(Some(b"UKEY2 v1 next"), &ikm);
    let mut info = Vec::with_capacity(raw_client_init.len() + raw_server_init.len());
    info.extend_from_slice(raw_client_init);
    info.extend_from_slice(raw_server_init);
    let mut prk = [0u8; 32];
    hk1.expand(&info, &mut prk)
        .map_err(|e| ProtoError::Crypto(format!("HKDF stage 1 failed: {e}")))?;

    let d2d_salt = Sha256::digest(b"D2D");
    let hk2 = Hkdf::<Sha256>::new(Some(&d2d_salt), &prk);
    let mut scp_key = [0u8; 32];
    hk2.expand(b"client", &mut scp_key)
        .map_err(|e| ProtoError::Crypto(format!("HKDF stage 2 failed: {e}")))?;
    Ok(scp_key)
}

/// Encrypt SCP payload with AES-256-GCM (empty AAD, 16-byte tag appended).
pub fn scp_aes_gcm_encrypt(key: &[u8; 32], nonce: &[u8; 12], plaintext: &[u8]) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| ProtoError::Crypto(format!("AES-256-GCM key init: {e}")))?;
    cipher
        .encrypt(
            &Nonce::from(*nonce),
            Payload {
                msg: plaintext,
                aad: &[],
            },
        )
        .map_err(|_| ProtoError::Crypto("AES-256-GCM encrypt failed".into()))
}

/// Decrypt SCP payload with AES-256-GCM (empty AAD, 16-byte tag verified).
pub fn scp_aes_gcm_decrypt(
    key: &[u8; 32],
    nonce: &[u8; 12],
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>> {
    if ciphertext_and_tag.len() < 16 {
        return Err(ProtoError::Crypto(
            "AES-256-GCM ciphertext shorter than 16-byte tag".into(),
        ));
    }
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| ProtoError::Crypto(format!("AES-256-GCM key init: {e}")))?;
    cipher
        .decrypt(
            &Nonce::from(*nonce),
            Payload {
                msg: ciphertext_and_tag,
                aad: &[],
            },
        )
        .map_err(|_| ProtoError::Crypto("AES-256-GCM authentication tag mismatch".into()))
}

/// Verify that `raw_client_finished` matches the SHA-512 commitment from `ClientInit`.
pub fn verify_client_commitment(
    expected_commitment: &[u8],
    raw_client_finished: &[u8],
) -> Result<()> {
    let actual = Sha512::digest(raw_client_finished);
    if expected_commitment.len() != actual.len() {
        return Err(ProtoError::Crypto(
            "UKEY2 commitment length mismatch".into(),
        ));
    }
    let diff = expected_commitment
        .iter()
        .zip(actual.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff != 0 {
        return Err(ProtoError::Crypto("UKEY2 commitment mismatch".into()));
    }
    Ok(())
}

/// Generate a fresh 32-byte random nonce for UKEY2 init messages.
pub fn random_32() -> [u8; 32] {
    let mut out = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ukey2_deterministic_handshake_and_aes_gcm_vector() {
        let client_kp = Ukey2KeyPair::from_secret_bytes(&[0x11; 32]).expect("client kp");
        let server_kp = Ukey2KeyPair::from_secret_bytes(&[0x22; 32]).expect("server kp");
        let client_rand = [0xaa; 32];
        let server_rand = [0xbb; 32];
        let nonce = [
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
        ];

        let raw_cf = encode_client_finished(&client_kp).expect("cf");
        let raw_ci = encode_client_init(&client_rand, &raw_cf);
        let raw_si = encode_server_init(&server_rand, &server_kp).expect("si");

        let dec_ci = decode_client_init(&raw_ci).expect("decode ci");
        assert_eq!(dec_ci.next_protocol, UKEY2_NEXT_PROTOCOL);
        verify_client_commitment(&dec_ci.p256_commitment, &raw_cf).expect("commitment ok");

        let server_pub = decode_server_init(&raw_si).expect("decode si");
        let client_pub = decode_client_finished(&raw_cf).expect("decode cf");

        let client_shared = client_kp.diffie_hellman_raw(&server_pub);
        let server_shared = server_kp.diffie_hellman_raw(&client_pub);
        assert_eq!(client_shared, server_shared);

        let key_c = derive_scp_key(&client_shared, &raw_ci, &raw_si).expect("key_c");
        let key_s = derive_scp_key(&server_shared, &raw_ci, &raw_si).expect("key_s");
        assert_eq!(key_c, key_s);

        // Deterministic key derivation stability check: re-deriving yields exact same 32 bytes.
        let key_again = derive_scp_key(&client_shared, &raw_ci, &raw_si).expect("key_again");
        assert_eq!(key_c, key_again);

        let plaintext = b"{\"msg\":\"SyncSecure\",\"ksc\":\"00112233445566778899aabbccddeeff\"}";
        let ct = scp_aes_gcm_encrypt(&key_c, &nonce, plaintext).expect("encrypt");
        let pt = scp_aes_gcm_decrypt(&key_s, &nonce, &ct).expect("decrypt");
        assert_eq!(pt, plaintext);

        // Tampered ciphertext must fail authentication.
        let mut bad_ct = ct.clone();
        bad_ct[0] ^= 0xff;
        assert!(scp_aes_gcm_decrypt(&key_s, &nonce, &bad_ct).is_err());
    }

    #[test]
    fn ukey2_rejects_bad_commitment_and_short_nonce() {
        let client_kp = Ukey2KeyPair::from_secret_bytes(&[0x33; 32]).expect("kp");
        let raw_cf = encode_client_finished(&client_kp).expect("cf");
        let raw_ci = encode_client_init(&[0x55; 32], &raw_cf);
        let dec_ci = decode_client_init(&raw_ci).expect("decode ci");

        let mut tampered_cf = raw_cf.clone();
        if let Some(last) = tampered_cf.last_mut() {
            *last ^= 0x01;
        }
        assert!(verify_client_commitment(&dec_ci.p256_commitment, &tampered_cf).is_err());

        let short_msg = Ukey2Message {
            message_type: UKEY2_MSG_CLIENT_FINISH,
            message_data: vec![1, 2, 3],
        };
        assert!(short_msg.gcm_nonce().is_err());
        assert!(scp_aes_gcm_decrypt(&[0u8; 32], &[0u8; 12], &[0u8; 8]).is_err());

        // Real ClientFinished message carries >= 12 bytes in field 2 for GCM nonce.
        let cf_msg = Ukey2Message::decode(&raw_cf).expect("decode raw_cf");
        let nonce = cf_msg
            .gcm_nonce()
            .expect("extract 12-byte GCM nonce from field 2");
        assert_eq!(nonce, &cf_msg.message_data[..12]);
    }

    #[test]
    fn ukey2_decodes_alert_and_direct_server_init_in_scp_wrap() {
        use crate::scp_wire::{ScpMsgType, ScpWrapData, summarize_pb_fields};

        // Direct Ukey2Message inside ScpWrapData (no extra outer wrapper) decodes cleanly.
        let server_kp = Ukey2KeyPair::from_secret_bytes(&[0x44; 32]).expect("server kp");
        let raw_si = encode_server_init(&[0x77; 32], &server_kp).expect("si");
        let wrap = ScpWrapData::new(ScpMsgType::Ukey2Init, raw_si).encode();
        let dec_wrap = ScpWrapData::decode(&wrap).expect("decode wrap");
        assert_eq!(dec_wrap.kind(), ScpMsgType::Ukey2Init);
        let pub_key = decode_server_init(&dec_wrap.data).expect("decode direct ServerInit");
        assert_eq!(pub_key, server_kp.public);

        // Byte-level verification of ClientInit (f1..f4) and ClientFinished (f1 public_key + f2 iv_spec).
        let client_kp = Ukey2KeyPair::from_secret_bytes(&[0x55; 32]).expect("client kp");
        let iv = [0x99u8; 12];
        let raw_cf = encode_client_finished_with_iv(&client_kp, &iv).expect("cf");
        let (dec_pk, dec_iv) = decode_client_finished_with_iv(&raw_cf).expect("dec cf");
        assert_eq!(dec_pk, client_kp.public);
        assert_eq!(dec_iv, iv);

        let raw_ci = encode_client_init(&[0xab; 32], &raw_cf);
        let ci_msg = Ukey2Message::decode(&raw_ci).expect("decode ci msg");
        assert_eq!(ci_msg.message_type, UKEY2_MSG_CLIENT_INIT);
        assert_eq!(
            summarize_pb_fields(&ci_msg.message_data),
            "f1:varint=1, f2:bytes(32), f3:bytes(68), f4:bytes(23)"
        );

        // UKEY2 Alert inside ScpWrapData surfaces explicit alert details instead of missing field.
        let alert = Ukey2Alert {
            alert_type: 103,
            error_message: "BAD_NEXT_PROTOCOL".into(),
        };
        let alert_msg = Ukey2Message {
            message_type: UKEY2_MSG_ALERT,
            message_data: alert.encode(),
        }
        .encode();
        let err = decode_server_init(&alert_msg).unwrap_err();
        let err_str = err.to_string();
        assert!(err_str.contains("UKEY2 Alert(type=103"), "got: {err_str}");
        assert!(err_str.contains("BAD_NEXT_PROTOCOL"), "got: {err_str}");
    }
}
