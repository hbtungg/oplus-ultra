//! `oplus-ultra-gui` — Native GTK4 + Libadwaita desktop client for
//! OPPO / OnePlus / realme devices on Linux (Wayland / Hyprland), powered by
//! the embedded `oplus-ultra-daemon` engine and native WebRTC + VA-API + PipeWire media stack.

#[allow(dead_code)]
mod cast_input;
#[allow(dead_code)]
mod cast_media;
#[allow(dead_code)]
mod cast_session;
#[allow(dead_code)]
mod cast_settings;
mod cast_window;
#[allow(dead_code)]
mod client;
#[allow(dead_code)]
mod diagnostic;
mod file_browser;
#[allow(dead_code)]
mod i18n;
mod motion;
#[allow(dead_code)]
mod state;
mod theme;
#[allow(dead_code)]
mod webrtc_net;

use crate::cast_window::CastViewportWindow;
use crate::client::DaemonClient;
use crate::file_browser::{BrowserCommand, DecodedThumb, FileBrowserView};
use crate::state::{DaemonStatus, DeviceInfo, DiscoveredDevice, FileTransfersSnapshot};
use adw::prelude::*;
use gtk4 as gtk;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;
use oplus_ultra_daemon::file_share::browse::BrowseResponse;
use oplus_ultra_daemon::state::{ClipboardItem, NotificationItem};
use serde_json::json;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{LazyLock, mpsc as std_mpsc};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;

const APP_ID: &str = "io.github.ruyan_lyu.OplusUltra";

pub static TOKIO_RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("oplus-rt")
        .build()
        .expect("Failed to create Tokio runtime")
});

enum AppCmd {
    Refresh,
    Discover,
    Connect {
        ip: String,
        device_id: String,
        port: Option<u16>,
    },
    Disconnect {
        device_id: String,
    },
    AcceptConn {
        device_address: String,
        connection_id: String,
    },
    RejectConn {
        device_address: String,
        connection_id: String,
    },
    Browser(BrowserCommand),
    CopyClipboardText(String),
    ClearClipboardHistory,
    SendClipboardImage,
    ClearNotifications,
    SetDownloadDir(Option<String>),
    SetAutoConnect(bool),
    SetAutoCheckUpdates(bool),
    FetchUpdateStatus,
    CheckUpdate,
    ApplyUpdate,
}

enum AppEvt {
    Snapshot {
        status: Result<DaemonStatus, String>,
        devices: Vec<DeviceInfo>,
        discovered: Vec<DiscoveredDevice>,
        transfers: Option<FileTransfersSnapshot>,
        clipboard: Vec<ClipboardItem>,
        notifications: Vec<NotificationItem>,
    },
    ConnectionRequest {
        device_name: String,
        device_address: String,
        connection_id: String,
    },
    BrowseResult {
        title: String,
        storage_path: Option<String>,
        is_album_list: bool,
        append: bool,
        result: Result<BrowseResponse, String>,
    },
    ThumbnailReady {
        file_path: String,
        thumb: DecodedThumb,
    },
    Toast(String),
    DownloadDirUpdated(String),
    UpdateStatusChanged(oplus_ultra_daemon::updater::UpdateStatus),
}

fn main() -> glib::ExitCode {
    let _ = tracing_subscriber::fmt()
        .with_max_level(oplus_ultra_daemon::log_level_from_env())
        .try_init();

    // Start in-process embedded daemon (or attach seamlessly if external daemon holds the lock).
    let _daemon_guard = TOKIO_RT.block_on(async {
        let state = oplus_ultra_daemon::state::AppState::new();
        match oplus_ultra_daemon::start_daemon_service(state).await {
            Ok(handle) => handle,
            Err(err) => {
                tracing::warn!("Embedded daemon failed to start (will try external IPC): {err}");
                None
            }
        }
    });

    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|_| {
        if let Some(display) = gdk::Display::default() {
            let theme = gtk::IconTheme::for_display(&display);
            if (!theme.has_icon("phone-symbolic") || !theme.has_icon("video-display-symbolic"))
                && let Some(settings) = gtk::Settings::default()
            {
                settings.set_gtk_icon_theme_name(Some("Adwaita"));
            }
        }
        gtk::Window::set_default_icon_name(APP_ID);
        i18n::init();
        theme::init();
    });
    app.connect_activate(build_ui);
    app.run()
}

struct PendingApproval {
    device_address: String,
    connection_id: String,
}

