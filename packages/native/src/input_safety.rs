//! Text about to be turned into keystrokes. Control characters are not text: Escape can cancel
//! or control a terminal application, and bidi controls can hide what the text really does.
//! Line breaks and tabs stay, because users dictate them deliberately and they become real keys.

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

#[cfg(test)]
mod tests {
    use super::*;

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
