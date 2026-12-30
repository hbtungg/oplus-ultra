//! Material 3 Expressive Spring Motion Primitives for GTK4 + Libadwaita.
//!
//! Separates **Spatial Springs** (underdamped, natural organic settle for position,
//! size, and shared-element indicators) from **Effects Springs** (critically damped,
//! zero overshoot for opacity and state transitions). Respects `gtk-enable-animations`
//! automatically for reduced-motion accessibility, and pulls live colors from `theme.rs`
//! with automatic Cairo redraws on Dark/Light or Source Palette switches.

use adw::prelude::*;
use gtk4 as gtk;
use gtk4::glib;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;

use crate::theme;

/// Returns `false` when the user/desktop disables animations (`gtk-enable-animations`).
pub fn animations_enabled() -> bool {
    gtk::Settings::default()
        .map(|s| s.is_gtk_enable_animations())
        .unwrap_or(true)
}

// ---------------------------------------------------------------------------
// Spatial Springs (damping ~0.78-0.82: subtle, lively organic settle)
// ---------------------------------------------------------------------------

/// Fast spatial spring for compact controls, segmented pills, and micro-morphs.
pub fn spatial_fast() -> adw::SpringParams {
    adw::SpringParams::new(0.82, 1.0, 700.0)
}

/// Default spatial spring for sidebar navigation pill and card transitions.
pub fn spatial_default() -> adw::SpringParams {
    adw::SpringParams::new(0.78, 1.0, 380.0)
}

/// Slow spatial spring for larger container/layout transitions.
#[allow(dead_code)]
pub fn spatial_slow() -> adw::SpringParams {
    adw::SpringParams::new(0.80, 1.0, 220.0)
}

// ---------------------------------------------------------------------------
// Effects Springs (damping = 1.0: critically damped, zero overshoot)
// ---------------------------------------------------------------------------

/// Fast effects spring for crisp hover/opacity/color settling.
#[allow(dead_code)]
pub fn effects_fast() -> adw::SpringParams {
    adw::SpringParams::new(1.0, 1.0, 800.0)
}

/// Default effects spring for page cross-fades and status transitions.
pub fn effects_default() -> adw::SpringParams {
    adw::SpringParams::new(1.0, 1.0, 380.0)
}

/// Direction of a view/tab transition for Shared-Axis spatial continuity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlideDirection {
    /// Moving to a tab lower in the sidebar (content glides upward from +10px -> 0).
    Forward,
    /// Moving to a tab higher in the sidebar (content glides downward from -10px -> 0).
    Backward,
}

/// Triggers a Shared-Axis page entrance:
/// - Opacity is driven by `adw::SpringAnimation` (`effects_default()`, zero overshoot).
/// - Subtle 10px directional glide is GPU-composited via CSS transform keyframes.
/// - Instantly settles with zero animation when `gtk-enable-animations` is false.
pub fn animate_page_enter<W: IsA<gtk::Widget>>(widget: &W, direction: SlideDirection) {
    let w = widget.clone().upcast::<gtk::Widget>();
    w.remove_css_class("m3-page-enter-down");
    w.remove_css_class("m3-page-enter-up");

    if !animations_enabled() {
        w.set_opacity(1.0);
        return;
    }

    let class_name = match direction {
        SlideDirection::Forward => "m3-page-enter-down",
        SlideDirection::Backward => "m3-page-enter-up",
    };

    w.set_opacity(0.0);
    let w_fade = w.clone();
    let target = adw::CallbackAnimationTarget::new(move |val| {
        w_fade.set_opacity(val.clamp(0.0, 1.0));
    });
    let anim = adw::SpringAnimation::new(&w, 0.0, 1.0, effects_default(), target);
    anim.set_clamp(true);
    anim.play();

    // Defer by one idle tick so GTK restarts the CSS transform keyframe cleanly.
    glib::idle_add_local_once(move || {
        w.add_css_class(class_name);
    });
}

/// Triggers a tight staggered entrance (`35ms` per item) across a sequence of
/// cards/sections. Skips cleanly when reduced motion is enabled.
pub fn trigger_stagger_entrance(widgets: &[gtk::Widget]) {
    if !animations_enabled() {
        for widget in widgets {
            widget.remove_css_class("m3-card-enter");
            for idx in 0..=5 {
                widget.remove_css_class(&format!("m3-stagger-{idx}"));
            }
        }
        return;
    }

    for (idx, widget) in widgets.iter().enumerate() {
        let clamped = idx.min(5);
        let stagger_cls = format!("m3-stagger-{clamped}");
        widget.remove_css_class("m3-card-enter");
        widget.remove_css_class(&stagger_cls);

        let w = widget.clone();
        glib::idle_add_local_once(move || {
            w.add_css_class(&stagger_cls);
            w.add_css_class("m3-card-enter");
        });
    }
}

