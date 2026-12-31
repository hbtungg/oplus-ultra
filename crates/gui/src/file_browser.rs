//! Full-featured GTK4 + Libadwaita Photo Gallery & File Transfer Browser backed by
//! `oplus_ultra_daemon`'s proven `file_share` engine:
//! - Square-tile Photo Gallery Grid (`160×160px`) + List view toggle
//! - Multi-select checkboxes + Batch Download toolbar
//! - Categories: Album, Ảnh, Video, Âm thanh, Tài liệu, APK, Bộ nhớ + Search bar
//! - Single-click open (Live-Edit auto-sync / xdg-open), right-click `GtkPopoverMenu`
//! - Upload Files / Folders + Drag & Drop anywhere + Live Transfer Progress panel

use crate::i18n;
use adw::prelude::*;
use gtk4 as gtk;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;
use oplus_ultra_daemon::file_share::browse::{BrowseRequest, RemoteDownloadItem, RemoteFileItem};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc as std_mpsc;

const TILE_MIN_SIZE: i32 = 128;
const CATEGORY_KEYS: [&str; 7] = [
    "files.cat_albums",
    "files.cat_recent",
    "files.cat_video",
    "files.cat_docs",
    "files.cat_audio",
    "files.cat_downloads",
    "files.cat_storage",
];

#[derive(Debug, Clone)]
pub enum BrowserCommand {
    Browse {
        req: BrowseRequest,
        title: String,
        storage_path: Option<String>,
        is_album_list: bool,
        append: bool,
    },
    FetchThumbnail {
        device_id: String,
        file_id: Option<String>,
        file_path: String,
    },
    Download {
        device_id: String,
        items: Vec<RemoteDownloadItem>,
    },
    OpenLiveEdit {
        device_id: String,
        item: RemoteDownloadItem,
    },
    CopyImage {
        device_id: String,
        item: RemoteDownloadItem,
    },
    UploadPaths {
        paths: Vec<PathBuf>,
    },
    CancelTransfer {
        task_id: String,
    },
    OpenDownloadDir,
}

#[derive(Clone)]
struct PagingState {
    req: BrowseRequest,
    title: String,
    storage_path: Option<String>,
    is_album_list: bool,
}

#[derive(Clone)]
pub struct DecodedThumb {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl DecodedThumb {
    fn to_texture(&self) -> gdk::MemoryTexture {
        let stride = (self.width as usize) * 4;
        let bytes = glib::Bytes::from(&self.rgba);
        gdk::MemoryTexture::new(
            self.width as i32,
            self.height as i32,
            gdk::MemoryFormat::R8g8b8a8,
            &bytes,
            stride,
        )
    }
}

#[derive(Clone)]
enum ThumbTarget {
    GalleryTile {
        picture: gtk::Picture,
        placeholder: gtk::Image,
    },
    ListImage(gtk::Image),
}

impl ThumbTarget {
    fn apply_thumb(&self, thumb: &DecodedThumb) {
        let tex = thumb.to_texture();
        match self {
            ThumbTarget::GalleryTile {
                picture,
                placeholder,
            } => {
                picture.set_paintable(Some(&tex));
                placeholder.set_visible(false);
            }
            ThumbTarget::ListImage(img) => {
                img.set_paintable(Some(&tex));
            }
        }
    }
}

pub struct FileBrowserView {
    pub root: gtk::Box,
    active_device_id: Rc<RefCell<Option<String>>>,
    section_label: gtk::Label,
    up_btn: gtk::Button,
    back_albums_btn: gtk::Button,
    view_toggle: gtk::ToggleButton,
    search_entry: gtk::SearchEntry,
    btn_clear_sel: gtk::Button,
    btn_batch_dl: gtk::Button,
    load_more_btn: gtk::Button,
    selection_bar: gtk::Box,
    selection_label: gtk::Label,
    view_stack: gtk::Stack,
    loading_spinner: gtk::Spinner,
    loading_label: gtk::Label,
    empty_page: adw::StatusPage,
    category_buttons: Rc<RefCell<Vec<gtk::Button>>>,
    seg_pill: Rc<crate::motion::SlidingSegmentedPill>,
    has_loaded_once: Rc<RefCell<bool>>,
    grid_box: gtk::FlowBox,
    list_box: gtk::ListBox,
    shared_menu: gio::Menu,
    shared_popover: gtk::PopoverMenu,
    copy_action: gio::SimpleAction,
    context_item: Rc<RefCell<Option<RemoteFileItem>>>,
    is_grid: Rc<RefCell<bool>>,
    is_album_list: Rc<RefCell<bool>>,
    current_storage_path: Rc<RefCell<Option<String>>>,
    paging_state: Rc<RefCell<Option<PagingState>>>,
    loaded_items: Rc<RefCell<Vec<RemoteFileItem>>>,
    selected_paths: Rc<RefCell<HashSet<String>>>,
    thumb_cache: Rc<RefCell<HashMap<String, DecodedThumb>>>,
    thumb_widgets: Rc<RefCell<HashMap<String, Vec<ThumbTarget>>>>,
}

impl FileBrowserView {
    pub fn new(cmd_tx: &std_mpsc::Sender<BrowserCommand>) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
        root.set_margin_top(16);
        root.set_margin_bottom(16);
        root.set_margin_start(16);
        root.set_margin_end(16);

        let active_device_id: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let paging_state: Rc<RefCell<Option<PagingState>>> = Rc::new(RefCell::new(None));
        let loaded_items: Rc<RefCell<Vec<RemoteFileItem>>> = Rc::new(RefCell::new(Vec::new()));
        let selected_paths: Rc<RefCell<HashSet<String>>> = Rc::new(RefCell::new(HashSet::new()));
        let current_storage_path: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let context_item: Rc<RefCell<Option<RemoteFileItem>>> = Rc::new(RefCell::new(None));
        let is_grid = Rc::new(RefCell::new(true));
        let is_album_list = Rc::new(RefCell::new(false));

