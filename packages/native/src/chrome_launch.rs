//! How the daemon starts its own Chrome for the speech page (standalone plan C4): a profile of
//! its own (never the user's), the page as an `--app` window, and the window either on screen
//! (first run: the consent needs the user) or off screen. The microphone is allowed by writing
//! Chrome's own setting into that profile once the user agreed (`grant_microphone`), so Chrome's
//! per-site prompt never shows.
//!
//! Off screen is what the C1 spike measured: Chrome at `--window-position=-32000,-32000` kept
//! recognising for 10 minutes. The page cannot hide itself later (Chrome pulls `window.moveTo`
//! back onto the screen), but it can close itself; the daemon then starts it again off screen.
//!
//! No `--remote-debugging-port`, no headless mode (parent plan S6).
//!
//! The settings page runs in a second profile of its own. Opened in the speech page's running
//! profile, a settings window took the speech page's off-screen position and size (400×300)
//! rather than its own, and each try opened one more (measured 2026-09-23: four windows at
//! -32000,-32000).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowPlacement {
    /// On screen, for the first-run consent. Closes itself once the user agreed.
    Visible,
    /// On screen, and it stays: the microphone was allowed only this time (Chrome's "allow this
    /// time"), which a closed window loses, so the page cannot be hidden by starting it again.
    Kept,
    /// Off screen, for recognising.
    Hidden,
}

/// The daemon's own Chrome profile: the microphone grant for the page lives here.
pub fn profile_dir() -> PathBuf {
    crate::paths::data_dir().join("chrome-profile")
}

/// The page's URL for this launch. `consent=1` tells the page the user already agreed;
/// `setup=1` tells it to close itself once consent and the microphone are done; `stay=1` tells
/// it never to close itself; `taskbar=0` tells the off-screen page it has no taskbar button, so
/// getting the focus is not a click on one (`hidden_has_taskbar_button` false).
pub fn page_url(base: &str, consented: bool, placement: WindowPlacement, hidden_has_taskbar_button: bool) -> String {
    let mut params = Vec::new();
    if consented {
        params.push("consent=1");
    }
    match placement {
        WindowPlacement::Visible => params.push("setup=1"),
        WindowPlacement::Kept => params.push("stay=1"),
        WindowPlacement::Hidden if !hidden_has_taskbar_button => params.push("taskbar=0"),
        WindowPlacement::Hidden => {}
    }
    if params.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", params.join("&"))
    }
}

/// The page's origin (`http://127.0.0.1:<port>`) from its URL.
pub fn origin_of(page_url: &str) -> Option<&str> {
    let rest = page_url.strip_prefix("http://")?;
    let end = rest.find('/').unwrap_or(rest.len());
    Some(&page_url[.."http://".len() + end])
}

/// The profile's Preferences with the microphone allowed for `origin` (Chrome's own content
/// setting, as "allow while visiting the site" leaves it). The user agreed on vtype's own consent
/// page; Chrome's per-site prompt means nothing to someone using a desktop app, and its "allow
/// this time" would be lost every time the window is started again off screen.
/// `now_us` is Chrome's clock: microseconds since 1601-01-01.
pub fn grant_microphone(mut prefs: Value, origin: &str, now_us: u64) -> Value {
    if !prefs.is_object() {
        prefs = json!({});
    }
    let mut node = &mut prefs;
    for key in ["profile", "content_settings", "exceptions", "media_stream_mic"] {
        if !node.get(key).is_some_and(Value::is_object) {
            node[key] = json!({});
        }
        node = &mut node[key];
    }
    node[format!("{origin},*")] = json!({ "setting": 1, "last_modified": now_us.to_string() });
    prefs
}

