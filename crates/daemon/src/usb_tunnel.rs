//! USB / ADB High-Speed Tunnel monitor for O+ Connect on Linux.
//!
//! Periodically polls `adb devices -l` (zero work when `adb` is absent or no
//! phone is attached), establishes `adb forward` (PC -> Phone SCP 10152) and
//! `adb reverse` (Phone -> PC control/data/OShare ports), reads the device's
//! marketing name, and exposes it as a `"usb"` discovered peer on `127.0.0.1`
//! without disrupting any existing Wi-Fi session.

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tracing::{debug, info, warn};

use crate::state::{AppState, DiscoveredDevice};

const POLL_INTERVAL: Duration = Duration::from_secs(3);
const ADB_CMD_TIMEOUT: Duration = Duration::from_secs(4);
const BASE_LOCAL_SCP_PORT: u16 = 10162;
const MAX_LOCAL_SCP_PORTS: u16 = 16;
const PHONE_SCP_PORT: u16 = 10152;
const REVERSE_PORTS: &[u16] = &[10150, 46888, 46890, 46999, 47888, 47999, 48888, 48999];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbDeviceStatus {
    pub serial: String,
    /// `"device"`, `"unauthorized"`, `"offline"`, `"no_permissions"`, etc.
    pub state: String,
    pub model: String,
    pub brand: String,
    pub device_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_scp_port: Option<u16>,
    pub forwarded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedAdbLine {
    serial: String,
    state: String,
    model: String,
}

struct ActiveTunnel {
    local_scp_port: u16,
    device_id: String,
    device_name: String,
    model: String,
    brand: String,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Parses the output of `adb devices -l` into structured entries.
pub fn parse_adb_devices_output(stdout: &str) -> Vec<UsbDeviceStatus> {
    parse_adb_lines(stdout)
        .into_iter()
        .map(|line| UsbDeviceStatus {
            serial: line.serial.clone(),
            state: line.state,
            device_name: if !line.model.is_empty() {
                line.model.replace('_', " ")
            } else {
                line.serial
            },
            model: line.model,
            brand: String::new(),
            local_scp_port: None,
            forwarded: false,
        })
        .collect()
}

fn parse_adb_lines(stdout: &str) -> Vec<ParsedAdbLine> {
    let mut out = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with("List of devices")
            || line.starts_with('*')
        {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(serial) = parts.next() else { continue };
        let Some(state_tok) = parts.next() else {
            continue;
        };
        // Skip network ADB devices (`ip:port`) — we only tunnel physical USB devices.
        if serial.contains(':') {
            continue;
        }
        let mut state = state_tok.to_string();
        let mut model = String::new();
        for tok in parts {
            if tok == "permissions" && state == "no" {
                state = "no_permissions".to_string();
            } else if let Some(val) = tok.strip_prefix("model:") {
                model = val.to_string();
            }
        }
        out.push(ParsedAdbLine {
            serial: serial.to_string(),
            state,
            model,
        });
    }
    out
}

async fn run_adb(args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("adb");
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = tokio::time::timeout(ADB_CMD_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("adb {:?} timed out", args))?
        .map_err(|e| format!("failed to run adb: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("adb {:?} exited with {}", args, output.status)
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn adb_getprop(serial: &str, prop: &str) -> Option<String> {
    run_adb(&["-s", serial, "shell", "getprop", prop])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

async fn read_device_identity(serial: &str, fallback_model: &str) -> (String, String, String) {
    let brand = adb_getprop(serial, "ro.product.brand")
        .await
        .unwrap_or_default();
    let market_name = match adb_getprop(serial, "ro.vendor.oplus.market.name").await {
        Some(v) => Some(v),
        None => adb_getprop(serial, "ro.product.marketname").await,
    };
    let model = adb_getprop(serial, "ro.product.model")
        .await
        .unwrap_or_else(|| fallback_model.replace('_', " "));
    let name = market_name
        .filter(|s| !s.is_empty())
        .or_else(|| (!model.is_empty()).then(|| model.clone()))
        .unwrap_or_else(|| format!("USB Device ({serial})"));
    (name, model, brand)
}

async fn setup_tunnels(serial: &str, local_scp_port: u16) -> Result<(), String> {
    let local_spec = format!("tcp:{local_scp_port}");
    let remote_scp = format!("tcp:{PHONE_SCP_PORT}");
    run_adb(&["-s", serial, "forward", &local_spec, &remote_scp]).await?;

    for &port in REVERSE_PORTS {
        let spec = format!("tcp:{port}");
        if let Err(err) = run_adb(&["-s", serial, "reverse", &spec, &spec]).await {
            debug!("usb_tunnel: adb reverse {} for {} failed: {}", port, serial, err);
        }
    }
    Ok(())
}

async fn teardown_tunnels(serial: &str, local_scp_port: u16) {
    let local_spec = format!("tcp:{local_scp_port}");
    let _ = run_adb(&["-s", serial, "forward", "--remove", &local_spec]).await;
    for &port in REVERSE_PORTS {
        let spec = format!("tcp:{port}");
        let _ = run_adb(&["-s", serial, "reverse", "--remove", &spec]).await;
    }
}

fn allocate_port(active: &HashMap<String, ActiveTunnel>) -> Option<u16> {
    let used: HashSet<u16> = active.values().map(|t| t.local_scp_port).collect();
    for offset in 0..MAX_LOCAL_SCP_PORTS {
        let port = BASE_LOCAL_SCP_PORT + offset;
        if !used.contains(&port) {
            return Some(port);
        }
    }
    None
}

/// Runs the background USB/ADB hotplug & port-forwarding monitor.
pub async fn run_usb_monitor(state: AppState) {
    let adb_ok = run_adb(&["version"]).await.is_ok();
    state.update_usb_transport(adb_ok, Vec::new());
    if !adb_ok {
        debug!("usb_tunnel: adb binary not available; USB tunnel monitor idle");
        return;
    }
    info!("usb_tunnel: ADB monitor started");

    let mut active: HashMap<String, ActiveTunnel> = HashMap::new();
    let mut ticker = tokio::time::interval(POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        ticker.tick().await;
        let Ok(stdout) = run_adb(&["devices", "-l"]).await else {
            continue;
        };
        let parsed = parse_adb_lines(&stdout);
        let seen_serials: HashSet<String> = parsed.iter().map(|p| p.serial.clone()).collect();

        // Remove unplugged devices cleanly without touching Wi-Fi sessions.
        let unplugged: Vec<String> = active
            .keys()
            .filter(|s| !seen_serials.contains(*s))
            .cloned()
            .collect();
        for serial in unplugged {
            if let Some(tunnel) = active.remove(&serial) {
                info!(
                    "usb_tunnel: device {} ({}) unplugged; cleaning up port {}",
                    tunnel.device_name, serial, tunnel.local_scp_port
                );
                teardown_tunnels(&serial, tunnel.local_scp_port).await;
                if state.remove_discovered_device(&tunnel.device_id) {
                    state.broadcast_discovered_devices();
                }
            }
        }

        let mut statuses = Vec::with_capacity(parsed.len());
        let mut discovery_changed = false;

        for entry in parsed {
            if entry.state != "device" {
                statuses.push(UsbDeviceStatus {
                    serial: entry.serial.clone(),
                    state: entry.state,
                    device_name: if !entry.model.is_empty() {
                        entry.model.replace('_', " ")
                    } else {
                        entry.serial
                    },
                    model: entry.model,
                    brand: String::new(),
                    local_scp_port: None,
                    forwarded: false,
                });
                continue;
            }

            if !active.contains_key(&entry.serial) {
                let Some(port) = allocate_port(&active) else {
                    warn!("usb_tunnel: no free local SCP ports for {}", entry.serial);
                    continue;
                };
                match setup_tunnels(&entry.serial, port).await {
                    Ok(()) => {
                        let (device_name, model, brand) =
                            read_device_identity(&entry.serial, &entry.model).await;
                        let device_id = format!("USB-{}", entry.serial.to_ascii_uppercase());
                        info!(
                            "usb_tunnel: ready for {} ({}) -> 127.0.0.1:{}",
                            device_name, entry.serial, port
                        );
                        active.insert(
                            entry.serial.clone(),
                            ActiveTunnel {
                                local_scp_port: port,
                                device_id,
                                device_name,
                                model,
                                brand,
                            },
                        );
                    }
                    Err(err) => {
                        warn!("usb_tunnel: failed to forward {}: {}", entry.serial, err);
                    }
                }
            }

            if let Some(tunnel) = active.get(&entry.serial) {
                let discovered = DiscoveredDevice {
                    device_id: tunnel.device_id.clone(),
                    device_name: tunnel.device_name.clone(),
                    device_type: "phone".to_string(),
                    ip_address: "127.0.0.1".to_string(),
                    port: tunnel.local_scp_port,
                    last_seen: now_unix_secs(),
                    connect_type: "usb".to_string(),
                };
                if state.upsert_discovered_device(discovered) {
                    discovery_changed = true;
                }
                statuses.push(UsbDeviceStatus {
                    serial: entry.serial,
                    state: "device".to_string(),
                    model: tunnel.model.clone(),
                    brand: tunnel.brand.clone(),
                    device_name: tunnel.device_name.clone(),
                    local_scp_port: Some(tunnel.local_scp_port),
                    forwarded: true,
                });
            }
        }

        if discovery_changed {
            state.broadcast_discovered_devices();
        }
        state.update_usb_transport(true, statuses);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_adb_devices_l_authorized_unauthorized_and_no_permissions() {
        let sample = "\
List of devices attached
ABCDEF123456           device usb:1-2 product:PKB110 model:PKB110 device:OP5D06L1 transport_id:1
999888777              unauthorized usb:1-3 transport_id:2
111222333              no permissions (user in plugdev group; are your udev rules wrong?) usb:1-4
192.0.2.46:5555    device product:PKB110 model:PKB110
";
        let parsed = parse_adb_devices_output(sample);
        assert_eq!(parsed.len(), 3, "network adb ip:port must be skipped");
        assert_eq!(parsed[0].serial, "ABCDEF123456");
        assert_eq!(parsed[0].state, "device");
        assert_eq!(parsed[0].model, "PKB110");
        assert_eq!(parsed[1].serial, "999888777");
        assert_eq!(parsed[1].state, "unauthorized");
        assert_eq!(parsed[2].serial, "111222333");
        assert_eq!(parsed[2].state, "no_permissions");
    }
}