fn build_ui(app: &adw::Application) {
    // Single-instance guard: clicking the tray icon or app launcher while already
    // open focuses the existing window instead of spawning duplicate windows.
    if let Some(win) = app
        .active_window()
        .or_else(|| app.windows().into_iter().next())
    {
        win.present();
        return;
    }

    let (cmd_tx, cmd_rx) = std_mpsc::channel::<AppCmd>();
    let (evt_tx, evt_rx) = std_mpsc::channel::<AppEvt>();

    let active_device_shared: Rc<RefCell<Option<DeviceInfo>>> = Rc::new(RefCell::new(None));
    let download_dir_shared: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));
    let pending_approval: Rc<RefCell<Option<PendingApproval>>> = Rc::new(RefCell::new(None));
    let cast_window_slot: Rc<RefCell<Option<Rc<CastViewportWindow>>>> = Rc::new(RefCell::new(None));
    let cast_input_enabled = Rc::new(RefCell::new(true));

    spawn_backend_worker(cmd_rx, evt_tx.clone());
    spawn_event_hub_listener(evt_tx);

    // Content stack driven by the left Sidebar (transitions handled via M3 motion.rs).
    let stack = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::None)
        .hexpand(true)
        .vexpand(true)
        .build();

    let header_title = gtk::Label::builder()
        .label(i18n::tr("nav.devices"))
        .xalign(0.0)
        .css_classes(["m3-top-app-title"])
        .build();

    let spinner = gtk::Spinner::builder()
        .visible(false)
        .valign(gtk::Align::Center)
        .build();

    let refresh_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
    refresh_btn.add_css_class("m3-icon-tonal-btn");
    refresh_btn.set_tooltip_text(Some(i18n::tr("header.refresh_tooltip")));

    let header = adw::HeaderBar::builder().show_title(false).build();
    let sidebar_toggle_btn = gtk::ToggleButton::builder()
        .icon_name("sidebar-show-symbolic")
        .tooltip_text(i18n::tr("header.sidebar_toggle_tooltip"))
        .visible(false)
        .css_classes(["m3-icon-toggle-btn"])
        .build();
    header.pack_start(&sidebar_toggle_btn);
    header.pack_start(&header_title);
    header.pack_end(&refresh_btn);
    header.pack_end(&spinner);

    // Incoming pairing approval banner card (smooth M3 slide-down revealer).
    let pair_revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .transition_duration(260)
        .reveal_child(false)
        .build();
    let pair_card = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    pair_card.add_css_class("info-banner");
    pair_card.set_margin_top(8);
    pair_card.set_margin_start(16);
    pair_card.set_margin_end(16);
    let pair_label = gtk::Label::builder()
        .label(i18n::tr("banner.pair_new"))
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["m3-title-sm"])
        .build();
    let pair_reject_btn = gtk::Button::builder()
        .label(i18n::tr("banner.reject"))
        .css_classes(["m3-error-tonal-btn", "pill"])
        .build();
    let pair_accept_btn = gtk::Button::builder()
        .label(i18n::tr("banner.accept"))
        .css_classes(["m3-filled-btn", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        let pa = Rc::clone(&pending_approval);
        let rev = pair_revealer.clone();
        pair_reject_btn.connect_clicked(move |_| {
            if let Some(req) = pa.borrow_mut().take() {
                let _ = tx.send(AppCmd::RejectConn {
                    device_address: req.device_address,
                    connection_id: req.connection_id,
                });
            }
            rev.set_reveal_child(false);
        });
    }
    {
        let tx = cmd_tx.clone();
        let pa = Rc::clone(&pending_approval);
        let rev = pair_revealer.clone();
        pair_accept_btn.connect_clicked(move |_| {
            if let Some(req) = pa.borrow_mut().take() {
                let _ = tx.send(AppCmd::AcceptConn {
                    device_address: req.device_address,
                    connection_id: req.connection_id,
                });
            }
            rev.set_reveal_child(false);
        });
    }
    pair_card.append(&pair_label);
    pair_card.append(&pair_reject_btn);
    pair_card.append(&pair_accept_btn);
    pair_revealer.set_child(Some(&pair_card));

    // Compact translucent update banner (shown only when a newer GitHub release is available).
    let update_banner_revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .transition_duration(260)
        .reveal_child(false)
        .build();
    let update_banner = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    update_banner.add_css_class("info-banner");
    update_banner.set_margin_top(8);
    update_banner.set_margin_start(16);
    update_banner.set_margin_end(16);
    let update_banner_label = gtk::Label::builder()
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["m3-body-md"])
        .build();
    let update_banner_btn = gtk::Button::builder()
        .label(i18n::tr("banner.update_btn"))
        .css_classes(["m3-filled-btn", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        update_banner_btn.connect_clicked(move |_| {
            let _ = tx.send(AppCmd::ApplyUpdate);
        });
    }
    let update_banner_dismiss = gtk::Button::from_icon_name("window-close-symbolic");
    update_banner_dismiss.add_css_class("m3-icon-tonal-btn");
    update_banner_dismiss.set_tooltip_text(Some(i18n::tr("banner.update_dismiss_tooltip")));
    {
        let rev = update_banner_revealer.clone();
        update_banner_dismiss.connect_clicked(move |_| {
            rev.set_reveal_child(false);
        });
    }
    update_banner.append(&update_banner_label);
    update_banner.append(&update_banner_btn);
    update_banner.append(&update_banner_dismiss);
    update_banner_revealer.set_child(Some(&update_banner));

    // -----------------------------------------------------------------------
    // Tab 1: Thiết bị (Compact Device Panel + Live Telemetry + Devices List)
    // -----------------------------------------------------------------------
    let devices_page = gtk::Box::new(gtk::Orientation::Vertical, 16);
    devices_page.set_valign(gtk::Align::Start);
    devices_page.set_margin_top(20);
    devices_page.set_margin_bottom(24);
    devices_page.set_margin_start(24);
    devices_page.set_margin_end(24);

    let hero_card = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    hero_card.add_css_class("device-panel");
    hero_card.set_valign(gtk::Align::Start);

    let hero_avatar = gtk::Box::new(gtk::Orientation::Vertical, 0);
    hero_avatar.add_css_class("device-avatar");
    hero_avatar.set_size_request(58, 58);
    hero_avatar.set_hexpand(false);
    hero_avatar.set_vexpand(false);
    hero_avatar.set_halign(gtk::Align::Center);
    hero_avatar.set_valign(gtk::Align::Center);
    let hero_phone_icon = gtk::Image::from_icon_name("phone-symbolic");
    hero_phone_icon.set_pixel_size(26);
    hero_phone_icon.set_halign(gtk::Align::Center);
    hero_phone_icon.set_valign(gtk::Align::Center);
    hero_phone_icon.set_vexpand(true);
    hero_avatar.append(&hero_phone_icon);

    let hero_info = gtk::Box::new(gtk::Orientation::Vertical, 4);
    hero_info.set_hexpand(true);
    hero_info.set_valign(gtk::Align::Center);

    let hero_title_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    hero_title_row.set_valign(gtk::Align::Center);
    let hero_title = gtk::Label::builder()
        .label(i18n::tr("devices.no_device"))
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["m3-hero-title"])
        .build();
    let status_pill = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    status_pill.set_valign(gtk::Align::Center);
    status_pill.add_css_class("status-pill");
    status_pill.add_css_class("status-offline");
    let status_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    status_dot.set_valign(gtk::Align::Center);
    status_dot.add_css_class("status-dot");
    status_dot.add_css_class("status-dot-offline");
    let status_pill_label = gtk::Label::new(Some(i18n::tr("devices.status_offline")));
    status_pill.append(&status_dot);
    status_pill.append(&status_pill_label);
    hero_title_row.append(&hero_title);
    hero_title_row.append(&status_pill);

    let hero_subtitle = gtk::Label::builder()
        .label(i18n::tr("devices.scanning_lan"))
        .xalign(0.0)
        .wrap(true)
        .css_classes(["m3-body-md", "m3-on-surface-variant", "m3-numeric"])
        .build();

    hero_info.append(&hero_title_row);
    hero_info.append(&hero_subtitle);

    let hero_actions = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    hero_actions.set_valign(gtk::Align::Center);
    hero_actions.set_halign(gtk::Align::End);
    let cast_btn_content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    cast_btn_content.append(&gtk::Image::from_icon_name("video-display-symbolic"));
    let hero_cast_lbl = gtk::Label::new(Some(i18n::tr("devices.cast_btn")));
    cast_btn_content.append(&hero_cast_lbl);
    let hero_cast_btn = gtk::Button::builder()
        .child(&cast_btn_content)
        .visible(false)
        .css_classes(["m3-filled-btn", "pill"])
        .build();
    let disconnect_btn = gtk::Button::builder()
        .label(i18n::tr("devices.disconnect_btn"))
        .visible(false)
        .css_classes(["m3-error-tonal-btn", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        let dev = Rc::clone(&active_device_shared);
        disconnect_btn.connect_clicked(move |_| {
            if let Some(d) = dev.borrow().as_ref() {
                let _ = tx.send(AppCmd::Disconnect {
                    device_id: d.device_id.clone(),
                });
            }
        });
    }
    hero_actions.append(&hero_cast_btn);
    hero_actions.append(&disconnect_btn);

    hero_card.append(&hero_avatar);
    hero_card.append(&hero_info);
    hero_card.append(&hero_actions);
    devices_page.append(&hero_card);

    // Live 3-tile M3 status row (Kết nối / Pin / Hoạt động) inside an adaptive FlowBox.
    let telemetry_revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .transition_duration(240)
        .reveal_child(false)
        .build();
    let telemetry_strip = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .homogeneous(true)
        .column_spacing(12)
        .row_spacing(12)
        .min_children_per_line(1)
        .max_children_per_line(3)
        .build();

    let (tile_conn, metric_conn_icon, metric_conn_title, metric_conn_val) = build_metric_tile(
        "network-wireless-symbolic",
        i18n::tr("devices.metric_connection"),
        "Wi-Fi LAN",
        None,
    );
    let (tile_battery, metric_battery_icon, metric_battery_title, metric_battery_val) =
        build_metric_tile(
            "battery-full-symbolic",
            i18n::tr("devices.metric_battery"),
            "—",
            Some("metric-icon-tertiary"),
        );
    let (tile_activity, _metric_activity_icon, metric_activity_title, metric_activity_val) =
        build_metric_tile(
            "network-transmit-receive-symbolic",
            i18n::tr("devices.metric_activity"),
            i18n::tr("devices.metric_activity_idle"),
            Some("metric-icon-secondary"),
        );

    telemetry_strip.insert(&tile_conn, -1);
    telemetry_strip.insert(&tile_battery, -1);
    telemetry_strip.insert(&tile_activity, -1);
    telemetry_revealer.set_child(Some(&telemetry_strip));
    devices_page.append(&telemetry_revealer);

    let dev_head_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    dev_head_row.set_margin_top(4);
    let dev_head_lbl = gtk::Label::builder()
        .label(i18n::tr("devices.available_section"))
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["section-eyebrow"])
        .build();
    dev_head_row.append(&dev_head_lbl);
    let scan_btn_content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let scan_icon = gtk::Image::from_icon_name("view-refresh-symbolic");
    scan_icon.set_pixel_size(14);
    scan_btn_content.append(&scan_icon);
    let scan_btn_lbl = gtk::Label::new(Some(i18n::tr("devices.rescan")));
    scan_btn_content.append(&scan_btn_lbl);
    let scan_btn = gtk::Button::builder()
        .child(&scan_btn_content)
        .css_classes(["m3-ghost-pill"])
        .build();
    dev_head_row.append(&scan_btn);
    devices_page.append(&dev_head_row);

    let devices_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["m3-device-list"])
        .build();
    devices_page.append(&devices_list);

    // Wire both header Refresh and "Quét lại" with smooth spin + devices section pulse.
    {
        let tx = cmd_tx.clone();
        let list_ref = devices_list.clone();
        let sbtn = scan_btn.clone();
        let rbtn = refresh_btn.clone();
        let trigger_scan = Rc::new(move || {
            motion::pulse_spin_button(&sbtn, 850);
            motion::pulse_spin_button(&rbtn, 850);
            list_ref.add_css_class("devices-scanning");
            let l_clear = list_ref.clone();
            glib::timeout_add_local_once(Duration::from_millis(850), move || {
                l_clear.remove_css_class("devices-scanning");
            });
            let _ = tx.send(AppCmd::Discover);
            let _ = tx.send(AppCmd::Refresh);
        });
        let t1 = Rc::clone(&trigger_scan);
        scan_btn.connect_clicked(move |_| t1());
        let t2 = Rc::clone(&trigger_scan);
        refresh_btn.connect_clicked(move |_| t2());
    }

    // Compact quick-drop strip at bottom of Devices tab when connected (smooth revealer).
    let quick_drop_revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .transition_duration(280)
        .reveal_child(false)
        .build();
    let quick_drop_strip = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    quick_drop_strip.add_css_class("dropzone");
    let qd_icon_badge = gtk::Box::new(gtk::Orientation::Vertical, 0);
    qd_icon_badge.add_css_class("dropzone-icon-badge");
    qd_icon_badge.set_size_request(44, 44);
    qd_icon_badge.set_halign(gtk::Align::Center);
    qd_icon_badge.set_valign(gtk::Align::Center);
    let qd_icon = gtk::Image::from_icon_name("document-send-symbolic");
    qd_icon.set_pixel_size(20);
    qd_icon.set_halign(gtk::Align::Center);
    qd_icon.set_valign(gtk::Align::Center);
    qd_icon.set_vexpand(true);
    qd_icon.add_css_class("dropzone-icon");
    qd_icon_badge.append(&qd_icon);
    let qd_text = gtk::Label::builder()
        .label(i18n::tr("devices.quick_drop_hint"))
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .css_classes(["m3-body-md", "m3-on-surface-variant"])
        .build();
    let qd_pick_btn = gtk::Button::builder()
        .label(i18n::tr("devices.pick_files"))
        .valign(gtk::Align::Center)
        .css_classes(["m3-tonal-btn", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        qd_pick_btn.connect_clicked(move |btn| {
            let dialog = gtk::FileDialog::builder()
                .title(i18n::tr("devices.pick_files_dialog"))
                .build();
            let parent = btn.root().and_downcast::<gtk::Window>();
            let tx_cb = tx.clone();
            dialog.open_multiple(parent.as_ref(), gio::Cancellable::NONE, move |res| {
                if let Ok(files) = res {
                    let mut paths = Vec::new();
                    for i in 0..files.n_items() {
                        if let Some(f) = files.item(i).and_downcast::<gio::File>()
                            && let Some(p) = f.path()
                        {
                            paths.push(p);
                        }
                    }
                    if !paths.is_empty() {
                        let _ = tx_cb.send(AppCmd::Browser(BrowserCommand::UploadPaths { paths }));
                    }
                }
            });
        });
    }
    quick_drop_strip.append(&qd_icon_badge);
    quick_drop_strip.append(&qd_text);
    quick_drop_strip.append(&qd_pick_btn);
    attach_multi_format_drop(&quick_drop_strip, cmd_tx.clone(), true);
    quick_drop_revealer.set_child(Some(&quick_drop_strip));
    devices_page.append(&quick_drop_revealer);

    let devices_clamp = adw::Clamp::builder()
        .maximum_size(820)
        .child(&devices_page)
        .build();
    let devices_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&devices_clamp)
        .build();

    // -----------------------------------------------------------------------
    // Tab 2: Chiếu màn hình (Screen Cast)
    // -----------------------------------------------------------------------
    let cast_page = gtk::Box::new(gtk::Orientation::Vertical, 16);
    cast_page.set_valign(gtk::Align::Start);
    cast_page.set_margin_top(20);
    cast_page.set_margin_bottom(24);
    cast_page.set_margin_start(24);
    cast_page.set_margin_end(24);

    let cast_card = gtk::Box::new(gtk::Orientation::Vertical, 12);
    cast_card.add_css_class("surface-card");
    let cast_card_title = gtk::Label::builder()
        .label(i18n::tr("cast.card_title"))
        .xalign(0.0)
        .css_classes(["m3-title-lg"])
        .build();
    cast_card.append(&cast_card_title);
    let cast_desc = gtk::Label::builder()
        .label(i18n::tr("cast.card_desc"))
        .xalign(0.0)
        .wrap(true)
        .css_classes(["m3-body-md", "m3-on-surface-variant"])
        .build();
    cast_card.append(&cast_desc);

    let cast_btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let cast_start_btn = gtk::Button::builder()
        .label(i18n::tr("cast.start_btn"))
        .sensitive(false)
        .css_classes(["m3-filled-btn", "pill"])
        .build();
    let cast_stop_btn = gtk::Button::builder()
        .label(i18n::tr("cast.stop_btn"))
        .sensitive(false)
        .css_classes(["m3-error-tonal-btn", "pill"])
        .build();
    cast_btn_row.append(&cast_start_btn);
    cast_btn_row.append(&cast_stop_btn);
    cast_card.append(&cast_btn_row);
    cast_page.append(&cast_card);

    // Keyboard shortcuts reference for Cast viewport.
    let shortcuts_head = gtk::Label::builder()
        .label(i18n::tr("cast.shortcuts_section"))
        .xalign(0.0)
        .css_classes(["section-eyebrow"])
        .build();
    cast_page.append(&shortcuts_head);

    let shortcuts_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["m3-segmented-list"])
        .build();
    let mut shortcut_rows: Vec<(adw::ActionRow, &'static str)> = Vec::new();
    for (key_id, shortcut_key) in [
        ("cast.shortcut_back", "Alt + Left"),
        ("cast.shortcut_home", "Alt + H"),
        ("cast.shortcut_recents", "Alt + R"),
        ("cast.shortcut_volume", "Ctrl + Up / Down"),
        ("cast.shortcut_lock", "Ctrl + Shift + L"),
    ] {
        let row = adw::ActionRow::builder().title(i18n::tr(key_id)).build();
        let chip = gtk::Label::builder()
            .label(shortcut_key)
            .valign(gtk::Align::Center)
            .css_classes(["shortcut-chip"])
            .build();
        row.add_suffix(&chip);
        shortcuts_list.append(&row);
        shortcut_rows.push((row, key_id));
    }
    cast_page.append(&shortcuts_list);

    // Drag-to-Cast dropzone.
    let drop_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    drop_box.add_css_class("dropzone");
    let cast_drop_icon = gtk::Image::from_icon_name("document-send-symbolic");
    cast_drop_icon.set_pixel_size(28);
    cast_drop_icon.add_css_class("dropzone-icon");
    drop_box.append(&cast_drop_icon);
    let cast_drop_title = gtk::Label::builder()
        .label(i18n::tr("cast.drop_title"))
        .css_classes(["m3-title-md"])
        .build();
    drop_box.append(&cast_drop_title);
    let cast_drop_subtitle = gtk::Label::builder()
        .label(i18n::tr("cast.drop_subtitle"))
        .css_classes(["m3-body-sm", "m3-on-surface-variant"])
        .build();
    drop_box.append(&cast_drop_subtitle);
    attach_multi_format_drop(&drop_box, cmd_tx.clone(), true);
    cast_page.append(&drop_box);

    let cast_clamp = adw::Clamp::builder()
        .maximum_size(820)
        .child(&cast_page)
        .build();
    let cast_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&cast_clamp)
        .build();

    // -----------------------------------------------------------------------
    // Tab 3: Tệp & Ảnh (Photo Gallery & File Transfer Browser)
    // -----------------------------------------------------------------------
    let (fb_tx, fb_rx) = std_mpsc::channel::<BrowserCommand>();
    let file_browser = FileBrowserView::new(&fb_tx);
    {
        let main_tx = cmd_tx.clone();
        std::thread::spawn(move || {
            while let Ok(bc) = fb_rx.recv() {
                if main_tx.send(AppCmd::Browser(bc)).is_err() {
                    break;
                }
            }
        });
    }

    // -----------------------------------------------------------------------
    // Tab 4: Clipboard & Thông báo (History + Send Clipboard Image)
    // -----------------------------------------------------------------------
    let sync_page = gtk::Box::new(gtk::Orientation::Vertical, 16);
    sync_page.set_valign(gtk::Align::Start);
    sync_page.set_margin_top(20);
    sync_page.set_margin_bottom(24);
    sync_page.set_margin_start(24);
    sync_page.set_margin_end(24);

    let clip_head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let clip_head_lbl = gtk::Label::builder()
        .label(i18n::tr("sync.clipboard_section"))
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["section-eyebrow"])
        .build();
    clip_head.append(&clip_head_lbl);
    let send_clip_img_btn = gtk::Button::builder()
        .label(i18n::tr("sync.send_clipboard_img"))
        .css_classes(["m3-filled-btn", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        send_clip_img_btn.connect_clicked(move |_| {
            let _ = tx.send(AppCmd::SendClipboardImage);
        });
    }
    let clear_clip_btn = gtk::Button::builder()
        .label(i18n::tr("sync.clear_history"))
        .css_classes(["m3-ghost-pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        clear_clip_btn.connect_clicked(move |_| {
            let _ = tx.send(AppCmd::ClearClipboardHistory);
        });
    }
    clip_head.append(&send_clip_img_btn);
    clip_head.append(&clear_clip_btn);
    sync_page.append(&clip_head);

    let clipboard_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["m3-segmented-list"])
        .build();
    sync_page.append(&clipboard_list);

    let notif_head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    notif_head.set_margin_top(8);
    let notif_head_lbl = gtk::Label::builder()
        .label(i18n::tr("sync.notif_section"))
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["section-eyebrow"])
        .build();
    notif_head.append(&notif_head_lbl);
    let clear_notif_btn = gtk::Button::builder()
        .label(i18n::tr("sync.clear_notif"))
        .css_classes(["m3-ghost-pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        clear_notif_btn.connect_clicked(move |_| {
            let _ = tx.send(AppCmd::ClearNotifications);
        });
    }
    notif_head.append(&clear_notif_btn);
    sync_page.append(&notif_head);

    let notif_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["m3-segmented-list"])
        .build();
    sync_page.append(&notif_list);

    let sync_clamp = adw::Clamp::builder()
        .maximum_size(860)
        .child(&sync_page)
        .build();
    let sync_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&sync_clamp)
        .build();

    // -----------------------------------------------------------------------
    // Tab 5: Settings (Native AdwPreferencesPage + Language + M3 Appearance)
    // -----------------------------------------------------------------------
    let settings_page = adw::PreferencesPage::new();

    // Appearance group: Language, Dark/Light/System mode & M3 Source Color Palette.
    let appearance_group = adw::PreferencesGroup::builder()
        .title(i18n::tr("settings.appearance_group"))
        .build();
    let initial_theme_pref = theme::current_preference();
    let initial_locale = i18n::current_locale();

    let language_row = adw::ActionRow::builder()
        .title(i18n::tr("settings.language_title"))
        .subtitle(i18n::tr("settings.language_subtitle"))
        .build();
    let lang_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    lang_box.set_valign(gtk::Align::Center);
    let mut first_lang_btn: Option<gtk::ToggleButton> = None;
    for loc in i18n::Locale::ALL {
        let btn = gtk::ToggleButton::builder()
            .label(loc.native_name())
            .active(initial_locale == loc)
            .css_classes(["m3-toggle-chip"])
            .build();
        if let Some(ref first) = first_lang_btn {
            btn.set_group(Some(first));
        } else {
            first_lang_btn = Some(btn.clone());
        }
        btn.connect_toggled(move |b| {
            if b.is_active() {
                i18n::set_locale(loc);
            }
        });
        lang_box.append(&btn);
    }
    language_row.add_suffix(&lang_box);
    appearance_group.add(&language_row);

    let mode_row = adw::ActionRow::builder()
        .title(i18n::tr("settings.color_mode_title"))
        .subtitle(i18n::tr("settings.color_mode_subtitle"))
        .build();
    let mode_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    mode_box.set_valign(gtk::Align::Center);
    let mut first_mode_btn: Option<gtk::ToggleButton> = None;
    let mut mode_btns: Vec<(gtk::ToggleButton, theme::ThemeMode)> = Vec::new();
    for mode in [theme::ThemeMode::System, theme::ThemeMode::Light, theme::ThemeMode::Dark] {
        let btn = gtk::ToggleButton::builder()
            .label(mode.label())
            .active(initial_theme_pref.mode == mode)
            .css_classes(["m3-toggle-chip"])
            .build();
        if let Some(ref first) = first_mode_btn {
            btn.set_group(Some(first));
        } else {
            first_mode_btn = Some(btn.clone());
        }
        btn.connect_toggled(move |b| {
            if b.is_active() {
                theme::set_mode(mode);
            }
        });
        mode_box.append(&btn);
        mode_btns.push((btn, mode));
    }
    mode_row.add_suffix(&mode_box);
    appearance_group.add(&mode_row);

    let palette_card = gtk::Box::new(gtk::Orientation::Vertical, 12);
    palette_card.add_css_class("surface-card");
    palette_card.set_margin_top(4);
    let palette_title_lbl = gtk::Label::builder()
        .label(i18n::tr("settings.palette_title"))
        .xalign(0.0)
        .css_classes(["m3-title-md"])
        .build();
    palette_card.append(&palette_title_lbl);
    let palette_sub_lbl = gtk::Label::builder()
        .label(i18n::tr("settings.palette_subtitle"))
        .xalign(0.0)
        .wrap(true)
        .css_classes(["m3-body-sm", "m3-on-surface-variant"])
        .build();
    palette_card.append(&palette_sub_lbl);
    let palette_flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .column_spacing(8)
        .row_spacing(8)
        .max_children_per_line(4)
        .halign(gtk::Align::Start)
        .build();
    let mut first_pal_btn: Option<gtk::ToggleButton> = None;
    for pal in theme::ColorPalette::ALL {
        let (r, g, b, a) = theme::ColorSchemeTokens::resolve(pal, true).primary.as_cairo();
        let dot = gtk::DrawingArea::builder()
            .content_width(12)
            .content_height(12)
            .valign(gtk::Align::Center)
            .build();
        dot.set_draw_func(move |_, cr, w, h| {
            let rad = (w.min(h) as f64) / 2.0;
            cr.arc(w as f64 / 2.0, h as f64 / 2.0, rad, 0.0, std::f64::consts::TAU);
            cr.set_source_rgba(r, g, b, a);
            let _ = cr.fill();
        });
        let inner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        inner.set_valign(gtk::Align::Center);
        inner.append(&dot);
        inner.append(&gtk::Label::new(Some(pal.label())));

        let btn = gtk::ToggleButton::builder()
            .child(&inner)
            .active(initial_theme_pref.palette == pal)
            .css_classes(["m3-toggle-chip"])
            .build();
        if let Some(ref first) = first_pal_btn {
            btn.set_group(Some(first));
        } else {
            first_pal_btn = Some(btn.clone());
        }
        btn.connect_toggled(move |t| {
            if t.is_active() {
                theme::set_palette(pal);
            }
        });
        palette_flow.insert(&btn, -1);
    }
    palette_card.append(&palette_flow);
    appearance_group.add(&palette_card);
    settings_page.add(&appearance_group);

    let conn_group = adw::PreferencesGroup::builder()
        .title(i18n::tr("settings.conn_group"))
        .build();
    let syncing_auto_connect = Rc::new(std::cell::Cell::new(false));
    let sw_auto_connect = adw::SwitchRow::builder()
        .title(i18n::tr("settings.auto_connect_title"))
        .subtitle(i18n::tr("settings.auto_connect_subtitle"))
        .active(true)
        .build();
    {
        let tx = cmd_tx.clone();
        let syncing = Rc::clone(&syncing_auto_connect);
        sw_auto_connect.connect_active_notify(move |sw| {
            if syncing.get() {
                return;
            }
            let _ = tx.send(AppCmd::SetAutoConnect(sw.is_active()));
        });
    }
    conn_group.add(&sw_auto_connect);
    settings_page.add(&conn_group);

    let storage_group = adw::PreferencesGroup::builder()
        .title(i18n::tr("settings.storage_group"))
        .build();
    let dl_dir_row = adw::ActionRow::builder()
        .title(i18n::tr("settings.dl_dir_title"))
        .subtitle(i18n::tr("settings.dl_dir_loading"))
        .build();
    let choose_dir_btn = gtk::Button::builder()
        .label(i18n::tr("settings.choose_folder"))
        .valign(gtk::Align::Center)
        .css_classes(["m3-tonal-btn", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        choose_dir_btn.connect_clicked(move |btn| {
            let dialog = gtk::FileDialog::builder()
                .title(i18n::tr("settings.choose_dl_dir_dialog"))
                .build();
            let parent = btn.root().and_downcast::<gtk::Window>();
            let tx_cb = tx.clone();
            dialog.select_folder(parent.as_ref(), gio::Cancellable::NONE, move |res| {
                if let Ok(folder) = res
                    && let Some(p) = folder.path()
                {
                    let _ = tx_cb.send(AppCmd::SetDownloadDir(Some(
                        p.to_string_lossy().into_owned(),
                    )));
                }
            });
        });
    }
    dl_dir_row.add_suffix(&choose_dir_btn);
    storage_group.add(&dl_dir_row);
    settings_page.add(&storage_group);

    let cast_group = adw::PreferencesGroup::builder()
        .title(i18n::tr("settings.cast_group"))
        .build();
    let sw_audio = adw::SwitchRow::builder()
        .title(i18n::tr("settings.cast_audio"))
        .active(cast_settings::audio())
        .build();
    sw_audio.connect_active_notify(|sw| {
        cast_settings::set_audio(sw.is_active());
    });
    let sw_h265 = adw::SwitchRow::builder()
        .title(i18n::tr("settings.cast_h265"))
        .active(cast_settings::h265())
        .build();
    sw_h265.connect_active_notify(|sw| {
        cast_settings::set_h265(sw.is_active());
    });
    let sw_input = adw::SwitchRow::builder()
        .title(i18n::tr("settings.cast_input"))
        .active(true)
        .build();
    {
        let inp_flag = Rc::clone(&cast_input_enabled);
        sw_input.connect_active_notify(move |sw| {
            *inp_flag.borrow_mut() = sw.is_active();
        });
    }
    cast_group.add(&sw_audio);
    cast_group.add(&sw_h265);
    cast_group.add(&sw_input);
    settings_page.add(&cast_group);

    // Updates group (GitHub Releases Self-Updater)
    let update_group = adw::PreferencesGroup::builder()
        .title(i18n::tr("settings.update_group"))
        .build();
    let syncing_auto_updates = Rc::new(std::cell::Cell::new(false));
    let sw_auto_updates = adw::SwitchRow::builder()
        .title(i18n::tr("settings.auto_updates_title"))
        .subtitle(i18n::tr("settings.auto_updates_subtitle"))
        .active(true)
        .build();
    {
        let tx = cmd_tx.clone();
        let syncing = Rc::clone(&syncing_auto_updates);
        sw_auto_updates.connect_active_notify(move |sw| {
            if syncing.get() {
                return;
            }
            let _ = tx.send(AppCmd::SetAutoCheckUpdates(sw.is_active()));
        });
    }
    let update_status_row = adw::ActionRow::builder()
        .title(i18n::tr_fmt(
            "settings.current_version",
            &[("ver", env!("CARGO_PKG_VERSION"))],
        ))
        .subtitle(i18n::tr("settings.update_not_checked"))
        .css_classes(["numeric"])
        .build();
    let update_spinner = gtk::Spinner::builder()
        .visible(false)
        .valign(gtk::Align::Center)
        .build();
    let update_check_btn = gtk::Button::builder()
        .label(i18n::tr("settings.update_check_btn"))
        .valign(gtk::Align::Center)
        .css_classes(["m3-tonal-btn", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        let sp = update_spinner.clone();
        update_check_btn.connect_clicked(move |btn| {
            btn.set_sensitive(false);
            sp.set_visible(true);
            sp.start();
            let _ = tx.send(AppCmd::CheckUpdate);
        });
    }
    let update_apply_btn = gtk::Button::builder()
        .label(i18n::tr("settings.update_apply_btn"))
        .valign(gtk::Align::Center)
        .css_classes(["m3-filled-btn", "pill"])
        .visible(false)
        .build();
    {
        let tx = cmd_tx.clone();
        let sp = update_spinner.clone();
        update_apply_btn.connect_clicked(move |btn| {
            btn.set_sensitive(false);
            sp.set_visible(true);
            sp.start();
            let _ = tx.send(AppCmd::ApplyUpdate);
        });
    }
    update_status_row.add_suffix(&update_spinner);
    update_status_row.add_suffix(&update_apply_btn);
    update_status_row.add_suffix(&update_check_btn);
    let update_notes_label = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .visible(false)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(12)
        .margin_end(12)
        .css_classes(["m3-body-sm", "m3-on-surface-variant"])
        .build();
    update_group.add(&sw_auto_updates);
    update_group.add(&update_status_row);
    update_group.add(&update_notes_label);
    settings_page.add(&update_group);

    // About group inside Settings.
    let about_group = adw::PreferencesGroup::new();
    let about_card = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    about_card.add_css_class("surface-card");
    let about_logo = build_brand_logo(48);
    about_card.append(&about_logo);
    let about_info = gtk::Box::new(gtk::Orientation::Vertical, 4);
    about_info.set_hexpand(true);
    about_info.set_valign(gtk::Align::Center);
    about_info.append(
        &gtk::Label::builder()
            .label("Oplus Ultra")
            .xalign(0.0)
            .css_classes(["m3-title-lg"])
            .build(),
    );
    let about_desc_lbl = gtk::Label::builder()
        .label(i18n::tr("settings.about_desc"))
        .xalign(0.0)
        .wrap(true)
        .css_classes(["m3-body-md", "m3-on-surface-variant"])
        .build();
    about_info.append(&about_desc_lbl);
    let about_meta_lbl = gtk::Label::builder()
        .label(i18n::tr_fmt(
            "settings.about_meta",
            &[("ver", env!("CARGO_PKG_VERSION"))],
        ))
        .xalign(0.0)
        .css_classes(["m3-body-sm", "m3-on-surface-variant", "m3-numeric"])
        .build();
    about_info.append(&about_meta_lbl);
    about_card.append(&about_info);
    about_group.add(&about_card);
    settings_page.add(&about_group);

    let settings_scroll = settings_page;

    // -----------------------------------------------------------------------
    // Tab 3b: Truyền tệp (Dedicated 2-Way PC <-> Phone File Transfer Hub)
    // -----------------------------------------------------------------------
    let transfer_page = gtk::Box::new(gtk::Orientation::Vertical, 16);
    transfer_page.set_valign(gtk::Align::Start);
    transfer_page.set_margin_top(20);
    transfer_page.set_margin_bottom(24);
    transfer_page.set_margin_start(24);
    transfer_page.set_margin_end(24);

    let send_drop_zone = gtk::Box::new(gtk::Orientation::Vertical, 12);
    send_drop_zone.add_css_class("dropzone");
    send_drop_zone.set_halign(gtk::Align::Fill);
    let drop_icon = gtk::Image::from_icon_name("document-send-symbolic");
    drop_icon.set_pixel_size(40);
    drop_icon.add_css_class("dropzone-icon");
    send_drop_zone.append(&drop_icon);
    let transfer_drop_title = gtk::Label::builder()
        .label(i18n::tr("transfers.drop_title"))
        .css_classes(["m3-title-lg"])
        .build();
    send_drop_zone.append(&transfer_drop_title);
    let transfer_drop_subtitle = gtk::Label::builder()
        .label(i18n::tr("transfers.drop_subtitle"))
        .css_classes(["m3-body-sm", "m3-on-surface-variant"])
        .build();
    send_drop_zone.append(&transfer_drop_subtitle);

    let send_btns_row = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .column_spacing(8)
        .row_spacing(8)
        .max_children_per_line(3)
        .halign(gtk::Align::Center)
        .margin_top(8)
        .build();
    let hub_send_file_btn = gtk::Button::builder()
        .label(i18n::tr("transfers.pick_files"))
        .css_classes(["m3-filled-btn", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        hub_send_file_btn.connect_clicked(move |btn| {
            let dialog = gtk::FileDialog::builder()
                .title(i18n::tr("devices.pick_files_dialog"))
                .build();
            let parent = btn.root().and_downcast::<gtk::Window>();
            let tx_cb = tx.clone();
            dialog.open_multiple(parent.as_ref(), gio::Cancellable::NONE, move |res| {
                if let Ok(files) = res {
                    let mut paths = Vec::new();
                    for i in 0..files.n_items() {
                        if let Some(f) = files.item(i).and_downcast::<gio::File>()
                            && let Some(p) = f.path()
                        {
                            paths.push(p);
                        }
                    }
                    if !paths.is_empty() {
                        let _ = tx_cb.send(AppCmd::Browser(BrowserCommand::UploadPaths { paths }));
                    }
                }
            });
        });
    }
    let hub_send_dir_btn = gtk::Button::builder()
        .label(i18n::tr("transfers.pick_folder"))
        .css_classes(["m3-tonal-btn", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        hub_send_dir_btn.connect_clicked(move |btn| {
            let dialog = gtk::FileDialog::builder()
                .title(i18n::tr("transfers.pick_folder_dialog"))
                .build();
            let parent = btn.root().and_downcast::<gtk::Window>();
            let tx_cb = tx.clone();
            dialog.select_folder(parent.as_ref(), gio::Cancellable::NONE, move |res| {
                if let Ok(folder) = res
                    && let Some(p) = folder.path()
                {
                    let _ = tx_cb.send(AppCmd::Browser(BrowserCommand::UploadPaths {
                        paths: vec![p],
                    }));
                }
            });
        });
    }
    let hub_send_clip_btn = gtk::Button::builder()
        .label(i18n::tr("transfers.send_clipboard_img"))
        .css_classes(["m3-tonal-btn", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        hub_send_clip_btn.connect_clicked(move |_| {
            let _ = tx.send(AppCmd::SendClipboardImage);
        });
    }
    send_btns_row.insert(&hub_send_file_btn, -1);
    send_btns_row.insert(&hub_send_dir_btn, -1);
    send_btns_row.insert(&hub_send_clip_btn, -1);
    send_drop_zone.append(&send_btns_row);

    attach_multi_format_drop(&send_drop_zone, cmd_tx.clone(), true);
    transfer_page.append(&send_drop_zone);

    let hub_tr_head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let hub_tr_head_lbl = gtk::Label::builder()
        .label(i18n::tr("transfers.history_section"))
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["section-eyebrow"])
        .build();
    hub_tr_head.append(&hub_tr_head_lbl);
    let hub_open_dir_btn = gtk::Button::builder()
        .label(i18n::tr("transfers.open_dir"))
        .css_classes(["m3-ghost-pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        hub_open_dir_btn.connect_clicked(move |_| {
            let _ = tx.send(AppCmd::Browser(BrowserCommand::OpenDownloadDir));
        });
    }
    hub_tr_head.append(&hub_open_dir_btn);
    transfer_page.append(&hub_tr_head);

    let hub_transfer_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["m3-segmented-list"])
        .build();
    transfer_page.append(&hub_transfer_list);

    let transfer_clamp = adw::Clamp::builder()
        .maximum_size(860)
        .child(&transfer_page)
        .build();
    let transfer_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&transfer_clamp)
        .build();

    // Left Sidebar Navigation (created before wrapping pages so guard buttons can jump to Devices).
    let sidebar_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
    sidebar_box.add_css_class("sidebar-pane");
    sidebar_box.set_width_request(216);

    let brand_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    brand_box.set_margin_top(16);
    brand_box.set_margin_start(14);
    brand_box.set_margin_end(14);
    brand_box.set_margin_bottom(8);
    brand_box.set_valign(gtk::Align::Center);
    brand_box.append(&build_brand_logo(34));

    let brand_text = gtk::Box::new(gtk::Orientation::Vertical, 4);
    brand_text.set_hexpand(true);
    brand_text.append(
        &gtk::Label::builder()
            .label("Oplus Ultra")
            .xalign(0.0)
            .css_classes(["m3-title-md"])
            .build(),
    );
    let sidebar_status_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    sidebar_status_row.set_valign(gtk::Align::Center);
    let sidebar_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    sidebar_dot.set_valign(gtk::Align::Center);
    sidebar_dot.add_css_class("status-dot");
    sidebar_dot.add_css_class("status-dot-offline");
    let sidebar_status = gtk::Label::builder()
        .label(i18n::tr("devices.status_disconnected"))
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["m3-body-sm", "m3-on-surface-variant", "m3-numeric"])
        .build();
    sidebar_status_row.append(&sidebar_dot);
    sidebar_status_row.append(&sidebar_status);
    brand_text.append(&sidebar_status_row);
    brand_box.append(&brand_text);
    sidebar_box.append(&brand_box);

    let nav_section_lbl = gtk::Label::builder()
        .label(i18n::tr("nav.section"))
        .xalign(0.0)
        .css_classes(["sidebar-section-label"])
        .build();
    sidebar_box.append(&nav_section_lbl);

    let nav_items: [(&str, &str, &str); 5] = [
        ("devices", "phone-symbolic", "nav.devices"),
        ("cast", "video-display-symbolic", "nav.cast"),
        ("transfers", "network-transmit-receive-symbolic", "nav.transfers"),
        ("files", "folder-pictures-symbolic", "nav.files"),
        ("sync", "edit-paste-symbolic", "nav.sync"),
    ];
    let sidebar_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["navigation-sidebar"])
        .vexpand(true)
        .build();
    let mut nav_labels: Vec<(gtk::Label, &'static str)> = Vec::new();
    for (id, icon_name, label_key) in nav_items {
        let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        let icon = gtk::Image::from_icon_name(icon_name);
        icon.set_pixel_size(18);
        let lbl = gtk::Label::builder().label(i18n::tr(label_key)).xalign(0.0).build();
        row_box.append(&icon);
        row_box.append(&lbl);
        let row = gtk::ListBoxRow::builder()
            .name(id)
            .child(&row_box)
            .build();
        sidebar_list.append(&row);
        nav_labels.push((lbl, label_key));
    }
    if let Some(first_row) = sidebar_list.row_at_index(0) {
        sidebar_list.select_row(Some(&first_row));
    }

    // Bottom-pinned Settings button in sidebar footer.
    let settings_btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    let settings_ic = gtk::Image::from_icon_name("preferences-system-symbolic");
    settings_ic.set_pixel_size(18);
    let settings_lbl = gtk::Label::builder().label(i18n::tr("nav.settings")).xalign(0.0).build();
    settings_btn_box.append(&settings_ic);
    settings_btn_box.append(&settings_lbl);
    let sidebar_settings_btn = gtk::Button::builder()
        .child(&settings_btn_box)
        .css_classes(["flat", "sidebar-footer-btn"])
        .build();

    // Wrap device-dependent tabs in a connection guard stack.
    let (cast_guard, cast_guard_page, cast_guard_btn) = wrap_requires_connection(
        &cast_scroll,
        &sidebar_list,
        i18n::tr("guard.cast_title"),
        i18n::tr("guard.cast_desc"),
    );
    let (transfers_guard, transfers_guard_page, transfers_guard_btn) = wrap_requires_connection(
        &transfer_scroll,
        &sidebar_list,
        i18n::tr("guard.transfers_title"),
        i18n::tr("guard.transfers_desc"),
    );
    let (files_guard, files_guard_page, files_guard_btn) = wrap_requires_connection(
        &file_browser.root,
        &sidebar_list,
        i18n::tr("guard.files_title"),
        i18n::tr("guard.files_desc"),
    );
    let (sync_guard, sync_guard_page, sync_guard_btn) = wrap_requires_connection(
        &sync_scroll,
        &sidebar_list,
        i18n::tr("guard.sync_title"),
        i18n::tr("guard.sync_desc"),
    );
    let guarded_stacks = vec![
        cast_guard.clone(),
        transfers_guard.clone(),
        files_guard.clone(),
        sync_guard.clone(),
    ];
    let guard_widgets: Vec<(adw::StatusPage, gtk::Button, &'static str, &'static str)> = vec![
        (cast_guard_page, cast_guard_btn, "guard.cast_title", "guard.cast_desc"),
        (transfers_guard_page, transfers_guard_btn, "guard.transfers_title", "guard.transfers_desc"),
        (files_guard_page, files_guard_btn, "guard.files_title", "guard.files_desc"),
        (sync_guard_page, sync_guard_btn, "guard.sync_title", "guard.sync_desc"),
    ];

    // Add all 6 pages to content stack.
    stack.add_named(&devices_scroll, Some("devices"));
    stack.add_named(&cast_guard, Some("cast"));
    stack.add_named(&transfers_guard, Some("transfers"));
    stack.add_named(&files_guard, Some("files"));
    stack.add_named(&sync_guard, Some("sync"));
    stack.add_named(&settings_scroll, Some("settings"));
    stack.set_visible_child_name("devices");

    // Spring-driven sliding M3 pill indicator layered behind sidebar items.
    let sliding_pill = motion::SlidingNavPill::new();
    let current_tab_idx = Rc::new(std::cell::Cell::new(0usize));
    let devices_stagger_items: Rc<Vec<gtk::Widget>> = Rc::new(vec![
        hero_card.clone().upcast(),
        telemetry_revealer.clone().upcast(),
        dev_head_row.clone().upcast(),
        devices_list.clone().upcast(),
        quick_drop_revealer.clone().upcast(),
    ]);
    let cast_stagger_items: Rc<Vec<gtk::Widget>> = Rc::new(vec![
        cast_card.clone().upcast(),
        shortcuts_head.clone().upcast(),
        shortcuts_list.clone().upcast(),
        drop_box.clone().upcast(),
    ]);
    let transfer_stagger_items: Rc<Vec<gtk::Widget>> = Rc::new(vec![
        send_drop_zone.clone().upcast(),
        hub_tr_head.clone().upcast(),
        hub_transfer_list.clone().upcast(),
    ]);
    let sync_stagger_items: Rc<Vec<gtk::Widget>> = Rc::new(vec![
        clip_head.clone().upcast(),
        clipboard_list.clone().upcast(),
        notif_head.clone().upcast(),
        notif_list.clone().upcast(),
    ]);

    {
        let st = stack.clone();
        let ht = header_title.clone();
        let fb = Rc::clone(&file_browser);
        let tx = fb_tx.clone();
        let sbtn = sidebar_settings_btn.clone();
        let pill = Rc::clone(&sliding_pill);
        let tab_idx = Rc::clone(&current_tab_idx);
        let dev_stagger = Rc::clone(&devices_stagger_items);
        let cast_stagger = Rc::clone(&cast_stagger_items);
        let tr_stagger = Rc::clone(&transfer_stagger_items);
        let syn_stagger = Rc::clone(&sync_stagger_items);
        sidebar_list.connect_row_selected(move |_, row_opt| {
            if let Some(row) = row_opt {
                sbtn.remove_css_class("sidebar-active");
                let id = row.widget_name();
                let new_idx = match id.as_str() {
                    "devices" => 0,
                    "cast" => 1,
                    "transfers" => 2,
                    "files" => 3,
                    "sync" => 4,
                    _ => 0,
                };
                let prev_idx = tab_idx.replace(new_idx);
                let dir = if new_idx >= prev_idx {
                    motion::SlideDirection::Forward
                } else {
                    motion::SlideDirection::Backward
                };
                pill.move_to(row, true);
                st.set_visible_child_name(id.as_str());
                if let Some(child) = st.visible_child() {
                    motion::animate_page_enter(&child, dir);
                }
                match id.as_str() {
                    "devices" => motion::trigger_stagger_entrance(&dev_stagger),
                    "cast" => motion::trigger_stagger_entrance(&cast_stagger),
                    "transfers" => motion::trigger_stagger_entrance(&tr_stagger),
                    "sync" => motion::trigger_stagger_entrance(&syn_stagger),
                    _ => {}
                }
                let title = match id.as_str() {
                    "devices" => i18n::tr("nav.devices"),
                    "cast" => i18n::tr("nav.cast"),
                    "transfers" => i18n::tr("nav.transfers"),
                    "files" => i18n::tr("nav.files"),
                    "sync" => i18n::tr("nav.sync_title"),
                    _ => "Oplus Ultra",
                };
                ht.set_label(title);
                if id.as_str() == "files" {
                    fb.ensure_initial_load(&tx);
                }
            }
        });
    }
    {
        let st = stack.clone();
        let ht = header_title.clone();
        let sl = sidebar_list.clone();
        let pill = Rc::clone(&sliding_pill);
        let tab_idx = Rc::clone(&current_tab_idx);
        sidebar_settings_btn.connect_clicked(move |btn| {
            sl.unselect_all();
            btn.add_css_class("sidebar-active");
            let prev_idx = tab_idx.replace(5);
            let dir = if 5 >= prev_idx {
                motion::SlideDirection::Forward
            } else {
                motion::SlideDirection::Backward
            };
            pill.move_to(btn, true);
            st.set_visible_child_name("settings");
            if let Some(child) = st.visible_child() {
                motion::animate_page_enter(&child, dir);
            }
            ht.set_label(i18n::tr("nav.settings"));
        });
    }

    let nav_inner = gtk::Box::new(gtk::Orientation::Vertical, 8);
    nav_inner.set_vexpand(true);
    nav_inner.append(&sidebar_list);

    sidebar_settings_btn.set_margin_top(8);
    nav_inner.append(&sidebar_settings_btn);

    let nav_overlay = gtk::Overlay::new();
    nav_overlay.set_vexpand(true);
    nav_overlay.set_child(Some(&sliding_pill.canvas));
    nav_overlay.add_overlay(&nav_inner);
    nav_overlay.set_measure_overlay(&nav_inner, true);
    sliding_pill.bind_overlay(&nav_overlay);

    if let Some(first_row) = sidebar_list.row_at_index(0) {
        sliding_pill.move_to(&first_row, false);
    }

    sidebar_box.append(&nav_overlay);

    let version_mark = gtk::Label::builder()
        .label(format!("v{}", env!("CARGO_PKG_VERSION")))
        .xalign(0.0)
        .margin_start(24)
        .margin_end(16)
        .margin_bottom(12)
        .css_classes(["m3-body-sm", "m3-on-surface-variant", "m3-numeric"])
        .build();
    sidebar_box.append(&version_mark);

    let main_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    main_box.set_hexpand(true);
    main_box.append(&pair_revealer);
    main_box.append(&update_banner_revealer);
    main_box.append(&stack);

    let right_toolbar_view = adw::ToolbarView::new();
    right_toolbar_view.add_top_bar(&header);
    right_toolbar_view.set_content(Some(&main_box));
    right_toolbar_view.set_hexpand(true);

    // Responsive AdwOverlaySplitView: docks sidebar when wide, collapses to slide-over drawer when narrow.
    let split_view = adw::OverlaySplitView::builder()
        .sidebar(&sidebar_box)
        .content(&right_toolbar_view)
        .min_sidebar_width(216.0)
        .max_sidebar_width(248.0)
        .show_sidebar(true)
        .collapsed(false)
        .build();

    split_view
        .bind_property("show-sidebar", &sidebar_toggle_btn, "active")
        .bidirectional()
        .sync_create()
        .build();
    split_view
        .bind_property("collapsed", &sidebar_toggle_btn, "visible")
        .sync_create()
        .build();

    let toast_overlay = adw::ToastOverlay::new();
    toast_overlay.set_child(Some(&split_view));

    // Window-wide multi-format Drag & Drop target + reactive dropzone highlight across all tabs.
    attach_window_drag_drop(
        &toast_overlay,
        cmd_tx.clone(),
        vec![
            quick_drop_strip.clone().upcast(),
            send_drop_zone.clone().upcast(),
            drop_box.clone().upcast(),
        ],
    );

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Oplus Ultra")
        .default_width(1060)
        .default_height(740)
        .width_request(480)
        .height_request(520)
        .content(&toast_overlay)
        .build();

    // Auto-collapse sidebar below 760sp so tiled/half-screen Hyprland windows stay rock-solid.
    let bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        760.0,
        adw::LengthUnit::Sp,
    ));
    bp.add_setter(&split_view, "collapsed", Some(&true.to_value()));
    window.add_breakpoint(bp);

    // Helper closure to start Cast viewport window.
    let open_cast = {
        let win = window.clone();
        let dev_ref = Rc::clone(&active_device_shared);
        let slot = Rc::clone(&cast_window_slot);
        let inp_en = Rc::clone(&cast_input_enabled);
        let stop_btn_ref = cast_stop_btn.clone();
        let tx = cmd_tx.clone();
        Rc::new(move || {
            let Some(d) = dev_ref.borrow().clone() else {
                return;
            };
            if slot.borrow().is_some() {
                return;
            }
            let slot_close = Rc::clone(&slot);
            let stop_btn_close = stop_btn_ref.clone();
            let tx_up = tx.clone();
            let cw = CastViewportWindow::open(
                &win,
                d.device_id.clone(),
                if d.device_name.is_empty() {
                    d.device_model.clone()
                } else {
                    d.device_name.clone()
                },
                *inp_en.borrow(),
                move |paths| {
                    let _ = tx_up.send(AppCmd::Browser(BrowserCommand::UploadPaths { paths }));
                },
                move || {
                    *slot_close.borrow_mut() = None;
                    stop_btn_close.set_sensitive(false);
                },
            );
            *slot.borrow_mut() = Some(cw);
            stop_btn_ref.set_sensitive(true);
        })
    };
    {
        let oc = Rc::clone(&open_cast);
        hero_cast_btn.connect_clicked(move |_| oc());
    }
    {
        let oc = Rc::clone(&open_cast);
        cast_start_btn.connect_clicked(move |_| oc());
    }
    {
        let slot = Rc::clone(&cast_window_slot);
        let stop_btn_ref = cast_stop_btn.clone();
        cast_stop_btn.connect_clicked(move |_| {
            if let Some(cw) = slot.borrow_mut().take() {
                cw.close();
            }
            stop_btn_ref.set_sensitive(false);
        });
    }

    // Track signatures to prevent unnecessary GTK list rebuilds.
    let last_dev_sig = Rc::new(RefCell::new(String::new()));
    let last_clip_sig = Rc::new(RefCell::new(String::new()));
    let last_notif_sig = Rc::new(RefCell::new(String::new()));
    let last_hub_tr_sig = Rc::new(RefCell::new(String::new()));
    let connecting_device_ids: Rc<RefCell<std::collections::HashSet<String>>> =
        Rc::new(RefCell::new(std::collections::HashSet::new()));

    // Live hot-reload all static & dynamic UI text when the user switches language.
    {
        let stack = stack.clone();
        let header_title = header_title.clone();
        let refresh_btn = refresh_btn.clone();
        let sidebar_toggle_btn = sidebar_toggle_btn.clone();
        let pair_reject_btn = pair_reject_btn.clone();
        let pair_accept_btn = pair_accept_btn.clone();
        let update_banner_btn = update_banner_btn.clone();
        let update_banner_dismiss = update_banner_dismiss.clone();
        let hero_cast_lbl = hero_cast_lbl.clone();
        let disconnect_btn = disconnect_btn.clone();
        let metric_conn_title = metric_conn_title.clone();
        let metric_battery_title = metric_battery_title.clone();
        let metric_activity_title = metric_activity_title.clone();
        let dev_head_lbl = dev_head_lbl.clone();
        let scan_btn_lbl = scan_btn_lbl.clone();
        let qd_text = qd_text.clone();
        let qd_pick_btn = qd_pick_btn.clone();
        let cast_card_title = cast_card_title.clone();
        let cast_desc = cast_desc.clone();
        let cast_start_btn = cast_start_btn.clone();
        let cast_stop_btn = cast_stop_btn.clone();
        let shortcuts_head = shortcuts_head.clone();
        let cast_drop_title = cast_drop_title.clone();
        let cast_drop_subtitle = cast_drop_subtitle.clone();
        let clip_head_lbl = clip_head_lbl.clone();
        let send_clip_img_btn = send_clip_img_btn.clone();
        let clear_clip_btn = clear_clip_btn.clone();
        let notif_head_lbl = notif_head_lbl.clone();
        let clear_notif_btn = clear_notif_btn.clone();
        let appearance_group = appearance_group.clone();
        let language_row = language_row.clone();
        let mode_row = mode_row.clone();
        let palette_title_lbl = palette_title_lbl.clone();
        let palette_sub_lbl = palette_sub_lbl.clone();
        let conn_group = conn_group.clone();
        let sw_auto_connect = sw_auto_connect.clone();
        let storage_group = storage_group.clone();
        let dl_dir_row = dl_dir_row.clone();
        let choose_dir_btn = choose_dir_btn.clone();
        let cast_group = cast_group.clone();
        let sw_audio = sw_audio.clone();
        let sw_h265 = sw_h265.clone();
        let sw_input = sw_input.clone();
        let update_group = update_group.clone();
        let sw_auto_updates = sw_auto_updates.clone();
        let update_status_row = update_status_row.clone();
        let update_check_btn = update_check_btn.clone();
        let update_apply_btn = update_apply_btn.clone();
        let about_desc_lbl = about_desc_lbl.clone();
        let about_meta_lbl = about_meta_lbl.clone();
        let transfer_drop_title = transfer_drop_title.clone();
        let transfer_drop_subtitle = transfer_drop_subtitle.clone();
        let hub_send_file_btn = hub_send_file_btn.clone();
        let hub_send_dir_btn = hub_send_dir_btn.clone();
        let hub_send_clip_btn = hub_send_clip_btn.clone();
        let hub_tr_head_lbl = hub_tr_head_lbl.clone();
        let hub_open_dir_btn = hub_open_dir_btn.clone();
        let nav_section_lbl = nav_section_lbl.clone();
        let settings_lbl = settings_lbl.clone();
        let fb = Rc::clone(&file_browser);
        let fb_tx = fb_tx.clone();
        let last_dev_sig = Rc::clone(&last_dev_sig);
        let last_clip_sig = Rc::clone(&last_clip_sig);
        let last_notif_sig = Rc::clone(&last_notif_sig);
        let last_hub_tr_sig = Rc::clone(&last_hub_tr_sig);
        let cmd_tx = cmd_tx.clone();

        i18n::connect_locale_changed(move |loc| {
            let cur = stack.visible_child_name();
            let title = match cur.as_deref() {
                Some("devices") => loc.text("nav.devices"),
                Some("cast") => loc.text("nav.cast"),
                Some("transfers") => loc.text("nav.transfers"),
                Some("files") => loc.text("nav.files"),
                Some("sync") => loc.text("nav.sync_title"),
                Some("settings") => loc.text("nav.settings"),
                _ => "Oplus Ultra",
            };
            header_title.set_label(title);
            refresh_btn.set_tooltip_text(Some(loc.text("header.refresh_tooltip")));
            sidebar_toggle_btn.set_tooltip_text(Some(loc.text("header.sidebar_toggle_tooltip")));
            pair_reject_btn.set_label(loc.text("banner.reject"));
            pair_accept_btn.set_label(loc.text("banner.accept"));
            update_banner_btn.set_label(loc.text("banner.update_btn"));
            update_banner_dismiss.set_tooltip_text(Some(loc.text("banner.update_dismiss_tooltip")));

            hero_cast_lbl.set_label(loc.text("devices.cast_btn"));
            disconnect_btn.set_label(loc.text("devices.disconnect_btn"));
            metric_conn_title.set_label(loc.text("devices.metric_connection"));
            metric_battery_title.set_label(loc.text("devices.metric_battery"));
            metric_activity_title.set_label(loc.text("devices.metric_activity"));
            dev_head_lbl.set_label(loc.text("devices.available_section"));
            scan_btn_lbl.set_label(loc.text("devices.rescan"));
            qd_text.set_label(loc.text("devices.quick_drop_hint"));
            qd_pick_btn.set_label(loc.text("devices.pick_files"));

            cast_card_title.set_label(loc.text("cast.card_title"));
            cast_desc.set_label(loc.text("cast.card_desc"));
            cast_start_btn.set_label(loc.text("cast.start_btn"));
            cast_stop_btn.set_label(loc.text("cast.stop_btn"));
            shortcuts_head.set_label(loc.text("cast.shortcuts_section"));
            for (row, key_id) in &shortcut_rows {
                row.set_title(loc.text(key_id));
            }
            cast_drop_title.set_label(loc.text("cast.drop_title"));
            cast_drop_subtitle.set_label(loc.text("cast.drop_subtitle"));

            clip_head_lbl.set_label(loc.text("sync.clipboard_section"));
            send_clip_img_btn.set_label(loc.text("sync.send_clipboard_img"));
            clear_clip_btn.set_label(loc.text("sync.clear_history"));
            notif_head_lbl.set_label(loc.text("sync.notif_section"));
            clear_notif_btn.set_label(loc.text("sync.clear_notif"));

            appearance_group.set_title(loc.text("settings.appearance_group"));
            language_row.set_title(loc.text("settings.language_title"));
            language_row.set_subtitle(loc.text("settings.language_subtitle"));
            mode_row.set_title(loc.text("settings.color_mode_title"));
            mode_row.set_subtitle(loc.text("settings.color_mode_subtitle"));
            for (btn, mode) in &mode_btns {
                btn.set_label(mode.label());
            }
            palette_title_lbl.set_label(loc.text("settings.palette_title"));
            palette_sub_lbl.set_label(loc.text("settings.palette_subtitle"));
            conn_group.set_title(loc.text("settings.conn_group"));
            sw_auto_connect.set_title(loc.text("settings.auto_connect_title"));
            sw_auto_connect.set_subtitle(loc.text("settings.auto_connect_subtitle"));
            storage_group.set_title(loc.text("settings.storage_group"));
            dl_dir_row.set_title(loc.text("settings.dl_dir_title"));
            choose_dir_btn.set_label(loc.text("settings.choose_folder"));
            cast_group.set_title(loc.text("settings.cast_group"));
            sw_audio.set_title(loc.text("settings.cast_audio"));
            sw_h265.set_title(loc.text("settings.cast_h265"));
            sw_input.set_title(loc.text("settings.cast_input"));
            update_group.set_title(loc.text("settings.update_group"));
            sw_auto_updates.set_title(loc.text("settings.auto_updates_title"));
            sw_auto_updates.set_subtitle(loc.text("settings.auto_updates_subtitle"));
            update_status_row.set_title(&loc.fmt(
                "settings.current_version",
                &[("ver", env!("CARGO_PKG_VERSION"))],
            ));
            update_check_btn.set_label(loc.text("settings.update_check_btn"));
            update_apply_btn.set_label(loc.text("settings.update_apply_btn"));
            about_desc_lbl.set_label(loc.text("settings.about_desc"));
            about_meta_lbl.set_label(&loc.fmt(
                "settings.about_meta",
                &[("ver", env!("CARGO_PKG_VERSION"))],
            ));

            transfer_drop_title.set_label(loc.text("transfers.drop_title"));
            transfer_drop_subtitle.set_label(loc.text("transfers.drop_subtitle"));
            hub_send_file_btn.set_label(loc.text("transfers.pick_files"));
            hub_send_dir_btn.set_label(loc.text("transfers.pick_folder"));
            hub_send_clip_btn.set_label(loc.text("transfers.send_clipboard_img"));
            hub_tr_head_lbl.set_label(loc.text("transfers.history_section"));
            hub_open_dir_btn.set_label(loc.text("transfers.open_dir"));

            nav_section_lbl.set_label(loc.text("nav.section"));
            for (lbl, key_id) in &nav_labels {
                lbl.set_label(loc.text(key_id));
            }
            settings_lbl.set_label(loc.text("nav.settings"));
            for (page, btn, title_key, desc_key) in &guard_widgets {
                page.set_title(loc.text(title_key));
                page.set_description(Some(loc.text(desc_key)));
                btn.set_label(loc.text("guard.go_devices"));
            }

            fb.refresh_locale(&fb_tx);

            // Force re-render of dynamic lists & status on next snapshot.
            last_dev_sig.borrow_mut().clear();
            last_clip_sig.borrow_mut().clear();
            last_notif_sig.borrow_mut().clear();
            last_hub_tr_sig.borrow_mut().clear();
            let _ = cmd_tx.send(AppCmd::Refresh);
            let _ = cmd_tx.send(AppCmd::FetchUpdateStatus);
        });
    }

    // Poll backend events on GTK main thread (every 60ms, non-blocking).
    let cmd_tx_poll = cmd_tx.clone();
    let fb_tx_poll = fb_tx.clone();
    glib::timeout_add_local(Duration::from_millis(60), move || {
        while let Ok(evt) = evt_rx.try_recv() {
            match evt {
                AppEvt::Snapshot {
                    status,
                    devices,
                    discovered,
                    transfers,
                    clipboard,
                    notifications,
                } => {
                    spinner.set_visible(false);
                    spinner.stop();

                    if let Ok(ref st) = status {
                        if sw_auto_connect.is_active() != st.auto_connect {
                            syncing_auto_connect.set(true);
                            sw_auto_connect.set_active(st.auto_connect);
                            syncing_auto_connect.set(false);
                        }
                        if sw_auto_updates.is_active() != st.auto_check_updates {
                            syncing_auto_updates.set(true);
                            sw_auto_updates.set_active(st.auto_check_updates);
                            syncing_auto_updates.set(false);
                        }
                    }

                    // Active connected device.
                    let connected = devices.iter().find(|d| d.is_connected).cloned();
                    let guard_child = if connected.is_some() {
                        "content"
                    } else {
                        "disconnected"
                    };
                    for g in &guarded_stacks {
                        if g.visible_child_name().as_deref() != Some(guard_child) {
                            g.set_visible_child_name(guard_child);
                        }
                    }
                    *active_device_shared.borrow_mut() = connected.clone();
                    file_browser.set_active_device(connected.as_ref().map(|d| d.device_id.clone()));
                    if connected.is_some()
                        && stack.visible_child_name().as_deref() == Some("files")
                    {
                        file_browser.ensure_initial_load(&fb_tx_poll);
                    }

                    if let Some(dev) = &connected {
                        let name = if dev.device_name.is_empty() {
                            &dev.device_model
                        } else {
                            &dev.device_name
                        };
                        hero_title.set_label(name);
                        let mut parts: Vec<String> = Vec::new();
                        let model_str = [dev.brand.trim(), dev.device_model.trim()]
                            .into_iter()
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ");
                        if !model_str.is_empty() {
                            parts.push(model_str);
                        }
                        if !dev.os_version.trim().is_empty() {
                            parts.push(dev.os_version.trim().to_string());
                        }
                        parts.push(dev.ip_address.as_deref().unwrap_or("USB").to_string());
                        hero_subtitle.set_label(&parts.join(" · "));
                        let is_usb = dev.connect_type.eq_ignore_ascii_case("usb");
                        let conn_label = if is_usb { "USB" } else { "Wi-Fi LAN" };
                        metric_conn_val.set_label(conn_label);
                        metric_conn_icon.set_icon_name(Some(if is_usb {
                            "drive-removable-media-symbolic"
                        } else {
                            "network-wireless-symbolic"
                        }));
                        let chg = if dev.is_charging {
                            i18n::tr("devices.charging_prefix")
                        } else {
                            ""
                        };
                        metric_battery_val.set_label(&format!("{chg}{}%", dev.battery));
                        metric_battery_icon.set_icon_name(Some(if dev.is_charging {
                            "battery-full-charging-symbolic"
                        } else {
                            "battery-full-symbolic"
                        }));
                        let active_tr = transfers
                            .as_ref()
                            .map(|t| {
                                t.transfers
                                    .iter()
                                    .filter(|r| {
                                        matches!(r.state.as_str(), "waiting" | "sending" | "receiving")
                                    })
                                    .count()
                            })
                            .unwrap_or(0);
                        metric_activity_val.set_label(&i18n::tr_fmt(
                            "devices.metric_activity_val",
                            &[
                                ("transfers", &active_tr.to_string()),
                                ("clipboard", &clipboard.len().to_string()),
                            ],
                        ));
                        connecting_device_ids.borrow_mut().remove(&dev.device_id);
                        telemetry_revealer.set_reveal_child(true);
                        quick_drop_revealer.set_reveal_child(true);
                        hero_cast_btn.set_visible(true);
                        hero_avatar.add_css_class("device-avatar-online");
                        status_pill_label.set_label(i18n::tr("devices.status_online"));
                        status_pill.remove_css_class("status-offline");
                        status_pill.add_css_class("status-ready");
                        status_dot.remove_css_class("status-dot-offline");
                        status_dot.add_css_class("status-dot-online");
                        sidebar_status.set_label(&format!("{name} · {}%", dev.battery));
                        sidebar_status.remove_css_class("m3-on-surface-variant");
                        sidebar_status.add_css_class("sidebar-connected");
                        sidebar_dot.remove_css_class("status-dot-offline");
                        sidebar_dot.add_css_class("status-dot-online");
                        disconnect_btn.set_visible(true);
                        cast_start_btn.set_sensitive(true);
                    } else {
                        hero_title.set_label(i18n::tr("devices.ready_to_connect"));
                        match &status {
                            Ok(st) => {
                                hero_subtitle.set_label(&i18n::tr_fmt(
                                    "devices.daemon_active",
                                    &[("ver", &st.daemon_version)],
                                ));
                            }
                            Err(e) => {
                                hero_subtitle.set_label(&i18n::tr_fmt(
                                    "devices.daemon_connecting",
                                    &[("err", e)],
                                ));
                            }
                        }
                        telemetry_revealer.set_reveal_child(false);
                        quick_drop_revealer.set_reveal_child(false);
                        hero_cast_btn.set_visible(false);
                        hero_avatar.remove_css_class("device-avatar-online");
                        status_pill_label.set_label(i18n::tr("devices.status_offline"));
                        status_pill.remove_css_class("status-ready");
                        status_pill.add_css_class("status-offline");
                        status_dot.remove_css_class("status-dot-online");
                        status_dot.add_css_class("status-dot-offline");
                        sidebar_status.set_label(i18n::tr("devices.status_disconnected"));
                        sidebar_status.remove_css_class("sidebar-connected");
                        sidebar_status.add_css_class("m3-on-surface-variant");
                        sidebar_dot.remove_css_class("status-dot-online");
                        sidebar_dot.add_css_class("status-dot-offline");
                        disconnect_btn.set_visible(false);
                        cast_start_btn.set_sensitive(false);
                    }

                    // Rebuild devices list only when changed (with smooth M3 layout reflow).
                    let mut sig = String::new();
                    for d in &devices {
                        sig.push_str(&format!(
                            "D:{}|{}|{}|{}|{};",
                            d.device_id,
                            d.device_name,
                            d.is_connected,
                            d.ip_address.as_deref().unwrap_or(""),
                            connecting_device_ids.borrow().contains(&d.device_id)
                        ));
                    }
                    for d in &discovered {
                        sig.push_str(&format!(
                            "N:{}|{}|{}|{}|{};",
                            d.device_id,
                            d.device_name,
                            d.ip_address,
                            d.port,
                            connecting_device_ids.borrow().contains(&d.device_id)
                        ));
                    }
                    if *last_dev_sig.borrow() != sig {
                        *last_dev_sig.borrow_mut() = sig;
                        clear_listbox(&devices_list);
                        let mut shown_ids = std::collections::HashSet::new();
                        for d in &devices {
                            shown_ids.insert(d.device_id.clone());
                            let title = if d.device_name.is_empty() {
                                d.device_model.as_str()
                            } else {
                                d.device_name.as_str()
                            };
                            let conn_kind = if d.connect_type.eq_ignore_ascii_case("usb") {
                                "USB"
                            } else {
                                "Wi-Fi LAN"
                            };
                            let sub = match d.ip_address.as_deref() {
                                Some(ip) if !ip.is_empty() => format!("{ip} · {conn_kind}"),
                                _ => conn_kind.to_string(),
                            };
                            let is_connecting = connecting_device_ids.borrow().contains(&d.device_id);
                            let row = build_m3_device_row(
                                title,
                                &sub,
                                d.is_connected,
                                is_connecting,
                                d.ip_address.clone().map(|ip| {
                                    let tx = cmd_tx_poll.clone();
                                    let did = d.device_id.clone();
                                    let conn_set = Rc::clone(&connecting_device_ids);
                                    let sig_ref = Rc::clone(&last_dev_sig);
                                    Box::new(move || {
                                        conn_set.borrow_mut().insert(did.clone());
                                        sig_ref.borrow_mut().clear();
                                        let did_clear = did.clone();
                                        let cs_clear = Rc::clone(&conn_set);
                                        let sr_clear = Rc::clone(&sig_ref);
                                        glib::timeout_add_local_once(
                                            Duration::from_secs(10),
                                            move || {
                                                if cs_clear.borrow_mut().remove(&did_clear) {
                                                    sr_clear.borrow_mut().clear();
                                                }
                                            },
                                        );
                                        let _ = tx.send(AppCmd::Connect {
                                            ip: ip.clone(),
                                            device_id: did.clone(),
                                            port: None,
                                        });
                                    }) as Box<dyn Fn()>
                                }),
                            );
                            devices_list.append(&row);
                        }
                        for d in &discovered {
                            if shown_ids.contains(&d.device_id) {
                                continue;
                            }
                            let conn_kind = if d.connect_type.eq_ignore_ascii_case("usb") {
                                "USB"
                            } else {
                                "Wi-Fi"
                            };
                            let sub = format!("{}:{} · {conn_kind}", d.ip_address, d.port);
                            let is_connecting = connecting_device_ids.borrow().contains(&d.device_id);
                            let tx = cmd_tx_poll.clone();
                            let ip = d.ip_address.clone();
                            let did = d.device_id.clone();
                            let port = Some(d.port);
                            let conn_set = Rc::clone(&connecting_device_ids);
                            let sig_ref = Rc::clone(&last_dev_sig);
                            let row = build_m3_device_row(
                                &d.device_name,
                                &sub,
                                false,
                                is_connecting,
                                Some(Box::new(move || {
                                    conn_set.borrow_mut().insert(did.clone());
                                    sig_ref.borrow_mut().clear();
                                    let did_clear = did.clone();
                                    let cs_clear = Rc::clone(&conn_set);
                                    let sr_clear = Rc::clone(&sig_ref);
                                    glib::timeout_add_local_once(
                                        Duration::from_secs(10),
                                        move || {
                                            if cs_clear.borrow_mut().remove(&did_clear) {
                                                sr_clear.borrow_mut().clear();
                                            }
                                        },
                                    );
                                    let _ = tx.send(AppCmd::Connect {
                                        ip: ip.clone(),
                                        device_id: did.clone(),
                                        port,
                                    });
                                })),
                            );
                            devices_list.append(&row);
                        }
                        if devices_list.first_child().is_none() {
                            let empty_card = gtk::Box::new(gtk::Orientation::Vertical, 4);
                            empty_card.add_css_class("m3-device-card");
                            empty_card.append(
                                &gtk::Label::builder()
                                    .label(i18n::tr("devices.empty_title"))
                                    .xalign(0.0)
                                    .css_classes(["m3-title-md"])
                                    .build(),
                            );
                            empty_card.append(
                                &gtk::Label::builder()
                                    .label(i18n::tr("devices.empty_subtitle"))
                                    .xalign(0.0)
                                    .wrap(true)
                                    .css_classes(["m3-body-sm", "m3-on-surface-variant"])
                                    .build(),
                            );
                            devices_list.append(&empty_card);
                        }
                    }

                    // Transfers & Download dir.
                    if let Some(tr) = transfers {
                        if !tr.download_dir.is_empty() {
                            *download_dir_shared.borrow_mut() = tr.download_dir.clone();
                            dl_dir_row.set_subtitle(&tr.download_dir);
                        }
                        update_hub_transfer_list(
                            &hub_transfer_list,
                            &last_hub_tr_sig,
                            &tr.transfers,
                            &cmd_tx_poll,
                        );
                    }

                    // Clipboard history.
                    let mut csig = String::new();
                    for c in &clipboard {
                        csig.push_str(&format!("{}|{}|{};", c.timestamp, c.source, c.content.len()));
                    }
                    if *last_clip_sig.borrow() != csig {
                        *last_clip_sig.borrow_mut() = csig;
                        clear_listbox(&clipboard_list);
                        if clipboard.is_empty() {
                            clipboard_list.append(
                                &adw::ActionRow::builder()
                                    .title(i18n::tr("sync.clipboard_empty_title"))
                                    .subtitle(i18n::tr("sync.clipboard_empty_sub"))
                                    .build(),
                            );
                        } else {
                            for c in clipboard.iter().rev().take(30) {
                                let preview: String = c.content.chars().take(120).collect();
                                let src = if c.source == "remote" {
                                    c.device_name
                                        .as_deref()
                                        .unwrap_or_else(|| i18n::tr("sync.source_phone"))
                                } else {
                                    i18n::tr("sync.source_pc")
                                };
                                let safe_t = glib::markup_escape_text(&preview.replace('\n', " "));
                                let safe_s = glib::markup_escape_text(&i18n::tr_fmt(
                                    "sync.chars_count",
                                    &[
                                        ("src", src),
                                        ("count", &c.content.chars().count().to_string()),
                                    ],
                                ));
                                let row = adw::ActionRow::builder()
                                    .title(safe_t.as_str())
                                    .subtitle(safe_s.as_str())
                                    .build();
                                let copy_btn = gtk::Button::from_icon_name("edit-copy-symbolic");
                                copy_btn.add_css_class("m3-icon-tonal-btn");
                                copy_btn.set_tooltip_text(Some(i18n::tr("sync.copy_again_tooltip")));
                                copy_btn.set_valign(gtk::Align::Center);
                                let tx = cmd_tx_poll.clone();
                                let content = c.content.clone();
                                copy_btn.connect_clicked(move |_| {
                                    let _ = tx.send(AppCmd::CopyClipboardText(content.clone()));
                                });
                                row.add_suffix(&copy_btn);
                                clipboard_list.append(&row);
                            }
                        }
                    }

                    // Notification history.
                    let mut nsig = String::new();
                    for n in &notifications {
                        nsig.push_str(&format!("{}|{};", n.key, n.timestamp));
                    }
                    if *last_notif_sig.borrow() != nsig {
                        *last_notif_sig.borrow_mut() = nsig;
                        clear_listbox(&notif_list);
                        if notifications.is_empty() {
                            notif_list.append(
                                &adw::ActionRow::builder()
                                    .title(i18n::tr("sync.notif_empty_title"))
                                    .subtitle(i18n::tr("sync.notif_empty_sub"))
                                    .build(),
                            );
                        } else {
                            for n in notifications.iter().rev().take(30) {
                                let safe_t = glib::markup_escape_text(&format!(
                                    "[{}] {}",
                                    n.label, n.title
                                ));
                                let safe_s = glib::markup_escape_text(&n.content);
                                let row = adw::ActionRow::builder()
                                    .title(safe_t.as_str())
                                    .subtitle(safe_s.as_str())
                                    .build();
                                notif_list.append(&row);
                            }
                        }
                    }
                }
                AppEvt::ConnectionRequest {
                    device_name,
                    device_address,
                    connection_id,
                } => {
                    pair_label.set_label(&i18n::tr_fmt(
                        "banner.pair_from",
                        &[("name", &device_name), ("addr", &device_address)],
                    ));
                    *pending_approval.borrow_mut() = Some(PendingApproval {
                        device_address,
                        connection_id,
                    });
                    pair_revealer.set_reveal_child(true);
                }
                AppEvt::BrowseResult {
                    title,
                    storage_path,
                    is_album_list,
                    append,
                    result,
                } => {
                    spinner.set_visible(false);
                    spinner.stop();
                    match result {
                        Ok(resp) => {
                            file_browser.show_browse_result(
                                title,
                                storage_path,
                                is_album_list,
                                resp.items,
                                resp.total,
                                append,
                                &fb_tx_poll,
                            );
                        }
                        Err(e) => {
                            toast_overlay.add_toast(adw::Toast::new(&i18n::tr_fmt(
                                "toast.browse_error",
                                &[("err", &e)],
                            )));
                        }
                    }
                }
                AppEvt::ThumbnailReady { file_path, thumb } => {
                    file_browser.on_thumbnail_ready(&file_path, thumb);
                }
                AppEvt::Toast(msg) => {
                    toast_overlay.add_toast(adw::Toast::new(&msg));
                }
                AppEvt::DownloadDirUpdated(dir) => {
                    *download_dir_shared.borrow_mut() = dir.clone();
                    dl_dir_row.set_subtitle(&dir);
                    toast_overlay.add_toast(adw::Toast::new(&i18n::tr_fmt(
                        "toast.dl_dir_updated",
                        &[("dir", &dir)],
                    )));
                }
                AppEvt::UpdateStatusChanged(upd) => {
                    let busy = matches!(
                        upd.state.as_str(),
                        "checking" | "downloading" | "verifying" | "installing" | "restarting"
                    );
                    update_spinner.set_visible(busy);
                    if busy {
                        update_spinner.start();
                    } else {
                        update_spinner.stop();
                    }
                    update_check_btn.set_sensitive(!busy);

                    let subtitle_raw = match upd.state.as_str() {
                        "checking" => i18n::tr("settings.update_checking").to_string(),
                        "available" => i18n::tr_fmt(
                            "settings.update_available",
                            &[
                                ("latest", upd.latest_version.as_deref().unwrap_or("?")),
                                ("current", &upd.current_version),
                            ],
                        ),
                        "up_to_date" => i18n::tr_fmt(
                            "settings.update_up_to_date",
                            &[("ver", &upd.current_version)],
                        ),
                        "downloading" => i18n::tr_fmt(
                            "settings.update_downloading",
                            &[("progress", &upd.progress.to_string())],
                        ),
                        "verifying" => i18n::tr("settings.update_verifying").to_string(),
                        "installing" => i18n::tr("settings.update_installing").to_string(),
                        "restarting" => i18n::tr("settings.update_restarting").to_string(),
                        "manual_required" => upd
                            .message
                            .clone()
                            .unwrap_or_else(|| i18n::tr("settings.update_manual").to_string()),
                        "error" => upd
                            .message
                            .clone()
                            .unwrap_or_else(|| i18n::tr("settings.update_error_fallback").to_string()),
                        _ => i18n::tr_fmt(
                            "settings.update_version_only",
                            &[("ver", &upd.current_version)],
                        ),
                    };
                    update_status_row.set_subtitle(&glib::markup_escape_text(&subtitle_raw));

                    let can_apply = upd.state == "available" && upd.install_mode == "user_local";
                    update_apply_btn.set_visible(can_apply);
                    update_apply_btn.set_sensitive(can_apply);

                    if upd.state == "available" {
                        let ver = upd.latest_version.as_deref().unwrap_or("?");
                        update_banner_label.set_label(&i18n::tr_fmt(
                            "banner.update_available",
                            &[("ver", ver)],
                        ));
                        update_banner_btn.set_visible(upd.install_mode == "user_local");
                        update_banner_revealer.set_reveal_child(true);
                    } else {
                        update_banner_revealer.set_reveal_child(false);
                    }

                    if let Some(ref notes) = upd.release_notes
                        && upd.state == "available"
                    {
                        let snippet: String = notes.lines().take(6).collect::<Vec<_>>().join("\n");
                        update_notes_label.set_label(&snippet);
                        update_notes_label.set_visible(true);
                    } else {
                        update_notes_label.set_visible(false);
                    }

                    if upd.state == "error"
                        && let Some(msg) = upd.message
                    {
                        toast_overlay.add_toast(adw::Toast::new(&i18n::tr_fmt(
                            "toast.update_error",
                            &[("msg", &msg)],
                        )));
                    } else if upd.state == "restarting" {
                        toast_overlay.add_toast(adw::Toast::new(
                            i18n::tr("toast.update_restarting"),
                        ));
                    }
                }
            }
        }
        glib::ControlFlow::Continue
    });

    // Trigger initial discovery + periodic lightweight 2s refresh.
    let _ = cmd_tx.send(AppCmd::Discover);
    let _ = cmd_tx.send(AppCmd::Refresh);
    let _ = cmd_tx.send(AppCmd::FetchUpdateStatus);
    let cmd_tx_timer = cmd_tx.clone();
    glib::timeout_add_local(Duration::from_secs(2), move || {
        let _ = cmd_tx_timer.send(AppCmd::Refresh);
        glib::ControlFlow::Continue
    });

    window.present();

    // Position the sliding M3 sidebar pill on the initial active row & run staggered entrance.
    if let Some(first_row) = sidebar_list.row_at_index(0) {
        sliding_pill.move_to(&first_row, false);
    }
    motion::trigger_stagger_entrance(&devices_stagger_items);
}

