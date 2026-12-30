//! X11 (child plan C7-C2, C7-C3): typing with XTest, and whether the active window is full screen.
//!
//! Typing works like xdotool: keys that type nothing on this keyboard are lent a keysym for a
//! moment, pressed through XTest, and given back afterwards. That types any character, whatever
//! the keyboard layout.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, SK, SO};
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ClipOrdering, ConnectionExt as _, EventMask, Keycode, Keysym, Rectangle, Window,
    KEY_PRESS_EVENT, KEY_RELEASE_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::CURRENT_TIME;

use super::{key_chord, ui, with_clipboard};
use crate::config::{InjectMethod, SendKey};
use crate::linux_setup::{
    is_speech_chrome_wm_class, is_terminal_wm_class, keysym_batches, keysym_for, XK_A, XK_BACKSPACE, XK_CONTROL_L,
    XK_RETURN, XK_SHIFT_L, XK_TAB, XK_V,
};
use crate::platform::{EditKeys, InjectOutcome, PlatformError};

/// How long an app gets to notice a changed keyboard mapping before the keys come.
const MAPPING_SETTLE: Duration = Duration::from_millis(20);
/// At most this many keys are lent at once.
const MAX_SPARE: usize = 16;

fn err(e: impl std::fmt::Display) -> PlatformError {
    PlatformError::Failed(e.to_string())
}

struct Keyboard {
    conn: RustConnection,
    root: Window,
    min: Keycode,
    per: u8,
    /// `per` keysyms for each keycode from `min` up.
    map: Vec<Keysym>,
}

/// Keycodes whose keysyms were lent to the text being typed. They are given back even when a
/// server roundtrip or key press fails part-way, so the user's keyboard is not left remapped.
struct LentKeys<'a> {
    keyboard: &'a Keyboard,
    codes: Vec<Keycode>,
}

impl Drop for LentKeys<'_> {
    fn drop(&mut self) {
        for code in &self.codes {
            let _ = self.keyboard.set_mapping(*code, 0);
        }
        let _ = self.keyboard.sync();
    }
}

/// Mark the attempt before XTest. A lost reply cannot tell us whether the key went in.
fn tap_guarded(
    typed: &Cell<bool>,
    check: &dyn Fn() -> bool,
    tap: impl FnOnce() -> Result<(), PlatformError>,
) -> Result<(), PlatformError> {
    if !check() {
        return Err(PlatformError::FocusChanged { partly_in: typed.get() });
    }
    typed.set(true);
    tap()
}

impl Keyboard {
    fn open() -> Result<Keyboard, PlatformError> {
        let (conn, screen) = x11rb::connect(None).map_err(err)?;
        conn.xtest_get_version(2, 2).map_err(err)?.reply().map_err(|_| err("the XTEST extension is missing"))?;
        let setup = conn.setup();
        let root = setup.roots[screen].root;
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let reply = conn.get_keyboard_mapping(min, max - min + 1).map_err(err)?.reply().map_err(err)?;
        Ok(Keyboard { conn, root, min, per: reply.keysyms_per_keycode, map: reply.keysyms })
    }

    fn codes(&self) -> impl Iterator<Item = (Keycode, &[Keysym])> {
        let per = self.per.max(1) as usize;
        self.map.chunks(per).enumerate().map(move |(i, syms)| (self.min + i as u8, syms))
    }

    /// A key whose first (unshifted) keysym is `keysym`.
    fn keycode_for(&self, keysym: Keysym) -> Option<Keycode> {
        self.codes().find(|(_, syms)| syms.first() == Some(&keysym)).map(|(code, _)| code)
    }

    /// Keys that type nothing, from the top of the range down.
    fn spare_keycodes(&self) -> Vec<Keycode> {
        let mut spare: Vec<Keycode> =
            self.codes().filter(|(_, syms)| syms.iter().all(|s| *s == 0)).map(|(code, _)| code).collect();
        spare.reverse();
        spare.truncate(MAX_SPARE);
        spare
    }

    fn set_mapping(&self, code: Keycode, keysym: Keysym) -> Result<(), PlatformError> {
        let syms = vec![keysym; self.per.max(1) as usize];
        self.conn.change_keyboard_mapping(1, code, self.per.max(1), &syms).map_err(err)?;
        Ok(())
    }

