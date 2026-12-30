//! Internationalization (i18n) engine with English (default) and Vietnamese catalogs.
//!
//! Persists the active language to `$XDG_CONFIG_HOME/oplus-ultra/ui_language.json`
//! (shared with the daemon tray menu) and supports live UI hot-reload via
//! `connect_locale_changed`.

use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Locale {
    #[default]
    English,
    Vietnamese,
}

impl Locale {
    pub const ALL: [Locale; 2] = [Locale::English, Locale::Vietnamese];

    pub fn code(self) -> &'static str {
        match self {
            Locale::English => "en",
            Locale::Vietnamese => "vi",
        }
    }

    pub fn native_name(self) -> &'static str {
        match self {
            Locale::English => "English",
            Locale::Vietnamese => "Tiếng Việt",
        }
    }

    #[allow(dead_code)]
    pub fn from_code(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "en" | "eng" | "english" => Some(Locale::English),
            "vi" | "vn" | "vietnamese" => Some(Locale::Vietnamese),
            _ => None,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Locale::English => 0,
            Locale::Vietnamese => 1,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Locale::Vietnamese,
            _ => Locale::English,
        }
    }

    pub fn text(self, key: &str) -> &'static str {
        match self {
            Locale::English => en_text(key).unwrap_or_else(|| leak_key(key)),
            Locale::Vietnamese => vi_text(key)
                .or_else(|| en_text(key))
                .unwrap_or_else(|| leak_key(key)),
        }
    }

    pub fn fmt(self, key: &str, args: &[(&str, &str)]) -> String {
        let mut out = self.text(key).to_string();
        for (name, value) in args {
            let token = format!("%{{{name}}}");
            out = out.replace(&token, value);
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LanguagePreference {
    pub locale: Locale,
}

impl LanguagePreference {
    fn config_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("oplus-ultra").join("ui_language.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(&self) {
            let _ = std::fs::write(path, json);
        }
    }
}

static ACTIVE_LOCALE: AtomicU8 = AtomicU8::new(0); // 0 = Locale::English

type LocaleListener = Box<dyn Fn(Locale)>;

thread_local! {
    static LISTENERS: RefCell<Vec<LocaleListener>> = RefCell::new(Vec::new());
}

/// Initializes the active locale from saved config (defaults to English).
pub fn init() {
    let pref = LanguagePreference::load();
    ACTIVE_LOCALE.store(pref.locale.to_u8(), Ordering::Relaxed);
}

/// Returns the currently active locale (thread-safe).
pub fn current_locale() -> Locale {
    Locale::from_u8(ACTIVE_LOCALE.load(Ordering::Relaxed))
}

/// Switches the active locale, persists preference, and notifies all live UI listeners.
pub fn set_locale(locale: Locale) {
    let prev = ACTIVE_LOCALE.swap(locale.to_u8(), Ordering::Relaxed);
    LanguagePreference { locale }.save();
    if prev != locale.to_u8() {
        LISTENERS.with(|cell| {
            let listeners = cell.borrow();
            for cb in listeners.iter() {
                cb(locale);
            }
        });
    }
}

/// Registers a callback invoked on the GTK main thread whenever the locale changes.
pub fn connect_locale_changed<F: Fn(Locale) + 'static>(cb: F) {
    LISTENERS.with(|cell| {
        cell.borrow_mut().push(Box::new(cb));
    });
}

/// Looks up a localized string for the current locale.
pub fn tr(key: &str) -> &'static str {
    current_locale().text(key)
}

/// Looks up and formats a localized string with `%{placeholder}` substitutions.
pub fn tr_fmt(key: &str, args: &[(&str, &str)]) -> String {
    current_locale().fmt(key, args)
}

fn leak_key(key: &str) -> &'static str {
    let clean = key.rsplit('.').next().unwrap_or(key).replace('_', " ");
    Box::leak(clean.into_boxed_str())
}

#[derive(Debug, Clone)]
pub enum Message {
    Key(&'static str),
    Text(String),
    Diagnostic(Arc<anyhow::Error>),
}

impl From<&'static str> for Message {
    fn from(key: &'static str) -> Self {
        Self::Key(key)
    }
}

