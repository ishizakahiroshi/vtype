//! The floating mic and its speech bubble on X11 (child plan C7-C3): GTK popup windows, which X11
//! makes override-redirect (no window manager frame, never given the focus), with an RGBA visual
//! so the corners are see-through where a compositor runs. Wayland gets neither: an app cannot
//! place its own window there.
//!
//! GTK rather than raw X11 for these, because the tray already runs GTK's loop and GTK's labels
//! draw the bubble's text (X11 core fonts would not show Japanese).
//!
//! Everything here runs on the GTK thread. The event handlers only touch `IconShared` (Cells),
//! never the `Ui` borrowed by the job queue, the same split as on Windows and macOS.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::Instant;

use gtk::glib::translate::ToGlibPtr;
use gtk::prelude::*;
use gtk::{cairo, gdk, glib};
use tiny_skia::Pixmap;
use tray_icon::menu::{ContextMenu, Menu};

use crate::icon_draw::{
    draw_floating, draw_kept, draw_rounded_panel, opaque_spans, to_premultiplied_bgra, SHAPE_MIN_ALPHA,
};
use crate::kept_bubble::{self, Layout, CAPTION_WIDTH, TEXT_LINES};
use crate::menu::TemplateList;
use crate::overlay_logic::{
    bubble_position, button_at, button_shown, fits, part_at, resized_position, resolve_position, scaled_size, tail,
    Gesture, MicButton, MicPart, Press, WheelSteps, SCALE_DEFAULT,
};
use crate::platform::{IconState, PlatformEvent, Rect, VoiceCue};
use crate::protocol::InputMode;
use crate::ripple::{Ripple, FRAME};

const BUBBLE_WIDTH: i32 = 320;
const BUBBLE_PADDING: i32 = 10;
/// Pango sizes are in 1024ths of a point.
const BUBBLE_FONT_SIZE: i32 = 10 * 1024;

fn new_popup(width: i32, height: i32) -> gtk::Window {
    let window = gtk::Window::new(gtk::WindowType::Popup);
    window.set_app_paintable(true);
    if let Some(visual) = WidgetExt::screen(&window).and_then(|s| s.rgba_visual()) {
        window.set_visual(Some(&visual));
    }
    window.set_decorated(false);
    window.set_accept_focus(false);
    window.set_focus_on_map(false);
    window.set_keep_above(true);
    window.set_skip_taskbar_hint(true);
    window.set_skip_pager_hint(true);
    window.set_default_size(width, height);
    window.resize(width, height);
    window
}

type Spans = Vec<(i32, i32, i32, i32)>;

extern "C" {
    fn gdk_x11_window_get_xid(window: *mut std::ffi::c_void) -> std::os::raw::c_ulong;
}

fn x11_window_id(window: &gtk::Window) -> Option<u32> {
    let gdk_window = window.window()?;
    let ptr: *mut gdk::ffi::GdkWindow = gdk_window.to_glib_none().0;
    let xid = unsafe { gdk_x11_window_get_xid(ptr.cast()) };
    u32::try_from(xid).ok().filter(|&id| id != 0)
}

/// Keeps an X11 SHAPE bounding mask synced with the drawn pixmap when no compositor is running,
/// so transparent corners are cut out instead of showing as black. Uses X11 SHAPE directly
/// (GTK3's `shape_combine_region` is ignored on X11) and caches the last spans to avoid
/// redundant requests on every redraw.
#[derive(Default)]
struct ShapeMask {
    applied: RefCell<Option<Spans>>,
}

impl ShapeMask {
    fn sync(&self, window: &gtk::Window, pm: &Pixmap) {
        let Some(xid) = x11_window_id(window) else {
            return;
        };
        let composited = WidgetExt::screen(window).is_some_and(|s| s.is_composited());
        if composited {
            if self.applied.borrow_mut().take().is_some() {
                super::x11::clear_window_shape(xid);
            }
            return;
        }
        // X11 SHAPE coordinates are in physical pixels (same as `pm`).
        let spans = opaque_spans(pm, 1, SHAPE_MIN_ALPHA);
        let mut applied = self.applied.borrow_mut();
        if applied.as_ref() == Some(&spans) {
            return;
        }
        super::x11::set_window_shape(xid, &spans);
        *applied = Some(spans);
    }
}

