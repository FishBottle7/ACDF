//! Notification-area icon, its menu, the single-instance guard, and the
//! message pump used by `--tray` startup before any window exists.

use disk_watch_core::APP_NAME;
use eframe::egui;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::ipc::persist_silent_mode;

#[derive(Debug, Clone, Copy)]
pub enum TrayCommand {
    Show,
    ToggleSilent,
    Quit,
}

/// Wakes either the bootstrap message pump or eframe after a tray/external
/// activation. The context is attached only after the native window exists.
pub struct TrayWake {
    thread_id: u32,
    ctx: Mutex<Option<egui::Context>>,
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
        Arc::new(Self {
            thread_id,
            ctx: Mutex::new(None),
        })
    }

    pub fn attach_context(&self, ctx: &egui::Context) {
        if let Ok(mut slot) = self.ctx.lock() {
            *slot = Some(ctx.clone());
        }
    }

    fn wake(&self) {
        #[cfg(windows)]
        unsafe {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
            // WM_APP is intentionally used so the wake-up cannot collide with
            // ordinary keyboard/mouse messages consumed by winit.
            let _ = PostThreadMessageW(self.thread_id, 0x8000 + 0x4ACD, WPARAM(0), LPARAM(0));
        }
        if let Ok(slot) = self.ctx.lock() {
            if let Some(ctx) = slot.as_ref() {
                ctx.request_repaint();
            }
        }
    }

    fn show(&self) {
        #[cfg(windows)]
        restore_existing_window();
        self.wake();
    }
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
fn restore_existing_window() {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetForegroundWindow, ShowWindowAsync, SW_RESTORE,
    };
    if let Some(window) = existing_window() {
        unsafe {
            let _ = ShowWindowAsync(window, SW_RESTORE);
            let _ = SetForegroundWindow(window);
        }
    }
}

#[cfg(windows)]
fn hide_existing_window() {
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindowAsync, SW_HIDE};
    if let Some(window) = existing_window() {
        unsafe {
            let _ = ShowWindowAsync(window, SW_HIDE);
        }
    }
}

pub struct TrayController {
    #[allow(dead_code)]
    tray: Option<TrayIcon>,
    #[allow(dead_code)]
    tray_show: MenuItem,
    pub tray_silent: CheckMenuItem,
    #[allow(dead_code)]
    tray_quit: MenuItem,
    pub events: Receiver<TrayCommand>,
    tx: Sender<TrayCommand>,
    pub wake: Arc<TrayWake>,
}

impl TrayController {
    pub fn new(ctx: Option<&egui::Context>, silent_mode: bool) -> Self {
        let tray_show = MenuItem::new("显示 ACDF", true, None);
        let tray_silent = CheckMenuItem::new("静默模式", true, silent_mode, None);
        let tray_quit = MenuItem::new("退出", true, None);
        let tray = build_tray(&tray_show, &tray_silent, &tray_quit, silent_mode).ok();
        let (tx, events) = mpsc::channel();
        let wake = TrayWake::new();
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
                let _ = menu_tx.send(command);
                if matches!(command, TrayCommand::Show) {
                    menu_wake.show();
                } else {
                    menu_wake.wake();
                }
            }
        }));

        let icon_tx = tx.clone();
        let icon_wake = Arc::clone(&wake);
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            let show = matches!(
                event,
                TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick {
                    button: tray_icon::MouseButton::Left,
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
        }
    }

    pub fn start_external_show_listener(&self) {
        start_external_show_listener(self.tx.clone(), Arc::clone(&self.wake));
    }

    pub fn available(&self) -> bool {
        self.tray.is_some()
    }

    pub fn hide_window(&self) {
        #[cfg(windows)]
        hide_existing_window();
    }

    /// Reflect silent mode in the menu check mark and in the icon itself — the
    /// icon is the only cue visible without opening the menu.
    pub fn set_silent(&self, silent: bool) {
        self.tray_silent.set_checked(silent);
        if let Some(tray) = &self.tray {
            let _ = tray.set_tooltip(Some(if silent {
                "ACDF · 静默模式"
            } else {
                APP_NAME
            }));
            if let Some(icon) = make_tray_icon(silent) {
                let _ = tray.set_icon(Some(icon));
            }
        }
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
    let mut builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip(if silent_mode {
            "ACDF · 静默模式"
        } else {
            APP_NAME
        })
        .with_title(APP_NAME);
    if let Some(icon) = make_tray_icon(silent_mode) {
        builder = builder.with_icon(icon);
    }
    builder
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
                    match persist_silent_mode(desired) {
                        Ok(_) => tray.set_silent(desired),
                        Err(_) => tray.set_silent(!desired),
                    }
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
