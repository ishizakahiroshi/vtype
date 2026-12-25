//! Typing into the foreground app: SendInput with Unicode key events, or the clipboard and
//! Ctrl+V (child plan C5-C2).

use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_INSERT, VK_RETURN, VK_SHIFT, VK_TAB,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::clipboard::ClipboardSnapshot;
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

/// Events sent in one batch before the focused element is checked again. Large enough not to
/// make normal dictation slow, small enough that a long template cannot all go somewhere else.
const TYPE_CHECK_EVENTS: usize = 40;

/// Types the text in batches, checking before each batch that insertion should still continue.
pub fn type_text(text: &str, should_continue: &dyn Fn() -> bool) -> Result<(), PlatformError> {
    type_text_with(text, should_continue, send)
}

fn type_text_with(
    text: &str,
    should_continue: &dyn Fn() -> bool,
    send: impl Fn(&[INPUT]) -> usize,
) -> Result<(), PlatformError> {
    let inputs = inputs_for(&plan_keys(text));
    for (sent, chunk) in inputs.chunks(TYPE_CHECK_EVENTS).enumerate() {
        if !should_continue() {
            return Err(PlatformError::FocusChanged { partly_in: sent > 0 });
        }
        if send(chunk) != chunk.len() {
            return Err(PlatformError::Failed("typing was blocked".into()));
        }
    }
    if !should_continue() {
        return Err(PlatformError::FocusChanged { partly_in: true });
    }
    Ok(())
}

enum PreviousClipboard {
    Text(String),
    Image(arboard::ImageData<'static>),
    Empty,
    Snapshot(ClipboardSnapshot),
}

fn set_clipboard_exclusion(format_name: &str) -> bool {
    let wide: Vec<u16> = format_name.encode_utf16().chain(std::iter::once(0)).collect();
    let format = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
    if format == 0 {
        return false;
    }
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of::<u32>());
        if handle.is_null() {
            return false;
        }
        let data = GlobalLock(handle);
        if data.is_null() {
            GlobalFree(handle);
            return false;
        }
        data.cast::<u32>().write(0);
        let _ = GlobalUnlock(handle);
        if SetClipboardData(format, handle).is_null() {
            GlobalFree(handle);
            return false;
        }
    }
    true
}

/// Marks what is on the clipboard, which this thread holds open, to be kept out of the Windows
/// clipboard history (Win+V) and the cloud clipboard.
pub(super) fn mark_unrecorded() {
    for name in
        ["ExcludeClipboardContentFromMonitorProcessing", "CanUploadToCloudClipboard", "CanIncludeInClipboardHistory"]
    {
        if !set_clipboard_exclusion(name) {
            tracing::warn!(format = name, "could not mark the restored clipboard content");
        }
    }
}

fn mark_clipboard_unrecorded() {
    if unsafe { OpenClipboard(std::ptr::null_mut()) } == 0 {
        return;
    }
    mark_unrecorded();
    unsafe { CloseClipboard() };
}

fn write_unrecorded_text(clipboard: &mut arboard::Clipboard, text: &str) -> Result<(), PlatformError> {
    use arboard::SetExtWindows;
    clipboard.set().exclude_from_history().exclude_from_cloud().text(text.to_string()).map_err(PlatformError::failed)
}

/// What pasting does with the clipboard. Every write is kept out of the Windows clipboard history
/// (Win+V) and the cloud clipboard: the dictated words, and the old text put back afterwards
/// (which may have been kept out by the program that copied it, a password manager for one).
trait PasteClipboard {
    fn previous(&mut self) -> PreviousClipboard;
    fn put_unrecorded(&mut self, text: &str) -> Result<(), PlatformError>;
    fn put_back_unrecorded(&mut self, previous: PreviousClipboard) -> Result<(), PlatformError>;
}

impl PasteClipboard for arboard::Clipboard {
    fn previous(&mut self) -> PreviousClipboard {
        match self.get_text() {
            Ok(t) => PreviousClipboard::Text(t),
            Err(_) => match self.get_image() {
                Ok(img) => PreviousClipboard::Image(arboard::ImageData {
                    width: img.width,
                    height: img.height,
                    bytes: std::borrow::Cow::Owned(img.bytes.into_owned()),
                }),
                Err(_) => PreviousClipboard::Empty,
            },
        }
    }

