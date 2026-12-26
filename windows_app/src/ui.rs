use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{
    Align, Color32, Frame, Layout, Margin, RichText, Rounding, Sense, Stroke, Ui, Vec2,
    ViewportCommand,
};

use crate::collector::{open_task_manager, CollectorCmd, CollectorHandle, FreeResult};
use crate::i18n::{set_language, system_language_name, tr, trf, LANGUAGES};
use crate::model::{
    format_bytes_human, format_gib, format_tokens, Config, ModelInfo, RuntimeInfo, Snapshot,
    APP_VERSION,
};
use crate::tray::{AppTray, TrayAction, TrayVisualState};
use crate::tray_autostart::{has_run_entry, is_autostart_enabled, poll_show_requested, set_autostart_enabled, start_instance_wakeup_thread};

const RUN_VALUE: &str = "Maprisma LLM Monitor";

const BG: Color32 = Color32::from_rgb(17, 17, 19);
const SURFACE: Color32 = Color32::from_rgb(24, 24, 28);
const TRACK: Color32 = Color32::from_rgb(44, 44, 50);
const TEXT_PRI: Color32 = Color32::from_rgb(232, 232, 236);
const TEXT_DIM: Color32 = Color32::from_rgb(142, 144, 152);
const TEXT_MUTED: Color32 = Color32::from_rgb(106, 108, 116);
const COL_LLM: Color32 = Color32::from_rgb(232, 148, 72);
const COL_CTX_LOW: Color32 = Color32::from_rgb(112, 204, 118);
const COL_CTX_MID: Color32 = Color32::from_rgb(232, 192, 82);
const COL_CTX_HIGH: Color32 = Color32::from_rgb(232, 102, 76);
const COL_OUT: Color32 = Color32::from_rgb(138, 206, 106);
const COL_OTHER: Color32 = Color32::from_rgb(110, 112, 118);
const COL_LOAD: Color32 = Color32::from_rgb(148, 150, 158);
const COL_WARN: Color32 = Color32::from_rgb(238, 176, 72);

pub struct LlmMonitorApp {
    config: Config,
    shared: Arc<Mutex<Option<Snapshot>>>,
    collector: CollectorHandle,
    tray: Option<AppTray>,
    show_settings: bool,
    window_visible: bool,
    hide_pending_frames: u8,
    allow_close: bool,
    quit_flag: Arc<AtomicBool>,
    autostart_in_tray: bool,
    tray_error: Option<String>,
    banner: Option<(String, String, Instant)>,
}