/// Writes the grant into `<profile>/Default/Preferences`. Only while Chrome is not using the
/// profile does it stick; Chrome rewrites the file when it exits.
pub fn grant_microphone_in_profile(profile_dir: &Path, origin: &str) -> std::io::Result<()> {
    let dir = profile_dir.join("Default");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("Preferences");
    let prefs = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or_else(|| json!({}));
    const WINDOWS_TO_UNIX_US: u64 = 11_644_473_600_000_000;
    let now_us =
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0) + WINDOWS_TO_UNIX_US;
    let text = serde_json::to_string(&grant_microphone(prefs, origin, now_us)).map_err(std::io::Error::other)?;
    std::fs::write(path, text)
}

/// Where the hidden speech page is put. Windows also looks for it by this position to keep its
/// window off the taskbar.
pub const OFF_SCREEN_POSITION: &str = "--window-position=-32000,-32000";

/// Chrome's arguments, one string each (a path or a URL with spaces stays one argument).
pub fn speech_args(profile_dir: &Path, url: &str, placement: WindowPlacement) -> Vec<String> {
    let mut args = vec![
        format!("--user-data-dir={}", profile_dir.display()),
        format!("--app={url}"),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
    ];
    match placement {
        WindowPlacement::Hidden => {
            args.push(OFF_SCREEN_POSITION.to_string());
            args.push("--window-size=400,300".to_string());
        }
        WindowPlacement::Visible | WindowPlacement::Kept => {
            args.push("--window-position=240,160".to_string());
            args.push("--window-size=560,440".to_string());
        }
    }
    args
}

/// The settings page (standalone plan C5) sits next to the speech page, under the same token.
pub fn settings_url(speech_page: &str) -> String {
    match speech_page.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/settings"),
        None => speech_page.to_string(),
    }
}

/// The settings page's own profile, next to the speech page's `speech_profile`. It needs no
/// microphone; it only keeps the settings windows out of the off-screen Chrome.
pub fn settings_profile_dir(speech_profile: &Path) -> PathBuf {
    speech_profile.with_file_name("chrome-settings-profile")
}

