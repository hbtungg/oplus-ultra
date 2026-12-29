//! Native Linux BLE Discovery via BlueZ D-Bus (`org.bluez`).
//!
//! Scans nearby BLE peripherals for OPPO / OnePlus / Realme devices
//! (Bluetooth SIG Company ID `0x079A` = OPPO, `0x08A9` = OnePlus, or OPlus
//! device name match), updates `AppState`'s transport status, and logs/notifies
//! when an OPlus device comes into proximity.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::{debug, info};

use crate::state::AppState;

/// Official Bluetooth SIG Company Identifier for Guangdong OPPO Mobile (1946).
pub const OPPO_MANUFACTURER_ID: u16 = 0x079A;
/// Official Bluetooth SIG Company Identifier for OnePlus (2217).
pub const ONEPLUS_MANUFACTURER_ID: u16 = 0x08A9;

const BLE_POLL_INTERVAL: Duration = Duration::from_secs(6);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BleNearbyDevice {
    pub address: String,
    pub name: String,
    pub rssi: i16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer_id: Option<u16>,
    pub last_seen: u64,
}

#[derive(Debug, Default, Clone)]
pub struct BleScanSnapshot {
    pub bluetooth_powered: bool,
    pub ble_scanning: bool,
    pub devices: Vec<BleNearbyDevice>,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Returns `true` if a BLE advertisement matches an OPPO / OnePlus / Realme device
/// either by Bluetooth SIG Manufacturer ID (`0x079A` / `0x08A9`) or by device name.
pub fn is_oplus_ble_device(name: &str, manufacturer_ids: &[u16]) -> Option<u16> {
    if manufacturer_ids.contains(&OPPO_MANUFACTURER_ID) {
        return Some(OPPO_MANUFACTURER_ID);
    }
    if manufacturer_ids.contains(&ONEPLUS_MANUFACTURER_ID) {
        return Some(ONEPLUS_MANUFACTURER_ID);
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("oppo")
        || lower.contains("oneplus")
        || lower.contains("realme")
        || lower.starts_with("find x")
        || lower.starts_with("find n")
        || lower.contains("oplus")
    {
        return Some(0);
    }
    None
}

#[cfg(target_os = "linux")]
async fn poll_bluez_once(start_discovery: bool) -> BleScanSnapshot {
    use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

    let Ok(conn) = Connection::system().await else {
        return BleScanSnapshot::default();
    };

    type InterfaceMap = HashMap<String, HashMap<String, OwnedVariant>>;
    type ManagedObjects = HashMap<OwnedObjectPath, InterfaceMap>;

    let proxy = match zbus::Proxy::new(
        &conn,
        "org.bluez",
        "/",
        "org.freedesktop.DBus.ObjectManager",
    )
    .await
    {
        Ok(p) => p,
        Err(_) => return BleScanSnapshot::default(),
    };

    let objects: ManagedObjects = match proxy.call("GetManagedObjects", &()).await {
        Ok(o) => o,
        Err(_) => return BleScanSnapshot::default(),
    };

    let mut adapter_path: Option<OwnedObjectPath> = None;
    let mut powered = false;
    let mut discovering = false;

    for (path, ifaces) in &objects {
        if let Some(props) = ifaces.get("org.bluez.Adapter1") {
            let is_powered = props
                .get("Powered")
                .and_then(|v| bool::try_from(v).ok())
                .unwrap_or(false);
            let is_disc = props
                .get("Discovering")
                .and_then(|v| bool::try_from(v).ok())
                .unwrap_or(false);
            if adapter_path.is_none() || is_powered {
                adapter_path = Some(path.clone());
                powered = is_powered;
                discovering = is_disc;
            }
        }
    }

    // Best-effort start LE discovery if adapter is powered and not yet discovering.
    if start_discovery
        && powered
        && !discovering
        && let Some(ref apath) = adapter_path
        && let Ok(adapter) =
            zbus::Proxy::new(&conn, "org.bluez", apath.as_str(), "org.bluez.Adapter1").await
    {
        let mut filter: HashMap<&str, Variant<'_>> = HashMap::new();
        filter.insert("Transport", Variant::from("le"));
        let _ = adapter
            .call::<_, _, ()>("SetDiscoveryFilter", &(filter,))
            .await;
        if adapter.call::<_, _, ()>("StartDiscovery", &()).await.is_ok() {
            discovering = true;
        }
    }

    let now = now_unix_secs();
    let mut devices = Vec::new();
    for ifaces in objects.values() {
        let Some(props) = ifaces.get("org.bluez.Device1") else {
            continue;
        };
        let address = props
            .get("Address")
            .and_then(|v| <&str>::try_from(v).ok())
            .unwrap_or("")
            .to_string();
        if address.is_empty() {
            continue;
        }
        let name = props
            .get("Name")
            .or_else(|| props.get("Alias"))
            .and_then(|v| <&str>::try_from(v).ok())
            .unwrap_or("")
            .to_string();
        let rssi = props
            .get("RSSI")
            .and_then(|v| i16::try_from(v).ok())
            .unwrap_or(-127);

        let mut mfg_ids = Vec::new();
        if let Some(mfg_val) = props.get("ManufacturerData")
            && let Ok(dict) = <&zbus::Dict<'_, '_>>::try_from(mfg_val)
        {
            for (k, _v) in dict.iter() {
                if let Ok(id) = u16::try_from(k) {
                    mfg_ids.push(id);
                }
            }
        }

        if let Some(matched_id) = is_oplus_ble_device(&name, &mfg_ids) {
            devices.push(BleNearbyDevice {
                address,
                name: if name.is_empty() {
                    "OPPO / OPlus Device".to_string()
                } else {
                    name
                },
                rssi,
                manufacturer_id: (matched_id != 0).then_some(matched_id),
                last_seen: now,
            });
        }
    }

    devices.sort_by(|a, b| b.rssi.cmp(&a.rssi).then(a.address.cmp(&b.address)));
    BleScanSnapshot {
        bluetooth_powered: powered,
        ble_scanning: discovering,
        devices,
    }
}

#[cfg(not(target_os = "linux"))]
async fn poll_bluez_once(_start_discovery: bool) -> BleScanSnapshot {
    BleScanSnapshot::default()
}

/// Runs the background BlueZ BLE discovery loop on Linux.
pub async fn run_ble_scanner(state: AppState) {
    let mut first = true;
    let mut ticker = tokio::time::interval(BLE_POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        ticker.tick().await;
        let try_start = first;
        first = false;
        let snap = poll_bluez_once(try_start).await;
        if try_start && snap.bluetooth_powered {
            info!(
                "ble_discovery: BlueZ adapter powered (scanning={}, oplus_nearby={})",
                snap.ble_scanning,
                snap.devices.len()
            );
        } else if !snap.devices.is_empty() {
            debug!(
                "ble_discovery: {} OPlus BLE device(s) nearby",
                snap.devices.len()
            );
        }
        state.update_ble_transport(snap.bluetooth_powered, snap.ble_scanning, snap.devices);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_oppo_and_oneplus_by_manufacturer_id_or_name() {
        assert_eq!(
            is_oplus_ble_device("", &[OPPO_MANUFACTURER_ID]),
            Some(OPPO_MANUFACTURER_ID)
        );
        assert_eq!(
            is_oplus_ble_device("Unknown", &[ONEPLUS_MANUFACTURER_ID]),
            Some(ONEPLUS_MANUFACTURER_ID)
        );
        assert_eq!(is_oplus_ble_device("OPPO Find X8", &[]), Some(0));
        assert_eq!(is_oplus_ble_device("OnePlus 13", &[]), Some(0));
        assert_eq!(is_oplus_ble_device("Random Headset", &[0x004C]), None);
    }
}