        // 1. Sleek single-row segmented category bar with spring SlidingSegmentedPill + Grid/List toggle.
        let nav_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        nav_bar.set_valign(gtk::Align::Center);
        nav_bar.set_vexpand(false);
        let seg_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        seg_bar.set_halign(gtk::Align::Start);
        seg_bar.set_vexpand(false);
        let seg_pill = crate::motion::SlidingSegmentedPill::new_segmented();
        let seg_overlay = gtk::Overlay::new();
        seg_overlay.add_css_class("seg-bar");
        seg_overlay.set_halign(gtk::Align::Start);
        seg_overlay.set_valign(gtk::Align::Center);
        seg_overlay.set_vexpand(false);
        seg_overlay.set_child(Some(&seg_pill.canvas));
        seg_overlay.add_overlay(&seg_bar);
        seg_overlay.set_measure_overlay(&seg_bar, true);
        seg_pill.bind_overlay(&seg_overlay);

        let categories: [(&str, &str, Option<i64>, Option<&str>); 7] = [
            (CATEGORY_KEYS[0], "albums", None, None),
            (CATEGORY_KEYS[1], "category", Some(2048), None),
            (CATEGORY_KEYS[2], "category", Some(4), None),
            (CATEGORY_KEYS[3], "category", Some(3), None),
            (CATEGORY_KEYS[4], "category", Some(2), None),
            (CATEGORY_KEYS[5], "category", Some(64), None),
            (CATEGORY_KEYS[6], "path", None, Some("/storage/emulated/0")),
        ];

        let category_buttons: Rc<RefCell<Vec<gtk::Button>>> = Rc::new(RefCell::new(Vec::new()));
        let has_loaded_once = Rc::new(RefCell::new(false));

        // Pre-create loading page + stack so category clicks can show spinner immediately (0ms).
        let loading_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        loading_box.set_halign(gtk::Align::Center);
        loading_box.set_valign(gtk::Align::Center);
        let loading_spinner = gtk::Spinner::builder()
            .width_request(36)
            .height_request(36)
            .build();
        let loading_label = gtk::Label::builder()
            .label(i18n::tr("files.loading_default"))
            .css_classes(["m3-body-md", "m3-on-surface-variant"])
            .build();
        loading_box.append(&loading_spinner);
        loading_box.append(&loading_label);

        let view_stack = gtk::Stack::new();
        view_stack.add_named(&loading_box, Some("loading"));

        for (idx, (label_key, mode, cat, path)) in categories.iter().enumerate() {
            let btn = gtk::Button::with_label(i18n::tr(label_key));
            btn.add_css_class("seg-btn");
            category_buttons.borrow_mut().push(btn.clone());
            let tx = cmd_tx.clone();
            let dev = Rc::clone(&active_device_id);
            let ps = Rc::clone(&paging_state);
            let btns = Rc::clone(&category_buttons);
            let pill_ref = Rc::clone(&seg_pill);
            let vs = view_stack.clone();
            let lsp = loading_spinner.clone();
            let llbl = loading_label.clone();
            let loaded_flag = Rc::clone(&has_loaded_once);
            let lbl_key = *label_key;
            let m = (*mode).to_string();
            let cat_val = *cat;
            let p_opt = path.map(str::to_string);
            btn.connect_clicked(move |clicked_btn| {
                for (i, b) in btns.borrow().iter().enumerate() {
                    if i == idx {
                        b.add_css_class("seg-pill-active");
                    } else {
                        b.remove_css_class("seg-pill-active");
                    }
                }
                pill_ref.move_to(clicked_btn, true);
                let Some(did) = dev.borrow().clone() else {
                    return;
                };
                let lbl = i18n::tr(lbl_key).to_string();
                *loaded_flag.borrow_mut() = true;
                llbl.set_label(&i18n::tr_fmt("files.loading_cat", &[("name", &lbl)]));
                lsp.start();
                vs.set_visible_child_name("loading");

                let req = BrowseRequest {
                    device_id: did,
                    mode: m.clone(),
                    path: p_opt.clone(),
                    category: cat_val,
                    pkg_name: None,
                    bucket_key: None,
                    query: None,
                    is_album: m == "albums",
                    page_no: 1,
                    page_size: 80,
                };
                let is_alb = m == "albums";
                *ps.borrow_mut() = Some(PagingState {
                    req: req.clone(),
                    title: lbl.clone(),
                    storage_path: p_opt.clone(),
                    is_album_list: is_alb,
                });
                let _ = tx.send(BrowserCommand::Browse {
                    req,
                    title: lbl.clone(),
                    storage_path: p_opt.clone(),
                    is_album_list: is_alb,
                    append: false,
                });
            });
            seg_bar.append(&btn);
        }
        let seg_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .hexpand(true)
            .vexpand(false)
            .child(&seg_overlay)
            .build();
        nav_bar.append(&seg_scroll);

        let view_toggle = gtk::ToggleButton::builder()
            .icon_name("view-list-symbolic")
            .tooltip_text(i18n::tr("files.view_toggle_tooltip"))
            .valign(gtk::Align::Center)
            .css_classes(["m3-icon-toggle-btn"])
            .build();
        nav_bar.append(&view_toggle);
        root.append(&nav_bar);

