//! Linux (child plan C7): the tray (AppIndicator, on GTK's loop), the global shortcut (X11 only;
//! GNOME on Wayland gets a custom shortcut from `vtype install`), typing (XTest on X11, the
//! three-step fallback on Wayland), AT-SPI for password fields, and the floating mic on X11.
//!
//! There is no Linux desktop to try this on: CI builds, lints and tests it, and the parent plan's
//! checklist lists what only a Linux desktop can show.

mod atspi_focus;
pub mod gnome;
mod overlay;
mod system;
mod template_menu;
mod ui;
mod wayland;
mod x11;

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use gtk::{gdk, glib::prelude::ObjectExt, Clipboard, TargetEntry, TargetFlags};

use super::{FieldInfo, IconState, InjectOutcome, Platform, PlatformError, PlatformEvent, TrayState, MESSAGE_LINES};
use crate::config::{InjectMethod, TerminalNewlines};
use crate::linux_setup::{current_session, resolve_x11_field, Session};

pub struct LinuxPlatform {
    shared: Arc<ui::Shared>,
    session: Session,
    focus: atspi_focus::Tracker,
    notes: Mutex<Vec<(String, String)>>,
}

impl LinuxPlatform {
    pub fn new() -> Self {
        LinuxPlatform {
            shared: Arc::new(ui::Shared::default()),
            session: current_session(),
            focus: atspi_focus::Tracker::default(),
            notes: Mutex::new(Vec::new()),
        }
    }

    fn still_focused(&self, start: &FieldInfo) -> bool {
        if start.focus_key.is_none() || !self.focus.confirm(self.session == Session::X11) {
            return false;
        }
        let current = self.focused_field();
        current.focus_key == start.focus_key
            && current.is_password != Some(true)
            && current.is_text_field == start.is_text_field
            && current.is_terminal == start.is_terminal
    }

    fn note(&self, name: &str, value: String) {
        let mut notes = self.notes.lock().unwrap_or_else(|e| e.into_inner());
        notes.retain(|(k, _)| k != name);
        notes.push((name.to_string(), value));
    }
}

impl Platform for LinuxPlatform {
    fn run_event_loop(&self, events: Sender<PlatformEvent>) -> Result<(), PlatformError> {
        self.note("session", format!("{:?}", self.session));
        self.focus.start();
        ui::run(self.shared.clone(), events, self.session)
    }

    fn quit(&self) {
        self.shared.run(|_| ui::quit());
    }

    fn set_tray(&self, state: &TrayState) {
        let state = state.clone();
        self.shared.run(move |ui| ui.set_tray(state));
    }

    fn register_hotkey(&self, spec: &str) -> Result<(), PlatformError> {
        // Wayland does not let an app grab keys; GNOME gets a custom shortcut at install instead.
        if self.session != Session::X11 {
            return Err(PlatformError::Unsupported);
        }
        let parsed = crate::hotkey::parse(spec).map_err(PlatformError::Failed)?;
        self.shared
            .call(move |ui| ui.register_hotkey(&parsed))
            .unwrap_or_else(|| Err(PlatformError::Failed("the UI thread did not answer".into())))
    }

    fn inject_text(&self, text: &str, method: InjectMethod) -> Result<InjectOutcome, PlatformError> {
        self.inject_text_guarded(text, method, TerminalNewlines::Block, &|| true)
    }

    fn inject_text_guarded(
        &self,
        text: &str,
        method: InjectMethod,
        newlines: TerminalNewlines,
        should_continue: &dyn Fn() -> bool,
    ) -> Result<InjectOutcome, PlatformError> {
        let start = self.focused_field();
        let check = || should_continue() && self.still_focused(&start);
        match self.session {
            Session::X11 => x11::inject_guarded(text, method, &self.shared, &check),
            Session::Wayland => {
                let mut routes = wayland::Routes {
                    focus: &self.focus,
                    shared: &self.shared,
                    clipboard_at_start: self.shared.call(|_| clipboard_version()),
                };
                let result = crate::wayland_inject::inject_wayland_guarded(text, newlines, &mut routes, &check);
                self.note("wayland_inject", result.trail);
                result.outcome
            }
            Session::Unknown => Err(PlatformError::Unsupported),
        }
    }

