//! Native GTK4 + Libadwaita interactive Screen Cast window backed by the proven
//! `cast_session` + `str0m` WebRTC + FFmpeg VA-API/SW + PipeWire/Opus media engine.

use crate::cast_input;
use crate::cast_media::{VideoFrame, frame_channel};
use crate::cast_session::{self, CastSessionHandle, InputSender};
use crate::i18n;
use crate::state::{CastEvent, CastPhase};
use adw::prelude::*;
use gtk4 as gtk;
use gtk4::{gdk, glib};
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

pub struct CastViewportWindow {
    window: adw::Window,
    handle: RefCell<Option<CastSessionHandle>>,
    input: InputSender,
}

impl CastViewportWindow {
    pub fn open(
        parent: &adw::ApplicationWindow,
        device_id: String,
        device_name: String,
        input_enabled: bool,
        on_upload_files: impl Fn(Vec<PathBuf>) + 'static,
        on_closed: impl Fn() + 'static,
    ) -> Rc<Self> {
        let (frame_tx, mut frame_rx) = frame_channel();
        let (evt_tx, mut evt_rx) = tokio::sync::mpsc::channel::<CastEvent>(32);

        let (handle, input) = cast_session::start(device_id, evt_tx, frame_tx, input_enabled);

        let info_label = gtk::Label::builder()
            .label(i18n::tr_fmt(
                "cast.window_connecting",
                &[("name", &device_name)],
            ))
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["cast-hud-title", "m3-numeric"])
            .build();

        let pause_btn = gtk::ToggleButton::builder()
            .icon_name("input-mouse-symbolic")
            .tooltip_text(i18n::tr("cast.tip_toggle_input"))
            .active(input_enabled)
            .css_classes(["cast-hud-btn", "cast-hud-toggle"])
            .build();
        {
            let inp = input.clone();
            pause_btn.connect_toggled(move |b| {
                inp.set_preference(b.is_active());
            });
        }

        let close_btn = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .css_classes(["cast-hud-btn", "cast-hud-close"])
            .build();

        let top_pill = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        top_pill.add_css_class("cast-hud-pill");
        top_pill.set_halign(gtk::Align::Center);
        top_pill.append(&info_label);
        top_pill.append(&pause_btn);
        top_pill.append(&close_btn);

        let top_handle = gtk::WindowHandle::new();
        top_handle.set_child(Some(&top_pill));

        let top_revealer = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .transition_duration(180)
            .reveal_child(true)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .margin_top(10)
            .margin_start(10)
            .margin_end(10)
            .child(&top_handle)
            .build();

        // Compact floating glass pill for phone navigation controls (hover-revealed at bottom edge).
        let nav_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        nav_box.add_css_class("cast-hud-pill");
        nav_box.set_halign(gtk::Align::Center);
        for (icon, tip_key, keycode) in [
            ("go-previous-symbolic", "cast.tip_back", 4u32),
            ("go-home-symbolic", "cast.tip_home", 3u32),
            ("view-grid-symbolic", "cast.tip_recents", 187u32),
            ("audio-volume-low-symbolic", "cast.tip_vol_down", 25u32),
            ("audio-volume-high-symbolic", "cast.tip_vol_up", 24u32),
            ("system-lock-screen-symbolic", "cast.tip_lock", 26u32),
        ] {
            let btn = gtk::Button::from_icon_name(icon);
            btn.add_css_class("cast-hud-btn");
            btn.set_tooltip_text(Some(i18n::tr(tip_key)));
            let inp = input.clone();
            btn.connect_clicked(move |_| {
                let _ = inp.send(cast_input::key(keycode, 0, true));
                let _ = inp.send(cast_input::key(keycode, 0, false));
            });
            nav_box.append(&btn);
        }

