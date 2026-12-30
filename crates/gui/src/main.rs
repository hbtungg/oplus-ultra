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
#[allow(dead_code)]
mod state;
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

const APP_ID: &str = "io.github.hbtungg.OplusUltra";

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
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::PreferDark);
        if let Some(display) = gdk::Display::default() {
            let theme = gtk::IconTheme::for_display(&display);
            if (!theme.has_icon("phone-symbolic") || !theme.has_icon("video-display-symbolic"))
                && let Some(settings) = gtk::Settings::default()
            {
                settings.set_gtk_icon_theme_name(Some("Adwaita"));
            }
        }
        gtk::Window::set_default_icon_name(APP_ID);
        load_app_css();
    });
    app.connect_activate(build_ui);
    app.run()
}

fn load_app_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(include_str!("style.css"));
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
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

    // Content stack driven by the left Sidebar (no cramped top tab bar).
    let stack = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .transition_duration(120)
        .hexpand(true)
        .vexpand(true)
        .build();

    let header_title = gtk::Label::builder()
        .label("Thiết bị")
        .css_classes(["title"])
        .build();

    let spinner = gtk::Spinner::builder()
        .visible(false)
        .valign(gtk::Align::Center)
        .build();

    let refresh_btn = gtk::Button::from_icon_name("view-refresh-symbolic");
    refresh_btn.set_tooltip_text(Some("Làm mới & quét thiết bị LAN"));
    {
        let tx = cmd_tx.clone();
        refresh_btn.connect_clicked(move |_| {
            let _ = tx.send(AppCmd::Discover);
            let _ = tx.send(AppCmd::Refresh);
        });
    }

    let header = adw::HeaderBar::builder().title_widget(&header_title).build();
    let sidebar_toggle_btn = gtk::ToggleButton::builder()
        .icon_name("sidebar-show-symbolic")
        .tooltip_text("Mở / Ẩn thanh điều hướng")
        .visible(false)
        .build();
    header.pack_start(&sidebar_toggle_btn);
    header.pack_end(&refresh_btn);
    header.pack_end(&spinner);

    // Incoming pairing approval banner card.
    let pair_card = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    pair_card.add_css_class("info-banner");
    pair_card.set_margin_top(8);
    pair_card.set_margin_start(14);
    pair_card.set_margin_end(14);
    pair_card.set_visible(false);
    let pair_label = gtk::Label::builder()
        .label("Yêu cầu kết nối mới")
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["heading"])
        .build();
    let pair_reject_btn = gtk::Button::builder()
        .label("Từ chối")
        .css_classes(["destructive-action", "pill"])
        .build();
    let pair_accept_btn = gtk::Button::builder()
        .label("Chấp nhận")
        .css_classes(["suggested-action", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        let pa = Rc::clone(&pending_approval);
        let card = pair_card.clone();
        pair_reject_btn.connect_clicked(move |_| {
            if let Some(req) = pa.borrow_mut().take() {
                let _ = tx.send(AppCmd::RejectConn {
                    device_address: req.device_address,
                    connection_id: req.connection_id,
                });
            }
            card.set_visible(false);
        });
    }
    {
        let tx = cmd_tx.clone();
        let pa = Rc::clone(&pending_approval);
        let card = pair_card.clone();
        pair_accept_btn.connect_clicked(move |_| {
            if let Some(req) = pa.borrow_mut().take() {
                let _ = tx.send(AppCmd::AcceptConn {
                    device_address: req.device_address,
                    connection_id: req.connection_id,
                });
            }
            card.set_visible(false);
        });
    }
    pair_card.append(&pair_label);
    pair_card.append(&pair_reject_btn);
    pair_card.append(&pair_accept_btn);

    // Compact translucent update banner (shown only when a newer GitHub release is available).
    let update_banner = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    update_banner.add_css_class("info-banner");
    update_banner.set_margin_top(8);
    update_banner.set_margin_start(14);
    update_banner.set_margin_end(14);
    update_banner.set_visible(false);
    let update_banner_label = gtk::Label::builder()
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    let update_banner_btn = gtk::Button::builder()
        .label("Cập nhật")
        .css_classes(["suggested-action", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        update_banner_btn.connect_clicked(move |_| {
            let _ = tx.send(AppCmd::ApplyUpdate);
        });
    }
    let update_banner_dismiss = gtk::Button::from_icon_name("window-close-symbolic");
    update_banner_dismiss.add_css_class("flat");
    update_banner_dismiss.set_tooltip_text(Some("Ẩn thông báo cập nhật"));
    {
        let banner = update_banner.clone();
        update_banner_dismiss.connect_clicked(move |_| {
            banner.set_visible(false);
        });
    }
    update_banner.append(&update_banner_label);
    update_banner.append(&update_banner_btn);
    update_banner.append(&update_banner_dismiss);

    // -----------------------------------------------------------------------
    // Tab 1: Thiết bị (Flagship Devices Dashboard)
    // -----------------------------------------------------------------------
    let devices_page = gtk::Box::new(gtk::Orientation::Vertical, 16);
    devices_page.set_valign(gtk::Align::Start);
    devices_page.set_margin_top(20);
    devices_page.set_margin_bottom(20);
    devices_page.set_margin_start(20);
    devices_page.set_margin_end(20);

    let hero_card = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    hero_card.add_css_class("device-hero");
    hero_card.set_valign(gtk::Align::Start);

    let hero_avatar = gtk::Box::new(gtk::Orientation::Vertical, 0);
    hero_avatar.add_css_class("device-avatar");
    hero_avatar.set_size_request(52, 52);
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

    let hero_info = gtk::Box::new(gtk::Orientation::Vertical, 6);
    hero_info.set_hexpand(true);
    hero_info.set_valign(gtk::Align::Center);
    let hero_title = gtk::Label::builder()
        .label("Chưa kết nối thiết bị")
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["title-2"])
        .build();
    let hero_subtitle = gtk::Label::builder()
        .label("Đang quét thiết bị OPPO / OnePlus trong mạng LAN...")
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label"])
        .build();

    let hero_pills = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    hero_pills.set_margin_top(2);
    let conn_pill = gtk::Label::builder()
        .label("LAN / USB")
        .css_classes(["meta-pill"])
        .visible(false)
        .build();
    let battery_pill = gtk::Label::builder()
        .label("Pin —")
        .css_classes(["meta-pill", "numeric"])
        .visible(false)
        .build();
    hero_pills.append(&conn_pill);
    hero_pills.append(&battery_pill);

    hero_info.append(&hero_title);
    hero_info.append(&hero_subtitle);
    hero_info.append(&hero_pills);

    let hero_right = gtk::Box::new(gtk::Orientation::Vertical, 8);
    hero_right.set_valign(gtk::Align::Center);
    hero_right.set_halign(gtk::Align::End);
    let status_pill = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    status_pill.set_halign(gtk::Align::End);
    status_pill.set_valign(gtk::Align::Center);
    status_pill.add_css_class("status-pill");
    status_pill.add_css_class("status-offline");
    let status_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    status_dot.set_valign(gtk::Align::Center);
    status_dot.add_css_class("status-dot");
    status_dot.add_css_class("status-dot-offline");
    let status_pill_label = gtk::Label::new(Some("Ngoại tuyến"));
    status_pill.append(&status_dot);
    status_pill.append(&status_pill_label);
    let disconnect_btn = gtk::Button::builder()
        .label("Ngắt kết nối")
        .visible(false)
        .css_classes(["destructive-action", "pill"])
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
    hero_right.append(&status_pill);
    hero_right.append(&disconnect_btn);

    hero_card.append(&hero_avatar);
    hero_card.append(&hero_info);
    hero_card.append(&hero_right);
    devices_page.append(&hero_card);

    // 4 Quick Action Cards (responsive FlowBox: 4x1 wide -> 2x2 narrow, shown only when connected).
    let quick_actions_row = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .column_spacing(10)
        .row_spacing(10)
        .min_children_per_line(2)
        .max_children_per_line(4)
        .homogeneous(true)
        .valign(gtk::Align::Start)
        .vexpand(false)
        .visible(false)
        .build();
    let qa_cast_btn = build_quick_tile(
        "video-display-symbolic",
        "Chiếu màn hình",
        "Điều khiển & âm thanh",
    );
    let qa_transfer_btn = build_quick_tile(
        "network-transmit-receive-symbolic",
        "Truyền tệp",
        "Gửi tệp & thư mục",
    );
    let qa_files_btn = build_quick_tile(
        "folder-pictures-symbolic",
        "Tệp & Ảnh",
        "Album & bộ nhớ",
    );
    let qa_sync_btn = build_quick_tile(
        "edit-paste-symbolic",
        "Đồng bộ",
        "Clipboard & thông báo",
    );
    quick_actions_row.insert(&qa_cast_btn, -1);
    quick_actions_row.insert(&qa_transfer_btn, -1);
    quick_actions_row.insert(&qa_files_btn, -1);
    quick_actions_row.insert(&qa_sync_btn, -1);
    devices_page.append(&quick_actions_row);

    let dev_head_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    dev_head_row.set_margin_top(4);
    dev_head_row.append(
        &gtk::Label::builder()
            .label("Thiết bị khả dụng")
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["heading"])
            .build(),
    );
    let scan_btn = gtk::Button::builder()
        .label("Quét lại")
        .css_classes(["flat"])
        .build();
    {
        let tx = cmd_tx.clone();
        scan_btn.connect_clicked(move |_| {
            let _ = tx.send(AppCmd::Discover);
            let _ = tx.send(AppCmd::Refresh);
        });
    }
    dev_head_row.append(&scan_btn);
    devices_page.append(&dev_head_row);

    let devices_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    devices_page.append(&devices_list);

    let devices_clamp = adw::Clamp::builder()
        .maximum_size(860)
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
    cast_page.set_margin_bottom(20);
    cast_page.set_margin_start(20);
    cast_page.set_margin_end(20);

    let cast_card = gtk::Box::new(gtk::Orientation::Vertical, 12);
    cast_card.add_css_class("surface-card");
    cast_card.append(
        &gtk::Label::builder()
            .label("Chiếu màn hình điện thoại (WebRTC + VA-API + PipeWire)")
            .xalign(0.0)
            .css_classes(["title-3"])
            .build(),
    );
    let cast_desc = gtk::Label::builder()
        .label("Giải mã phần cứng H.264/H.265 qua VA-API, âm thanh Opus qua PipeWire, điều khiển chuột, bàn phím và kéo thả tệp lên màn hình điện thoại.")
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label"])
        .build();
    cast_card.append(&cast_desc);

    let cast_btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let cast_start_btn = gtk::Button::builder()
        .label("Bắt đầu chiếu")
        .sensitive(false)
        .css_classes(["suggested-action", "pill"])
        .build();
    let cast_stop_btn = gtk::Button::builder()
        .label("Dừng chiếu")
        .sensitive(false)
        .css_classes(["destructive-action", "pill"])
        .build();
    cast_btn_row.append(&cast_start_btn);
    cast_btn_row.append(&cast_stop_btn);
    cast_card.append(&cast_btn_row);
    cast_page.append(&cast_card);

    // Drag-to-Cast dropzone.
    let drop_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    drop_box.add_css_class("dropzone");
    drop_box.append(
        &gtk::Label::builder()
            .label("Kéo thả tệp hoặc thư mục vào đây để gửi sang điện thoại")
            .css_classes(["heading"])
            .build(),
    );
    drop_box.append(
        &gtk::Label::builder()
            .label("Hỗ trợ kéo thả nhiều tệp, ảnh, video hoặc cả thư mục cùng lúc")
            .css_classes(["caption", "dim-label"])
            .build(),
    );
    attach_multi_format_drop(&drop_box, cmd_tx.clone(), true);
    cast_page.append(&drop_box);

    let cast_clamp = adw::Clamp::builder()
        .maximum_size(860)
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
    sync_page.set_margin_bottom(20);
    sync_page.set_margin_start(20);
    sync_page.set_margin_end(20);

    let clip_head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    clip_head.append(
        &gtk::Label::builder()
            .label("Lịch sử Clipboard (Đồng bộ 2 chiều)")
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["heading"])
            .build(),
    );
    let send_clip_img_btn = gtk::Button::builder()
        .label("Gửi ảnh Clipboard")
        .css_classes(["suggested-action", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        send_clip_img_btn.connect_clicked(move |_| {
            let _ = tx.send(AppCmd::SendClipboardImage);
        });
    }
    let clear_clip_btn = gtk::Button::builder()
        .label("Xóa lịch sử")
        .css_classes(["flat"])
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
        .css_classes(["boxed-list"])
        .build();
    sync_page.append(&clipboard_list);

    let notif_head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    notif_head.append(
        &gtk::Label::builder()
            .label("Lịch sử Thông báo điện thoại")
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["heading"])
            .build(),
    );
    let clear_notif_btn = gtk::Button::builder()
        .label("Xóa thông báo")
        .css_classes(["flat"])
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
        .css_classes(["boxed-list"])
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
    // Tab 5: Cài đặt (Settings)
    // -----------------------------------------------------------------------
    let settings_page = gtk::Box::new(gtk::Orientation::Vertical, 20);
    settings_page.set_valign(gtk::Align::Start);
    settings_page.set_margin_top(20);
    settings_page.set_margin_bottom(20);
    settings_page.set_margin_start(20);
    settings_page.set_margin_end(20);

    let conn_group = adw::PreferencesGroup::builder()
        .title("Kết nối")
        .build();
    let syncing_auto_connect = Rc::new(std::cell::Cell::new(false));
    let sw_auto_connect = adw::SwitchRow::builder()
        .title("Tự động kết nối lại thiết bị đã ghép nối")
        .subtitle("Tự tìm và kết nối lại điện thoại khi khởi động (tạm dừng nếu ngắt thủ công)")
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
    settings_page.append(&conn_group);

    let storage_group = adw::PreferencesGroup::builder()
        .title("Lưu trữ &amp; Truyền tệp")
        .build();
    let dl_dir_row = adw::ActionRow::builder()
        .title("Thư mục lưu tệp tải về")
        .subtitle("Đang tải...")
        .build();
    let choose_dir_btn = gtk::Button::builder()
        .label("Chọn thư mục")
        .valign(gtk::Align::Center)
        .build();
    {
        let tx = cmd_tx.clone();
        choose_dir_btn.connect_clicked(move |btn| {
            let dialog = gtk::FileDialog::builder()
                .title("Chọn thư mục lưu tệp tải từ điện thoại")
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
    settings_page.append(&storage_group);

    let cast_group = adw::PreferencesGroup::builder()
        .title("Chiếu màn hình")
        .build();
    let sw_audio = adw::SwitchRow::builder()
        .title("Phát âm thanh điện thoại (PipeWire Opus)")
        .active(cast_settings::audio())
        .build();
    sw_audio.connect_active_notify(|sw| {
        cast_settings::set_audio(sw.is_active());
    });
    let sw_h265 = adw::SwitchRow::builder()
        .title("Ưu tiên giải mã H.265 / HEVC (VA-API)")
        .active(cast_settings::h265())
        .build();
    sw_h265.connect_active_notify(|sw| {
        cast_settings::set_h265(sw.is_active());
    });
    let sw_input = adw::SwitchRow::builder()
        .title("Cho phép điều khiển chuột &amp; bàn phím khi chiếu")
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
    settings_page.append(&cast_group);

    // Updates group (GitHub Releases Self-Updater)
    let update_group = adw::PreferencesGroup::builder()
        .title("Cập nhật ứng dụng")
        .build();
    let syncing_auto_updates = Rc::new(std::cell::Cell::new(false));
    let sw_auto_updates = adw::SwitchRow::builder()
        .title("Tự kiểm tra cập nhật")
        .subtitle("Kiểm tra bản phát hành mới trên GitHub khi khởi động")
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
        .title(format!("Phiên bản hiện tại: v{}", env!("CARGO_PKG_VERSION")))
        .subtitle("Chưa kiểm tra cập nhật")
        .css_classes(["numeric"])
        .build();
    let update_spinner = gtk::Spinner::builder()
        .visible(false)
        .valign(gtk::Align::Center)
        .build();
    let update_check_btn = gtk::Button::builder()
        .label("Kiểm tra cập nhật")
        .valign(gtk::Align::Center)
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
        .label("Cập nhật & Khởi động lại")
        .valign(gtk::Align::Center)
        .css_classes(["suggested-action"])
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
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(12)
        .margin_end(12)
        .css_classes(["caption", "dim-label"])
        .build();
    update_group.add(&sw_auto_updates);
    update_group.add(&update_status_row);
    update_group.add(&update_notes_label);
    settings_page.append(&update_group);

    // Brand Identity / About card inside Settings.
    let about_card = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    about_card.add_css_class("device-hero");
    let about_logo = build_brand_logo(54);
    about_card.append(&about_logo);
    let about_info = gtk::Box::new(gtk::Orientation::Vertical, 4);
    about_info.set_hexpand(true);
    about_info.set_valign(gtk::Align::Center);
    let about_title_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    about_title_row.append(
        &gtk::Label::builder()
            .label("Oplus Ultra")
            .xalign(0.0)
            .css_classes(["title-3"])
            .build(),
    );
    about_info.append(&about_title_row);
    about_info.append(
        &gtk::Label::builder()
            .label("Ứng dụng kết nối thiết bị OPPO / OnePlus trên Linux Wayland")
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build(),
    );
    about_info.append(
        &gtk::Label::builder()
            .label(format!(
                "Phiên bản {} · Tác giả: hb.tungg · GTK4 / Libadwaita",
                env!("CARGO_PKG_VERSION")
            ))
            .xalign(0.0)
            .css_classes(["caption", "dim-label", "numeric"])
            .build(),
    );
    about_card.append(&about_info);
    settings_page.append(&about_card);

    let settings_clamp = adw::Clamp::builder()
        .maximum_size(760)
        .child(&settings_page)
        .build();
    let settings_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&settings_clamp)
        .build();

    // -----------------------------------------------------------------------
    // Tab 3b: Truyền tệp (Dedicated 2-Way PC <-> Phone File Transfer Hub)
    // -----------------------------------------------------------------------
    let transfer_page = gtk::Box::new(gtk::Orientation::Vertical, 16);
    transfer_page.set_valign(gtk::Align::Start);
    transfer_page.set_margin_top(20);
    transfer_page.set_margin_bottom(20);
    transfer_page.set_margin_start(20);
    transfer_page.set_margin_end(20);

    let send_drop_zone = gtk::Box::new(gtk::Orientation::Vertical, 10);
    send_drop_zone.add_css_class("dropzone");
    send_drop_zone.set_halign(gtk::Align::Fill);
    let drop_icon = gtk::Image::from_icon_name("document-send-symbolic");
    drop_icon.set_pixel_size(40);
    send_drop_zone.append(&drop_icon);
    send_drop_zone.append(
        &gtk::Label::builder()
            .label("Kéo thả tệp hoặc thư mục vào đây để gửi sang điện thoại")
            .css_classes(["title-3"])
            .build(),
    );
    send_drop_zone.append(
        &gtk::Label::builder()
            .label("Hỗ trợ mọi trình quản lý tệp Wayland (Nautilus, Dolphin, Thunar...) hoặc chọn trực tiếp bên dưới")
            .css_classes(["caption", "dim-label"])
            .build(),
    );

    let send_btns_row = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .column_spacing(8)
        .row_spacing(8)
        .max_children_per_line(3)
        .halign(gtk::Align::Center)
        .margin_top(6)
        .build();
    let hub_send_file_btn = gtk::Button::builder()
        .label("Chọn tệp")
        .css_classes(["suggested-action", "pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        hub_send_file_btn.connect_clicked(move |btn| {
            let dialog = gtk::FileDialog::builder()
                .title("Chọn tệp để gửi sang điện thoại")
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
        .label("Chọn thư mục")
        .css_classes(["pill"])
        .build();
    {
        let tx = cmd_tx.clone();
        hub_send_dir_btn.connect_clicked(move |btn| {
            let dialog = gtk::FileDialog::builder()
                .title("Chọn thư mục để gửi sang điện thoại")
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
        .label("Gửi ảnh Clipboard")
        .css_classes(["pill"])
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
    hub_tr_head.append(
        &gtk::Label::builder()
            .label("Tiến trình & Lịch sử truyền tệp (2 chiều)")
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["heading"])
            .build(),
    );
    let hub_open_dir_btn = gtk::Button::builder()
        .label("Mở thư mục nhận")
        .css_classes(["flat"])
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
        .css_classes(["boxed-list"])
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

    let brand_text = gtk::Box::new(gtk::Orientation::Vertical, 3);
    brand_text.set_hexpand(true);
    brand_text.append(
        &gtk::Label::builder()
            .label("Oplus Ultra")
            .xalign(0.0)
            .css_classes(["title-4"])
            .build(),
    );
    let sidebar_status_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    sidebar_status_row.set_valign(gtk::Align::Center);
    let sidebar_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    sidebar_dot.set_valign(gtk::Align::Center);
    sidebar_dot.add_css_class("status-dot");
    sidebar_dot.add_css_class("status-dot-offline");
    let sidebar_status = gtk::Label::builder()
        .label("Chưa kết nối")
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["caption", "dim-label", "numeric"])
        .build();
    sidebar_status_row.append(&sidebar_dot);
    sidebar_status_row.append(&sidebar_status);
    brand_text.append(&sidebar_status_row);
    brand_box.append(&brand_text);
    sidebar_box.append(&brand_box);

    let nav_items: [(&str, &str, &str); 6] = [
        ("devices", "phone-symbolic", "Thiết bị"),
        ("cast", "video-display-symbolic", "Chiếu màn hình"),
        ("transfers", "network-transmit-receive-symbolic", "Truyền tệp"),
        ("files", "folder-pictures-symbolic", "Tệp & Ảnh"),
        ("sync", "edit-paste-symbolic", "Đồng bộ"),
        ("settings", "preferences-system-symbolic", "Cài đặt"),
    ];
    let sidebar_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["navigation-sidebar"])
        .vexpand(true)
        .build();
    for (id, icon_name, label) in nav_items {
        let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let icon = gtk::Image::from_icon_name(icon_name);
        icon.set_pixel_size(18);
        let lbl = gtk::Label::builder().label(label).xalign(0.0).build();
        row_box.append(&icon);
        row_box.append(&lbl);
        let row = gtk::ListBoxRow::builder()
            .name(id)
            .child(&row_box)
            .build();
        sidebar_list.append(&row);
    }
    if let Some(first_row) = sidebar_list.row_at_index(0) {
        sidebar_list.select_row(Some(&first_row));
    }

    // Wrap device-dependent tabs in a connection guard stack.
    let cast_guard = wrap_requires_connection(
        &cast_scroll,
        &sidebar_list,
        "Chiếu màn hình cần kết nối điện thoại",
        "Kết nối điện thoại ở mục Thiết bị để chiếu màn hình.",
    );
    let transfers_guard = wrap_requires_connection(
        &transfer_scroll,
        &sidebar_list,
        "Truyền tệp cần kết nối điện thoại",
        "Kết nối điện thoại ở mục Thiết bị để gửi và nhận tệp 2 chiều.",
    );
    let files_guard = wrap_requires_connection(
        &file_browser.root,
        &sidebar_list,
        "Duyệt Tệp & Ảnh cần kết nối điện thoại",
        "Kết nối điện thoại ở mục Thiết bị để xem album ảnh và tệp tin.",
    );
    let sync_guard = wrap_requires_connection(
        &sync_scroll,
        &sidebar_list,
        "Clipboard & Thông báo cần kết nối điện thoại",
        "Kết nối điện thoại ở mục Thiết bị để đồng bộ Clipboard và thông báo.",
    );
    let guarded_stacks = vec![
        cast_guard.clone(),
        transfers_guard.clone(),
        files_guard.clone(),
        sync_guard.clone(),
    ];

    // Add all 6 pages to content stack.
    stack.add_named(&devices_scroll, Some("devices"));
    stack.add_named(&cast_guard, Some("cast"));
    stack.add_named(&transfers_guard, Some("transfers"));
    stack.add_named(&files_guard, Some("files"));
    stack.add_named(&sync_guard, Some("sync"));
    stack.add_named(&settings_scroll, Some("settings"));
    stack.set_visible_child_name("devices");
    {
        let st = stack.clone();
        let ht = header_title.clone();
        let fb = Rc::clone(&file_browser);
        let tx = fb_tx.clone();
        sidebar_list.connect_row_selected(move |_, row_opt| {
            if let Some(row) = row_opt {
                let id = row.widget_name();
                st.set_visible_child_name(id.as_str());
                let title = match id.as_str() {
                    "devices" => "Thiết bị",
                    "cast" => "Chiếu màn hình",
                    "transfers" => "Truyền tệp",
                    "files" => "Tệp & Ảnh",
                    "sync" => "Clipboard & Thông báo",
                    "settings" => "Cài đặt",
                    _ => "Oplus Ultra",
                };
                ht.set_label(title);
                if id.as_str() == "files" {
                    fb.ensure_initial_load(&tx);
                }
            }
        });
    }
    sidebar_box.append(&sidebar_list);

    let version_mark = gtk::Label::builder()
        .label(format!("v{}", env!("CARGO_PKG_VERSION")))
        .xalign(0.0)
        .margin_start(16)
        .margin_end(16)
        .margin_bottom(12)
        .css_classes(["caption", "dim-label", "numeric"])
        .build();
    sidebar_box.append(&version_mark);

    let main_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    main_box.set_hexpand(true);
    main_box.append(&pair_card);
    main_box.append(&update_banner);
    main_box.append(&stack);

    let right_toolbar_view = adw::ToolbarView::new();
    right_toolbar_view.add_top_bar(&header);
    right_toolbar_view.set_content(Some(&main_box));
    right_toolbar_view.set_hexpand(true);

    // Responsive AdwOverlaySplitView: docks sidebar when wide, collapses to slide-over drawer when narrow.
    let split_view = adw::OverlaySplitView::builder()
        .sidebar(&sidebar_box)
        .content(&right_toolbar_view)
        .min_sidebar_width(210.0)
        .max_sidebar_width(240.0)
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

    // Window-wide multi-format Drag & Drop target (FileList, gio::File, text/uri-list).
    attach_multi_format_drop(&toast_overlay, cmd_tx.clone(), false);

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
        qa_cast_btn.connect_clicked(move |_| oc());
    }
    {
        let sb = sidebar_list.clone();
        qa_transfer_btn.connect_clicked(move |_| {
            if let Some(r) = sb.row_at_index(2) {
                sb.select_row(Some(&r));
            }
        });
    }
    {
        let sb = sidebar_list.clone();
        qa_files_btn.connect_clicked(move |_| {
            if let Some(r) = sb.row_at_index(3) {
                sb.select_row(Some(&r));
            }
        });
    }
    {
        let sb = sidebar_list.clone();
        qa_sync_btn.connect_clicked(move |_| {
            if let Some(r) = sb.row_at_index(4) {
                sb.select_row(Some(&r));
            }
        });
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
                        conn_pill.set_label(&if dev.connect_type.eq_ignore_ascii_case("usb") {
                            "USB".to_string()
                        } else {
                            "Wi-Fi LAN".to_string()
                        });
                        conn_pill.set_visible(true);
                        let chg = if dev.is_charging { "Đang sạc " } else { "Pin " };
                        battery_pill.set_label(&format!("{chg}{}%", dev.battery));
                        battery_pill.set_visible(true);
                        hero_avatar.add_css_class("device-avatar-online");
                        status_pill_label.set_label("Đã kết nối");
                        status_pill.remove_css_class("status-offline");
                        status_pill.add_css_class("status-ready");
                        status_dot.remove_css_class("status-dot-offline");
                        status_dot.add_css_class("status-dot-online");
                        sidebar_status.set_label(&format!("{name} · {}%", dev.battery));
                        sidebar_status.remove_css_class("dim-label");
                        sidebar_status.add_css_class("sidebar-connected");
                        sidebar_dot.remove_css_class("status-dot-offline");
                        sidebar_dot.add_css_class("status-dot-online");
                        disconnect_btn.set_visible(true);
                        quick_actions_row.set_visible(true);
                        cast_start_btn.set_sensitive(true);
                    } else {
                        hero_title.set_label("Sẵn sàng kết nối");
                        match &status {
                            Ok(st) => {
                                hero_subtitle.set_label(&format!(
                                    "Dịch vụ nền v{} đang hoạt động — Chọn thiết bị bên dưới để kết nối",
                                    st.daemon_version
                                ));
                            }
                            Err(e) => {
                                hero_subtitle.set_label(&format!("Đang kết nối dịch vụ nền: {e}"));
                            }
                        }
                        conn_pill.set_visible(false);
                        battery_pill.set_visible(false);
                        hero_avatar.remove_css_class("device-avatar-online");
                        status_pill_label.set_label("Ngoại tuyến");
                        status_pill.remove_css_class("status-ready");
                        status_pill.add_css_class("status-offline");
                        status_dot.remove_css_class("status-dot-online");
                        status_dot.add_css_class("status-dot-offline");
                        sidebar_status.set_label("Chưa kết nối");
                        sidebar_status.remove_css_class("sidebar-connected");
                        sidebar_status.add_css_class("dim-label");
                        sidebar_dot.remove_css_class("status-dot-online");
                        sidebar_dot.add_css_class("status-dot-offline");
                        disconnect_btn.set_visible(false);
                        quick_actions_row.set_visible(false);
                        cast_start_btn.set_sensitive(false);
                    }

                    // Rebuild devices list only when changed.
                    let mut sig = String::new();
                    for d in &devices {
                        sig.push_str(&format!(
                            "D:{}|{}|{}|{};",
                            d.device_id,
                            d.device_name,
                            d.is_connected,
                            d.ip_address.as_deref().unwrap_or("")
                        ));
                    }
                    for d in &discovered {
                        sig.push_str(&format!(
                            "N:{}|{}|{}|{};",
                            d.device_id, d.device_name, d.ip_address, d.port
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
                            let safe_t = glib::markup_escape_text(title);
                            let safe_s = glib::markup_escape_text(&sub);
                            let row = adw::ActionRow::builder()
                                .title(safe_t.as_str())
                                .subtitle(safe_s.as_str())
                                .build();
                            let row_ic = build_device_row_icon();
                            row.add_prefix(&row_ic);
                            if d.is_connected {
                                let badge = gtk::Label::builder()
                                    .label("Đang kết nối")
                                    .valign(gtk::Align::Center)
                                    .css_classes(["status-pill", "status-ready"])
                                    .build();
                                row.add_suffix(&badge);
                            } else if let Some(ip) = d.ip_address.clone() {
                                let btn = gtk::Button::builder()
                                    .label("Kết nối")
                                    .valign(gtk::Align::Center)
                                    .css_classes(["suggested-action", "pill"])
                                    .build();
                                let tx = cmd_tx_poll.clone();
                                let did = d.device_id.clone();
                                btn.connect_clicked(move |_| {
                                    let _ = tx.send(AppCmd::Connect {
                                        ip: ip.clone(),
                                        device_id: did.clone(),
                                        port: None,
                                    });
                                });
                                row.add_suffix(&btn);
                            }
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
                            let safe_t = glib::markup_escape_text(&d.device_name);
                            let safe_s = glib::markup_escape_text(&format!(
                                "{}:{} · {conn_kind}",
                                d.ip_address, d.port
                            ));
                            let row = adw::ActionRow::builder()
                                .title(safe_t.as_str())
                                .subtitle(safe_s.as_str())
                                .build();
                            let row_ic = build_device_row_icon();
                            row.add_prefix(&row_ic);
                            let btn = gtk::Button::builder()
                                .label("Kết nối")
                                .valign(gtk::Align::Center)
                                .css_classes(["suggested-action", "pill"])
                                .build();
                            let tx = cmd_tx_poll.clone();
                            let ip = d.ip_address.clone();
                            let did = d.device_id.clone();
                            let port = Some(d.port);
                            btn.connect_clicked(move |_| {
                                let _ = tx.send(AppCmd::Connect {
                                    ip: ip.clone(),
                                    device_id: did.clone(),
                                    port,
                                });
                            });
                            row.add_suffix(&btn);
                            devices_list.append(&row);
                        }
                        if devices_list.first_child().is_none() {
                            devices_list.append(
                                &adw::ActionRow::builder()
                                    .title("Chưa tìm thấy thiết bị OPPO / OnePlus nào")
                                    .subtitle("Đảm bảo điện thoại cùng mạng Wi-Fi hoặc đã cắm USB, sau đó bấm Quét lại.")
                                    .build(),
                            );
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
                                    .title("Chưa có lịch sử Clipboard")
                                    .subtitle("Nội dung copy giữa điện thoại và PC sẽ hiện ở đây")
                                    .build(),
                            );
                        } else {
                            for c in clipboard.iter().rev().take(30) {
                                let preview: String = c.content.chars().take(120).collect();
                                let src = if c.source == "remote" {
                                    c.device_name.as_deref().unwrap_or("Điện thoại")
                                } else {
                                    "Máy tính (PC)"
                                };
                                let safe_t = glib::markup_escape_text(&preview.replace('\n', " "));
                                let safe_s = glib::markup_escape_text(&format!(
                                    "{src}  •  {} ký tự",
                                    c.content.chars().count()
                                ));
                                let row = adw::ActionRow::builder()
                                    .title(safe_t.as_str())
                                    .subtitle(safe_s.as_str())
                                    .build();
                                let copy_btn = gtk::Button::from_icon_name("edit-copy-symbolic");
                                copy_btn.set_tooltip_text(Some("Sao chép lại"));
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
                                    .title("Chưa có thông báo nào từ điện thoại")
                                    .subtitle("Thông báo mới trên điện thoại sẽ đồng bộ sang đây và lên D-Bus")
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
                    pair_label.set_label(&format!(
                        "Yêu cầu kết nối từ {device_name} ({device_address})"
                    ));
                    *pending_approval.borrow_mut() = Some(PendingApproval {
                        device_address,
                        connection_id,
                    });
                    pair_card.set_visible(true);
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
                            toast_overlay.add_toast(adw::Toast::new(&format!(
                                "Lỗi tải danh sách: {e}"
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
                    toast_overlay.add_toast(adw::Toast::new(&format!(
                        "Đã đổi thư mục tải về: {dir}"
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
                        "checking" => "Đang kiểm tra bản phát hành trên GitHub...".to_string(),
                        "available" => format!(
                            "Có phiên bản mới v{} (đang dùng v{})",
                            upd.latest_version.as_deref().unwrap_or("?"),
                            upd.current_version
                        ),
                        "up_to_date" => format!("Bạn đang dùng bản mới nhất (v{})", upd.current_version),
                        "downloading" => format!("Đang tải gói cập nhật... ({}%)", upd.progress),
                        "verifying" => "Đang xác minh toàn vẹn SHA-256...".to_string(),
                        "installing" => "Đang thay thế tệp thực thi...".to_string(),
                        "restarting" => "Cập nhật hoàn tất. Đang khởi động lại dịch vụ...".to_string(),
                        "manual_required" => upd
                            .message
                            .clone()
                            .unwrap_or_else(|| "Vui lòng cập nhật thủ công từ GitHub Releases.".to_string()),
                        "error" => upd
                            .message
                            .clone()
                            .unwrap_or_else(|| "Không thể kiểm tra cập nhật.".to_string()),
                        _ => format!("Phiên bản v{}", upd.current_version),
                    };
                    update_status_row.set_subtitle(&glib::markup_escape_text(&subtitle_raw));

                    let can_apply = upd.state == "available" && upd.install_mode == "user_local";
                    update_apply_btn.set_visible(can_apply);
                    update_apply_btn.set_sensitive(can_apply);

                    if upd.state == "available" {
                        let ver = upd.latest_version.as_deref().unwrap_or("mới");
                        update_banner_label.set_label(&format!(
                            "Có phiên bản Oplus Ultra v{ver} mới trên GitHub"
                        ));
                        update_banner_btn.set_visible(upd.install_mode == "user_local");
                        update_banner.set_visible(true);
                    } else {
                        update_banner.set_visible(false);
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
                        toast_overlay.add_toast(adw::Toast::new(&format!("Cập nhật: {msg}")));
                    } else if upd.state == "restarting" {
                        toast_overlay.add_toast(adw::Toast::new(
                            "Cập nhật hoàn tất. Mở lại ứng dụng để dùng phiên bản mới.",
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
                                let _ = tx.send(AppEvt::Toast(format!(
                                    "Đang kết nối tới {ip}..."
                                )));
                            }
                            Err(e) => {
                                let _ = tx.send(AppEvt::Toast(format!("Lỗi kết nối: {e:#}")));
                            }
                        }
                    });
                }
                AppCmd::Disconnect { device_id } => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        match client.disconnect_device(&device_id).await {
                            Ok(()) => {
                                let _ = tx.send(AppEvt::Toast("Đã ngắt kết nối".into()));
                            }
                            Err(e) => {
                                let _ = tx.send(AppEvt::Toast(format!("Lỗi ngắt kết nối: {e:#}")));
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
                        let _ = tx.send(AppEvt::Toast("Đã chấp nhận kết nối".into()));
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
                            let _ = tx.send(AppEvt::Toast(format!(
                                "Đang tải {n} tệp từ điện thoại..."
                            )));
                            match client.download_remote_files(&device_id, &items).await {
                                Ok(_) => {
                                    let _ = tx.send(AppEvt::Toast(format!(
                                        "Đã đưa {n} tệp vào hàng đợi tải về"
                                    )));
                                }
                                Err(e) => {
                                    let _ = tx.send(AppEvt::Toast(format!("Lỗi tải tệp: {e:#}")));
                                }
                            }
                        });
                    }
                    BrowserCommand::OpenLiveEdit { device_id, item } => {
                        let tx = evt_tx.clone();
                        let name = item.name.clone();
                        TOKIO_RT.spawn(async move {
                            let _ = tx.send(AppEvt::Toast(format!("Đang mở {name}...")));
                            match client.open_remote_file(&device_id, &item).await {
                                Ok(_) => {}
                                Err(e) => {
                                    let _ = tx.send(AppEvt::Toast(format!(
                                        "Không mở được {name}: {e:#}"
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
                                        "Đã sao chép ảnh vào Clipboard Wayland".into(),
                                    ));
                                }
                                Err(e) => {
                                    let _ = tx.send(AppEvt::Toast(format!(
                                        "Lỗi sao chép ảnh: {e:#}"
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
                                    "Chưa có điện thoại nào kết nối để gửi tệp".into(),
                                ));
                                return;
                            };
                            let n = paths.len();
                            match client.send_files(&dev.device_id, &paths, false).await {
                                Ok(_) => {
                                    let _ = tx.send(AppEvt::Toast(format!(
                                        "Đang gửi {n} tệp sang {}",
                                        dev.device_name
                                    )));
                                }
                                Err(e) => {
                                    let _ = tx.send(AppEvt::Toast(format!("Lỗi gửi tệp: {e:#}")));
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
                            let _ = tx.send(AppEvt::Toast("Đã sao chép vào Clipboard".into()));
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
                            let _ = tx.send(AppEvt::Toast("Chưa kết nối điện thoại".into()));
                            return;
                        };
                        let img_res = tokio::task::spawn_blocking(read_wayland_clipboard_png)
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()));
                        match img_res {
                            Ok(path) => match client.send_files(&dev.device_id, &[path], true).await
                            {
                                Ok(_) => {
                                    let _ = tx.send(AppEvt::Toast(format!(
                                        "Đang gửi ảnh Clipboard sang {}",
                                        dev.device_name
                                    )));
                                }
                                Err(e) => {
                                    let _ = tx.send(AppEvt::Toast(format!(
                                        "Lỗi gửi ảnh Clipboard: {e:#}"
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
                                let _ = tx.send(AppEvt::Toast(format!(
                                    "Lỗi đổi thư mục tải: {e:#}"
                                )));
                            }
                        }
                    });
                }
                AppCmd::SetAutoConnect(enabled) => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        if let Err(e) = client.set_auto_connect(enabled).await {
                            let _ = tx.send(AppEvt::Toast(format!(
                                "Không thể lưu cài đặt tự kết nối: {e:#}"
                            )));
                        }
                    });
                }
                AppCmd::SetAutoCheckUpdates(enabled) => {
                    let tx = evt_tx.clone();
                    TOKIO_RT.spawn(async move {
                        if let Err(e) = client.set_auto_check_updates(enabled).await {
                            let _ = tx.send(AppEvt::Toast(format!(
                                "Không thể lưu cài đặt cập nhật: {e:#}"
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
                                let _ = tx.send(AppEvt::Toast(format!(
                                    "Kiểm tra cập nhật thất bại: {e:#}"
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
                                let _ = tx.send(AppEvt::Toast(format!(
                                    "Cập nhật thất bại: {e:#}"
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
                                .unwrap_or("Thiết bị OPPO")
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
    .map_err(|_| "Clipboard hiện không có ảnh PNG nào".to_string())?;
    let mut buf = Vec::new();
    pipe.read_to_end(&mut buf)
        .map_err(|e| format!("Không đọc được ảnh Clipboard: {e}"))?;
    if buf.is_empty() {
        return Err("Ảnh Clipboard rỗng".to_string());
    }
    let path = std::env::temp_dir().join(format!("oplus-clip-{}.png", uuid::Uuid::new_v4()));
    std::fs::write(&path, &buf).map_err(|e| format!("Không lưu được ảnh tạm: {e}"))?;
    Ok(path)
}

const BRAND_LOGO_SVG: &[u8] = include_bytes!("../../../assets/icons/io.github.hbtungg.OplusUltra.svg");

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

fn build_quick_tile(icon_name: &str, title: &str, subtitle: &str) -> gtk::Button {
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
    vbox.set_halign(gtk::Align::Start);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(22);
    icon.set_halign(gtk::Align::Start);
    let lbl = gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .css_classes(["heading"])
        .build();
    let sub = gtk::Label::builder()
        .label(subtitle)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["caption", "dim-label"])
        .build();
    vbox.append(&icon);
    vbox.append(&lbl);
    vbox.append(&sub);

    let btn = gtk::Button::builder().child(&vbox).build();
    btn.add_css_class("quick-tile");
    btn
}

fn build_device_row_icon() -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
    b.add_css_class("device-row-icon");
    b.set_size_request(36, 36);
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

fn wrap_requires_connection<W: IsA<gtk::Widget>>(
    content: &W,
    sidebar_list: &gtk::ListBox,
    title: &str,
    description: &str,
) -> gtk::Stack {
    let guard_stack = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .transition_duration(120)
        .hexpand(true)
        .vexpand(true)
        .build();

    let go_btn = gtk::Button::builder()
        .label("Mở mục Thiết bị")
        .halign(gtk::Align::Center)
        .css_classes(["suggested-action", "pill"])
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
    guard_stack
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
                .title("Chưa có lượt truyền tệp nào")
                .subtitle("Kéo thả tệp vào khung phía trên hoặc tải tệp từ tab Tệp & Ảnh")
                .build(),
        );
        return;
    }
    for t in transfers.iter().take(25) {
        let dir = if t.direction == "outgoing" {
            "PC → ĐT"
        } else {
            "ĐT → PC"
        };
        let name = t
            .files
            .first()
            .cloned()
            .unwrap_or_else(|| "Tệp".to_string());
        let extra = if t.files.len() > 1 {
            format!(" (+{} tệp)", t.files.len() - 1)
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
            "waiting" => "Đang chờ",
            "sending" => "Đang gửi",
            "receiving" => "Đang nhận",
            "done" => "Hoàn tất",
            "cancelled" => "Đã hủy",
            _ => "Lỗi",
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
            cancel_btn.set_tooltip_text(Some("Hủy truyền tệp"));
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