    fn press_keys(&self, keys: super::EditKeys) -> Result<(), PlatformError> {
        // Wayland does not let an app press keys in another one (typing there has its own fallback).
        match self.session {
            Session::X11 => {
                let start = self.focused_field();
                x11::press_keys(keys, &|| self.still_focused(&start))
            }
            _ => Err(PlatformError::Unsupported),
        }
    }

    fn copy_selection(&self) -> Result<Option<String>, PlatformError> {
        match self.session {
            Session::X11 => {
                let window = x11::focused_window().0.ok_or(PlatformError::Unsupported)?;
                self.focus.selected_text(|| x11::focused_window().0 == Some(window))
            }
            _ => Err(PlatformError::Unsupported),
        }
    }

    fn show_templates(&self, list: &crate::menu::TemplateList) {
        let list = list.clone();
        self.shared.run(move |ui| ui.show_templates(list));
    }

    fn refresh_templates(&self, list: &crate::menu::TemplateList) {
        let list = list.clone();
        self.shared.run(move |ui| ui.refresh_templates(list));
    }

    fn focused_field(&self) -> FieldInfo {
        let mut field = self.focus.field();
        if self.session == Session::X11 {
            let (window, terminal) = x11::focused_window();
            field.focus_key = window.map(|id| format!("{id}\0{}", field.focus_key.as_deref().unwrap_or_default()));
            return resolve_x11_field(field, terminal);
        }
        field
    }

    fn show_icon(&self, state: IconState, position: Option<(i32, i32)>) {
        self.shared.run(move |ui| ui.show_icon(state, position));
    }

    fn hide_icon(&self) {
        self.shared.run(|ui| ui.hide_icon());
    }

    fn set_icon_scale(&self, percent: u16) {
        self.shared.run(move |ui| ui.set_icon_scale(percent));
    }

    fn voice_cue(&self, cue: super::VoiceCue) {
        self.shared.run(move |ui| ui.voice_cue(cue));
    }

    fn show_bubble(&self, text: &str) {
        let text = text.to_string();
        self.shared.run(move |ui| ui.show_bubble(&text));
    }

    fn hide_bubble(&self) {
        self.shared.run(|ui| ui.hide_bubble());
    }

    fn tell(&self, text: &str, hold: Duration, or_notify: bool) {
        let text = text.to_string();
        self.shared.run(move |ui| {
            if !ui.show_bubble_for(&text, hold, MESSAGE_LINES) && or_notify {
                // Off GTK's thread: the notification goes over D-Bus and may take a moment.
                std::thread::spawn(move || system::notify("vtype", &text));
            }
        });
    }

    /// Only X11 has the floating mic to keep words above.
    fn keeps_words(&self) -> bool {
        self.session == Session::X11
    }

    fn show_kept(&self, text: Option<crate::kept_bubble::KeptView>) {
        self.shared.run(move |ui| ui.show_kept(text));
    }

    fn autostart(&self) -> Result<super::Autostart, PlatformError> {
        system::autostart()
    }

    fn set_autostart(&self, enabled: bool) -> Result<(), PlatformError> {
        system::set_autostart(enabled)
    }

    fn autostart_here(&self) {
        system::autostart_here()
    }

    fn launch_chrome(&self, args: &[String]) -> Result<(), PlatformError> {
        system::launch_chrome(args)
    }

    fn hidden_page_has_taskbar_button(&self) -> bool {
        // On X11, launch_chrome removes the hidden speech window from the taskbar/pager and
        // iconifies it; keeping taskbar=0 also prevents stray focus from opening settings.
        self.session != Session::X11
    }

    fn open_url(&self, url: &str) -> Result<(), PlatformError> {
        system::open_url(url)
    }

    fn copy_to_clipboard(&self, text: &str) -> Result<(), PlatformError> {
        system::copy_to_clipboard(text)
    }

    fn copy_unrecorded(&self, text: &str) -> Result<(), PlatformError> {
        copy_fallback(&self.shared, text, None)
    }

    fn os_description(&self) -> String {
        system::os_description()
    }

