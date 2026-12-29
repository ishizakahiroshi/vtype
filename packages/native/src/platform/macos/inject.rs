//! Typing into the front app (child plan C6-C2): CGEvent key presses that carry up to 20 UTF-16
//! units each, or the clipboard and Cmd+V. The caller has checked the Accessibility permission;
//! without it macOS drops these events without saying so.

use std::thread;
use std::time::Duration;

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardContentsOptions, NSPasteboardItem, NSPasteboardTypeString, NSPasteboardWriting,
};
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventTapLocation, CGKeyCode};
use objc2_foundation::{NSArray, NSData, NSString};

use super::system;
use crate::config::{InjectMethod, SendKey};
use crate::platform::{EditKeys, InjectOutcome, PlatformError};
use crate::text_chunks::{key_steps, KeyStep, MAC_MAX_UNITS};

/// How long the pasted text stays on the clipboard before the old content comes back.
const PASTE_RESTORE_DELAY: Duration = Duration::from_millis(300);
/// A breath between events, so a busy app does not lose one.
const EVENT_GAP: Duration = Duration::from_millis(2);

// Virtual key codes (Carbon's kVK_*), the same on every keyboard layout.
const KEY_RETURN: CGKeyCode = 36;
const KEY_TAB: CGKeyCode = 48;
const KEY_V: CGKeyCode = 9;
const KEY_A: CGKeyCode = 0;
const KEY_DELETE: CGKeyCode = 51;

/// The floating mic's buttons: Cmd+A then Delete (Backspace), or the send key (Ctrl+Enter is
/// Cmd+Enter on macOS).
pub fn press_keys(keys: EditKeys) -> Result<(), PlatformError> {
    let none = CGEventFlags(0);
    let ok = match keys {
        EditKeys::ClearField => press(KEY_A, None, CGEventFlags::MaskCommand) && press(KEY_DELETE, None, none),
        EditKeys::Send(SendKey::Enter) => press(KEY_RETURN, None, none),
        EditKeys::Send(SendKey::CtrlEnter) => press(KEY_RETURN, None, CGEventFlags::MaskCommand),
    };
    if ok {
        Ok(())
    } else {
        Err(PlatformError::Failed("the keys could not be sent".into()))
    }
}

/// Presses and releases `key`. With `text`, the press types that text instead of the key's own
/// character (the key code is then only a carrier). No modifier flags, so a still-held Control or
/// Option from the shortcut does not turn the text into shortcuts.
fn press(key: CGKeyCode, text: Option<&[u16]>, flags: CGEventFlags) -> bool {
    // Allocate both before posting either. A false result now guarantees that nothing was sent.
    let Some(down) = CGEvent::new_keyboard_event(None, key, true) else { return false };
    let Some(up) = CGEvent::new_keyboard_event(None, key, false) else { return false };
    for event in [down, up] {
        CGEvent::set_flags(Some(&event), flags);
        if let Some(units) = text {
            unsafe { CGEvent::keyboard_set_unicode_string(Some(&event), units.len() as _, units.as_ptr()) };
        }
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        thread::sleep(EVENT_GAP);
    }
    true
}

trait Pasteboard {
    type Saved;
    fn count(&self) -> isize;
    fn save(&self) -> Option<Self::Saved>;
    fn prepare(&self) -> isize;
    fn put(&self, text: &str, cleared: isize) -> Option<(isize, bool)>;
    fn restore(&self, saved: Self::Saved) -> bool;
}

impl Pasteboard for NSPasteboard {
    type Saved = Retained<NSArray<ProtocolObject<dyn NSPasteboardWriting>>>;

    fn count(&self) -> isize {
        self.changeCount()
    }

    fn save(&self) -> Option<Self::Saved> {
        // An item can have both text and rich data. Materialize every representation while
        // the original owner can still supply it, keeping item boundaries and type order.
        let mut saved = Vec::new();
        for source in self.pasteboardItems()?.to_vec() {
            let target = NSPasteboardItem::new();
            let types = source.types();
            if types.count() == 0 {
                return None;
            }
            for kind in types.to_vec() {
                let data = source.dataForType(&kind)?;
                if !target.setData_forType(&data, &kind) {
                    return None;
                }
            }
            saved.push(ProtocolObject::from_retained(target));
        }
        Some(NSArray::from_retained_slice(&saved))
    }