fn spawn_backend_worker(cmd_rx: std_mpsc::Receiver<AppCmd>, evt_tx: std_mpsc::Sender<AppEvt>) {
    let thumb_sem = std::sync::Arc::new(tokio::sync::Semaphore::new(6));

    std::thread::spawn(move || {
        let client = DaemonClient::new();
        while let Ok(cmd) = cmd_rx.recv() {
            match cmd {
                AppCmd::Refresh => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        let (status, devices, discovered, transfers, clipboard, notifications) = tokio::join!(
                            client.get_status(),
                            client.get_devices(),
                            client.get_discovered_devices(),
                            client.get_file_transfers(),
                            fetch_clipboard_history(client),
                            fetch_notifications(client),
                        );
                        let _ = tx.send(AppEvt::Snapshot {
                            status: status.map_err(|e| format!("{e:#}")),
                            devices: devices.unwrap_or_default(),
                            discovered: discovered.unwrap_or_default(),
                            transfers: transfers.ok(),
                            clipboard,
                            notifications,
                        });
                    });
                }
                AppCmd::Discover => {
                    TOKIO_RT.spawn(async move {
                        let _ = client.trigger_discovery().await;
                    });
                }
                AppCmd::Connect {
                    ip,
                    device_id,
                    port,
                } => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        match client.connect_device(&ip, &device_id, port).await {
                            Ok(()) => {
                                let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                    "toast.connecting_to",
                                    &[("ip", &ip)],
                                )));
                            }
                            Err(e) => {
                                let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                    "toast.connect_error",
                                    &[("err", &format!("{e:#}"))],
                                )));
                            }
                        }
                    });
                }
                AppCmd::Disconnect { device_id } => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        match client.disconnect_device(&device_id).await {
                            Ok(()) => {
                                let _ = tx.send(AppEvt::Toast(i18n::tr("toast.disconnected").into()));
                            }
                            Err(e) => {
                                let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                    "toast.disconnect_error",
                                    &[("err", &format!("{e:#}"))],
                                )));
                            }
                        }
                    });
                }
                AppCmd::AcceptConn {
                    device_address,
                    connection_id,
                } => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        let _ = client
                            .accept_connection(&device_address, &connection_id)
                            .await;
                        let _ = tx.send(AppEvt::Toast(i18n::tr("toast.conn_accepted").into()));
                    });
                }
                AppCmd::RejectConn {
                    device_address,
                    connection_id,
                } => {
                    TOKIO_RT.spawn(async move {
                        let _ = client
                            .reject_connection(&device_address, &connection_id)
                            .await;
                    });
                }
                AppCmd::Browser(bc) => match bc {
                    BrowserCommand::Browse {
                        req,
                        title,
                        storage_path,
                        is_album_list,
                        append,
                    } => {
                        let tx = evt_tx.clone();
                        TOKIO_RT.spawn(async move {
                            let res = client
                                .browse_remote_files(&req)
                                .await
                                .map_err(|e| format!("{e:#}"));
                            let _ = tx.send(AppEvt::BrowseResult {
                                title,
                                storage_path,
                                is_album_list,
                                append,
                                result: res,
                            });
                        });
                    }
                    BrowserCommand::FetchThumbnail {
                        device_id,
                        file_id,
                        file_path,
                    } => {
                        let tx = evt_tx.clone();
                        let sem = std::sync::Arc::clone(&thumb_sem);
                        TOKIO_RT.spawn(async move {
                            let Ok(_permit) = sem.acquire().await else {
                                return;
                            };
                            if let Ok(bytes) = client
                                .fetch_remote_thumbnail(&device_id, file_id.as_deref(), &file_path)
                                .await
                            {
                                let decoded = tokio::task::spawn_blocking(move || {
                                    image::load_from_memory(&bytes).ok().map(|img| {
                                        // Center-crop to an exact 1:1 square so every grid tile is uniform.
                                        let sq = img.resize_to_fill(
                                            288,
                                            288,
                                            image::imageops::FilterType::Triangle,
                                        );
                                        let rgba = sq.to_rgba8();
                                        let (width, height) = rgba.dimensions();
                                        DecodedThumb {
                                            width,
                                            height,
                                            rgba: rgba.into_raw(),
                                        }
                                    })
                                })
                                .await
                                .ok()
                                .flatten();
                                if let Some(thumb) = decoded {
                                    let _ = tx.send(AppEvt::ThumbnailReady { file_path, thumb });
                                }
                            }
                        });
                    }
                    BrowserCommand::Download { device_id, items } => {
                        let tx = evt_tx.clone();
                        let n = items.len();
                        TOKIO_RT.spawn(async move {
                            let n_str = n.to_string();
                            let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                "toast.downloading_files",
                                &[("count", &n_str)],
                            )));
                            match client.download_remote_files(&device_id, &items).await {
                                Ok(_) => {
                                    let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                        "toast.queued_downloads",
                                        &[("count", &n_str)],
                                    )));
                                }
                                Err(e) => {
                                    let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                        "toast.download_error",
                                        &[("err", &format!("{e:#}"))],
                                    )));
                                }
                            }
                        });
                    }
                    BrowserCommand::OpenLiveEdit { device_id, item } => {
                        let tx = evt_tx.clone();
                        let name = item.name.clone();
                        TOKIO_RT.spawn(async move {
                            let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                "toast.opening_file",
                                &[("name", &name)],
                            )));
                            match client.open_remote_file(&device_id, &item).await {
                                Ok(_) => {}
                                Err(e) => {
                                    let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                        "toast.open_file_error",
                                        &[("name", &name), ("err", &format!("{e:#}"))],
                                    )));
                                }
                            }
                        });
                    }
                    BrowserCommand::CopyImage { device_id, item } => {
                        let tx = evt_tx.clone();
                        TOKIO_RT.spawn(async move {
                            match client.copy_remote_image(&device_id, &item).await {
                                Ok(_) => {
                                    let _ = tx.send(AppEvt::Toast(
                                        i18n::tr("toast.copied_image").into(),
                                    ));
                                }
                                Err(e) => {
                                    let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                        "toast.copy_image_error",
                                        &[("err", &format!("{e:#}"))],
                                    )));
                                }
                            }
                        });
                    }
                    BrowserCommand::UploadPaths { paths } => {
                        let tx = evt_tx.clone();
                        TOKIO_RT.spawn(async move {
                            let devices = client.get_devices().await.unwrap_or_default();
                            let Some(dev) = devices.into_iter().find(|d| d.is_connected) else {
                                let _ = tx.send(AppEvt::Toast(
                                    i18n::tr("toast.no_phone_upload").into(),
                                ));
                                return;
                            };
                            let n = paths.len();
                            match client.send_files(&dev.device_id, &paths, false).await {
                                Ok(_) => {
                                    let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                        "toast.sending_files",
                                        &[("count", &n.to_string()), ("name", &dev.device_name)],
                                    )));
                                }
                                Err(e) => {
                                    let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                        "toast.send_files_error",
                                        &[("err", &format!("{e:#}"))],
                                    )));
                                }
                            }
                        });
                    }
                    BrowserCommand::CancelTransfer { task_id } => {
                        TOKIO_RT.spawn(async move {
                            let _ = client.cancel_file_transfer(&task_id).await;
                        });
                    }
                    BrowserCommand::OpenDownloadDir => {
                        TOKIO_RT.spawn(async move {
                            if let Ok(tr) = client.get_file_transfers().await
                                && !tr.download_dir.is_empty()
                            {
                                let _ = tokio::process::Command::new("xdg-open")
                                    .arg(&tr.download_dir)
                                    .spawn();
                            }
                        });
                    }
                },
                AppCmd::CopyClipboardText(content) => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        let body = json!({ "content": content }).to_string();
                        if client
                            .request("POST", "/clipboard/set", Some(&body))
                            .await
                            .is_ok()
                        {
                            let _ = tx.send(AppEvt::Toast(i18n::tr("toast.copied_clipboard").into()));
                        }
                    });
                }
                AppCmd::ClearClipboardHistory => {
                    TOKIO_RT.spawn(async move {
                        let _ = client.request("POST", "/clipboard/clear", None).await;
                    });
                }
                AppCmd::SendClipboardImage => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        let devices = client.get_devices().await.unwrap_or_default();
                        let Some(dev) = devices.into_iter().find(|d| d.is_connected) else {
                            let _ = tx.send(AppEvt::Toast(i18n::tr("toast.no_phone_connected").into()));
                            return;
                        };
                        let img_res = tokio::task::spawn_blocking(read_wayland_clipboard_png)
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()));
                        match img_res {
                            Ok(path) => match client.send_files(&dev.device_id, &[path], true).await
                            {
                                Ok(_) => {
                                    let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                        "toast.sending_clip_img",
                                        &[("name", &dev.device_name)],
                                    )));
                                }
                                Err(e) => {
                                    let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                        "toast.send_clip_img_error",
                                        &[("err", &format!("{e:#}"))],
                                    )));
                                }
                            },
                            Err(e) => {
                                let _ = tx.send(AppEvt::Toast(e));
                            }
                        }
                    });
                }
                AppCmd::ClearNotifications => {
                    TOKIO_RT.spawn(async move {
                        let _ = client.request("POST", "/notifications/clear", None).await;
                    });
                }
                AppCmd::SetDownloadDir(dir) => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        match client.set_download_dir(dir.as_deref()).await {
                            Ok(confirmed) => {
                                let _ = tx.send(AppEvt::DownloadDirUpdated(confirmed));
                            }
                            Err(e) => {
                                let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                    "toast.dl_dir_error",
                                    &[("err", &format!("{e:#}"))],
                                )));
                            }
                        }
                    });
                }
                AppCmd::SetAutoConnect(enabled) => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        if let Err(e) = client.set_auto_connect(enabled).await {
                            let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                "toast.save_auto_connect_error",
                                &[("err", &format!("{e:#}"))],
                            )));
                        }
                    });
                }
                AppCmd::SetAutoCheckUpdates(enabled) => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        if let Err(e) = client.set_auto_check_updates(enabled).await {
                            let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                "toast.save_auto_update_error",
                                &[("err", &format!("{e:#}"))],
                            )));
                        }
                    });
                }
                AppCmd::FetchUpdateStatus => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        if let Ok(st) = client.get_update_status().await {
                            let _ = tx.send(AppEvt::UpdateStatusChanged(st));
                        }
                    });
                }
                AppCmd::CheckUpdate => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        match client.check_update().await {
                            Ok(st) => {
                                let _ = tx.send(AppEvt::UpdateStatusChanged(st));
                            }
                            Err(e) => {
                                let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                    "toast.check_update_failed",
                                    &[("err", &format!("{e:#}"))],
                                )));
                            }
                        }
                    });
                }
                AppCmd::ApplyUpdate => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        match client.apply_update().await {
                            Ok(st) => {
                                let _ = tx.send(AppEvt::UpdateStatusChanged(st));
                            }
                            Err(e) => {
                                let _ = tx.send(AppEvt::Toast(i18n::tr_fmt(
                                    "toast.apply_update_failed",
                                    &[("err", &format!("{e:#}"))],
                                )));
                            }
                        }
                    });
                }
            }
        }
    });
}

