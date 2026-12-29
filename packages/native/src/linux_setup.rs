//! The Linux decisions that are plain text in, plain text out (child plan C7-C1), so they are
//! tested on every OS: which kind of session this is, the autostart entry, the GNOME custom
//! shortcut (the only way to get a global shortcut on GNOME's Wayland), and X11 keysyms.
// On other systems this is built only for its tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::path::{Path, PathBuf};

use crate::platform::FieldInfo;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    X11,
    Wayland,
    /// Neither (a console, a remote shell): no tray, no typing.
    Unknown,
}

/// `XDG_SESSION_TYPE` first; without it, which display variable is set.
pub fn detect_session(xdg_session_type: Option<&str>, wayland_display: Option<&str>, display: Option<&str>) -> Session {
    let set = |v: Option<&str>| v.is_some_and(|s| !s.trim().is_empty());
    match xdg_session_type.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("wayland") => Session::Wayland,
        Some("x11") => Session::X11,
        _ if set(wayland_display) => Session::Wayland,
        _ if set(display) => Session::X11,
        _ => Session::Unknown,
    }
}

pub fn current_session() -> Session {
    let var = |k: &str| std::env::var(k).ok();
    detect_session(var("XDG_SESSION_TYPE").as_deref(), var("WAYLAND_DISPLAY").as_deref(), var("DISPLAY").as_deref())
}

pub fn is_gnome(xdg_current_desktop: Option<&str>) -> bool {
    xdg_current_desktop.is_some_and(|d| d.split(':').any(|part| part.eq_ignore_ascii_case("GNOME")))
}

// --- autostart ------------------------------------------------------------------------------

pub fn autostart_path(config_dir: &Path) -> PathBuf {
    config_dir.join("autostart").join("vtype.desktop")
}

/// One argument of an `Exec=` line (Desktop Entry Specification): quoted when it has to be, with
/// `"` `` ` `` `$` `\` escaped inside the quotes, and `%` doubled.
pub fn desktop_exec_arg(arg: &str) -> String {
    let arg = arg.replace('%', "%%");
    let reserved = |c: char| " \t\n\"'\\><~|&;$*?#()`".contains(c);
    if !arg.chars().any(reserved) {
        return arg;
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

pub fn autostart_entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=vtype\nComment=Voice input into any app\nExec={} daemon\nTerminal=false\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
        desktop_exec_arg(&exe.to_string_lossy())
    )
}

/// The .deb's entry, for every user of the machine (Cargo.toml's `package.metadata.deb`).
pub const SYSTEM_AUTOSTART: &str = "/etc/xdg/autostart/vtype.desktop";

/// A user's entry that turns the system's off for them (the specification's `Hidden`).
pub fn autostart_off_entry() -> String {
    "[Desktop Entry]\nType=Application\nName=vtype\nHidden=true\n".to_string()
}

fn entry_is_off(entry: &str) -> bool {
    entry.lines().map(str::trim).any(|l| l == "Hidden=true" || l == "X-GNOME-Autostart-enabled=false")
}

/// Whether vtype starts at login: the user's entry wins over the system's of the same name.
pub fn autostart_on(user_entry: Option<&str>, system_entry: bool) -> bool {
    match user_entry {
        Some(entry) => !entry_is_off(entry),
        None => system_entry,
    }
}

/// What to write as the user's entry to switch starting at login, or `None` to remove it.
pub fn autostart_user_entry(enabled: bool, exe: &Path, system_entry: bool) -> Option<String> {
    match (enabled, system_entry) {
        (true, _) => Some(autostart_entry(exe)),
        (false, true) => Some(autostart_off_entry()),
        (false, false) => None,
    }
}