/// Triggers a smooth spin animation on a button's icon for at least `duration_ms`.
pub fn pulse_spin_button<W: IsA<gtk::Widget>>(widget: &W, duration_ms: u64) {
    if !animations_enabled() {
        return;
    }
    let w = widget.clone().upcast::<gtk::Widget>();
    w.add_css_class("is-spinning");
    glib::timeout_add_local_once(std::time::Duration::from_millis(duration_ms), move || {
        w.remove_css_class("is-spinning");
    });
}

/// A spring-animated M3 pill indicator drawn directly on a transparent
/// `gtk::DrawingArea` layered behind navigation or segmented controls via `gtk::Overlay`.
///
/// - Animates all 4 axes `(x, y, w, h)` using `adw::SpringAnimation`.
/// - Reads colors dynamically from `theme::current_tokens()`.
/// - Automatically queues a redraw whenever Dark/Light mode or Source Palette changes.
/// - Snaps immediately when `gtk-enable-animations` is disabled.
pub struct SlidingPill {
    pub canvas: gtk::DrawingArea,
    overlay_ref: RefCell<Option<gtk::Overlay>>,
    current_x: Rc<Cell<f64>>,
    current_y: Rc<Cell<f64>>,
    current_w: Rc<Cell<f64>>,
    current_h: Rc<Cell<f64>>,
    initialized: Rc<Cell<bool>>,
    active_target: RefCell<Option<gtk::Widget>>,
    x_anim: RefCell<Option<adw::SpringAnimation>>,
    y_anim: RefCell<Option<adw::SpringAnimation>>,
    w_anim: RefCell<Option<adw::SpringAnimation>>,
    h_anim: RefCell<Option<adw::SpringAnimation>>,
    fast_spatial: bool,
}

/// Vertical/4-axis sliding navigation pill for the M3 Navigation Drawer.
pub type SlidingNavPill = SlidingPill;

/// Horizontal sliding pill indicator for M3 Segmented Bars (e.g. File Browser categories).
#[allow(dead_code)]
pub type SlidingSegmentedPill = SlidingPill;

impl SlidingPill {
    /// Creates a new sidebar navigation pill (`spatial_default` physics).
    pub fn new() -> Rc<Self> {
        Self::with_profile(false)
    }

    /// Creates a snappier pill tuned for compact horizontal segmented bars (`spatial_fast`).
    #[allow(dead_code)]
    pub fn new_segmented() -> Rc<Self> {
        Self::with_profile(true)
    }

    fn with_profile(fast_spatial: bool) -> Rc<Self> {
        let canvas = gtk::DrawingArea::builder()
            .hexpand(!fast_spatial)
            .vexpand(!fast_spatial)
            .can_target(false)
            .build();

        let current_x = Rc::new(Cell::new(0.0_f64));
        let current_y = Rc::new(Cell::new(0.0_f64));
        let current_w = Rc::new(Cell::new(0.0_f64));
        let current_h = Rc::new(Cell::new(0.0_f64));
        let initialized = Rc::new(Cell::new(false));

        {
            let cx = Rc::clone(&current_x);
            let cy = Rc::clone(&current_y);
            let cw = Rc::clone(&current_w);
            let ch = Rc::clone(&current_h);
            let init = Rc::clone(&initialized);
            canvas.set_draw_func(move |_area, cr, _width, _height| {
                if !init.get() {
                    return;
                }
                let x = cx.get();
                let y = cy.get();
                let w = cw.get();
                let h = ch.get();
                if w <= 2.0 || h <= 2.0 {
                    return;
                }
                let r = (h / 2.0).min(w / 2.0);
                let tokens = theme::current_tokens();
                let (fr, fg, fb, fa) = tokens.nav_pill_fill();
                let (sr, sg, sb, sa) = tokens.nav_pill_rim();

                draw_rounded_pill(cr, x, y, w, h, r);
                cr.set_source_rgba(fr, fg, fb, fa);
                let _ = cr.fill_preserve();

                cr.set_source_rgba(sr, sg, sb, sa);
                cr.set_line_width(1.0);
                let _ = cr.stroke();
            });
        }

        // Automatically redraw Cairo surface whenever Dark/Light or Palette changes.
        let canvas_weak = canvas.downgrade();
        theme::connect_theme_changed(move || {
            if let Some(c) = canvas_weak.upgrade() {
                c.queue_draw();
            }
        });

        Rc::new(Self {
            canvas,
            overlay_ref: RefCell::new(None),
            current_x,
            current_y,
            current_w,
            current_h,
            initialized,
            active_target: RefCell::new(None),
            x_anim: RefCell::new(None),
            y_anim: RefCell::new(None),
            w_anim: RefCell::new(None),
            h_anim: RefCell::new(None),
            fast_spatial,
        })
    }