fn spawn_event_hub_listener(evt_tx: std_mpsc::Sender<AppEvt>) {
    TOKIO_RT.spawn(async move {
        loop {
            if let Some(path) = DaemonClient::event_socket_path()
                && let Ok(stream) = UnixStream::connect(&path).await
            {
                let mut reader = BufReader::new(stream).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) {
                        let ev_type = val.get("event").and_then(|v| v.as_str()).unwrap_or("");
                        if ev_type == "connection_request"
                            && let Some(data) = val.get("data")
                        {
                            let device_name = data
                                .get("device_name")
                                .and_then(|v| v.as_str())
                                .unwrap_or_else(|| i18n::tr("devices.default_device_name"))
                                .to_string();
                            let device_address = data
                                .get("device_address")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let connection_id = data
                                .get("connection_id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            if !connection_id.is_empty() {
                                let _ = evt_tx.send(AppEvt::ConnectionRequest {
                                    device_name,
                                    device_address,
                                    connection_id,
                                });
                            }
                        } else if ev_type == "update_status_updated"
                            && let Some(data) = val.get("data")
                            && let Ok(status) = serde_json::from_value::<
                                oplus_ultra_daemon::updater::UpdateStatus,
                            >(data.clone())
                        {
                            let _ = evt_tx.send(AppEvt::UpdateStatusChanged(status));
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

async fn fetch_clipboard_history(client: DaemonClient) -> Vec<ClipboardItem> {
    let Ok(body) = client.request("GET", "/clipboard_history", None).await else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&body) else {
        return Vec::new();
    };
    val.get("data")
        .and_then(|d| d.get("history"))
        .and_then(|h| serde_json::from_value::<Vec<ClipboardItem>>(h.clone()).ok())
        .unwrap_or_default()
}

async fn fetch_notifications(client: DaemonClient) -> Vec<NotificationItem> {
    let Ok(body) = client.request("GET", "/notifications", None).await else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&body) else {
        return Vec::new();
    };
    val.get("data")
        .and_then(|d| d.get("notifications"))
        .and_then(|n| serde_json::from_value::<Vec<NotificationItem>>(n.clone()).ok())
        .unwrap_or_default()
}

fn read_wayland_clipboard_png() -> Result<PathBuf, String> {
    use std::io::Read;
    use wl_clipboard_rs::paste::{ClipboardType, MimeType, Seat, get_contents};
    let (mut pipe, _) = get_contents(
        ClipboardType::Regular,
        Seat::Unspecified,
        MimeType::Specific("image/png"),
    )
    .map_err(|_| i18n::tr("toast.clip_no_png").to_string())?;
    let mut buf = Vec::new();
    pipe.read_to_end(&mut buf)
        .map_err(|e| i18n::tr_fmt("toast.clip_read_err", &[("err", &e.to_string())]))?;
    if buf.is_empty() {
        return Err(i18n::tr("toast.clip_empty").to_string());
    }
    let path = std::env::temp_dir().join(format!("oplus-clip-{}.png", uuid::Uuid::new_v4()));
    std::fs::write(&path, &buf)
        .map_err(|e| i18n::tr_fmt("toast.clip_save_err", &[("err", &e.to_string())]))?;
    Ok(path)
}

const BRAND_LOGO_SVG: &[u8] = include_bytes!("../../../assets/icons/io.github.ruyan_lyu.OplusUltra.svg");

fn build_brand_logo(size: i32) -> gtk::Image {
    let img = gtk::Image::new();
    img.set_pixel_size(size);
    let loader = gdk::gdk_pixbuf::PixbufLoader::new();
    if loader.write(BRAND_LOGO_SVG).is_ok()
        && loader.close().is_ok()
        && let Some(pb) = loader.pixbuf()
    {
        let tex = gdk::Texture::for_pixbuf(&pb);
        img.set_paintable(Some(&tex));
        return img;
    }
    img.set_icon_name(Some(APP_ID));
    img
}

fn build_metric_tile(
    icon_name: &str,
    label: &str,
    initial_val: &str,
    badge_role_class: Option<&str>,
) -> (gtk::Box, gtk::Image, gtk::Label, gtk::Label) {
    let tile = gtk::Box::new(gtk::Orientation::Vertical, 10);
    tile.add_css_class("metric-tile");
    tile.set_hexpand(true);
    tile.set_valign(gtk::Align::Fill);

    let head_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    head_row.set_valign(gtk::Align::Center);

    let icon_badge = gtk::Box::new(gtk::Orientation::Vertical, 0);
    icon_badge.add_css_class("metric-icon-badge");
    if let Some(role) = badge_role_class {
        icon_badge.add_css_class(role);
    }
    icon_badge.set_size_request(36, 36);
    icon_badge.set_halign(gtk::Align::Center);
    icon_badge.set_valign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(17);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    icon.set_vexpand(true);
    icon_badge.append(&icon);

    let title_lbl = gtk::Label::builder()
        .label(label)
        .xalign(0.0)
        .valign(gtk::Align::Center)
        .css_classes(["metric-label"])
        .build();
    head_row.append(&icon_badge);
    head_row.append(&title_lbl);

    let val_lbl = gtk::Label::builder()
        .label(initial_val)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["metric-value", "numeric"])
        .build();

    tile.append(&head_row);
    tile.append(&val_lbl);
    (tile, icon, title_lbl, val_lbl)
}

fn build_device_row_icon(online: bool) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
    b.add_css_class("device-row-icon");
    if online {
        b.add_css_class("device-row-icon-online");
    }
    b.set_size_request(40, 40);
    b.set_hexpand(false);
    b.set_vexpand(false);
    b.set_halign(gtk::Align::Start);
    b.set_valign(gtk::Align::Center);
    let ic = gtk::Image::from_icon_name("phone-symbolic");
    ic.set_pixel_size(18);
    ic.set_halign(gtk::Align::Center);
    ic.set_valign(gtk::Align::Center);
    ic.set_vexpand(true);
    b.append(&ic);
    b
}

fn build_m3_device_row(
    title: &str,
    subtitle: &str,
    is_connected: bool,
    is_connecting: bool,
    on_connect: Option<Box<dyn Fn()>>,
) -> gtk::Revealer {
    let card = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    card.add_css_class("m3-device-card");
    card.set_valign(gtk::Align::Center);

    card.append(&build_device_row_icon(is_connected));

    let text_col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text_col.set_hexpand(true);
    text_col.set_valign(gtk::Align::Center);
    text_col.append(
        &gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["m3-title-md"])
            .build(),
    );
    text_col.append(
        &gtk::Label::builder()
            .label(subtitle)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["m3-body-sm", "m3-on-surface-variant", "m3-numeric"])
            .build(),
    );
    card.append(&text_col);

    if is_connected {
        let badge = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        badge.set_valign(gtk::Align::Center);
        badge.add_css_class("status-pill");
        badge.add_css_class("status-ready");
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.set_valign(gtk::Align::Center);
        dot.add_css_class("status-dot");
        dot.add_css_class("status-dot-online");
        badge.append(&dot);
        badge.append(&gtk::Label::new(Some(i18n::tr("devices.status_online"))));
        card.append(&badge);
    } else if is_connecting {
        let btn_inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let sp = gtk::Spinner::new();
        sp.start();
        btn_inner.append(&sp);
        btn_inner.append(&gtk::Label::new(Some(i18n::tr("devices.status_connecting"))));
        let btn = gtk::Button::builder()
            .child(&btn_inner)
            .sensitive(false)
            .valign(gtk::Align::Center)
            .css_classes(["m3-tonal-btn", "pill"])
            .build();
        card.append(&btn);
    } else if let Some(cb) = on_connect {
        let btn = gtk::Button::builder()
            .label(i18n::tr("devices.connect_btn"))
            .valign(gtk::Align::Center)
            .css_classes(["m3-filled-btn", "pill"])
            .build();
        btn.connect_clicked(move |_| cb());
        card.append(&btn);
    }

    let revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .transition_duration(240)
        .reveal_child(false)
        .child(&card)
        .build();
    let rev_clone = revealer.clone();
    glib::idle_add_local_once(move || {
        rev_clone.set_reveal_child(true);
    });
    revealer
}