    fn ui_language(&self) -> String {
        super::language_from_env()
    }

    fn platform_notes(&self) -> Vec<(String, String)> {
        let mut notes = self.notes.lock().unwrap_or_else(|e| e.into_inner()).clone();
        notes.push(("atspi".to_string(), self.focus.status()));
        notes
    }
}

/// Release every attempted key in reverse order, even if focus moves or a reply gets lost.
/// Only the final key (V in a paste) can have put text in.
fn key_chord<K: Copy>(
    ctrl: Option<K>,
    shift: Option<K>,
    key: K,
    check: &dyn Fn() -> bool,
    mut send: impl FnMut(K, bool) -> bool,
) -> Result<(), PlatformError> {
    let mut held = Vec::with_capacity(3);
    let mut partly_in = false;
    let mut ok = true;
    for (key, action) in [(ctrl, false), (shift, false), (Some(key), true)] {
        let Some(key) = key else { continue };
        if !check() {
            ok = false;
            break;
        }
        held.push(key);
        partly_in = action;
        if !send(key, true) {
            ok = false;
            break;
        }
    }
    for key in held.into_iter().rev() {
        ok &= send(key, false);
    }
    if ok {
        Ok(())
    } else {
        Err(PlatformError::FocusChanged { partly_in })
    }
}

/// GTK drops the data provider when another copy takes the selection, even a copy of the
/// very same text. Keep only a weak reference outside that provider.
struct TemporaryClipboard {
    owner: Weak<String>,
    window: Option<gtk::glib::SendWeakRef<gdk::Window>>,
    previous: Vec<Format>,
}

struct Format {
    target: String,
    kind: String,
    bytes: Vec<u8>,
}

const PRIVATE: &str = "x-kde-passwordManagerHint";
const TEXT: &[&str] = &["UTF8_STRING", "text/plain;charset=utf-8", "text/plain", "STRING", "TEXT", "COMPOUND_TEXT"];

/// TARGETS etc. are supplied by GTK. Never request commands (notably DELETE), handles such
/// as PIXMAP, or formats we cannot offer again. A manual paste fallback will not restore
/// anything, so do not use it to replace images or rich text.
fn save_formats(
    targets: &[String],
    temporary: bool,
    mut read: impl FnMut(&str) -> Option<(String, Vec<u8>)>,
) -> Option<Vec<Format>> {
    let mut saved = Vec::new();
    for target in targets {
        match target.as_str() {
            "TARGETS" | "TIMESTAMP" | "MULTIPLE" | "SAVE_TARGETS" => continue,
            name if TEXT.iter().any(|s| name.eq_ignore_ascii_case(s)) || name == PRIVATE => {}
            name if temporary
                && (name.starts_with("image/") || name.starts_with("text/") || name == "application/rtf") => {}
            _ => return None,
        }
        let (kind, bytes) = read(target)?;
        saved.push(Format { target: target.clone(), kind, bytes });
    }
    (!saved.is_empty() || targets.is_empty()).then_some(saved)
}

fn snapshot(board: &Clipboard, temporary: bool) -> Option<Vec<Format>> {
    let targets = match board.wait_for_targets() {
        Some(atoms) if !atoms.is_empty() && atoms.iter().all(|a| a.value() != 0) => {
            atoms.into_iter().map(|a| a.name().to_string()).collect()
        }
        // A failed read does not mean empty. X11 can tell us that there is no owner.
        _ if current_session() == Session::X11 && x11::clipboard_empty() => Vec::new(),
        _ => return None,
    };
    save_formats(&targets, temporary, |target| {
        let data = board.wait_for_contents(&gdk::Atom::intern(target))?;
        (data.format() == 8 && data.length() >= 0 && data.data_type().value() != 0)
            .then(|| (data.data_type().name().to_string(), data.data()))
    })
}