/// The user's entry, rewritten to start `exe` when it starts another copy of vtype (moved, or
/// another build); `None` when it starts `exe` already or is off.
pub fn repointed_entry(user_entry: &str, exe: &Path) -> Option<String> {
    let wanted = autostart_entry(exe);
    let exec = |entry: &str| entry.lines().find(|l| l.starts_with("Exec=")).map(str::to_string);
    let differs = exec(user_entry).is_some_and(|line| Some(line) != exec(&wanted));
    (!entry_is_off(user_entry) && differs).then_some(wanted)
}

// --- GNOME custom shortcut ------------------------------------------------------------------

pub const MEDIA_KEYS_SCHEMA: &str = "org.gnome.settings-daemon.plugins.media-keys";
pub const CUSTOM_KEYBINDINGS_KEY: &str = "custom-keybindings";
pub const CUSTOM_KEYBINDING_SCHEMA: &str = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
pub const VTYPE_KEYBINDING_PATH: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/vtype/";
pub const SHORTCUT_NAME: &str = "vtype";
/// The same keys as the other systems' default (Ctrl+Alt+Space), in GTK's notation.
pub const GNOME_BINDING: &str = "<Control><Alt>space";

/// The paths in `gsettings get … custom-keybindings` output: `@as []` or `['/a/', '/b/']`.
pub fn parse_gsettings_paths(output: &str) -> Vec<String> {
    let s = output.trim();
    let s = s.strip_prefix("@as").unwrap_or(s).trim();
    let Some(inner) = s.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Vec::new();
    };
    inner
        .split(',')
        .map(|p| p.trim().trim_matches(|c| c == '\'' || c == '"').to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// A GVariant string literal (what `gsettings set` takes).
pub fn gvariant_string(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        if c == '\'' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('\'');
    out
}

pub fn gvariant_string_array(items: &[String]) -> String {
    if items.is_empty() {
        return "@as []".to_string();
    }
    format!("[{}]", items.iter().map(|s| gvariant_string(s)).collect::<Vec<_>>().join(", "))
}

/// The list with vtype's shortcut added, or `None` when it is already there.
pub fn with_vtype_shortcut(paths: &[String]) -> Option<Vec<String>> {
    if paths.iter().any(|p| p == VTYPE_KEYBINDING_PATH) {
        return None;
    }
    let mut out = paths.to_vec();
    out.push(VTYPE_KEYBINDING_PATH.to_string());
    Some(out)
}

/// The list without vtype's shortcut, or `None` when it was not there.
pub fn without_vtype_shortcut(paths: &[String]) -> Option<Vec<String>> {
    if !paths.iter().any(|p| p == VTYPE_KEYBINDING_PATH) {
        return None;
    }
    Some(paths.iter().filter(|p| *p != VTYPE_KEYBINDING_PATH).cloned().collect())
}

/// The command GNOME runs for the shortcut (it splits it like a shell would).
pub fn toggle_command(exe: &Path) -> String {
    let exe = exe.to_string_lossy();
    if exe.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) {
        format!("{exe} toggle")
    } else {
        format!("'{}' toggle", exe.replace('\'', r"'\''"))
    }
}

// --- X11 ------------------------------------------------------------------------------------

/// The keysym that types `c`: Latin-1 keysyms are the code point itself; everything else lives at
/// 0x0100_0000 + code point.
pub fn keysym_for(c: char) -> u32 {
    let cp = c as u32;
    if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) {
        cp
    } else {
        0x0100_0000 + cp
    }
}

/// Check the focus again even if one key could type the whole run.
pub const MAX_BATCH_CHARS: usize = 16;

