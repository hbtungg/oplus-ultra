//! Panta / OAF transport header framing and explicit connection state machine.

use crate::{ProtoError, Result};
use serde::{Deserialize, Serialize};

pub const OAF_SESSION_MIN: u16 = 32;
pub const OAF_SESSION_MAX: u16 = 1023;
pub const DBR_PROACTIVE_DELAY_MS: u64 = 350;

pub const PROFILE_FILETRANSFER: &str = "system:filetransfer";
pub const PROFILE_STREAMTRANSFER: &str = "system:streamtransfer";
pub const PROFILE_UNITE: &str = "app:unite.oplus.onet";
pub const PROFILE_OSHARE: &str = "app:oshare.win.agent";

/// Explicit connection lifecycle state machine to eliminate handshake races.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionState {
    Disconnected,
    Discovering,
    Handshaking,
    /// Unite session confirmed; awaiting peer DBR HELLO or proactive 350ms bootstrap.
    DbrPending,
    Ready,
}

impl ConnectionState {
    pub fn can_transition_to(self, next: Self) -> bool {
        use ConnectionState::*;
        matches!(
            (self, next),
            (Disconnected, Discovering | Handshaking)
                | (Discovering, Handshaking | Disconnected)
                | (Handshaking, DbrPending | Disconnected)
                | (DbrPending, Ready | Disconnected)
                | (Ready, Disconnected)
        )
    }
}

/// 2-byte OAF transport header preceding DBR frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OafTransportHeader {
    pub version: u8,
    pub has_control_header: bool,
    pub session_id: u16,
    pub control: u8,
}

impl OafTransportHeader {
    pub fn encode(&self) -> Result<[u8; 2]> {
        if self.session_id > OAF_SESSION_MAX {
            return Err(ProtoError::InvalidField {
                field: "session_id",
                detail: format!("must be <= {OAF_SESSION_MAX}, got {}", self.session_id),
            });
        }
        let b0 = (((self.session_id >> 6) as u8) & 0x0f)
            | ((self.has_control_header as u8) << 4)
            | ((self.version & 0x07) << 5);
        let b1 = (((self.session_id & 0x3f) as u8) << 2) | (self.control & 0x03);
        Ok([b0, b1])
    }

    pub fn decode(wire: [u8; 2]) -> Self {
        let version = (wire[0] >> 5) & 0x07;
        let has_control_header = ((wire[0] >> 4) & 0x01) != 0;
        let session_id = (u16::from(wire[0] & 0x0f) << 6) | u16::from(wire[1] >> 2);
        let control = wire[1] & 0x03;
        Self {
            version,
            has_control_header,
            session_id,
            control,
        }
    }
}

/// Validate that a dynamically allocated OAF session ID falls outside reserved `0..=31`.
pub fn is_valid_dynamic_session_id(sid: u16) -> bool {
    (OAF_SESSION_MIN..=OAF_SESSION_MAX).contains(&sid)
}

/// Normalize 6-byte device ID hex casing across SCP (uppercase) and Panta 0x10 (lowercase).
pub fn normalize_device_id(id: &str) -> String {
    id.trim().to_ascii_uppercase()
}
