//! SCP (Secure Connection Protocol) 12-byte wire frame header parser & encoder.

use crate::{ProtoError, Result};

pub const SCP_HEADER_LEN: usize = 12;
pub const SCP_RAW0_MAGIC: u8 = 0x40;
pub const SCP_RAW1_BASE: u8 = 0x30;
pub const SCP_FLAG_BUSINESS: u8 = 0x01;
pub const SCP_FLAG_RESPONSE: u8 = 0x04;
pub const SCP_FLAG_ENCRYPTED: u8 = 0x08;
/// Fixed 4-byte tail marker: `0x7b 0x08` + varint(2349) = `[0x7b, 0x08, 0xad, 0x12]`.
pub const SCP_HEADER_TAIL: [u8; 4] = [0x7b, 0x08, 0xad, 0x12];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScpFrameHeader {
    pub raw1: u8,
    pub payload_len: u16,
    pub flags: u16,
    pub reserved: u16,
}

impl ScpFrameHeader {
    pub fn new(raw1_flags: u8, payload_len: u16) -> Self {
        Self {
            raw1: SCP_RAW1_BASE | (raw1_flags & 0x0f),
            payload_len,
            flags: 0,
            reserved: 0,
        }
    }

    pub fn is_business(&self) -> bool {
        (self.raw1 & SCP_FLAG_BUSINESS) != 0
    }

    pub fn is_response(&self) -> bool {
        (self.raw1 & SCP_FLAG_RESPONSE) != 0
    }

    pub fn is_encrypted(&self) -> bool {
        (self.raw1 & SCP_FLAG_ENCRYPTED) != 0
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        if buf.len() < SCP_HEADER_LEN {
            return Err(ProtoError::MalformedFrame(format!(
                "SCP header truncated: {} < {SCP_HEADER_LEN}",
                buf.len()
            )));
        }
        if buf[0] != SCP_RAW0_MAGIC {
            return Err(ProtoError::MalformedFrame(format!(
                "invalid SCP raw0 magic: 0x{:02x}",
                buf[0]
            )));
        }
        if (buf[1] & 0xf0) != SCP_RAW1_BASE {
            return Err(ProtoError::MalformedFrame(format!(
                "invalid SCP raw1 base nibble: 0x{:02x}",
                buf[1]
            )));
        }
        if buf[8..12] != SCP_HEADER_TAIL {
            return Err(ProtoError::MalformedFrame(format!(
                "unexpected SCP header tail: {:02x?}",
                &buf[8..12]
            )));
        }
        Ok(Self {
            raw1: buf[1],
            payload_len: u16::from_be_bytes([buf[2], buf[3]]),
            flags: u16::from_be_bytes([buf[4], buf[5]]),
            reserved: u16::from_be_bytes([buf[6], buf[7]]),
        })
    }

    pub fn encode(&self) -> [u8; SCP_HEADER_LEN] {
        let len_be = self.payload_len.to_be_bytes();
        let flags_be = self.flags.to_be_bytes();
        let res_be = self.reserved.to_be_bytes();
        [
            SCP_RAW0_MAGIC,
            self.raw1,
            len_be[0],
            len_be[1],
            flags_be[0],
            flags_be[1],
            res_be[0],
            res_be[1],
            SCP_HEADER_TAIL[0],
            SCP_HEADER_TAIL[1],
            SCP_HEADER_TAIL[2],
            SCP_HEADER_TAIL[3],
        ]
    }
}