/// The portal can stay open while the user copies something. Track these changes before
/// offering any data, including changes dispatched by GTK while waiting for each format.
fn clipboard_version() -> u64 {
    use std::{cell::Cell, rc::Rc};
    thread_local! {
        static VERSION: Rc<Cell<u64>> = {
            let version = Rc::new(Cell::new(0u64));
            let count = version.clone();
            Clipboard::get(&gdk::SELECTION_CLIPBOARD).connect_local("owner-change", false, move |_| {
                count.set(count.get().wrapping_add(1));
                None
            });
            version
        };
    }
    VERSION.with(|v| v.get())
}

fn unchanged<T>(initial: Option<u64>, version: impl Fn() -> u64, read: impl FnOnce() -> T) -> Result<T, PlatformError> {
    let before = version();
    let stop = PlatformError::ClipboardUnavailable;
    if initial.is_some_and(|start| start != before) {
        return Err(stop);
    }
    let data = read();
    if version() == before {
        Ok(data)
    } else {
        Err(stop)
    }
}

fn offer(text: String, temporary: bool, initial: Option<u64>) -> Result<TemporaryClipboard, PlatformError> {
    let board = Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    let previous = unchanged(initial, clipboard_version, || snapshot(&board, temporary))?;
    // Only Wayland has a keyboard route left. An ordinary failure on X11 would make
    // the daemon try to copy again over the data we could not read.
    let previous = previous.ok_or_else(|| {
        if temporary && current_session() == Session::Wayland {
            PlatformError::failed("clipboard formats unavailable")
        } else {
            PlatformError::ClipboardUnavailable
        }
    })?;
    let text = Arc::new(text);
    let owner = Arc::downgrade(&text);
    let mut targets: Vec<_> = TEXT.iter().map(|name| TargetEntry::new(name, TargetFlags::empty(), 0)).collect();
    targets.push(TargetEntry::new(PRIVATE, TargetFlags::empty(), 1));
    let ok = board.set_with_data(&targets, move |_, data, info| {
        if info == 0 {
            data.set_text(&text);
        } else {
            data.set(&data.target(), 8, b"secret");
        }
    });
    if !ok {
        return Err(PlatformError::ClipboardUnavailable);
    }
    let window = gdk::selection_owner_get(&gdk::SELECTION_CLIPBOARD).map(|w| w.downgrade().into());
    Ok(TemporaryClipboard { owner, window, previous })
}

impl TemporaryClipboard {
    fn ours(&self) -> bool {
        self.owner.strong_count() != 0
    }

    fn restore_if_ours(self, same_window: bool, restore: impl FnOnce(Vec<Format>) -> bool) -> bool {
        !self.ours() || (same_window && restore(self.previous))
    }

    // The selection can have changed before GTK dispatches the provider's clear callback.
    fn same_window(window: &Option<gtk::glib::SendWeakRef<gdk::Window>>) -> bool {
        let current = gdk::selection_owner_get(&gdk::SELECTION_CLIPBOARD);
        match window {
            Some(w) => w.upgrade().is_some_and(|window| current == Some(window)),
            // A compositor need not expose an owner window. Still require the exact GTK provider.
            None => current.is_none() && current_session() == Session::Wayland,
        }
    }

    fn restore(self) -> bool {
        let board = Clipboard::get(&gdk::SELECTION_CLIPBOARD);
        let same = Self::same_window(&self.window);
        self.restore_if_ours(same, |previous| {
            if previous.is_empty() {
                board.clear();
                return true;
            }
            let targets: Vec<_> = previous
                .iter()
                .enumerate()
                .map(|(i, f)| TargetEntry::new(&f.target, TargetFlags::empty(), i as u32))
                .collect();
            board.set_with_data(&targets, move |_, data, i| {
                let f = &previous[i as usize];
                data.set(&gdk::Atom::intern(&f.kind), 8, &f.bytes);
            })
        })
    }
}

/// Hand the snapshot to the waiting worker. If it timed out while GTK was reading,
/// undo the offer here instead of leaving the text on the clipboard.
fn offer_on_ui(
    shared: &Arc<ui::Shared>,
    text: &str,
    temporary: bool,
    initial: Option<u64>,
) -> Result<TemporaryClipboard, PlatformError> {
    let text = text.to_string();
    let (tx, rx) = std::sync::mpsc::sync_channel(0);
    shared.run(move |_| {
        if let Err(std::sync::mpsc::SendError(Ok(saved))) = tx.send(offer(text, temporary, initial)) {
            saved.restore();
        }
    });
    rx.recv_timeout(Duration::from_secs(10)).map_err(|_| PlatformError::ClipboardUnavailable)?
}

