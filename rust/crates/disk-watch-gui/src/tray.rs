//! Notification-area icon, its menu, the single-instance guard, and the
//! message pump used by `--tray` startup before any window exists.

use disk_watch_core::{tr, APP_NAME};
use eframe::egui;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::ipc::persist_silent_mode;

// WM_APP messages are private to the process and must stay in 0x8000..=0xBFFF.
// The old 0x8000 + 0x4ACD value landed in the registered-message range.
const TRAY_WAKE_MESSAGE: u32 = 0x8000 + 0x04AC;
const HIDDEN_REPAINT_DRAIN_DELAYS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];
/// How long after a Show request the watchdog waits before checking that the
/// window really became visible. Must outlast a normal cold-start first paint
/// (sub-second) so a healthy startup is never second-guessed.
const SHOW_WATCHDOG_DELAY: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub enum TrayCommand {
    Show,
    ToggleSilent,
    SilentPersisted {
        desired: bool,
        result: Result<(), String>,
    },
    Quit,
}

/// Wakes either the bootstrap message pump or eframe after a tray/external
/// activation. The context is attached only after the native window exists.
pub struct TrayWake {
    thread_id: u32,
    ctx: Mutex<Option<egui::Context>>,
    /// Native handle of the main eframe window; 0 until it exists. Kept from
    /// creation onward so every Show can force native visibility even before
    /// egui has painted its first frame.
    hwnd: AtomicIsize,
    window_hidden: AtomicBool,
    repaint_tx: Sender<Option<Instant>>,
}

impl TrayWake {
    fn new() -> Arc<Self> {
        #[cfg(windows)]
        let thread_id = unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_NOREMOVE};
            let thread_id = windows::Win32::System::Threading::GetCurrentThreadId();
            // PostThreadMessageW fails until the target thread owns a message
            // queue. Create it before tray and singleton callbacks can race us.
            let mut message = MSG::default();
            let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
            thread_id
        };
        #[cfg(not(windows))]
        let thread_id = 0;
        let (repaint_tx, repaint_rx) = mpsc::channel();
        let wake = Arc::new(Self {
            thread_id,
            ctx: Mutex::new(None),
            hwnd: AtomicIsize::new(0),
            window_hidden: AtomicBool::new(false),
            repaint_tx,
        });
        start_visible_repaint_scheduler(Arc::downgrade(&wake), repaint_rx);
        wake
    }

    pub fn attach_context(&self, ctx: &egui::Context) {
        if let Ok(mut slot) = self.ctx.lock() {
            *slot = Some(ctx.clone());
        }
    }

    /// Pin the real main-window HWND as soon as eframe has created it. The app
    /// creator runs after window creation, so calling this once from there is
    /// enough; later shows then never depend on enumeration.
    pub fn attach_native_window(&self) {
        #[cfg(windows)]
        if self.hwnd.load(Ordering::Acquire) == 0 {
            if let Some(window) = existing_window() {
                self.hwnd.store(window.0 as isize, Ordering::Release);
            }
        }
    }

    pub(crate) fn wake(&self) {
        #[cfg(windows)]
        unsafe {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
            // WM_APP is intentionally used so the wake-up cannot collide with
            // ordinary keyboard/mouse messages consumed by winit.
            let _ = PostThreadMessageW(self.thread_id, TRAY_WAKE_MESSAGE, WPARAM(0), LPARAM(0));
        }
        if self.window_hidden.load(Ordering::Acquire) {
            #[cfg(windows)]
            post_hidden_window_redraw(self.hwnd.load(Ordering::Acquire));
            return;
        }
        if let Ok(slot) = self.ctx.lock() {
            if let Some(ctx) = slot.as_ref() {
                ctx.request_repaint();
            }
        }
    }

    fn show(self: &Arc<Self>) {
        #[cfg(windows)]
        restore_window(self.hwnd.load(Ordering::Acquire));
        self.window_hidden.store(false, Ordering::Release);
        self.wake();
        self.arm_show_watchdog();
    }

    /// eframe only makes the window visible after its first painted frame
    /// (`with_visible(false)` + `set_visible(true)` in post_rendering). Under a
    /// busy logon that first paint can stall, leaving an invisible window and a
    /// process that ignores every further egui-side wake — the "Show does
    /// nothing until the next icon click" hang. This watchdog re-checks shortly
    /// after every Show request and forces visibility natively, independent of
    /// anything egui is doing. A healthy startup turns it into a cheap no-op.
    fn arm_show_watchdog(self: &Arc<Self>) {
        let wake = Arc::clone(self);
        thread::spawn(move || {
            thread::sleep(SHOW_WATCHDOG_DELAY);
            wake.ensure_visible();
        });
    }

    fn ensure_visible(&self) {
        // Hidden again on purpose since the Show request? Stay out of the way.
        if self.window_hidden.load(Ordering::Acquire) {
            return;
        }
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible};
            let raw = self.hwnd.load(Ordering::Acquire);
            let target = if raw == 0 {
                existing_window()
            } else {
                Some(HWND(raw as *mut std::ffi::c_void))
            };
            if let Some(window) = target {
                let alive = unsafe { IsWindow(Some(window)) }.as_bool();
                let visible = unsafe { IsWindowVisible(window) }.as_bool();
                if alive && !visible {
                    restore_window_raw(window);
                }
            }
        }
    }

    fn hide(self: &Arc<Self>, hwnd: isize) {
        self.hwnd.store(hwnd, Ordering::Release);
        self.window_hidden.store(true, Ordering::Release);
        let _ = self.repaint_tx.send(None);
        let wake = Arc::clone(self);
        thread::spawn(move || {
            let started = Instant::now();
            for delay in HIDDEN_REPAINT_DRAIN_DELAYS {
                thread::sleep(delay.saturating_sub(started.elapsed()));
                if !wake.window_hidden.load(Ordering::Acquire) {
                    return;
                }
                // The close event can leave immediate eframe repaint messages
                // queued after the HWND is hidden. These bounded native paints
                // drain them and let eframe return to ControlFlow::Wait.
                wake.wake();
            }
        });
    }

    pub fn schedule_visible_repaint(&self, delay: Duration) {
        if !self.window_hidden.load(Ordering::Acquire) {
            let _ = self.repaint_tx.send(Some(Instant::now() + delay));
        }
    }
}

