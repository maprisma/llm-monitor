//! Bundled gettext catalogs shared by all three interfaces.
use serde_json::Value;
use std::{path::PathBuf, sync::LazyLock};
pub const LANGUAGES: [(&str, &str); 8] = [("en", "English"), ("de", "Deutsch"), ("fr", "Français"), ("es", "Español"), ("it", "Italiano"), ("pt", "Português"), ("nl", "Nederlands"), ("pl", "Polski")];
include!("translations_generated.rs");
static CATALOGS: LazyLock<Vec<Value>> = LazyLock::new(|| CATALOG_JSON.iter().map(|s| serde_json::from_str(s).unwrap()).collect());
pub fn system_language(values: [&str; 3]) -> &'static str {
    let value = values.into_iter().find(|v| !v.is_empty()).unwrap_or("en");
    let code = value.split(['_', '.', '@', '-']).next().unwrap_or("").to_lowercase();
    LANGUAGES.iter().find(|(c, _)| *c == code).map_or("en", |(c, _)| *c)
}
fn system() -> &'static str {
    let values = ["LC_ALL", "LC_MESSAGES", "LANG"].map(|k| std::env::var(k).unwrap_or_default());
    system_language([&values[0], &values[1], &values[2]])
}
fn config_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
        .join("maprisma-llm-monitor/config.json")
}
/// config.json parsed once per change of the file (its stat stamp), not on every tick or `tr`.
#[derive(Default)]
struct ConfigCache {
    entry: Option<(PathBuf, crate::stamp::Stamp, Option<Value>)>,
    reads: usize,
}
impl ConfigCache {
    fn get(&mut self, path: &std::path::Path) -> Option<&Value> {
        let now = crate::stamp::stamp(path);
        let fresh = matches!(&self.entry, Some((p, s, _)) if p == path && *s == now);
        if !fresh {
            let value = if now.is_some() {
                self.reads += 1;
                std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            } else {
                None
            };
            self.entry = Some((path.to_path_buf(), now, value));
        }
        self.entry.as_ref().and_then(|(_, _, v)| v.as_ref())
    }
}
static CONFIG: LazyLock<std::sync::Mutex<ConfigCache>> = LazyLock::new(Default::default);
fn with_config<T>(f: impl FnOnce(Option<&Value>) -> T) -> T {
    let mut cache = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    f(cache.get(&config_path()))
}
fn read_setting() -> String {
    with_config(|v| v.and_then(|v| v["language"].as_str().map(str::to_owned))).unwrap_or_else(|| "auto".into())
}
pub fn set_language(code: &str) -> std::io::Result<()> {
    if code != "auto" && !LANGUAGES.iter().any(|(c, _)| *c == code) { return Ok(()); }
    write_pref("language", Some(code.into()))
}
/// One interface setting from config.json (language, screenshot_key, corners).
pub fn read_pref(key: &str) -> Option<Value> {
    with_config(|v| v.and_then(|v| v.get(key).cloned()))
}
/// Sets (Some) or removes (None) one setting; the other keys stay as they are.
pub fn write_pref(key: &str, value: Option<Value>) -> std::io::Result<()> {
    let path = config_path();
    let mut config = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).filter(Value::is_object).unwrap_or_else(|| serde_json::json!({}));
    match value {
        Some(value) => config[key] = value,
        None => { config.as_object_mut().map(|o| o.remove(key)); }
    }
    std::fs::create_dir_all(path.parent().unwrap())?;
    write_atomic(&path, &serde_json::to_vec_pretty(&config)?)
}
/// Writes `path` through a new temporary file beside it: created exclusively
/// (never an existing file or a link), 0600, synced, then renamed into place;
/// removed again when anything fails.
fn write_atomic(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt, sync::atomic::{AtomicU32, Ordering}};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let mut attempt = 0;
    let (temporary, mut file) = loop {
        let temporary = path.with_extension(format!("{}.{}.tmp", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
        match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary) {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => attempt += 1,
            Err(error) => return Err(error),
        }
    };
    let result = file.write_all(data).and_then(|_| file.sync_all()).and_then(|_| std::fs::rename(&temporary, path));
    if result.is_err() { let _ = std::fs::remove_file(&temporary); }
    result
}
pub fn tr(key: &str) -> String {
    // Re-read to make changes in another running interface take effect too.
    let setting = read_setting();
    let code = if setting == "auto" { system() } else { &setting };
    let index = LANGUAGES.iter().position(|(c, _)| *c == code).unwrap_or(0);
    CATALOGS[index][key].as_str().unwrap_or(key).to_owned()
}
pub fn trf(key: &str, values: &[String]) -> String {
    let text = tr(key);
    let mut result = String::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find('{') {
        result.push_str(&rest[..start]);
        rest = &rest[start..];
        if let Some(end) = rest.find('}') {
            if let Ok(index) = rest[1..end].parse::<usize>() {
                if let Some(value) = values.get(index) { result.push_str(value); rest = &rest[end+1..]; continue; }
            }
        }
        result.push('{'); rest = &rest[1..];
    }
    result.push_str(rest); result
}
pub fn language_options() -> Vec<(String, String)> {
    let code = system();
    let name = LANGUAGES.iter().find(|(c, _)| *c == code).unwrap().1;
    let selected = read_setting();
    std::iter::once(("auto", trf("System ({0})", &[name.into()])))
        .chain(LANGUAGES.iter().map(|(c, n)| (*c, n.to_string())))
        .map(|(c, label)| (c.into(), if selected == c { format!("✓ {label}") } else { label })).collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn notification_text_is_plain() {
        assert_eq!(plain("<b>Stopped</b>: a & b\n\u{7}"), "bStopped/b: a  b");
        assert_eq!(plain(&"x".repeat(5000)).len(), NOTIFY_LIMIT);
    }
    #[test] fn atomic_write_replaces_the_file_and_leaves_no_temporary() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("maprisma-llm-monitor-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, b"old").unwrap();
        write_atomic(&path, b"{\"a\": 1}").unwrap();
        write_atomic(&path, b"{\"a\": 2}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"a\": 2}");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test] fn config_parsed_only_after_it_changed() {
        let dir = std::env::temp_dir().join(format!("llm-monitor-config-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let mut cache = ConfigCache::default();
        assert!(cache.get(&path).is_none());
        write_atomic(&path, br#"{"corners":"square"}"#).unwrap();
        for _ in 0..5 { assert_eq!(cache.get(&path).unwrap()["corners"], "square"); }
        assert_eq!(cache.reads, 1);
        write_atomic(&path, br#"{"corners":"slight"}"#).unwrap();
        assert_eq!(cache.get(&path).unwrap()["corners"], "slight");
        assert_eq!(cache.reads, 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test] fn locale_precedence() {
        for (input, expected) in [(["de_DE.UTF-8", "fr", "pl"], "de"), (["", "fr-FR", "de"], "fr"), (["", "", "pl_PL@euro"], "pl"), (["zz", "de", "fr"], "en"), (["C", "de", "fr"], "en"), (["POSIX", "", "de"], "en"), (["", "", ""], "en")] { assert_eq!(system_language(input), expected); }
    }
}

/// Translate the helper's notification in Rust, preserving runtime names as data.
pub fn notify(title: &str, body: &str) {
    let title = match title {
        "GPU memory not fully freed" => tr("GPU memory not fully freed"),
        "GPU memory freed" => tr("GPU memory freed"),
        "Nothing to free" => tr("Nothing to free"),
        _ => title.to_string(),
    };
    let body = if body.starts_with("No llama-server,") {
        tr("No llama-server, Ollama, vLLM or Strata user service and no LM Studio or Strata models are running. Servers started by hand must be stopped where they run.")
    } else {
        body.split(". ").map(|part| {
            let part = part.trim_end_matches('.');
            if let Some(value) = part.strip_prefix("Could not stop: ") { trf("Could not stop: {0}.", &[value.into()]) }
            else if let Some(value) = part.strip_prefix("Could not check: ").and_then(|v| v.strip_suffix(" (systemctl --user did not answer)")) { trf("Could not check: {0} (systemctl --user did not answer).", &[value.into()]) }
            else if let Some(value) = part.strip_prefix("Stopped: ") { trf("Stopped: {0}.", &[value.into()]) }
            else { part.to_string() }
        }).collect::<Vec<_>>().join(" ")
    };
    // "--": a text starting with "-" is never an option; plain(): no markup.
    let _ = std::process::Command::new("notify-send").args(["-a", &tr("Maprisma LLM Monitor"), "--", &plain(&title), &plain(&body)]).status();
}
/// Notification text without markup (`<`, `>`, `&`, which notification daemons
/// may interpret) or control characters, at most NOTIFY_LIMIT characters.
const NOTIFY_LIMIT: usize = 1000;
fn plain(text: &str) -> String {
    text.chars().filter(|c| !matches!(c, '<' | '>' | '&') && !c.is_control()).take(NOTIFY_LIMIT).collect()
}
