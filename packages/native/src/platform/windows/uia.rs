//! What the focused element of the foreground app is, through UI Automation (child plan C5-C2):
//! whether it is a password field, where it is, and which program it belongs to.
//!
//! COM is initialized (multithreaded) on whichever thread asks, once; the daemon asks from its one
//! worker thread.

use std::cell::RefCell;

use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetElemsize, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern, IUIAutomationTextRange,
    SupportedTextSelection_Multiple, SupportedTextSelection_Single, TextPatternRangeEndpoint_End,
    TextPatternRangeEndpoint_Start, UIA_TextPatternId,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::platform::{FieldInfo, PlatformError, Rect};

thread_local! {
    static AUTOMATION: RefCell<Option<IUIAutomation>> = const { RefCell::new(None) };
}

fn automation() -> Option<IUIAutomation> {
    AUTOMATION.with(|slot| {
        if slot.borrow().is_none() {
            unsafe {
                // S_FALSE (already initialized) is fine; a different apartment is not ours to fix.
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                match CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
                    Ok(a) => *slot.borrow_mut() = Some(a),
                    Err(e) => tracing::warn!(error = %e, "UI Automation is not available"),
                }
            }
        }
        slot.borrow().clone()
    })
}

pub fn focused_element() -> Option<IUIAutomationElement> {
    let uia = automation()?;
    unsafe { uia.GetFocusedElement().ok() }
}

/// The element's UIA runtime id as opaque bytes. It is not stable across restarts, only stable
/// enough to tell whether the same element still has the focus during one insertion.
fn runtime_id(element: &IUIAutomationElement) -> Option<String> {
    unsafe {
        let array = element.GetRuntimeId().ok()?;
        if array.is_null() {
            return None;
        }
        let finish = |value: Option<String>| {
            let _ = SafeArrayDestroy(array);
            value
        };
        let lower = match SafeArrayGetLBound(array, 1) {
            Ok(v) => v,
            Err(_) => return finish(None),
        };
        let upper = match SafeArrayGetUBound(array, 1) {
            Ok(v) => v,
            Err(_) => return finish(None),
        };
        if upper < lower {
            return finish(None);
        }
        let count = (upper - lower + 1) as usize;
        let len = match count.checked_mul(SafeArrayGetElemsize(array) as usize) {
            Some(v) => v,
            None => return finish(None),
        };
        let mut data = std::ptr::null_mut();
        if SafeArrayAccessData(array, &mut data).is_err() || data.is_null() {
            return finish(None);
        }
        let bytes = std::slice::from_raw_parts(data as *const u8, len);
        let mut hex = String::with_capacity(len * 2);
        for byte in bytes {
            use std::fmt::Write;
            let _ = write!(hex, "{byte:02x}");
        }
        let _ = SafeArrayUnaccessData(array);
        finish(Some(hex))
    }
}

/// A runtime id alone need not distinguish two processes or a change of foreground window.
#[derive(PartialEq, Eq)]
pub(super) struct InputSource {
    window: HWND,
    pid: u32,
    key: String,
}

impl InputSource {
    pub fn is_current(&self) -> bool {
        input_source().as_ref() == Some(self)
    }
}

fn source_of(element: &IUIAutomationElement) -> Option<InputSource> {
    unsafe {
        let window = GetForegroundWindow();
        let mut pid = 0;
        if window.is_null()
            || GetWindowThreadProcessId(window, &mut pid) == 0
            || pid == 0
            || u32::try_from(element.CurrentProcessId().ok()?).ok()? != pid
            || !element.CurrentHasKeyboardFocus().ok()?.as_bool()
            || element.CurrentIsPassword().ok()?.as_bool()
            || matches!(
                super::system_process_name(pid)?.as_str(),
                "credentialuibroker.exe" | "consent.exe" | "logonui.exe"
            )
        {
            return None;
        }
        let key = runtime_id(element).filter(|id| !id.is_empty())?;
        (GetForegroundWindow() == window).then_some(InputSource { window, pid, key })
    }
}

pub(super) fn input_source() -> Option<InputSource> {
    source_of(&focused_element()?)
}