impl LlmMonitorApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        mut config: Config,
        shared: Arc<Mutex<Option<Snapshot>>>,
        collector: CollectorHandle,
        start_in_tray: bool,
    ) -> Self {
        apply_visuals(&cc.egui_ctx, &config);
        enable_dark_titlebar(cc);

        let quit_flag = Arc::new(AtomicBool::new(false));
        #[cfg(windows)]
        let hwnd: isize = {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            cc.window_handle()
                .ok()
                .and_then(|h| match h.as_raw() {
                    RawWindowHandle::Win32(w) => Some(w.hwnd.get() as isize),
                    _ => None,
                })
                .unwrap_or(0)
        };
        #[cfg(not(windows))]
        let hwnd: isize = 0;

        let tx_bg = collector.tx.clone();
        let bg_dispatch: Arc<dyn Fn(TrayAction) + Send + Sync> = Arc::new(move |act| match act {
            TrayAction::FreeGpu => {
                let _ = tx_bg.send(CollectorCmd::FreeGpu);
            }
            TrayAction::OpenTaskManager => open_task_manager(),
            _ => {}
        });
        AppTray::register_window(hwnd, cc.egui_ctx.clone(), Arc::clone(&quit_flag), bg_dispatch);
        start_instance_wakeup_thread(hwnd, cc.egui_ctx.clone());

        let autostart_in_tray = is_autostart_enabled(RUN_VALUE);
        if autostart_in_tray && !config.permanent_tray {
            config.permanent_tray = true;
            let _ = config.save();
        }
        let tray = if config.permanent_tray || start_in_tray {
            AppTray::new()
        } else {
            None
        };
        let window_visible = !(start_in_tray && tray.is_some());
        if !window_visible {
            let _ = collector.tx.send(CollectorCmd::SetWindowVisible(false));
        } else if start_in_tray {
            cc.egui_ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        }
        Self {
            config,
            shared,
            collector,
            tray,
            show_settings: false,
            window_visible,
            hide_pending_frames: if window_visible { 0 } else { 2 },
            allow_close: false,
            quit_flag,
            autostart_in_tray,
            tray_error: None,
            banner: None,
        }
    }

    fn accent(&self) -> Color32 {
        match self.config.skin.as_str() {
            "synthwave" => Color32::from_rgb(232, 92, 188),
            "cozy" => Color32::from_rgb(218, 154, 96),
            "terminal" => Color32::from_rgb(88, 212, 128),
            "disco" => Color32::from_rgb(116, 148, 246),
            "zen" => Color32::from_rgb(122, 182, 176),
            _ => COL_LLM,
        }
    }

    fn save_config(&mut self, ctx: &egui::Context) {
        set_language(&self.config.language);
        apply_visuals(ctx, &self.config);
        if let Some(ref mut tray) = self.tray {
            tray.refresh_labels();
        }
        let _ = self
            .collector
            .tx
            .send(CollectorCmd::UpdateConfig(self.config.clone()));
        if self.config.save().is_err() {
            self.banner = Some((
                tr("Settings"),
                tr("Could not save the setting."),
                Instant::now() + Duration::from_secs(6),
            ));
        }
    }

    fn handle_free_result(&mut self, res: FreeResult) {
        let (title, body) = if !res.failed.is_empty() {
            let mut b = trf("Could not stop: {0}.", &[&res.failed.join(", ")]);
            if !res.freed.is_empty() {
                b.push(' ');
                b.push_str(&trf("Stopped: {0}.", &[&res.freed.join(", ")]));
            }
            (tr("GPU memory not fully freed"), b)
        } else if !res.freed.is_empty() {
            (
                tr("GPU memory freed"),
                trf("Stopped: {0}.", &[&res.freed.join(", ")]),
            )
        } else {
            (
                tr("Nothing to free"),
                tr("No local model loaded"),
            )
        };
        self.banner = Some((title, body, Instant::now() + Duration::from_secs(6)));
    }

    fn handle_tray(&mut self, ctx: &egui::Context, snap: Option<&Snapshot>) {
        let actions = self
            .tray
            .as_ref()
            .map(|t| t.poll_actions())
            .unwrap_or_default();
        for action in actions {
            match action {
                TrayAction::OpenWindow => {
                    self.hide_pending_frames = 0;
                    self.window_visible = true;
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    let _ = self.collector.tx.send(CollectorCmd::SetWindowVisible(true));
                }
                TrayAction::ToggleWindow => {
                    self.hide_pending_frames = 0;
                    self.window_visible = !self.window_visible;
                    if self.window_visible {
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                        ctx.send_viewport_cmd(ViewportCommand::Focus);
                    } else {
                        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
                    }
                    let _ = self
                        .collector
                        .tx
                        .send(CollectorCmd::SetWindowVisible(self.window_visible));
                }
                TrayAction::FreeGpu => {
                    let _ = self.collector.tx.send(CollectorCmd::FreeGpu);
                }
                TrayAction::OpenTaskManager => open_task_manager(),
                TrayAction::Quit => {
                    self.allow_close = true;
                    self.quit_flag.store(true, Ordering::SeqCst);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }

        if let (Some(ref mut tray), Some(s)) = (&mut self.tray, snap) {
            let (state, tip) = if !s.active {
                (TrayVisualState::Idle, tr("No local model loaded"))
            } else {
                let ctx_pct = s
                    .primary
                    .as_ref()
                    .and_then(|p| pct(p.model.context_used, p.model.context_total));
                let st = if s.busy {
                    TrayVisualState::Busy
                } else {
                    match ctx_pct.unwrap_or(0) {
                        0..=59 => TrayVisualState::ActiveLow,
                        60..=84 => TrayVisualState::ActiveMid,
                        _ => TrayVisualState::ActiveHigh,
                    }
                };
                let mut text = format!("Maprisma LLM Monitor — {} GiB", format_gib(s.llm_vram));
                if let Some(p) = ctx_pct {
                    text.push_str(&format!(" · {}", trf("{0} ctx", &[&format!("{p}%")])));
                }
                if s.busy {
                    text.push_str(&format!(" · {}", tr("generating")));
                }
                (st, text)
            };
            tray.update(state, &tip);
        }
    }
}

impl eframe::App for LlmMonitorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let snap = self.shared.lock().ok().and_then(|g| g.clone());
        self.handle_tray(ctx, snap.as_ref());

        if poll_show_requested() {
            self.hide_pending_frames = 0;
            self.window_visible = true;
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            let _ = self.collector.tx.send(CollectorCmd::SetWindowVisible(true));
        }

        if self.hide_pending_frames > 0 {
            self.hide_pending_frames -= 1;
            if !self.window_visible {
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
                if self.hide_pending_frames > 0 {
                    ctx.request_repaint();
                }
            }
        }

        if ctx.input(|i| i.viewport().close_requested())
            && !self.allow_close
            && !self.quit_flag.load(Ordering::SeqCst)
            && self.config.permanent_tray
            && self.tray.is_some()
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.window_visible = false;
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            let _ = self
                .collector
                .tx
                .send(CollectorCmd::SetWindowVisible(false));
        }

        while let Ok(res) = self.collector.free_rx.try_recv() {
            self.handle_free_result(res);
        }
        if let Some((_, _, until)) = &self.banner {
            if Instant::now() >= *until {
                self.banner = None;
            }
        }

        // Keep tray events responsive even when hidden.
        ctx.request_repaint_after(Duration::from_millis(250));

        let accent = self.accent();
        let radius = self.config.card_radius();

        egui::CentralPanel::default()
            .frame(
                Frame::none()
                    .fill(BG)
                    .inner_margin(Margin::same(16.0)),
            )
            .show(ctx, |ui| {
                self.draw_header(ui, snap.as_ref(), accent);
                ui.add_space(10.0);

                if let Some((ref title, ref body, _)) = self.banner {
                    Frame::none()
                        .fill(SURFACE)
                        .stroke(Stroke::new(1.0_f32, accent.linear_multiply(0.7)))
                        .rounding(Rounding::same(radius.min(8.0)))
                        .inner_margin(Margin::symmetric(10.0, 8.0))
                        .show(ui, |ui| {
                            ui.label(RichText::new(title).strong().color(TEXT_PRI).size(12.5));
                            ui.label(RichText::new(body).color(TEXT_DIM).size(11.5));
                        });
                    ui.add_space(10.0);
                }

                if self.show_settings {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            self.draw_settings(ui, ctx, radius);
                        });
                } else {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            match snap.as_ref() {
                                None => {
                                    ui.add_space(40.0);
                                    ui.vertical_centered(|ui| {
                                        ui.label(
                                            RichText::new(tr("Waiting for the collector…"))
                                                .color(TEXT_DIM),
                                        );
                                    });
                                }
                                Some(s) => self.draw_dashboard(ui, s, accent, radius),
                            }
                        });
                }
            });
    }
}

