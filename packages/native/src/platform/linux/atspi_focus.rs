//! Password fields through AT-SPI (child plan C7-C2). AT-SPI cannot be asked "what has the focus
//! now", so a thread listens to focus changes and remembers whether the newly focused element is
//! a password field. When AT-SPI is not there (no accessibility bus, or apps that do not expose
//! themselves), the answer is "unknown" and vtype types (parent plan D19, checklist Q3), except
//! line breaks through `ydotool`: those need a text field here (`wayland_inject::may_be_terminal`).
//!
//! It does not switch accessibility on for the session: that changes every app's behaviour and
//! is the user's call.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use atspi::events::object::StateChangedEvent;
use atspi::events::window::{ActivateEvent, DeactivateEvent};
use atspi::events::{ObjectEvents, WindowEvents};
use atspi::proxy::accessible::AccessibleProxy;
use atspi::{AccessibilityConnection, Event, Role, State};
use zbus::export::futures_core::Stream;

use crate::platform::FieldInfo;

#[derive(Default)]
struct Focus {
    status: String,
    is_password: Option<bool>,
    /// Whether it is an editable text field (what the clear button may empty).
    is_text_field: Option<bool>,
    /// Whether the focused accessible element is a terminal (`Role::Terminal`), which pastes with
    /// Ctrl+Shift+V rather than Ctrl+V.
    is_terminal: bool,
    /// Which element that answer is about (bus name and path).
    item: Option<(String, String)>,
    /// The element may no longer be what is in front: its app said so of its window or left the
    /// bus, or another element took the focus and has not said yet what it is. Not every app says
    /// that the element lost the focus then, and the app in front now may not be on AT-SPI at all.
    behind: bool,
}

impl Focus {
    /// Another element took the focus. What is known is about the one before until it says what
    /// it is, which can take a while.
    fn asking(&mut self) {
        self.behind = true;
    }

    /// An app came to the bus or left it. One that quits need not say that its window went.
    fn owner(&mut self, bus: &str, there: bool) {
        if !there {
            self.window(bus, false);
        }
    }

    /// A window of the app at `bus` came to the front, or left it.
    fn window(&mut self, bus: &str, in_front: bool) {
        if self.item.as_ref().is_some_and(|(app, _)| app == bus) {
            self.behind = !in_front;
        }
    }
}

#[derive(Default)]
pub struct Tracker {
    focus: Arc<Mutex<Focus>>,
    started: AtomicBool,
}

impl Tracker {
    /// Starts listening (once).
    pub fn start(&self) {
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let focus = self.focus.clone();
        set_status(&focus, "connecting");
        let spawned = std::thread::Builder::new().name("atspi".into()).spawn(move || {
            let result = zbus::block_on(listen(focus.clone()));
            let status = match result {
                Ok(()) => "stopped".to_string(),
                Err(e) => format!("unavailable: {e}"),
            };
            tracing::info!(%status, "AT-SPI");
            let mut f = focus.lock().unwrap_or_else(|e| e.into_inner());
            f.status = status;
            f.is_password = None;
            f.is_text_field = None;
            f.is_terminal = false;
        });
        if let Err(e) = spawned {
            set_status(&self.focus, &format!("unavailable: {e}"));
        }
    }

    pub fn field(&self) -> FieldInfo {
        let f = self.focus.lock().unwrap_or_else(|e| e.into_inner());
        let focus_key = f.item.as_ref().map(|(bus, path)| format!("{bus}\0{path}"));
        FieldInfo {
            is_password: f.is_password,
            caret_rect: None,
            app_id: None,
            is_text_field: f.is_text_field,
            focus_key,
            focus_bounds: None,
            is_terminal: f.is_terminal,
        }
    }

    pub fn is_terminal(&self) -> bool {
        self.focus.lock().unwrap_or_else(|e| e.into_inner()).is_terminal
    }

    pub fn may_be_terminal(&self) -> bool {
        let f = self.focus.lock().unwrap_or_else(|e| e.into_inner());
        crate::wayland_inject::may_be_terminal(f.is_text_field, f.is_terminal, !f.behind)
    }

    pub fn status(&self) -> String {
        self.focus.lock().unwrap_or_else(|e| e.into_inner()).status.clone()
    }
}

fn set_status(focus: &Mutex<Focus>, status: &str) {
    focus.lock().unwrap_or_else(|e| e.into_inner()).status = status.to_string();
}

async fn role_of(conn: &AccessibilityConnection, event: &StateChangedEvent) -> Option<Role> {
    let name = event.item.name()?.clone();
    let proxy = AccessibleProxy::builder(conn.connection())
        .destination(name)
        .ok()?
        .path(event.item.path().clone())
        .ok()?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .ok()?;
    proxy.get_role().await.ok()
}