fn start_visible_repaint_scheduler(wake: std::sync::Weak<TrayWake>, rx: Receiver<Option<Instant>>) {
    thread::spawn(move || {
        let mut deadline: Option<Instant> = None;
        loop {
            let received = match deadline {
                Some(at) => {
                    let wait = at.saturating_duration_since(Instant::now());
                    match rx.recv_timeout(wait) {
                        Ok(next) => Some(next),
                        Err(RecvTimeoutError::Timeout) => {
                            deadline = None;
                            let Some(wake) = wake.upgrade() else {
                                return;
                            };
                            if !wake.window_hidden.load(Ordering::Acquire) {
                                wake.wake();
                            }
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                None => match rx.recv() {
                    Ok(next) => Some(next),
                    Err(_) => return,
                },
            };
            if let Some(next) = received {
                deadline = next;
            }
        }
    });
}

#[cfg(windows)]
fn existing_window() -> Option<windows::Win32::Foundation::HWND> {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId,
    };

    struct Search {
        process_id: u32,
        window: HWND,
    }
    unsafe extern "system" fn visit(window: HWND, state: LPARAM) -> BOOL {
        let search = unsafe { &mut *(state.0 as *mut Search) };
        let mut process_id = 0;
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut process_id));
        }
        let mut title = [0u16; 32];
        let title_len = unsafe { GetWindowTextW(window, &mut title) }.max(0) as usize;
        if process_id == search.process_id
            && String::from_utf16_lossy(&title[..title_len]) == APP_NAME
        {
            search.window = window;
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut search = Search {
        process_id: std::process::id(),
        window: HWND::default(),
    };
    let _ = unsafe {
        EnumWindows(
            Some(visit),
            LPARAM((&mut search as *mut Search).cast::<()>() as isize),
        )
    };
    if search.window.is_invalid() {
        None
    } else {
        Some(search.window)
    }
}

#[cfg(windows)]
fn restore_window(raw: isize) {
    let window = if raw == 0 {
        existing_window()
    } else {
        Some(windows::Win32::Foundation::HWND(
            raw as *mut std::ffi::c_void,
        ))
    };
    if let Some(window) = window {
        restore_window_raw(window);
    }
}

#[cfg(windows)]
fn restore_window_raw(window: windows::Win32::Foundation::HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetForegroundWindow, ShowWindowAsync, SW_RESTORE,
    };
    unsafe {
        let _ = ShowWindowAsync(window, SW_RESTORE);
        let _ = SetForegroundWindow(window);
    }
}

#[cfg(windows)]
fn hide_window(window: windows::Win32::Foundation::HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindowAsync, SW_HIDE};
    unsafe {
        let _ = ShowWindowAsync(window, SW_HIDE);
    }
}