        let bottom_revealer = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .transition_duration(180)
            .reveal_child(true)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .margin_bottom(12)
            .child(&nav_box)
            .build();

        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Contain)
            .hexpand(true)
            .vexpand(true)
            .can_shrink(true)
            .focusable(true)
            .build();

        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&picture));
        overlay.add_overlay(&top_revealer);
        overlay.add_overlay(&bottom_revealer);

        let window = adw::Window::builder()
            .transient_for(parent)
            .title(i18n::tr_fmt("cast.window_title", &[("name", &device_name)]))
            .default_width(380)
            .default_height(840)
            .content(&overlay)
            .build();
        window.add_css_class("cast-window");

        {
            let win_close = window.downgrade();
            close_btn.connect_clicked(move |_| {
                if let Some(w) = win_close.upgrade() {
                    w.close();
                }
            });
        }

        // Hover-reveal floating HUD pills only at the top/bottom edges once streaming,
        // keeping the entire phone screen borderless and unobstructed.
        let hud_pinned = Rc::new(Cell::new(true));
        let hud_motion = gtk::EventControllerMotion::new();
        {
            let pinned = Rc::clone(&hud_pinned);
            let top_rev = top_revealer.clone();
            let bot_rev = bottom_revealer.clone();
            let ov = overlay.clone();
            hud_motion.connect_motion(move |_, _x, y| {
                if pinned.get() {
                    top_rev.set_reveal_child(true);
                    bot_rev.set_reveal_child(true);
                    return;
                }
                let h = ov.height() as f64;
                if h <= 0.0 {
                    return;
                }
                let top_zone = if top_rev.reveals_child() { 60.0 } else { 36.0 };
                let bot_zone = if bot_rev.reveals_child() { 64.0 } else { 28.0 };
                top_rev.set_reveal_child(y <= top_zone);
                bot_rev.set_reveal_child(y >= (h - bot_zone));
            });
        }
        {
            let pinned = Rc::clone(&hud_pinned);
            let top_rev = top_revealer.clone();
            let bot_rev = bottom_revealer.clone();
            hud_motion.connect_leave(move |_| {
                if !pinned.get() {
                    top_rev.set_reveal_child(false);
                    bot_rev.set_reveal_child(false);
                }
            });
        }
        overlay.add_controller(hud_motion);

        let frame_dims = Rc::new(RefCell::new((1080u32, 2400u32)));

        // 1. Mouse / Touch drag injection -> UIBC over WebRTC SCTP OdmfDataChannel.
        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        let drag_origin = Rc::new(RefCell::new((0.0f64, 0.0f64)));
        {
            let inp = input.clone();
            let pic = picture.clone();
            let dims = Rc::clone(&frame_dims);
            let orig = Rc::clone(&drag_origin);
            drag.connect_drag_begin(move |_, x, y| {
                pic.grab_focus();
                *orig.borrow_mut() = (x, y);
                let (px, py, w, h) = map_widget_to_phone(&pic, x, y, *dims.borrow());
                let _ = inp.send(cast_input::touch(0, px, py, w, h));
            });
        }
        {
            let inp = input.clone();
            let pic = picture.clone();
            let dims = Rc::clone(&frame_dims);
            let orig = Rc::clone(&drag_origin);
            drag.connect_drag_update(move |_, dx, dy| {
                let (ox, oy) = *orig.borrow();
                let (px, py, w, h) = map_widget_to_phone(&pic, ox + dx, oy + dy, *dims.borrow());
                let _ = inp.send(cast_input::touch(2, px, py, w, h));
            });
        }
        {
            let inp = input.clone();
            let pic = picture.clone();
            let dims = Rc::clone(&frame_dims);
            let orig = Rc::clone(&drag_origin);
            drag.connect_drag_end(move |_, dx, dy| {
                let (ox, oy) = *orig.borrow();
                let (px, py, w, h) = map_widget_to_phone(&pic, ox + dx, oy + dy, *dims.borrow());
                let _ = inp.send(cast_input::touch(1, px, py, w, h));
            });
        }
        picture.add_controller(drag);

        // 2. Track pointer for smooth wheel scrolling.
        let cursor_pos = Rc::new(RefCell::new((210.0f64, 430.0f64)));
        let motion = gtk::EventControllerMotion::new();
        {
            let pos = Rc::clone(&cursor_pos);
            motion.connect_motion(move |_, x, y| {
                *pos.borrow_mut() = (x, y);
            });
        }
        picture.add_controller(motion);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        {
            let inp = input.clone();
            let pic = picture.clone();
            let dims = Rc::clone(&frame_dims);
            let pos = Rc::clone(&cursor_pos);
            scroll.connect_scroll(move |_, dx, dy| {
                let (cx, cy) = *pos.borrow();
                let (px, py, w, h) = map_widget_to_phone(&pic, cx, cy, *dims.borrow());
                let sx = (-dx * 120.0).round() as i32;
                let sy = (-dy * 120.0).round() as i32;
                let _ = inp.send(cast_input::scroll(sx, sy, px, py, w, h));
                glib::Propagation::Stop
            });
        }
        picture.add_controller(scroll);

        // 3. Keyboard shortcuts + Android keycode injection.
        let key_ctrl = gtk::EventControllerKey::new();
        {
            let inp = input.clone();
            key_ctrl.connect_key_pressed(move |_, keyval, _, state| {
                let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
                let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
                let alt = state.contains(gdk::ModifierType::ALT_MASK);
                let name = keyval_to_cast_name(keyval);
                if let Some(sc) = cast_input::shortcut_keycode(&name, shift, ctrl, alt) {
                    let _ = inp.send(cast_input::key(sc as u32, 0, true));
                    let _ = inp.send(cast_input::key(sc as u32, 0, false));
                    return glib::Propagation::Stop;
                }
                if let Some(kc) = cast_input::android_keycode(&name) {
                    let meta = cast_input::meta_state(shift, ctrl, alt);
                    let _ = inp.send(cast_input::key(kc as u32, meta, true));
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        {
            let inp = input.clone();
            key_ctrl.connect_key_released(move |_, keyval, _, state| {
                let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
                let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
                let alt = state.contains(gdk::ModifierType::ALT_MASK);
                let name = keyval_to_cast_name(keyval);
                if let Some(kc) = cast_input::android_keycode(&name) {
                    let meta = cast_input::meta_state(shift, ctrl, alt);
                    let _ = inp.send(cast_input::key(kc as u32, meta, false));
                }
            });
        }
        window.add_controller(key_ctrl);

        // 4. Drag-to-Cast drop target directly on the phone screen.
        let drop_target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        drop_target.connect_drop(move |_, value, _, _| {
            if let Ok(list) = value.get::<gdk::FileList>() {
                let paths: Vec<PathBuf> = list.files().into_iter().filter_map(|f| f.path()).collect();
                if !paths.is_empty() {
                    on_upload_files(paths);
                    return true;
                }
            }
            false
        });
        picture.add_controller(drop_target);

        // 5. Bridge Tokio async FrameReceiver & CastEvent -> GTK main thread (non-blocking).
        let (ui_frame_tx, ui_frame_rx) = std_mpsc::sync_channel::<VideoFrame>(2);
        let (ui_evt_tx, ui_evt_rx) = std_mpsc::channel::<CastEvent>();

        crate::TOKIO_RT.spawn(async move {
            while let Some(frame) = frame_rx.recv().await {
                let _ = ui_frame_tx.try_send(frame);
            }
        });
        crate::TOKIO_RT.spawn(async move {
            while let Some(ev) = evt_rx.recv().await {
                if ui_evt_tx.send(ev).is_err() {
                    break;
                }
            }
        });

        let view = Rc::new(Self {
            window: window.clone(),
            handle: RefCell::new(Some(handle)),
            input,
        });

        let weak_win = window.downgrade();
        let pic_ref = picture.clone();
        let lbl_ref = info_label.clone();
        let top_rev_ref = top_revealer.clone();
        let bot_rev_ref = bottom_revealer.clone();
        let pinned_ref = Rc::clone(&hud_pinned);
        let dims_ref = Rc::clone(&frame_dims);
        let fitted_dims: Rc<RefCell<Option<(u32, u32)>>> = Rc::new(RefCell::new(None));
        let snap_gen = Rc::new(Cell::new(0u64));
        let dev_name_ref = device_name.clone();
        glib::timeout_add_local(Duration::from_millis(8), move || {
            let Some(win) = weak_win.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let maybe_snap = |w: u32, h: u32| {
                if w == 0 || h == 0 || *fitted_dims.borrow() == Some((w, h)) {
                    return;
                }
                *fitted_dims.borrow_mut() = Some((w, h));
                let (win_w, win_h) = fit_cast_window_size(w, h);
                // On Wayland/Hyprland (especially with `persistent_size = true`),
                // `set_default_size()` alone is ignored on already-mapped resizable windows.
                // Temporarily locking `resizable = false` with an exact `picture` size request
                // emits `xdg_toplevel.set_min_size == set_max_size`, forcing an exact snap,
                // then unlocks resizing so the user can still drag-resize afterward.
                pic_ref.set_size_request(win_w, win_h);
                win.set_default_size(win_w, win_h);
                win.set_resizable(false);
                let seq = snap_gen.get().wrapping_add(1);
                snap_gen.set(seq);
                let win_u = win.downgrade();
                let pic_u = pic_ref.downgrade();
                let gen_ref = Rc::clone(&snap_gen);
                glib::timeout_add_local_once(Duration::from_millis(160), move || {
                    if gen_ref.get() != seq {
                        return;
                    }
                    if let Some(p) = pic_u.upgrade() {
                        p.set_size_request(-1, -1);
                    }
                    if let Some(w) = win_u.upgrade() {
                        w.set_resizable(true);
                    }
                });
            };
            let mut latest = None;
            while let Ok(frame) = ui_frame_rx.try_recv() {
                latest = Some(frame);
            }
            if let Some(frame) = latest {
                let w = frame.width;
                let h = frame.height;
                *dims_ref.borrow_mut() = (w, h);
                maybe_snap(w, h);
                if pinned_ref.get() {
                    pinned_ref.set(false);
                    let top_u = top_rev_ref.downgrade();
                    let bot_u = bot_rev_ref.downgrade();
                    let pin_u = Rc::clone(&pinned_ref);
                    glib::timeout_add_local_once(Duration::from_millis(1400), move || {
                        if !pin_u.get() {
                            if let Some(r) = top_u.upgrade() {
                                r.set_reveal_child(false);
                            }
                            if let Some(r) = bot_u.upgrade() {
                                r.set_reveal_child(false);
                            }
                        }
                    });
                }
                let stride = (w as usize) * 4;
                let bytes = glib::Bytes::from_owned(frame.data);
                let tex = gdk::MemoryTexture::new(
                    w as i32,
                    h as i32,
                    gdk::MemoryFormat::B8g8r8a8Premultiplied,
                    &bytes,
                    stride,
                );
                pic_ref.set_paintable(Some(&tex));
            }
            while let Ok(ev) = ui_evt_rx.try_recv() {
                match ev {
                    CastEvent::Phase(phase) => {
                        let key = match phase {
                            CastPhase::Idle => "cast.phase_idle",
                            CastPhase::Probing => "cast.phase_probing",
                            CastPhase::Starting => "cast.phase_starting",
                            CastPhase::Waiting => "cast.phase_waiting",
                            CastPhase::Negotiating => "cast.phase_negotiating",
                            CastPhase::Displaying => "cast.phase_displaying",
                            CastPhase::Stopping => "cast.phase_stopping",
                            CastPhase::Failed => "cast.phase_failed",
                        };
                        lbl_ref.set_label(&format!("{dev_name_ref} — {}", i18n::tr(key)));
                    }
                    CastEvent::Displaying { width, height } => {
                        *dims_ref.borrow_mut() = (width, height);
                        maybe_snap(width, height);
                        lbl_ref.set_label(&format!("{dev_name_ref} · {width}×{height}"));
                    }
                    CastEvent::Error(msg) => {
                        pinned_ref.set(true);
                        top_rev_ref.set_reveal_child(true);
                        bot_rev_ref.set_reveal_child(true);
                        let rendered = msg.render(i18n::current_locale());
                        lbl_ref.set_label(&i18n::tr_fmt(
                            "cast.window_error",
                            &[("detail", &rendered)],
                        ));
                    }
                    CastEvent::Closed => {
                        pinned_ref.set(true);
                        top_rev_ref.set_reveal_child(true);
                        bot_rev_ref.set_reveal_child(true);
                        lbl_ref.set_label(&i18n::tr_fmt(
                            "cast.window_ended",
                            &[("name", &dev_name_ref)],
                        ));
                    }
                }
            }
            glib::ControlFlow::Continue
        });

        let view_weak = Rc::downgrade(&view);
        window.connect_close_request(move |_| {
            if let Some(v) = view_weak.upgrade() {
                v.stop();
            }
            on_closed();
            glib::Propagation::Proceed
        });

        window.present();
        view
    }

    pub fn stop(&self) {
        self.input.stop();
        if let Some(h) = self.handle.borrow_mut().take() {
            h.stop();
        }
    }

    pub fn close(&self) {
        self.stop();
        self.window.close();
    }
}

fn fit_cast_window_size(phone_w: u32, phone_h: u32) -> (i32, i32) {
    let pw = phone_w.max(1) as f64;
    let ph = phone_h.max(1) as f64;
    let (win_w, win_h) = if ph >= pw {
        // Portrait borderless phone: target ~840px height on 1080p displays,
        // exact phone aspect ratio edge-to-edge (zero chrome overhead).
        let vh = 840.0;
        let vw = (vh * (pw / ph)).round().clamp(260.0, 600.0);
        (vw, (vw * (ph / pw)).round())
    } else {
        // Landscape borderless phone: target comfortable 960px width, exact aspect-fit height.
        let vw = 960.0;
        let vh = (vw * (ph / pw)).round().clamp(300.0, 760.0);
        ((vh * (pw / ph)).round(), vh)
    };
    (win_w as i32, win_h as i32)
}

fn map_widget_to_phone(
    pic: &gtk::Picture,
    x: f64,
    y: f64,
    (fw, fh): (u32, u32),
) -> (i32, i32, u32, u32) {
    let w = (pic.width().max(1)) as f32;
    let h = (pic.height().max(1)) as f32;
    let fw = fw.max(1);
    let fh = fh.max(1);
    let (px, py) = cast_input::to_phone((x as f32, y as f32), (w, h), 0.0, 0.0, (fw, fh));
    (px, py, fw, fh)
}

fn keyval_to_cast_name(keyval: gdk::Key) -> String {
    match keyval {
        gdk::Key::Return | gdk::Key::KP_Enter => "enter".into(),
        gdk::Key::BackSpace => "backspace".into(),
        gdk::Key::Tab => "tab".into(),
        gdk::Key::Escape => "escape".into(),
        gdk::Key::space => "space".into(),
        gdk::Key::Left => "left".into(),
        gdk::Key::Right => "right".into(),
        gdk::Key::Up => "up".into(),
        gdk::Key::Down => "down".into(),
        gdk::Key::Home => "home".into(),
        gdk::Key::End => "end".into(),
        gdk::Key::Page_Up => "pageup".into(),
        gdk::Key::Page_Down => "pagedown".into(),
        gdk::Key::Delete => "delete".into(),
        other => other
            .to_unicode()
            .map(|c| c.to_ascii_lowercase().to_string())
            .unwrap_or_else(|| other.name().map(|s| s.to_ascii_lowercase()).unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portrait_window_matches_phone_aspect_without_pillarboxes() {
        let (win_w, win_h) = fit_cast_window_size(708, 1560);
        let expected_h = ((win_w as f64) * (1560.0 / 708.0)).round() as i32;
        assert!((win_h - expected_h).abs() <= 1, "win=({win_w},{win_h})");
        assert!(win_w <= 400 && win_h <= 860, "got ({win_w},{win_h})");
    }

    #[test]
    fn landscape_window_matches_phone_aspect() {
        let (win_w, win_h) = fit_cast_window_size(1560, 708);
        let expected_w = ((win_h as f64) * (1560.0 / 708.0)).round() as i32;
        assert!((win_w - expected_w).abs() <= 1, "win=({win_w},{win_h})");
    }
}
