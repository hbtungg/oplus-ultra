//! Native Linux StatusNotifierItem (SNI) system tray icon for Waybar / Hyprland / KDE / GNOME.
//!
//! Uses `zbus` (already in daemon dependencies) to export `/StatusNotifierItem` and
//! register with `org.kde.StatusNotifierWatcher`. Left-clicking (`Activate`) launches
//! or focuses `oplus-ultra-gui`.

#[cfg(target_os = "linux")]
mod imp {
    use std::path::PathBuf;
    use std::sync::{Arc, RwLock};

    use tracing::{debug, info, warn};
    use zbus::interface;

    use crate::state::AppState;

    const APP_ICON_NAME: &str = "io.github.hbtungg.OplusUltra";

    type TrayIconPixmap = (i32, i32, Vec<u8>);
    type TrayToolTip = (String, Vec<TrayIconPixmap>, String, String);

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
        match std::process::Command::new(&bin)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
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
        let tooltip_body = Arc::new(RwLock::new("Đang chờ kết nối thiết bị".to_string()));
        let item = TrayItem {
            tooltip_body: Arc::clone(&tooltip_body),
            icon_theme_path: local_icon_theme_dir(),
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
                    info!("tray: registered StatusNotifierItem ({service_name})");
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
            let devs = state.devices.read().await;
            let text = if let Some(dev) = devs.values().find(|d| d.is_connected) {
                format!("Đã kết nối: {} ({}%)", dev.device_name, dev.battery)
            } else {
                "Đang chờ kết nối thiết bị".to_string()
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
