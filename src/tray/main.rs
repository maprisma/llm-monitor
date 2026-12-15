mod model;
use maprisma_kit_tray::{Event, Look, MenuItem, Status, Tray, watch::FileStamp, window::AppWindow};
use maprisma_llm_monitor::{
    api_poll_interval_setting, refresh_interval_setting, script_path,
    i18n::{tr, set_language, language_options},
};
use model::Action;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, watch};

const ICON: &str = "io.github.ubruckhaus.CosmicMaprismaLlmMonitor-symbolic";
/// A model is loaded: the chip in the theme accent (ColorScheme-Highlight).
const ICON_ACTIVE: &str = "io.github.ubruckhaus.CosmicMaprismaLlmMonitor-active-symbolic";
/// No model loaded (data/icons/…-off-symbolic.svg).
const ICON_OFF: &str = "io.github.ubruckhaus.CosmicMaprismaLlmMonitor-off-symbolic";
const BUS_NAME: &str = "io.github.ubruckhaus.CosmicMaprismaLlmMonitor.Tray";

/// The app's menu (with its actions) as the shared tray shows it.
fn menu_of(item: &model::Item) -> MenuItem {
    let entry = if item.separator { MenuItem::separator(item.id) } else { MenuItem::item(item.id, item.label.clone()) };
    entry.enabled(item.enabled).children(item.children.iter().map(menu_of).collect())
}

fn look(tooltip: String, icon: &str) -> Look {
    Look {
        id: "maprisma-llm-monitor".into(),
        title: tr("Maprisma LLM Monitor"),
        icon_name: icon.into(),
        attention_icon_name: ICON_ACTIVE.into(),
        tooltip_icon: ICON.into(),
        tooltip_title: tr("Maprisma LLM Monitor"),
        tooltip_body: tooltip,
        menu: menu_of(&model::menu()),
        ..Default::default()
    }
}

/// Menu, title and tooltip title again (the language may have changed).
async fn relabel(tray: &Tray) -> zbus::Result<()> {
    let (menu, title) = (menu_of(&model::menu()), tr("Maprisma LLM Monitor"));
    tray.update(|l| {
        l.menu = menu;
        l.title = title.clone();
        l.tooltip_title = title;
    })
    .await
}

/// What a tray event does: left click toggles the window, middle click opens it, a menu
/// entry its action in [menu] (the app's menu as shown).
fn action_of(event: Event, menu: &model::Item) -> Option<Action> {
    match event {
        Event::Activate { .. } => Some(Action::Activate),
        Event::SecondaryActivate { .. } => Some(Action::Open),
        Event::Menu(id) => menu.activate(id),
        _ => None,
    }
}

