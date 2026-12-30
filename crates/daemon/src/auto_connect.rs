//! Persistent paired-device registry, daemon settings, and smart auto-connect loop.
//!
//! Reads paired devices from `$XDG_CONFIG_HOME/oplus-ultra/identity.json` (read-only;
//! never modifies `identity.json` or `oshare_mtls.json`), falls back to
//! `$XDG_CONFIG_HOME/oppo-connect/known-devices.json`, and persists runtime preferences
//! (`auto_connect`, `auto_check_updates`, updated `last_ip`/`last_port`) in
//! `$XDG_CONFIG_HOME/oplus-ultra/settings.json` (`0600`).

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::IpAddr;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::state::AppState;

/// Backoff schedule when a paired device is unreachable / off Wi-Fi.
pub const BACKOFF_SECS: &[u64] = &[5, 10, 20, 30, 60];
const INITIAL_STARTUP_DELAY: Duration = Duration::from_millis(1500);
const AUTO_CONNECT_DIAL_TIMEOUT: Duration = Duration::from_secs(3);

/// Monotonic epoch preventing overlapping auto-connect workers.
static AUTO_CONNECT_EPOCH: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDeviceRecord {
    pub pdid: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub last_ip: Option<String>,
    #[serde(default)]
    pub last_port: Option<u16>,
    #[serde(default = "default_true")]
    pub auto_connect: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ksc_hex: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonSettings {
    #[serde(default = "default_true")]
    pub auto_connect: bool,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub known_devices: HashMap<String, PairedDeviceRecord>,
}

impl Default for DaemonSettings {
    fn default() -> Self {
        Self {
            auto_connect: true,
            auto_check_updates: true,
            known_devices: HashMap::new(),
        }
    }
}

/// Read-only view of `$XDG_CONFIG_HOME/oplus-ultra/identity.json`.
#[derive(Debug, Deserialize)]
struct IdentityFileView {
    #[serde(default)]
    paired_devices: HashMap<String, IdentityPairedEntry>,
}

#[derive(Debug, Deserialize)]
struct IdentityPairedEntry {
    #[serde(default)]
    pdid: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    ksc_hex: Option<String>,
    #[serde(default)]
    last_ip: Option<String>,
    #[serde(default)]
    last_port: Option<u16>,
    #[serde(default)]
    auto_connect: Option<bool>,
}

fn decode_hex_16(hex: &str) -> Option<[u8; 16]> {
    let hex = hex.trim();
    if hex.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (idx, chunk) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let s = std::str::from_utf8(chunk).ok()?;
        out[idx] = u8::from_str_radix(s, 16).ok()?;
    }
    Some(out)
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Persists the negotiated 16-byte session KSC for a paired device in `settings.json` (`0600`)
/// so phone-initiated direct Panta reconnects authenticate immediately after reboot.
pub fn remember_paired_ksc(pdid: &str, ksc: &[u8]) {
    let pdid = pdid.trim().to_ascii_uppercase();
    if pdid.is_empty() || ksc.len() != 16 {
        return;
    }
    let mut settings = load_settings();
    let entry = settings
        .known_devices
        .entry(pdid.clone())
        .or_insert_with(|| PairedDeviceRecord {
            pdid: pdid.clone(),
            name: String::new(),
            last_ip: None,
            last_port: None,
            auto_connect: true,
            ksc_hex: None,
        });
    entry.ksc_hex = Some(encode_hex_lower(ksc));
    if let Err(err) = save_settings(&settings) {
        warn!("auto_connect: failed to persist paired KSC in settings.json: {err}");
    }
}

/// Returns `true` if `ip` matches any paired device's saved `last_ip` with `auto_connect` enabled.
pub fn is_paired_peer_ip(ip: &str) -> bool {
    let ip = ip.trim();
    if ip.is_empty() {
        return false;
    }
    load_paired_devices()
        .iter()
        .any(|rec| rec.auto_connect && rec.last_ip.as_deref() == Some(ip))
}

/// Returns the first paired device's saved LAN IPv4/IP address for unicast SDP announce on boot.
pub fn first_paired_lan_ip() -> Option<std::net::Ipv4Addr> {
    load_paired_devices().into_iter().find_map(|rec| {
        if !rec.auto_connect {
            return None;
        }
        rec.last_ip
            .as_deref()
            .and_then(|s| s.parse::<std::net::Ipv4Addr>().ok())
            .filter(|addr| !addr.is_loopback())
    })
}

/// Preloads paired device KSCs into `probe::SESSION_KSC` so phone-initiated fast reconnects
/// on the panta data channel authenticate immediately after a daemon restart.
///
/// Precedence per paired PDID:
/// 1. `settings.json` (`known_devices[pdid].ksc_hex`, freshest negotiated session KSC)
/// 2. `probe::KSC` (`~/.config/oppo-connect/ksc.bin` 16-byte key used by `reverse.rs`)
/// 3. `identity.json` (`paired_devices[pdid].ksc_hex`)
pub async fn preload_paired_kscs() {
    let local_ksc: Option<[u8; 16]> = crate::probe::KSC
        .as_ref()
        .ok()
        .and_then(|k| k.key.as_slice().try_into().ok());

    let mut id_kscs: HashMap<String, [u8; 16]> = HashMap::new();
    if let Ok(text) = fs::read_to_string(identity_json_path())
        && let Ok(id_file) = serde_json::from_str::<IdentityFileView>(&text)
    {
        for (key, entry) in id_file.paired_devices {
            let pdid = if entry.pdid.trim().is_empty() {
                key.trim().to_ascii_uppercase()
            } else {
                entry.pdid.trim().to_ascii_uppercase()
            };
            if !pdid.is_empty()
                && let Some(ksc_bytes) = entry.ksc_hex.as_deref().and_then(decode_hex_16)
            {
                id_kscs.insert(pdid, ksc_bytes);
            }
        }
    }

    for record in load_paired_devices() {
        let pdid = record.pdid.to_ascii_uppercase();
        if let Some(ksc_bytes) = record
            .ksc_hex
            .as_deref()
            .and_then(decode_hex_16)
            .or(local_ksc)
            .or_else(|| id_kscs.get(&pdid).copied())
        {
            crate::probe::remember_session_ksc(&pdid, &ksc_bytes).await;
            info!("auto_connect: preloaded paired KSC for {pdid}");
        }
    }
}

/// Read-only view of `$XDG_CONFIG_HOME/oppo-connect/known-devices.json`.
#[derive(Debug, Deserialize)]
struct LegacyKnownDevice {
    #[serde(default)]
    device_id: String,
    #[serde(default)]
    device_name: String,
    #[serde(default)]
    ip_address: Option<String>,
}

pub fn oplus_ultra_config_dir() -> PathBuf {
    crate::net_utils::config_dir().join("oplus-ultra")
}

pub fn identity_json_path() -> PathBuf {
    oplus_ultra_config_dir().join("identity.json")
}

pub fn settings_json_path() -> PathBuf {
    oplus_ultra_config_dir().join("settings.json")
}

pub fn legacy_known_devices_path() -> PathBuf {
    crate::net_utils::config_dir()
        .join("oppo-connect")
        .join("known-devices.json")
}

pub fn backoff_for_attempt(attempt: usize) -> Duration {
    let idx = attempt.min(BACKOFF_SECS.len() - 1);
    Duration::from_secs(BACKOFF_SECS[idx])
}

/// Loads `settings.json` if present; falls back to defaults on missing/corrupt file.
pub fn load_settings_from(path: &Path) -> DaemonSettings {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|err| {
            warn!("auto_connect: failed to parse {}: {err}", path.display());
            DaemonSettings::default()
        }),
        Err(_) => DaemonSettings::default(),
    }
}

