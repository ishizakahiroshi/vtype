//! Typing into the foreground app: SendInput with Unicode key events, or the clipboard and
//! Ctrl+V (child plan C5-C2).

use std::thread;
use std::time::Duration;

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_INSERT, VK_RETURN, VK_SHIFT, VK_TAB,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::clipboard::TemporaryClipboardText;
use crate::config::{InjectMethod, SendKey};
use crate::platform::{EditKeys, InjectOutcome, PlatformError};

/// How long the pasted text stays on the clipboard before the old content comes back.
pub const PASTE_RESTORE_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    /// One UTF-16 code unit (a surrogate pair is two of these, in order).
    Unit(u16),
    /// A real key: Enter for a line break, Tab for a tab.
    Virtual(VIRTUAL_KEY),
}

/// What to press for `text`. `\r\n` and `\n` become one Enter; `\r` alone too.
pub fn plan_keys(text: &str) -> Vec<KeyAction> {
    let mut out = Vec::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(KeyAction::Virtual(VK_RETURN));
            }
            '\n' => out.push(KeyAction::Virtual(VK_RETURN)),
            '\t' => out.push(KeyAction::Virtual(VK_TAB)),
            _ => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push(KeyAction::Unit(*unit));
                }
            }
        }
    }
    out
}

fn key_input(vk: VIRTUAL_KEY, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn inputs_for(actions: &[KeyAction]) -> Vec<INPUT> {
    let mut inputs = Vec::with_capacity(actions.len() * 2);
    for action in actions {
        match *action {
            KeyAction::Unit(unit) => {
                inputs.push(key_input(0, unit, KEYEVENTF_UNICODE));
                inputs.push(key_input(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            }
            KeyAction::Virtual(vk) => {
                inputs.push(key_input(vk, 0, 0));
                inputs.push(key_input(vk, 0, KEYEVENTF_KEYUP));
            }
        }
    }
    inputs
}

/// Sends the events; returns how many Windows accepted. Fewer than asked means another input
/// source (or UIPI, for an elevated window) blocked them.
fn send(inputs: &[INPUT]) -> usize {
    if inputs.is_empty() {
        return 0;
    }
    unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) as usize }
}

/// Only a completely blocked first attempt is safe to offer for manual paste.
fn check_sent(sent: usize, expected: usize, started: bool, blocked: &str) -> Result<(), PlatformError> {
    if sent == expected {
        Ok(())
    } else if started || sent != 0 {
        Err(PlatformError::FocusChanged { partly_in: true })
    } else {
        Err(PlatformError::Failed(blocked.into()))
    }
}

/// Events sent in one batch before the focused element is checked again. Large enough not to
/// make normal dictation slow, small enough that a long template cannot all go somewhere else.
const TYPE_CHECK_EVENTS: usize = 40;

/// Types the text in batches, checking before each batch that insertion should still continue.
pub fn type_text(text: &str, should_continue: &dyn Fn() -> bool) -> Result<(), PlatformError> {
    if !text.contains(['\t', '\r', '\n']) {
        return type_text_with(text, should_continue, send);
    }
    // Tab and Enter can move within the same app. Two unknown focus keys cannot prove it stayed.
    let source = super::uia::input_source().ok_or(PlatformError::FocusChanged { partly_in: false })?;
    type_text_with(text, &|| should_continue() && source.is_current(), send)
}

fn type_text_with(
    text: &str,
    should_continue: &dyn Fn() -> bool,
    send: impl Fn(&[INPUT]) -> usize,
) -> Result<(), PlatformError> {
    let plan = plan_keys(text);
    let mut rest = plan.as_slice();
    let mut started = false;
    while !rest.is_empty() {
        let mut count = rest.len().min(TYPE_CHECK_EVENTS / 2);
        // Isolate each real key. A UTF-16 surrogate pair must also travel in one SendInput call.
        if let Some(i) = rest[..count].iter().position(|key| matches!(key, KeyAction::Virtual(_))) {
            count = i.max(1);
        } else if matches!(rest[count - 1], KeyAction::Unit(0xD800..=0xDBFF)) {
            count -= 1;
        }
        let inputs = inputs_for(&rest[..count]);
        if !should_continue() {
            return Err(PlatformError::FocusChanged { partly_in: started });
        }
        check_sent(send(&inputs), inputs.len(), started, "typing was blocked")?;
        started = true;
        if matches!(rest[0], KeyAction::Virtual(_)) {
            // SendInput queues the key. Give the target a turn before querying focus again.
            thread::sleep(Duration::from_millis(30));
        }
        rest = &rest[count..];
    }
    if !should_continue() {
        return Err(PlatformError::FocusChanged { partly_in: started });
    }
    Ok(())
}

/// Which shortcut pastes from the clipboard in the foreground app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PasteKeys {
    CtrlV,
    CtrlShiftV,
    ShiftInsert,
}