/// The settings page in its own profile (`settings_profile_dir`), as an ordinary on-screen app
/// window sized for a form.
pub fn settings_args(speech_profile: &Path, url: &str) -> Vec<String> {
    vec![
        format!("--user-data-dir={}", settings_profile_dir(speech_profile).display()),
        format!("--app={url}"),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--window-size=640,780".to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "http://127.0.0.1:47213/t/0123456789abcdef0123456789abcdef/speech";

    #[test]
    fn the_settings_page_sits_next_to_the_speech_page() {
        assert_eq!(settings_url(BASE), "http://127.0.0.1:47213/t/0123456789abcdef0123456789abcdef/settings");
        let args = settings_args(Path::new("/data/vtype/chrome-profile"), &settings_url(BASE));
        assert_eq!(args[1], format!("--app={}", settings_url(BASE)));
        assert!(!args.iter().any(|a| a.contains("-32000")));
    }

    #[test]
    fn the_settings_page_has_a_profile_of_its_own_next_to_the_speech_pages() {
        let speech = Path::new("/data/vtype/chrome-profile");
        assert_eq!(settings_profile_dir(speech), Path::new("/data/vtype/chrome-settings-profile"));
        let args = settings_args(speech, &settings_url(BASE));
        assert_eq!(args[0], format!("--user-data-dir={}", settings_profile_dir(speech).display()));
        assert_ne!(args[0], speech_args(speech, BASE, WindowPlacement::Hidden)[0]);
    }

    #[test]
    fn a_profile_of_its_own_and_the_page_as_an_app() {
        let args = speech_args(Path::new("/data/vtype/chrome-profile"), BASE, WindowPlacement::Hidden);
        assert_eq!(
            args,
            vec![
                "--user-data-dir=/data/vtype/chrome-profile".to_string(),
                format!("--app={BASE}"),
                "--no-first-run".into(),
                "--no-default-browser-check".into(),
                "--window-position=-32000,-32000".into(),
                "--window-size=400,300".into(),
            ]
        );
    }

    #[test]
    fn visible_is_on_screen() {
        let args = speech_args(Path::new("p"), BASE, WindowPlacement::Visible);
        assert!(args.contains(&"--window-position=240,160".to_string()));
        assert!(!args.iter().any(|a| a.contains("-32000")));
    }

    #[test]
    fn spaces_stay_inside_one_argument() {
        let args = speech_args(Path::new("home of Taro Y/vtype/chrome profile"), BASE, WindowPlacement::Hidden);
        assert_eq!(args[0], "--user-data-dir=home of Taro Y/vtype/chrome profile");
        assert_eq!(args.len(), 6);
    }

    #[test]
    fn never_opens_a_debugging_port_or_runs_headless() {
        for placement in [WindowPlacement::Hidden, WindowPlacement::Visible, WindowPlacement::Kept] {
            let args = speech_args(Path::new("p"), BASE, placement);
            assert!(!args.iter().any(|a| a.contains("remote-debugging") || a.contains("headless")), "{args:?}");
        }
    }

    #[test]
    fn the_origin_is_the_page_url_up_to_the_path() {
        assert_eq!(origin_of(BASE), Some("http://127.0.0.1:47213"));
        assert_eq!(origin_of("https://example.com/x"), None);
    }

    #[test]
    fn the_microphone_grant_goes_into_chromes_own_setting_and_keeps_the_rest() {
        let before = json!({
            "profile": { "name": "Person 1", "content_settings": { "exceptions": {
                "media_stream_mic": { "https://other.example:443,*": { "setting": 2 } },
                "geolocation": {}
            } } },
            "browser": { "has_seen_welcome_page": true }
        });
        let after = grant_microphone(before, "http://127.0.0.1:47213", 13_434_555_907_811_152);
        let mic = &after["profile"]["content_settings"]["exceptions"]["media_stream_mic"];
        assert_eq!(mic["http://127.0.0.1:47213,*"], json!({ "setting": 1, "last_modified": "13434555907811152" }));
        assert_eq!(mic["https://other.example:443,*"]["setting"], 2);
        assert_eq!(after["profile"]["name"], "Person 1");
        assert_eq!(after["browser"]["has_seen_welcome_page"], true);
        // A profile Chrome has not written yet.
        let fresh = grant_microphone(Value::Null, "http://127.0.0.1:47213", 1);
        assert_eq!(
            fresh["profile"]["content_settings"]["exceptions"]["media_stream_mic"]["http://127.0.0.1:47213,*"]
                ["setting"],
            1
        );
    }

    #[test]
    fn the_url_says_consent_and_setup() {
        assert_eq!(page_url(BASE, false, WindowPlacement::Visible, true), format!("{BASE}?setup=1"));
        assert_eq!(page_url(BASE, true, WindowPlacement::Visible, true), format!("{BASE}?consent=1&setup=1"));
        assert_eq!(page_url(BASE, true, WindowPlacement::Hidden, true), format!("{BASE}?consent=1"));
        assert_eq!(page_url(BASE, false, WindowPlacement::Hidden, true), BASE);
        assert_eq!(page_url(BASE, true, WindowPlacement::Kept, true), format!("{BASE}?consent=1&stay=1"));
    }

    #[test]
    fn the_url_says_when_the_hidden_page_has_no_taskbar_button() {
        assert_eq!(page_url(BASE, true, WindowPlacement::Hidden, false), format!("{BASE}?consent=1&taskbar=0"));
        assert_eq!(page_url(BASE, false, WindowPlacement::Hidden, false), format!("{BASE}?taskbar=0"));
        // Only the off-screen page is without one; the windows on screen are unchanged.
        assert_eq!(page_url(BASE, true, WindowPlacement::Visible, false), format!("{BASE}?consent=1&setup=1"));
        assert_eq!(page_url(BASE, true, WindowPlacement::Kept, false), format!("{BASE}?consent=1&stay=1"));
    }
}
