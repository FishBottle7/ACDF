//! ACDF GUI — a light, minimal monitoring console for the ACDF daemon.
//!
//! Layout: a navigation rail on the left, one page at a time on the right.
//! Closing the window hides to the notification area; only Quit in the tray
//! actually terminates the process.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod alerts;
mod app;
mod fmt;
mod ipc;
mod pages;
mod sysenv;
mod theme;
mod tray;
mod ui;

use disk_watch_core::{i18n, Config, APP_NAME};
use eframe::egui;

use app::App;
use tray::{claim_gui_instance, run_tray_bootstrap, TrayController};

/// Source resolution for the window icon; eframe rescales it for the title bar
/// and the taskbar, so it has to be at least as large as the biggest slot.
const WINDOW_ICON_PX: u32 = 256;

fn run_gui(tray: Option<TrayController>) -> eframe::Result<()> {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1160.0, 780.0])
            .with_min_inner_size([980.0, 620.0])
            .with_title(APP_NAME)
            // Without this eframe hands the window its own egui logo, so the
            // title bar, Alt-Tab and the taskbar all showed a stranger's "e".
            // eframe downscales this one per icon slot, so give it the big mark.
            .with_icon(egui::IconData {
                rgba: acdf_mark::rgba(WINDOW_ICON_PX, acdf_mark::Mark::Normal),
                width: WINDOW_ICON_PX,
                height: WINDOW_ICON_PX,
            }),
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        opts,
        Box::new(move |cc| {
            let app = App::new(&cc.egui_ctx, tray);
            // Fonts follow the language App::new just applied.
            theme::setup_fonts(&cc.egui_ctx);
            theme::apply_theme(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
}

fn main() -> eframe::Result<()> {
    let start_hidden = std::env::args_os().skip(1).any(|arg| {
        let arg = arg.to_string_lossy();
        arg.eq_ignore_ascii_case("--tray") || arg.eq_ignore_ascii_case("--background")
    });
    let _instance = match claim_gui_instance() {
        Ok(Some(guard)) => Some(guard),
        Ok(None) => return Ok(()),
        Err(error) => {
            // A singleton failure must not make the normal GUI inaccessible.
            eprintln!("{error}");
            None
        }
    };

    if start_hidden {
        let cfg = Config::load().unwrap_or_default();
        // The tray menu exists before any window does, so the language has to
        // be in place already.
        i18n::set_lang(cfg.language);
        let tray = TrayController::new(None, cfg.silent_mode);
        if tray.available() {
            tray.start_external_show_listener();
            return match run_tray_bootstrap(tray) {
                Some(tray) => run_gui(Some(tray)),
                None => Ok(()),
            };
        }
        eprintln!("ACDF tray initialization failed; hidden startup will not open the GUI");
        return Ok(());
    }
    run_gui(None)
}
