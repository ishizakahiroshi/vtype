//! The Accessibility API (child plan C6-C2): whether vtype may send keystrokes, and what the
//! focused element of the front app is (a password field, where it is, whose it is).
//!
//! Safe to call from any thread. Without the permission every question answers "unknown".

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_app_kit::NSRunningApplication;
use objc2_application_services::{
    kAXTrustedCheckOptionPrompt, AXError, AXIsProcessTrusted, AXIsProcessTrustedWithOptions, AXUIElement, AXValue,
    AXValueType,
};
use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFRange, CFRetained, CFString, CFType, CGPoint, CGSize,
};

use crate::config::MAX_TEMPLATE_CHARS;
use crate::input_safety::focus_key_without_id;
use crate::platform::{FieldInfo, PlatformError, Rect};

/// The subrole AppKit (and Chrome) give a password field.
const SECURE_TEXT_FIELD: &str = "AXSecureTextField";
/// How long one question may keep us waiting on a busy app.
const MESSAGING_TIMEOUT_SECONDS: f32 = 0.5;

/// Whether vtype is allowed to control the computer. With `prompt`, macOS shows its own dialog
/// that leads to System Settings (only when not allowed yet; it does not change the answer).
pub fn trusted(prompt: bool) -> bool {
    unsafe {
        if !prompt {
            return AXIsProcessTrusted();
        }
        let key: &CFString = kAXTrustedCheckOptionPrompt;
        let options = CFDictionary::<CFString, CFBoolean>::from_slices(&[key], &[CFBoolean::new(true)]);
        AXIsProcessTrustedWithOptions(Some(options.as_opaque()))
    }
}

pub(super) fn attribute(element: &AXUIElement, name: &'static str) -> Option<CFRetained<CFType>> {
    let name = CFString::from_static_str(name);
    let mut value: *const CFType = std::ptr::null();
    let err = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if err != AXError::Success || value.is_null() {
        return None;
    }
    // Copy… returns +1; hand it to CFRetained to release.
    NonNull::new(value as *mut CFType).map(|p| unsafe { CFRetained::from_raw(p) })
}

pub(super) fn point_or_size<T: Default>(element: &AXUIElement, name: &'static str, kind: AXValueType) -> Option<T> {
    let value = attribute(element, name)?.downcast::<AXValue>().ok()?;
    let mut out = T::default();
    let ok = unsafe { value.value(kind, NonNull::from(&mut out).cast::<c_void>()) };
    ok.then_some(out)
}

pub(super) fn bundle_id(element: &AXUIElement) -> Option<String> {
    let mut pid: i32 = 0;
    let err = unsafe { element.pid(NonNull::from(&mut pid)) };
    if err != AXError::Success || pid <= 0 {
        return None;
    }
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    app.bundleIdentifier().map(|s| s.to_string())
}

fn password(role: Option<&str>, subrole: Option<&str>) -> Option<bool> {
    match (role, subrole) {
        (Some(SECURE_TEXT_FIELD), _) | (_, Some(SECURE_TEXT_FIELD)) => Some(true),
        // A text field whose secure subrole cannot be read may still be a custom-rendered
        // password field (Electron/Qt). Unknown must not turn into "safe".
        (Some("AXTextField") | None, None) => None,
        _ => Some(false),
    }
}

fn can_read_selection(role: Option<&str>, subrole: Option<&str>) -> bool {
    !matches!(role, None | Some("" | "AXUnknown" | SECURE_TEXT_FIELD))
        && !matches!(subrole, Some("" | "AXUnknown"))
        && password(role, subrole) == Some(false)
}

/// AX ranges count UTF-16 units, while the template limit counts Unicode characters.
fn selection_with(
    focused: impl Fn() -> bool,
    range: impl Fn() -> Option<(isize, isize, isize, isize)>,
    read: impl Fn(usize) -> Option<Vec<u16>>,
) -> Result<Option<String>, PlatformError> {
    let changed = PlatformError::FocusChanged { partly_in: false };
    if !focused() {
        return Err(changed);
    }
    let original @ (count, start, length, total) = range().ok_or(PlatformError::Unsupported)?;
    if start < 0
        || length < 0
        || start.checked_add(length).is_none_or(|end| end > total)
        || !(count == 1 || count == 0 && length == 0)
    {
        return Err(PlatformError::Unsupported);
    }
    let length = length as usize;
    if length > 2 * MAX_TEMPLATE_CHARS {
        return Err(PlatformError::SelectionTooLong);
    }
    let mut selected = None;
    if length > 0 {
        for _ in 0..2 {
            if !focused() {
                return Err(changed);
            }
            let units = read(length).filter(|s| s.len() == length).ok_or(PlatformError::Unsupported)?;
            let text = String::from_utf16(&units).map_err(|_| PlatformError::Unsupported)?;
            if text.chars().count() > MAX_TEMPLATE_CHARS {
                return Err(PlatformError::SelectionTooLong);
            }
            if selected.as_ref().is_some_and(|old| old != &text) || range() != Some(original) {
                return Err(changed);
            }
            selected = Some(text);
        }
    }
    if !focused() {
        return Err(changed);
    }
    Ok(selected)
}