pub fn load_settings() -> DaemonSettings {
    load_settings_from(&settings_json_path())
}

/// Atomically writes `settings.json` with `0600` permissions on Unix.
/// Never touches `identity.json` or `oshare_mtls.json`.
pub fn save_settings_to(path: &Path, settings: &DaemonSettings) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(dir)?;
    }
    let payload = serde_json::to_vec_pretty(settings)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;

    let tmp_path = path.with_extension("json.tmp");
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(&tmp_path)?;
    file.write_all(&payload)?;
    file.sync_all()?;
    drop(file);
    #[cfg(unix)]
    let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    fs::rename(&tmp_path, path)?;
    Ok(())
}

pub fn save_settings(settings: &DaemonSettings) -> std::io::Result<()> {
    save_settings_to(&settings_json_path(), settings)
}

/// Loads paired devices by merging:
/// 1. `$XDG_CONFIG_HOME/oppo-connect/known-devices.json` (legacy fallback)
/// 2. `$XDG_CONFIG_HOME/oplus-ultra/identity.json` (`paired_devices`, read-only)
/// 3. `$XDG_CONFIG_HOME/oplus-ultra/settings.json` (`known_devices`, freshest IP/port)
pub fn load_paired_devices_from(
    identity_path: &Path,
    legacy_path: &Path,
    settings_path: &Path,
) -> Vec<PairedDeviceRecord> {
    let mut merged: HashMap<String, PairedDeviceRecord> = HashMap::new();

    if let Ok(text) = fs::read_to_string(legacy_path)
        && let Ok(list) = serde_json::from_str::<Vec<LegacyKnownDevice>>(&text)
    {
        for item in list {
            let pdid = item.device_id.trim().to_ascii_uppercase();
            if pdid.is_empty() {
                continue;
            }
            merged.insert(
                pdid.clone(),
                PairedDeviceRecord {
                    pdid,
                    name: item.device_name,
                    last_ip: item.ip_address.filter(|ip| !ip.trim().is_empty()),
                    last_port: None,
                    auto_connect: true,
                    ksc_hex: None,
                },
            );
        }
    }

    if let Ok(text) = fs::read_to_string(identity_path)
        && let Ok(id_file) = serde_json::from_str::<IdentityFileView>(&text)
    {
        for (key, entry) in id_file.paired_devices {
            let pdid = if entry.pdid.trim().is_empty() {
                key.trim().to_ascii_uppercase()
            } else {
                entry.pdid.trim().to_ascii_uppercase()
            };
            if pdid.is_empty() {
                continue;
            }
            let record = merged.entry(pdid.clone()).or_insert_with(|| PairedDeviceRecord {
                pdid: pdid.clone(),
                name: String::new(),
                last_ip: None,
                last_port: None,
                auto_connect: true,
                ksc_hex: None,
            });
            if !entry.name.trim().is_empty() {
                record.name = entry.name;
            }
            if let Some(ip) = entry.last_ip.filter(|ip| !ip.trim().is_empty()) {
                record.last_ip = Some(ip);
            }
            if let Some(port) = entry.last_port.filter(|&p| p != 0) {
                record.last_port = Some(port);
            }
            if let Some(ac) = entry.auto_connect {
                record.auto_connect = ac;
            }
        }
    }

    let settings = load_settings_from(settings_path);
    for (key, entry) in settings.known_devices {
        let pdid = if entry.pdid.trim().is_empty() {
            key.trim().to_ascii_uppercase()
        } else {
            entry.pdid.trim().to_ascii_uppercase()
        };
        if pdid.is_empty() {
            continue;
        }
        let record = merged.entry(pdid.clone()).or_insert_with(|| PairedDeviceRecord {
            pdid: pdid.clone(),
            name: String::new(),
            last_ip: None,
            last_port: None,
            auto_connect: entry.auto_connect,
            ksc_hex: None,
        });
        if !entry.name.trim().is_empty() {
            record.name = entry.name;
        }
        if let Some(ip) = entry.last_ip.filter(|ip| !ip.trim().is_empty()) {
            record.last_ip = Some(ip);
        }
        if let Some(port) = entry.last_port.filter(|&p| p != 0) {
            record.last_port = Some(port);
        }
        if entry.ksc_hex.is_some() {
            record.ksc_hex = entry.ksc_hex;
        }
        record.auto_connect = entry.auto_connect;
    }

    let mut list: Vec<PairedDeviceRecord> = merged.into_values().collect();
    list.sort_by(|a, b| a.pdid.cmp(&b.pdid));
    list
}

