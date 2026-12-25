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
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, IUIAutomationElement};

use crate::platform::{FieldInfo, Rect};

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