/// Clears the window to transparent and paints the pixmap (drawn at `scale` pixels per point).
fn paint(cr: &cairo::Context, pm: &Pixmap, scale: f64) {
    cr.set_operator(cairo::Operator::Source);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
    let _ = cr.paint();
    let (w, h) = (pm.width() as i32, pm.height() as i32);
    // Premultiplied BGRA is cairo's ARGB32 on little-endian machines; the stride is w * 4.
    let Ok(surface) =
        cairo::ImageSurface::create_for_data(to_premultiplied_bgra(pm), cairo::Format::ARgb32, w, h, w * 4)
    else {
        return;
    };
    surface.set_device_scale(scale, scale);
    cr.set_operator(cairo::Operator::Over);
    if cr.set_source_surface(&surface, 0.0, 0.0).is_ok() {
        let _ = cr.paint();
    }
}

/// Every monitor's work area (without panels and docks), primary first when there is one.
pub fn work_areas() -> (Vec<Rect>, Rect) {
    let Some(display) = gdk::Display::default() else {
        return (Vec::new(), Rect::default());
    };
    let to_rect = |r: gdk::Rectangle| Rect { x: r.x(), y: r.y(), width: r.width(), height: r.height() };
    let areas: Vec<Rect> =
        (0..display.n_monitors()).filter_map(|i| display.monitor(i)).map(|m| to_rect(m.workarea())).collect();
    let primary =
        display.primary_monitor().map(|m| to_rect(m.workarea())).or_else(|| areas.first().copied()).unwrap_or_default();
    (areas, primary)
}

fn root_point(p: (f64, f64)) -> (i32, i32) {
    (p.0.round() as i32, p.1.round() as i32)
}

struct IconShared {
    events: Sender<PlatformEvent>,
    window: gtk::Window,
    menu: Menu,
    /// The templates list to open next (`show_templates_menu`).
    templates: RefCell<Option<TemplateList>>,
    look: Cell<IconState>,
    /// The input mode, shown as a badge.
    mode: Cell<InputMode>,
    ripple: RefCell<Ripple>,
    /// Whether the ripple's timer runs, and when it last ticked.
    animating: Cell<bool>,
    last_frame: Cell<Instant>,
    /// What the pointer is on (`None`: off the mic).
    pointer: Cell<Option<MicPart>>,
    press: Cell<Option<Press>>,
    press_origin: Cell<(i32, i32)>,
    /// The corner button the press started on, if any.
    press_button: Cell<Option<MicButton>>,
    pos: Cell<(i32, i32)>,
    /// The window's side, and the size the user chose in percent.
    size: Cell<i32>,
    percent: Cell<u16>,
    /// Still where it goes by default (never dragged): a new size keeps it in the corner.
    at_default: Cell<bool>,
    wheel: Cell<WheelSteps>,
    shape: ShapeMask,
}

thread_local! {
    static ICON: RefCell<Option<Rc<IconShared>>> = const { RefCell::new(None) };
}

/// Opens the templates list at the pointer. Called from GTK's loop, not from a UI job.
pub fn show_templates_menu() {
    with_icon(|s| {
        let list = s.templates.borrow_mut().take();
        if let Some(list) = list {
            super::template_menu::open(list, s.events.clone(), &s.window);
        }
    });
}

fn with_icon(f: impl FnOnce(&IconShared)) {
    let icon = ICON.with(|slot| slot.borrow().clone());
    if let Some(s) = icon {
        f(&s);
    }
}

impl IconShared {
    fn draw(&self, cr: &cairo::Context) {
        let scale_u32 = self.window.scale_factor().max(1) as u32;
        let scale = f64::from(scale_u32);
        let px = (f64::from(self.size.get()) * scale).round() as u32;
        let rings = self.ripple.borrow().rings();
        let pm = draw_floating(px, self.look.get(), self.pointer.get(), self.mode.get(), &rings);
        paint(cr, &pm, scale);
        self.shape.sync(&self.window, &pm);
    }

    fn place(&self) {
        let (x, y) = self.pos.get();
        self.window.move_(x, y);
    }

    fn resize(&self, size: i32) {
        self.size.set(size);
        self.window.resize(size, size);
    }