impl LlmMonitorApp {
    fn draw_header(&mut self, ui: &mut Ui, snap: Option<&Snapshot>, accent: Color32) {
        ui.horizontal(|ui| {
            let active = snap.map(|s| s.active).unwrap_or(false);
            let busy = snap.map(|s| s.busy).unwrap_or(false);
            draw_chip_badge(ui, if active { accent } else { TEXT_MUTED });
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("LLM Monitor")
                        .color(TEXT_PRI)
                        .size(16.0)
                        .strong(),
                );
                let subtitle = if let Some(p) = snap.and_then(|s| s.primary.as_ref()) {
                    format!(
                        "{}  ·  {}",
                        p.runtime_name.to_uppercase(),
                        p.model.name.to_uppercase()
                    )
                } else {
                    tr("No local model loaded")
                };
                ui.label(RichText::new(subtitle).color(TEXT_DIM).size(11.0));
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let gear_label = if self.show_settings { "←" } else { "⚙" };
                let gear = ui
                    .add(
                        egui::Button::new(RichText::new(gear_label).size(14.0).color(TEXT_PRI))
                            .fill(SURFACE)
                            .stroke(Stroke::new(1.0_f32, TRACK))
                            .min_size(Vec2::new(28.0, 26.0)),
                    )
                    .on_hover_text(if self.show_settings {
                        tr("Back")
                    } else {
                        tr("Settings")
                    });
                if gear.clicked() {
                    self.show_settings = !self.show_settings;
                }

                if !self.show_settings {
                    let (pill_text, pill_col) = if busy {
                        (tr("generating"), accent)
                    } else if active {
                        (tr("idle"), COL_CTX_LOW)
                    } else {
                        (tr("idle"), TEXT_MUTED)
                    };
                    Frame::none()
                        .fill(SURFACE)
                        .stroke(Stroke::new(1.0_f32, pill_col.linear_multiply(0.6)))
                        .rounding(Rounding::same(4.0))
                        .inner_margin(Margin::symmetric(8.0, 3.0))
                        .show(ui, |ui| {
                            ui.label(RichText::new(pill_text).color(pill_col).size(11.5));
                        });
                }
            });
        });
    }

    fn draw_dashboard(&self, ui: &mut Ui, s: &Snapshot, accent: Color32, radius: f32) {
        // --- GPU MEMORY ---
        section_heading(ui, &tr("GPU memory"));
        if let Some(ref gpu) = s.gpu {
            let used_s = format_gib(gpu.vram_used);
            let total_s = format_gib(gpu.vram_total);
            let free_s = format_gib(gpu.vram_free());
            lr_row(
                ui,
                RichText::new(trf("{0} of {1} GiB in use", &[&used_s, &total_s]))
                    .color(TEXT_PRI)
                    .strong()
                    .size(13.0),
                RichText::new(trf("{0} GiB free", &[&free_s]))
                    .color(TEXT_DIM)
                    .size(11.5),
            );
            ui.add_space(5.0);
            let total_f = gpu.vram_total.max(1) as f32;
            let llm_frac = (s.llm_vram as f32 / total_f).clamp(0.0, 1.0);
            let other_frac = (s.other_vram as f32 / total_f).clamp(0.0, 1.0 - llm_frac);
            segmented_bar(ui, 10.0, &[(llm_frac, accent), (other_frac, COL_OTHER)]);
            ui.add_space(8.0);

            legend_row(
                ui,
                accent,
                &tr("LLM models"),
                &format!("{} GiB", format_gib(s.llm_vram)),
                None,
            );

            if let Some(ref p) = s.primary {
                let m = &p.model;
                if let Some(ctx_total) = m.context_total {
                    let ctx_used = m.context_used.unwrap_or(0);
                    let p_val = pct(Some(ctx_used), Some(ctx_total)).unwrap_or(0);
                    let col = ctx_color(p_val);
                    let right = match (m.context_vram_used, m.context_vram) {
                        (Some(u), Some(t)) => {
                            format!("≈ {} of {}", format_bytes_human(u), format_bytes_human(t))
                        }
                        (_, Some(t)) => format!("≈ {}", format_bytes_human(t)),
                        _ => format!("{p_val}%"),
                    };
                    let sub = trf(
                        "{0} / {1} tokens ({2}%)",
                        &[
                            &format_tokens(ctx_used),
                            &format_tokens(ctx_total),
                            &p_val.to_string(),
                        ],
                    );
                    legend_row(ui, col, &tr("Context buffer"), &right, Some(&sub));
                    if m.context_used.is_some() {
                        thin_bar(ui, 4.0, p_val as f32 / 100.0, col);
                        ui.add_space(4.0);
                    }
                }
                if let (Some(out_used), Some(out_total)) = (m.output_used, m.output_total) {
                    let p_val = pct(Some(out_used), Some(out_total)).unwrap_or(0);
                    let key = if m.generating {
                        "generating {0} / {1} tokens ({2}%)"
                    } else {
                        "last reply {0} / {1} tokens ({2}%)"
                    };
                    let sub = trf(
                        key,
                        &[
                            &format_tokens(out_used),
                            &format_tokens(out_total),
                            &p_val.to_string(),
                        ],
                    );
                    let right = m
                        .output_vram
                        .map(|b| format!("≈ {}", format_bytes_human(b)))
                        .unwrap_or_else(|| format!("{p_val}%"));
                    legend_row(ui, COL_OUT, &tr("Output buffer"), &right, Some(&sub));
                    thin_bar(ui, 4.0, p_val as f32 / 100.0, COL_OUT);
                    ui.add_space(4.0);
                }
            }

            let apps_sub = if s.other_apps.is_empty() {
                None
            } else {
                Some(
                    s.other_apps
                        .iter()
                        .map(|a| format!("{} {}", a.name, format_gib(a.vram)))
                        .collect::<Vec<_>>()
                        .join("  ·  "),
                )
            };
            legend_row(
                ui,
                COL_OTHER,
                &tr("Desktop & apps"),
                &format!("{} GiB", format_gib(s.other_vram)),
                apps_sub.as_deref(),
            );
            legend_row_outline(ui, &tr("Free"), &format!("{free_s} GiB"));

            if s.llm_spilled > 0 {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(trf(
                        "⚠ {0} GiB of model memory does not fit in VRAM and was moved to system RAM. Generation is much slower; unload other models or free GPU memory.",
                        &[&format_gib(s.llm_spilled)],
                    ))
                    .color(COL_WARN)
                    .size(11.0),
                );
            }
        } else {
            ui.label(RichText::new("No GPU detected").color(TEXT_DIM).size(12.0));
        }

        ui.add_space(12.0);

        // --- GPU ACTIVITY ---
        section_heading(ui, &tr("GPU activity"));
        if let Some(ref gpu) = s.gpu {
            let load = gpu.busy.unwrap_or(0);
            let mut parts = vec![format!("{load}%")];
            if let Some(t) = gpu.temp_c {
                parts.push(format!("{t:.0} °C"));
            }
            if let Some(w) = gpu.power_w {
                parts.push(format!("{w:.0} W"));
            }
            lr_row(
                ui,
                RichText::new(tr("Load")).color(TEXT_DIM).size(12.0),
                RichText::new(parts.join("  ·  ")).color(TEXT_PRI).size(12.0),
            );
            thin_bar(ui, 5.0, load as f32 / 100.0, COL_LOAD);

            if let Some(speed) = s.primary.as_ref().and_then(|p| p.model.speed.as_ref()) {
                ui.add_space(6.0);
                let left = match (speed.min, speed.avg, speed.max) {
                    (Some(mn), Some(av), Some(mx)) if !speed.since_load => {
                        format!(
                            "{}  ·  {}",
                            tr("Speed"),
                            trf(
                                "min {0}  avg {1}  max {2}",
                                &[
                                    &format!("{mn:.1}"),
                                    &format!("{av:.1}"),
                                    &format!("{mx:.1}"),
                                ],
                            )
                        )
                    }
                    (_, Some(av), _) => format!(
                        "{}  ·  {}",
                        tr("Speed"),
                        trf("avg {0} since load", &[&format!("{av:.1}")])
                    ),
                    _ => tr("Speed"),
                };
                let right = speed
                    .current
                    .map(|c| trf("{0} tok/s", &[&format!("{c:.1}")]))
                    .unwrap_or_default();
                lr_row(
                    ui,
                    RichText::new(left).color(TEXT_DIM).size(11.5),
                    RichText::new(right).color(TEXT_PRI).size(12.0),
                );
            }
        }

        ui.add_space(12.0);

        // --- SYSTEM ---
        section_heading(ui, &tr("System"));
        lr_row(
            ui,
            RichText::new(tr("CPU")).color(TEXT_DIM).size(12.0),
            RichText::new(format!("{:.0}%", s.system.cpu_pct))
                .color(TEXT_PRI)
                .size(12.0),
        );
        thin_bar(ui, 5.0, s.system.cpu_pct / 100.0, COL_LOAD);
        ui.add_space(6.0);
        let ram_frac = if s.system.ram_total > 0 {
            s.system.ram_used as f32 / s.system.ram_total as f32
        } else {
            0.0
        };
        lr_row(
            ui,
            RichText::new(tr("RAM")).color(TEXT_DIM).size(12.0),
            RichText::new(format!(
                "{} / {} GiB",
                format_gib(s.system.ram_used),
                format_gib(s.system.ram_total)
            ))
            .color(TEXT_PRI)
            .size(12.0),
        );
        thin_bar(ui, 5.0, ram_frac, COL_LOAD);

        ui.add_space(12.0);

        // --- RUNTIMES ---
        section_heading(ui, &tr("Runtimes"));
        for rt in &s.runtimes {
            draw_runtime_row(ui, rt, accent);
            ui.add_space(6.0);
        }

        ui.add_space(10.0);

        // --- FOOTER ACTIONS ---
        ui.horizontal(|ui| {
            let free_btn = ui.add(
                egui::Button::new(RichText::new(tr("Free GPU memory")).size(12.0).color(TEXT_PRI))
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0_f32, TRACK))
                    .rounding(Rounding::same(radius.min(6.0)))
                    .min_size(Vec2::new(0.0, 30.0)),
            );
            if free_btn.clicked() {
                let _ = self.collector.tx.send(CollectorCmd::FreeGpu);
            }

            let tm_btn = ui.add(
                egui::Button::new(RichText::new(tr("Open TaskManager")).size(12.0).color(TEXT_PRI))
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0_f32, TRACK))
                    .rounding(Rounding::same(radius.min(6.0)))
                    .min_size(Vec2::new(0.0, 30.0)),
            );
            if tm_btn.clicked() {
                open_task_manager();
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let ref_btn = ui
                    .add(
                        egui::Button::new(RichText::new("↻").size(13.0).color(TEXT_DIM))
                            .fill(SURFACE)
                            .stroke(Stroke::new(1.0_f32, TRACK))
                            .rounding(Rounding::same(radius.min(6.0)))
                            .min_size(Vec2::new(30.0, 30.0)),
                    )
                    .on_hover_text("Refresh");
                if ref_btn.clicked() {
                    let _ = self.collector.tx.send(CollectorCmd::RefreshNow);
                }
            });
        });

        ui.add_space(6.0);
        if let Some(ref gpu) = s.gpu {
            ui.label(
                RichText::new(format!("{}  ·  {}  ·  v{}", gpu.name, gpu.backend, APP_VERSION))
                    .color(TEXT_MUTED)
                    .size(10.0),
            );
        }
    }

    fn draw_settings(&mut self, ui: &mut Ui, ctx: &egui::Context, radius: f32) {
        let mut changed = false;

        Frame::none()
            .fill(SURFACE)
            .stroke(Stroke::new(1.0_f32, TRACK))
            .rounding(Rounding::same(radius))
            .inner_margin(Margin::same(12.0))
            .show(ui, |ui| {
                // Language
                ui.label(RichText::new(tr("Language")).strong().color(TEXT_PRI).size(12.5));
                ui.add_space(4.0);
                let current_label = if self.config.language == "system" {
                    trf("System ({0})", &[system_language_name()])
                } else {
                    LANGUAGES
                        .iter()
                        .find(|&&(c, _)| c == self.config.language)
                        .map(|&(_, n)| n.to_string())
                        .unwrap_or_else(|| "English".to_string())
                };
                egui::ComboBox::from_id_salt("lang")
                    .selected_text(current_label)
                    .show_ui(ui, |ui| {
                        let sys_lbl = trf("System ({0})", &[system_language_name()]);
                        if ui
                            .selectable_value(&mut self.config.language, "system".to_string(), sys_lbl)
                            .changed()
                        {
                            changed = true;
                        }
                        for &(code, name) in LANGUAGES {
                            if ui
                                .selectable_value(&mut self.config.language, code.to_string(), name)
                                .changed()
                            {
                                changed = true;
                            }
                        }
                    });

                ui.add_space(12.0);

                // Refresh interval
                ui.label(
                    RichText::new(tr("Refresh interval"))
                        .strong()
                        .color(TEXT_PRI)
                        .size(12.5),
                );
                ui.label(
                    RichText::new(tr("How often the tray and panel update GPU, CPU, RAM and runtime figures. While this window is open it updates every 2 s."))
                        .color(TEXT_DIM)
                        .size(11.0),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for secs in [2u64, 5, 10, 30, 60] {
                        if ui
                            .selectable_label(
                                self.config.refresh_interval == secs,
                                trf("Every {0} s", &[&secs.to_string()]),
                            )
                            .clicked()
                        {
                            self.config.refresh_interval = secs;
                            changed = true;
                        }
                    }
                });

                ui.add_space(12.0);

                // Runtime API polling
                ui.label(
                    RichText::new(tr("Runtime API"))
                        .strong()
                        .color(TEXT_PRI)
                        .size(12.5),
                );
                ui.label(
                    RichText::new(tr("How often model lists are asked from local servers (and right away when a model loads or unloads). Choose Off to stop all local HTTP requests; GPU, VRAM, CPU and RAM still update."))
                        .color(TEXT_DIM)
                        .size(11.0),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (secs, label) in [
                        (0u64, tr("Off")),
                        (30, trf("Every {0} s", &["30"])),
                        (60, trf("Every {0} min", &["1"])),
                        (120, trf("Every {0} min", &["2"])),
                        (300, trf("Every {0} min", &["5"])),
                        (600, trf("Every {0} min", &["10"])),
                    ] {
                        if ui
                            .selectable_label(self.config.api_poll_interval == secs, label)
                            .clicked()
                        {
                            self.config.api_poll_interval = secs;
                            changed = true;
                        }
                    }
                });

                ui.add_space(12.0);

                // App skin
                ui.label(RichText::new(tr("App skin")).strong().color(TEXT_PRI).size(12.5));
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for &(id, key) in &[
                        ("native", "Native"),
                        ("synthwave", "Synthwave"),
                        ("cozy", "Cozy"),
                        ("terminal", "Terminal"),
                        ("disco", "Disco"),
                        ("zen", "Zen"),
                    ] {
                        if ui
                            .selectable_label(self.config.skin == id, tr(key))
                            .clicked()
                        {
                            self.config.skin = id.to_string();
                            changed = true;
                        }
                    }
                });

                ui.add_space(12.0);
                let mut permanent_tray = self.config.permanent_tray;
                if ui.checkbox(&mut permanent_tray, tr("Permanent tray icon")).changed() {
                    self.tray_error = None;
                    if permanent_tray {
                        if self.tray.is_none() {
                            self.tray = AppTray::new();
                        }
                        if self.tray.is_some() {
                            self.config.permanent_tray = true;
                            changed = true;
                        } else {
                            self.tray_error = Some(tr("Could not update the tray setting."));
                        }
                    } else {
                        let clear_autostart = has_run_entry(RUN_VALUE);
                        if clear_autostart && set_autostart_enabled(RUN_VALUE, false).is_err() {
                            self.tray_error = Some(tr("Could not update the tray setting."));
                        } else {
                            self.autostart_in_tray = false;
                            self.config.permanent_tray = false;
                            self.tray = None;
                            changed = true;
                        }
                    }
                }
                ui.label(
                    RichText::new(tr("Keep the app icon in the system tray when the window is closed."))
                        .color(TEXT_DIM)
                        .size(11.0),
                );

                ui.add_space(6.0);
                let mut autostart = self.autostart_in_tray;
                if ui.checkbox(&mut autostart, tr("Autostart as tray icon")).changed() {
                    self.tray_error = None;
                    if autostart {
                        if self.tray.is_none() {
                            self.tray = AppTray::new();
                        }
                        if self.tray.is_none() {
                            self.tray_error = Some(tr("Could not update the tray setting."));
                        } else if set_autostart_enabled(RUN_VALUE, true).is_err() {
                            if !self.config.permanent_tray {
                                self.tray = None;
                            }
                            self.tray_error = Some(tr("Could not update the tray setting."));
                        } else {
                            self.autostart_in_tray = true;
                            if !self.config.permanent_tray {
                                self.config.permanent_tray = true;
                                changed = true;
                            }
                        }
                    } else if set_autostart_enabled(RUN_VALUE, false).is_err() {
                        self.tray_error = Some(tr("Could not update the tray setting."));
                    } else {
                        self.autostart_in_tray = false;
                    }
                }
                ui.label(
                    RichText::new(tr("Start silently in the system tray when signing in to Windows."))
                        .color(TEXT_DIM)
                        .size(11.0),
                );
                if let Some(ref err) = self.tray_error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(err).color(COL_CTX_HIGH).size(11.0));
                }
            });

        ui.add_space(10.0);
        ui.label(
            RichText::new(format!("Maprisma LLM Monitor v{APP_VERSION} (Windows)"))
                .color(TEXT_MUTED)
                .size(11.0),
        );

        if changed {
            self.save_config(ctx);
        }
    }
}