#[cfg(windows)]
fn post_hidden_window_redraw(raw: isize) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_PAINT};
    let window = if raw == 0 {
        existing_window()
    } else {
        Some(windows::Win32::Foundation::HWND(
            raw as *mut std::ffi::c_void,
        ))
    };
    if let Some(window) = window {
        // eframe's repaint event first switches winit to ControlFlow::Poll and
        // then asks for WM_PAINT. An invisible HWND may never receive that
        // generated paint, leaving Poll latched. Posting the one paint we need
        // runs App::update without installing an eframe repaint deadline.
        unsafe {
            if let Err(error) = PostMessageW(Some(window), WM_PAINT, WPARAM(0), LPARAM(0)) {
                eprintln!("ACDF hidden-window wake failed: {error}");
            }
        }
    }
}

pub struct TrayController {
    #[allow(dead_code)]
    tray: Option<TrayIcon>,
    tray_show: MenuItem,
    pub tray_silent: CheckMenuItem,
    tray_quit: MenuItem,
    pub events: Receiver<TrayCommand>,
    tx: Sender<TrayCommand>,
    pub wake: Arc<TrayWake>,
    silent_pending: Arc<Mutex<Option<bool>>>,
}

fn menu_show_label() -> &'static str {
    tr!("显示 ACDF", "Show ACDF")
}

fn menu_silent_label() -> &'static str {
    tr!("静默模式", "Silent mode")
}

fn menu_quit_label() -> &'static str {
    tr!("退出", "Quit")
}

fn tray_tooltip(silent: bool) -> &'static str {
    if silent {
        tr!("ACDF · 静默模式", "ACDF · silent mode")
    } else {
        APP_NAME
    }
}

impl TrayController {
    pub fn new(ctx: Option<&egui::Context>, silent_mode: bool) -> Self {
        let tray_show = MenuItem::new(menu_show_label(), true, None);
        let tray_silent = CheckMenuItem::new(menu_silent_label(), true, silent_mode, None);
        let tray_quit = MenuItem::new(menu_quit_label(), true, None);
        let tray = match build_tray(&tray_show, &tray_silent, &tray_quit, silent_mode) {
            Ok(tray) => Some(tray),
            Err(error) => {
                eprintln!("ACDF tray initialization failed: {error}");
                None
            }
        };
        let (tx, events) = mpsc::channel();
        let wake = TrayWake::new();
        let silent_pending = Arc::new(Mutex::new(None));
        if let Some(ctx) = ctx {
            wake.attach_context(ctx);
        }

        let show_id = tray_show.id().clone();
        let silent_id = tray_silent.id().clone();
        let quit_id = tray_quit.id().clone();
        let menu_tx = tx.clone();
        let menu_wake = Arc::clone(&wake);
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let command = if event.id == show_id {
                Some(TrayCommand::Show)
            } else if event.id == silent_id {
                Some(TrayCommand::ToggleSilent)
            } else if event.id == quit_id {
                Some(TrayCommand::Quit)
            } else {
                None
            };
            if let Some(command) = command {
                let show = matches!(&command, TrayCommand::Show);
                let _ = menu_tx.send(command);
                if show {
                    menu_wake.show();
                } else {
                    menu_wake.wake();
                }
            }
        }));

        let icon_tx = tx.clone();
        let icon_wake = Arc::clone(&wake);
        let icon_id = tray.as_ref().map(|tray| tray.id().clone());
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if icon_id.as_ref() != Some(event.id()) {
                return;
            }
            let show = matches!(
                event,
                TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                }
            );
            if show {
                let _ = icon_tx.send(TrayCommand::Show);
                icon_wake.show();
            }
        }));

        Self {
            tray,
            tray_show,
            tray_silent,
            tray_quit,
            events,
            tx,
            wake,
            silent_pending,
        }
    }

    pub fn start_external_show_listener(&self) {
        start_external_show_listener(self.tx.clone(), Arc::clone(&self.wake));
    }

    /// Remember the real main-window HWND once eframe has created it, so every
    /// later Show can force native visibility even while egui has not painted
    /// its first frame yet.
    pub fn attach_native_window(&self) {
        self.wake.attach_native_window();
    }

    pub fn available(&self) -> bool {
        self.tray.is_some()
    }

    pub fn hide_window(&self) {
        #[cfg(windows)]
        {
            let window = existing_window();
            let raw = window.map(|window| window.0 as isize).unwrap_or(0);
            self.wake.hide(raw);
            if let Some(window) = window {
                hide_window(window);
            }
        }
        #[cfg(not(windows))]
        self.wake.hide(0);
    }

    pub fn schedule_visible_repaint(&self, delay: Duration) {
        self.wake.schedule_visible_repaint(delay);
    }

    /// Reflect silent mode in the menu check mark and in the icon itself — the
    /// icon is the only cue visible without opening the menu.
    ///
    /// The menu labels are re-applied here too: the language can change while
    /// the tray already exists, and this runs on every language switch.
    pub fn set_silent(&self, silent: bool) {
        self.tray_show.set_text(menu_show_label());
        self.tray_silent.set_text(menu_silent_label());
        self.tray_quit.set_text(menu_quit_label());
        self.tray_silent.set_checked(silent);
        if let Some(tray) = &self.tray {
            if let Err(error) = tray.set_tooltip(Some(tray_tooltip(silent))) {
                eprintln!("ACDF tray tooltip update failed: {error}");
            }
            if let Some(icon) = make_tray_icon(silent) {
                if let Err(error) = tray.set_icon(Some(icon)) {
                    eprintln!("ACDF tray icon update failed: {error}");
                }
            }
        }
    }

    pub fn set_silent_enabled(&self, enabled: bool) {
        self.tray_silent.set_enabled(enabled);
    }

    pub fn pending_silent(&self) -> Option<bool> {
        self.silent_pending.lock().ok().and_then(|pending| *pending)
    }

    pub fn begin_silent_persist(&self, desired: bool) {
        let Ok(mut pending) = self.silent_pending.lock() else {
            self.set_silent(!desired);
            self.set_silent_enabled(true);
            return;
        };
        if let Some(pending) = *pending {
            self.set_silent(pending);
            return;
        }
        *pending = Some(desired);
        drop(pending);

        self.set_silent(desired);
        self.set_silent_enabled(false);
        let tx = self.tx.clone();
        let wake = Arc::clone(&self.wake);
        thread::spawn(move || {
            let result = persist_silent_mode(desired).map(|_| ());
            let _ = tx.send(TrayCommand::SilentPersisted { desired, result });
            wake.wake();
        });
    }

    pub fn finish_silent_persist(&self, desired: bool, succeeded: bool) {
        if let Ok(mut pending) = self.silent_pending.lock() {
            if *pending == Some(desired) {
                *pending = None;
            }
        }
        self.set_silent_enabled(true);
        self.set_silent(if succeeded { desired } else { !desired });
    }
}

