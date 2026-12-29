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
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern, UIA_TextPatternId,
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
    pub window: HWND,
    pub pid: u32,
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

/// Read just the focused element's selection. An empty range is a caret: Ctrl+C in some
/// editors would copy the entire line. Only fall back when there is no text provider.
pub(super) fn selection_or(
    copy: impl FnOnce(&InputSource) -> Result<Option<String>, PlatformError>,
) -> Result<Option<String>, PlatformError> {
    let Some(element) = focused_element() else { return Ok(None) };
    let Some(source) = source_of(&element) else { return Ok(None) };
    let Ok(pattern) = (unsafe { element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }) else {
        return copy(&source);
    };
    let read = || unsafe {
        let ranges = pattern.GetSelection().ok()?;
        if ranges.Length().ok()? != 1 {
            return None;
        }
        let range = ranges.GetElement(0).ok()?;
        // Ask for one extra UTF-16 code unit. A full-length emoji selection followed
        // by more text must not look like an exact fit.
        range.GetText((crate::config::MAX_TEMPLATE_CHARS * 2 + 1) as i32).ok()
    };
    let Some(text) = read().filter(|_| source.is_current()) else { return Ok(None) };
    selection_text(&text)
}

fn selection_text(units: &[u16]) -> Result<Option<String>, PlatformError> {
    if units.len() > crate::config::MAX_TEMPLATE_CHARS * 2 {
        return Err(PlatformError::SelectionTooLong);
    }
    Ok(String::from_utf16(units).ok().filter(|text| !text.is_empty()))
}

#[test]
fn a_bounded_selection_cannot_register_a_truncated_emoji_template() {
    let text = "🎤".repeat(crate::config::MAX_TEMPLATE_CHARS);
    let mut units: Vec<_> = text.encode_utf16().collect();
    assert_eq!(selection_text(&units), Ok(Some(text)));
    units.push(0xd83c);
    assert_eq!(selection_text(&units), Err(PlatformError::SelectionTooLong));
    assert_eq!(selection_text(&[0xd83c]), Ok(None));
    assert_eq!(selection_text(&[]), Ok(None));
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