    /// Binds this pill to the `gtk::Overlay` that hosts both `self.canvas` and
    /// the interactive navigation/segmented widgets.
    pub fn bind_overlay(self: &Rc<Self>, overlay: &gtk::Overlay) {
        *self.overlay_ref.borrow_mut() = Some(overlay.clone());

        let pill_weak = Rc::downgrade(self);
        self.canvas.connect_resize(move |_, _, _| {
            let pw = pill_weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(pill) = pw.upgrade() {
                    pill.snap_to_active();
                }
            });
        });
    }

    /// Moves the pill to `target`. Uses spring physics when `animate && animations_enabled()`,
    /// otherwise snaps cleanly with zero delay.
    pub fn move_to<W: IsA<gtk::Widget>>(self: &Rc<Self>, target: &W, animate: bool) {
        let target_w = target.clone().upcast::<gtk::Widget>();
        *self.active_target.borrow_mut() = Some(target_w.clone());

        let Some(overlay) = self.overlay_ref.borrow().clone() else {
            return;
        };

        if let Some(bounds) = target_w.compute_bounds(&overlay) {
            let tx = f64::from(bounds.x());
            let ty = f64::from(bounds.y());
            let tw = f64::from(bounds.width());
            let th = f64::from(bounds.height());

            if tw > 1.0 && th > 1.0 {
                let should_animate = animate && self.initialized.get() && animations_enabled();
                if !should_animate {
                    self.cancel_animations();
                    self.current_x.set(tx);
                    self.current_y.set(ty);
                    self.current_w.set(tw);
                    self.current_h.set(th);
                    self.initialized.set(true);
                    self.canvas.queue_draw();
                    return;
                }

                self.animate_rect(tx, ty, tw, th);
                return;
            }
        }

        // Widget isn't allocated yet; retry after first frame allocation completes.
        let pill_weak = Rc::downgrade(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(40), move || {
            if let Some(pill) = pill_weak.upgrade() {
                pill.snap_to_active();
            }
        });
    }

    fn snap_to_active(&self) {
        let Some(overlay) = self.overlay_ref.borrow().clone() else {
            return;
        };
        let Some(target) = self.active_target.borrow().clone() else {
            return;
        };
        if let Some(bounds) = target.compute_bounds(&overlay) {
            let tw = f64::from(bounds.width());
            let th = f64::from(bounds.height());
            if tw > 1.0 && th > 1.0 {
                self.cancel_animations();
                self.current_x.set(f64::from(bounds.x()));
                self.current_y.set(f64::from(bounds.y()));
                self.current_w.set(tw);
                self.current_h.set(th);
                self.initialized.set(true);
                self.canvas.queue_draw();
            }
        }
    }

    fn cancel_animations(&self) {
        for slot in [&self.x_anim, &self.y_anim, &self.w_anim, &self.h_anim] {
            if let Some(prev) = slot.borrow_mut().take() {
                prev.pause();
            }
        }
    }

    fn animate_rect(&self, tx: f64, ty: f64, tw: f64, th: f64) {
        self.cancel_animations();
        let spatial = if self.fast_spatial {
            spatial_fast()
        } else {
            spatial_default()
        };

        self.spawn_axis(&self.current_x, &self.x_anim, tx, spatial.clone(), false);
        self.spawn_axis(&self.current_y, &self.y_anim, ty, spatial.clone(), false);
        self.spawn_axis(&self.current_w, &self.w_anim, tw, spatial_fast(), true);
        self.spawn_axis(&self.current_h, &self.h_anim, th, spatial_fast(), true);
    }

    fn spawn_axis(
        &self,
        cell: &Rc<Cell<f64>>,
        slot: &RefCell<Option<adw::SpringAnimation>>,
        target_val: f64,
        params: adw::SpringParams,
        clamp: bool,
    ) {
        let from = cell.get();
        if (from - target_val).abs() <= 0.5 {
            cell.set(target_val);
            self.canvas.queue_draw();
            return;
        }
        let c = Rc::clone(cell);
        let canvas = self.canvas.clone();
        let target = adw::CallbackAnimationTarget::new(move |val| {
            c.set(val);
            canvas.queue_draw();
        });
        let anim = adw::SpringAnimation::new(&self.canvas, from, target_val, params, target);
        anim.set_clamp(clamp);
        anim.play();
        *slot.borrow_mut() = Some(anim);
    }
}

fn draw_rounded_pill(cr: &gtk::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cr.close_path();
}