fn wrap_requires_connection<W: IsA<gtk::Widget>>(
    content: &W,
    sidebar_list: &gtk::ListBox,
    title: &str,
    description: &str,
) -> (gtk::Stack, adw::StatusPage, gtk::Button) {
    let guard_stack = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .transition_duration(120)
        .hexpand(true)
        .vexpand(true)
        .build();

    let go_btn = gtk::Button::builder()
        .label(i18n::tr("guard.go_devices"))
        .halign(gtk::Align::Center)
        .css_classes(["m3-filled-btn", "pill"])
        .build();
    {
        let sb = sidebar_list.clone();
        go_btn.connect_clicked(move |_| {
            if let Some(first) = sb.row_at_index(0) {
                sb.select_row(Some(&first));
            }
        });
    }

    let status_page = adw::StatusPage::builder()
        .icon_name("phone-symbolic")
        .title(title)
        .description(description)
        .child(&go_btn)
        .build();

    guard_stack.add_named(&status_page, Some("disconnected"));
    guard_stack.add_named(content, Some("content"));
    guard_stack.set_visible_child_name("disconnected");
    (guard_stack, status_page, go_btn)
}

fn extract_drop_paths(value: &glib::Value) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(list) = value.get::<gdk::FileList>() {
        paths.extend(list.files().into_iter().filter_map(|f| f.path()));
    } else if let Ok(file) = value.get::<gio::File>() {
        if let Some(p) = file.path() {
            paths.push(p);
        }
    } else if let Ok(text) = value.get::<String>() {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with("file://") {
                if let Some(p) = gio::File::for_uri(trimmed).path() {
                    paths.push(p);
                }
            } else {
                let p = PathBuf::from(trimmed);
                if p.exists() {
                    paths.push(p);
                }
            }
        }
    }
    paths
}