    fn zoom(&self, delta: f64) {
        let mut wheel = self.wheel.get();
        let steps = wheel.add(delta, 1.0);
        self.wheel.set(wheel);
        if steps != 0 {
            let _ = self.events.send(PlatformEvent::IconZoom { steps });
        }
    }

    fn press(&self, at: (i32, i32)) {
        self.press.set(Some(Press::new(at)));
        self.press_origin.set(self.pos.get());
        self.press_button.set(self.button_under(at));
    }

    /// The corner button under the root point `at`, among those on screen now.
    fn button_under(&self, at: (i32, i32)) -> Option<MicButton> {
        let (x, y) = self.pos.get();
        let busy_or_hovered = self.pointer.get().is_some() || self.look.get() != IconState::Idle;
        let normal = self.mode.get() == InputMode::Normal;
        button_at((at.0 - x) as f32, (at.1 - y) as f32, self.size.get() as f32, |b| {
            button_shown(b, busy_or_hovered, normal)
        })
    }

    fn drag(&self, now: (i32, i32)) {
        if let Some(mut press) = self.press.get() {
            if press.moved(now) {
                let (dx, dy) = press.offset(now);
                let (ox, oy) = self.press_origin.get();
                self.pos.set((ox + dx, oy + dy));
                self.place();
            }
            self.press.set(Some(press));
        }
    }

    fn release(&self, at: (i32, i32)) {
        if let Some(press) = self.press.take() {
            let event = match press.release(at) {
                Gesture::Click => match self.press_button.take() {
                    Some(button) => PlatformEvent::MicButton(button),
                    None => PlatformEvent::ToggleRequested,
                },
                Gesture::Drag => {
                    self.at_default.set(false);
                    let (x, y) = self.pos.get();
                    PlatformEvent::IconMoved { x, y }
                }
            };
            let _ = self.events.send(event);
        }
    }

    /// The pointer is at the root point `at` over the mic: a new part is drawn and reported. While
    /// pressed the mic moves with the pointer, so the part stays the one pressed.
    fn point_at(&self, at: (i32, i32)) {
        if self.press.get().is_some() && self.pointer.get().is_some() {
            return;
        }
        let (x, y) = self.pos.get();
        let part = part_at((at.0 - x) as f32, (at.1 - y) as f32, self.size.get() as f32);
        if self.pointer.replace(Some(part)) != Some(part) {
            self.window.queue_draw();
            let _ = self.events.send(PlatformEvent::MicHover(Some(part)));
        }
    }

    fn pointer_left(&self) {
        if self.pointer.take().is_some() {
            self.window.queue_draw();
            let _ = self.events.send(PlatformEvent::MicHover(None));
        }
    }

    /// One step of the ripple; false (and the timer stops) once nothing is left to draw.
    fn frame(&self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame.replace(now)).as_secs_f32();
        self.ripple.borrow_mut().tick(dt);
        self.window.queue_draw();
        let active = self.ripple.borrow().active();
        self.animating.set(active);
        active
    }
}

