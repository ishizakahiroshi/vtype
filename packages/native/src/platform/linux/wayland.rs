//! The real routes behind `crate::wayland_inject` (child plan C7-C2): the RemoteDesktop portal,
//! `ydotool`, and the clipboard.
//!
//! The portal asks the user once; with "remember", it hands back a restore token that is kept
//! next to the config file so later sessions start without asking.

use std::path::PathBuf;
use std::sync::Arc;

use ashpd::desktop::remote_desktop::{DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions};
use ashpd::desktop::{PersistMode, Session};

use super::{atspi_focus, key_chord, system, ui, with_clipboard};
use crate::linux_setup::{XK_CONTROL_L, XK_SHIFT_L, XK_V};
use crate::platform::PlatformError;
use crate::wayland_inject::WaylandRoutes;

fn token_file() -> PathBuf {
    crate::paths::config_dir().join("portal-restore-token")
}

fn read_token() -> Option<String> {
    std::fs::read_to_string(token_file()).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn save_token(token: &str) {
    let path = token_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&path, token) {
        tracing::warn!(error = %e, "could not keep the portal's restore token");
    }
}

/// The user can spend any length of time here. Leave the clipboard alone until approval.
async fn approve(portal: &RemoteDesktop, session: &Session<RemoteDesktop>) -> ashpd::Result<bool> {
    let token = read_token();
    portal
        .select_devices(
            session,
            SelectDevicesOptions::default()
                .set_devices(ashpd::enumflags2::BitFlags::from(DeviceType::Keyboard))
                .set_persist_mode(PersistMode::ExplicitlyRevoked)
                .set_restore_token(token.as_deref()),
        )
        .await?
        .response()?;
    let selected = portal.start(session, None, Default::default()).await?.response()?;
    if let Some(new_token) = selected.restore_token() {
        if token.as_deref() != Some(new_token) {
            save_token(new_token);
        }
    }
    Ok(selected.devices().contains(DeviceType::Keyboard))
}

fn after_approval(
    check: &dyn Fn() -> bool,
    paste: impl FnOnce() -> Result<(), PlatformError>,
    close: impl FnOnce() -> bool,
) -> Result<(), PlatformError> {
    let result = if check() { paste() } else { Err(PlatformError::FocusChanged { partly_in: false }) };
    let closed = close();
    result?;
    if closed {
        Ok(())
    } else {
        Err(PlatformError::FocusChanged { partly_in: true })
    }
}

/// Where ydotoold listens, when it runs.
fn ydotool_socket() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(s) = std::env::var_os("YDOTOOL_SOCKET") {
        candidates.push(s.into());
    }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        candidates.push(PathBuf::from(dir).join(".ydotool_socket"));
    }
    candidates.push(PathBuf::from("/tmp/.ydotool_socket"));
    candidates.into_iter().find(|p| p.exists())
}

pub struct Routes<'a> {
    pub focus: &'a atspi_focus::Tracker,
    pub shared: &'a Arc<ui::Shared>,
    pub clipboard_at_start: Option<u64>,
}

impl WaylandRoutes for Routes<'_> {
    fn portal_paste(&mut self, text: &str, check: &dyn Fn() -> bool) -> Result<(), PlatformError> {
        let initial = self.clipboard_at_start.ok_or_else(|| PlatformError::failed("clipboard unavailable"))?;
        let portal = zbus::block_on(RemoteDesktop::new()).map_err(PlatformError::failed)?;
        let session = zbus::block_on(portal.create_session(Default::default())).map_err(PlatformError::failed)?;
        if !matches!(zbus::block_on(approve(&portal, &session)), Ok(true)) {
            let _ = zbus::block_on(session.close());
            return Err(PlatformError::failed("keyboard access unavailable"));
        }
        after_approval(
            check,
            || {
                with_clipboard(self.shared, text, Some(initial), check, |ready| {
                    let shift = self.focus.is_terminal().then_some(XK_SHIFT_L);
                    key_chord(Some(XK_CONTROL_L), shift, XK_V, ready, |key, down| {
                        let state = if down { KeyState::Pressed } else { KeyState::Released };
                        zbus::block_on(portal.notify_keyboard_keysym(&session, key as i32, state, Default::default()))
                            .is_ok()
                    })
                })
            },
            || zbus::block_on(session.close()).is_ok(),
        )
    }

    fn ydotool_type(&mut self, text: &str, check: &dyn Fn() -> bool) -> Result<(), PlatformError> {
        let path = std::env::var("PATH").unwrap_or_default();
        let ydotool = system::find_in_path(&["ydotool"], &path, |p| p.is_file())
            .ok_or_else(|| PlatformError::failed("not installed"))?;
        ydotool_socket().ok_or_else(|| PlatformError::failed("ydotoold is not running"))?;
        crate::wayland_inject::ydotool_type(&ydotool, text, check)
    }

    fn copy(&mut self, text: &str) -> Result<(), String> {
        let version = self.clipboard_at_start.ok_or("clipboard unavailable")?;
        super::copy_fallback(self.shared, text, Some(version)).map_err(|e| e.to_string())
    }

    fn may_be_terminal(&self) -> bool {
        self.focus.may_be_terminal()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_does_not_authorize_a_different_field_and_close_cannot_retry_a_paste() {
        let closed = std::cell::Cell::new(false);
        let result = after_approval(
            &|| false,
            || panic!("clipboard or keys"),
            || {
                closed.set(true);
                true
            },
        );
        assert!(closed.get());
        assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: false }));
        assert_eq!(after_approval(&|| true, || Ok(()), || false), Err(PlatformError::FocusChanged { partly_in: true }));
    }
}