fn draw_runtime_row(ui: &mut Ui, rt: &RuntimeInfo, accent: Color32) {
    let loaded_count = rt
        .models
        .iter()
        .filter(|m| m.state == "loaded" || m.state == "loading")
        .count();
    let (dot_col, filled, status_text, status_col) = if !rt.installed && !rt.running {
        (TEXT_MUTED, false, tr("not installed"), TEXT_MUTED)
    } else if !rt.running {
        (TEXT_DIM, false, tr("stopped"), TEXT_DIM)
    } else if loaded_count == 1 {
        (accent, true, tr("1 model loaded"), accent)
    } else if loaded_count > 1 {
        (
            accent,
            true,
            trf("{0} models loaded", &[&loaded_count.to_string()]),
            accent,
        )
    } else if rt.models.iter().any(|m| m.state == "sleeping") {
        (COL_CTX_LOW, true, tr("model sleeping (GPU free)"), TEXT_DIM)
    } else {
        (TEXT_DIM, true, tr("running, no model"), TEXT_DIM)
    };

    ui.horizontal(|ui| {
        draw_dot(ui, dot_col, filled);
        ui.label(RichText::new(&rt.name).color(TEXT_PRI).strong().size(12.5));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(status_text).color(status_col).size(11.5));
        });
    });

    if rt.running {
        ui.indent(rt.id.as_str(), |ui| {
            for m in &rt.models {
                draw_model_line(ui, m);
            }
            let mut stats = vec![trf("VRAM {0} GiB", &[&format_gib(rt.vram)])];
            if let Some(cpu) = rt.cpu {
                stats.push(format!("CPU {cpu:.0}%"));
            }
            stats.push(trf("RAM {0} GiB", &[&format_gib(rt.memory)]));
            if !rt.clients.is_empty() {
                stats.push(trf("used by {0}", &[&rt.clients.join(", ")]));
            }
            ui.label(RichText::new(stats.join("  ·  ")).color(TEXT_DIM).size(11.0));
        });
    }
}