impl From<String> for Message {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl Message {
    pub fn render(&self, locale: Locale) -> String {
        match self {
            Self::Key(k) => locale.text(k).to_string(),
            Self::Text(t) => t.clone(),
            Self::Diagnostic(err) => crate::diagnostic::render(err, locale),
        }
    }
}

fn en_text(key: &str) -> Option<&'static str> {
    Some(match key {
        // Diagnostics & session status
        "diagnostics.cause_separator" => ": ",
        "diagnostics.combined_separator" => "; ",
        "diagnostics.client.request_rejected" => "Device rejected the request",
        "diagnostics.client.daemon_unreachable" => "Unable to reach background service",
        "diagnostics.client.daemon_socket_missing" => "Background service socket is not ready",
        "diagnostics.client.runtime_dir_unavailable" => "Runtime directory unavailable",
        "diagnostics.client.socket_connect_failed" => "Failed to connect to background service socket",
        "diagnostics.client.devices_data_missing" => "Missing device list data",
        "diagnostics.client.status_data_missing" => "Missing background service status data",
        "diagnostics.client.cast_receive_invalid" => "Invalid screen cast response",
        "diagnostics.client.cast_status_invalid" => "Invalid screen cast status",
        "diagnostics.client.expand_receive_invalid" => "Invalid display extension response",
        "diagnostics.client.expand_status_invalid" => "Invalid display extension status",
        "diagnostics.client.expand_status_data_missing" => "Missing display extension data",
        "diagnostics.client.expand_status_payload_invalid" => "Invalid display extension payload",
        "diagnostics.client.kms_status_data_missing" => "Missing KMS status data",
        "diagnostics.client.kms_status_invalid" => "Invalid KMS status",
        "diagnostics.client.kms_receive_data_missing" => "Missing KMS response data",
        "diagnostics.client.kms_return_invalid" => "Invalid KMS return value",
        "diagnostics.client.response_too_large" => "Background service response is too large",
        "diagnostics.client.response_invalid" => "Invalid response from background service",
        "diagnostics.client.result_code_missing" => "Missing result code from background service",
        "diagnostics.client.request_timeout" => "Background service request timed out",
        "diagnostics.client.ack_invalid" => "Invalid acknowledgment response",
        "diagnostics.reverse.busy" => "Another connection is already in progress",
        "diagnostics.reverse.already_connected" => "Device is already connected",
        "diagnostics.reverse.dial_timeout" => "Timed out connecting to the phone",
        "diagnostics.reverse.dial_failed" => "Could not connect to the device: %{detail}",
        "diagnostics.reverse.approval_timeout" => "Timed out waiting for approval on the phone",
        "diagnostics.reverse.ukey2_response_invalid" => "Invalid UKEY2 handshake response",
        "diagnostics.reverse.connection_rejected" => "Phone rejected the connection",
        "diagnostics.reverse.ukey2_negotiation_failed" => "UKEY2 encryption handshake failed",
        "diagnostics.reverse.ukey2_secret_missing" => "Missing UKEY2 session key",
        "diagnostics.reverse.ksc_unavailable" => "No KSC certificate available for authentication",
        "diagnostics.reverse.secure_sync_unencrypted" => "Sync packet is not encrypted",
        "diagnostics.reverse.secure_sync_invalid" => "Invalid encrypted sync packet",
        "diagnostics.reverse.secure_sync_rejected" => "Sync authentication was rejected",
        "diagnostics.reverse.sync_response_invalid" => "Invalid sync response",
        "diagnostics.reverse.sync_not_returned" => "Phone did not return sync data",
        "diagnostics.reverse.sync_data_invalid" => "Invalid sync data",
        "diagnostics.reverse.scp_response_invalid" => "Invalid SCP response",
        "diagnostics.reverse.scp_message_unexpected" => "Received unexpected SCP packet",
        "diagnostics.reverse.send_failed" => "Failed to send data to the phone",
        "diagnostics.reverse.response_timeout" => "Phone did not respond in time",
        "diagnostics.reverse.read_failed" => "Failed to read data from the phone",
        "diagnostics.reverse.frame_too_long" => "Data frame exceeds maximum allowed size",
        "diagnostics.cast.stopped" => "Screen cast session stopped: %{detail}",
        "diagnostics.cast.probe_thread_failed" => "Failed to probe hardware decoder",
        "diagnostics.cast.start_rejected" => "Phone rejected starting screen cast",
        "diagnostics.cast.listener_start_failed" => "Failed to open cast stream listener",
        "diagnostics.cast.stop_request_failed" => "Failed to send stop cast request",
        "diagnostics.cast.input_queue_unavailable" => "Control input queue is unavailable",
        "diagnostics.cast.input_channel_closed" => "Control input channel closed",
        "diagnostics.cast.connection_timeout" => "Screen cast connection timed out",
        "diagnostics.cast.listener_closed" => "Cast stream listener closed",
        "diagnostics.cast.connection_closed" => "Screen cast connection closed",
        "diagnostics.cast.input_connection_closed" => "Control input channel disconnected",
        "diagnostics.cast.input_send_failed" => "Failed to send control input",
        "diagnostics.cast.sdp_missing" => "Missing SDP data in WebRTC signaling",
        "diagnostics.cast.ice_mline_missing" => "Missing mline index in ICE candidate",
        "diagnostics.cast.ice_mline_invalid" => "Invalid ICE mline index",
        "diagnostics.cast.ice_candidate_missing" => "Missing ICE candidate payload",
        "device.connection_failed" => "Connection failed: %{detail}",
        "session.cast.idle" => "Ready to cast screen",
        "session.cast.probing" => "Probing VA-API & PipeWire decoders...",
        "session.cast.starting" => "Sending screen cast request to phone...",
        "session.cast.waiting" => "Waiting for phone to approve screen cast...",
        "session.cast.negotiating" => "Establishing WebRTC H.264/H.265 & Audio stream...",
        "session.cast.displaying" => "Casting screen live",
        "session.cast.stopping" => "Stopping screen cast...",
        "session.cast.failed" => "Screen cast failed",

        // Navigation & Header
        "nav.section" => "NAVIGATION",
        "nav.devices" => "Devices",
        "nav.cast" => "Screen Cast",
        "nav.transfers" => "File Transfer",
        "nav.files" => "Files & Photos",
        "nav.sync" => "Sync",
        "nav.sync_title" => "Clipboard & Notifications",
        "nav.settings" => "Settings",
        "header.refresh_tooltip" => "Refresh & scan LAN devices",
        "header.sidebar_toggle_tooltip" => "Show / Hide navigation sidebar",

        // Banners
        "banner.pair_new" => "New connection request",
        "banner.pair_from" => "Connection request from %{name} (%{addr})",
        "banner.reject" => "Reject",
        "banner.accept" => "Accept",
        "banner.update_available" => "Oplus Ultra v%{ver} is available on GitHub",
        "banner.update_btn" => "Update",
        "banner.update_dismiss_tooltip" => "Dismiss update banner",

        // Devices tab
        "devices.no_device" => "No device connected",
        "devices.ready_to_connect" => "Ready to connect",
        "devices.scanning_lan" => "Scanning for OPPO / OnePlus devices on LAN...",
        "devices.daemon_active" => "Background service v%{ver} active — Select a device below to connect",
        "devices.daemon_connecting" => "Connecting to background service: %{err}",
        "devices.status_online" => "Connected",
        "devices.status_offline" => "Offline",
        "devices.status_disconnected" => "Disconnected",
        "devices.status_connecting" => "Connecting",
        "devices.connect_btn" => "Connect",
        "devices.disconnect_btn" => "Disconnect",
        "devices.cast_btn" => "Screen Cast",
        "devices.metric_connection" => "CONNECTION",
        "devices.metric_battery" => "BATTERY",
        "devices.metric_activity" => "ACTIVITY",
        "devices.metric_activity_idle" => "0 transfers · 0 clipboard",
        "devices.metric_activity_val" => "%{transfers} active · %{clipboard} clipboard",
        "devices.charging_prefix" => "Charging ",
        "devices.available_section" => "AVAILABLE DEVICES",
        "devices.rescan" => "Rescan",
        "devices.empty_title" => "No OPPO / OnePlus devices found",
        "devices.empty_subtitle" => "Make sure your phone is on the same Wi-Fi network or connected via USB, then click Rescan.",
        "devices.quick_drop_hint" => "Drag and drop files anywhere in the window to quickly send to your phone",
        "devices.pick_files" => "Choose Files",
        "devices.pick_files_dialog" => "Choose files to send to phone",
        "devices.default_device_name" => "OPPO Device",

        // Connection guards
        "guard.go_devices" => "Go to Devices",
        "guard.cast_title" => "Screen Cast requires a connected phone",
        "guard.cast_desc" => "Connect your phone in the Devices tab to cast its screen.",
        "guard.transfers_title" => "File Transfer requires a connected phone",
        "guard.transfers_desc" => "Connect your phone in the Devices tab to send and receive files.",
        "guard.files_title" => "Files & Photos requires a connected phone",
        "guard.files_desc" => "Connect your phone in the Devices tab to browse albums and files.",
        "guard.sync_title" => "Clipboard & Notifications require a connected phone",
        "guard.sync_desc" => "Connect your phone in the Devices tab to sync clipboard and notifications.",

        // Screen Cast tab & viewport window
        "cast.card_title" => "Phone Screen Cast",
        "cast.card_desc" => "Hardware H.264/H.265 decoding via VA-API, Opus audio over PipeWire, mouse & keyboard control, and drag-and-drop file upload onto the phone screen.",
        "cast.start_btn" => "Start Cast",
        "cast.stop_btn" => "Stop Cast",
        "cast.shortcuts_section" => "CAST WINDOW SHORTCUTS",
        "cast.shortcut_back" => "Back",
        "cast.shortcut_home" => "Home",
        "cast.shortcut_recents" => "Recent Apps",
        "cast.shortcut_volume" => "Volume Up / Down",
        "cast.shortcut_lock" => "Lock Screen",
        "cast.drop_title" => "Drag & drop files or folders here to send to your phone",
        "cast.drop_subtitle" => "Supports multiple files, photos, videos, or entire folders at once",
        "cast.window_title" => "Screen Cast — %{name}",
        "cast.window_connecting" => "%{name} — Connecting screen cast...",
        "cast.window_ended" => "%{name} — Cast session ended",
        "cast.window_error" => "Error: %{detail}",
        "cast.tip_back" => "Back (Alt+Left)",
        "cast.tip_home" => "Home (Alt+H)",
        "cast.tip_recents" => "Recent Apps (Alt+R)",
        "cast.tip_vol_down" => "Volume Down (Ctrl+Down)",
        "cast.tip_vol_up" => "Volume Up (Ctrl+Up)",
        "cast.tip_lock" => "Lock Screen (Ctrl+Shift+L)",
        "cast.tip_toggle_input" => "Pause / Enable mouse & keyboard control",
        "cast.phase_idle" => "Ready",
        "cast.phase_probing" => "Checking VA-API / PipeWire...",
        "cast.phase_starting" => "Starting cast session...",
        "cast.phase_waiting" => "Waiting for phone approval...",
        "cast.phase_negotiating" => "Setting up WebRTC...",
        "cast.phase_displaying" => "Live casting",
        "cast.phase_stopping" => "Stopping...",
        "cast.phase_failed" => "Screen cast failed",

        // File Transfer tab
        "transfers.drop_title" => "Drag & drop files or folders here to send to your phone",
        "transfers.drop_subtitle" => "Works with any Wayland file manager (Nautilus, Dolphin, Thunar...) or choose directly below",
        "transfers.pick_files" => "Choose Files",
        "transfers.pick_folder" => "Choose Folder",
        "transfers.pick_folder_dialog" => "Choose folder to send to phone",
        "transfers.send_clipboard_img" => "Send Clipboard Image",
        "transfers.history_section" => "FILE TRANSFER PROGRESS & HISTORY (2-WAY)",
        "transfers.open_dir" => "Open Download Folder",
        "transfers.empty_title" => "No file transfers yet",
        "transfers.empty_subtitle" => "Drag &amp; drop files above or download from the Files &amp; Photos tab",
        "transfers.dir_outgoing" => "PC → Phone",
        "transfers.dir_incoming" => "Phone → PC",
        "transfers.default_file" => "File",
        "transfers.extra_files" => " (+%{count} files)",
        "transfers.state_waiting" => "Waiting",
        "transfers.state_sending" => "Sending",
        "transfers.state_receiving" => "Receiving",
        "transfers.state_done" => "Completed",
        "transfers.state_cancelled" => "Cancelled",
        "transfers.state_error" => "Error",
        "transfers.cancel_tooltip" => "Cancel transfer",

        // Files & Photos browser tab
        "files.cat_albums" => "Albums",
        "files.cat_recent" => "Recent",
        "files.cat_video" => "Videos",
        "files.cat_docs" => "Documents",
        "files.cat_audio" => "Audio",
        "files.cat_downloads" => "Downloads",
        "files.cat_storage" => "Storage",
        "files.loading_default" => "Loading data from phone...",
        "files.loading_cat" => "Loading %{name} from phone...",
        "files.loading_albums" => "Loading Albums from phone...",
        "files.opening" => "Opening %{name}...",
        "files.view_toggle_tooltip" => "Toggle Grid / List view",
        "files.up_tooltip" => "Parent folder",
        "files.back_albums_tooltip" => "Back to Albums",
        "files.section_hint" => "Choose Albums, Photos, Videos, or Storage to browse files on your phone",
        "files.search_placeholder" => "Search files...",
        "files.search_title" => "Search: %{query}",
        "files.selected_count" => "%{count} files selected",
        "files.clear_selection" => "Clear Selection",
        "files.download_all" => "Download All",
        "files.empty_initial_title" => "Phone Photo Gallery & Files",
        "files.empty_initial_desc" => "Choose Albums, Photos, Videos, or drag & drop files here to send to your phone",
        "files.empty_folder_title" => "No files found",
        "files.empty_folder_desc" => "This folder or category is currently empty",
        "files.load_more" => "Load more...",
        "files.menu_open" => "Open file (live-sync on edit)",
        "files.menu_copy_image" => "Copy image to Clipboard",
        "files.menu_download" => "Download to PC",
        "files.download_tooltip" => "Download to PC",
        "files.count_partial" => "%{loaded} / %{total} items",
        "files.count_all" => "%{count} items",
        "files.folder" => "Folder",
        "files.album" => "Album",

        // Sync (Clipboard & Notifications) tab
        "sync.clipboard_section" => "CLIPBOARD HISTORY",
        "sync.send_clipboard_img" => "Send Clipboard Image",
        "sync.clear_history" => "Clear History",
        "sync.clipboard_empty_title" => "No clipboard history yet",
        "sync.clipboard_empty_sub" => "Text copied between your phone and PC will appear here",
        "sync.source_phone" => "Phone",
        "sync.source_pc" => "Computer (PC)",
        "sync.chars_count" => "%{src}  •  %{count} chars",
        "sync.copy_again_tooltip" => "Copy again",
        "sync.notif_section" => "PHONE NOTIFICATIONS",
        "sync.clear_notif" => "Clear Notifications",
        "sync.notif_empty_title" => "No notifications from phone yet",
        "sync.notif_empty_sub" => "New phone notifications will sync here and to D-Bus",

        // Settings tab
        "settings.appearance_group" => "Material 3 Appearance",
        "settings.language_title" => "Language",
        "settings.language_subtitle" => "Choose the display language for the application",
        "settings.color_mode_title" => "Color Mode",
        "settings.color_mode_subtitle" => "Switch between Light, Dark, or System appearance",
        "settings.theme_dark" => "Dark",
        "settings.theme_light" => "Light",
        "settings.theme_system" => "System",
        "settings.palette_title" => "Source Color Palette",
        "settings.palette_subtitle" => "Automatically harmonizes all 5 tonal surface levels, buttons, and navigation",
        "settings.conn_group" => "Connection",
        "settings.auto_connect_title" => "Auto-reconnect paired devices",
        "settings.auto_connect_subtitle" => "Automatically find and reconnect your phone on startup (paused on manual disconnect)",
        "settings.storage_group" => "Storage &amp; File Transfer",
        "settings.dl_dir_title" => "Download Folder",
        "settings.dl_dir_loading" => "Loading...",
        "settings.choose_folder" => "Choose Folder",
        "settings.choose_dl_dir_dialog" => "Choose folder for files downloaded from phone",
        "settings.cast_group" => "Screen Cast",
        "settings.cast_audio" => "Play phone audio (PipeWire Opus)",
        "settings.cast_h265" => "Prefer H.265 / HEVC decoding (VA-API)",
        "settings.cast_input" => "Allow mouse &amp; keyboard control while casting",
        "settings.update_group" => "Application Updates",
        "settings.auto_updates_title" => "Auto-check for updates",
        "settings.auto_updates_subtitle" => "Check GitHub Releases for new versions on startup",
        "settings.current_version" => "Current version: v%{ver}",
        "settings.update_not_checked" => "Not checked yet",
        "settings.update_check_btn" => "Check for Updates",
        "settings.update_apply_btn" => "Update & Restart",
        "settings.update_checking" => "Checking GitHub Releases...",
        "settings.update_available" => "New version v%{latest} available (current: v%{current})",
        "settings.update_up_to_date" => "You are on the latest version (v%{ver})",
        "settings.update_downloading" => "Downloading update... (%{progress}%)",
        "settings.update_verifying" => "Verifying SHA-256 checksum...",
        "settings.update_installing" => "Replacing executable...",
        "settings.update_restarting" => "Update complete. Restarting service...",
        "settings.update_manual" => "Please update manually from GitHub Releases.",
        "settings.update_error_fallback" => "Could not check for updates.",
        "settings.update_version_only" => "Version v%{ver}",
        "settings.about_desc" => "OPPO / OnePlus device connectivity companion for Linux Wayland",
        "settings.about_meta" => "Version %{ver} · Author: hb.tungg · GTK4 / Libadwaita",

        // Toasts & errors
        "toast.browse_error" => "Failed to load list: %{err}",
        "toast.dl_dir_updated" => "Download folder updated: %{dir}",
        "toast.update_error" => "Update: %{msg}",
        "toast.update_restarting" => "Update complete. Reopen the app to use the new version.",
        "toast.connecting_to" => "Connecting to %{ip}...",
        "toast.connect_error" => "Connection error: %{err}",
        "toast.disconnected" => "Disconnected",
        "toast.disconnect_error" => "Disconnect error: %{err}",
        "toast.conn_accepted" => "Connection accepted",
        "toast.downloading_files" => "Downloading %{count} files from phone...",
        "toast.queued_downloads" => "Queued %{count} files for download",
        "toast.download_error" => "Download error: %{err}",
        "toast.opening_file" => "Opening %{name}...",
        "toast.open_file_error" => "Failed to open %{name}: %{err}",
        "toast.copied_image" => "Image copied to Wayland Clipboard",
        "toast.copy_image_error" => "Failed to copy image: %{err}",
        "toast.no_phone_upload" => "No phone connected to send files",
        "toast.sending_files" => "Sending %{count} files to %{name}",
        "toast.send_files_error" => "Failed to send files: %{err}",
        "toast.copied_clipboard" => "Copied to Clipboard",
        "toast.no_phone_connected" => "No phone connected",
        "toast.sending_clip_img" => "Sending Clipboard image to %{name}",
        "toast.send_clip_img_error" => "Failed to send Clipboard image: %{err}",
        "toast.dl_dir_error" => "Failed to change download folder: %{err}",
        "toast.save_auto_connect_error" => "Failed to save auto-connect setting: %{err}",
        "toast.save_auto_update_error" => "Failed to save update setting: %{err}",
        "toast.check_update_failed" => "Update check failed: %{err}",
        "toast.apply_update_failed" => "Update failed: %{err}",
        "toast.clip_no_png" => "No PNG image found in Clipboard",
        "toast.clip_read_err" => "Failed to read Clipboard image: %{err}",
        "toast.clip_empty" => "Clipboard image is empty",
        "toast.clip_save_err" => "Failed to save temporary image: %{err}",

        _ => return None,
    })
}