fn attach_window_drag_drop<W: IsA<gtk::Widget>>(
    widget: &W,
    cmd_tx: std_mpsc::Sender<AppCmd>,
    dropzones: Vec<gtk::Widget>,
) {
    let target = gtk::DropTarget::builder()
        .actions(gdk::DragAction::COPY)
        .build();
    target.set_types(&[
        gdk::FileList::static_type(),
        gio::File::static_type(),
        String::static_type(),
    ]);
    let dz_enter = dropzones.clone();
    target.connect_enter(move |_, _, _| {
        for dz in &dz_enter {
            dz.add_css_class("dropzone-window-drag");
        }
        gdk::DragAction::COPY
    });
    let dz_leave = dropzones.clone();
    target.connect_leave(move |_| {
        for dz in &dz_leave {
            dz.remove_css_class("dropzone-window-drag");
        }
    });
    let dz_drop = dropzones;
    target.connect_drop(move |_, value, _, _| {
        for dz in &dz_drop {
            dz.remove_css_class("dropzone-window-drag");
            dz.remove_css_class("dropzone-active");
        }
        let paths = extract_drop_paths(value);
        if !paths.is_empty() {
            let _ = cmd_tx.send(AppCmd::Browser(BrowserCommand::UploadPaths { paths }));
            return true;
        }
        false
    });
    widget.add_controller(target);
}