    fn put_unrecorded(&mut self, text: &str) -> Result<(), PlatformError> {
        write_unrecorded_text(self, text)
    }

    fn put_back_unrecorded(&mut self, previous: PreviousClipboard) -> Result<(), PlatformError> {
        match previous {
            PreviousClipboard::Text(old) => self.put_unrecorded(&old),
            PreviousClipboard::Image(img) => {
                self.set_image(img).map_err(PlatformError::failed)?;
                mark_clipboard_unrecorded();
                Ok(())
            }
            PreviousClipboard::Empty => self.clear().map_err(PlatformError::failed),
            PreviousClipboard::Snapshot(snapshot) => snapshot.restore(),
        }
    }
}

struct SnapshotClipboard {
    inner: arboard::Clipboard,
    snapshot: Option<ClipboardSnapshot>,
}

impl SnapshotClipboard {
    fn new() -> Result<SnapshotClipboard, PlatformError> {
        let snapshot = ClipboardSnapshot::capture()?;
        let inner = arboard::Clipboard::new().map_err(PlatformError::failed)?;
        Ok(SnapshotClipboard { inner, snapshot: Some(snapshot) })
    }
}

impl PasteClipboard for SnapshotClipboard {
    fn previous(&mut self) -> PreviousClipboard {
        match self.snapshot.take() {
            Some(snapshot) => PreviousClipboard::Snapshot(snapshot),
            None => PreviousClipboard::Empty,
        }
    }

    fn put_unrecorded(&mut self, text: &str) -> Result<(), PlatformError> {
        write_unrecorded_text(&mut self.inner, text)
    }

    fn put_back_unrecorded(&mut self, previous: PreviousClipboard) -> Result<(), PlatformError> {
        match previous {
            PreviousClipboard::Snapshot(snapshot) => snapshot.restore(),
            _ => self.inner.put_back_unrecorded(previous),
        }
    }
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
    let mut clipboard = SnapshotClipboard::new()?;
    let keys = paste_keys_for_app(foreground_app_id().as_deref());
    let inputs = paste_inputs(keys);
    paste_with(&mut clipboard, text, || send(&inputs) == inputs.len(), should_continue)
}

fn paste_with(
    clipboard: &mut impl PasteClipboard,
    text: &str,
    press_paste: impl FnOnce() -> bool,
    should_continue: &dyn Fn() -> bool,
) -> Result<(), PlatformError> {
    if !should_continue() {
        return Err(PlatformError::FocusChanged { partly_in: false });
    }
    let previous = clipboard.previous();
    clipboard.put_unrecorded(text)?;
    // The old content not going back (another program keeps the clipboard open) does not change
    // what became of the words: reported as a failure, they would be offered to be pasted again.
    let put_back = |clipboard: &mut _, previous| {
        if let Err(e) = PasteClipboard::put_back_unrecorded(clipboard, previous) {
            tracing::warn!(error = %e, "could not put the old clipboard content back");
        }
    };
    if !should_continue() {
        put_back(clipboard, previous);
        return Err(PlatformError::FocusChanged { partly_in: false });
    }
    let pressed = press_paste();
    thread::sleep(PASTE_RESTORE_DELAY);
    put_back(clipboard, previous);
    if pressed {
        Ok(())
    } else {
        Err(PlatformError::Failed("Ctrl+V was blocked".into()))
    }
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
    if send(&inputs) == inputs.len() {
        Ok(())
    } else {
        Err(PlatformError::Failed("Ctrl+C was blocked".into()))
    }
}