/// Only UIA can tie the text to a selection. A second copy in the same field is
/// indistinguishable from a requested copy by clipboard owner or sequence number.
pub(super) fn selected_text() -> Result<Option<String>, PlatformError> {
    let element = focused_element().ok_or(PlatformError::Unsupported)?;
    let source = source_of(&element).ok_or(PlatformError::Unsupported)?;
    let trusted = |range: &IUIAutomationTextRange| unsafe {
        let Ok(enclosing) = range.GetEnclosingElement() else { return false };
        enclosing.CurrentProcessId().is_ok_and(|pid| u32::try_from(pid) == Ok(source.pid))
            && enclosing.CurrentIsPassword().is_ok_and(|password| !password.as_bool())
            && source.is_current()
    };
    let ranges = || unsafe {
        let pattern: IUIAutomationTextPattern = element.GetCurrentPatternAs(UIA_TextPatternId).ok()?;
        let mode = pattern.SupportedTextSelection().ok()?;
        if mode != SupportedTextSelection_Single && mode != SupportedTextSelection_Multiple {
            return None;
        }
        let ranges = pattern.GetSelection().ok()?;
        Some((ranges.Length().ok()?, ranges))
    };
    verified_selection(
        trusted,
        ranges,
        |ranges| unsafe { ranges.GetElement(0).ok()?.Clone().ok() },
        |a, b| unsafe { a.Compare(b).is_ok_and(|same| same.as_bool()) },
        |range| unsafe {
            selection_text(
                range.CompareEndpoints(TextPatternRangeEndpoint_Start, range, TextPatternRangeEndpoint_End).ok(),
                |limit| range.GetText(limit).ok(),
                || trusted(range),
                // Some providers return a short prefix even below the requested limit.
                |text| {
                    range
                        .FindText(text, false, false)
                        .and_then(|found| range.Compare(&found))
                        .is_ok_and(|b| b.as_bool())
                },
            )
        },
    )
}

fn verified_selection<L, R>(
    mut current: impl FnMut(&R) -> bool,
    mut ranges: impl FnMut() -> Option<(i32, L)>,
    first: impl Fn(L) -> Option<R>,
    same: impl Fn(&R, &R) -> bool,
    mut read: impl FnMut(&R) -> Result<Option<String>, PlatformError>,
) -> Result<Option<String>, PlatformError> {
    let mut checked = |previous: Option<&R>| {
        let Some((1, list)) = ranges() else { return Err(PlatformError::Unsupported) };
        let range = first(list).ok_or(PlatformError::Unsupported)?;
        if previous.is_some_and(|old| !same(old, &range)) || !current(&range) {
            return Err(PlatformError::FocusChanged { partly_in: false });
        }
        Ok(range)
    };
    // Compare both endpoints and contents. Recheck focus and selection after each read.
    let initial = checked(None)?;
    let text = read(&initial)?;
    let confirmation = checked(Some(&initial))?;
    if read(&confirmation)? != text {
        return Err(PlatformError::FocusChanged { partly_in: false });
    }
    checked(Some(&initial))?;
    Ok(text)
}