pub fn load_paired_devices() -> Vec<PairedDeviceRecord> {
    load_paired_devices_from(
        &identity_json_path(),
        &legacy_known_devices_path(),
        &settings_json_path(),
    )
}

/// Persists an updated IP/name for a connected device in `settings.json`
/// without touching `identity.json`.
pub fn remember_connected_device(pdid: &str, name: &str, ip: Option<&str>, port: Option<u16>) {
    let pdid = pdid.trim().to_ascii_uppercase();
    if pdid.is_empty() {
        return;
    }
    let mut settings = load_settings();
    let entry = settings
        .known_devices
        .entry(pdid.clone())
        .or_insert_with(|| PairedDeviceRecord {
            pdid: pdid.clone(),
            name: String::new(),
            last_ip: None,
            last_port: None,
            auto_connect: true,
            ksc_hex: None,
        });
    if !name.trim().is_empty() {
        entry.name = name.to_string();
    }
    if let Some(ip) = ip.filter(|s| !s.trim().is_empty()) {
        // Ignore loopback (USB tunnel) when storing LAN last_ip if we already have one.
        let is_loopback = ip
            .parse::<IpAddr>()
            .map(|addr| addr.is_loopback())
            .unwrap_or(false);
        if !is_loopback {
            entry.last_ip = Some(ip.to_string());
        }
    }
    if let Some(p) = port.filter(|&p| p != 0) {
        entry.last_port = Some(p);
    }
    if let Err(err) = save_settings(&settings) {
        warn!("auto_connect: failed to persist settings.json: {err}");
    }
}