#[cfg(windows)]
pub struct GuiInstanceGuard {
    mutex: windows::Win32::Foundation::HANDLE,
    show_event: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for GuiInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.show_event);
            let _ = windows::Win32::Foundation::CloseHandle(self.mutex);
        }
    }
}

#[cfg(not(windows))]
pub struct GuiInstanceGuard;

pub fn claim_gui_instance() -> Result<Option<GuiInstanceGuard>, String> {
    #[cfg(windows)]
    {
        use windows::core::w;
        use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::{CreateEventW, CreateMutexW};
        let mutex = unsafe { CreateMutexW(None, false, w!("Local\\ACDF.Gui")) }
            .map_err(|e| format!("create GUI mutex: {e}"))?;
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            let _ = signal_external_show();
            unsafe {
                let _ = CloseHandle(mutex);
            }
            return Ok(None);
        }
        let show_event =
            match unsafe { CreateEventW(None, false, false, w!("Local\\ACDF.Gui.Show")) } {
                Ok(event) => event,
                Err(error) => {
                    unsafe {
                        let _ = CloseHandle(mutex);
                    }
                    return Err(format!("create GUI show event: {error}"));
                }
            };
        return Ok(Some(GuiInstanceGuard { mutex, show_event }));
    }
    #[cfg(not(windows))]
    {
        Ok(Some(GuiInstanceGuard))
    }
}