fn selection_text<T: std::ops::Deref<Target = [u16]>>(
    endpoints: Option<i32>,
    read: impl FnOnce(i32) -> Option<T>,
    mut still_trusted: impl FnMut() -> bool,
    covers_range: impl FnOnce(&T) -> bool,
) -> Result<Option<String>, PlatformError> {
    match endpoints {
        Some(0) => return Ok(None), // A confirmed caret. Do not ask the provider for text.
        Some(..=-1) => {}
        _ => return Err(PlatformError::Unsupported),
    }
    // CompareEndpoints calls the provider. Recheck the field before requesting any text.
    if !still_trusted() {
        return Err(PlatformError::FocusChanged { partly_in: false });
    }
    // One extra UTF-16 unit distinguishes an exact fit of emoji from a truncated selection.
    const MAX_UNITS: usize = crate::config::MAX_TEMPLATE_CHARS * 2;
    let units = read((MAX_UNITS + 1) as i32).ok_or(PlatformError::Unsupported)?;
    // Check again before asking the provider to find the returned text in this range.
    if !still_trusted() {
        return Err(PlatformError::FocusChanged { partly_in: false });
    }
    if units.len() > MAX_UNITS {
        return Err(PlatformError::SelectionTooLong);
    }
    let text = String::from_utf16(&units).map_err(|_| PlatformError::Unsupported)?;
    if text.chars().count() > crate::config::MAX_TEMPLATE_CHARS {
        return Err(PlatformError::SelectionTooLong);
    }
    if text.is_empty() || !covers_range(&units) {
        return Err(PlatformError::Unsupported);
    }
    Ok(Some(text))
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use crate::config::MAX_TEMPLATE_CHARS;
    use PlatformError::{FocusChanged, SelectionTooLong, Unsupported};

    fn selected(units: &[u16]) -> Result<Option<String>, PlatformError> {
        selection_text(
            Some(-1),
            |limit| {
                assert_eq!(limit as usize, MAX_TEMPLATE_CHARS * 2 + 1);
                Some(&units[..units.len().min(limit as usize)])
            },
            || true,
            |_| true,
        )
    }

    #[test]
    fn a_bounded_selection_cannot_register_a_truncated_emoji_template() {
        let text = "🎤".repeat(MAX_TEMPLATE_CHARS);
        let mut units: Vec<_> = text.encode_utf16().collect();
        assert_eq!(selected(&units), Ok(Some(text)));
        units.push(0xd83c);
        assert_eq!(selected(&units), Err(SelectionTooLong));
        units.push(0xdfa4);
        assert_eq!(selected(&units), Err(SelectionTooLong));
        assert_eq!(selected(&vec![65; MAX_TEMPLATE_CHARS + 1]), Err(SelectionTooLong));
        assert_eq!(selected(&[0xd83c]), Err(Unsupported));
        assert_eq!(selected(&[]), Err(Unsupported));
        let mut trusted = [true].into_iter();
        assert_eq!(
            selection_text::<Vec<u16>>(Some(-1), |_| None, || trusted.next().unwrap(), |_| unreachable!()),
            Err(Unsupported)
        );
        assert_eq!(trusted.next(), None);
        assert_eq!(selection_text(Some(-1), |_| Some(vec![65]), || true, |_| false), Err(Unsupported));
    }

    #[test]
    fn a_field_protected_during_the_endpoint_check_must_not_be_read() {
        let result = selection_text::<Vec<u16>>(
            Some(-1),
            |_| panic!("must not request text"),
            || false,
            |_| panic!("must not search"),
        );
        assert_eq!(result, Err(FocusChanged { partly_in: false }));
    }

    #[test]
    fn a_field_protected_during_the_read_must_not_be_searched() {
        let mut trusted = [true, false].into_iter();
        let result =
            selection_text(Some(-1), |_| Some(vec![65]), || trusted.next().unwrap(), |_| panic!("must not search"));
        assert_eq!(result, Err(FocusChanged { partly_in: false }));
    }

    #[test]
    fn only_a_confirmed_caret_means_no_selection() {
        for order in [Some(0), Some(1), None] {
            let result = verified_selection(
                |_| true,
                || Some((1, 7)),
                Some,
                PartialEq::eq,
                |_| {
                    selection_text::<Vec<u16>>(
                        order,
                        |_| panic!("must not read text"),
                        || unreachable!(),
                        |_| unreachable!(),
                    )
                },
            );
            assert_eq!(result, if order == Some(0) { Ok(None) } else { Err(Unsupported) });
        }
    }

    #[test]
    fn missing_provider_or_ambiguous_ranges_never_read_text() {
        for ranges in [None, Some((0, 7)), Some((2, 7))] {
            let result = verified_selection(
                |_| true,
                || ranges,
                |_| -> Option<u8> { panic!("must not pick a range") },
                PartialEq::eq,
                |_| panic!("must not read text"),
            );
            assert_eq!(result, Err(Unsupported));
        }
        let missing = verified_selection(
            |_| true,
            || Some((1, 7)),
            |_| None::<u8>,
            PartialEq::eq,
            |_| panic!("must not read a missing range"),
        );
        assert_eq!(missing, Err(Unsupported));
    }

    #[test]
    fn the_same_non_protected_field_range_and_contents_must_survive_both_reads() {
        let capture = |focus: [bool; 3], positions: [u8; 3], words: [&str; 2]| {
            let mut focus = focus.into_iter();
            let mut positions = positions.into_iter();
            let mut reads = 0;
            let result = verified_selection(
                |_| focus.next().unwrap(),
                || Some((1, positions.next().unwrap())),
                Some,
                PartialEq::eq,
                |_| {
                    let text = words[reads];
                    reads += 1;
                    selected(&text.encode_utf16().collect::<Vec<_>>())
                },
            );
            (result, reads)
        };
        let ok = [true; 3];
        let same = [7; 3];
        let text = ["選択🎤"; 2];
        let changed = || Err(FocusChanged { partly_in: false });
        assert_eq!(capture(ok, same, text), (Ok(Some(text[0].into())), 2));
        assert_eq!(capture([false, true, true], same, text), (changed(), 0));
        assert_eq!(capture([true, false, true], same, text), (changed(), 1));
        assert_eq!(capture([true, true, false], same, text), (changed(), 2));
        assert_eq!(capture(ok, [7, 8, 8], text), (changed(), 1));
        assert_eq!(capture(ok, [7, 7, 8], text), (changed(), 2));
        assert_eq!(capture(ok, same, ["first", "other"]), (changed(), 2));
    }
}