    fn key(&self, code: Keycode, down: bool) -> Result<(), PlatformError> {
        let kind = if down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT };
        self.conn.xtest_fake_input(kind, code, CURRENT_TIME, self.root, 0, 0, 0).map_err(err)?.check().map_err(err)
    }

    fn tap(&self, code: Keycode) -> Result<(), PlatformError> {
        let down = self.key(code, true);
        down.and(self.key(code, false))
    }

    /// Waits until the server has handled everything sent so far.
    fn sync(&self) -> Result<(), PlatformError> {
        self.conn.get_input_focus().map_err(err)?.reply().map_err(err)?;
        Ok(())
    }

    /// Types `keysyms` on lent keys, a group at a time, and gives the keys back even when it
    /// stops early. `should_continue` is asked before every remapped group and before the keys.
    /// `typed` turns true once a part of the text may have gone in.
    fn type_keysyms(
        &self,
        keysyms: &[Keysym],
        spare: &[Keycode],
        typed: &Cell<bool>,
        should_continue: &dyn Fn() -> bool,
    ) -> Result<(), PlatformError> {
        for batch in keysym_batches(keysyms, spare.len()) {
            if !should_continue() {
                return Err(PlatformError::FocusChanged { partly_in: typed.get() });
            }
            let mut lent: Vec<(Keysym, Keycode)> = Vec::new();
            let mut guard = LentKeys { keyboard: self, codes: Vec::new() };
            for &k in &batch {
                if !lent.iter().any(|(s, _)| *s == k) {
                    let code = spare[lent.len()];
                    self.set_mapping(code, k)?;
                    lent.push((k, code));
                    guard.codes.push(code);
                }
            }
            self.sync()?;
            thread::sleep(MAPPING_SETTLE);
            for k in &batch {
                if let Some((_, code)) = lent.iter().find(|(s, _)| s == k) {
                    tap_guarded(typed, should_continue, || self.tap(*code))?;
                }
            }
            self.sync()?;
            thread::sleep(MAPPING_SETTLE);
            drop(guard);
        }
        self.sync()
    }

    /// A named key (Return, Tab) on its own keycode, or lent one when the keyboard has none.
    fn press_named(
        &self,
        keysym: Keysym,
        spare: &[Keycode],
        typed: &Cell<bool>,
        should_continue: &dyn Fn() -> bool,
    ) -> Result<(), PlatformError> {
        match self.keycode_for(keysym) {
            Some(code) => {
                tap_guarded(typed, should_continue, || self.tap(code))?;
                self.sync()
            }
            None => self.type_keysyms(&[keysym], spare, typed, should_continue),
        }
    }

    fn active_window_is_terminal(&self) -> bool {
        let Ok(Ok(active)) = self.conn.intern_atom(false, b"_NET_ACTIVE_WINDOW").map(|c| c.reply()) else {
            return false;
        };
        window_is_terminal(&self.conn, self.root, active.atom)
    }
}

fn window_is_terminal(conn: &RustConnection, root: Window, active_atom: u32) -> bool {
    let Ok(Ok(prop)) = conn.get_property(false, root, active_atom, AtomEnum::WINDOW, 0, 1).map(|c| c.reply()) else {
        return false;
    };
    let Some(win) = prop.value32().and_then(|mut it| it.next()).filter(|&w| w != 0) else {
        return false;
    };
    let Ok(Ok(class)) = conn.get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256).map(|c| c.reply())
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&class.value);
    is_terminal_wm_class(&text)
}

/// Types the text. `typed` turns true once a part of it may have gone in, for the caller to see
/// when this fails.
pub fn type_text(text: &str, typed: &Cell<bool>, should_continue: &dyn Fn() -> bool) -> Result<(), PlatformError> {
    let kb = Keyboard::open()?;
    let spare = kb.spare_keycodes();
    if spare.is_empty() {
        return Err(err("no free key to lend on this keyboard"));
    }
    if !should_continue() {
        return Err(PlatformError::FocusChanged { partly_in: false });
    }
    let mut run: Vec<Keysym> = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let named = match c {
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                Some(XK_RETURN)
            }
            '\t' => Some(XK_TAB),
            _ => None,
        };
        match named {
            Some(keysym) => {
                kb.type_keysyms(&std::mem::take(&mut run), &spare, typed, should_continue)?;
                kb.press_named(keysym, &spare, typed, should_continue)?;
            }
            None => run.push(keysym_for(c)),
        }
    }
    kb.type_keysyms(&run, &spare, typed, should_continue)?;
    if should_continue() {
        Ok(())
    } else {
        Err(PlatformError::FocusChanged { partly_in: typed.get() })
    }
}