/// Keep the original AX object throughout. Never ask for AXValue or synthesize a copy.
pub fn selected_text() -> Result<Option<String>, PlatformError> {
    let system = unsafe { AXUIElement::new_system_wide() };
    if unsafe { system.set_messaging_timeout(MESSAGING_TIMEOUT_SECONDS) } != AXError::Success {
        return Err(PlatformError::Unsupported);
    }
    let focused = || attribute(&system, "AXFocusedUIElement")?.downcast::<AXUIElement>().ok();
    let element = focused().ok_or(PlatformError::Unsupported)?;
    let string = |name| attribute(&element, name)?.downcast::<CFString>().ok().map(|s| s.to_string());
    selection_with(
        || {
            let role = string("AXRole");
            let subrole = string("AXSubrole");
            can_read_selection(role.as_deref(), subrole.as_deref()) && focused().as_deref() == Some(&*element)
        },
        || {
            // AXSelectedText alone cannot tell whether there are several selections.
            let mut count = 0;
            let name = CFString::from_static_str("AXSelectedTextRanges");
            if unsafe { element.attribute_value_count(&name, NonNull::from(&mut count)) } != AXError::Success {
                return None;
            }
            let range = attribute(&element, "AXSelectedTextRange")?.downcast::<AXValue>().ok()?;
            let mut r = CFRange::new(0, 0);
            if !unsafe { range.value(AXValueType::CFRange, NonNull::from(&mut r).cast::<c_void>()) } {
                return None;
            }
            let total = attribute(&element, "AXNumberOfCharacters")?.downcast::<CFNumber>().ok()?.as_isize()?;
            Some((count, r.location, r.length, total))
        },
        |length| {
            let value = attribute(&element, "AXSelectedText")?.downcast::<CFString>().ok()?;
            if value.length() != length as isize {
                return None;
            }
            let mut units = vec![0; length];
            // The buffer holds exactly this many UTF-16 units, checked against both AX and CF.
            unsafe { value.characters(CFRange::new(0, length as isize), units.as_mut_ptr()) };
            Some(units)
        },
    )
}

