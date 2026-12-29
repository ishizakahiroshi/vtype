//! The UI thread: one Win32 message loop that owns the tray icon, the global shortcut and the
//! overlay windows (all three need the thread that created them). Other threads hand it work
//! through a queue and a posted message (`WM_APP_RUN`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{CheckMenuItem, ContextMenu, Menu, MenuEvent};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUERY_USER_NOTIFICATION_STATE, QUNS_BUSY, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetForegroundWindow, GetMessageW, KillTimer, PostMessageW,
    PostQuitMessage, RegisterClassExW, SetForegroundWindow, SetTimer, TranslateMessage, HWND_MESSAGE, MSG, WM_APP,
    WM_TIMER, WNDCLASSEXW,
};

use super::overlay::{wide, BesideMic, Overlay};
use super::template_menu;
use crate::hotkey::HotkeySpec;
use crate::menu::{tooltip, TemplateList};
use crate::platform::desktop::{build_menu, to_global_hotkey, tray_icons, update_checks, Timing};
use crate::platform::{Anchor, IconState, MenuAction, PlatformError, PlatformEvent, TrayState, VoiceCue, LIVE_LINES};

pub const WM_APP_RUN: u32 = WM_APP + 1;
pub const WM_APP_MENU: u32 = WM_APP + 2;
const TIMER_FULLSCREEN: usize = 1;
const TIMER_DONE: usize = 2;
const TIMER_BUBBLE: usize = 3;
/// How long the green check stays after text went in.
const DONE_MS: u32 = 800;
/// The bubble goes away this long after the last interim text.
const BUBBLE_IDLE_MS: u32 = 1500;

type Job = Box<dyn FnOnce(&mut Ui) + Send>;

/// Shared between the UI thread and everyone who sends it work.
#[derive(Default)]
pub struct Shared {
    queue: Mutex<Vec<Job>>,
    msg_hwnd: AtomicIsize,
    menu_actions: Mutex<HashMap<String, MenuAction>>,
    hotkey_id: AtomicU32,
    /// How fast the beside mic appears after the OS reports a field (child plan C8).
    beside_timing: Mutex<Timing>,
}

impl Shared {
    /// Runs `job` on the UI thread (later, if its loop is not up yet).
    pub fn run(&self, job: impl FnOnce(&mut Ui) + Send + 'static) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(job));
        let hwnd = self.msg_hwnd.load(Ordering::Acquire);
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as HWND, WM_APP_RUN, 0, 0) };
        }
    }

    /// Runs `job` on the UI thread and waits for its answer.
    pub fn call<R: Send + 'static>(&self, job: impl FnOnce(&mut Ui) -> R + Send + 'static) -> Option<R> {
        let (tx, rx) = mpsc::channel();
        self.run(move |ui| {
            let _ = tx.send(job(ui));
        });
        rx.recv_timeout(Duration::from_secs(10)).ok()
    }

    pub fn beside_timing(&self) -> Option<String> {
        self.beside_timing.lock().unwrap_or_else(|e| e.into_inner()).describe()
    }
}

pub struct Ui {
    shared: Arc<Shared>,
    msg_hwnd: HWND,
    tray: Option<TrayIcon>,
    menu: Menu,
    checks: Vec<(MenuAction, CheckMenuItem)>,
    idle_icon: Option<Icon>,
    recording_icon: Option<Icon>,
    hotkeys: Option<GlobalHotKeyManager>,
    current_hotkey: Option<HotKey>,
    overlay: Overlay,
    beside: BesideMic,
    icon_wanted: bool,
    icon_position: Option<(i32, i32)>,
    hide_on_fullscreen: bool,
    hidden_for_fullscreen: bool,
    recording: bool,
    /// Words kept above the mic (plan C11): in the bubble whenever nothing else is.
    kept: Option<crate::kept_bubble::KeptView>,
    /// Live text or a message is in the bubble until its timer runs out.
    bubble_busy: bool,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Runs queued jobs one at a time, each with its own borrow of the UI state.
fn drain(shared: &Shared) {
    loop {
        let job = {
            let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.is_empty() {
                return;
            }
            q.remove(0)
        };
        UI.with(|slot| {
            if let Ok(mut guard) = slot.try_borrow_mut() {
                if let Some(ui) = guard.as_mut() {
                    job(ui);
                }
            }
        });
    }
}

fn with_ui(f: impl FnOnce(&mut Ui)) {
    UI.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut() {
            if let Some(ui) = guard.as_mut() {
                f(ui);
            }
        }
    });
}

