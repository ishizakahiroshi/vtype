//! Typing on Wayland, where an app may not send keys to another (child plan C7-C2). Three routes,
//! tried in order until one works:
//!
//! 1. the RemoteDesktop portal: the text goes on the clipboard and the portal presses Ctrl+V
//!    (the first time, the desktop asks the user to allow it);
//! 2. `ydotool type`, when it is installed and its daemon runs (ASCII only: it types through the
//!    keyboard layout, so other characters come out wrong; and no line breaks where a terminal
//!    cannot be ruled out, unless the user allows them: it presses Enter for them, which runs the
//!    command line there);
//! 3. the clipboard alone, and a notification to paste with Ctrl+V.
//!
//! The order and the trail of what failed are decided here, apart from the real routes, so they
//! are tested on every OS.
// On other systems this is built only for its tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::config::TerminalNewlines;
use crate::linux_setup::MAX_BATCH_CHARS;
use crate::platform::{InjectOutcome, PlatformError};

/// Has `ydotool` type `text`, which it reads from its standard input. As an argument the text
/// would be in the process list for every user of the machine to read, ydotool would turn a
/// backslash in it into a control (`C:\new` into a line break), and a leading `-` into an option.
pub fn ydotool_type(ydotool: &Path, text: &str, should_continue: &dyn Fn() -> bool) -> Result<(), PlatformError> {
    let mut child = Command::new(ydotool)
        .args(["type", "--file", "-"])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(PlatformError::failed)?;
    // Starting the process can take time. Nothing goes to it until this last check.
    if !should_continue() {
        drop(child.stdin.take());
        let _ = child.wait();
        return Err(PlatformError::FocusChanged { partly_in: false });
    }
    let written = child.stdin.take().is_some_and(|mut input| input.write_all(text.as_bytes()).is_ok());
    let exited = child.wait().is_ok_and(|status| status.success());
    if written && exited {
        Ok(())
    } else {
        // A failed write or exit does not say how much the daemon already typed.
        Err(PlatformError::FocusChanged { partly_in: true })
    }
}

pub trait WaylandRoutes {
    /// Only a failure before input can try the next route. FocusChanged stops the whole insertion.
    fn portal_paste(&mut self, text: &str, should_continue: &dyn Fn() -> bool) -> Result<(), PlatformError>;
    fn ydotool_type(&mut self, text: &str, should_continue: &dyn Fn() -> bool) -> Result<(), PlatformError>;
    fn copy(&mut self, text: &str) -> Result<(), String>;
    /// Whether what has the focus now may be a terminal (`may_be_terminal`).
    fn may_be_terminal(&self) -> bool;
}

/// Whether what has the focus may be a terminal, as far as AT-SPI tells. Only an ordinary text
/// field rules it out, and only while its window is in front: many terminals (kitty, Alacritty,
/// foot) are not on AT-SPI at all, others report a container such as `page tab`, and some apps do
/// not say that their field lost the focus when another app's window comes to the front.
pub fn may_be_terminal(is_text_field: Option<bool>, is_terminal: bool, window_in_front: bool) -> bool {
    is_terminal || is_text_field != Some(true) || !window_in_front
}

pub struct WaylandResult {
    pub outcome: Result<InjectOutcome, PlatformError>,
    /// What each route did, for the diagnostic report (never the text itself).
    pub trail: String,
}

#[cfg(test)]
pub fn inject_wayland(text: &str, routes: &mut dyn WaylandRoutes) -> WaylandResult {
    inject_wayland_guarded(text, TerminalNewlines::Block, routes, &|| true)
}