async fn listen(focus: Arc<Mutex<Focus>>) -> Result<(), atspi::AtspiError> {
    let conn = AccessibilityConnection::new().await?;
    conn.register_event::<StateChangedEvent>().await?;
    // Password fields do not need these three, so going without them is not the end of it: then
    // no field counts as in front.
    let mut tells_front = true;
    for windows in [conn.register_event::<ActivateEvent>().await, conn.register_event::<DeactivateEvent>().await] {
        if let Err(e) = windows {
            tracing::warn!(error = %e, "AT-SPI does not tell which window is in front");
            tells_front = false;
        }
    }
    let bus = zbus::fdo::DBusProxy::new(conn.connection()).await?;
    let mut owners = match bus.receive_name_owner_changed().await {
        Ok(owners) => Some(Box::pin(owners)),
        Err(e) => {
            tracing::warn!(error = %e, "the accessibility bus does not tell which apps leave");
            tells_front = false;
            None
        }
    };
    set_status(&focus, "connected");
    let mut events = Box::pin(conn.event_stream());
    let mut next_event = |cx: &mut Context<'_>| {
        if let Some(owners) = owners.as_mut() {
            while let Poll::Ready(Some(changed)) = owners.as_mut().poll_next(cx) {
                if let Ok(args) = changed.args() {
                    let mut f = focus.lock().unwrap_or_else(|e| e.into_inner());
                    f.owner(args.name().as_str(), args.new_owner().is_some());
                }
            }
        }
        events.as_mut().poll_next(cx)
    };
    while let Some(event) = std::future::poll_fn(&mut next_event).await {
        let changed = match event {
            Ok(Event::Object(ObjectEvents::StateChanged(changed))) => changed,
            Ok(Event::Window(WindowEvents::Activate(ActivateEvent { item }))) if tells_front => {
                let mut f = focus.lock().unwrap_or_else(|e| e.into_inner());
                f.window(item.name_as_str().unwrap_or_default(), true);
                continue;
            }
            Ok(Event::Window(WindowEvents::Deactivate(DeactivateEvent { item }))) => {
                let mut f = focus.lock().unwrap_or_else(|e| e.into_inner());
                f.window(item.name_as_str().unwrap_or_default(), false);
                continue;
            }
            _ => continue,
        };
        if changed.state != State::Focused {
            continue;
        }
        let item = (changed.item.name_as_str().unwrap_or_default().to_string(), changed.item.path_as_str().to_string());
        if changed.enabled {
            focus.lock().unwrap_or_else(|e| e.into_inner()).asking();
            let role = role_of(&conn, &changed).await;
            let mut f = focus.lock().unwrap_or_else(|e| e.into_inner());
            f.is_password = role.as_ref().map(|r| *r == Role::PasswordText);
            f.is_text_field =
                role.as_ref().map(|r| matches!(r, Role::Text | Role::Entry | Role::PasswordText | Role::Terminal));
            f.is_terminal = role.as_ref().is_some_and(|r| *r == Role::Terminal);
            f.item = Some(item);
            f.behind = !tells_front;
        } else {
            // Focus left an element. The next one may already have said it has it (the order
            // of the two events is not fixed), so only forget the answer about this one.
            let mut f = focus.lock().unwrap_or_else(|e| e.into_inner());
            if f.item.as_ref() == Some(&item) {
                f.is_password = None;
                f.is_text_field = None;
                f.is_terminal = false;
                f.item = None;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_field_rules_a_terminal_out_only_while_its_app_is_in_front() {
        let tracker = Tracker::default();
        assert!(tracker.may_be_terminal(), "nothing is known yet");
        *tracker.focus.lock().unwrap() = Focus {
            is_password: Some(false),
            is_text_field: Some(true),
            item: Some((":1.5".into(), "/field".into())),
            ..Focus::default()
        };
        assert!(!tracker.may_be_terminal());
        let window = |bus, in_front| tracker.focus.lock().unwrap().window(bus, in_front);
        // Another app's window has no say in it.
        window(":1.9", false);
        assert!(!tracker.may_be_terminal());
        window(":1.5", false);
        assert!(tracker.may_be_terminal());
        // What was known about the field stays: it may be a password field when it comes back.
        assert_eq!(tracker.field().is_password, Some(false));
        window(":1.5", true);
        assert!(!tracker.may_be_terminal());
        // An app that quits need not say that its window went.
        let left = |bus| tracker.focus.lock().unwrap().owner(bus, false);
        left(":1.9");
        assert!(!tracker.may_be_terminal());
        left(":1.5");
        assert!(tracker.may_be_terminal());
    }

    #[test]
    fn a_text_field_does_not_speak_for_the_element_that_took_the_focus_from_it() {
        let tracker = Tracker::default();
        *tracker.focus.lock().unwrap() =
            Focus { is_text_field: Some(true), item: Some((":1.5".into(), "/field".into())), ..Focus::default() };
        assert!(!tracker.may_be_terminal());
        tracker.focus.lock().unwrap().asking();
        assert!(tracker.may_be_terminal());
    }
}
