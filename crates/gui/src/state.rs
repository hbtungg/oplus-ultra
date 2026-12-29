use crate::i18n::Message;
use oplus_ultra_daemon::cast::control::CastLockStatus;
use oplus_ultra_daemon::file_share::FileTransferRecord;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

fn default_reverse_port() -> u16 {
    oplus_ultra_daemon::reverse::REVERSE_SCP_PORT
}

fn default_discovered_connect_type() -> String {
    "wifi".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DeviceInfo {
    pub device_id: String,
    pub device_name: String,
    pub device_model: String,
    #[serde(default)]
    pub device_type: String,
    pub brand: String,
    pub os_version: String,
    pub battery: u8,
    pub is_charging: bool,
    pub connect_type: String,
    pub ip_address: Option<String>,
    pub is_connected: bool,
    pub last_seen: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredDevice {
    pub device_id: String,
    pub device_name: String,
    pub device_type: String,
    pub ip_address: String,
    #[serde(default = "default_reverse_port")]
    pub port: u16,
    #[serde(default)]
    pub last_seen: u64,
    #[serde(default = "default_discovered_connect_type")]
    pub connect_type: String,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub active_devices: usize,
    pub daemon_version: String,
    pub running: bool,
    #[serde(default = "default_true")]
    pub auto_connect: bool,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDevicePayload {
    pub device_id: String,
    pub device_name: String,
    pub device_model: String,
    pub brand: String,
    pub device_type: String,
    pub os_version: String,
    pub battery_level: u8,
    pub battery_charging: bool,
    pub connect_type: String,
    pub lan_ip: String,
    pub local_ip: String,
    pub device_address: String,
    pub support_link_change: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CastStatus {
    pub device_id: String,
    pub local_addr: Option<std::net::SocketAddr>,
    pub status: Option<CastSessionStatus>,
    #[serde(default)]
    pub lock: CastLockStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CastSessionStatus {
    pub state: String,
    #[serde(default)]
    pub connection_ids: Vec<u64>,
    #[serde(default)]
    pub peer_roles: HashMap<u64, String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpandCastStatus {
    pub device_id: String,
    pub status: String,
    pub tablet_width: Option<u32>,
    pub tablet_height: Option<u32>,
    pub local_addr: Option<std::net::SocketAddr>,
    pub connection_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum CastIncoming {
    Signaling(serde_json::Value),
    Control(serde_json::Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastPhase {
    Idle,
    Probing,
    Starting,
    Waiting,
    Negotiating,
    Displaying,
    Stopping,
    Failed,
}

#[derive(Debug, Clone)]
pub enum CastEvent {
    Phase(CastPhase),
    Displaying { width: u32, height: u32 },
    Error(Message),
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileTransfersSnapshot {
    pub ready: bool,
    #[serde(default)]
    pub ready_device_ids: Vec<String>,
    pub download_dir: String,
    #[serde(default)]
    pub transfers: Vec<FileTransferRecord>,
}