fn with_clipboard(
    shared: &Arc<ui::Shared>,
    text: &str,
    initial: Option<u64>,
    check: &dyn Fn() -> bool,
    press: impl FnOnce(&dyn Fn() -> bool) -> Result<(), PlatformError>,
) -> Result<(), PlatformError> {
    if !check() {
        return Err(PlatformError::FocusChanged { partly_in: false });
    }
    let saved = offer_on_ui(shared, text, true, initial)?;
    let result = press(&|| {
        let window = saved.window.clone();
        shared.call(move |_| TemporaryClipboard::same_window(&window)) == Some(true) && check() && saved.ours()
    });
    let partly_in = !matches!(result, Err(PlatformError::FocusChanged { partly_in: false }));
    if partly_in {
        std::thread::sleep(Duration::from_millis(300));
    }
    if shared.call(move |_| saved.restore()) != Some(true) {
        return Err(PlatformError::ClipboardRestoreFailed { paste_sent: partly_in });
    }
    result
}

fn copy_fallback(shared: &Arc<ui::Shared>, text: &str, initial: Option<u64>) -> Result<(), PlatformError> {
    offer_on_ui(shared, text, false, initial).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn stops_before_v_but_releases_the_modifiers() {
        let focus = Cell::new(true);
        let mut keys = Vec::new();
        let result = key_chord(Some(1), Some(2), 3, &|| focus.get(), |key, down| {
            keys.push((key, down));
            if key == 2 {
                focus.set(false);
            }
            true
        });
        assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: false }));
        assert_eq!(keys, [(1, true), (2, true), (2, false), (1, false)]);
    }

    #[test]
    fn losing_a_reply_during_or_after_v_is_not_a_safe_retry() {
        for failure in 1..=4 {
            let mut keys = Vec::new();
            let result = key_chord(Some(1), None, 3, &|| true, |key, down| {
                keys.push((key, down));
                keys.len() != failure
            });
            assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: failure >= 2 }));
            assert_eq!(keys.last(), Some(&(1, false)));
            assert_eq!(keys.len(), if failure == 1 { 2 } else { 4 });
        }
    }

    #[test]
    fn a_copy_during_approval_or_snapshot_prevents_the_offer() {
        let stop = Err(PlatformError::ClipboardUnavailable);
        let version = Cell::new(3);
        let read = |start| unchanged(Some(start), || version.get(), || "text");
        assert_eq!(read(2), stop);
        assert_eq!(read(3), Ok("text"));
        assert_eq!(
            unchanged(
                None,
                || version.get(),
                || {
                    version.set(4);
                    "text"
                }
            ),
            stop
        );
    }

    #[test]
    fn restore_needs_all_formats_and_the_exact_provider() {
        let targets = ["TARGETS", "UTF8_STRING", "text/html", "image/png"].map(String::from);
        let read = |name: &str| Some((name.to_string(), name.as_bytes().to_vec()));
        assert!(save_formats(&targets, true, |name| if name == "text/html" { None } else { read(name) }).is_none());
        assert!(save_formats(&targets, false, read).is_none());
        assert!(save_formats(&["DELETE".into()], true, |_| panic!()).is_none());
        let owner = Arc::new(String::from("same"));
        let saved = || TemporaryClipboard {
            owner: Arc::downgrade(&owner),
            window: None,
            previous: save_formats(&targets, true, read).unwrap(),
        };
        assert!(saved().restore_if_ours(true, |formats| {
            assert_eq!(formats.len(), 3);
            assert_eq!(formats[2].bytes, b"image/png");
            true
        }));
        assert!(!saved().restore_if_ours(false, |_| panic!("owner unknown")));
        assert!(!saved().restore_if_ours(true, |_| false));
        let old = saved();
        let _new_copy = Arc::new(owner.as_ref().clone());
        drop(owner);
        assert!(old.restore_if_ours(true, |_| panic!("newer copy")));
    }
}
