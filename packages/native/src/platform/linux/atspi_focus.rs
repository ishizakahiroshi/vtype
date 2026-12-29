//! Password fields through AT-SPI (child plan C7-C2). AT-SPI cannot be asked "what has the focus
//! now", so a thread listens to focus changes and remembers whether the newly focused element is
//! a password field. When AT-SPI is not there (no accessibility bus, or apps that do not expose
//! themselves), X11 still has the keyboard focus window. Wayland needs a live answer from the
//! element itself before sending keys.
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
use atspi::proxy::text::TextProxy;
use atspi::{AccessibilityConnection, Event, Role, State, StateSet};
use zbus::export::futures_core::Stream;

use crate::config::MAX_TEMPLATE_CHARS;
use crate::platform::{FieldInfo, PlatformError};

#[derive(Default)]
struct Focus {
    status: String,
    connection: Option<zbus::Connection>,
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
        if let Some((app, _)) = &self.item {
            if in_front || app == bus {
                self.behind = !in_front || app != bus;
            }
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
            f.connection = None;
            f.behind = f.item.is_some();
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

    /// Focus events identify the element to ask, but can arrive late or never arrive.
    /// Never hold the listener's lock while waiting for the app.
    pub fn confirm(&self, x11: bool) -> bool {
        self.confirm_with(x11, |conn, bus, path| {
            let conn = conn?;
            let query = live_state(&conn, bus, path);
            let limit = std::time::Duration::from_millis(250);
            gtk::glib::MainContext::new().block_on(gtk::glib::future_with_timeout(limit, query)).ok()?
        })
    }

    fn confirm_with(
        &self,
        x11: bool,
        query: impl FnOnce(Option<zbus::Connection>, &str, &str) -> Option<(Role, StateSet)>,
    ) -> bool {
        let f = self.focus.lock().unwrap_or_else(|e| e.into_inner());
        if f.behind {
            return false;
        }
        let Some((bus, path)) = f.item.clone() else { return x11 };
        let conn = f.connection.clone();
        drop(f);
        let Some((role, states)) = query(conn, &bus, &path) else { return false };
        self.confirms(&(bus, path), role, states)
    }

    fn confirms(&self, item: &(String, String), role: Role, states: StateSet) -> bool {
        let f = self.focus.lock().unwrap_or_else(|e| e.into_inner());
        !f.behind
            && f.item.as_ref() == Some(item)
            && f.is_password == Some(false)
            && !matches!(role, Role::PasswordText | Role::Invalid | Role::Unknown)
            && f.is_text_field == Some(is_text_field(&role))
            && f.is_terminal == (role == Role::Terminal)
            && states.contains(State::Focused)
            && !states.intersects(State::Defunct | State::Stale | State::Invalid)
    }

    /// A window alone (enough to type on X11) cannot identify the owner of a selection.
    pub fn selected_text(&self, same_window: impl Fn() -> bool) -> Result<Option<String>, PlatformError> {
        let (conn, item) = {
            let f = self.focus.lock().unwrap_or_else(|e| e.into_inner());
            if f.behind || f.is_password != Some(false) {
                return Err(PlatformError::Unsupported);
            }
            f.connection.clone().zip(f.item.clone()).ok_or(PlatformError::Unsupported)?
        };
        let query = async {
            let proxy = TextProxy::builder(&conn)
                .destination(item.0.as_str())
                .map_err(|_| PlatformError::Unsupported)?
                .path(item.1.as_str())
                .map_err(|_| PlatformError::Unsupported)?
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
                .map_err(|_| PlatformError::Unsupported)?;
            selection_with(
                async || {
                    let Some((role, states)) = live_state(&conn, &item.0, &item.1).await else { return false };
                    same_window() && self.confirms(&item, role, states)
                },
                async || proxy.get_n_selections().await.ok(),
                async || {
                    let (start, end) = proxy.get_selection(0).await.ok()?;
                    Some((start, end, proxy.character_count().await.ok()?))
                },
                async |start, end| proxy.get_text(start, end).await.ok(),
            )
            .await
        };
        // One deadline for the whole exchange, even if the app stops answering mid-selection.
        let limit = std::time::Duration::from_millis(750);
        gtk::glib::MainContext::new()
            .block_on(gtk::glib::future_with_timeout(limit, query))
            .map_err(|_| PlatformError::Unsupported)?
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

async fn live_state(conn: &zbus::Connection, bus: &str, path: &str) -> Option<(Role, StateSet)> {
    let proxy = AccessibleProxy::builder(conn)
        .destination(bus)
        .ok()?
        .path(path)
        .ok()?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .ok()?;
    Some((proxy.get_role().await.ok()?, proxy.get_state().await.ok()?))
}

/// AT-SPI offsets count characters. Never ask for the rest of the field (end = -1).
async fn selection_with(
    focused: impl AsyncFn() -> bool,
    count: impl AsyncFn() -> Option<i32>,
    bounds: impl AsyncFn() -> Option<(i32, i32, i32)>,
    read: impl AsyncFn(i32, i32) -> Option<String>,
) -> Result<Option<String>, PlatformError> {
    let range = async || {
        match count().await {
            Some(0) => return Ok(None),
            Some(1) => {}
            _ => return Err(PlatformError::Unsupported),
        }
        let (start, end, total) = bounds().await.ok_or(PlatformError::Unsupported)?;
        if start < 0 || end <= start || end > total {
            return Err(PlatformError::Unsupported);
        }
        if (end - start) as usize > MAX_TEMPLATE_CHARS {
            return Err(PlatformError::SelectionTooLong);
        }
        Ok(Some((start, end, total)))
    };
    let changed = PlatformError::FocusChanged { partly_in: false };
    if !focused().await {
        return Err(changed);
    }
    let original = range().await?;
    let mut selected = None;
    // The contents can change even when the offsets stay the same.
    if let Some((start, end, _)) = original {
        let length = (end - start) as usize;
        for _ in 0..2 {
            if !focused().await {
                return Err(changed);
            }
            let text = read(start, end).await.ok_or(PlatformError::Unsupported)?;
            if text.len() > 4 * length || text.chars().count() != length {
                return Err(PlatformError::Unsupported);
            }
            if selected.as_ref().is_some_and(|old| old != &text) || range().await? != original {
                return Err(changed);
            }
            selected = Some(text);
        }
    }
    if !focused().await {
        return Err(changed);
    }
    Ok(selected)
}

fn set_status(focus: &Mutex<Focus>, status: &str) {
    focus.lock().unwrap_or_else(|e| e.into_inner()).status = status.to_string();
}

fn is_text_field(role: &Role) -> bool {
    matches!(role, Role::Text | Role::Entry | Role::PasswordText | Role::Terminal)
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
    focus.lock().unwrap_or_else(|e| e.into_inner()).connection = Some(conn.connection().clone());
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
            f.is_text_field = role.as_ref().map(is_text_field);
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
    fn selection_reads_only_the_requested_characters_without_copying() {
        let calls = std::cell::RefCell::new(Vec::new());
        let result = zbus::block_on(selection_with(
            async || {
                calls.borrow_mut().push("focus");
                true
            },
            async || {
                calls.borrow_mut().push("count");
                Some(1)
            },
            async || {
                calls.borrow_mut().push("range");
                Some((3, 5, 9))
            },
            async |a, b| {
                assert_eq!((a, b), (3, 5));
                calls.borrow_mut().push("text");
                Some("日🙂".into())
            },
        ));
        assert_eq!(result, Ok(Some("日🙂".into())));
        assert_eq!(
            *calls.borrow(),
            ["focus", "count", "range", "focus", "text", "count", "range", "focus", "text", "count", "range", "focus"]
        );
    }

    #[test]
    fn a_live_unknown_or_password_role_blocks_even_the_selection_count() {
        let tracker = Tracker::default();
        let item = (":1.5".into(), "/field".into());
        *tracker.focus.lock().unwrap() =
            Focus { is_password: Some(false), is_text_field: Some(true), item: Some(item.clone()), ..Focus::default() };
        for role in [Role::Unknown, Role::PasswordText] {
            let result = zbus::block_on(selection_with(
                async || tracker.confirms(&item, role, StateSet::new(State::Focused)),
                async || panic!(),
                async || panic!(),
                async |_, _| panic!(),
            ));
            assert_eq!(result, Err(PlatformError::FocusChanged { partly_in: false }));
        }
    }

    #[test]
    fn missing_ambiguous_or_unbounded_selections_never_read_text() {
        let tracker = Tracker::default();
        assert_eq!(tracker.selected_text(|| panic!()), Err(PlatformError::Unsupported));
        let check = |count, bounds| {
            zbus::block_on(selection_with(
                async || true,
                async || count,
                async || bounds,
                async |_, _| panic!("read text"),
            ))
        };
        assert_eq!(check(Some(0), None), Ok(None));
        for count in [None, Some(-1), Some(2)] {
            assert_eq!(check(count, Some((1, 2, 5))), Err(PlatformError::Unsupported));
        }
        for bounds in [None, Some((-1, 2, 5)), Some((2, 2, 5)), Some((3, 2, 5)), Some((1, 6, 5))] {
            assert_eq!(check(Some(1), bounds), Err(PlatformError::Unsupported));
        }
        let long = MAX_TEMPLATE_CHARS as i32 + 1;
        assert_eq!(check(Some(1), Some((0, long, long))), Err(PlatformError::SelectionTooLong));
    }

    #[test]
    fn selection_must_stay_complete_and_focused_through_the_last_reply() {
        use std::cell::Cell;
        let changed = Err(PlatformError::FocusChanged { partly_in: false });
        for fail_at in 0..4 {
            let checks = Cell::new(0);
            let reads = Cell::new(0);
            let result = zbus::block_on(selection_with(
                async || checks.replace(checks.get() + 1) != fail_at,
                async || Some(1),
                async || Some((1, 3, 5)),
                async |_, _| {
                    reads.set(reads.get() + 1);
                    Some("ab".into())
                },
            ));
            assert_eq!(result, changed);
            assert_eq!(reads.get(), (fail_at - 1_i32).max(0));
        }
        let check = |end, second: &str| {
            let read = Cell::new(false);
            zbus::block_on(selection_with(
                async || true,
                async || Some(1),
                async || Some((1, if read.get() { end } else { 3 }, 5)),
                async |_, _| Some(if read.replace(true) { second } else { "ab" }.into()),
            ))
        };
        assert_eq!(check(4, "ab"), changed);
        assert_eq!(check(3, "cd"), changed);
        assert_eq!(check(3, "a"), Err(PlatformError::Unsupported));
    }

    #[test]
    fn the_last_event_cannot_vouch_for_the_current_focus() {
        let tracker = Tracker::default();
        let check = |answer| tracker.confirm_with(false, |_, _, _| answer);
        let focused = Some((Role::Entry, StateSet::new(State::Focused)));
        assert!(!check(focused));
        assert!(tracker.confirm_with(true, |_, _, _| panic!("X11 has only a window")));
        *tracker.focus.lock().unwrap() = Focus {
            is_password: Some(false),
            is_text_field: Some(true),
            item: Some((":1.5".into(), "/field".into())),
            ..Focus::default()
        };
        assert!(check(focused));
        assert!(!check(None));
        assert!(!check(Some((Role::Entry, StateSet::empty()))));
        assert!(!check(Some((Role::PasswordText, StateSet::new(State::Focused)))));
        assert!(!check(Some((Role::PageTab, StateSet::new(State::Focused)))));
        for state in [State::Defunct, State::Stale, State::Invalid] {
            assert!(!check(Some((Role::Entry, StateSet::new(State::Focused | state)))));
        }
        assert!(!tracker.confirm_with(false, |_, bus, path| {
            assert_eq!((bus, path), (":1.5", "/field"));
            tracker.focus.lock().unwrap().window(":1.9", true);
            focused
        }));
        assert!(!check(focused));
        tracker.focus.lock().unwrap().window(":1.5", true);
        assert!(!tracker.confirm_with(false, |_, _, _| {
            tracker.focus.lock().unwrap().item = Some((":1.5".into(), "/next".into()));
            focused
        }));
    }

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
        // Another app losing focus says nothing about this field.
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