unsafe extern "system" fn msg_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_RUN => {
            let shared = UI.with(|slot| slot.try_borrow().ok().and_then(|g| g.as_ref().map(|u| u.shared.clone())));
            if let Some(shared) = shared {
                drain(&shared);
            }
            0
        }
        WM_APP_MENU => {
            // Clone what is needed and let go of the borrow: the menu runs a modal loop.
            let target = UI.with(|slot| {
                slot.try_borrow().ok().and_then(|g| g.as_ref().map(|u| (u.menu.clone(), u.overlay.hwnd())))
            });
            if let Some((menu, owner)) = target {
                // The menu makes the mic's window the foreground one; give it back afterwards, so
                // the copy of the selection comes from the app the user was in.
                let before = GetForegroundWindow();
                menu.show_context_menu_for_hwnd(owner as isize, None);
                if !before.is_null() && before != owner {
                    SetForegroundWindow(before);
                }
            }
            0
        }
        WM_TIMER => {
            match wparam {
                TIMER_FULLSCREEN => with_ui(|ui| ui.check_fullscreen()),
                TIMER_DONE => {
                    KillTimer(hwnd, TIMER_DONE);
                    with_ui(|ui| {
                        if ui.overlay.look() == IconState::Done {
                            ui.overlay.set_look(IconState::Idle);
                        }
                    });
                }
                TIMER_BUBBLE => {
                    KillTimer(hwnd, TIMER_BUBBLE);
                    with_ui(|ui| ui.hide_bubble());
                }
                _ => {}
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

impl Ui {
    pub fn set_tray(&mut self, state: TrayState) {
        update_checks(&self.checks, &state);
        self.overlay.set_mode(state.mode);
        self.hide_on_fullscreen = state.hide_on_fullscreen;
        if state.recording != self.recording {
            self.recording = state.recording;
            if let Some(tray) = &self.tray {
                let icon = if state.recording { self.recording_icon.clone() } else { self.idle_icon.clone() };
                let _ = tray.set_icon(icon);
            }
        }
        if !self.hide_on_fullscreen && self.hidden_for_fullscreen {
            self.hidden_for_fullscreen = false;
            if self.icon_wanted {
                self.overlay.show(self.overlay.look(), self.icon_position);
                self.bubble_free();
            }
        }
    }

    pub fn register_hotkey(&mut self, spec: &HotkeySpec) -> Result<(), PlatformError> {
        let manager = match &self.hotkeys {
            Some(m) => m,
            None => {
                self.hotkeys = Some(GlobalHotKeyManager::new().map_err(PlatformError::failed)?);
                self.hotkeys.as_ref().unwrap()
            }
        };
        if let Some(old) = self.current_hotkey.take() {
            let _ = manager.unregister(old);
        }
        let hotkey = to_global_hotkey(spec).ok_or_else(|| PlatformError::Failed(format!("{spec} is not supported")))?;
        manager.register(hotkey).map_err(PlatformError::failed)?;
        self.shared.hotkey_id.store(hotkey.id(), Ordering::Release);
        self.current_hotkey = Some(hotkey);
        Ok(())
    }

    pub fn show_icon(&mut self, look: IconState, position: Option<(i32, i32)>) {
        self.icon_wanted = true;
        self.icon_position = position;
        if self.hidden_for_fullscreen {
            self.overlay.set_look(look);
            return;
        }
        if self.overlay.is_shown() {
            self.overlay.set_look(look);
        } else {
            self.overlay.show(look, position);
            self.bubble_free();
        }
        unsafe {
            if look == IconState::Done {
                SetTimer(self.msg_hwnd, TIMER_DONE, DONE_MS, None);
            }
        }
    }

    pub fn hide_icon(&mut self) {
        self.icon_wanted = false;
        self.overlay.hide();
    }

    pub fn set_icon_scale(&mut self, percent: u16) {
        self.overlay.set_scale(percent);
    }

    pub fn voice_cue(&mut self, cue: VoiceCue) {
        self.overlay.voice_cue(cue);
    }

    /// Opens the templates list at the mic (outside this borrow: it is modal).
    pub fn show_templates(&mut self, list: TemplateList) {
        template_menu::show(list);
    }

    /// Reopens the templates list a deletion closed, with the new rows.
    pub fn refresh_templates(&mut self, list: TemplateList) {
        template_menu::refresh(list);
    }

    pub fn show_bubble(&mut self, text: &str) {
        self.show_bubble_for(text, Duration::from_millis(BUBBLE_IDLE_MS.into()), LIVE_LINES);
    }

    /// Shows `text` above the mic for `hold`; false when there is no mic on screen to speak from
    /// (switched off, or hidden over a full-screen app).
    pub fn show_bubble_for(&mut self, text: &str, hold: Duration, max_lines: i32) -> bool {
        if !self.overlay.is_shown() {
            return false;
        }
        self.overlay.show_bubble(text, max_lines);
        self.bubble_busy = true;
        let ms = u32::try_from(hold.as_millis()).unwrap_or(u32::MAX);
        unsafe { SetTimer(self.msg_hwnd, TIMER_BUBBLE, ms, None) };
        true
    }

    /// Takes live text or a message away; kept words come back in their place.
    pub fn hide_bubble(&mut self) {
        self.bubble_busy = false;
        self.bubble_free();
    }

    /// Words kept above the mic, or (`None`) none any more. Shown now unless live text or a
    /// message is in the bubble; then when it goes.
    pub fn show_kept(&mut self, kept: Option<crate::kept_bubble::KeptView>) {
        self.kept = kept;
        if !self.bubble_busy {
            self.bubble_free();
        }
    }

    /// Nothing else is in the bubble: the kept words are, if there are any.
    fn bubble_free(&mut self) {
        match &self.kept {
            Some(kept) if self.overlay.is_shown() => self.overlay.show_kept(kept),
            _ => self.overlay.hide_bubble(),
        }
    }

    pub fn show_beside(&mut self, pos: (i32, i32), look: IconState, reported_at: Instant) {
        self.beside.show(pos, look);
        let ms = reported_at.elapsed().as_millis();
        tracing::info!(ms, "beside mic shown");
        self.shared.beside_timing.lock().unwrap_or_else(|e| e.into_inner()).record(ms);
    }

    pub fn hide_beside(&mut self) {
        self.beside.hide();
    }

    pub fn set_beside_look(&mut self, look: IconState) {
        self.beside.set_look(look);
    }

    pub fn icon_to_field(&mut self, anchor: Anchor, reported_at: Instant) {
        if self.overlay.follow(anchor) {
            let ms = reported_at.elapsed().as_millis();
            tracing::info!(ms, "mic moved to the field");
            self.shared.beside_timing.lock().unwrap_or_else(|e| e.into_inner()).record(ms);
        }
    }

    pub fn icon_home(&mut self) {
        if self.overlay.go_home() {
            tracing::info!("mic went back to the corner");
        }
    }

    /// Hides the mic while a full-screen app (a game, a video, a presentation) is in front.
    fn check_fullscreen(&mut self) {
        if !self.hide_on_fullscreen || !self.icon_wanted {
            return;
        }
        let mut state: QUERY_USER_NOTIFICATION_STATE = 0;
        let ok = unsafe { SHQueryUserNotificationState(&mut state) } >= 0;
        let busy = ok && matches!(state, QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE);
        if busy && !self.hidden_for_fullscreen {
            self.hidden_for_fullscreen = true;
            self.overlay.hide();
        } else if !busy && self.hidden_for_fullscreen {
            self.hidden_for_fullscreen = false;
            self.overlay.show(self.overlay.look(), self.icon_position);
            self.bubble_free();
        }
    }
}

pub fn run(shared: Arc<Shared>, events: Sender<PlatformEvent>) -> Result<(), PlatformError> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let class = wide("vtypeMessages");
    let msg_hwnd = unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(msg_proc),
            hInstance: GetModuleHandleW(null()),
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        )
    };
    if msg_hwnd.is_null() {
        return Err(PlatformError::Failed("could not create the message window".into()));
    }

    let (menu, checks) = build_menu(&shared.menu_actions);
    let (idle_icon, recording_icon) = tray_icons();
    let mut builder =
        TrayIconBuilder::new().with_menu(Box::new(menu.clone())).with_menu_on_left_click(false).with_tooltip(tooltip());
    if let Some(icon) = idle_icon.clone() {
        builder = builder.with_icon(icon);
    }
    let tray = match builder.build() {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::warn!(error = %e, "tray icon failed");
            None
        }
    };

    {
        let events = events.clone();
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                let _ = events.send(PlatformEvent::ToggleRequested);
            }
        }));
    }
    {
        let events = events.clone();
        let shared = shared.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            let action = shared.menu_actions.lock().unwrap_or_else(|p| p.into_inner()).get(&e.id.0).copied();
            if let Some(action) = action {
                let _ = events.send(PlatformEvent::Menu(action));
            }
        })));
    }
    {
        let events = events.clone();
        let shared = shared.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
            if e.state == HotKeyState::Pressed && e.id == shared.hotkey_id.load(Ordering::Acquire) {
                let _ = events.send(PlatformEvent::ToggleRequested);
            }
        }));
    }

    template_menu::init(events.clone());
    let beside = BesideMic::new(events.clone());
    let overlay = Overlay::new(events, msg_hwnd);
    UI.with(|slot| {
        *slot.borrow_mut() = Some(Ui {
            shared: shared.clone(),
            msg_hwnd,
            tray,
            menu,
            checks,
            idle_icon,
            recording_icon,
            hotkeys: None,
            current_hotkey: None,
            overlay,
            beside,
            icon_wanted: false,
            icon_position: None,
            hide_on_fullscreen: true,
            hidden_for_fullscreen: false,
            recording: false,
            kept: None,
            bubble_busy: false,
        });
    });
    shared.msg_hwnd.store(msg_hwnd as isize, Ordering::Release);
    drain(&shared);
    unsafe {
        SetTimer(msg_hwnd, TIMER_FULLSCREEN, 1000, None);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    shared.msg_hwnd.store(0, Ordering::Release);
    UI.with(|slot| slot.borrow_mut().take());
    Ok(())
}

pub fn quit() {
    unsafe { PostQuitMessage(0) };
}