fn draw_model_line(ui: &mut Ui, m: &ModelInfo) {
    let mut name_text = m.name.clone();
    if m.state != "loaded" && !m.state.is_empty() {
        name_text.push_str(&format!(" ({})", tr(&m.state)));
    }
    ui.label(RichText::new(name_text).color(TEXT_PRI).size(11.5));
    if let Some(total) = m.context_total {
        let used = m.context_used.unwrap_or(0);
        let p = pct(Some(used), Some(total)).unwrap_or(0);
        let right = if m.context_used.is_some() {
            trf(
                "{0} / {1} tokens ({2}%)",
                &[&format_tokens(used), &format_tokens(total), &p.to_string()],
            )
        } else {
            trf("{0} ctx", &[&format_tokens(total)])
        };
        lr_row(
            ui,
            RichText::new(tr("Context")).color(TEXT_MUTED).size(10.5),
            RichText::new(right).color(TEXT_DIM).size(10.5),
        );
        if m.context_used.is_some() {
            thin_bar(ui, 3.0, p as f32 / 100.0, ctx_color(p));
        }
    }
}

fn section_heading(ui: &mut Ui, label: &str) {
    ui.label(
        RichText::new(label.to_uppercase())
            .color(TEXT_MUTED)
            .size(10.5)
            .strong(),
    );
    ui.add_space(4.0);
}