fn attach_multi_format_drop<W: IsA<gtk::Widget>>(
    widget: &W,
    cmd_tx: std_mpsc::Sender<AppCmd>,
    highlight_hover: bool,
) {
    let target = gtk::DropTarget::builder()
        .actions(gdk::DragAction::COPY)
        .build();
    target.set_types(&[
        gdk::FileList::static_type(),
        gio::File::static_type(),
        String::static_type(),
    ]);
    if highlight_hover {
        let w_enter = widget.clone().upcast::<gtk::Widget>();
        target.connect_enter(move |_, _, _| {
            w_enter.add_css_class("dropzone-active");
            gdk::DragAction::COPY
        });
        let w_leave = widget.clone().upcast::<gtk::Widget>();
        target.connect_leave(move |_| {
            w_leave.remove_css_class("dropzone-active");
        });
    }
    let w_drop = widget.clone().upcast::<gtk::Widget>();
    target.connect_drop(move |_, value, _, _| {
        w_drop.remove_css_class("dropzone-active");
        let paths = extract_drop_paths(value);
        if !paths.is_empty() {
            let _ = cmd_tx.send(AppCmd::Browser(BrowserCommand::UploadPaths { paths }));
            return true;
        }
        false
    });
    widget.add_controller(target);
}

fn update_hub_transfer_list(
    list: &gtk::ListBox,
    last_sig: &Rc<RefCell<String>>,
    transfers: &[oplus_ultra_daemon::file_share::FileTransferRecord],
    cmd_tx: &std_mpsc::Sender<AppCmd>,
) {
    let mut sig = String::new();
    for t in transfers {
        sig.push_str(&format!(
            "{}|{}|{}|{};",
            t.id, t.state, t.transferred_bytes, t.total_bytes
        ));
    }
    if *last_sig.borrow() == sig && list.first_child().is_some() {
        return;
    }
    *last_sig.borrow_mut() = sig;

    clear_listbox(list);
    if transfers.is_empty() {
        list.append(
            &adw::ActionRow::builder()
                .title(i18n::tr("transfers.empty_title"))
                .subtitle(i18n::tr("transfers.empty_subtitle"))
                .build(),
        );
        return;
    }
    for t in transfers.iter().take(25) {
        let dir = if t.direction == "outgoing" {
            i18n::tr("transfers.dir_outgoing")
        } else {
            i18n::tr("transfers.dir_incoming")
        };
        let name = t
            .files
            .first()
            .cloned()
            .unwrap_or_else(|| i18n::tr("transfers.default_file").to_string());
        let extra = if t.files.len() > 1 {
            i18n::tr_fmt(
                "transfers.extra_files",
                &[("count", &(t.files.len() - 1).to_string())],
            )
        } else {
            String::new()
        };
        let pct = if t.total_bytes > 0 {
            (t.transferred_bytes as f64 / t.total_bytes as f64).clamp(0.0, 1.0)
        } else if t.state == "done" {
            1.0
        } else {
            0.0
        };
        let st = match t.state.as_str() {
            "waiting" => i18n::tr("transfers.state_waiting"),
            "sending" => i18n::tr("transfers.state_sending"),
            "receiving" => i18n::tr("transfers.state_receiving"),
            "done" => i18n::tr("transfers.state_done"),
            "cancelled" => i18n::tr("transfers.state_cancelled"),
            _ => i18n::tr("transfers.state_error"),
        };
        let err = t
            .error
            .as_deref()
            .map(|e| format!(" — {e}"))
            .unwrap_or_default();
        let safe_t = glib::markup_escape_text(&format!("[{dir}] {name}{extra}"));
        let safe_s = glib::markup_escape_text(&format!("{st} • {:.0}%{err}", pct * 100.0));
        let row = adw::ActionRow::builder()
            .title(safe_t.as_str())
            .subtitle(safe_s.as_str())
            .css_classes(["numeric"])
            .build();
        if matches!(t.state.as_str(), "waiting" | "sending" | "receiving") {
            let pb = gtk::ProgressBar::builder()
                .fraction(pct)
                .valign(gtk::Align::Center)
                .width_request(120)
                .build();
            row.add_suffix(&pb);
            let cancel_btn = gtk::Button::from_icon_name("process-stop-symbolic");
            cancel_btn.add_css_class("m3-icon-tonal-btn");
            cancel_btn.set_tooltip_text(Some(i18n::tr("transfers.cancel_tooltip")));
            cancel_btn.set_valign(gtk::Align::Center);
            let tx = cmd_tx.clone();
            let tid = t.id.clone();
            cancel_btn.connect_clicked(move |_| {
                let _ = tx.send(AppCmd::Browser(BrowserCommand::CancelTransfer {
                    task_id: tid.clone(),
                }));
            });
            row.add_suffix(&cancel_btn);
        }
        list.append(&row);
    }
}

fn clear_listbox(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}
