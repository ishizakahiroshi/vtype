//! Text about to be turned into keystrokes. Control characters are not text: Escape can cancel
//! or control a terminal application, and bidi controls can hide what the text really does.
//! Line breaks and tabs stay, because users dictate them deliberately and they become real keys.

use crate::platform::Rect;

/// `text` without C0/C1/DEL control characters (except line breaks and tabs) or bidi controls.
pub fn sanitize_injected_text(text: &str) -> String {
    text.chars().filter(|c| keep_in_injected_text(*c)).collect()
}

fn keep_in_injected_text(c: char) -> bool {
    if matches!(c, '\n' | '\r' | '\t') {
        return true;
    }
    if c.is_control() {
        return false;
    }
    !matches!(
        c,
        '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
    )
}

/// The identity of a focused element where the system has no id for it (macOS): its app, what it
/// is, and its left and right edges. Not its top and bottom: the text being typed makes many
/// fields taller, and typing must not stop halfway because of that. Fields one above the other
/// therefore share a key; `keeps_top_or_bottom` tells them apart.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn focus_key_without_id(app: &str, subrole: &str, role: &str, bounds: Rect) -> String {
    format!("{app}\0{subrole}\0{role}\0{}\0{}", bounds.x, bounds.width)
}

/// Whether `now` can be the field that was at `start`: one that grows with its text does so
/// downwards or upwards, so its top or its bottom stays, while the next field of a form has
/// neither. One point of play, because a place and a size rounded apart can move an edge by one.
pub fn keeps_top_or_bottom(start: Rect, now: Rect) -> bool {
    let near = |a: i32, b: i32| a.abs_diff(b) <= 1;
    near(start.y, now.y) || near(start.y.saturating_add(start.height), now.y.saturating_add(now.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_of_a_field_that_grows_with_its_text_stays() {
        let key = |role, subrole, x, y, width, height| {
            focus_key_without_id("com.example.chat", subrole, role, Rect { x, y, width, height })
        };
        let field = key("AXTextArea", "", 100, 800, 600, 24);
        // A second line: the box at the bottom of a chat grows upwards, elsewhere downwards.
        assert_eq!(field, key("AXTextArea", "", 100, 776, 600, 48));
        assert_eq!(field, key("AXTextArea", "", 100, 800, 600, 48));
        // Another place, another kind of field, another app.
        assert_ne!(field, key("AXTextArea", "", 720, 800, 200, 24));
        assert_ne!(field, key("AXTextField", "AXSecureTextField", 100, 800, 600, 24));
        assert_ne!(
            field,
            focus_key_without_id(
                "com.example.other",
                "",
                "AXTextArea",
                Rect { x: 100, y: 800, width: 600, height: 24 }
            )
        );
    }

    #[test]
    fn keeps_text_line_breaks_and_tabs() {
        assert_eq!(sanitize_injected_text("hello\n世界\t🎤\r\n"), "hello\n世界\t🎤\r\n");
    }

    #[test]
    fn strips_c0_c1_del_and_bidi_controls() {
        let input = "a\u{0000}\u{001b}\u{007f}\u{0085}\u{009f}\u{202e}abc\u{202c}\u{2066}x\u{200f}";
        assert_eq!(sanitize_injected_text(input), "aabcx");
    }
}