        // 2. Search bar + Breadcrumb row.
        let header_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let up_btn = gtk::Button::from_icon_name("go-up-symbolic");
        up_btn.add_css_class("m3-icon-tonal-btn");
        up_btn.set_tooltip_text(Some(i18n::tr("files.up_tooltip")));
        up_btn.set_visible(false);
        let back_albums_btn = gtk::Button::builder()
            .icon_name("go-previous-symbolic")
            .tooltip_text(i18n::tr("files.back_albums_tooltip"))
            .visible(false)
            .css_classes(["m3-icon-tonal-btn"])
            .build();
        {
            let tx = cmd_tx.clone();
            let dev = Rc::clone(&active_device_id);
            let ps = Rc::clone(&paging_state);
            back_albums_btn.connect_clicked(move |_| {
                let Some(did) = dev.borrow().clone() else {
                    return;
                };
                let albums_title = i18n::tr("files.cat_albums").to_string();
                let req = BrowseRequest {
                    device_id: did,
                    mode: "albums".into(),
                    path: None,
                    category: None,
                    pkg_name: None,
                    bucket_key: None,
                    query: None,
                    is_album: true,
                    page_no: 1,
                    page_size: 80,
                };
                *ps.borrow_mut() = Some(PagingState {
                    req: req.clone(),
                    title: albums_title.clone(),
                    storage_path: None,
                    is_album_list: true,
                });
                let _ = tx.send(BrowserCommand::Browse {
                    req,
                    title: albums_title,
                    storage_path: None,
                    is_album_list: true,
                    append: false,
                });
            });
        }
        let section_label = gtk::Label::builder()
            .label(i18n::tr("files.section_hint"))
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["m3-title-md", "m3-numeric"])
            .build();
        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text(i18n::tr("files.search_placeholder"))
            .width_chars(14)
            .max_width_chars(24)
            .css_classes(["m3-search-entry"])
            .build();
        {
            let tx = cmd_tx.clone();
            let dev = Rc::clone(&active_device_id);
            let ps = Rc::clone(&paging_state);
            search_entry.connect_activate(move |entry| {
                let q = entry.text().trim().to_string();
                let Some(did) = dev.borrow().clone() else {
                    return;
                };
                if q.is_empty() {
                    return;
                }
                let req = BrowseRequest {
                    device_id: did,
                    mode: "search".into(),
                    path: None,
                    category: None,
                    pkg_name: None,
                    bucket_key: None,
                    query: Some(q.clone()),
                    is_album: false,
                    page_no: 1,
                    page_size: 80,
                };
                let title = i18n::tr_fmt("files.search_title", &[("query", &q)]);
                *ps.borrow_mut() = Some(PagingState {
                    req: req.clone(),
                    title: title.clone(),
                    storage_path: None,
                    is_album_list: false,
                });
                let _ = tx.send(BrowserCommand::Browse {
                    req,
                    title,
                    storage_path: None,
                    is_album_list: false,
                    append: false,
                });
            });
        }
        header_row.append(&up_btn);
        header_row.append(&back_albums_btn);
        header_row.append(&section_label);
        header_row.append(&search_entry);
        root.append(&header_row);