fn lr_row(ui: &mut Ui, left: RichText, right: RichText) {
    ui.horizontal(|ui| {
        ui.label(left);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(right);
        });
    });
}

fn legend_row(ui: &mut Ui, color: Color32, label: &str, right: &str, sub: Option<&str>) {
    ui.horizontal(|ui| {
        draw_swatch(ui, color, true);
        ui.label(RichText::new(label).color(TEXT_PRI).size(12.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(right).color(TEXT_PRI).size(12.0));
        });
    });
    if let Some(s) = sub {
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.label(RichText::new(s).color(TEXT_DIM).size(10.5));
        });
    }
}

fn legend_row_outline(ui: &mut Ui, label: &str, right: &str) {
    ui.horizontal(|ui| {
        draw_swatch(ui, TEXT_DIM, false);
        ui.label(RichText::new(label).color(TEXT_DIM).size(12.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(right).color(TEXT_DIM).size(12.0));
        });
    });
}

fn draw_swatch(ui: &mut Ui, color: Color32, filled: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    if filled {
        ui.painter().rect_filled(rect, 2.0, color);
    } else {
        ui.painter().rect_stroke(rect, 2.0, Stroke::new(1.0_f32, color));
    }
}

fn draw_dot(ui: &mut Ui, color: Color32, filled: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    let center = rect.center();
    if filled {
        ui.painter().circle_filled(center, 4.0, color);
    } else {
        ui.painter()
            .circle_stroke(center, 3.5, Stroke::new(1.2_f32, color));
    }
}