    fn prepare(&self) -> isize {
        self.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly)
    }

    fn put(&self, text: &str, cleared: isize) -> Option<(isize, bool)> {
        // A copy between writing and sampling changeCount must not be mistaken for ours.
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).ok()?;
        let tag = NSString::from_str("org.vtype.temporary-paste");
        let value = NSData::with_bytes(&nonce);
        let item = NSPasteboardItem::new();
        if !item.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString })
            || !item.setData_forType(&value, &tag)
            || !item.setData_forType(&NSData::new(), &NSString::from_str("org.nspasteboard.ConcealedType"))
            || self.count() != cleared
        {
            return None;
        }
        let written = self.writeObjects(&NSArray::from_retained_slice(&[ProtocolObject::from_retained(item)]));
        if self.dataForType(&tag).as_ref() != Some(&value) {
            return None;
        }
        system::mark_clipboard_private();
        let count = self.changeCount();
        // A rejected write can still have changed the pasteboard. Restore it, but do not paste.
        (self.dataForType(&tag).as_ref() == Some(&value)).then_some((count, written))
    }

    fn restore(&self, saved: Self::Saved) -> bool {
        let cleared = self.prepare();
        self.count() == cleared && (saved.count() == 0 || self.writeObjects(&saved))
    }
}

fn paste_with(
    board: &impl Pasteboard,
    text: &str,
    check: &dyn Fn() -> bool,
    press_v: impl FnOnce() -> bool,
) -> Result<(), PlatformError> {
    // A regular error would make the daemon unconditionally copy over the pasteboard.
    let stop = PlatformError::FocusChanged { partly_in: false };
    if !check() {
        return Err(stop);
    }
    let before = board.count();
    let saved = board.save().ok_or(PlatformError::ClipboardUnavailable)?;
    if !check() {
        return Err(stop);
    }
    if board.count() != before {
        return Err(PlatformError::ClipboardUnavailable);
    }
    let cleared = board.prepare();
    let (ours, written) = board.put(text, cleared).unwrap_or((cleared, false));
    let focused = written && check();
    let ready = focused && board.count() == ours;
    let sent = ready && press_v();
    // Also restore after a rejected write or a focus change, but never over a newer copy.
    if board.count() == ours && !board.restore(saved) {
        return Err(PlatformError::ClipboardRestoreFailed { paste_sent: sent });
    }
    if sent {
        Ok(())
    } else if !written || (focused && !ready) {
        Err(PlatformError::ClipboardUnavailable)
    } else {
        Err(stop)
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
    let none = CGEventFlags(0);
    inject_with(
        text,
        method,
        should_continue,
        |step| match step {
            KeyStep::Text(units) => press(0, Some(&units), none),
            KeyStep::Enter => press(KEY_RETURN, None, none),
            KeyStep::Tab => press(KEY_TAB, None, none),
        },
        || {
            autoreleasepool(|_| {
                paste_with(&*NSPasteboard::generalPasteboard(), text, should_continue, || {
                    let pressed = press(KEY_V, None, CGEventFlags::MaskCommand);
                    if pressed {
                        thread::sleep(PASTE_RESTORE_DELAY);
                    }
                    pressed
                })
            })
        },
    )
}

fn inject_with(
    text: &str,
    method: InjectMethod,
    check: &dyn Fn() -> bool,
    mut send: impl FnMut(KeyStep) -> bool,
    paste: impl FnOnce() -> Result<(), PlatformError>,
) -> Result<InjectOutcome, PlatformError> {
    if method == InjectMethod::Paste {
        return paste().map(|()| InjectOutcome::Pasted);
    }
    let mut typed = false;
    for step in key_steps(text, MAC_MAX_UNITS) {
        if !check() {
            return Err(PlatformError::FocusChanged { partly_in: typed });
        }
        if !send(step) {
            if !typed && method == InjectMethod::Auto {
                return paste().map(|()| InjectOutcome::Pasted);
            }
            // Type must not trigger the daemon's unconditional clipboard fallback either.
            return Err(PlatformError::FocusChanged { partly_in: typed });
        }
        typed = true;
    }
    if check() {
        Ok(InjectOutcome::Typed)
    } else {
        Err(PlatformError::FocusChanged { partly_in: typed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn auto_can_fall_back_only_before_the_first_event() {
        let result = inject_with("a\nb", InjectMethod::Auto, &|| true, |_| false, || Ok(()));
        assert_eq!(result, Ok(InjectOutcome::Pasted));
        let result = inject_with("a", InjectMethod::Type, &|| true, |_| false, || panic!());
        assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: false }));
        let mut sent = 0;
        let result = inject_with(
            "a\nb",
            InjectMethod::Auto,
            &|| true,
            |_| {
                sent += 1;
                sent == 1
            },
            || panic!("the first letter went in"),
        );
        assert_eq!(sent, 2);
        assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: true }));
    }

    #[derive(Default)]
    struct Board {
        count: Cell<isize>,
        items: RefCell<Vec<Vec<&'static str>>>,
        unreadable: bool,
        reject_write: bool,
        partial_write: bool,
        reject_restore: bool,
    }

    impl Pasteboard for Board {
        type Saved = Vec<Vec<&'static str>>;
        fn count(&self) -> isize {
            self.count.get()
        }
        fn save(&self) -> Option<Self::Saved> {
            (!self.unreadable).then(|| self.items.borrow().clone())
        }
        fn prepare(&self) -> isize {
            self.items.borrow_mut().clear();
            self.count.set(self.count() + 1);
            self.count()
        }
        fn put(&self, _: &str, cleared: isize) -> Option<(isize, bool)> {
            if self.reject_write || self.count() != cleared {
                return None;
            }
            self.items.replace(vec![vec!["voice"]]);
            self.count.set(cleared + 1);
            Some((self.count(), !self.partial_write))
        }
        fn restore(&self, saved: Self::Saved) -> bool {
            self.prepare();
            self.items.replace(saved);
            !self.reject_restore
        }
    }

    #[test]
    fn preserves_every_item_or_declines_the_paste() {
        let original = vec![vec!["text", "html"], vec!["image"]];
        for reject_write in [false, true] {
            let board = Board { items: RefCell::new(original.clone()), reject_write, ..Board::default() };
            let result = paste_with(&board, "voice", &|| true, || !reject_write);
            assert_eq!(result.is_ok(), !reject_write);
            assert_eq!(*board.items.borrow(), original);
        }
        let board = Board { items: RefCell::new(original.clone()), partial_write: true, ..Board::default() };
        assert_eq!(
            paste_with(&board, "voice", &|| true, || panic!("write rejected")),
            Err(PlatformError::ClipboardUnavailable)
        );
        assert_eq!(*board.items.borrow(), original);
        let board = Board { unreadable: true, ..Board::default() };
        assert_eq!(paste_with(&board, "voice", &|| true, || panic!()), Err(PlatformError::ClipboardUnavailable));
        assert_eq!(board.count(), 0);
        let board = Board { reject_restore: true, ..Board::default() };
        assert_eq!(
            paste_with(&board, "voice", &|| true, || true),
            Err(PlatformError::ClipboardRestoreFailed { paste_sent: true })
        );
    }

    #[test]
    fn a_cancelled_or_unsent_paste_restores_the_original() {
        for lost_focus in [false, true] {
            let original = vec![vec!["text", "html"]];
            let board = Board { items: RefCell::new(original.clone()), ..Board::default() };
            let result = paste_with(&board, "voice", &|| !lost_focus || board.count() == 0, || {
                assert!(!lost_focus);
                false
            });
            assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: false }));
            assert_eq!(*board.items.borrow(), original);
        }
    }

    #[test]
    fn a_new_copy_wins_even_when_its_text_matches() {
        let board = Board::default();
        let result = paste_with(&board, "voice", &|| true, || {
            board.count.set(board.count() + 1);
            true
        });
        assert_eq!(result, Ok(()));
        assert_eq!(*board.items.borrow(), [vec!["voice"]]);
        let before = board.count();
        let result = paste_with(
            &board,
            "voice",
            &|| {
                if board.count() != before {
                    board.prepare();
                    board.items.replace(vec![vec!["newer"]]);
                }
                true
            },
            || panic!("the user copied just before Cmd+V"),
        );
        assert_eq!(result, Err(PlatformError::ClipboardUnavailable));
        assert_eq!(*board.items.borrow(), [vec!["newer"]]);
    }
}