fn wire_icon(window: &gtk::Window) {
    window.add_events(
        gdk::EventMask::BUTTON_PRESS_MASK
            | gdk::EventMask::BUTTON_RELEASE_MASK
            | gdk::EventMask::POINTER_MOTION_MASK
            | gdk::EventMask::ENTER_NOTIFY_MASK
            | gdk::EventMask::LEAVE_NOTIFY_MASK
            | gdk::EventMask::SCROLL_MASK
            | gdk::EventMask::SMOOTH_SCROLL_MASK,
    );
    window.connect_draw(|_, cr| {
        with_icon(|s| s.draw(cr));
        glib::Propagation::Stop
    });
    window.connect_realize(|w| {
        if let (Some(gdk_window), Some(display)) = (w.window(), gdk::Display::default()) {
            gdk_window.set_cursor(gdk::Cursor::for_display(&display, gdk::CursorType::Hand2).as_ref());
        }
    });
    window.connect_button_press_event(|w, ev| {
        match ev.button() {
            1 => with_icon(|s| s.press(root_point(ev.root()))),
            3 => {
                let menu = ICON.with(|slot| slot.borrow().as_ref().map(|s| s.menu.clone()));
                if let Some(menu) = menu {
                    menu.show_context_menu_for_gtk_window(w, None);
                }
            }
            _ => {}
        }
        glib::Propagation::Stop
    });
    window.connect_motion_notify_event(|_, ev| {
        with_icon(|s| {
            s.point_at(root_point(ev.root()));
            s.drag(root_point(ev.root()));
        });
        glib::Propagation::Stop
    });
    window.connect_button_release_event(|_, ev| {
        if ev.button() == 1 {
            with_icon(|s| s.release(root_point(ev.root())));
        }
        glib::Propagation::Stop
    });
    // Ctrl+wheel resizes the mic. Up is away from the user: bigger.
    window.connect_scroll_event(|_, ev| {
        if ev.state().contains(gdk::ModifierType::CONTROL_MASK) {
            let delta = match ev.direction() {
                gdk::ScrollDirection::Up => 1.0,
                gdk::ScrollDirection::Down => -1.0,
                gdk::ScrollDirection::Smooth => -ev.delta().1,
                _ => 0.0,
            };
            with_icon(|s| s.zoom(delta));
        }
        glib::Propagation::Stop
    });
    window.connect_enter_notify_event(|_, ev| {
        with_icon(|s| s.point_at(root_point(ev.root())));
        glib::Propagation::Proceed
    });
    window.connect_leave_notify_event(|_, _| {
        with_icon(|s| s.pointer_left());
        glib::Propagation::Proceed
    });
}

struct Bubble {
    window: gtk::Window,
    /// Holds the labels where the kept words' layout puts them.
    fixed: gtk::Fixed,
    label: gtk::Label,
    /// The kept words' caption and buttons' labels (plan C11), hidden otherwise.
    caption: gtk::Label,
    copy: gtk::Label,
    insert: gtk::Label,
    /// The panel behind the text, in points.
    size: Rc<Cell<(i32, i32)>>,
    /// Set while the bubble shows kept words: what its drawing and its clicks follow.
    kept: Rc<Cell<Option<Layout>>>,
    shown: bool,
}

fn markup(text: &str) -> String {
    markup_in(text, kept_bubble::TEXT_COLOR, BUBBLE_FONT_SIZE)
}

fn markup_in(text: &str, rgb: (u8, u8, u8), size: i32) -> String {
    let (r, g, b) = rgb;
    format!("<span foreground=\"#{r:02x}{g:02x}{b:02x}\" size=\"{size}\">{}</span>", glib::markup_escape_text(text))
}

/// A label of the kept words' bubble: shown only with them.
fn kept_label(fixed: &gtk::Fixed) -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_xalign(0.0);
    label.set_no_show_all(true);
    fixed.put(&label, 0, 0);
    label
}

/// Clicks on the kept words' buttons: one counts when the press started and ended on it.
fn wire_bubble(window: &gtk::Window, kept: &Rc<Cell<Option<Layout>>>, events: Sender<PlatformEvent>) {
    window.add_events(gdk::EventMask::BUTTON_PRESS_MASK | gdk::EventMask::BUTTON_RELEASE_MASK);
    let pressed = Rc::new(Cell::new(None));
    {
        let (kept, pressed) = (kept.clone(), pressed.clone());
        window.connect_button_press_event(move |_, ev| {
            let (x, y) = ev.position();
            pressed.set(kept.get().and_then(|l| l.button_at(x as f32, y as f32)));
            glib::Propagation::Stop
        });
    }
    let kept = kept.clone();
    window.connect_button_release_event(move |_, ev| {
        let (x, y) = ev.position();
        let here = kept.get().and_then(|l| l.button_at(x as f32, y as f32));
        if let Some(button) = pressed.take().filter(|b| ev.button() == 1 && here == Some(*b)) {
            let _ = events.send(PlatformEvent::KeptButton(button));
        }
        glib::Propagation::Stop
    });
}

pub struct Overlay {
    icon: Rc<IconShared>,
    bubble: Bubble,
    shown: bool,
}