pub fn describe(element: &IUIAutomationElement) -> FieldInfo {
    unsafe {
        let is_password = element.CurrentIsPassword().ok().map(|b| b.as_bool());
        let caret_rect = element.CurrentBoundingRectangle().ok().map(|r| Rect {
            x: r.left,
            y: r.top,
            width: r.right - r.left,
            height: r.bottom - r.top,
        });
        let app_id = element.CurrentProcessId().ok().and_then(|pid| super::system_process_name(pid as u32));
        // The same test as the beside mic's: an editable edit or document control.
        let is_text_field = Some(super::beside::probe(element, false).is_text_field);
        let focus_key = runtime_id(element);
        let is_terminal = super::inject::is_terminal_app(app_id.as_deref());
        FieldInfo { is_password, caret_rect, app_id, is_text_field, focus_key, focus_bounds: None, is_terminal }
    }
}

/// The element of a given window (for checks that must not depend on who has the focus).
pub fn element_for_window(hwnd: isize) -> Option<IUIAutomationElement> {
    let uia = automation()?;
    unsafe { uia.ElementFromHandle(windows::Win32::Foundation::HWND(hwnd as *mut _)).ok() }
}

pub fn window_field(hwnd: isize) -> FieldInfo {
    element_for_window(hwnd).map(|e| describe(&e)).unwrap_or_default()
}

pub fn focused_field() -> FieldInfo {
    focused_element().map(|e| describe(&e)).unwrap_or_default()
}

/// Exercise the same UI Automation provider as a native password box without focusing an app,
/// entering text or looking at the user's current input field.
#[cfg(test)]
#[test]
fn hidden_windows_edits_report_password_and_distinct_focus_keys() {
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, IsWindowVisible, PeekMessageW, ES_PASSWORD, MSG, PM_REMOVE,
        WS_CHILD, WS_POPUP, WS_VISIBLE,
    };

    unsafe {
        let parent = CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            null(),
            WS_POPUP,
            0,
            0,
            240,
            80,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        assert!(!parent.is_null());
        let edit = |style, y| {
            CreateWindowExW(
                0,
                windows_sys::w!("EDIT"),
                null(),
                WS_CHILD | WS_VISIBLE | style,
                0,
                y,
                200,
                24,
                parent,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        let plain = edit(0, 0);
        let password = edit(ES_PASSWORD as u32, 30);
        assert!(!plain.is_null() && !password.is_null());
        assert_eq!(IsWindowVisible(password), 0);

        // UIA calls belong on the worker. Keep the owning thread responsive while it queries us.
        let handles = [plain as isize, password as isize];
        let worker = std::thread::spawn(move || handles.map(window_field));
        let until = Instant::now() + Duration::from_secs(10);
        while !worker.is_finished() && Instant::now() < until {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        DestroyWindow(parent);
        assert!(worker.is_finished(), "UI Automation did not answer");
        let [plain, password] = worker.join().unwrap();
        assert_eq!(plain.is_password, Some(false));
        assert_eq!(password.is_password, Some(true));
        assert!(plain.focus_key.is_some() && password.focus_key.is_some());
        assert_ne!(plain.focus_key, password.focus_key);
    }
}