        // 3. Multi-select Batch Download toolbar (auto-shows when >=1 item is checked).
        let selection_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        selection_bar.add_css_class("info-banner");
        selection_bar.set_visible(false);
        let selection_label = gtk::Label::builder()
            .label(i18n::tr_fmt("files.selected_count", &[("count", "0")]))
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["m3-title-sm", "m3-numeric"])
            .build();
        let btn_clear_sel = gtk::Button::builder()
            .label(i18n::tr("files.clear_selection"))
            .css_classes(["m3-ghost-pill"])
            .build();
        let btn_batch_dl = gtk::Button::builder()
            .label(i18n::tr("files.download_all"))
            .css_classes(["m3-filled-btn", "pill"])
            .build();
        selection_bar.append(&selection_label);
        selection_bar.append(&btn_clear_sel);
        selection_bar.append(&btn_batch_dl);
        root.append(&selection_bar);

        // 4. Responsive Square Photo Gallery Grid (cleanly packs 3..8 columns on resize).
        let grid_box = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .column_spacing(14)
            .row_spacing(16)
            .min_children_per_line(3)
            .max_children_per_line(8)
            .homogeneous(true)
            .halign(gtk::Align::Fill)
            .valign(gtk::Align::Start)
            .css_classes(["gallery-grid"])
            .build();

        let list_box = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["m3-segmented-list"])
            .build();

        let empty_page = adw::StatusPage::builder()
            .icon_name("folder-pictures-symbolic")
            .title(i18n::tr("files.empty_initial_title"))
            .description(i18n::tr("files.empty_initial_desc"))
            .build();

        view_stack.add_named(&grid_box, Some("grid"));
        view_stack.add_named(&list_box, Some("list"));
        view_stack.add_named(&empty_page, Some("empty"));
        view_stack.set_visible_child_name("empty");

        let browser_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .min_content_height(260)
            .child(&view_stack)
            .build();
        root.append(&browser_scroll);

        let load_more_btn = gtk::Button::builder()
            .label(i18n::tr("files.load_more"))
            .halign(gtk::Align::Center)
            .visible(false)
            .css_classes(["m3-tonal-btn", "pill"])
            .build();
        {
            let tx = cmd_tx.clone();
            let ps = Rc::clone(&paging_state);
            load_more_btn.connect_clicked(move |_| {
                let next = {
                    let mut guard = ps.borrow_mut();
                    if let Some(st) = guard.as_mut() {
                        st.req.page_no = st.req.page_no.saturating_add(1);
                        Some(st.clone())
                    } else {
                        None
                    }
                };
                if let Some(st) = next {
                    let _ = tx.send(BrowserCommand::Browse {
                        req: st.req,
                        title: st.title,
                        storage_path: st.storage_path,
                        is_album_list: st.is_album_list,
                        append: true,
                    });
                }
            });
        }
        root.append(&load_more_btn);

        // Drag & Drop files/folders directly onto the entire File Browser tab.
        let drop_target = gtk::DropTarget::builder()
            .actions(gdk::DragAction::COPY)
            .build();
        drop_target.set_types(&[
            gdk::FileList::static_type(),
            gio::File::static_type(),
            String::static_type(),
        ]);
        {
            let tx = cmd_tx.clone();
            drop_target.connect_drop(move |_, value, _, _| {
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
                    let _ = tx.send(BrowserCommand::UploadPaths { paths });
                    return true;
                }
                false
            });
        }
        root.add_controller(drop_target);

        // Single shared right-click GtkPopoverMenu.
        let shared_menu = gio::Menu::new();
        shared_menu.append(Some(i18n::tr("files.menu_open")), Some("fb.open"));
        shared_menu.append(Some(i18n::tr("files.menu_copy_image")), Some("fb.copy"));
        shared_menu.append(Some(i18n::tr("files.menu_download")), Some("fb.download"));

        let shared_group = gio::SimpleActionGroup::new();
        {
            let act = gio::SimpleAction::new("open", None);
            let tx = cmd_tx.clone();
            let dev = Rc::clone(&active_device_id);
            let ci = Rc::clone(&context_item);
            act.connect_activate(move |_, _| {
                if let (Some(did), Some(item)) = (dev.borrow().clone(), ci.borrow().clone()) {
                    let _ = tx.send(BrowserCommand::OpenLiveEdit {
                        device_id: did,
                        item: to_download_item(&item),
                    });
                }
            });
            shared_group.add_action(&act);
        }
        let copy_action = gio::SimpleAction::new("copy", None);
        {
            let tx = cmd_tx.clone();
            let dev = Rc::clone(&active_device_id);
            let ci = Rc::clone(&context_item);
            copy_action.connect_activate(move |_, _| {
                if let (Some(did), Some(item)) = (dev.borrow().clone(), ci.borrow().clone()) {
                    let _ = tx.send(BrowserCommand::CopyImage {
                        device_id: did,
                        item: to_download_item(&item),
                    });
                }
            });
            shared_group.add_action(&copy_action);
        }
        {
            let act = gio::SimpleAction::new("download", None);
            let tx = cmd_tx.clone();
            let dev = Rc::clone(&active_device_id);
            let ci = Rc::clone(&context_item);
            act.connect_activate(move |_, _| {
                if let (Some(did), Some(item)) = (dev.borrow().clone(), ci.borrow().clone()) {
                    let _ = tx.send(BrowserCommand::Download {
                        device_id: did,
                        items: vec![to_download_item(&item)],
                    });
                }
            });
            shared_group.add_action(&act);
        }
        root.insert_action_group("fb", Some(&shared_group));
        let shared_popover = gtk::PopoverMenu::from_model(Some(&shared_menu));
        shared_popover.set_parent(&root);
        shared_popover.set_has_arrow(true);
        {
            let pop_cleanup = shared_popover.clone();
            root.connect_destroy(move |_| {
                pop_cleanup.unparent();
            });
        }

        let view = Rc::new(Self {
            root,
            active_device_id,
            section_label,
            up_btn: up_btn.clone(),
            back_albums_btn,
            view_toggle: view_toggle.clone(),
            search_entry,
            btn_clear_sel: btn_clear_sel.clone(),
            btn_batch_dl: btn_batch_dl.clone(),
            load_more_btn,
            selection_bar,
            selection_label,
            view_stack,
            loading_spinner,
            loading_label,
            empty_page,
            category_buttons,
            seg_pill,
            has_loaded_once,
            grid_box,
            list_box,
            shared_menu,
            shared_popover,
            copy_action,
            context_item,
            is_grid,
            is_album_list,
            current_storage_path: Rc::clone(&current_storage_path),
            paging_state: Rc::clone(&paging_state),
            loaded_items: Rc::clone(&loaded_items),
            selected_paths: Rc::clone(&selected_paths),
            thumb_cache: Rc::new(RefCell::new(HashMap::new())),
            thumb_widgets: Rc::new(RefCell::new(HashMap::new())),
        });

        // Wire Clear Selection & Batch Download.
        {
            let v_weak = Rc::downgrade(&view);
            let tx = cmd_tx.clone();
            btn_clear_sel.connect_clicked(move |_| {
                if let Some(v) = v_weak.upgrade() {
                    v.selected_paths.borrow_mut().clear();
                    v.update_selection_bar();
                    let items = v.loaded_items.borrow().clone();
                    v.render_items(&items, &tx);
                }
            });
        }
        {
            let v_weak = Rc::downgrade(&view);
            let tx = cmd_tx.clone();
            btn_batch_dl.connect_clicked(move |_| {
                if let Some(v) = v_weak.upgrade() {
                    let Some(did) = v.active_device_id.borrow().clone() else {
                        return;
                    };
                    let sel = v.selected_paths.borrow().clone();
                    let items: Vec<RemoteDownloadItem> = v
                        .loaded_items
                        .borrow()
                        .iter()
                        .filter(|it| sel.contains(&it.path))
                        .map(to_download_item)
                        .collect();
                    if !items.is_empty() {
                        let _ = tx.send(BrowserCommand::Download {
                            device_id: did,
                            items,
                        });
                        v.selected_paths.borrow_mut().clear();
                        v.update_selection_bar();
                        let current = v.loaded_items.borrow().clone();
                        v.render_items(&current, &tx);
                    }
                }
            });
        }

        // Wire Grid / List toggle.
        {
            let v_weak = Rc::downgrade(&view);
            let tx = cmd_tx.clone();
            view_toggle.connect_toggled(move |btn| {
                let list_mode = btn.is_active();
                btn.set_icon_name(if list_mode {
                    "view-grid-symbolic"
                } else {
                    "view-list-symbolic"
                });
                if let Some(v) = v_weak.upgrade() {
                    *v.is_grid.borrow_mut() = !list_mode;
                    let items = v.loaded_items.borrow().clone();
                    if !items.is_empty() {
                        v.render_items(&items, &tx);
                    }
                }
            });
        }

        // Wire Up button for storage traversal.
        {
            let csp = Rc::clone(&current_storage_path);
            let ps = Rc::clone(&paging_state);
            let dev = Rc::clone(&view.active_device_id);
            let tx = cmd_tx.clone();
            up_btn.connect_clicked(move |_| {
                let Some(did) = dev.borrow().clone() else {
                    return;
                };
                let parent = csp.borrow().as_deref().and_then(|p| {
                    let trimmed = p.trim_end_matches('/');
                    trimmed.rsplit_once('/').map(|(par, _)| {
                        if par.is_empty() || !par.starts_with("/storage") {
                            "/storage/emulated/0".to_string()
                        } else {
                            par.to_string()
                        }
                    })
                });
                if let Some(par) = parent {
                    let req = BrowseRequest {
                        device_id: did,
                        mode: "path".into(),
                        path: Some(par.clone()),
                        category: None,
                        pkg_name: None,
                        bucket_key: None,
                        query: None,
                        is_album: false,
                        page_no: 1,
                        page_size: 80,
                    };
                    *ps.borrow_mut() = Some(PagingState {
                        req: req.clone(),
                        title: par.clone(),
                        storage_path: Some(par.clone()),
                        is_album_list: false,
                    });
                    let _ = tx.send(BrowserCommand::Browse {
                        req,
                        title: par.clone(),
                        storage_path: Some(par),
                        is_album_list: false,
                        append: false,
                    });
                }
            });
        }

        view
    }

    pub fn set_active_device(&self, device_id: Option<String>) {
        let changed = *self.active_device_id.borrow() != device_id;
        *self.active_device_id.borrow_mut() = device_id;
        if changed {
            *self.has_loaded_once.borrow_mut() = false;
        }
    }

    pub fn refresh_locale(&self, cmd_tx: &std_mpsc::Sender<BrowserCommand>) {
        for (idx, btn) in self.category_buttons.borrow().iter().enumerate() {
            if let Some(key) = CATEGORY_KEYS.get(idx) {
                btn.set_label(i18n::tr(key));
            }
        }
        self.view_toggle
            .set_tooltip_text(Some(i18n::tr("files.view_toggle_tooltip")));
        self.up_btn
            .set_tooltip_text(Some(i18n::tr("files.up_tooltip")));
        self.back_albums_btn
            .set_tooltip_text(Some(i18n::tr("files.back_albums_tooltip")));
        self.search_entry
            .set_placeholder_text(Some(i18n::tr("files.search_placeholder")));
        self.btn_clear_sel
            .set_label(i18n::tr("files.clear_selection"));
        self.btn_batch_dl.set_label(i18n::tr("files.download_all"));
        self.load_more_btn.set_label(i18n::tr("files.load_more"));
        self.update_selection_bar();

        self.shared_menu.remove_all();
        self.shared_menu
            .append(Some(i18n::tr("files.menu_open")), Some("fb.open"));
        self.shared_menu
            .append(Some(i18n::tr("files.menu_copy_image")), Some("fb.copy"));
        self.shared_menu
            .append(Some(i18n::tr("files.menu_download")), Some("fb.download"));

        let items = self.loaded_items.borrow().clone();
        if items.is_empty() {
            if *self.has_loaded_once.borrow() {
                self.empty_page.set_title(i18n::tr("files.empty_folder_title"));
                self.empty_page
                    .set_description(Some(i18n::tr("files.empty_folder_desc")));
            } else {
                self.section_label.set_label(i18n::tr("files.section_hint"));
                self.empty_page.set_title(i18n::tr("files.empty_initial_title"));
                self.empty_page
                    .set_description(Some(i18n::tr("files.empty_initial_desc")));
            }
        } else {
            self.render_items(&items, cmd_tx);
        }
    }

    /// Auto-loads the Albums view when the user opens the Files tab while connected.
    pub fn ensure_initial_load(&self, cmd_tx: &std_mpsc::Sender<BrowserCommand>) {
        if *self.has_loaded_once.borrow() {
            return;
        }
        let Some(did) = self.active_device_id.borrow().clone() else {
            return;
        };
        *self.has_loaded_once.borrow_mut() = true;
        for (i, b) in self.category_buttons.borrow().iter().enumerate() {
            if i == 0 {
                b.add_css_class("seg-pill-active");
                self.seg_pill.move_to(b, false);
            } else {
                b.remove_css_class("seg-pill-active");
            }
        }
        self.loading_label
            .set_label(i18n::tr("files.loading_albums"));
        self.loading_spinner.start();
        self.view_stack.set_visible_child_name("loading");

        let albums_title = i18n::tr("files.cat_albums").to_string();
        let req = BrowseRequest {
            device_id: did,
            mode: "albums".into(),
            path: None,
            category: None,
            pkg_name: None,
            bucket_key: None,
            query: None,
            is_album: true,
            page_no: 1,
            page_size: 80,
        };
        *self.paging_state.borrow_mut() = Some(PagingState {
            req: req.clone(),
            title: albums_title.clone(),
            storage_path: None,
            is_album_list: true,
        });
        let _ = cmd_tx.send(BrowserCommand::Browse {
            req,
            title: albums_title,
            storage_path: None,
            is_album_list: true,
            append: false,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show_browse_result(
        &self,
        title: String,
        storage_path: Option<String>,
        is_album_list: bool,
        items: Vec<RemoteFileItem>,
        total: u64,
        append: bool,
        cmd_tx: &std_mpsc::Sender<BrowserCommand>,
    ) {
        self.loading_spinner.stop();
        let all_items = {
            let mut stored = self.loaded_items.borrow_mut();
            if append {
                stored.extend(items);
            } else {
                *stored = items;
                self.selected_paths.borrow_mut().clear();
            }
            stored.clone()
        };
        *self.is_album_list.borrow_mut() = is_album_list;
        *self.current_storage_path.borrow_mut() = storage_path.clone();

        let count_label = if total > all_items.len() as u64 {
            i18n::tr_fmt(
                "files.count_partial",
                &[
                    ("loaded", &all_items.len().to_string()),
                    ("total", &total.to_string()),
                ],
            )
        } else {
            i18n::tr_fmt("files.count_all", &[("count", &all_items.len().to_string())])
        };
        self.section_label.set_label(&format!("{title} ({count_label})"));
        self.up_btn.set_visible(
            storage_path
                .as_deref()
                .is_some_and(|p| p != "/storage/emulated/0" && p != "/"),
        );
        self.back_albums_btn.set_visible(title.starts_with("Album: "));
        self.load_more_btn.set_visible(total > all_items.len() as u64);
        self.update_selection_bar();
        self.render_items(&all_items, cmd_tx);
    }

    pub fn on_thumbnail_ready(&self, file_path: &str, thumb: DecodedThumb) {
        if let Some(widgets) = self.thumb_widgets.borrow().get(file_path) {
            for t in widgets {
                t.apply_thumb(&thumb);
            }
        }
        self.thumb_cache
            .borrow_mut()
            .insert(file_path.to_string(), thumb);
    }

    fn update_selection_bar(&self) {
        let count = self.selected_paths.borrow().len();
        self.selection_bar.set_visible(count > 0);
        self.selection_label.set_label(&i18n::tr_fmt(
            "files.selected_count",
            &[("count", &count.to_string())],
        ));
    }

    fn register_thumb_target(
        &self,
        item: &RemoteFileItem,
        target: ThumbTarget,
        cmd_tx: &std_mpsc::Sender<BrowserCommand>,
    ) {
        if item.path.is_empty() {
            return;
        }
        if let Some(cached) = self.thumb_cache.borrow().get(&item.path) {
            target.apply_thumb(cached);
            return;
        }
        let Some(did) = self.active_device_id.borrow().clone() else {
            return;
        };
        let mut map = self.thumb_widgets.borrow_mut();
        let entry = map.entry(item.path.clone()).or_default();
        let should_fetch = entry.is_empty();
        entry.push(target);
        if should_fetch {
            let _ = cmd_tx.send(BrowserCommand::FetchThumbnail {
                device_id: did,
                file_id: (!item.file_id.is_empty()).then_some(item.file_id.clone()),
                file_path: item.path.clone(),
            });
        }
    }

    fn attach_shared_right_click<W: IsA<gtk::Widget>>(&self, widget: &W, item: RemoteFileItem) {
        let right_click = gtk::GestureClick::new();
        right_click.set_button(3);
        let root_w = self.root.clone();
        let pop = self.shared_popover.clone();
        let copy_act = self.copy_action.clone();
        let ci = Rc::clone(&self.context_item);
        let w_ref = widget.clone().upcast::<gtk::Widget>();
        right_click.connect_pressed(move |_, _, x, y| {
            copy_act.set_enabled(!item.is_dir && is_image_item(&item));
            *ci.borrow_mut() = Some(item.clone());
            let pt = w_ref
                .compute_point(&root_w, &gtk::graphene::Point::new(x as f32, y as f32))
                .unwrap_or_else(|| gtk::graphene::Point::new(x as f32, y as f32));
            pop.set_pointing_to(Some(&gtk::gdk::Rectangle::new(
                pt.x() as i32,
                pt.y() as i32,
                1,
                1,
            )));
            pop.popup();
        });
        widget.add_controller(right_click);
    }

    fn render_items(&self, items: &[RemoteFileItem], cmd_tx: &std_mpsc::Sender<BrowserCommand>) {
        clear_flowbox(&self.grid_box);
        clear_listbox(&self.list_box);
        self.thumb_widgets.borrow_mut().clear();

        if items.is_empty() {
            self.empty_page.set_icon_name(Some("folder-open-symbolic"));
            self.empty_page.set_title(i18n::tr("files.empty_folder_title"));
            self.empty_page
                .set_description(Some(i18n::tr("files.empty_folder_desc")));
            self.view_stack.set_visible_child_name("empty");
            return;
        }

        let grid_mode = *self.is_grid.borrow();
        let is_album_list = *self.is_album_list.borrow();
        self.view_stack
            .set_visible_child_name(if grid_mode { "grid" } else { "list" });

        let mut thumb_budget = 64usize;
        for item in items.iter().take(240) {
            let is_album = is_album_list || item.bucket_key.is_some();
            let is_video = !item.is_dir && !is_album && is_video_item(item);
            let is_media = is_album || (!item.is_dir && is_media_item(item));
            let icon_name = if is_album {
                "folder-pictures-symbolic"
            } else if item.is_dir {
                "folder-symbolic"
            } else if is_video {
                "video-x-generic-symbolic"
            } else if is_media {
                "image-x-generic-symbolic"
            } else {
                "text-x-generic-symbolic"
            };
            let subtitle_text = if is_album {
                item.item_count
                    .map(|c| i18n::tr_fmt("files.count_all", &[("count", &c.to_string())]))
                    .unwrap_or_else(|| i18n::tr("files.album").to_string())
            } else if item.is_dir {
                i18n::tr("files.folder").to_string()
            } else {
                format_bytes(item.size)
            };

            if grid_mode {
                let tile = gtk::Box::new(gtk::Orientation::Vertical, 6);
                tile.add_css_class("gallery-tile");
                tile.set_size_request(TILE_MIN_SIZE, -1);
                tile.set_halign(gtk::Align::Fill);
                tile.set_valign(gtk::Align::Start);
                tile.set_hexpand(true);
                tile.set_vexpand(false);

                // AspectFrame fills 100% of the FlowBox column width while enforcing a strict 1:1 square.
                let aspect = gtk::AspectFrame::new(0.5, 0.5, 1.0, false);
                aspect.set_size_request(TILE_MIN_SIZE, TILE_MIN_SIZE);
                aspect.set_halign(gtk::Align::Fill);
                aspect.set_valign(gtk::Align::Start);
                aspect.set_hexpand(true);
                aspect.set_vexpand(false);

                let thumb_frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
                thumb_frame.add_css_class("gallery-thumb");
                thumb_frame.set_overflow(gtk::Overflow::Hidden);
                thumb_frame.set_hexpand(true);
                thumb_frame.set_vexpand(true);
                thumb_frame.set_cursor_from_name(Some("pointer"));

                let overlay = gtk::Overlay::new();
                overlay.set_hexpand(true);
                overlay.set_vexpand(true);

                let pic = gtk::Picture::builder()
                    .content_fit(gtk::ContentFit::Cover)
                    .can_shrink(true)
                    .hexpand(true)
                    .vexpand(true)
                    .build();
                overlay.set_child(Some(&pic));

                let placeholder = gtk::Image::from_icon_name(icon_name);
                placeholder.set_pixel_size(32);
                placeholder.add_css_class("gallery-placeholder");
                placeholder.set_halign(gtk::Align::Center);
                placeholder.set_valign(gtk::Align::Center);
                overlay.add_overlay(&placeholder);

                if is_media && !item.path.is_empty() && thumb_budget > 0 {
                    thumb_budget -= 1;
                    self.register_thumb_target(
                        item,
                        ThumbTarget::GalleryTile {
                            picture: pic.clone(),
                            placeholder,
                        },
                        cmd_tx,
                    );
                }

                // Single-click on thumbnail opens album, directory, or file directly.
                let click = gtk::GestureClick::new();
                click.set_button(1);
                {
                    let tx = cmd_tx.clone();
                    let dev = Rc::clone(&self.active_device_id);
                    let ps = Rc::clone(&self.paging_state);
                    let vs = self.view_stack.clone();
                    let lsp = self.loading_spinner.clone();
                    let llbl = self.loading_label.clone();
                    let it = item.clone();
                    click.connect_released(move |_, _, _, _| {
                        let Some(did) = dev.borrow().clone() else {
                            return;
                        };
                        if is_album {
                            let title = format!("Album: {}", it.name);
                            llbl.set_label(&i18n::tr_fmt("files.opening", &[("name", &it.name)]));
                            lsp.start();
                            vs.set_visible_child_name("loading");
                            let req = BrowseRequest {
                                device_id: did,
                                mode: "album_items".into(),
                                path: (!it.path.is_empty()).then_some(it.path.clone()),
                                category: None,
                                pkg_name: None,
                                bucket_key: it.bucket_key.clone(),
                                query: None,
                                is_album: true,
                                page_no: 1,
                                page_size: 80,
                            };
                            *ps.borrow_mut() = Some(PagingState {
                                req: req.clone(),
                                title: title.clone(),
                                storage_path: None,
                                is_album_list: false,
                            });
                            let _ = tx.send(BrowserCommand::Browse {
                                req,
                                title,
                                storage_path: None,
                                is_album_list: false,
                                append: false,
                            });
                        } else if it.is_dir {
                            llbl.set_label(&i18n::tr_fmt("files.opening", &[("name", &it.name)]));
                            lsp.start();
                            vs.set_visible_child_name("loading");
                            let req = BrowseRequest {
                                device_id: did,
                                mode: "path".into(),
                                path: Some(it.path.clone()),
                                category: None,
                                pkg_name: None,
                                bucket_key: None,
                                query: None,
                                is_album: false,
                                page_no: 1,
                                page_size: 80,
                            };
                            *ps.borrow_mut() = Some(PagingState {
                                req: req.clone(),
                                title: it.path.clone(),
                                storage_path: Some(it.path.clone()),
                                is_album_list: false,
                            });
                            let _ = tx.send(BrowserCommand::Browse {
                                req,
                                title: it.path.clone(),
                                storage_path: Some(it.path.clone()),
                                is_album_list: false,
                                append: false,
                            });
                        } else {
                            let _ = tx.send(BrowserCommand::OpenLiveEdit {
                                device_id: did,
                                item: to_download_item(&it),
                            });
                        }
                    });
                }
                pic.add_controller(click);

                // Non-album items get top-left Multi-Select checkbox + top-right Quick Download.
                if !is_album && !item.path.is_empty() {
                    let is_sel = self.selected_paths.borrow().contains(&item.path);
                    if is_sel {
                        thumb_frame.add_css_class("gallery-thumb-selected");
                    }
                    let cb = gtk::CheckButton::new();
                    cb.set_active(is_sel);
                    cb.add_css_class("gallery-check");
                    cb.set_halign(gtk::Align::Start);
                    cb.set_valign(gtk::Align::Start);
                    cb.set_margin_top(6);
                    cb.set_margin_start(6);
                    {
                        let sel_set = Rc::clone(&self.selected_paths);
                        let sel_bar = self.selection_bar.clone();
                        let sel_lbl = self.selection_label.clone();
                        let tf = thumb_frame.clone();
                        let p = item.path.clone();
                        cb.connect_toggled(move |btn| {
                            let mut set = sel_set.borrow_mut();
                            if btn.is_active() {
                                set.insert(p.clone());
                                tf.add_css_class("gallery-thumb-selected");
                            } else {
                                set.remove(&p);
                                tf.remove_css_class("gallery-thumb-selected");
                            }
                            let cnt = set.len();
                            sel_bar.set_visible(cnt > 0);
                            sel_lbl.set_label(&i18n::tr_fmt(
                                "files.selected_count",
                                &[("count", &cnt.to_string())],
                            ));
                        });
                    }
                    overlay.add_overlay(&cb);

                    let dl_btn = gtk::Button::from_icon_name("document-save-symbolic");
                    dl_btn.add_css_class("gallery-dl-btn");
                    dl_btn.set_tooltip_text(Some(i18n::tr("files.download_tooltip")));
                    dl_btn.set_halign(gtk::Align::End);
                    dl_btn.set_valign(gtk::Align::Start);
                    dl_btn.set_margin_top(6);
                    dl_btn.set_margin_end(6);
                    {
                        let tx = cmd_tx.clone();
                        let dev = Rc::clone(&self.active_device_id);
                        let dl_item = to_download_item(item);
                        dl_btn.connect_clicked(move |_| {
                            if let Some(did) = dev.borrow().clone() {
                                let _ = tx.send(BrowserCommand::Download {
                                    device_id: did,
                                    items: vec![dl_item.clone()],
                                });
                            }
                        });
                    }
                    overlay.add_overlay(&dl_btn);
                }

                if is_video {
                    let badge = gtk::Label::new(Some("VIDEO"));
                    badge.add_css_class("video-badge");
                    badge.set_halign(gtk::Align::Start);
                    badge.set_valign(gtk::Align::End);
                    badge.set_margin_bottom(6);
                    badge.set_margin_start(6);
                    overlay.add_overlay(&badge);
                }

                thumb_frame.append(&overlay);
                aspect.set_child(Some(&thumb_frame));

                let caption_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
                caption_box.set_margin_start(4);
                caption_box.set_margin_end(4);
                caption_box.set_hexpand(true);
                let lbl = gtk::Label::builder()
                    .label(&item.name)
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .hexpand(true)
                    .css_classes([if is_album {
                        "gallery-album-title"
                    } else {
                        "gallery-title"
                    }])
                    .build();
                let sub = gtk::Label::builder()
                    .label(&subtitle_text)
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .hexpand(true)
                    .css_classes(["m3-body-sm", "m3-on-surface-variant", "m3-numeric"])
                    .build();
                caption_box.append(&lbl);
                caption_box.append(&sub);

                tile.append(&aspect);
                tile.append(&caption_box);

                if !is_album && !item.is_dir {
                    self.attach_shared_right_click(&tile, item.clone());
                }
                self.grid_box.insert(&tile, -1);
            } else {
                let safe_title = glib::markup_escape_text(&item.name);
                let safe_sub = glib::markup_escape_text(&subtitle_text);
                let row = adw::ActionRow::builder()
                    .title(safe_title.as_str())
                    .subtitle(safe_sub.as_str())
                    .activatable(true)
                    .css_classes(["m3-numeric"])
                    .build();
                let list_img = gtk::Image::from_icon_name(icon_name);
                list_img.set_pixel_size(36);
                if is_media && !item.path.is_empty() && thumb_budget > 0 {
                    thumb_budget -= 1;
                    self.register_thumb_target(
                        item,
                        ThumbTarget::ListImage(list_img.clone()),
                        cmd_tx,
                    );
                }
                row.add_prefix(&list_img);
                if !is_album && !item.is_dir && !item.path.is_empty() {
                    let dl_btn = gtk::Button::from_icon_name("document-save-symbolic");
                    dl_btn.add_css_class("m3-icon-tonal-btn");
                    dl_btn.set_tooltip_text(Some(i18n::tr("files.download_tooltip")));
                    dl_btn.set_valign(gtk::Align::Center);
                    let tx = cmd_tx.clone();
                    let dev = Rc::clone(&self.active_device_id);
                    let dl_item = to_download_item(item);
                    dl_btn.connect_clicked(move |_| {
                        if let Some(did) = dev.borrow().clone() {
                            let _ = tx.send(BrowserCommand::Download {
                                device_id: did,
                                items: vec![dl_item.clone()],
                            });
                        }
                    });
                    row.add_suffix(&dl_btn);
                }
                {
                    let tx = cmd_tx.clone();
                    let dev = Rc::clone(&self.active_device_id);
                    let ps = Rc::clone(&self.paging_state);
                    let vs = self.view_stack.clone();
                    let lsp = self.loading_spinner.clone();
                    let llbl = self.loading_label.clone();
                    let it = item.clone();
                    row.connect_activated(move |_| {
                        let Some(did) = dev.borrow().clone() else {
                            return;
                        };
                        if is_album {
                            let title = format!("Album: {}", it.name);
                            llbl.set_label(&i18n::tr_fmt("files.opening", &[("name", &it.name)]));
                            lsp.start();
                            vs.set_visible_child_name("loading");
                            let req = BrowseRequest {
                                device_id: did,
                                mode: "album_items".into(),
                                path: (!it.path.is_empty()).then_some(it.path.clone()),
                                category: None,
                                pkg_name: None,
                                bucket_key: it.bucket_key.clone(),
                                query: None,
                                is_album: true,
                                page_no: 1,
                                page_size: 80,
                            };
                            *ps.borrow_mut() = Some(PagingState {
                                req: req.clone(),
                                title: title.clone(),
                                storage_path: None,
                                is_album_list: false,
                            });
                            let _ = tx.send(BrowserCommand::Browse {
                                req,
                                title,
                                storage_path: None,
                                is_album_list: false,
                                append: false,
                            });
                        } else if it.is_dir {
                            llbl.set_label(&i18n::tr_fmt("files.opening", &[("name", &it.name)]));
                            lsp.start();
                            vs.set_visible_child_name("loading");
                            let req = BrowseRequest {
                                device_id: did,
                                mode: "path".into(),
                                path: Some(it.path.clone()),
                                category: None,
                                pkg_name: None,
                                bucket_key: None,
                                query: None,
                                is_album: false,
                                page_no: 1,
                                page_size: 80,
                            };
                            *ps.borrow_mut() = Some(PagingState {
                                req: req.clone(),
                                title: it.path.clone(),
                                storage_path: Some(it.path.clone()),
                                is_album_list: false,
                            });
                            let _ = tx.send(BrowserCommand::Browse {
                                req,
                                title: it.path.clone(),
                                storage_path: Some(it.path.clone()),
                                is_album_list: false,
                                append: false,
                            });
                        } else {
                            let _ = tx.send(BrowserCommand::OpenLiveEdit {
                                device_id: did,
                                item: to_download_item(&it),
                            });
                        }
                    });
                }
                if !is_album && !item.is_dir {
                    self.attach_shared_right_click(&row, item.clone());
                }
                self.list_box.append(&row);
            }
        }

        if grid_mode {
            let mut stagger_tiles: Vec<gtk::Widget> = Vec::new();
            let mut child = self.grid_box.first_child();
            while let Some(c) = child {
                if stagger_tiles.len() >= 6 {
                    break;
                }
                stagger_tiles.push(c.clone());
                child = c.next_sibling();
            }
            crate::motion::trigger_stagger_entrance(&stagger_tiles);
        }
    }
}

fn to_download_item(item: &RemoteFileItem) -> RemoteDownloadItem {
    RemoteDownloadItem {
        file_path: item.path.clone(),
        file_id: item.file_id.clone(),
        file_uri: item.file_uri.clone(),
        name: item.name.clone(),
        size: item.size,
        is_folder: item.is_dir,
    }
}

fn has_ext(s: &str, exts: &[&str]) -> bool {
    let lower = s.to_ascii_lowercase();
    exts.iter().any(|ext| lower.ends_with(ext))
}

fn is_video_item(item: &RemoteFileItem) -> bool {
    const VIDEO_EXTS: &[&str] = &[".mp4", ".mov", ".mkv", ".webm", ".avi", ".3gp", ".m4v"];
    item.mime_type.to_ascii_lowercase().starts_with("video/")
        || has_ext(&item.name, VIDEO_EXTS)
        || has_ext(&item.path, VIDEO_EXTS)
}

fn is_image_item(item: &RemoteFileItem) -> bool {
    const IMG_EXTS: &[&str] = &[
        ".jpg", ".jpeg", ".png", ".webp", ".heic", ".heif", ".gif", ".bmp", ".dng",
    ];
    item.mime_type.to_ascii_lowercase().starts_with("image/")
        || has_ext(&item.name, IMG_EXTS)
        || has_ext(&item.path, IMG_EXTS)
}

fn is_media_item(item: &RemoteFileItem) -> bool {
    const MEDIA_EXTS: &[&str] = &[
        ".jpg", ".jpeg", ".png", ".webp", ".heic", ".heif", ".gif", ".bmp", ".dng", ".mp4", ".mov",
        ".mkv", ".webm", ".avi", ".3gp", ".m4v",
    ];
    let mime = item.mime_type.to_ascii_lowercase();
    mime.starts_with("image/")
        || mime.starts_with("video/")
        || has_ext(&item.name, MEDIA_EXTS)
        || has_ext(&item.path, MEDIA_EXTS)
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn clear_listbox(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

fn clear_flowbox(flow: &gtk::FlowBox) {
    while let Some(child) = flow.first_child() {
        flow.remove(&child);
    }
}
