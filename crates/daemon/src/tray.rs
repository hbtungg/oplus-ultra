//! Native Linux StatusNotifierItem (SNI) + DBusMenu (`com.canonical.dbusmenu`)
//! system tray icon for Waybar / Hyprland / KDE / GNOME.
//!
//! - Left-click (`Activate`): launches or focuses the single-instance `oplus-ultra-gui`.
//! - Right-click (`Menu` at `/MenuBar`): opens a native context menu with Open,
//!   Auto-Connect toggle, Check Updates, Disconnect device, and Quit.

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, RwLock};

    use tracing::{debug, info, warn};
    use zbus::interface;
    use zbus::{OwnedObjectPath, OwnedVariant, Variant};

    use crate::state::AppState;

    const APP_ICON_NAME: &str = "io.github.ruyan_lyu.OplusUltra";
    const MENU_PATH: &str = "/MenuBar";

    const ID_OPEN: i32 = 1;
    const ID_SEP1: i32 = 2;
    const ID_AUTO_CONNECT: i32 = 3;
    const ID_CHECK_UPDATE: i32 = 4;
    const ID_SEP2: i32 = 5;
    const ID_DISCONNECT: i32 = 6;
    const ID_QUIT: i32 = 7;

    type TrayIconPixmap = (i32, i32, Vec<u8>);
    type TrayToolTip = (String, Vec<TrayIconPixmap>, String, String);
    type MenuItemTuple = (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>);

    struct TrayItem {
        tooltip_body: Arc<RwLock<String>>,
        icon_theme_path: String,
    }

    #[interface(name = "org.kde.StatusNotifierItem")]
    impl TrayItem {
        #[zbus(property)]
        fn category(&self) -> &str {
            "ApplicationStatus"
        }

        #[zbus(property)]
        fn id(&self) -> &str {
            "oplus-ultra"
        }

        #[zbus(property)]
        fn title(&self) -> &str {
            "Oplus Ultra"
        }

        #[zbus(property)]
        fn status(&self) -> &str {
            "Active"
        }

        #[zbus(property)]
        fn window_id(&self) -> i32 {
            0
        }

        #[zbus(property)]
        fn icon_name(&self) -> &str {
            APP_ICON_NAME
        }

        #[zbus(property)]
        fn icon_theme_path(&self) -> &str {
            &self.icon_theme_path
        }

        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn menu(&self) -> OwnedObjectPath {
            OwnedObjectPath::try_from(MENU_PATH).expect("valid static dbus object path")
        }

        #[zbus(property)]
        fn tool_tip(&self) -> TrayToolTip {
            let body = self
                .tooltip_body
                .read()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "Oplus Ultra".to_string());
            (
                APP_ICON_NAME.to_string(),
                Vec::new(),
                "Oplus Ultra".to_string(),
                body,
            )
        }

        fn activate(&self, _x: i32, _y: i32) {
            launch_gui();
        }

        fn secondary_activate(&self, _x: i32, _y: i32) {
            launch_gui();
        }

        fn context_menu(&self, _x: i32, _y: i32) {
            launch_gui();
        }

        fn scroll(&self, _delta: i32, _orientation: &str) {}
    }

    struct TrayMenu {
        state: AppState,
    }

    fn prop_str(val: &str) -> OwnedVariant {
        OwnedVariant::try_from(Variant::from(val)).expect("string value")
    }

    fn prop_bool(val: bool) -> OwnedVariant {
        OwnedVariant::from(val)
    }

    fn prop_i32(val: i32) -> OwnedVariant {
        OwnedVariant::from(val)
    }

    fn make_item(id: i32, props: HashMap<String, OwnedVariant>) -> OwnedVariant {
        let tuple: MenuItemTuple = (id, props, Vec::new());
        OwnedVariant::try_from(Variant::from(tuple)).expect("menu item tuple")
    }

    fn is_vietnamese_locale() -> bool {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
        let Some(path) = base.map(|b| b.join("oplus-ultra").join("ui_language.json")) else {
            return false;
        };
        let Ok(raw) = std::fs::read_to_string(path) else {
            return false;
        };
        serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| v.get("locale")?.as_str().map(str::to_owned))
            .is_some_and(|s| matches!(s.as_str(), "vietnamese" | "vi" | "vn"))
    }

    impl TrayMenu {
        async fn build_children(&self) -> Vec<OwnedVariant> {
            let vi = is_vietnamese_locale();
            let auto_connect = self.state.is_auto_connect_enabled();
            let connected_name = {
                let devs = self.state.devices.read().await;
                devs.values()
                    .find(|d| d.is_connected)
                    .map(|d| d.device_name.clone())
            };

            let mut open_props = HashMap::new();
            open_props.insert(
                "label".into(),
                prop_str(if vi { "Mở Oplus Ultra" } else { "Open Oplus Ultra" }),
            );
            open_props.insert("enabled".into(), prop_bool(true));
            open_props.insert("visible".into(), prop_bool(true));

            let mut sep1 = HashMap::new();
            sep1.insert("type".into(), prop_str("separator"));

            let mut ac_props = HashMap::new();
            ac_props.insert(
                "label".into(),
                prop_str(if vi { "Tự động kết nối" } else { "Auto-Connect" }),
            );
            ac_props.insert("toggle-type".into(), prop_str("checkmark"));
            ac_props.insert(
                "toggle-state".into(),
                prop_i32(if auto_connect { 1 } else { 0 }),
            );
            ac_props.insert("enabled".into(), prop_bool(true));
            ac_props.insert("visible".into(), prop_bool(true));

            let mut upd_props = HashMap::new();
            upd_props.insert(
                "label".into(),
                prop_str(if vi { "Kiểm tra cập nhật" } else { "Check for Updates" }),
            );
            upd_props.insert("enabled".into(), prop_bool(true));
            upd_props.insert("visible".into(), prop_bool(true));

            let mut sep2 = HashMap::new();
            sep2.insert("type".into(), prop_str("separator"));

            let mut disc_props = HashMap::new();
            let disc_label = match (&connected_name, vi) {
                (Some(name), true) if !name.is_empty() => format!("Ngắt kết nối ({name})"),
                (Some(name), false) if !name.is_empty() => format!("Disconnect ({name})"),
                (Some(_), true) => "Ngắt kết nối thiết bị".to_string(),
                (Some(_), false) => "Disconnect Device".to_string(),
                (None, true) => "Chưa kết nối thiết bị".to_string(),
                (None, false) => "No Device Connected".to_string(),
            };
            disc_props.insert("label".into(), prop_str(&disc_label));
            disc_props.insert("enabled".into(), prop_bool(connected_name.is_some()));
            disc_props.insert("visible".into(), prop_bool(true));

            let mut quit_props = HashMap::new();
            quit_props.insert(
                "label".into(),
                prop_str(if vi {
                    "Thoát dịch vụ Oplus Ultra"
                } else {
                    "Quit Oplus Ultra Service"
                }),
            );
            quit_props.insert("enabled".into(), prop_bool(true));
            quit_props.insert("visible".into(), prop_bool(true));

            vec![
                make_item(ID_OPEN, open_props),
                make_item(ID_SEP1, sep1),
                make_item(ID_AUTO_CONNECT, ac_props),
                make_item(ID_CHECK_UPDATE, upd_props),
                make_item(ID_SEP2, sep2),
                make_item(ID_DISCONNECT, disc_props),
                make_item(ID_QUIT, quit_props),
            ]
        }
    }

    #[interface(name = "com.canonical.dbusmenu")]
    impl TrayMenu {
        #[zbus(property)]
        fn version(&self) -> u32 {
            3
        }

        #[zbus(property)]
        fn text_direction(&self) -> &str {
            "ltr"
        }

        #[zbus(property)]
        fn status(&self) -> &str {
            "normal"
        }

        #[zbus(property)]
        fn icon_theme_path(&self) -> Vec<String> {
            let p = local_icon_theme_dir();
            if p.is_empty() { Vec::new() } else { vec![p] }
        }

        async fn get_layout(
            &self,
            parent_id: i32,
            _recursion_depth: i32,
            _property_names: Vec<String>,
        ) -> (u32, MenuItemTuple) {
            let mut root_props = HashMap::new();
            root_props.insert("children-display".into(), prop_str("submenu"));
            if parent_id == 0 {
                let children = self.build_children().await;
                (1, (0, root_props, children))
            } else {
                (1, (parent_id, HashMap::new(), Vec::new()))
            }
        }

        async fn get_group_properties(
            &self,
            _ids: Vec<i32>,
            _property_names: Vec<String>,
        ) -> Vec<(i32, HashMap<String, OwnedVariant>)> {
            Vec::new()
        }

        async fn get_property(&self, _id: i32, _name: String) -> OwnedVariant {
            prop_str("")
        }

        async fn event(&self, id: i32, event_id: String, _data: OwnedVariant, _timestamp: u32) {
            if event_id != "clicked" {
                return;
            }
            match id {
                ID_OPEN => launch_gui(),
                ID_AUTO_CONNECT => {
                    let next = !self.state.is_auto_connect_enabled();
                    self.state.set_auto_connect_enabled(next).await;
                    info!("tray: toggled auto_connect -> {next}");
                }
                ID_CHECK_UPDATE => {
                    let st = self.state.clone();
                    tokio::spawn(async move {
                        let _ = crate::updater::check_for_updates(&st, false).await;
                    });
                }
                ID_DISCONNECT => {
                    let active_id = {
                        let devs = self.state.devices.read().await;
                        devs.values()
                            .find(|d| d.is_connected)
                            .map(|d| d.device_id.clone())
                    };
                    if let Some(dev_id) = active_id {
                        self.state.request_disconnect(&dev_id).await;
                        info!("tray: disconnected {dev_id}");
                    }
                }
                ID_QUIT => {
                    info!("tray: quit requested, stopping oplus-ultra.service");
                    let _ = std::process::Command::new("systemctl")
                        .args(["--user", "stop", "oplus-ultra.service"])
                        .spawn();
                }
                _ => {}
            }
        }

        async fn about_to_show(&self, _id: i32) -> bool {
            true
        }
    }

    fn resolve_gui_binary() -> PathBuf {
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let sibling = dir.join("oplus-ultra-gui");
            if sibling.is_file() {
                return sibling;
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            let local = PathBuf::from(home).join(".local/bin/oplus-ultra-gui");
            if local.is_file() {
                return local;
            }
        }
        PathBuf::from("oplus-ultra-gui")
    }

    fn launch_gui() {
        let bin = resolve_gui_binary();
        // Launch inside its own transient systemd user scope so restarting
        // `oplus-ultra.service` (e.g. during self-update) does not SIGTERM the GUI.
        let launched = std::process::Command::new("systemd-run")
            .args(["--user", "--scope", "--quiet", "--"])
            .arg(&bin)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .or_else(|_| {
                std::process::Command::new(&bin)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
            });
        match launched {
            Ok(_) => info!("tray: launched {}", bin.display()),
            Err(err) => warn!("tray: failed to launch {}: {err}", bin.display()),
        }
    }

    fn local_icon_theme_dir() -> String {
        if let Some(home) = std::env::var_os("HOME") {
            let dir = PathBuf::from(home).join(".local/share/icons/hicolor/scalable/apps");
            if dir.is_dir() {
                return dir.to_string_lossy().into_owned();
            }
        }
        String::new()
    }

    pub async fn run_tray(state: AppState) {
        let initial_tip = if is_vietnamese_locale() {
            "Đang chờ kết nối thiết bị"
        } else {
            "Waiting for device connection"
        };
        let tooltip_body = Arc::new(RwLock::new(initial_tip.to_string()));
        let item = TrayItem {
            tooltip_body: Arc::clone(&tooltip_body),
            icon_theme_path: local_icon_theme_dir(),
        };
        let menu = TrayMenu {
            state: state.clone(),
        };

        let conn = match zbus::Connection::session().await {
            Ok(c) => c,
            Err(err) => {
                debug!("tray: session D-Bus unavailable, skipping tray icon: {err}");
                return;
            }
        };

        let service_name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        if let Err(err) = conn.request_name(service_name.as_str()).await {
            debug!("tray: could not request D-Bus name {service_name}: {err}");
            return;
        }
        if let Err(err) = conn.object_server().at("/StatusNotifierItem", item).await {
            debug!("tray: could not export /StatusNotifierItem: {err}");
            return;
        }
        if let Err(err) = conn.object_server().at(MENU_PATH, menu).await {
            debug!("tray: could not export {MENU_PATH}: {err}");
        }

        // Register with StatusNotifierWatcher (retry a few times in case Waybar starts slightly later).
        for attempt in 0..5 {
            match conn
                .call_method(
                    Some("org.kde.StatusNotifierWatcher"),
                    "/StatusNotifierWatcher",
                    Some("org.kde.StatusNotifierWatcher"),
                    "RegisterStatusNotifierItem",
                    &(service_name.as_str(),),
                )
                .await
            {
                Ok(_) => {
                    info!("tray: registered StatusNotifierItem ({service_name}) with DBusMenu");
                    break;
                }
                Err(err) => {
                    debug!(
                        "tray: StatusNotifierWatcher registration attempt {} failed: {err}",
                        attempt + 1
                    );
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                }
            }
        }

        // Keep connection alive and refresh tooltip when devices connect/disconnect.
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3));
        loop {
            interval.tick().await;
            let vi = is_vietnamese_locale();
            let devs = state.devices.read().await;
            let text = if let Some(dev) = devs.values().find(|d| d.is_connected) {
                if vi {
                    format!("Đã kết nối: {} ({}%)", dev.device_name, dev.battery)
                } else {
                    format!("Connected: {} ({}%)", dev.device_name, dev.battery)
                }
            } else if vi {
                "Đang chờ kết nối thiết bị".to_string()
            } else {
                "Waiting for device connection".to_string()
            };
            drop(devs);
            if let Ok(mut slot) = tooltip_body.write()
                && *slot != text
            {
                *slot = text;
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use imp::run_tray;

#[cfg(not(target_os = "linux"))]
pub async fn run_tray(_state: crate::state::AppState) {}