/// Whether the executable is a terminal emulator whose Ctrl+V is not necessarily paste.
pub(crate) fn is_terminal_app(app_id: Option<&str>) -> bool {
    let Some(name) = app_id else {
        return false;
    };
    matches!(
        name.to_ascii_lowercase().as_str(),
        "windowsterminal.exe"
            | "wezterm-gui.exe"
            | "alacritty.exe"
            | "kitty.exe"
            | "rio.exe"
            | "ghostty.exe"
            | "hyper.exe"
            | "tabby.exe"
            | "fluentterminal.app.exe"
            | "conemu.exe"
            | "conemu64.exe"
            | "conemuc.exe"
            | "conemuc64.exe"
            | "mintty.exe"
    )
}

/// Terminal emulators do not bind Ctrl+V to paste by default (Windows Terminal binds
/// Ctrl+Shift+V and Shift+Insert; mintty binds Shift+Insert), so Ctrl+V is forwarded to the
/// shell or TUI inside instead of pasting.
fn paste_keys_for_app(app_id: Option<&str>) -> PasteKeys {
    let Some(name) = app_id else {
        return PasteKeys::CtrlV;
    };
    if !is_terminal_app(Some(name)) {
        return PasteKeys::CtrlV;
    }
    match name.to_ascii_lowercase().as_str() {
        "mintty.exe" => PasteKeys::ShiftInsert,
        _ => PasteKeys::CtrlShiftV,
    }
}

fn foreground_app_id() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return None;
        }
        super::system_process_name(pid)
    }
}