fn paste_text(text: &str, shared: &Arc<ui::Shared>, check: &dyn Fn() -> bool) -> Result<(), PlatformError> {
    if !check() {
        return Err(PlatformError::FocusChanged { partly_in: false });
    }
    let kb = Keyboard::open()?;
    let (Some(ctrl), Some(v)) = (kb.keycode_for(XK_CONTROL_L), kb.keycode_for(XK_V)) else {
        return Err(err("no Control or V key on this keyboard"));
    };
    let shift = if kb.active_window_is_terminal() {
        Some(kb.keycode_for(XK_SHIFT_L).ok_or_else(|| err("no Shift key on this keyboard"))?)
    } else {
        None
    };
    with_clipboard(shared, text, None, check, |ready| {
        let pressed = key_chord(Some(ctrl), shift, v, ready, |code, down| kb.key(code, down).is_ok());
        let synced = kb.sync().map_err(|_| PlatformError::FocusChanged { partly_in: true });
        pressed.and(synced)
    })
}

/// The floating mic's buttons: Ctrl+A then BackSpace, or the send key.
pub fn press_keys(keys: EditKeys, check: &dyn Fn() -> bool) -> Result<(), PlatformError> {
    let kb = Keyboard::open()?;
    let code = |keysym: Keysym| kb.keycode_for(keysym).ok_or_else(|| err("a key is missing on this keyboard"));
    let chord = |ctrl: bool, keysym: Keysym| -> Result<(), PlatformError> {
        let key = code(keysym)?;
        let control = if ctrl { Some(code(XK_CONTROL_L)?) } else { None };
        key_chord(control, None, key, check, |code, down| kb.key(code, down).is_ok())
    };
    match keys {
        EditKeys::ClearField => {
            chord(true, XK_A)?;
            chord(false, XK_BACKSPACE)?;
        }
        EditKeys::Send(SendKey::Enter) => chord(false, XK_RETURN)?,
        EditKeys::Send(SendKey::CtrlEnter) => chord(true, XK_RETURN)?,
    }
    kb.sync()
}

pub fn inject_guarded(
    text: &str,
    method: InjectMethod,
    shared: &Arc<ui::Shared>,
    should_continue: &dyn Fn() -> bool,
) -> Result<InjectOutcome, PlatformError> {
    if !should_continue() {
        return Err(PlatformError::FocusChanged { partly_in: false });
    }
    inject_with(method, |typed| type_text(text, typed, should_continue), || paste_text(text, shared, should_continue))
}

fn inject_with(
    method: InjectMethod,
    type_text: impl FnOnce(&Cell<bool>) -> Result<(), PlatformError>,
    paste: impl FnOnce() -> Result<(), PlatformError>,
) -> Result<InjectOutcome, PlatformError> {
    if method != InjectMethod::Paste {
        let typed = Cell::new(false);
        match type_text(&typed) {
            Ok(()) => return Ok(InjectOutcome::Typed),
            Err(_) if typed.get() => return Err(PlatformError::FocusChanged { partly_in: true }),
            Err(e @ PlatformError::FocusChanged { .. }) => return Err(e),
            Err(e) if method != InjectMethod::Auto => return Err(e),
            Err(e) => tracing::info!(error = %e, "typing failed; pasting instead"),
        }
    }
    paste().map(|()| InjectOutcome::Pasted)
}

struct Watch {
    conn: RustConnection,
    root: Window,
    active: u32,
    state: u32,
    fullscreen: u32,
}

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

fn open_watch() -> Option<Watch> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let atom = |name: &[u8]| conn.intern_atom(false, name).ok()?.reply().ok().map(|r| r.atom);
    let (active, state, fullscreen) =
        (atom(b"_NET_ACTIVE_WINDOW")?, atom(b"_NET_WM_STATE")?, atom(b"_NET_WM_STATE_FULLSCREEN")?);
    Some(Watch { conn, root, active, state, fullscreen })
}