impl Overlay {
    pub fn new(events: Sender<PlatformEvent>, menu: Menu) -> Overlay {
        let bubble_events = events.clone();
        let side = scaled_size(SCALE_DEFAULT, 1.0);
        let window = new_popup(side, side);
        wire_icon(&window);
        let icon = Rc::new(IconShared {
            events,
            window,
            menu,
            templates: RefCell::new(None),
            look: Cell::new(IconState::Idle),
            mode: Cell::new(InputMode::Normal),
            ripple: RefCell::new(Ripple::default()),
            animating: Cell::new(false),
            last_frame: Cell::new(Instant::now()),
            pointer: Cell::new(None),
            press: Cell::new(None),
            press_origin: Cell::new((0, 0)),
            press_button: Cell::new(None),
            pos: Cell::new((0, 0)),
            size: Cell::new(side),
            percent: Cell::new(SCALE_DEFAULT),
            at_default: Cell::new(true),
            wheel: Cell::new(WheelSteps::default()),
            shape: ShapeMask::default(),
        });
        ICON.with(|slot| *slot.borrow_mut() = Some(icon.clone()));

        let bubble_window = new_popup(BUBBLE_WIDTH, 40);
        let label = gtk::Label::new(None);
        label.set_line_wrap(true);
        label.set_line_wrap_mode(gtk::pango::WrapMode::WordChar);
        label.set_xalign(0.0);
        label.set_margin_start(BUBBLE_PADDING);
        label.set_margin_end(BUBBLE_PADDING);
        label.set_margin_top(BUBBLE_PADDING);
        label.set_margin_bottom(BUBBLE_PADDING);
        label.set_size_request(BUBBLE_WIDTH - BUBBLE_PADDING * 2, -1);
        let fixed = gtk::Fixed::new();
        fixed.put(&label, 0, 0);
        // GTK measures hidden children as zero. Show the label without mapping the window.
        label.show();
        let caption = kept_label(&fixed);
        caption.set_line_wrap(true);
        caption.set_line_wrap_mode(gtk::pango::WrapMode::WordChar);
        caption.set_size_request(CAPTION_WIDTH as i32, -1);
        let copy = kept_label(&fixed);
        let insert = kept_label(&fixed);
        bubble_window.add(&fixed);
        let size = Rc::new(Cell::new((BUBBLE_WIDTH, 40)));
        let kept = Rc::new(Cell::new(None));
        {
            let (size, kept) = (size.clone(), kept.clone());
            let shape = ShapeMask::default();
            // The panel first; the labels draw themselves after (Proceed).
            bubble_window.connect_draw(move |w, cr| {
                let scale_u32 = w.scale_factor().max(1) as u32;
                let scale = f64::from(scale_u32);
                let panel = match kept.get() {
                    Some(layout) => draw_kept(&layout, scale as f32),
                    None => {
                        let (bw, bh) = size.get();
                        draw_rounded_panel(
                            (bw as f64 * scale).round() as u32,
                            (bh as f64 * scale).round() as u32,
                            (10.0 * scale) as f32,
                            (255, 255, 255, 250),
                        )
                    }
                };
                paint(cr, &panel, scale);
                shape.sync(w, &panel);
                glib::Propagation::Proceed
            });
        }
        wire_bubble(&bubble_window, &kept, bubble_events);
        let bubble = Bubble { window: bubble_window, fixed, label, caption, copy, insert, size, kept, shown: false };
        Overlay { icon, bubble, shown: false }
    }

    /// Shows the mic in `look`, at the saved position when it is still on a screen.
    pub fn show(&mut self, look: IconState, saved: Option<(i32, i32)>) {
        if !self.shown {
            let size = scaled_size(self.icon.percent.get(), 1.0);
            self.icon.resize(size);
            let (areas, primary) = work_areas();
            self.icon.pos.set(resolve_position(saved, size, &areas, primary));
            self.icon.at_default.set(saved.is_none_or(|p| !fits(p, size, &areas)));
            self.icon.place();
        }
        self.icon.look.set(look);
        self.icon.ripple.borrow_mut().set_recording(look == IconState::Recording);
        self.icon.window.queue_draw();
        if !self.shown {
            self.icon.window.show_all();
            self.shown = true;
        }
    }

    pub fn set_look(&mut self, look: IconState) {
        self.icon.look.set(look);
        self.icon.ripple.borrow_mut().set_recording(look == IconState::Recording);
        if self.shown {
            self.icon.window.queue_draw();
        }
    }

    pub fn look(&self) -> IconState {
        self.icon.look.get()
    }