/// The interface settings file (language), as i18n reads it.
fn config_path() -> std::path::PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
        .join("maprisma-llm-monitor/config.json")
}
async fn collect(tx: mpsc::Sender<(String, &'static str, Status)>, mut poll_rx: watch::Receiver<(u64, u64)>) {
    loop {
        let (interval, list_interval) = *poll_rx.borrow_and_update();
        if let Some(script) = script_path("llm-monitor.py") {
            if let Ok(mut child) = tokio::process::Command::new("python3")
                .arg("-I")
                .arg(script)
                .arg("--interval")
                .arg(interval.to_string())
                .arg("--list-interval")
                .arg(list_interval.to_string())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
            {
                let mut stdin = child.stdin.take();
                let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
                loop {
                    tokio::select! {
                        changed = poll_rx.changed() => {
                            if changed.is_ok() {
                                let (iv, lv) = *poll_rx.borrow_and_update();
                                if let Some(ref mut input) = stdin {
                                    let cmd = format!("interval {iv}\nlist-interval {lv}\n");
                                    if input.write_all(cmd.as_bytes()).await.is_err() || input.flush().await.is_err() {
                                        stdin = None;
                                    }
                                }
                            }
                        }
                        line = lines.next_line() => match line {
                            Ok(Some(line)) => {
                                if let Ok(stats) = serde_json::from_str::<serde_json::Value>(&line) {
                                    if tx.send((model::tooltip(&stats), model::icon_for(&stats), model::status_for(&stats))).await.is_err() {
                                        return;
                                    }
                                }
                            }
                            _ => break,
                        }
                    }
                }
                let _ = child.kill().await;
            }
        }
        if tx.send((tr("Waiting for the collector…"), ICON_OFF, Status::Active)).await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // One tray per session: a second one ends here.
    let Some((tray, mut events)) = maprisma_kit_tray::start(BUS_NAME, look(tr("Waiting for the collector…"), ICON_OFF)).await? else {
        return Ok(());
    };
    let window = AppWindow::sibling(
        "io.github.ubruckhaus.CosmicMaprismaLlmMonitor.Window",
        "/Window",
        "io.github.ubruckhaus.LlmMonitor.Window",
        "maprisma-llm-monitor",
        &["--window"],
    );
    let (stats_tx, mut stats_rx) = mpsc::channel(2);
    let (poll_tx, poll_rx) = watch::channel((refresh_interval_setting(), api_poll_interval_setting()));
    let collector = tokio::spawn(collect(stats_tx, poll_rx));
    // The menu (its texts read the language from config.json) and collector intervals are
    // updated only after config.json changes.
    let mut config = FileStamp::new(config_path());
    let mut language_tick = tokio::time::interval(Duration::from_secs(2));
    language_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = language_tick.tick() => {
                if config.changed() {
                    let _ = poll_tx.send((refresh_interval_setting(), api_poll_interval_setting()));
                    relabel(&tray).await?;
                }
            }
            Some((tooltip, icon, status)) = stats_rx.recv() => {
                tray.update(|l| {
                    l.icon_name = icon.into();
                    l.status = status;
                    l.tooltip_body = tooltip;
                })
                .await?;
            }
            Some(event) = events.recv() => {
                match action_of(event, &model::menu()) {
                    Some(Action::Language(index)) => {
                        if let Some((code, _)) = language_options().get(index) {
                            if set_language(code).is_err() {
                                tray.update(|l| l.tooltip_body = tr("Could not save the language setting.")).await?;
                                continue;
                            }
                        }
                        relabel(&tray).await?;
                    }
                    Some(Action::Quit) => { collector.abort(); return Ok(()); }
                    Some(Action::Open) => window.open(tray.connection()).await,
                    Some(Action::Activate) => window.toggle(tray.connection()).await,
                    None => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_shared_menu_mirrors_the_apps() {
        let ours = model::menu();
        let shown = menu_of(&ours);
        assert_eq!(shown.children.len(), ours.children.len());
        for id in [1, 2, 3, 10] {
            let (a, b) = (shown.find(id).unwrap(), ours.find(id).unwrap());
            assert_eq!((a.label.as_str(), a.enabled, a.kind == maprisma_kit_tray::Kind::Separator), (b.label.as_str(), b.enabled, b.separator), "{id}");
        }
        assert!(shown.find(2).unwrap().enabled);
        assert_eq!(shown.find(3).unwrap().children.len(), ours.find(3).unwrap().children.len());
        assert_eq!(shown.find(10).unwrap().label, ours.find(10).unwrap().label);
        // Clicks map back to the app's actions.
        assert_eq!(ours.activate(1), Some(Action::Open));
        assert_eq!(ours.activate(2), Some(Action::Quit));
        assert_eq!(ours.activate(10), Some(Action::Language(0)));
        assert_eq!(ours.activate(99), None);
    }
    #[test]
    fn events_map_to_the_old_actions() {
        let menu = model::menu();
        assert_eq!(action_of(Event::Activate { x: 1, y: 2 }, &menu), Some(Action::Activate));
        assert_eq!(action_of(Event::SecondaryActivate { x: 1, y: 2 }, &menu), Some(Action::Open));
        assert_eq!(action_of(Event::Menu(1), &menu), Some(Action::Open));
        assert_eq!(action_of(Event::Menu(2), &menu), Some(Action::Quit));
        assert_eq!(action_of(Event::Menu(10), &menu), Some(Action::Language(0)));
        assert_eq!(action_of(Event::Menu(3), &menu), None);
        assert_eq!(action_of(Event::Menu(99), &menu), None);
        assert_eq!(action_of(Event::Scroll { delta: 1, orientation: "vertical".into() }, &menu), None);
        assert_eq!(action_of(Event::MenuOpened(0), &menu), None);
        assert_eq!(action_of(Event::MenuClosed(0), &menu), None);
    }
    #[test]
    fn the_look_starts_waiting_with_the_hollow_chip() {
        let l = look("x".into(), ICON_OFF);
        assert_eq!(l.id, "maprisma-llm-monitor");
        assert_eq!((l.icon_name.as_str(), l.attention_icon_name.as_str(), l.tooltip_icon.as_str(), l.tooltip_body.as_str()), (ICON_OFF, ICON_ACTIVE, ICON, "x"));
        assert_eq!(l.status, maprisma_kit_tray::Status::Active);
    }
}