/// `newlines` is the user's setting for line breaks into terminals. The caller has refused them
/// where it knows that a terminal is in front; here they are kept off the keys where it may be one.
pub fn inject_wayland_guarded(
    text: &str,
    newlines: TerminalNewlines,
    routes: &mut dyn WaylandRoutes,
    should_continue: &dyn Fn() -> bool,
) -> WaylandResult {
    let mut trail: Vec<String> = Vec::new();
    if !should_continue() {
        return WaylandResult {
            outcome: Err(PlatformError::FocusChanged { partly_in: false }),
            trail: "focus changed before typing".into(),
        };
    }
    match routes.portal_paste(text, should_continue) {
        Ok(()) => {
            trail.push("portal: ok".into());
            return WaylandResult { outcome: Ok(InjectOutcome::Pasted), trail: trail.join("; ") };
        }
        Err(
            e @ (PlatformError::FocusChanged { .. }
            | PlatformError::ClipboardRestoreFailed { .. }
            | PlatformError::ClipboardUnavailable),
        ) => {
            return WaylandResult { outcome: Err(e), trail: "portal: stopped".into() };
        }
        Err(e) => trail.push(format!("portal: {e}")),
    }
    if !text.is_ascii() {
        trail.push("ydotool: skipped (not ASCII)".into());
    } else if newlines == TerminalNewlines::Block && text.contains(['\n', '\r']) && routes.may_be_terminal() {
        trail.push("ydotool: skipped (line breaks, and it may be a terminal)".into());
    } else {
        match type_batches(text, newlines, routes, should_continue) {
            Ok(()) => {
                trail.push("ydotool: ok".into());
                return WaylandResult { outcome: Ok(InjectOutcome::Typed), trail: trail.join("; ") };
            }
            Err(e @ PlatformError::FocusChanged { partly_in }) => {
                trail.push(if partly_in { "stopped during ydotool" } else { "focus changed before ydotool" }.into());
                return WaylandResult { outcome: Err(e), trail: trail.join("; ") };
            }
            Err(e) => trail.push(format!("ydotool: {e}")),
        }
    }
    if !should_continue() {
        trail.push("focus changed before clipboard".into());
        return WaylandResult {
            outcome: Err(PlatformError::FocusChanged { partly_in: false }),
            trail: trail.join("; "),
        };
    }
    let outcome = match routes.copy(text) {
        Ok(()) => {
            trail.push("clipboard: ok".into());
            Ok(InjectOutcome::CopiedOnly)
        }
        Err(e) => {
            trail.push(format!("clipboard: {e}"));
            // The daemon would otherwise try a second, unconditional copy.
            Err(PlatformError::ClipboardUnavailable)
        }
    };
    WaylandResult { outcome, trail: trail.join("; ") }
}

