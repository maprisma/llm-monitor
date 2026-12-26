#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod collector;
mod gpu_win;
mod i18n;
mod model;
mod tray;
mod tray_autostart;
#[cfg(windows)]
mod tray_theme;
mod ui;

use std::sync::{Arc, Mutex};

use egui::IconData;

use crate::collector::spawn_collector;
use crate::i18n::set_language;
use crate::model::Config;
use crate::tray::{render_chip_rgba, TrayVisualState};
use crate::ui::LlmMonitorApp;

fn main() -> eframe::Result<()> {
    #[cfg(windows)]
    tray_theme::follow_windows();
    let start_in_tray = std::env::args().any(|a| a == "--tray");
    if tray_autostart::activate_existing_instance("llm-monitor", start_in_tray) {
        return Ok(());
    }
    let config = Config::load();
    set_language(&config.language);

    let icon_rgba = render_chip_rgba(TrayVisualState::Busy);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Maprisma LLM Monitor")
            .with_inner_size([430.0, 680.0])
            .with_min_inner_size([360.0, 480.0])
            .with_visible(!start_in_tray)
            .with_icon(Arc::new(IconData {
                rgba: icon_rgba,
                width: 32,
                height: 32,
            })),
        ..Default::default()
    };

    let shared = Arc::new(Mutex::new(None));
    let shared_for_app = Arc::clone(&shared);

    eframe::run_native(
        "Maprisma LLM Monitor",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let collector = spawn_collector(
                config.clone(),
                shared,
                Box::new(move || ctx.request_repaint()),
            );
            Ok(Box::new(LlmMonitorApp::new(
                cc,
                config,
                shared_for_app,
                collector,
                start_in_tray,
            )))
        }),
    )
}
