//! Windows system tray icon and right-click context menu.

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    ToggleWindow,
    FreeGpu,
    OpenTaskManager,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayVisualState {
    Idle,
    ActiveLow,
    ActiveMid,
    ActiveHigh,
    Busy,
}

/// Renders a crisp 32x32 RGBA chip icon tinted by [state].
pub fn render_chip_rgba(state: TrayVisualState) -> Vec<u8> {
    const S: usize = 32;
    let mut px = vec![0u8; S * S * 4];
    let (r, g, b, a): (u8, u8, u8, u8) = match state {
        TrayVisualState::Idle => (150, 155, 165, 220),
        TrayVisualState::ActiveLow => (92, 200, 120, 255),
        TrayVisualState::ActiveMid => (235, 185, 72, 255),
        TrayVisualState::ActiveHigh => (235, 110, 72, 255),
        TrayVisualState::Busy => (240, 152, 74, 255),
    };
    let set = |px: &mut [u8], x: usize, y: usize, col: (u8, u8, u8, u8)| {
        if x < S && y < S {
            let i = (y * S + x) * 4;
            px[i] = col.0;
            px[i + 1] = col.1;
            px[i + 2] = col.2;
            px[i + 3] = col.3;
        }
    };
    // Pins around the chip body
    for pin in [10usize, 15, 20] {
        for d in 0..2 {
            for t in 3..7 {
                set(&mut px, pin + d, t, (r, g, b, a));
                set(&mut px, pin + d, S - 1 - t, (r, g, b, a));
                set(&mut px, t, pin + d, (r, g, b, a));
                set(&mut px, S - 1 - t, pin + d, (r, g, b, a));
            }
        }
    }
    // Outer square body (7..25)
    for y in 7..25 {
        for x in 7..25 {
            let edge = x <= 8 || x >= 23 || y <= 8 || y >= 23;
            let corner = (x == 7 || x == 24) && (y == 7 || y == 24);
            if corner {
                continue;
            }
            if edge {
                set(&mut px, x, y, (r, g, b, a));
            } else {
                set(&mut px, x, y, (28, 30, 34, 240));
            }
        }
    }
    // Inner die (12..20)
    for y in 12..20 {
        for x in 12..20 {
            let col = if state == TrayVisualState::Idle {
                (110, 115, 125, 180)
            } else {
                (r, g, b, 255)
            };
            set(&mut px, x, y, col);
        }
    }
    px
}

#[cfg(not(windows))]
pub struct AppTray;

#[cfg(not(windows))]
impl AppTray {
    pub fn new() -> Option<Self> {
        None
    }

    pub fn update(&mut self, _state: TrayVisualState, _tooltip: &str) {}

    pub fn refresh_labels(&mut self) {}

    pub fn poll_actions(&self) -> Vec<TrayAction> {
        Vec::new()
    }
}

#[cfg(windows)]
mod imp {
    use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    use crate::i18n::tr;

    use super::{render_chip_rgba, TrayAction, TrayVisualState};

    pub struct AppTray {
        tray: TrayIcon,
        item_open: MenuItem,
        item_free: MenuItem,
        item_taskmgr: MenuItem,
        item_quit: MenuItem,
        last_state: TrayVisualState,
        last_tooltip: String,
    }

    impl AppTray {
        pub fn new() -> Option<Self> {
            let menu = Menu::new();
            let item_open = MenuItem::with_id(MenuId::new("open"), tr("Open Maprisma LLM Monitor"), true, None);
            let item_free = MenuItem::with_id(MenuId::new("free"), tr("Free GPU memory"), true, None);
            let item_taskmgr = MenuItem::with_id(MenuId::new("taskmgr"), tr("Open TaskManager"), true, None);
            let item_quit = MenuItem::with_id(MenuId::new("quit"), tr("Quit tray"), true, None);

            let _ = menu.append(&item_open);
            let _ = menu.append(&PredefinedMenuItem::separator());
            let _ = menu.append(&item_free);
            let _ = menu.append(&item_taskmgr);
            let _ = menu.append(&PredefinedMenuItem::separator());
            let _ = menu.append(&item_quit);

            let rgba = render_chip_rgba(TrayVisualState::Idle);
            let icon = Icon::from_rgba(rgba, 32, 32).ok()?;
            let tooltip = tr("No local model loaded");
            let tray = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip(&tooltip)
                .with_icon(icon)
                .build()
                .ok()?;

            Some(Self {
                tray,
                item_open,
                item_free,
                item_taskmgr,
                item_quit,
                last_state: TrayVisualState::Idle,
                last_tooltip: tooltip,
            })
        }

        pub fn update(&mut self, state: TrayVisualState, tooltip: &str) {
            if state != self.last_state {
                let rgba = render_chip_rgba(state);
                if let Ok(icon) = Icon::from_rgba(rgba, 32, 32) {
                    let _ = self.tray.set_icon(Some(icon));
                    self.last_state = state;
                }
            }
            if tooltip != self.last_tooltip {
                let _ = self.tray.set_tooltip(Some(tooltip));
                self.last_tooltip = tooltip.to_string();
            }
        }

        pub fn refresh_labels(&mut self) {
            self.item_open.set_text(tr("Open Maprisma LLM Monitor"));
            self.item_free.set_text(tr("Free GPU memory"));
            self.item_taskmgr.set_text(tr("Open TaskManager"));
            self.item_quit.set_text(tr("Quit tray"));
        }

        pub fn poll_actions(&self) -> Vec<TrayAction> {
            let mut actions = Vec::new();
            while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = ev
                {
                    actions.push(TrayAction::ToggleWindow);
                }
            }
            while let Ok(ev) = MenuEvent::receiver().try_recv() {
                match ev.id.0.as_str() {
                    "open" => actions.push(TrayAction::ToggleWindow),
                    "free" => actions.push(TrayAction::FreeGpu),
                    "taskmgr" => actions.push(TrayAction::OpenTaskManager),
                    "quit" => actions.push(TrayAction::Quit),
                    _ => {}
                }
            }
            actions
        }
    }
}

#[cfg(windows)]
pub use imp::AppTray;