/// ASCII only, so each byte is one character. A Tab or Enter can itself move the focus.
fn type_batches(
    text: &str,
    newlines: TerminalNewlines,
    routes: &mut dyn WaylandRoutes,
    should_continue: &dyn Fn() -> bool,
) -> Result<(), PlatformError> {
    let mut typed = false;
    for mut run in text.split_inclusive(['\n', '\r', '\t']) {
        while !run.is_empty() {
            let (batch, rest) = run.split_at(run.len().min(MAX_BATCH_CHARS));
            if !should_continue()
                || (newlines == TerminalNewlines::Block && batch.contains(['\n', '\r']) && routes.may_be_terminal())
            {
                return Err(PlatformError::FocusChanged { partly_in: typed });
            }
            if let Err(e) = routes.ydotool_type(batch, should_continue) {
                return Err(if typed { PlatformError::FocusChanged { partly_in: true } } else { e });
            }
            typed = true;
            run = rest;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        portal: Option<String>,
        ydotool: Option<String>,
        copy: Option<String>,
        /// AT-SPI says that an ordinary text field has the focus.
        text_field: bool,
        calls: Vec<&'static str>,
        batches: Vec<String>,
        fail_batch: Option<usize>,
        lost_reply: bool,
        clipboard_error: Option<PlatformError>,
    }

    fn result(err: &Option<String>) -> Result<(), String> {
        match err {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }

    impl Fake {
        fn sent(&self) -> Result<(), PlatformError> {
            if self.lost_reply {
                Err(PlatformError::FocusChanged { partly_in: true })
            } else {
                Ok(())
            }
        }
    }

    impl WaylandRoutes for Fake {
        fn portal_paste(&mut self, _text: &str, check: &dyn Fn() -> bool) -> Result<(), PlatformError> {
            self.calls.push("portal");
            if let Some(e) = self.clipboard_error.take() {
                return Err(e);
            }
            result(&self.portal).map_err(PlatformError::Failed)?;
            if !check() {
                return Err(PlatformError::FocusChanged { partly_in: false });
            }
            self.sent()
        }
        fn ydotool_type(&mut self, text: &str, _: &dyn Fn() -> bool) -> Result<(), PlatformError> {
            self.calls.push("ydotool");
            self.batches.push(text.to_string());
            if self.fail_batch == Some(self.batches.len()) {
                return Err(PlatformError::Failed("not running".into()));
            }
            result(&self.ydotool).map_err(PlatformError::Failed)?;
            self.sent()
        }
        fn copy(&mut self, _text: &str) -> Result<(), String> {
            self.calls.push("copy");
            result(&self.copy)
        }
        fn may_be_terminal(&self) -> bool {
            !self.text_field
        }
    }

    #[cfg(unix)]
    #[test]
    fn ydotool_gets_the_text_on_its_standard_input_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("vtype-test-ydotool-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tool, seen) = (dir.join("ydotool"), dir.join("seen"));
        std::fs::write(&tool, format!("#!/bin/sh\n{{ echo \"$*\"; cat; }} > '{}'\n", seen.display())).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        ydotool_type(&tool, r"-C:\new words", &|| true).unwrap();
        assert_eq!(std::fs::read_to_string(&seen).unwrap(), "type --file -\n-C:\\new words");
        assert_eq!(ydotool_type(&tool, "x", &|| false), Err(PlatformError::FocusChanged { partly_in: false }));
        assert_eq!(std::fs::read_to_string(&seen).unwrap(), "type --file -\n");
        std::fs::write(&tool, "#!/bin/sh\ncat >/dev/null\nexit 1\n").unwrap();
        assert_eq!(ydotool_type(&tool, "x", &|| true), Err(PlatformError::FocusChanged { partly_in: true }));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_portal_comes_first() {
        let mut f = Fake::default();
        let r = inject_wayland("hello", &mut f);
        assert_eq!(r.outcome, Ok(InjectOutcome::Pasted));
        assert_eq!(f.calls, vec!["portal"]);
    }

    #[test]
    fn ydotool_when_the_portal_is_refused() {
        let mut f = Fake { portal: Some("refused".into()), ..Fake::default() };
        let r = inject_wayland("hello", &mut f);
        assert_eq!(r.outcome, Ok(InjectOutcome::Typed));
        assert_eq!(f.calls, vec!["portal", "ydotool"]);
        assert_eq!(r.trail, "portal: refused; ydotool: ok");
    }

    #[test]
    fn japanese_skips_ydotool_and_ends_on_the_clipboard() {
        let mut f = Fake { portal: Some("no portal".into()), ..Fake::default() };
        let r = inject_wayland("こんにちは", &mut f);
        assert_eq!(r.outcome, Ok(InjectOutcome::CopiedOnly));
        assert_eq!(f.calls, vec!["portal", "copy"]);
        assert_eq!(r.trail, "portal: no portal; ydotool: skipped (not ASCII); clipboard: ok");
        assert!(!r.trail.contains("こんにちは"));
    }

    #[test]
    fn line_breaks_are_left_on_the_clipboard_where_it_may_be_a_terminal() {
        for text in ["cd src\nls", "ls\r", "ls\r\n"] {
            let mut f = Fake { portal: Some("refused".into()), ..Fake::default() };
            let r = inject_wayland(text, &mut f);
            assert_eq!(r.outcome, Ok(InjectOutcome::CopiedOnly), "{text:?}");
            assert_eq!(f.calls, vec!["portal", "copy"], "{text:?}");
            assert_eq!(
                r.trail,
                "portal: refused; ydotool: skipped (line breaks, and it may be a terminal); clipboard: ok"
            );
        }
        // The portal pastes, which presses no Enter: that stays the first way in.
        let mut f = Fake::default();
        assert_eq!(inject_wayland("cd src\nls", &mut f).outcome, Ok(InjectOutcome::Pasted));
    }

    #[test]
    fn line_breaks_are_typed_into_a_text_field_and_where_the_user_allows_them() {
        let typed = |newlines, text_field| {
            let mut f = Fake { portal: Some("refused".into()), text_field, ..Fake::default() };
            inject_wayland_guarded("line1\nline2", newlines, &mut f, &|| true).outcome == Ok(InjectOutcome::Typed)
        };
        assert!(typed(TerminalNewlines::Block, true));
        assert!(typed(TerminalNewlines::Allow, true));
        assert!(typed(TerminalNewlines::Allow, false));
        assert!(!typed(TerminalNewlines::Block, false));
    }

    #[test]
    fn only_a_text_field_in_front_rules_a_terminal_out() {
        assert!(!may_be_terminal(Some(true), false, true));
        // A terminal that says so.
        assert!(may_be_terminal(Some(true), true, true));
        // Not on AT-SPI, or a container (`page tab`).
        assert!(may_be_terminal(None, false, true));
        assert!(may_be_terminal(Some(false), false, true));
        // The field is the last thing AT-SPI told of, and its window is behind another one.
        assert!(may_be_terminal(Some(true), false, false));
    }

    #[test]
    fn stops_before_typing_when_the_focus_check_fails() {
        let mut f = Fake { portal: Some("refused".into()), ..Fake::default() };
        let checks = std::cell::Cell::new(0);
        let r = inject_wayland_guarded("hello", TerminalNewlines::Block, &mut f, &|| {
            let n = checks.get() + 1;
            checks.set(n);
            n == 1
        });
        assert_eq!(r.outcome, Err(PlatformError::FocusChanged { partly_in: false }));
        assert_eq!(f.calls, vec!["portal"]);
        assert!(r.trail.contains("focus changed before ydotool"));
    }

    #[test]
    fn no_fallback_when_the_target_changes_during_approval() {
        let mut f = Fake::default();
        let first = std::cell::Cell::new(true);
        let r = inject_wayland_guarded("hello", TerminalNewlines::Block, &mut f, &|| first.replace(false));
        assert_eq!(r.outcome, Err(PlatformError::FocusChanged { partly_in: false }));
        assert_eq!(f.calls, ["portal"]);
    }

    #[test]
    fn a_lost_reply_after_the_first_send_stops_every_route() {
        let stop = Err(PlatformError::FocusChanged { partly_in: true });
        let mut f = Fake { lost_reply: true, ..Fake::default() };
        assert_eq!(inject_wayland("hello", &mut f).outcome, stop);
        assert_eq!(f.calls, ["portal"]);
        let mut f = Fake { portal: Some("no portal".into()), lost_reply: true, ..Fake::default() };
        assert_eq!(inject_wayland(&"x".repeat(17), &mut f).outcome, stop);
        assert_eq!(f.calls, ["portal", "ydotool"]);
    }

    #[test]
    fn ydotool_stops_between_batches_and_never_recopies_the_whole_text() {
        let text = "x".repeat(33);
        let no_portal = || Fake { portal: Some("refused".into()), ..Fake::default() };
        let mut f = no_portal();
        assert_eq!(inject_wayland(&text, &mut f).outcome, Ok(InjectOutcome::Typed));
        assert_eq!(f.batches.iter().map(String::len).collect::<Vec<_>>(), [16, 16, 1]);
        assert_eq!(f.batches.concat(), text);

        let mut f = no_portal();
        let checks = std::cell::Cell::new(0);
        let r = inject_wayland_guarded(&text, TerminalNewlines::Block, &mut f, &|| {
            checks.set(checks.get() + 1);
            checks.get() <= 2
        });
        assert_eq!(r.outcome, Err(PlatformError::FocusChanged { partly_in: true }));
        assert_eq!(f.calls, ["portal", "ydotool"]);
        assert_eq!(f.batches, ["x".repeat(16)]);

        let mut f = Fake { fail_batch: Some(2), ..no_portal() };
        let r = inject_wayland("a\tb\tc", &mut f);
        assert_eq!(r.outcome, Err(PlatformError::FocusChanged { partly_in: true }));
        assert_eq!(f.batches, ["a\t", "b\t"]);
        assert_eq!(f.calls, ["portal", "ydotool", "ydotool"]);
    }

    #[test]
    fn a_changed_or_unrestored_clipboard_never_triggers_another_route() {
        for error in [
            PlatformError::ClipboardUnavailable,
            PlatformError::ClipboardRestoreFailed { paste_sent: true },
            PlatformError::ClipboardRestoreFailed { paste_sent: false },
        ] {
            let mut f = Fake { clipboard_error: Some(error.clone()), ..Fake::default() };
            let result = inject_wayland_guarded("again", TerminalNewlines::Block, &mut f, &|| true);
            assert_eq!(result.outcome, Err(error));
            assert_eq!(f.calls, ["portal"]);
        }
    }

    #[test]
    fn fails_only_when_even_the_clipboard_does() {
        let mut f = Fake {
            portal: Some("a".into()),
            ydotool: Some("not installed".into()),
            copy: Some("no clipboard".into()),
            ..Fake::default()
        };
        let r = inject_wayland("hi", &mut f);
        assert_eq!(r.outcome, Err(PlatformError::ClipboardUnavailable));
        assert_eq!(f.calls, vec!["portal", "ydotool", "copy"]);
    }
}