impl Watch {
    fn active_is_fullscreen(&self) -> Option<bool> {
        let win = self
            .conn
            .get_property(false, self.root, self.active, AtomEnum::WINDOW, 0, 1)
            .ok()?
            .reply()
            .ok()?
            .value32()?
            .next()?;
        if win == 0 {
            return Some(false);
        }
        let states = self.conn.get_property(false, win, self.state, AtomEnum::ATOM, 0, 64).ok()?.reply().ok()?;
        let fullscreen = states.value32()?.any(|a| a == self.fullscreen);
        Some(fullscreen)
    }

    fn active_is_terminal(&self) -> bool {
        window_is_terminal(&self.conn, self.root, self.active)
    }
}

/// Ask the X server for the actual keyboard focus, including when AT-SPI has no element.
/// None and PointerRoot do not identify a target.
pub fn focused_window() -> (Option<Window>, bool) {
    WATCH.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = open_watch();
        }
        let Some(w) = slot.as_ref() else { return (None, false) };
        let terminal = w.active_is_terminal();
        let Ok(Ok(reply)) = w.conn.get_input_focus().map(|c| c.reply()) else {
            *slot = None;
            return (None, terminal);
        };
        ((reply.focus > 1 && reply.focus != w.root).then_some(reply.focus), terminal)
    })
}

pub fn clipboard_empty() -> bool {
    let Ok((conn, _)) = x11rb::connect(None) else { return false };
    let Ok(Ok(atom)) = conn.intern_atom(false, b"CLIPBOARD").map(|c| c.reply()) else { return false };
    matches!(conn.get_selection_owner(atom.atom).map(|c| c.reply()), Ok(Ok(reply)) if reply.owner == x11rb::NONE)
}

/// Whether the active window asked the window manager for full screen. No answer means no.
pub fn active_window_is_fullscreen() -> bool {
    WATCH.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = open_watch();
        }
        match slot.as_ref().map(|w| w.active_is_fullscreen()) {
            Some(Some(v)) => v,
            Some(None) => {
                *slot = None; // the connection may have gone; try again next time
                false
            }
            None => false,
        }
    })
}

thread_local! {
    static SHAPE_CONN: RefCell<Option<RustConnection>> = const { RefCell::new(None) };
}

fn with_shape_conn<F: FnOnce(&RustConnection) -> Result<(), x11rb::errors::ConnectionError>>(f: F) {
    SHAPE_CONN.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = x11rb::connect(None).ok().map(|(conn, _)| conn);
        }
        if let Some(conn) = slot.as_ref() {
            if f(conn).is_err() {
                *slot = None;
            }
        }
    });
}

/// Applies an X11 SHAPE bounding mask directly to `xid` (in physical pixels) when no compositor
/// is running. GTK3's `shape_combine_region` does not set X11 SHAPE on modern GTK, leaving
/// transparent corners black without a compositor.
pub fn set_window_shape(xid: Window, spans: &[(i32, i32, i32, i32)]) {
    let rects: Vec<Rectangle> = spans
        .iter()
        .filter_map(|&(x, y, w, h)| {
            Some(Rectangle {
                x: i16::try_from(x).ok()?,
                y: i16::try_from(y).ok()?,
                width: u16::try_from(w).ok()?,
                height: u16::try_from(h).ok()?,
            })
        })
        .collect();
    with_shape_conn(|conn| {
        shape::rectangles(conn, SO::SET, SK::BOUNDING, ClipOrdering::UNSORTED, xid, 0, 0, &rects)?;
        conn.flush()
    });
}

/// Removes an X11 SHAPE bounding mask from `xid` when a compositor is active.
pub fn clear_window_shape(xid: Window) {
    with_shape_conn(|conn| {
        shape::mask(conn, SO::SET, SK::BOUNDING, xid, 0, 0, x11rb::NONE)?;
        conn.flush()
    });
}