/// The text's keysyms cut into groups that fit the spare keycodes: each group has at most `spare`
/// different keysyms, in order. One keyboard-mapping change per group instead of one per
/// character (apps pick a new mapping up lazily, so fewer changes mean fewer wrong characters).
pub fn keysym_batches(keysyms: &[u32], spare: usize) -> Vec<Vec<u32>> {
    let spare = spare.max(1);
    let mut out: Vec<Vec<u32>> = Vec::new();
    let mut current: Vec<u32> = Vec::new();
    let mut distinct: Vec<u32> = Vec::new();
    for &k in keysyms {
        if current.len() == MAX_BATCH_CHARS || (distinct.len() == spare && !distinct.contains(&k)) {
            out.push(std::mem::take(&mut current));
            distinct.clear();
        }
        if !distinct.contains(&k) {
            distinct.push(k);
        }
        current.push(k);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

pub const XK_RETURN: u32 = 0xff0d;
pub const XK_TAB: u32 = 0xff09;
pub const XK_SHIFT_L: u32 = 0xffe1;
pub const XK_CONTROL_L: u32 = 0xffe3;
pub const XK_V: u32 = 0x0076;
pub const XK_A: u32 = 0x0061;
pub const XK_BACKSPACE: u32 = 0xff08;

/// Whether an X11 `WM_CLASS` property (`instance\0class\0`) belongs to a terminal emulator that
/// expects Ctrl+Shift+V rather than Ctrl+V for pasting.
pub fn is_terminal_wm_class(wm_class: &str) -> bool {
    wm_class.split('\0').map(|s| s.trim().to_ascii_lowercase()).any(|token| {
        matches!(
            token.as_str(),
            "qterminal"
                | "gnome-terminal"
                | "gnome-terminal-server"
                | "org.gnome.terminal"
                | "kgx"
                | "org.gnome.console"
                | "ptyxis"
                | "org.gnome.ptyxis"
                | "xfce4-terminal"
                | "lxterminal"
                | "mate-terminal"
                | "konsole"
                | "kitty"
                | "alacritty"
                | "wezterm"
                | "org.wezfurlong.wezterm"
                | "foot"
                | "tilix"
                | "terminator"
                | "urxvt"
                | "rxvt"
                | "xterm"
                | "uxterm"
                | "sakura"
                | "st"
                | "st-256color"
                | "ghostty"
                | "com.mitchellh.ghostty"
        )
    })
}

/// On X11, many terminal emulators (such as QTerminal, Alacritty, Kitty, xterm) do not expose
/// `Role::Terminal` over AT-SPI and instead report a container role like `page tab`, which would
/// make AT-SPI say `Some(false)` and divert speech to the kept-words bubble. When the active X11
/// window's `WM_CLASS` is a known terminal, treat it as a text field, and as a terminal: a line
/// break there runs the command line.
pub fn resolve_x11_field(mut field: FieldInfo, active_is_terminal: bool) -> FieldInfo {
    if active_is_terminal {
        field.is_text_field = Some(true);
        field.is_terminal = true;
    }
    field
}

/// Whether an X11 `WM_CLASS` property (`instance\0class\0`) belongs to vtype's hidden Chrome
/// speech window (`--app=http://127.0.0.1:<port>/.../<token>/speech`). The settings window uses
/// `_settings` and normal Chrome windows have no `127.0.0.1__` prefix, so neither matches.
pub fn is_speech_chrome_wm_class(wm_class: &str) -> bool {
    let mut is_chrome = false;
    let mut is_speech_app = false;
    for token in wm_class.split('\0').map(|s| s.trim().to_ascii_lowercase()) {
        if token.contains("chrome") || token.contains("chromium") {
            is_chrome = true;
        }
        if token.starts_with("127.0.0.1__") && token.ends_with("_speech") {
            is_speech_app = true;
        }
    }
    is_chrome && is_speech_app
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_the_session_apart() {
        assert_eq!(detect_session(Some("wayland"), None, Some(":0")), Session::Wayland);
        assert_eq!(detect_session(Some("x11"), Some("wayland-0"), None), Session::X11);
        assert_eq!(detect_session(Some("tty"), Some("wayland-0"), None), Session::Wayland);
        assert_eq!(detect_session(None, None, Some(":1")), Session::X11);
        assert_eq!(detect_session(None, Some(" "), None), Session::Unknown);
        assert_eq!(detect_session(None, None, None), Session::Unknown);
    }

    #[test]
    fn finds_gnome_in_the_desktop_list() {
        assert!(is_gnome(Some("ubuntu:GNOME")));
        assert!(is_gnome(Some("GNOME")));
        assert!(!is_gnome(Some("KDE")));
        assert!(!is_gnome(None));
    }

    #[test]
    fn autostart_runs_the_daemon() {
        let entry = autostart_entry(Path::new("/opt/vtype/vtype"));
        assert!(entry.starts_with("[Desktop Entry]\n"));
        assert!(entry.contains("\nExec=/opt/vtype/vtype daemon\n"));
        assert!(autostart_path(Path::new("/var/lib/vtype-test/.config")).ends_with("autostart/vtype.desktop"));
        assert_eq!(desktop_exec_arg("/opt/my apps/vtype"), "\"/opt/my apps/vtype\"");
        assert_eq!(desktop_exec_arg("/opt/a$b/100%"), "\"/opt/a\\$b/100%%\"");
    }

    #[test]
    fn the_users_entry_decides_over_the_systems() {
        let on = autostart_entry(Path::new("/opt/vtype/vtype"));
        let off = autostart_off_entry();
        assert!(autostart_on(None, true), "the .deb's entry");
        assert!(!autostart_on(None, false));
        assert!(autostart_on(Some(&on), false));
        assert!(!autostart_on(Some(&off), true), "turned off for this user");
        assert!(!autostart_on(Some("[Desktop Entry]\nX-GNOME-Autostart-enabled=false\n"), true));
    }

    #[test]
    fn switching_writes_or_removes_the_users_entry() {
        let exe = Path::new("/opt/vtype/vtype");
        assert_eq!(autostart_user_entry(true, exe, false), Some(autostart_entry(exe)));
        assert_eq!(autostart_user_entry(true, exe, true), Some(autostart_entry(exe)));
        // Off: a system entry needs overriding; without one there is nothing to leave behind.
        assert_eq!(autostart_user_entry(false, exe, true), Some(autostart_off_entry()));
        assert_eq!(autostart_user_entry(false, exe, false), None);
        let off = autostart_user_entry(false, exe, true).unwrap();
        assert!(!autostart_on(Some(&off), true));
    }

    #[test]
    fn an_entry_for_another_copy_is_pointed_here() {
        let old = autostart_entry(Path::new("/opt/old/vtype"));
        let here = Path::new("/opt/vtype/vtype");
        assert_eq!(repointed_entry(&old, here), Some(autostart_entry(here)));
        assert_eq!(repointed_entry(&autostart_entry(here), here), None);
        // Off stays off.
        assert_eq!(repointed_entry(&autostart_off_entry(), here), None);
    }

    #[test]
    fn reads_and_writes_the_gsettings_list() {
        assert!(parse_gsettings_paths("@as []\n").is_empty());
        let paths = parse_gsettings_paths("['/org/x/custom0/', '/org/x/custom1/']\n");
        assert_eq!(paths, vec!["/org/x/custom0/".to_string(), "/org/x/custom1/".to_string()]);
        assert_eq!(gvariant_string_array(&[]), "@as []");
        assert_eq!(gvariant_string_array(&paths), "['/org/x/custom0/', '/org/x/custom1/']");
        assert_eq!(gvariant_string("it's"), r"'it\'s'");
    }

    #[test]
    fn adds_and_removes_only_our_shortcut() {
        let others = vec!["/org/x/custom0/".to_string()];
        let added = with_vtype_shortcut(&others).unwrap();
        assert_eq!(added, vec!["/org/x/custom0/".to_string(), VTYPE_KEYBINDING_PATH.to_string()]);
        assert_eq!(with_vtype_shortcut(&added), None);
        assert_eq!(without_vtype_shortcut(&added), Some(others.clone()));
        assert_eq!(without_vtype_shortcut(&others), None);
    }

    #[test]
    fn quotes_the_toggle_command_when_needed() {
        assert_eq!(toggle_command(Path::new("/usr/bin/vtype")), "/usr/bin/vtype toggle");
        assert_eq!(toggle_command(Path::new("/opt/my apps/vtype")), "'/opt/my apps/vtype' toggle");
    }

    #[test]
    fn keysyms_for_latin1_and_beyond() {
        assert_eq!(keysym_for('a'), 0x61);
        assert_eq!(keysym_for('é'), 0xe9);
        assert_eq!(keysym_for('あ'), 0x0100_3042);
        assert_eq!(keysym_for('🎤'), 0x0101_f3a4);
    }

    #[test]
    fn batches_fit_the_spare_keycodes() {
        // a b a c b d with 2 spare keycodes: [a b a] [c b] [d]
        assert_eq!(keysym_batches(&[1, 2, 1, 3, 2, 4], 2), vec![vec![1, 2, 1], vec![3, 2], vec![4]]);
        assert_eq!(keysym_batches(&[5, 5, 5], 1), vec![vec![5, 5, 5]]);
        assert!(keysym_batches(&[], 4).is_empty());
    }

    #[test]
    fn repeated_characters_also_bound_the_time_between_focus_checks() {
        let text = vec![keysym_for('あ'); MAX_BATCH_CHARS * 2 + 1];
        let batches = keysym_batches(&text, 1);
        assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [16, 16, 1]);
        assert_eq!(batches.concat(), text);
    }

    #[test]
    fn identifies_terminal_wm_classes() {
        assert!(is_terminal_wm_class("qterminal\0qterminal\0"));
        assert!(is_terminal_wm_class("gnome-terminal-server\0Gnome-terminal\0"));
        assert!(is_terminal_wm_class("Alacritty\0Alacritty\0"));
        assert!(is_terminal_wm_class("org.wezfurlong.wezterm\0org.wezfurlong.wezterm\0"));
        assert!(!is_terminal_wm_class("google-chrome\0Google-chrome\0"));
        assert!(!is_terminal_wm_class("code\0Code\0"));
        assert!(!is_terminal_wm_class(""));
    }

    #[test]
    fn active_x11_terminal_overrides_non_text_atspi_role() {
        let resolved = |is_text_field, active_is_terminal| {
            resolve_x11_field(FieldInfo { is_text_field, ..FieldInfo::default() }, active_is_terminal).is_text_field
        };
        assert_eq!(resolved(Some(false), true), Some(true));
        assert_eq!(resolved(None, true), Some(true));
        assert_eq!(resolved(Some(false), false), Some(false));
        assert_eq!(resolved(Some(true), false), Some(true));
        assert_eq!(resolved(None, false), None);
    }

    #[test]
    fn a_terminal_known_by_its_x11_window_only_is_a_terminal() {
        // Line breaks are kept out of terminals by this flag (`terminalNewlines`).
        assert!(resolve_x11_field(FieldInfo::default(), true).is_terminal);
        assert!(!resolve_x11_field(FieldInfo::default(), false).is_terminal);
        let told_by_atspi = FieldInfo { is_terminal: true, ..FieldInfo::default() };
        assert!(resolve_x11_field(told_by_atspi, false).is_terminal);
    }

    #[test]
    fn identifies_hidden_speech_chrome_wm_class() {
        assert!(is_speech_chrome_wm_class("127.0.0.1__b_5ac7dd62ce0fd9f14e2ae4be569619eb_speech\0Google-chrome\0"));
        assert!(is_speech_chrome_wm_class("127.0.0.1__t_0123456789abcdef_speech\0Chromium\0"));
        assert!(!is_speech_chrome_wm_class("127.0.0.1__b_78ad36b36424cdc69ffee4f2c5f50456_settings\0Google-chrome\0"));
        assert!(!is_speech_chrome_wm_class("google-chrome\0Google-chrome\0"));
        assert!(!is_speech_chrome_wm_class("qterminal\0qterminal\0"));
    }
}