fn paste_inputs(keys: PasteKeys) -> Vec<INPUT> {
    let v = 'V' as VIRTUAL_KEY;
    match keys {
        PasteKeys::CtrlV => vec![
            key_input(VK_CONTROL, 0, 0),
            key_input(v, 0, 0),
            key_input(v, 0, KEYEVENTF_KEYUP),
            key_input(VK_CONTROL, 0, KEYEVENTF_KEYUP),
        ],
        PasteKeys::CtrlShiftV => vec![
            key_input(VK_CONTROL, 0, 0),
            key_input(VK_SHIFT, 0, 0),
            key_input(v, 0, 0),
            key_input(v, 0, KEYEVENTF_KEYUP),
            key_input(VK_SHIFT, 0, KEYEVENTF_KEYUP),
            key_input(VK_CONTROL, 0, KEYEVENTF_KEYUP),
        ],
        PasteKeys::ShiftInsert => vec![
            key_input(VK_SHIFT, 0, 0),
            key_input(VK_INSERT, 0, KEYEVENTF_EXTENDEDKEY),
            key_input(VK_INSERT, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
            key_input(VK_SHIFT, 0, KEYEVENTF_KEYUP),
        ],
    }
}

/// Puts the text on the clipboard, presses the foreground app's paste shortcut (Ctrl+V, or
/// Ctrl+Shift+V / Shift+Insert for terminals), and restores the full clipboard snapshot.
pub fn paste_text(text: &str, should_continue: &dyn Fn() -> bool) -> Result<(), PlatformError> {
    let clipboard = TemporaryClipboardText::install(text)?;
    let keys = paste_keys_for_app(foreground_app_id().as_deref());
    let inputs = paste_inputs(keys);
    paste_with(clipboard, || check_sent(send(&inputs), inputs.len(), false, "Ctrl+V was blocked"), should_continue)
}

trait TemporaryPaste {
    fn is_current(&self) -> bool;
    fn restore_if_unchanged(self) -> Result<bool, PlatformError>;
}

impl TemporaryPaste for TemporaryClipboardText {
    fn is_current(&self) -> bool {
        TemporaryClipboardText::is_current(self)
    }

    fn restore_if_unchanged(self) -> Result<bool, PlatformError> {
        TemporaryClipboardText::restore_if_unchanged(self)
    }
}

fn paste_with(
    clipboard: impl TemporaryPaste,
    press_paste: impl FnOnce() -> Result<(), PlatformError>,
    should_continue: &dyn Fn() -> bool,
) -> Result<(), PlatformError> {
    if !should_continue() {
        clipboard.restore_if_unchanged()?;
        return Err(PlatformError::FocusChanged { partly_in: false });
    }
    if !clipboard.is_current() {
        // A user copied something after the temporary text was installed. Do not paste it.
        let _ = clipboard.restore_if_unchanged();
        return Err(PlatformError::ClipboardUnavailable);
    }
    let pressed = press_paste();
    thread::sleep(PASTE_RESTORE_DELAY);
    // If another copy changed the sequence during the delay, this leaves it in place.
    let restored = clipboard.restore_if_unchanged();
    if matches!(pressed, Err(PlatformError::FocusChanged { partly_in: true })) {
        // Even a key-down without its key-up may have pasted. Never retry or send Enter.
        if restored.is_err() {
            tracing::warn!("could not restore the clipboard after a partial shortcut");
        }
        return pressed;
    }
    let restored = restored.map_err(|_| PlatformError::ClipboardRestoreFailed { paste_sent: pressed.is_ok() })?;
    if pressed.is_err() && !restored {
        // A new user copy won the race. A fallback copy would replace it.
        return Err(PlatformError::ClipboardUnavailable);
    }
    pressed?;
    if !should_continue() {
        return Err(PlatformError::FocusChanged { partly_in: true });
    }
    Ok(())
}

/// Presses `vk` with Ctrl held when `ctrl`.
fn chord(vk: VIRTUAL_KEY, ctrl: bool) -> Vec<INPUT> {
    let mut inputs = Vec::with_capacity(4);
    if ctrl {
        inputs.push(key_input(VK_CONTROL, 0, 0));
    }
    inputs.push(key_input(vk, 0, 0));
    inputs.push(key_input(vk, 0, KEYEVENTF_KEYUP));
    if ctrl {
        inputs.push(key_input(VK_CONTROL, 0, KEYEVENTF_KEYUP));
    }
    inputs
}

/// Ctrl+C, to copy the foreground app's selection.
pub fn press_copy() -> Result<(), PlatformError> {
    let inputs = chord('C' as VIRTUAL_KEY, true);
    check_sent(send(&inputs), inputs.len(), false, "Ctrl+C was blocked")
}

/// The floating mic's buttons: Ctrl+A then Backspace, or the send key.
pub fn press_keys(keys: EditKeys) -> Result<(), PlatformError> {
    let inputs = match keys {
        EditKeys::ClearField => [chord('A' as VIRTUAL_KEY, true), chord(VK_BACK, false)].concat(),
        EditKeys::Send(SendKey::Enter) => chord(VK_RETURN, false),
        EditKeys::Send(SendKey::CtrlEnter) => chord(VK_RETURN, true),
    };
    check_sent(send(&inputs), inputs.len(), false, "the keys were blocked")
}

pub fn inject(text: &str, method: InjectMethod) -> Result<InjectOutcome, PlatformError> {
    inject_guarded(text, method, &|| true)
}

pub fn inject_guarded(
    text: &str,
    method: InjectMethod,
    should_continue: &dyn Fn() -> bool,
) -> Result<InjectOutcome, PlatformError> {
    inject_with(text, method, type_text, paste_text, should_continue)
}

/// SendInput accepting every event does not mean the app inserted the same text: an active
/// Japanese IME can interpret the Latin letters as romaji. Auto pastes the recognized text
/// directly, without changing the user's IME mode. Only explicit Type uses Unicode key events.
fn inject_with(
    text: &str,
    method: InjectMethod,
    type_text: impl FnOnce(&str, &dyn Fn() -> bool) -> Result<(), PlatformError>,
    paste_text: impl FnOnce(&str, &dyn Fn() -> bool) -> Result<(), PlatformError>,
    should_continue: &dyn Fn() -> bool,
) -> Result<InjectOutcome, PlatformError> {
    if !should_continue() {
        return Err(PlatformError::FocusChanged { partly_in: false });
    }
    if method != InjectMethod::Type {
        return paste_text(text, should_continue).map(|()| InjectOutcome::Pasted);
    }
    type_text(text, should_continue).map(|()| InjectOutcome::Typed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_japanese_emoji_and_line_breaks() {
        let plan = plan_keys("あ🎤\nb\r\nc\td");
        assert_eq!(
            plan,
            vec![
                KeyAction::Unit(0x3042),
                KeyAction::Unit(0xD83C), // 🎤 is a surrogate pair
                KeyAction::Unit(0xDFA4),
                KeyAction::Virtual(VK_RETURN),
                KeyAction::Unit(b'b' as u16),
                KeyAction::Virtual(VK_RETURN),
                KeyAction::Unit(b'c' as u16),
                KeyAction::Virtual(VK_TAB),
                KeyAction::Unit(b'd' as u16),
            ]
        );
    }

    #[test]
    fn every_key_is_pressed_and_released() {
        let inputs = inputs_for(&plan_keys("ab"));
        assert_eq!(inputs.len(), 4);
        let flags: Vec<u32> = inputs.iter().map(|i| unsafe { i.Anonymous.ki.dwFlags }).collect();
        assert_eq!(
            flags,
            vec![
                KEYEVENTF_UNICODE,
                KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                KEYEVENTF_UNICODE,
                KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
            ]
        );
    }

    #[test]
    fn auto_pastes_literal_text_without_sending_letters_to_the_ime() {
        for text in ["ExampleBrowser", "日本語 ExampleBrowser 🎤\n次の行"] {
            let outcome = inject_with(
                text,
                InjectMethod::Auto,
                |_, _| panic!("typing can report success even when the IME changes the text"),
                |pasted, _| {
                    assert_eq!(pasted, text);
                    Ok(())
                },
                &|| true,
            );
            assert!(matches!(outcome, Ok(InjectOutcome::Pasted)));
        }
    }

    #[test]
    fn auto_does_not_retry_a_failed_paste_as_ime_key_input() {
        let outcome = inject_with(
            "ExampleBrowser",
            InjectMethod::Auto,
            |_, _| panic!("must not type after a failed paste"),
            |_, _| Err(PlatformError::Failed("Ctrl+V was blocked".into())),
            &|| true,
        );
        assert!(outcome.is_err());
    }

    /// A clipboard transaction that records only calls made to its own state.
    #[derive(Default)]
    struct FakeClipboardState {
        current: bool,
        restore_fails: bool,
        log: Vec<String>,
    }

    struct FakeClipboard(std::rc::Rc<std::cell::RefCell<FakeClipboardState>>);

    impl TemporaryPaste for FakeClipboard {
        fn is_current(&self) -> bool {
            self.0.borrow().current
        }

        fn restore_if_unchanged(self) -> Result<bool, PlatformError> {
            let mut state = self.0.borrow_mut();
            if !state.current {
                state.log.push("left new clipboard alone".into());
                return Ok(false);
            }
            state.log.push("restored old clipboard".into());
            if state.restore_fails {
                Err(PlatformError::ClipboardUnavailable)
            } else {
                state.current = false;
                Ok(true)
            }
        }
    }

    fn fake_clipboard(current: bool) -> (FakeClipboard, std::rc::Rc<std::cell::RefCell<FakeClipboardState>>) {
        let state = std::rc::Rc::new(std::cell::RefCell::new(FakeClipboardState { current, ..Default::default() }));
        (FakeClipboard(state.clone()), state)
    }

    #[test]
    fn a_successful_paste_restores_the_previous_clipboard() {
        let (clipboard, state) = fake_clipboard(true);
        let mut pressed = false;
        let outcome = paste_with(
            clipboard,
            || {
                pressed = true;
                Ok(())
            },
            &|| true,
        );
        assert!(outcome.is_ok());
        assert!(pressed);
        assert_eq!(state.borrow().log, ["restored old clipboard"]);
    }

    #[test]
    fn paste_restores_the_clipboard_when_the_focus_check_fails_before_the_shortcut() {
        let (clipboard, state) = fake_clipboard(true);
        let outcome = paste_with(clipboard, || panic!("must not paste after the focus changed"), &|| false);
        assert_eq!(outcome, Err(PlatformError::FocusChanged { partly_in: false }));
        assert_eq!(state.borrow().log, ["restored old clipboard"]);
    }

    #[test]
    fn restoration_failure_says_whether_the_paste_was_sent() {
        for pressed in [true, false] {
            let (clipboard, state) = fake_clipboard(true);
            state.borrow_mut().restore_fails = true;
            let outcome = paste_with(clipboard, || check_sent(usize::from(pressed), 1, false, "blocked"), &|| true);
            assert_eq!(outcome, Err(PlatformError::ClipboardRestoreFailed { paste_sent: pressed }));
        }
    }

    #[test]
    fn a_partial_paste_or_a_focus_change_after_paste_blocks_immediate_send() {
        for sent in [1, 2, 3, 4] {
            let (clipboard, state) = fake_clipboard(true);
            state.borrow_mut().restore_fails = sent == 2;
            let result =
                paste_with(clipboard, || check_sent(sent, 4, false, "blocked"), &|| sent < 4 || state.borrow().current);
            assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: true }));
            assert_eq!(state.borrow().log, ["restored old clipboard"]);
        }
    }

    #[test]
    fn a_blocked_shortcut_never_replaces_a_concurrent_user_copy() {
        let (clipboard, state) = fake_clipboard(true);
        let outcome = paste_with(
            clipboard,
            || {
                state.borrow_mut().current = false;
                Err(PlatformError::Failed("blocked".into()))
            },
            &|| true,
        );
        assert_eq!(outcome, Err(PlatformError::ClipboardUnavailable));
        assert_eq!(state.borrow().log, ["left new clipboard alone"]);
    }

    #[test]
    fn a_new_user_clipboard_copy_during_the_delay_is_not_restored_over() {
        let (clipboard, state) = fake_clipboard(true);
        let outcome = paste_with(
            clipboard,
            || {
                state.borrow_mut().current = false;
                Ok(())
            },
            &|| true,
        );
        assert_eq!(outcome, Ok(()));
        assert_eq!(state.borrow().log, ["left new clipboard alone"]);
    }

    #[test]
    fn a_new_user_clipboard_copy_before_paste_is_not_pasted() {
        let (clipboard, state) = fake_clipboard(false);
        let outcome = paste_with(clipboard, || panic!("the user's new copy must not be pasted"), &|| true);
        assert_eq!(outcome, Err(PlatformError::ClipboardUnavailable));
        assert_eq!(state.borrow().log, ["left new clipboard alone"]);
    }

    #[test]
    fn explicit_methods_keep_their_selected_transport() {
        let pasted = inject_with("abc", InjectMethod::Paste, |_, _| panic!("must paste"), |_, _| Ok(()), &|| true);
        assert!(matches!(pasted, Ok(InjectOutcome::Pasted)));
        for accepted in [true, false] {
            let typed = inject_with(
                "abc",
                InjectMethod::Type,
                |_, _| if accepted { Ok(()) } else { Err(PlatformError::Failed("typing was blocked".into())) },
                |_, _| panic!("must type"),
                &|| true,
            );
            assert_eq!(typed.is_ok(), accepted);
            if accepted {
                assert!(matches!(typed, Ok(InjectOutcome::Typed)));
            }
        }
    }

    #[test]
    fn navigation_is_isolated_and_focus_is_checked_even_after_the_last_key() {
        for separator in ["\t", "\r", "\n", "\r\n"] {
            for tail in ["", "next", "\t"] {
                let batches = std::cell::RefCell::new(Vec::new());
                let result = type_text_with(&format!("a{separator}{tail}"), &|| batches.borrow().len() < 2, |inputs| {
                    let key = unsafe { inputs[0].Anonymous.ki.wVk };
                    batches.borrow_mut().push((key, inputs.len()));
                    inputs.len()
                });
                let vk = if separator == "\t" { VK_TAB } else { VK_RETURN };
                assert_eq!(*batches.borrow(), [(0, 2), (vk, 2)]);
                assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: true }));
            }
        }
    }

    #[test]
    fn a_surrogate_pair_never_straddles_two_batches() {
        let text = format!("{}🎤終", "a".repeat(TYPE_CHECK_EVENTS / 2 - 1));
        let typed = std::cell::RefCell::new(String::new());
        type_text_with(&text, &|| true, |inputs| {
            assert!(inputs.len() <= TYPE_CHECK_EVENTS);
            let units: Vec<_> = inputs.iter().step_by(2).map(|i| unsafe { i.Anonymous.ki.wScan }).collect();
            typed.borrow_mut().push_str(&String::from_utf16(&units).unwrap());
            inputs.len()
        })
        .unwrap();
        assert_eq!(*typed.borrow(), text);
    }

    #[test]
    fn a_short_write_or_a_later_block_never_offers_the_whole_text_again() {
        for accepted in [1, 2, TYPE_CHECK_EVENTS - 1, TYPE_CHECK_EVENTS] {
            let calls = std::cell::Cell::new(0);
            let result = inject_with(
                &"x".repeat(TYPE_CHECK_EVENTS),
                InjectMethod::Type,
                |text, check| {
                    type_text_with(text, check, |_| if calls.replace(calls.get() + 1) == 0 { accepted } else { 0 })
                },
                |_, _| panic!("must not paste"),
                &|| true,
            );
            assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: true }));
            assert_eq!(calls.get(), if accepted == TYPE_CHECK_EVENTS { 2 } else { 1 });
        }
        assert!(matches!(type_text_with("a", &|| true, |_| 0), Err(PlatformError::Failed(_))));
    }

    #[test]
    fn typing_stops_before_the_next_batch_when_the_focus_check_fails() {
        let text = "x".repeat(25); // 50 key events: more than one batch
        let checks = std::cell::Cell::new(0);
        let batches = std::cell::Cell::new(0);
        let outcome = type_text_with(
            &text,
            &|| {
                let n = checks.get() + 1;
                checks.set(n);
                n == 1
            },
            |_| {
                batches.set(batches.get() + 1);
                TYPE_CHECK_EVENTS
            },
        );
        assert_eq!(outcome, Err(PlatformError::FocusChanged { partly_in: true }));
        assert_eq!(batches.get(), 1);
    }

    #[test]
    fn typing_says_whether_any_of_the_text_went_in_before_the_focus_changed() {
        // The focus check fails from the `fails_at`th time on; "ab" is one batch.
        let typed = |fails_at: usize| {
            let checks = std::cell::Cell::new(0);
            let batches = std::cell::Cell::new(0);
            let outcome = type_text_with(
                "ab",
                &|| {
                    checks.set(checks.get() + 1);
                    checks.get() < fails_at
                },
                |inputs| {
                    batches.set(batches.get() + 1);
                    inputs.len()
                },
            );
            (outcome, batches.get())
        };
        assert_eq!(typed(1), (Err(PlatformError::FocusChanged { partly_in: false }), 0));
        assert_eq!(typed(2), (Err(PlatformError::FocusChanged { partly_in: true }), 1));
        assert_eq!(typed(3), (Ok(()), 1));
    }

    #[test]
    fn terminals_use_their_paste_shortcut() {
        assert_eq!(paste_keys_for_app(Some("windowsterminal.exe")), PasteKeys::CtrlShiftV);
        assert_eq!(paste_keys_for_app(Some("WindowsTerminal.exe")), PasteKeys::CtrlShiftV);
        assert_eq!(paste_keys_for_app(Some("wezterm-gui.exe")), PasteKeys::CtrlShiftV);
        assert_eq!(paste_keys_for_app(Some("alacritty.exe")), PasteKeys::CtrlShiftV);
        assert_eq!(paste_keys_for_app(Some("mintty.exe")), PasteKeys::ShiftInsert);
        assert_eq!(paste_keys_for_app(Some("chrome.exe")), PasteKeys::CtrlV);
        assert_eq!(paste_keys_for_app(Some("notepad.exe")), PasteKeys::CtrlV);
        assert_eq!(paste_keys_for_app(None), PasteKeys::CtrlV);
    }

    #[test]
    fn paste_inputs_press_and_release_in_order() {
        let ctrl_v = paste_inputs(PasteKeys::CtrlV);
        assert_eq!(ctrl_v.len(), 4);
        let ctrl_shift_v = paste_inputs(PasteKeys::CtrlShiftV);
        assert_eq!(ctrl_shift_v.len(), 6);
        let vks: Vec<VIRTUAL_KEY> = ctrl_shift_v.iter().map(|i| unsafe { i.Anonymous.ki.wVk }).collect();
        assert_eq!(vks, vec![VK_CONTROL, VK_SHIFT, 'V' as VIRTUAL_KEY, 'V' as VIRTUAL_KEY, VK_SHIFT, VK_CONTROL]);
        let flags: Vec<u32> = ctrl_shift_v.iter().map(|i| unsafe { i.Anonymous.ki.dwFlags }).collect();
        assert_eq!(flags, vec![0, 0, 0, KEYEVENTF_KEYUP, KEYEVENTF_KEYUP, KEYEVENTF_KEYUP]);

        let shift_ins = paste_inputs(PasteKeys::ShiftInsert);
        assert_eq!(shift_ins.len(), 4);
        let ins_vks: Vec<VIRTUAL_KEY> = shift_ins.iter().map(|i| unsafe { i.Anonymous.ki.wVk }).collect();
        assert_eq!(ins_vks, vec![VK_SHIFT, VK_INSERT, VK_INSERT, VK_SHIFT]);
        let ins_flags: Vec<u32> = shift_ins.iter().map(|i| unsafe { i.Anonymous.ki.dwFlags }).collect();
        assert_eq!(ins_flags, vec![0, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP, KEYEVENTF_KEYUP]);
    }
}