/// Chrome forms the WM_CLASS instance from the host and path, without the port or query.
/// Never log the instance because it contains this launch's token.
pub(super) fn hidden_speech_instance(args: &[String]) -> Option<String> {
    if !args.iter().any(|a| a == crate::chrome_launch::OFF_SCREEN_POSITION) {
        return None;
    }
    let app = args.iter().find_map(|a| a.strip_prefix("--app=http://127.0.0.1:"))?;
    let (port, path) = app.split_once('/')?;
    port.parse::<u16>().ok()?;
    let (kind, token) = path.split(['?', '#']).next()?.strip_suffix("/speech")?.split_once('/')?;
    if !matches!(kind, "b" | "t") || token.is_empty() || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("127.0.0.1__{kind}_{token}_speech"))
}

fn matches_speech_window(class: &str, instance: &str) -> bool {
    class.split('\0').next() == Some(instance) && is_speech_chrome_wm_class(class)
}

const OFF_SCREEN_WAIT: Duration = Duration::from_secs(20);
const OFF_SCREEN_POLL: Duration = Duration::from_millis(50);
/// ICCCM `IconicState` for `WM_CHANGE_STATE`.
const ICONIC_STATE: u32 = 3;
/// EWMH `_NET_WM_STATE_ADD`.
const NET_WM_STATE_ADD: u32 = 1;

/// Hides vtype's off-screen Chrome speech window on X11 (the Linux counterpart of Windows'
/// `keep_off_screen_chrome_off_taskbar`). Window managers like Openbox clamp off-screen windows
/// back onto the monitor, so this removes the window from the taskbar/pager, iconifies it so it
/// stays off screen while SpeechRecognition keeps running. Leave focus to the WM so we don't
/// override a window the user chose while Chrome was starting.
pub(super) fn hide_speech_chrome_window(instance: &str) {
    let Ok((conn, screen)) = x11rb::connect(None) else {
        return;
    };
    let root = conn.setup().roots[screen].root;
    let atom = |name: &[u8]| conn.intern_atom(false, name).ok()?.reply().ok().map(|r| r.atom);
    let (Some(client_list), Some(wm_state), Some(skip_taskbar), Some(skip_pager), Some(change_state)) = (
        atom(b"_NET_CLIENT_LIST"),
        atom(b"_NET_WM_STATE"),
        atom(b"_NET_WM_STATE_SKIP_TASKBAR"),
        atom(b"_NET_WM_STATE_SKIP_PAGER"),
        atom(b"WM_CHANGE_STATE"),
    ) else {
        return;
    };

    let until = Instant::now() + OFF_SCREEN_WAIT;
    while Instant::now() < until {
        let windows: Vec<Window> = conn
            .get_property(false, root, client_list, AtomEnum::WINDOW, 0, 1024)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|p| p.value32().map(|it| it.collect()))
            .unwrap_or_default();
        for win in windows {
            let Ok(Ok(class)) =
                conn.get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256).map(|c| c.reply())
            else {
                continue;
            };
            if !matches_speech_window(&String::from_utf8_lossy(&class.value), instance) {
                continue;
            }
            if iconify_speech_window(&conn, root, win, wm_state, skip_taskbar, skip_pager, change_state).is_err() {
                tracing::warn!("could not hide the speech window on X11");
            }
            return;
        }
        thread::sleep(OFF_SCREEN_POLL);
    }
    tracing::warn!("the hidden Chrome speech window did not show; it may stay visible on X11");
}

