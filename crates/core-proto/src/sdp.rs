//! SDP (Service Discovery Protocol) HTTP-like header frame parser & serializer.

use crate::{ProtoError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SDP_MULTICAST_ADDR: &str = "239.255.255.250";
pub const SDP_QUERY_PORT: u16 = 10150;
pub const SDP_ANNOUNCE_PORT: u16 = 10151;
pub const SDP_DEFAULT_CSP_PORT: u16 = 10152;
pub const SDP_NAMESPACE: &str = "scp.device";
pub const SDP_MAN: &str = "\"sdp/1\"";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SdpMethod {
    Query,
    Announce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceType {
    Pc,
    Phone,
    Tablet,
    Unknown(u8),
}

impl From<u8> for DeviceType {
    fn from(code: u8) -> Self {
        match code {
            6 => Self::Pc,
            8 => Self::Phone,
            10 => Self::Tablet,
            other => Self::Unknown(other),
        }
    }
}

impl From<DeviceType> for u8 {
    fn from(dt: DeviceType) -> Self {
        match dt {
            DeviceType::Pc => 6,
            DeviceType::Phone => 8,
            DeviceType::Tablet => 10,
            DeviceType::Unknown(v) => v,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdpPacket {
    pub method: SdpMethod,
    pub namespace: String,
    pub dsp_port: u16,
    pub csp_port: u16,
    pub dms: u8,
    pub pdid: String,
    pub account_digest: String,
    pub device_type: DeviceType,
    pub device_name: String,
    pub virtual_ip: Option<String>,
}

impl SdpPacket {
    /// Parse an SDP `QUERY * HTTP/1.1` or `ANNOUNCE * HTTP/1.1` frame.
    pub fn parse(raw: &str) -> Result<Self> {
        let mut lines = raw.lines().map(|l| l.trim_end_matches('\r'));
        let request_line = lines
            .next()
            .ok_or_else(|| ProtoError::MalformedFrame("empty SDP packet".into()))?;

        let method = if request_line.starts_with("QUERY ") {
            SdpMethod::Query
        } else if request_line.starts_with("ANNOUNCE ") {
            SdpMethod::Announce
        } else {
            return Err(ProtoError::MalformedFrame(format!(
                "unsupported SDP start line: {request_line}"
            )));
        };

        let mut headers = BTreeMap::new();
        for line in lines {
            if line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_uppercase(), v.trim().to_string());
            }
        }

        let get_req = |key: &'static str| -> Result<String> {
            headers
                .get(key)
                .cloned()
                .ok_or(ProtoError::MissingField(key))
        };

        let parse_u16 = |key: &'static str, default: Option<u16>| -> Result<u16> {
            match headers.get(key) {
                Some(v) => v.parse::<u16>().map_err(|e| ProtoError::InvalidField {
                    field: key,
                    detail: e.to_string(),
                }),
                None => default.ok_or(ProtoError::MissingField(key)),
            }
        };

        let pdid = get_req("PDID")?.to_ascii_uppercase();
        if pdid.len() != 12 || !pdid.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(ProtoError::InvalidField {
                field: "PDID",
                detail: format!("expected 12 hex chars, got '{pdid}'"),
            });
        }

        let dt_raw: u8 = headers.get("DT").and_then(|s| s.parse().ok()).unwrap_or(0);

        Ok(Self {
            method,
            namespace: headers
                .get("NS")
                .cloned()
                .unwrap_or_else(|| SDP_NAMESPACE.to_string()),
            dsp_port: parse_u16("DSP", Some(SDP_ANNOUNCE_PORT))?,
            csp_port: parse_u16("CSP", Some(SDP_DEFAULT_CSP_PORT))?,
            dms: headers.get("DMS").and_then(|s| s.parse().ok()).unwrap_or(0),
            pdid,
            account_digest: headers.get("AD").cloned().unwrap_or_default(),
            device_type: DeviceType::from(dt_raw),
            device_name: headers.get("DN").cloned().unwrap_or_default(),
            virtual_ip: headers.get("VIRTUAL_IP").cloned(),
        })
    }

    /// Serialize packet into wire-format HTTP/1.1 CRLF frame.
    pub fn to_wire(&self) -> String {
        let verb = match self.method {
            SdpMethod::Query => "QUERY",
            SdpMethod::Announce => "ANNOUNCE",
        };
        let dt: u8 = self.device_type.into();
        let mut out = format!(
            "{verb} * HTTP/1.1\r\nMAN: {SDP_MAN}\r\nNS: {}\r\nDSP: {}\r\nCSP: {}\r\nDMS: {}\r\nPDID: {}\r\nAD: {}\r\nDT: {dt}\r\nDN: {}\r\n",
            self.namespace,
            self.dsp_port,
            self.csp_port,
            self.dms,
            self.pdid,
            self.account_digest,
            self.device_name,
        );
        if let Some(ip) = &self.virtual_ip {
            out.push_str(&format!("VIRTUAL_IP: {ip}\r\n"));
        }
        out.push_str("\r\n");
        out
    }
}