    /// The mic's size in percent. On screen it changes around its centre (or stays in the
    /// corner); a moved mic reports where it went so the position is saved.
    pub fn set_scale(&mut self, percent: u16) {
        if self.icon.percent.replace(percent) == percent || !self.shown {
            return;
        }
        self.hide_bubble();
        let old = self.icon.size.get();
        let new = scaled_size(percent, 1.0);
        let (areas, primary) = work_areas();
        let at_default = self.icon.at_default.get();
        let pos = resized_position(self.icon.pos.get(), old, new, at_default, &areas, primary);
        self.icon.resize(new);
        self.icon.pos.set(pos);
        self.icon.place();
        self.icon.window.queue_draw();
        if !at_default {
            let _ = self.icon.events.send(PlatformEvent::IconMoved { x: pos.0, y: pos.1 });
        }
    }

    pub fn set_templates(&mut self, list: TemplateList) {
        *self.icon.templates.borrow_mut() = Some(list);
    }

    pub fn set_mode(&mut self, mode: InputMode) {
        if self.icon.mode.replace(mode) != mode && self.shown {
            self.icon.window.queue_draw();
        }
    }

    /// The ripple follows what the recognizer heard (only while the mic is on screen).
    pub fn voice_cue(&mut self, cue: VoiceCue) {
        if !self.shown {
            return;
        }
        self.icon.ripple.borrow_mut().cue(cue);
        if self.icon.ripple.borrow().active() && !self.icon.animating.replace(true) {
            self.icon.last_frame.set(Instant::now());
            glib::timeout_add_local(FRAME, || {
                let mut going = false;
                with_icon(|s| going = s.frame());
                if going {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                }
            });
        }
    }

    pub fn hide(&mut self) {
        self.icon.window.hide();
        self.shown = false;
        self.hide_bubble();
    }

    pub fn is_shown(&self) -> bool {
        self.shown
    }

    fn text_height(&self, text: &str) -> i32 {
        self.bubble.label.set_markup(&markup(text));
        let (_, natural) = self.bubble.label.preferred_height_for_width(BUBBLE_WIDTH);
        natural - BUBBLE_PADDING * 2
    }

    /// At most `max_lines`; a longer text loses its start (live text: the latest words matter).
    pub fn show_bubble(&mut self, text: &str, max_lines: i32) {
        self.leave_kept();
        let max_height = self.text_height("Xg") * max_lines + 1;
        let mut shown = text.to_string();
        let mut limit = text.chars().count();
        let text_height = loop {
            let h = self.text_height(&shown);
            if h <= max_height || limit <= 4 {
                break h.min(max_height);
            }
            limit = (limit * 4 / 5).max(4);
            shown = tail(text, limit);
        };
        let height = text_height + BUBBLE_PADDING * 2;
        self.bubble.size.set((BUBBLE_WIDTH, height));
        self.bubble.window.resize(BUBBLE_WIDTH, height);

        let (areas, primary) = work_areas();
        let size = (BUBBLE_WIDTH, height);
        let (x, y) = bubble_position(self.icon.pos.get(), self.icon.size.get(), size, 8, &areas, primary);
        self.bubble.window.move_(x, y);
        self.bubble.window.queue_draw();
        if !self.bubble.shown {
            self.bubble.window.show_all();
            self.bubble.shown = true;
        }
    }