fn iconify_speech_window(
    conn: &RustConnection,
    root: Window,
    win: Window,
    wm_state: u32,
    skip_taskbar: u32,
    skip_pager: u32,
    change_state: u32,
) -> Result<(), x11rb::errors::ReplyError> {
    let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
    let skip = ClientMessageEvent::new(32, win, wm_state, [NET_WM_STATE_ADD, skip_taskbar, skip_pager, 1, 0]);
    conn.send_event(false, root, mask, skip)?;
    let iconify = ClientMessageEvent::new(32, win, change_state, [ICONIC_STATE, 0, 0, 0, 0]);
    conn.send_event(false, root, mask, iconify)?;
    // A flush only writes to the socket. Wait for X to process both requests before disconnecting.
    conn.sync()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chrome_launch::{speech_args, WindowPlacement};

    #[test]
    fn only_the_hidden_speech_window_from_this_launch_matches() {
        let args = |url, placement| speech_args(std::path::Path::new("p"), url, placement);
        let url = "http://127.0.0.1:47213/b/abcd/speech?consent=1&taskbar=0";
        let instance = hidden_speech_instance(&args(url, WindowPlacement::Hidden)).unwrap();
        let matches = |class| matches_speech_window(class, &instance);
        assert!(matches("127.0.0.1__b_abcd_speech\0Google-chrome\0"));
        assert!(!matches("127.0.0.1__b_dcba_speech\0Google-chrome\0"));
        assert!(!matches("127.0.0.1__b_abcd_settings\0Google-chrome\0"));
        assert!(!matches("google-chrome\0Google-chrome\0"));
        assert!(!matches("127.0.0.1__b_abcd_speech\0Other\0"));
        let settings = "http://127.0.0.1:47213/b/abcd/settings";
        assert!(hidden_speech_instance(&args(settings, WindowPlacement::Hidden)).is_none());
        for placement in [WindowPlacement::Visible, WindowPlacement::Kept] {
            assert!(hidden_speech_instance(&args(url, placement)).is_none());
        }
    }

    #[test]
    fn iconifying_waits_for_a_reply_without_activating_another_window() {
        use std::io::Read;
        use std::net::Shutdown;
        use std::os::unix::net::UnixStream;
        use x11rb::protocol::xproto::{Setup, GET_INPUT_FOCUS_REQUEST, SEND_EVENT_REQUEST};
        use x11rb::rust_connection::DefaultStream;
        use x11rb::x11_utils::{parse_request_header, BigRequests, TryParse};

        let (client, mut server) = UnixStream::pair().unwrap();
        let (stream, _) = DefaultStream::from_unix_stream(client).unwrap();
        let setup = Setup { resource_id_mask: 0xffff, ..Default::default() };
        let conn = RustConnection::for_connected_stream(stream, setup).unwrap();
        // Writes still succeed, but only a round trip notices that no reply can arrive.
        server.shutdown(Shutdown::Write).unwrap();
        assert!(iconify_speech_window(&conn, 1, 2, 3, 4, 5, 6).is_err());
        drop(conn);

        let mut bytes = Vec::new();
        server.read_to_end(&mut bytes).unwrap();
        let mut requests = bytes.as_slice();
        for (atom, data) in [(3, [1, 4, 5, 1, 0]), (6, [3, 0, 0, 0, 0])] {
            let (header, body) = parse_request_header(requests, BigRequests::NotEnabled).unwrap();
            assert_eq!(header.major_opcode, SEND_EVENT_REQUEST);
            let ((root, mask, event), rest) = <(Window, u32, ClientMessageEvent)>::try_parse(body).unwrap();
            assert_eq!(mask, u32::from(EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY));
            assert_eq!((root, event.window, event.type_, event.data.as_data32()), (1, 2, atom, data));
            requests = rest;
        }
        let (sync, rest) = parse_request_header(requests, BigRequests::NotEnabled).unwrap();
        assert_eq!(sync.major_opcode, GET_INPUT_FOCUS_REQUEST);
        assert!(rest.is_empty());
    }

    #[test]
    fn auto_pastes_only_if_no_typing_was_attempted() {
        let fail = |_: &Cell<bool>| Err(err("no spare keys"));
        assert_eq!(inject_with(InjectMethod::Auto, fail, || Ok(())), Ok(InjectOutcome::Pasted));
        let result = inject_with(
            InjectMethod::Auto,
            |typed| tap_guarded(typed, &|| true, || Err(err("lost XTest reply"))),
            || panic!("would repeat the prefix"),
        );
        assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: true }));
    }

    #[test]
    fn repeated_text_stops_at_the_first_unsafe_key() {
        for limit in [0, 3, 16] {
            let sent = Cell::new(0);
            let result = inject_with(
                InjectMethod::Auto,
                |typed| {
                    for batch in keysym_batches(&[97; 33], 1) {
                        for _ in batch {
                            tap_guarded(typed, &|| sent.get() < limit, || {
                                sent.set(sent.get() + 1);
                                Ok(())
                            })?;
                        }
                    }
                    Ok(())
                },
                || panic!("must not paste"),
            );
            assert_eq!(sent.get(), limit);
            assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: limit > 0 }));
        }
    }
}