#[cfg(windows)]
fn signal_external_show() -> windows::core::Result<()> {
    use windows::core::w;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
    let mut last_error = None;
    for _ in 0..40 {
        match unsafe { OpenEventW(EVENT_MODIFY_STATE, false, w!("Local\\ACDF.Gui.Show")) } {
            Ok(event) => {
                let result = unsafe { SetEvent(event) };
                unsafe {
                    let _ = CloseHandle(event);
                }
                return result;
            }
            Err(error) => {
                last_error = Some(error);
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
    Err(last_error.expect("OpenEventW failed without reporting an error"))
}

fn start_external_show_listener(tx: Sender<TrayCommand>, wake: Arc<TrayWake>) {
    #[cfg(windows)]
    {
        thread::spawn(move || {
            use windows::core::w;
            use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
            use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};
            let Ok(event) =
                (unsafe { CreateEventW(None, false, false, w!("Local\\ACDF.Gui.Show")) })
            else {
                return;
            };
            loop {
                let result = unsafe { WaitForSingleObject(event, INFINITE) };
                if result != WAIT_OBJECT_0 {
                    break;
                }
                let _ = tx.send(TrayCommand::Show);
                wake.show();
            }
            unsafe {
                let _ = CloseHandle(event);
            }
        });
    }
    #[cfg(not(windows))]
    {
        let _ = (tx, wake);
    }
}

/// The same mark the nav rail and the window icon use, drawn at the size the
/// shell asks for, so the tray needs no external asset. Silent mode swaps in the
/// muted variant — grey tile, diagonal slash — which is the only state cue
/// visible without opening the menu.
fn make_tray_icon(silent: bool) -> Option<Icon> {
    let size = shell_icon_px();
    let mark = if silent {
        acdf_mark::Mark::Muted
    } else {
        acdf_mark::Mark::Normal
    };
    Icon::from_rgba(acdf_mark::rgba(size, mark), size, size).ok()
}

/// Explorer rescales whatever it is handed, so rasterise at the shell's
/// small-icon metric — 32 px at 200% DPI. `--tray` startup never initialises
/// winit, so this process can still be DPI-unaware and report 16; hand over 32 in
/// that case and let the shell downscale rather than stretch a 16 px bitmap
/// across a HiDPI taskbar.
fn shell_icon_px() -> u32 {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
        let metric = unsafe { GetSystemMetrics(SM_CXSMICON) };
        if metric > 0 {
            return (metric as u32).max(32);
        }
    }
    32
}

fn build_tray(
    show: &MenuItem,
    silent: &CheckMenuItem,
    quit: &MenuItem,
    silent_mode: bool,
) -> Result<TrayIcon, String> {
    let menu = Menu::new();
    let _ = menu.append(show);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(silent);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(quit);
    let icon = make_tray_icon(silent_mode).ok_or_else(|| "invalid tray icon data".to_string())?;
    let builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip(tray_tooltip(silent_mode))
        .with_title(APP_NAME);
    builder
        .with_icon(icon)
        .build()
        .map_err(|error| format!("notification-area icon: {error}"))
}

/// Hidden startup runs only the native notification-area message pump. The
/// eframe window and graphics context are created only after Show is requested.
pub fn run_tray_bootstrap(tray: TrayController) -> Option<TrayController> {
    #[cfg(windows)]
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, TranslateMessage,
    };

    loop {
        loop {
            match tray.events.try_recv() {
                Ok(TrayCommand::Show) => return Some(tray),
                Ok(TrayCommand::Quit) => return None,
                Ok(TrayCommand::ToggleSilent) => {
                    let desired = tray.tray_silent.is_checked();
                    tray.begin_silent_persist(desired);
                }
                Ok(TrayCommand::SilentPersisted { desired, result }) => {
                    tray.finish_silent_persist(desired, result.is_ok());
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Some(tray),
            }
        }

        #[cfg(windows)]
        {
            use windows::Win32::UI::WindowsAndMessaging::MSG;
            let mut message = MSG::default();
            let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
            if result.0 < 0 {
                return Some(tray);
            }
            if result.0 == 0 {
                return None;
            }
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        #[cfg(not(windows))]
        thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::{HIDDEN_REPAINT_DRAIN_DELAYS, SHOW_WATCHDOG_DELAY, TRAY_WAKE_MESSAGE};
    use std::time::Duration;

    #[test]
    fn wake_message_stays_in_wm_app_range() {
        assert!((0x8000..=0xBFFF).contains(&TRAY_WAKE_MESSAGE));
    }

    #[test]
    fn hidden_repaint_drain_is_bounded() {
        assert_eq!(HIDDEN_REPAINT_DRAIN_DELAYS.len(), 2);
        assert!(HIDDEN_REPAINT_DRAIN_DELAYS.windows(2).all(|w| w[0] < w[1]));
        assert!(HIDDEN_REPAINT_DRAIN_DELAYS[1] <= std::time::Duration::from_secs(2));
    }

    #[test]
    fn show_watchdog_outlives_a_normal_first_paint() {
        // A cold start paints in well under a second; the watchdog must not
        // second-guess a healthy startup, only a stalled one.
        assert!(SHOW_WATCHDOG_DELAY >= Duration::from_secs(2));
        assert!(SHOW_WATCHDOG_DELAY <= Duration::from_secs(5));
    }
}