/// The focused element of whichever app is in front.
pub fn focused_field() -> FieldInfo {
    unsafe {
        let system = AXUIElement::new_system_wide();
        system.set_messaging_timeout(MESSAGING_TIMEOUT_SECONDS);
        let Some(focused) = attribute(&system, "AXFocusedUIElement").and_then(|v| v.downcast::<AXUIElement>().ok())
        else {
            return FieldInfo::default();
        };
        let subrole =
            attribute(&focused, "AXSubrole").and_then(|v| v.downcast::<CFString>().ok()).map(|s| s.to_string());
        let role = attribute(&focused, "AXRole").and_then(|v| v.downcast::<CFString>().ok()).map(|s| s.to_string());
        let is_password = password(role.as_deref(), subrole.as_deref());
        let position: Option<CGPoint> = point_or_size(&focused, "AXPosition", AXValueType::CGPoint);
        let size: Option<CGSize> = point_or_size(&focused, "AXSize", AXValueType::CGSize);
        // AX speaks in points from the top-left of the main screen, as the overlay does.
        let caret_rect = match (position, size) {
            (Some(p), Some(s)) => Some(Rect {
                x: p.x.round() as i32,
                y: p.y.round() as i32,
                width: s.width.round() as i32,
                height: s.height.round() as i32,
            }),
            _ => None,
        };
        let is_text_field = role.as_deref().map(|r| super::beside::TEXT_ROLES.contains(&r));
        let app_id = bundle_id(&focused);
        // There is no documented process-wide AX element id; see `focus_key_without_id` and
        // `FieldInfo::focus_bounds`. A field taken for another one stops insertion, which is safe.
        let focus_key = match (app_id.as_deref(), role.as_deref(), caret_rect) {
            (Some(app), Some(role), Some(rect)) => {
                Some(focus_key_without_id(app, subrole.as_deref().unwrap_or(""), role, rect))
            }
            _ => None,
        };
        let is_terminal = matches!(
            app_id.as_deref(),
            Some("com.apple.Terminal")
                | Some("com.googlecode.iterm2")
                | Some("dev.wezterm.wezterm")
                | Some("com.github.wez.wezterm")
                | Some("org.alacritty")
                | Some("net.kovidgoyal.kitty")
        );
        FieldInfo { is_password, caret_rect, app_id, is_text_field, focus_key, focus_bounds: caret_rect, is_terminal }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn selection_uses_only_ax_queries_and_counts_utf16_units() {
        let calls = std::cell::RefCell::new(Vec::new());
        let result = selection_with(
            || {
                calls.borrow_mut().push("focus");
                can_read_selection(Some("AXTextArea"), None)
            },
            || {
                calls.borrow_mut().push("range");
                Some((1, 4, 3, 9))
            },
            |n| {
                assert_eq!(n, 3);
                calls.borrow_mut().push("selected");
                Some("日🙂".encode_utf16().collect())
            },
        );
        assert_eq!(result, Ok(Some("日🙂".into())));
        assert_eq!(
            *calls.borrow(),
            ["focus", "range", "focus", "selected", "range", "focus", "selected", "range", "focus"]
        );
    }

    #[test]
    fn unknown_or_protected_elements_cannot_supply_a_selection() {
        assert_eq!(password(Some(SECURE_TEXT_FIELD), None), Some(true));
        assert_eq!(password(Some("AXTextField"), Some(SECURE_TEXT_FIELD)), Some(true));
        for (role, subrole) in [
            (None, None),
            (Some("AXUnknown"), None),
            (Some(SECURE_TEXT_FIELD), None),
            (Some("AXTextField"), None),
            (Some("AXTextField"), Some(SECURE_TEXT_FIELD)),
            (Some("AXTextField"), Some("AXUnknown")),
        ] {
            let result = selection_with(|| can_read_selection(role, subrole), || panic!(), |_| panic!());
            assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: false }));
        }
    }

    #[test]
    fn invalid_or_multiple_ranges_are_never_read_and_long_text_is_never_cut() {
        let check = |range| selection_with(|| true, || range, |_| panic!("read text"));
        assert_eq!(check(Some((1, 3, 0, 5))), Ok(None));
        for range in [
            None,
            Some((2, 1, 1, 5)),
            Some((0, 1, 1, 5)),
            Some((1, -1, 1, 5)),
            Some((1, 1, -1, 5)),
            Some((1, 3, 3, 5)),
            Some((1, isize::MAX, 1, isize::MAX)),
        ] {
            assert_eq!(check(range), Err(PlatformError::Unsupported));
        }
        let long = (2 * MAX_TEMPLATE_CHARS + 1) as isize;
        assert_eq!(check(Some((1, 0, long, long))), Err(PlatformError::SelectionTooLong));
        let read = |s: &str| {
            let n = s.encode_utf16().count() as isize;
            selection_with(|| true, || Some((1, 0, n, n)), |_| Some(s.encode_utf16().collect()))
        };
        let limit = "🙂".repeat(MAX_TEMPLATE_CHARS);
        assert_eq!(read(&limit), Ok(Some(limit)));
        assert_eq!(read(&"a".repeat(MAX_TEMPLATE_CHARS + 1)), Err(PlatformError::SelectionTooLong));
    }

    #[test]
    fn changed_focus_range_contents_or_partial_utf16_fail_closed() {
        let changed = Err(PlatformError::FocusChanged { partly_in: false });
        let check = |fail_at, start, second: &[u16]| {
            let checks = Cell::new(0);
            let read = Cell::new(false);
            selection_with(
                || checks.replace(checks.get() + 1) != fail_at,
                || Some((1, if read.get() { start } else { 1 }, 1, 5)),
                |_| Some(if read.replace(true) { second.to_vec() } else { vec![65] }),
            )
        };
        for fail_at in 1..4 {
            assert_eq!(check(fail_at, 1, &[65]), changed);
        }
        assert_eq!(check(4, 2, &[65]), changed);
        assert_eq!(check(4, 1, &[66]), changed);
        assert_eq!(check(4, 1, &[]), Err(PlatformError::Unsupported));
        assert_eq!(check(4, 1, &[0xd800]), Err(PlatformError::Unsupported));
    }
}