    /// The kept words' bubble (plan C11) above the mic, with its buttons.
    pub fn show_kept(&mut self, kept: &crate::kept_bubble::KeptView) {
        let words = kept.text.as_str();
        // The words: at most TEXT_LINES, the latest, as the speech bubble shows them.
        let max_height = self.text_height("Xg") * TEXT_LINES + 1;
        let mut shown = words.to_string();
        let mut limit = words.chars().count();
        let words_height = loop {
            let h = self.text_height(&shown);
            if h <= max_height || limit <= 4 {
                break h.min(max_height);
            }
            limit = (limit * 4 / 5).max(4);
            shown = tail(words, limit);
        };
        let b = &self.bubble;
        let small = BUBBLE_FONT_SIZE - 1024;
        let labels = kept.labels();
        b.caption.set_markup(&markup_in(&labels[0], kept_bubble::CAPTION_COLOR, small));
        b.copy.set_markup(&markup_in(&labels[1], kept_bubble::COPY_LABEL_COLOR, small));
        b.insert.set_markup(&markup_in(&labels[2], kept_bubble::INSERT_LABEL_COLOR, small));
        b.caption.show();
        b.copy.show();
        b.insert.set_visible(!kept.copy_only);
        let (_, caption_height) = b.caption.preferred_height_for_width(CAPTION_WIDTH as i32);
        let (_, copy_width) = b.copy.preferred_width();
        let (_, insert_width) = if kept.copy_only { (0, 0) } else { b.insert.preferred_width() };
        let (_, button_height) = b.copy.preferred_height();
        let layout = kept_bubble::layout(
            caption_height as f32,
            words_height as f32,
            copy_width as f32,
            (!kept.copy_only).then_some(insert_width as f32),
        );

        let at = |v: f32| v.round() as i32;
        b.fixed.move_(&b.caption, at(layout.caption.x), at(layout.caption.y));
        // The words' label keeps its padding as a margin.
        b.fixed.move_(&b.label, at(layout.text.x) - BUBBLE_PADDING, at(layout.text.y) - BUBBLE_PADDING);
        for (label, width, area) in [(&b.copy, copy_width, layout.copy), (&b.insert, insert_width, layout.insert)] {
            if area.width == 0.0 {
                continue;
            }
            let x = at(area.x + (area.width - width as f32) / 2.0);
            let y = at(area.y + (area.height - button_height as f32) / 2.0);
            b.fixed.move_(label, x, y);
        }

        let size = (at(layout.width), at(layout.height));
        b.kept.set(Some(layout));
        b.size.set(size);
        b.window.resize(size.0, size.1);
        let (areas, primary) = work_areas();
        let (x, y) = bubble_position(self.icon.pos.get(), self.icon.size.get(), size, 8, &areas, primary);
        b.window.move_(x, y);
        b.window.queue_draw();
        if !self.bubble.shown {
            self.bubble.window.show_all();
            self.bubble.shown = true;
        }
    }

    /// Back to a bubble that only says something: no buttons.
    fn leave_kept(&mut self) {
        let b = &self.bubble;
        if b.kept.take().is_none() {
            return;
        }
        b.fixed.move_(&b.label, 0, 0);
        for extra in [&b.caption, &b.copy, &b.insert] {
            extra.hide();
        }
    }

    pub fn hide_bubble(&mut self) {
        self.leave_kept();
        if self.bubble.shown {
            self.bubble.window.hide();
            self.bubble.shown = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display"]
    fn first_message_and_kept_words_use_visible_label_sizes() {
        gtk::init().unwrap();
        let (events, _) = std::sync::mpsc::channel();
        let mut overlay = Overlay::new(events, Menu::new());
        let b = &mut overlay.bubble;
        b.window.remove(&b.fixed);
        b.window = gtk::OffscreenWindow::new().upcast();
        b.window.add(&b.fixed);

        for copy_only in [true, false, true] {
            let text = crate::i18n::t("native_bubbleConnecting");
            overlay.show_bubble(&text, crate::platform::MESSAGE_LINES);
            let b = &overlay.bubble;
            assert_eq!(b.label.text().as_str(), text);
            assert_eq!(b.size.get().1, b.label.preferred_height_for_width(BUBBLE_WIDTH).1);
            assert!(b.size.get().1 > BUBBLE_PADDING * 2);
            assert!(!b.caption.is_visible() && !b.copy.is_visible() && !b.insert.is_visible());

            overlay.hide_bubble();
            overlay.show_kept(&kept_bubble::KeptView { text: "Xg".into(), copy_only });
            let b = &overlay.bubble;
            let layout = b.kept.get().unwrap();
            assert!(b.caption.is_visible() && b.copy.is_visible());
            assert_eq!(b.insert.is_visible(), !copy_only);
            assert!(layout.caption.height > 0.0 && layout.text.height > 0.0);
            assert!(layout.copy.width > b.copy.preferred_width().1 as f32);
            if copy_only {
                assert_eq!(layout.insert.width, 0.0);
            } else {
                assert!(layout.insert.width > b.insert.preferred_width().1 as f32);
            }
        }
        overlay.hide_bubble();
    }
}