/// The floating mic's buttons: Ctrl+A then Backspace, or the send key.
pub fn press_keys(keys: EditKeys) -> Result<(), PlatformError> {
    let inputs = match keys {
        EditKeys::ClearField => [chord('A' as VIRTUAL_KEY, true), chord(VK_BACK, false)].concat(),
        EditKeys::Send(SendKey::Enter) => chord(VK_RETURN, false),
        EditKeys::Send(SendKey::CtrlEnter) => chord(VK_RETURN, true),
    };
    if send(&inputs) == inputs.len() {
        Ok(())
    } else {
        Err(PlatformError::Failed("the keys were blocked".into()))
    }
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

    /// A clipboard that records what is done to it (the user's own clipboard is never touched).
    struct FakeClipboard {
        held: Option<PreviousClipboard>,
        log: Vec<String>,
        /// Another program keeps the clipboard open when the old content is to go back.
        restore_fails: bool,
    }

    fn fake_clipboard(held: Option<PreviousClipboard>) -> FakeClipboard {
        FakeClipboard { held, log: vec![], restore_fails: false }
    }

    impl PasteClipboard for FakeClipboard {
        fn previous(&mut self) -> PreviousClipboard {
            self.held.take().unwrap_or(PreviousClipboard::Empty)
        }
        fn put_unrecorded(&mut self, text: &str) -> Result<(), PlatformError> {
            self.log.push(format!("unrecorded {text}"));
            Ok(())
        }
        fn put_back_unrecorded(&mut self, previous: PreviousClipboard) -> Result<(), PlatformError> {
            self.log.push(match previous {
                PreviousClipboard::Text(t) => format!("back unrecorded {t}"),
                PreviousClipboard::Image(_) => "back image".into(),
                PreviousClipboard::Empty => "back empty".into(),
                PreviousClipboard::Snapshot(_) => "back snapshot".into(),
            });
            if self.restore_fails {
                return Err(PlatformError::Failed("the clipboard is busy".into()));
            }
            Ok(())
        }
    }

    #[test]
    fn pasting_keeps_the_words_and_the_restored_text_out_of_the_clipboard_history() {
        let mut clipboard = fake_clipboard(Some(PreviousClipboard::Text("copied before".into())));
        let mut pressed = false;
        let outcome = paste_with(
            &mut clipboard,
            "dictated words",
            || {
                pressed = true;
                true
            },
            &|| true,
        );
        assert!(outcome.is_ok());
        assert!(pressed);
        assert_eq!(clipboard.log, ["unrecorded dictated words", "back unrecorded copied before"]);
        // Nothing was there: cleared afterwards, even when Ctrl+V was blocked.
        let mut clipboard = fake_clipboard(None);
        assert!(paste_with(&mut clipboard, "abc", || false, &|| true).is_err());
        assert_eq!(clipboard.log, ["unrecorded abc", "back empty"]);
    }

    #[test]
    fn paste_restores_the_clipboard_when_the_focus_check_fails_before_the_shortcut() {
        let mut clipboard = fake_clipboard(Some(PreviousClipboard::Text("copied before".into())));
        let checks = std::cell::Cell::new(0);
        let outcome =
            paste_with(&mut clipboard, "dictated words", || panic!("must not paste after the focus changed"), &|| {
                let n = checks.get() + 1;
                checks.set(n);
                n == 1
            });
        assert_eq!(outcome, Err(PlatformError::FocusChanged { partly_in: false }));
        assert_eq!(clipboard.log, ["unrecorded dictated words", "back unrecorded copied before"]);
    }

    #[test]
    fn pasted_words_count_as_pasted_even_when_the_old_content_cannot_go_back() {
        // Reported as a failure, the words would be offered on the clipboard and pasted twice.
        let mut clipboard = FakeClipboard { restore_fails: true, ..fake_clipboard(None) };
        assert_eq!(paste_with(&mut clipboard, "dictated words", || true, &|| true), Ok(()));
        assert_eq!(clipboard.log, ["unrecorded dictated words", "back empty"]);
        // A focus that moved stays that, not a failure to paste.
        let mut clipboard = FakeClipboard { restore_fails: true, ..fake_clipboard(None) };
        let checks = std::cell::Cell::new(0);
        let outcome = paste_with(&mut clipboard, "abc", || panic!("must not paste"), &|| {
            checks.set(checks.get() + 1);
            checks.get() == 1
        });
        assert_eq!(outcome, Err(PlatformError::FocusChanged { partly_in: false }));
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