fn vi_text(key: &str) -> Option<&'static str> {
    Some(match key {
        // Diagnostics & session status
        "diagnostics.cause_separator" => ": ",
        "diagnostics.combined_separator" => "; ",
        "diagnostics.client.request_rejected" => "Thiết bị đã từ chối yêu cầu",
        "diagnostics.client.daemon_unreachable" => "Không thể kết nối dịch vụ nền",
        "diagnostics.client.daemon_socket_missing" => "Socket dịch vụ nền chưa sẵn sàng",
        "diagnostics.client.runtime_dir_unavailable" => "Không xác định được thư mục runtime",
        "diagnostics.client.socket_connect_failed" => "Không thể kết nối tới socket dịch vụ nền",
        "diagnostics.client.devices_data_missing" => "Thiếu dữ liệu danh sách thiết bị",
        "diagnostics.client.status_data_missing" => "Thiếu dữ liệu trạng thái dịch vụ nền",
        "diagnostics.client.cast_receive_invalid" => "Phản hồi chiếu màn hình không hợp lệ",
        "diagnostics.client.cast_status_invalid" => "Trạng thái chiếu màn hình không hợp lệ",
        "diagnostics.client.expand_receive_invalid" => "Phản hồi mở rộng màn hình không hợp lệ",
        "diagnostics.client.expand_status_invalid" => "Trạng thái mở rộng màn hình không hợp lệ",
        "diagnostics.client.expand_status_data_missing" => "Thiếu dữ liệu mở rộng màn hình",
        "diagnostics.client.expand_status_payload_invalid" => "Dữ liệu mở rộng màn hình không hợp lệ",
        "diagnostics.client.kms_status_data_missing" => "Thiếu dữ liệu trạng thái KMS",
        "diagnostics.client.kms_status_invalid" => "Trạng thái KMS không hợp lệ",
        "diagnostics.client.kms_receive_data_missing" => "Thiếu dữ liệu phản hồi KMS",
        "diagnostics.client.kms_return_invalid" => "Kết quả trả về KMS không hợp lệ",
        "diagnostics.client.response_too_large" => "Phản hồi từ dịch vụ nền quá lớn",
        "diagnostics.client.response_invalid" => "Phản hồi từ dịch vụ nền không hợp lệ",
        "diagnostics.client.result_code_missing" => "Thiếu mã kết quả từ dịch vụ nền",
        "diagnostics.client.request_timeout" => "Hết thời gian chờ phản hồi từ dịch vụ nền",
        "diagnostics.client.ack_invalid" => "Phản hồi xác nhận không hợp lệ",
        "diagnostics.reverse.busy" => "Đang có kết nối khác đang tiến hành",
        "diagnostics.reverse.already_connected" => "Thiết bị đã được kết nối",
        "diagnostics.reverse.dial_timeout" => "Hết thời gian kết nối tới điện thoại",
        "diagnostics.reverse.dial_failed" => "Không thể kết nối tới điện thoại: %{detail}",
        "diagnostics.reverse.approval_timeout" => "Hết thời gian chờ xác nhận trên điện thoại",
        "diagnostics.reverse.ukey2_response_invalid" => "Phản hồi bắt tay UKEY2 không hợp lệ",
        "diagnostics.reverse.connection_rejected" => "Điện thoại đã từ chối kết nối",
        "diagnostics.reverse.ukey2_negotiation_failed" => "Bắt tay mã hóa UKEY2 thất bại",
        "diagnostics.reverse.ukey2_secret_missing" => "Thiếu khóa phiên UKEY2",
        "diagnostics.reverse.ksc_unavailable" => "Chưa có chứng chỉ KSC để xác thực",
        "diagnostics.reverse.secure_sync_unencrypted" => "Gói đồng bộ không được mã hóa",
        "diagnostics.reverse.secure_sync_invalid" => "Gói đồng bộ mã hóa không hợp lệ",
        "diagnostics.reverse.secure_sync_rejected" => "Xác thực đồng bộ bị từ chối",
        "diagnostics.reverse.sync_response_invalid" => "Phản hồi đồng bộ không hợp lệ",
        "diagnostics.reverse.sync_not_returned" => "Điện thoại không trả về dữ liệu đồng bộ",
        "diagnostics.reverse.sync_data_invalid" => "Dữ liệu đồng bộ không hợp lệ",
        "diagnostics.reverse.scp_response_invalid" => "Phản hồi SCP không hợp lệ",
        "diagnostics.reverse.scp_message_unexpected" => "Nhận gói SCP ngoài dự kiến",
        "diagnostics.reverse.send_failed" => "Gửi dữ liệu tới điện thoại thất bại",
        "diagnostics.reverse.response_timeout" => "Điện thoại không phản hồi kịp thời",
        "diagnostics.reverse.read_failed" => "Đọc dữ liệu từ điện thoại thất bại",
        "diagnostics.reverse.frame_too_long" => "Khung dữ liệu vượt quá kích thước cho phép",
        "diagnostics.cast.stopped" => "Phiên chiếu màn hình đã dừng: %{detail}",
        "diagnostics.cast.probe_thread_failed" => "Không thể kiểm tra bộ giải mã phần cứng",
        "diagnostics.cast.start_rejected" => "Điện thoại từ chối bắt đầu chiếu màn hình",
        "diagnostics.cast.listener_start_failed" => "Không thể mở cổng nhận luồng chiếu",
        "diagnostics.cast.stop_request_failed" => "Gửi yêu cầu dừng chiếu thất bại",
        "diagnostics.cast.input_queue_unavailable" => "Hàng đợi điều khiển chưa sẵn sàng",
        "diagnostics.cast.input_channel_closed" => "Kênh điều khiển đã đóng",
        "diagnostics.cast.connection_timeout" => "Hết thời gian chờ kết nối chiếu màn hình",
        "diagnostics.cast.listener_closed" => "Cổng nhận luồng chiếu đã đóng",
        "diagnostics.cast.connection_closed" => "Kết nối chiếu màn hình đã đóng",
        "diagnostics.cast.input_connection_closed" => "Kênh điều khiển đã ngắt kết nối",
        "diagnostics.cast.input_send_failed" => "Gửi tín hiệu điều khiển thất bại",
        "diagnostics.cast.sdp_missing" => "Thiếu dữ liệu SDP trong tín hiệu WebRTC",
        "diagnostics.cast.ice_mline_missing" => "Thiếu chỉ số mline trong ứng viên ICE",
        "diagnostics.cast.ice_mline_invalid" => "Chỉ số mline ICE không hợp lệ",
        "diagnostics.cast.ice_candidate_missing" => "Thiếu thông tin ứng viên ICE",
        "device.connection_failed" => "Kết nối thất bại: %{detail}",
        "session.cast.idle" => "Sẵn sàng chiếu màn hình",
        "session.cast.probing" => "Đang kiểm tra bộ giải mã VA-API & PipeWire...",
        "session.cast.starting" => "Đang gửi yêu cầu chiếu màn hình tới điện thoại...",
        "session.cast.waiting" => "Đang chờ điện thoại xác nhận chiếu màn hình...",
        "session.cast.negotiating" => "Đang thiết lập luồng WebRTC H.264/H.265 & Audio...",
        "session.cast.displaying" => "Đang chiếu màn hình trực tiếp",
        "session.cast.stopping" => "Đang dừng chiếu màn hình...",
        "session.cast.failed" => "Chiếu màn hình thất bại",

        // Navigation & Header
        "nav.section" => "ĐIỀU HƯỚNG",
        "nav.devices" => "Thiết bị",
        "nav.cast" => "Chiếu màn hình",
        "nav.transfers" => "Truyền tệp",
        "nav.files" => "Tệp & Ảnh",
        "nav.sync" => "Đồng bộ",
        "nav.sync_title" => "Clipboard & Thông báo",
        "nav.settings" => "Cài đặt",
        "header.refresh_tooltip" => "Làm mới & quét thiết bị LAN",
        "header.sidebar_toggle_tooltip" => "Mở / Ẩn thanh điều hướng",

        // Banners
        "banner.pair_new" => "Yêu cầu kết nối mới",
        "banner.pair_from" => "Yêu cầu kết nối từ %{name} (%{addr})",
        "banner.reject" => "Từ chối",
        "banner.accept" => "Chấp nhận",
        "banner.update_available" => "Có phiên bản Oplus Ultra v%{ver} mới trên GitHub",
        "banner.update_btn" => "Cập nhật",
        "banner.update_dismiss_tooltip" => "Ẩn thông báo cập nhật",

        // Devices tab
        "devices.no_device" => "Chưa kết nối thiết bị",
        "devices.ready_to_connect" => "Sẵn sàng kết nối",
        "devices.scanning_lan" => "Đang quét thiết bị OPPO / OnePlus trong mạng LAN...",
        "devices.daemon_active" => "Dịch vụ nền v%{ver} đang hoạt động — Chọn thiết bị bên dưới để kết nối",
        "devices.daemon_connecting" => "Đang kết nối dịch vụ nền: %{err}",
        "devices.status_online" => "Đã kết nối",
        "devices.status_offline" => "Ngoại tuyến",
        "devices.status_disconnected" => "Chưa kết nối",
        "devices.status_connecting" => "Đang kết nối",
        "devices.connect_btn" => "Kết nối",
        "devices.disconnect_btn" => "Ngắt kết nối",
        "devices.cast_btn" => "Chiếu màn hình",
        "devices.metric_connection" => "KẾT NỐI",
        "devices.metric_battery" => "PIN",
        "devices.metric_activity" => "HOẠT ĐỘNG",
        "devices.metric_activity_idle" => "0 truyền tệp · 0 clipboard",
        "devices.metric_activity_val" => "%{transfers} đang truyền · %{clipboard} clipboard",
        "devices.charging_prefix" => "Đang sạc ",
        "devices.available_section" => "THIẾT BỊ KHẢ DỤNG",
        "devices.rescan" => "Quét lại",
        "devices.empty_title" => "Chưa tìm thấy thiết bị OPPO / OnePlus nào",
        "devices.empty_subtitle" => "Đảm bảo điện thoại cùng mạng Wi-Fi hoặc đã cắm USB, sau đó bấm Quét lại.",
        "devices.quick_drop_hint" => "Kéo thả tệp vào bất kỳ đâu trong cửa sổ để gửi nhanh sang điện thoại",
        "devices.pick_files" => "Chọn tệp",
        "devices.pick_files_dialog" => "Chọn tệp để gửi sang điện thoại",
        "devices.default_device_name" => "Thiết bị OPPO",

        // Connection guards
        "guard.go_devices" => "Mở mục Thiết bị",
        "guard.cast_title" => "Chiếu màn hình cần kết nối điện thoại",
        "guard.cast_desc" => "Kết nối điện thoại ở mục Thiết bị để chiếu màn hình.",
        "guard.transfers_title" => "Truyền tệp cần kết nối điện thoại",
        "guard.transfers_desc" => "Kết nối điện thoại ở mục Thiết bị để gửi và nhận tệp 2 chiều.",
        "guard.files_title" => "Duyệt Tệp & Ảnh cần kết nối điện thoại",
        "guard.files_desc" => "Kết nối điện thoại ở mục Thiết bị để xem album ảnh và tệp tin.",
        "guard.sync_title" => "Clipboard & Thông báo cần kết nối điện thoại",
        "guard.sync_desc" => "Kết nối điện thoại ở mục Thiết bị để đồng bộ Clipboard và thông báo.",

        // Screen Cast tab & viewport window
        "cast.card_title" => "Chiếu màn hình điện thoại",
        "cast.card_desc" => "Giải mã phần cứng H.264/H.265 qua VA-API, âm thanh Opus qua PipeWire, điều khiển chuột, bàn phím và kéo thả tệp lên màn hình điện thoại.",
        "cast.start_btn" => "Bắt đầu chiếu",
        "cast.stop_btn" => "Dừng chiếu",
        "cast.shortcuts_section" => "PHÍM TẮT TRONG CỬA SỔ CHIẾU",
        "cast.shortcut_back" => "Quay lại",
        "cast.shortcut_home" => "Màn hình chính",
        "cast.shortcut_recents" => "Ứng dụng gần đây",
        "cast.shortcut_volume" => "Tăng / Giảm âm lượng",
        "cast.shortcut_lock" => "Khóa màn hình",
        "cast.drop_title" => "Kéo thả tệp hoặc thư mục vào đây để gửi sang điện thoại",
        "cast.drop_subtitle" => "Hỗ trợ kéo thả nhiều tệp, ảnh, video hoặc cả thư mục cùng lúc",
        "cast.window_title" => "Chiếu màn hình — %{name}",
        "cast.window_connecting" => "%{name} — Đang kết nối chiếu màn hình...",
        "cast.window_ended" => "%{name} — Phiên chiếu đã kết thúc",
        "cast.window_error" => "Lỗi: %{detail}",
        "cast.tip_back" => "Quay lại (Alt+Left)",
        "cast.tip_home" => "Màn hình chính (Alt+H)",
        "cast.tip_recents" => "Ứng dụng gần đây (Alt+R)",
        "cast.tip_vol_down" => "Giảm âm lượng (Ctrl+Down)",
        "cast.tip_vol_up" => "Tăng âm lượng (Ctrl+Up)",
        "cast.tip_lock" => "Khóa màn hình (Ctrl+Shift+L)",
        "cast.tip_toggle_input" => "Tạm dừng / Bật điều khiển chuột phím",
        "cast.phase_idle" => "Sẵn sàng",
        "cast.phase_probing" => "Đang kiểm tra VA-API / PipeWire...",
        "cast.phase_starting" => "Đang khởi động phiên chiếu...",
        "cast.phase_waiting" => "Chờ xác nhận trên điện thoại...",
        "cast.phase_negotiating" => "Đang thiết lập WebRTC...",
        "cast.phase_displaying" => "Đang chiếu trực tiếp",
        "cast.phase_stopping" => "Đang dừng...",
        "cast.phase_failed" => "Chiếu màn hình thất bại",

        // File Transfer tab
        "transfers.drop_title" => "Kéo thả tệp hoặc thư mục vào đây để gửi sang điện thoại",
        "transfers.drop_subtitle" => "Hỗ trợ mọi trình quản lý tệp Wayland (Nautilus, Dolphin, Thunar...) hoặc chọn trực tiếp bên dưới",
        "transfers.pick_files" => "Chọn tệp",
        "transfers.pick_folder" => "Chọn thư mục",
        "transfers.pick_folder_dialog" => "Chọn thư mục để gửi sang điện thoại",
        "transfers.send_clipboard_img" => "Gửi ảnh Clipboard",
        "transfers.history_section" => "TIẾN TRÌNH & LỊCH SỬ TRUYỀN TỆP (2 CHIỀU)",
        "transfers.open_dir" => "Mở thư mục nhận",
        "transfers.empty_title" => "Chưa có lượt truyền tệp nào",
        "transfers.empty_subtitle" => "Kéo thả tệp vào khung phía trên hoặc tải tệp từ tab Tệp &amp; Ảnh",
        "transfers.dir_outgoing" => "PC → ĐT",
        "transfers.dir_incoming" => "ĐT → PC",
        "transfers.default_file" => "Tệp",
        "transfers.extra_files" => " (+%{count} tệp)",
        "transfers.state_waiting" => "Đang chờ",
        "transfers.state_sending" => "Đang gửi",
        "transfers.state_receiving" => "Đang nhận",
        "transfers.state_done" => "Hoàn tất",
        "transfers.state_cancelled" => "Đã hủy",
        "transfers.state_error" => "Lỗi",
        "transfers.cancel_tooltip" => "Hủy truyền tệp",

        // Files & Photos browser tab
        "files.cat_albums" => "Album",
        "files.cat_recent" => "Gần đây",
        "files.cat_video" => "Video",
        "files.cat_docs" => "Tài liệu",
        "files.cat_audio" => "Âm thanh",
        "files.cat_downloads" => "Tải xuống",
        "files.cat_storage" => "Bộ nhớ",
        "files.loading_default" => "Đang tải dữ liệu từ điện thoại...",
        "files.loading_cat" => "Đang tải %{name} từ điện thoại...",
        "files.loading_albums" => "Đang tải danh sách Album từ điện thoại...",
        "files.opening" => "Đang mở %{name}...",
        "files.view_toggle_tooltip" => "Chuyển chế độ Lưới / Danh sách",
        "files.up_tooltip" => "Thư mục cha",
        "files.back_albums_tooltip" => "Quay lại danh sách Album",
        "files.section_hint" => "Chọn Album, Ảnh, Video hoặc Bộ nhớ để duyệt tệp trên điện thoại",
        "files.search_placeholder" => "Tìm tệp...",
        "files.search_title" => "Tìm kiếm: %{query}",
        "files.selected_count" => "Đã chọn %{count} tệp",
        "files.clear_selection" => "Bỏ chọn",
        "files.download_all" => "Tải về tất cả",
        "files.empty_initial_title" => "Thư viện ảnh & Tệp trên điện thoại",
        "files.empty_initial_desc" => "Chọn Album, Ảnh, Video hoặc kéo thả tệp trực tiếp vào đây để gửi sang điện thoại",
        "files.empty_folder_title" => "Không có tệp nào",
        "files.empty_folder_desc" => "Thư mục hoặc danh mục này hiện đang trống",
        "files.load_more" => "Tải thêm...",
        "files.menu_open" => "Mở tệp (tự đồng bộ khi sửa)",
        "files.menu_copy_image" => "Sao chép ảnh vào Clipboard",
        "files.menu_download" => "Tải về máy",
        "files.download_tooltip" => "Tải về máy",
        "files.count_partial" => "%{loaded} / %{total} mục",
        "files.count_all" => "%{count} mục",
        "files.folder" => "Thư mục",
        "files.album" => "Album",

        // Sync (Clipboard & Notifications) tab
        "sync.clipboard_section" => "LỊCH SỬ CLIPBOARD",
        "sync.send_clipboard_img" => "Gửi ảnh Clipboard",
        "sync.clear_history" => "Xóa lịch sử",
        "sync.clipboard_empty_title" => "Chưa có lịch sử Clipboard",
        "sync.clipboard_empty_sub" => "Nội dung copy giữa điện thoại và PC sẽ hiện ở đây",
        "sync.source_phone" => "Điện thoại",
        "sync.source_pc" => "Máy tính (PC)",
        "sync.chars_count" => "%{src}  •  %{count} ký tự",
        "sync.copy_again_tooltip" => "Sao chép lại",
        "sync.notif_section" => "THÔNG BÁO ĐIỆN THOẠI",
        "sync.clear_notif" => "Xóa thông báo",
        "sync.notif_empty_title" => "Chưa có thông báo nào từ điện thoại",
        "sync.notif_empty_sub" => "Thông báo mới trên điện thoại sẽ đồng bộ sang đây và lên D-Bus",

        // Settings tab
        "settings.appearance_group" => "Giao diện Material 3",
        "settings.language_title" => "Ngôn ngữ",
        "settings.language_subtitle" => "Chọn ngôn ngữ hiển thị cho ứng dụng",
        "settings.color_mode_title" => "Chế độ màu",
        "settings.color_mode_subtitle" => "Chuyển đổi giao diện Sáng / Tối hoặc theo hệ thống",
        "settings.theme_dark" => "Tối",
        "settings.theme_light" => "Sáng",
        "settings.theme_system" => "Theo hệ thống",
        "settings.palette_title" => "Bảng màu gốc (Source Color)",
        "settings.palette_subtitle" => "Tự động đồng bộ toàn bộ 5 tầng bề mặt, nút bấm và thanh điều hướng",
        "settings.conn_group" => "Kết nối",
        "settings.auto_connect_title" => "Tự động kết nối lại thiết bị đã ghép nối",
        "settings.auto_connect_subtitle" => "Tự tìm và kết nối lại điện thoại khi khởi động (tạm dừng nếu ngắt thủ công)",
        "settings.storage_group" => "Lưu trữ &amp; Truyền tệp",
        "settings.dl_dir_title" => "Thư mục lưu tệp tải về",
        "settings.dl_dir_loading" => "Đang tải...",
        "settings.choose_folder" => "Chọn thư mục",
        "settings.choose_dl_dir_dialog" => "Chọn thư mục lưu tệp tải từ điện thoại",
        "settings.cast_group" => "Chiếu màn hình",
        "settings.cast_audio" => "Phát âm thanh điện thoại (PipeWire Opus)",
        "settings.cast_h265" => "Ưu tiên giải mã H.265 / HEVC (VA-API)",
        "settings.cast_input" => "Cho phép điều khiển chuột &amp; bàn phím khi chiếu",
        "settings.update_group" => "Cập nhật ứng dụng",
        "settings.auto_updates_title" => "Tự kiểm tra cập nhật",
        "settings.auto_updates_subtitle" => "Kiểm tra bản phát hành mới trên GitHub khi khởi động",
        "settings.current_version" => "Phiên bản hiện tại: v%{ver}",
        "settings.update_not_checked" => "Chưa kiểm tra cập nhật",
        "settings.update_check_btn" => "Kiểm tra cập nhật",
        "settings.update_apply_btn" => "Cập nhật & Khởi động lại",
        "settings.update_checking" => "Đang kiểm tra bản phát hành trên GitHub...",
        "settings.update_available" => "Có phiên bản mới v%{latest} (đang dùng v%{current})",
        "settings.update_up_to_date" => "Bạn đang dùng bản mới nhất (v%{ver})",
        "settings.update_downloading" => "Đang tải gói cập nhật... (%{progress}%)",
        "settings.update_verifying" => "Đang xác minh toàn vẹn SHA-256...",
        "settings.update_installing" => "Đang thay thế tệp thực thi...",
        "settings.update_restarting" => "Cập nhật hoàn tất. Đang khởi động lại dịch vụ...",
        "settings.update_manual" => "Vui lòng cập nhật thủ công từ GitHub Releases.",
        "settings.update_error_fallback" => "Không thể kiểm tra cập nhật.",
        "settings.update_version_only" => "Phiên bản v%{ver}",
        "settings.about_desc" => "Ứng dụng kết nối thiết bị OPPO / OnePlus trên Linux Wayland",
        "settings.about_meta" => "Phiên bản %{ver} · Tác giả: hb.tungg · GTK4 / Libadwaita",

        // Toasts & errors
        "toast.browse_error" => "Lỗi tải danh sách: %{err}",
        "toast.dl_dir_updated" => "Đã đổi thư mục tải về: %{dir}",
        "toast.update_error" => "Cập nhật: %{msg}",
        "toast.update_restarting" => "Cập nhật hoàn tất. Mở lại ứng dụng để dùng phiên bản mới.",
        "toast.connecting_to" => "Đang kết nối tới %{ip}...",
        "toast.connect_error" => "Lỗi kết nối: %{err}",
        "toast.disconnected" => "Đã ngắt kết nối",
        "toast.disconnect_error" => "Lỗi ngắt kết nối: %{err}",
        "toast.conn_accepted" => "Đã chấp nhận kết nối",
        "toast.downloading_files" => "Đang tải %{count} tệp từ điện thoại...",
        "toast.queued_downloads" => "Đã đưa %{count} tệp vào hàng đợi tải về",
        "toast.download_error" => "Lỗi tải tệp: %{err}",
        "toast.opening_file" => "Đang mở %{name}...",
        "toast.open_file_error" => "Không mở được %{name}: %{err}",
        "toast.copied_image" => "Đã sao chép ảnh vào Clipboard Wayland",
        "toast.copy_image_error" => "Lỗi sao chép ảnh: %{err}",
        "toast.no_phone_upload" => "Chưa có điện thoại nào kết nối để gửi tệp",
        "toast.sending_files" => "Đang gửi %{count} tệp sang %{name}",
        "toast.send_files_error" => "Lỗi gửi tệp: %{err}",
        "toast.copied_clipboard" => "Đã sao chép vào Clipboard",
        "toast.no_phone_connected" => "Chưa kết nối điện thoại",
        "toast.sending_clip_img" => "Đang gửi ảnh Clipboard sang %{name}",
        "toast.send_clip_img_error" => "Lỗi gửi ảnh Clipboard: %{err}",
        "toast.dl_dir_error" => "Lỗi đổi thư mục tải: %{err}",
        "toast.save_auto_connect_error" => "Không thể lưu cài đặt tự kết nối: %{err}",
        "toast.save_auto_update_error" => "Không thể lưu cài đặt cập nhật: %{err}",
        "toast.check_update_failed" => "Kiểm tra cập nhật thất bại: %{err}",
        "toast.apply_update_failed" => "Cập nhật thất bại: %{err}",
        "toast.clip_no_png" => "Clipboard hiện không có ảnh PNG nào",
        "toast.clip_read_err" => "Không đọc được ảnh Clipboard: %{err}",
        "toast.clip_empty" => "Ảnh Clipboard rỗng",
        "toast.clip_save_err" => "Không lưu được ảnh tạm: %{err}",

        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_locale_is_english() {
        assert_eq!(Locale::default(), Locale::English);
        assert_eq!(LanguagePreference::default().locale, Locale::English);
    }

    #[test]
    fn locale_formats_placeholders() {
        assert_eq!(
            Locale::English.fmt("settings.current_version", &[("ver", "1.0.1")]),
            "Current version: v1.0.1"
        );
        assert_eq!(
            Locale::Vietnamese.fmt("settings.current_version", &[("ver", "1.0.1")]),
            "Phiên bản hiện tại: v1.0.1"
        );
    }

    #[test]
    fn locale_code_parsing() {
        assert_eq!(Locale::from_code("en"), Some(Locale::English));
        assert_eq!(Locale::from_code("eng"), Some(Locale::English));
        assert_eq!(Locale::from_code("vi"), Some(Locale::Vietnamese));
        assert_eq!(Locale::from_code("vn"), Some(Locale::Vietnamese));
        assert_eq!(Locale::from_code("fr"), None);
    }
}