/// Background worker that automatically reconnects paired devices on daemon startup
/// and whenever SDP discovery spots a paired PDID.
///
/// Respects:
/// - `state.is_auto_connect_enabled()` (global toggle)
/// - `state.is_auto_connect_paused(&pdid)` (paused after manual Disconnect for this session)
/// - `AUTO_CONNECT_EPOCH` (prevents overlapping workers)
pub async fn run_auto_connect(state: AppState) {
    let my_epoch = AUTO_CONNECT_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;

    // Preload paired KSCs immediately so phone-initiated data channels can
    // authenticate without waiting for a new SCP handshake.
    preload_paired_kscs().await;

    // Wait briefly so TCP listeners and SDP announcer finish binding.
    tokio::time::sleep(INITIAL_STARTUP_DELAY).await;
    if AUTO_CONNECT_EPOCH.load(Ordering::SeqCst) != my_epoch {
        return;
    }

    let mut event_rx = state.event_sender.subscribe();
    let mut attempt: usize = 0;

    // Trigger an immediate SDP discovery scan on startup so DHCP IP changes are caught fast.
    if state.is_auto_connect_enabled() {
        state.request_discovery();
    }

    loop {
        if AUTO_CONNECT_EPOCH.load(Ordering::SeqCst) != my_epoch {
            debug!("auto_connect: epoch superseded ({my_epoch}), exiting worker");
            return;
        }

        let mut made_progress = false;
        let mut had_eligible_disconnected = false;

        if state.is_auto_connect_enabled() {
            let paired = load_paired_devices();
            let discovered = state.list_discovered_devices();

            for record in paired {
                if AUTO_CONNECT_EPOCH.load(Ordering::SeqCst) != my_epoch {
                    return;
                }
                if !record.auto_connect {
                    continue;
                }
                let pdid = record.pdid.to_ascii_uppercase();
                if state.is_auto_connect_paused(&pdid).await {
                    debug!("auto_connect: skipping {pdid} (manually disconnected this session)");
                    continue;
                }
                if state.devices.read().await.contains_key(&pdid) {
                    continue;
                }

                had_eligible_disconnected = true;

                // Prefer freshly discovered IP/port matching exact PDID (handles DHCP changes);
                // fallback to saved `last_ip`.
                let discovered_match = discovered
                    .iter()
                    .find(|d| d.device_id.eq_ignore_ascii_case(&pdid));

                let target: Option<(IpAddr, u16, &'static str)> =
                    if let Some(d) = discovered_match {
                        d.ip_address.parse::<IpAddr>().ok().map(|ip| {
                            let port = if d.port == 0 {
                                crate::reverse::REVERSE_SCP_PORT
                            } else {
                                d.port
                            };
                            (ip, port, "sdp_discovery")
                        })
                    } else {
                        record
                            .last_ip
                            .as_deref()
                            .and_then(|s| s.parse::<IpAddr>().ok())
                            .map(|ip| {
                                let port = record
                                    .last_port
                                    .filter(|&p| p != 0)
                                    .unwrap_or(crate::reverse::REVERSE_SCP_PORT);
                                (ip, port, "last_ip")
                            })
                    };

                let Some((ip, port, source)) = target else {
                    continue;
                };

                info!(
                    "auto_connect: attempting {pdid} ({}) via {source} at {ip}:{port} (attempt #{})",
                    record.name,
                    attempt + 1
                );

                match crate::reverse::connect_reconnect_with_port_timeout(
                    ip,
                    port,
                    pdid.clone(),
                    state.clone(),
                    AUTO_CONNECT_DIAL_TIMEOUT,
                )
                .await
                {
                    Ok(()) => {
                        info!("auto_connect: connected to paired device {pdid} ({ip}:{port})");
                        made_progress = true;
                        attempt = 0;
                    }
                    Err(err) => {
                        debug!("auto_connect: {pdid} ({ip}:{port}) attempt failed: {err}");
                        // Ask SDP announcer to re-probe so we catch a DHCP IP change.
                        state.request_discovery();
                    }
                }
            }
        }

        let wait_duration = if !had_eligible_disconnected {
            attempt = 0;
            Duration::from_secs(30)
        } else if made_progress {
            attempt = 0;
            Duration::from_secs(10)
        } else {
            let delay = backoff_for_attempt(attempt);
            attempt = attempt.saturating_add(1);
            delay
        };

        let sleep = tokio::time::sleep(wait_duration);
        tokio::pin!(sleep);

        loop {
            tokio::select! {
                _ = &mut sleep => break,
                _ = state.auto_connect_notify.notified() => {
                    attempt = 0;
                    break;
                }
                evt = event_rx.recv() => {
                    match evt {
                        Ok(raw) => {
                            if should_wake_for_event(&raw, &state).await {
                                info!("auto_connect: paired device spotted via discovery, waking immediately");
                                attempt = 0;
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    }
                }
            }
        }
    }
}

async fn should_wake_for_event(raw: &str, state: &AppState) -> bool {
    if !state.is_auto_connect_enabled() {
        return false;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    let event = val.get("event").and_then(|v| v.as_str()).unwrap_or_default();
    if event != "discovered_devices_updated" {
        return false;
    }
    let Some(devices) = val
        .get("data")
        .and_then(|d| d.get("devices"))
        .and_then(|v| v.as_array())
    else {
        return false;
    };

    let paired = load_paired_devices();
    let connected = state.devices.read().await;
    for dev in devices {
        let Some(id) = dev.get("device_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let id_upper = id.to_ascii_uppercase();
        if connected.contains_key(&id_upper) {
            continue;
        }
        if state.is_auto_connect_paused(&id_upper).await {
            continue;
        }
        if paired
            .iter()
            .any(|p| p.auto_connect && p.pdid.eq_ignore_ascii_case(&id_upper))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_schedule_caps_at_60s() {
        assert_eq!(backoff_for_attempt(0), Duration::from_secs(5));
        assert_eq!(backoff_for_attempt(1), Duration::from_secs(10));
        assert_eq!(backoff_for_attempt(2), Duration::from_secs(20));
        assert_eq!(backoff_for_attempt(3), Duration::from_secs(30));
        assert_eq!(backoff_for_attempt(4), Duration::from_secs(60));
        assert_eq!(backoff_for_attempt(10), Duration::from_secs(60));
    }

    #[test]
    fn merges_identity_and_settings_without_modifying_identity() {
        let dir = tempfile::tempdir().unwrap();
        let identity_path = dir.path().join("identity.json");
        let legacy_path = dir.path().join("known-devices.json");
        let settings_path = dir.path().join("settings.json");

        let identity_content = r#"{
            "pdid": "AABBCCDDEEFF",
            "device_name": "test-pc",
            "paired_devices": {
                "112233445566": {
                    "pdid": "112233445566",
                    "name": "Find X8",
                    "ksc_hex": "00112233445566778899aabbccddeeff",
                    "last_ip": "192.168.1.42"
                }
            }
        }"#;
        fs::write(&identity_path, identity_content).unwrap();

        let paired = load_paired_devices_from(&identity_path, &legacy_path, &settings_path);
        assert_eq!(paired.len(), 1);
        assert_eq!(paired[0].pdid, "112233445566");
        assert_eq!(paired[0].name, "Find X8");
        assert_eq!(paired[0].last_ip.as_deref(), Some("192.168.1.42"));
        assert!(paired[0].auto_connect);

        // Save settings with updated IP and verify identity.json is completely untouched.
        let mut settings = DaemonSettings::default();
        settings.known_devices.insert(
            "112233445566".to_string(),
            PairedDeviceRecord {
                pdid: "112233445566".to_string(),
                name: "Find X8".to_string(),
                last_ip: Some("192.168.1.99".to_string()),
                last_port: Some(10152),
                auto_connect: true,
                ksc_hex: None,
            },
        );
        save_settings_to(&settings_path, &settings).unwrap();

        let merged = load_paired_devices_from(&identity_path, &legacy_path, &settings_path);
        assert_eq!(merged[0].last_ip.as_deref(), Some("192.168.1.99"));
        assert_eq!(fs::read_to_string(&identity_path).unwrap(), identity_content);

        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&settings_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[tokio::test]
    async fn manual_disconnect_pauses_auto_connect_until_resumed() {
        let state = AppState::new();
        assert!(!state.is_auto_connect_paused("112233445566").await);

        state.pause_auto_connect("112233445566").await;
        assert!(state.is_auto_connect_paused("112233445566").await);
        assert!(state.is_auto_connect_paused("112233445566".to_lowercase().as_str()).await);

        state.resume_auto_connect("112233445566").await;
        assert!(!state.is_auto_connect_paused("112233445566").await);
    }
}