fn draw_chip_badge(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
    let p = ui.painter();
    let body = rect.shrink(4.0);
    p.rect_filled(body, 2.0, SURFACE);
    p.rect_stroke(body, 2.0, Stroke::new(1.6_f32, color));
    p.rect_filled(body.shrink(4.0), 1.0, color);
    for off in [-4.0, 0.0, 4.0] {
        let c = rect.center();
        p.line_segment(
            [egui::pos2(c.x + off, rect.top() + 1.0), egui::pos2(c.x + off, body.top())],
            Stroke::new(1.4_f32, color),
        );
        p.line_segment(
            [egui::pos2(c.x + off, body.bottom()), egui::pos2(c.x + off, rect.bottom() - 1.0)],
            Stroke::new(1.4_f32, color),
        );
        p.line_segment(
            [egui::pos2(rect.left() + 1.0, c.y + off), egui::pos2(body.left(), c.y + off)],
            Stroke::new(1.4_f32, color),
        );
        p.line_segment(
            [egui::pos2(body.right(), c.y + off), egui::pos2(rect.right() - 1.0, c.y + off)],
            Stroke::new(1.4_f32, color),
        );
    }
}

fn segmented_bar(ui: &mut Ui, height: f32, segs: &[(f32, Color32)]) {
    let width = ui.available_width().max(1.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let p = ui.painter();
    let r = (height / 2.0).min(3.0);
    p.rect_filled(rect, r, TRACK);
    let mut x = rect.left();
    for &(frac, col) in segs {
        let w = (frac.clamp(0.0, 1.0) * width).min(rect.right() - x);
        if w > 0.5 {
            let seg_rect = egui::Rect::from_min_size(egui::pos2(x, rect.top()), Vec2::new(w, height));
            p.rect_filled(seg_rect, r, col);
            x += w;
        }
    }
}

fn thin_bar(ui: &mut Ui, height: f32, frac: f32, color: Color32) {
    segmented_bar(ui, height, &[(frac, color)]);
}

fn pct(used: Option<u64>, total: Option<u64>) -> Option<u32> {
    let u = used?;
    let t = total?;
    if t == 0 {
        return None;
    }
    Some(((u as f64 / t as f64) * 100.0).round().clamp(0.0, 100.0) as u32)
}

fn ctx_color(p: u32) -> Color32 {
    match p {
        0..=59 => COL_CTX_LOW,
        60..=84 => COL_CTX_MID,
        _ => COL_CTX_HIGH,
    }
}

fn apply_visuals(ctx: &egui::Context, _config: &Config) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG;
    visuals.panel_fill = BG;
    visuals.faint_bg_color = SURFACE;
    visuals.extreme_bg_color = BG;
    visuals.override_text_color = Some(TEXT_PRI);
    ctx.set_visuals(visuals);
}

#[cfg(windows)]
fn enable_dark_titlebar(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    if let Ok(handle) = cc.window_handle() {
        if let RawWindowHandle::Win32(h) = handle.as_raw() {
            let hwnd = h.hwnd.get() as *mut std::ffi::c_void;
            let enabled: i32 = 1;
            unsafe {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                    &enabled as *const i32 as *const std::ffi::c_void,
                    std::mem::size_of::<i32>() as u32,
                );
            }
        }
    }
}

#[cfg(not(windows))]
fn enable_dark_titlebar(_cc: &eframe::CreationContext<'_>) {}
