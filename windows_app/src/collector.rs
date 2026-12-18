use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
use nvml_wrapper::enums::device::UsedGpuMemory;
use nvml_wrapper::Nvml;
use serde_json::Value;
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System, UpdateKind};

use crate::gpu_win::WinGpuProbe;
use crate::model::{
    Config, GpuStats, ModelInfo, OtherGpuApp, PrimaryModel, RuntimeInfo, Snapshot, SpeedStats,
    SystemStats,
};

const HTTP_MAX_BYTES: u64 = 4 * 1024 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_millis(600);
const PORT_BACKOFF: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RuntimeId {
    LlamaCpp,
    Ollama,
    LmStudio,
    Vllm,
}

impl RuntimeId {
    pub const ALL: [RuntimeId; 4] = [
        RuntimeId::LlamaCpp,
        RuntimeId::Ollama,
        RuntimeId::LmStudio,
        RuntimeId::Vllm,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            RuntimeId::LlamaCpp => "llamacpp",
            RuntimeId::Ollama => "ollama",
            RuntimeId::LmStudio => "lmstudio",
            RuntimeId::Vllm => "vllm",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            RuntimeId::LlamaCpp => "llama.cpp",
            RuntimeId::Ollama => "Ollama",
            RuntimeId::LmStudio => "LM Studio",
            RuntimeId::Vllm => "vLLM",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            RuntimeId::LlamaCpp => 8080,
            RuntimeId::Ollama => 11434,
            RuntimeId::LmStudio => 1234,
            RuntimeId::Vllm => 8000,
        }
    }
}

pub enum CollectorCmd {
    UpdateConfig(Config),
    SetWindowVisible(bool),
    RefreshNow,
    FreeGpu,
}

pub struct FreeResult {
    pub freed: Vec<String>,
    pub failed: Vec<String>,
}

pub struct CollectorHandle {
    pub tx: Sender<CollectorCmd>,
    pub free_rx: Receiver<FreeResult>,
}

pub fn spawn_collector(
    initial_config: Config,
    shared: Arc<Mutex<Option<Snapshot>>>,
    on_update: Box<dyn Fn() + Send + 'static>,
) -> CollectorHandle {
    let (tx, rx) = mpsc::channel();
    let (free_tx, free_rx) = mpsc::channel();
    thread::Builder::new()
        .name("llm-collector".to_string())
        .spawn(move || {
            let mut engine = Collector::new(initial_config);
            let mut visible = true;
            loop {
                let snap = engine.collect();
                if let Ok(mut guard) = shared.lock() {
                    *guard = Some(snap);
                }
                on_update();

                let interval_secs = if visible {
                    engine.config.refresh_interval.min(2)
                } else {
                    engine.config.refresh_interval
                };
                let deadline = Instant::now() + Duration::from_secs(interval_secs.max(1));

                loop {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    match rx.recv_timeout(deadline - now) {
                        Ok(CollectorCmd::UpdateConfig(cfg)) => {
                            let api_changed =
                                cfg.api_poll_interval != engine.config.api_poll_interval;
                            engine.config = cfg;
                            if api_changed {
                                engine.clear_api_cache();
                                break;
                            }
                        }
                        Ok(CollectorCmd::SetWindowVisible(v)) => {
                            let woke = !visible && v;
                            visible = v;
                            if woke {
                                break;
                            }
                        }
                        Ok(CollectorCmd::RefreshNow) => {
                            engine.clear_api_cache();
                            break;
                        }
                        Ok(CollectorCmd::FreeGpu) => {
                            let res = free_gpu_memory();
                            let _ = free_tx.send(res);
                            engine.clear_api_cache();
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
        })
        .expect("failed to spawn collector thread");
    CollectorHandle { tx, free_rx }
}

struct CachedResponse {
    fetched_at: Instant,
    pids: Vec<u32>,
    body: Option<Value>,
}

#[derive(Default)]
struct SpeedTracker {
    last_tokens: Option<f64>,
    last_time: Option<Instant>,
    samples: Vec<f64>,
    min: Option<f64>,
    max: Option<f64>,
    sum: f64,
    count: u64,
}

impl SpeedTracker {
    fn observe_total(&mut self, tokens: f64, now: Instant) {
        if !tokens.is_finite() || tokens < 0.0 {
            return;
        }
        if let (Some(prev_tok), Some(prev_t)) = (self.last_tokens, self.last_time) {
            let dt = now.duration_since(prev_t).as_secs_f64();
            let dtok = tokens - prev_tok;
            if dt >= 0.25 && dtok > 0.0 {
                let tps = dtok / dt;
                if tps.is_finite() && tps > 0.05 && tps < 10_000.0 {
                    self.push(tps);
                }
            }
        }
        self.last_tokens = Some(tokens);
        self.last_time = Some(now);
    }

    fn push(&mut self, tps: f64) {
        self.samples.push(tps);
        if self.samples.len() > 8 {
            self.samples.remove(0);
        }
        self.min = Some(self.min.map_or(tps, |m| m.min(tps)));
        self.max = Some(self.max.map_or(tps, |m| m.max(tps)));
        self.sum += tps;
        self.count += 1;
    }

    fn report(&self) -> Option<SpeedStats> {
        if self.count == 0 {
            return None;
        }
        let current = self.samples.last().copied();
        let avg = Some(self.sum / self.count as f64);
        Some(SpeedStats {
            current,
            min: self.min,
            avg,
            max: self.max,
            since_load: false,
        })
    }
}

struct ProcEntry {
    pid: u32,
    cmd: Vec<String>,
    cpu: f32,
    memory: u64,
}

struct Collector {
    config: Config,
    sys: System,
    cpu_count: f32,
    nvml: Option<Nvml>,
    nvml_device_index: u32,
    win_gpu: Option<WinGpuProbe>,
    api_cache: HashMap<RuntimeId, CachedResponse>,
    port_backoff: HashMap<u16, Instant>,
    installed_cache: Option<(Instant, HashMap<RuntimeId, bool>)>,
    speed: HashMap<String, SpeedTracker>,
    agent: ureq::Agent,
}

impl Collector {
    fn new(config: Config) -> Self {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::nothing().with_cpu_usage())
                .with_memory(MemoryRefreshKind::nothing().with_ram()),
        );
        sys.refresh_cpu_usage();
        let cpu_count = sys.cpus().len().max(1) as f32;

        let (nvml, nvml_device_index) = init_nvml();
        let win_gpu = if nvml.is_none() {
            WinGpuProbe::new()
        } else {
            None
        };

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(HTTP_TIMEOUT)
            .timeout_read(HTTP_TIMEOUT)
            .timeout_write(HTTP_TIMEOUT)
            .build();

        Self {
            config,
            sys,
            cpu_count,
            nvml,
            nvml_device_index,
            win_gpu,
            api_cache: HashMap::new(),
            port_backoff: HashMap::new(),
            installed_cache: None,
            speed: HashMap::new(),
            agent,
        }
    }

    fn clear_api_cache(&mut self) {
        self.api_cache.clear();
        self.port_backoff.clear();
    }

    fn collect(&mut self) -> Snapshot {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_exe(UpdateKind::OnlyIfNotSet)
                .with_cmd(UpdateKind::OnlyIfNotSet),
        );

        let system = SystemStats {
            cpu_pct: self.sys.global_cpu_usage().clamp(0.0, 100.0),
            ram_used: self.sys.used_memory(),
            ram_total: self.sys.total_memory(),
        };

        let (gpu, proc_vram) = self.poll_gpu();

        let mut groups: HashMap<RuntimeId, Vec<ProcEntry>> = HashMap::new();
        let mut all_names: HashMap<u32, String> = HashMap::new();
        for (pid, proc_) in self.sys.processes() {
            let pid_u32 = pid.as_u32();
            let name = proc_.name().to_string_lossy().to_string();
            all_names.insert(pid_u32, name.clone());
            let exe_lower = proc_
                .exe()
                .map(|p| p.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let cmd: Vec<String> = proc_
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_string())
                .collect();
            if let Some(rt) = classify_process(&name, &exe_lower, &cmd) {
                groups.entry(rt).or_default().push(ProcEntry {
                    pid: pid_u32,
                    cmd,
                    cpu: proc_.cpu_usage() / self.cpu_count,
                    memory: proc_.memory(),
                });
            }
        }

        let installed = self.check_installed();
        let mut llm_pids: HashSet<u32> = HashSet::new();
        let mut runtimes = Vec::with_capacity(4);

        for rt in RuntimeId::ALL {
            let procs = groups.remove(&rt).unwrap_or_default();
            let mut pids: Vec<u32> = procs.iter().map(|p| p.pid).collect();
            pids.sort_unstable();
            let cpu_sum: f32 = procs.iter().map(|p| p.cpu).sum();
            let mem_sum: u64 = procs.iter().map(|p| p.memory).sum();
            let mut vram_sum = 0u64;
            for p in &procs {
                llm_pids.insert(p.pid);
                if let Some(&v) = proc_vram.get(&p.pid) {
                    vram_sum = vram_sum.saturating_add(v);
                }
            }
            let running = !procs.is_empty();
            let models = if running {
                self.poll_runtime_models(rt, &procs, &pids)
            } else {
                self.api_cache.remove(&rt);
                Vec::new()
            };

            let clients = Vec::new();
            runtimes.push(RuntimeInfo {
                id: rt.as_str().to_string(),
                name: rt.display_name().to_string(),
                running,
                installed: running || *installed.get(&rt).unwrap_or(&false),
                processes: procs.len(),
                cpu: running.then_some((cpu_sum * 10.0).round() / 10.0),
                memory: mem_sum,
                vram: vram_sum,
                spilled: 0,
                models,
                clients,
            });
        }

        // If Ollama reports size_vram and per-PID VRAM was 0 (e.g. PDH counter unavailable), use it.
        for rt in &mut runtimes {
            if rt.vram == 0 {
                let sum: u64 = rt.models.iter().filter_map(|m| m.vram).sum();
                if sum > 0 {
                    rt.vram = sum;
                }
            }
        }

        let mut llm_vram: u64 = runtimes.iter().map(|r| r.vram).sum();
        if let Some(ref g) = gpu {
            if g.vram_used > 0 {
                llm_vram = llm_vram.min(g.vram_used);
            }
        }
        let other_vram = gpu
            .as_ref()
            .map(|g| g.vram_used.saturating_sub(llm_vram))
            .unwrap_or(0);

        let mut other_by_name: HashMap<String, u64> = HashMap::new();
        for (&pid, &bytes) in &proc_vram {
            if llm_pids.contains(&pid) || bytes < 16 * 1024 * 1024 {
                continue;
            }
            if let Some(name) = all_names.get(&pid) {
                let clean = name.strip_suffix(".exe").unwrap_or(name).to_string();
                *other_by_name.entry(clean).or_insert(0) += bytes;
            }
        }
        let mut other_apps: Vec<OtherGpuApp> = other_by_name
            .into_iter()
            .map(|(name, vram)| OtherGpuApp { name, vram })
            .collect();
        other_apps.sort_by(|a, b| b.vram.cmp(&a.vram));
        other_apps.truncate(4);

        let mut loaded_indices: Vec<usize> = runtimes
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.models
                    .iter()
                    .any(|m| m.state == "loaded" || m.state == "loading")
                    || r.vram > 512 * 1024 * 1024
            })
            .map(|(i, _)| i)
            .collect();
        loaded_indices.sort_by(|&a, &b| runtimes[b].vram.cmp(&runtimes[a].vram));

        let active = !loaded_indices.is_empty();
        let primary = loaded_indices.first().and_then(|&idx| {
            let rt = &runtimes[idx];
            let model = rt
                .models
                .iter()
                .find(|m| m.state == "loaded" || m.state == "loading")
                .or_else(|| rt.models.first())
                .cloned()?;
            Some(PrimaryModel {
                runtime_name: rt.name.clone(),
                model,
            })
        });

        let any_generating = runtimes
            .iter()
            .any(|r| r.models.iter().any(|m| m.generating));
        let gpu_busy = gpu.as_ref().and_then(|g| g.busy).unwrap_or(0) >= 20;
        let busy = active && (any_generating || gpu_busy);

        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        Snapshot {
            time,
            gpu,
            system,
            runtimes,
            active,
            busy,
            llm_vram,
            llm_spilled: 0,
            other_vram,
            other_apps,
            primary,
        }
    }

    fn poll_gpu(&mut self) -> (Option<GpuStats>, HashMap<u32, u64>) {
        if let Some(ref nvml) = self.nvml {
            if let Ok(dev) = nvml.device_by_index(self.nvml_device_index) {
                let name = dev.name().unwrap_or_else(|_| "NVIDIA GPU".to_string());
                let mem = dev.memory_info().ok();
                let util = dev.utilization_rates().ok();
                let temp = dev.temperature(TemperatureSensor::Gpu).ok().map(|t| t as f32);
                let power = dev.power_usage().ok().map(|mw| mw as f32 / 1000.0);

                let mut proc_vram: HashMap<u32, u64> = HashMap::new();
                for list in [
                    dev.running_compute_processes().unwrap_or_default(),
                    dev.running_graphics_processes().unwrap_or_default(),
                ] {
                    for p in list {
                        let used = match p.used_gpu_memory {
                            UsedGpuMemory::Used(b) => b,
                            UsedGpuMemory::Unavailable => 0,
                        };
                        if used > 0 {
                            let entry = proc_vram.entry(p.pid).or_insert(0);
                            *entry = (*entry).max(used);
                        }
                    }
                }

                let stats = GpuStats {
                    name,
                    backend: "NVML".to_string(),
                    vram_total: mem.as_ref().map(|m| m.total).unwrap_or(0),
                    vram_used: mem.as_ref().map(|m| m.used).unwrap_or(0),
                    busy: util.map(|u| u.gpu.min(100)),
                    temp_c: temp,
                    power_w: power,
                };
                return (Some(stats), proc_vram);
            }
        }

        if let Some(ref mut probe) = self.win_gpu {
            if let Some((stats, proc_vram)) = probe.poll() {
                return (Some(stats), proc_vram);
            }
        }

        (None, HashMap::new())
    }

    fn http_get_text(&mut self, port: u16, path: &str) -> Option<String> {
        let now = Instant::now();
        if let Some(&until) = self.port_backoff.get(&port) {
            if now < until {
                return None;
            }
        }
        let url = format!("http://127.0.0.1:{port}{path}");
        match self.agent.get(&url).call() {
            Ok(resp) => {
                self.port_backoff.remove(&port);
                let mut reader = resp.into_reader().take(HTTP_MAX_BYTES);
                let mut buf = String::new();
                if reader.read_to_string(&mut buf).is_ok() {
                    Some(buf)
                } else {
                    None
                }
            }
            Err(ureq::Error::Status(_, _)) => {
                self.port_backoff.remove(&port);
                None
            }
            Err(ureq::Error::Transport(_)) => {
                self.port_backoff.insert(port, now + PORT_BACKOFF);
                None
            }
        }
    }

    fn cached_json(&mut self, rt: RuntimeId, port: u16, path: &str, pids: &[u32]) -> Option<Value> {
        if self.config.api_poll_interval == 0 {
            return None;
        }
        let now = Instant::now();
        let ttl = Duration::from_secs(self.config.api_poll_interval);
        if let Some(entry) = self.api_cache.get(&rt) {
            if entry.pids == pids && now.duration_since(entry.fetched_at) < ttl {
                return entry.body.clone();
            }
        }
        let body = self
            .http_get_text(port, path)
            .and_then(|txt| serde_json::from_str::<Value>(&txt).ok());
        self.api_cache.insert(
            rt,
            CachedResponse {
                fetched_at: now,
                pids: pids.to_vec(),
                body: body.clone(),
            },
        );
        body
    }

    fn poll_runtime_models(
        &mut self,
        rt: RuntimeId,
        procs: &[ProcEntry],
        pids: &[u32],
    ) -> Vec<ModelInfo> {
        match rt {
            RuntimeId::LlamaCpp => {
                let port = port_from_cmdline(procs).unwrap_or(rt.default_port());
                let listed = self.cached_json(rt, port, "/models", pids);
                let mut models = parse_llamacpp_models(listed.as_ref());
                if models.is_empty() {
                    if let Some(name) = model_from_cmdline(procs) {
                        models.push(ModelInfo {
                            name,
                            state: "loaded".to_string(),
                            ..Default::default()
                        });
                    }
                }
                if self.config.api_poll_interval > 0 && !models.is_empty() {
                    if let Some(slots_txt) = self.http_get_text(port, "/slots") {
                        if let Ok(slots_val) = serde_json::from_str::<Value>(&slots_txt) {
                            apply_llamacpp_slots(&mut models, &slots_val);
                        }
                    }
                    if let Some(metrics_txt) = self.http_get_text(port, "/metrics") {
                        if let Some(tok_total) =
                            parse_prometheus_metric(&metrics_txt, "llamacpp:tokens_predicted_total")
                        {
                            if let Some(m) = models.first_mut() {
                                let tracker = self.speed.entry(m.name.clone()).or_default();
                                tracker.observe_total(tok_total, Instant::now());
                                if m.speed.is_none() {
                                    m.speed = tracker.report();
                                }
                            }
                        }
                    }
                }
                models
            }
            RuntimeId::Ollama => {
                let data = self.cached_json(rt, rt.default_port(), "/api/ps", pids);
                parse_ollama_models(data.as_ref())
            }
            RuntimeId::LmStudio => {
                let data = self.cached_json(rt, rt.default_port(), "/api/v1/models", pids);
                parse_lmstudio_models(data.as_ref())
            }
            RuntimeId::Vllm => {
                let port = port_from_cmdline(procs).unwrap_or(rt.default_port());
                let data = self.cached_json(rt, port, "/v1/models", pids);
                let mut models = parse_vllm_models(data.as_ref());
                if self.config.api_poll_interval > 0 && !models.is_empty() {
                    if let Some(metrics_txt) = self.http_get_text(port, "/metrics") {
                        if let Some(tok_total) =
                            parse_prometheus_metric(&metrics_txt, "vllm:generation_tokens_total")
                        {
                            if let Some(m) = models.first_mut() {
                                let tracker = self.speed.entry(m.name.clone()).or_default();
                                tracker.observe_total(tok_total, Instant::now());
                                m.speed = tracker.report();
                            }
                        }
                    }
                }
                models
            }
        }
    }

    fn check_installed(&mut self) -> HashMap<RuntimeId, bool> {
        let now = Instant::now();
        if let Some((at, ref map)) = self.installed_cache {
            if now.duration_since(at) < Duration::from_secs(60) {
                return map.clone();
            }
        }
        let mut map = HashMap::new();
        map.insert(
            RuntimeId::LlamaCpp,
            which_any(&["llama-server", "llama-server.exe", "llama-cli", "llama-cli.exe"]).is_some(),
        );
        map.insert(
            RuntimeId::Ollama,
            which_any(&["ollama", "ollama.exe"]).is_some()
                || local_app_data("Programs/Ollama/ollama.exe").is_some(),
        );
        map.insert(
            RuntimeId::LmStudio,
            which_any(&["lms", "lms.exe"]).is_some()
                || home_path(".lmstudio/bin/lms.exe").is_some()
                || local_app_data("Programs/LM Studio/LM Studio.exe").is_some(),
        );
        map.insert(
            RuntimeId::Vllm,
            which_any(&["vllm", "vllm.exe"]).is_some(),
        );
        self.installed_cache = Some((now, map.clone()));
        map
    }
}

fn init_nvml() -> (Option<Nvml>, u32) {
    let Ok(nvml) = Nvml::init() else {
        return (None, 0);
    };
    let count = nvml.device_count().unwrap_or(0);
    if count == 0 {
        return (None, 0);
    }
    let mut best_idx = 0u32;
    let mut best_mem = 0u64;
    for i in 0..count {
        if let Ok(dev) = nvml.device_by_index(i) {
            let mem = dev.memory_info().map(|m| m.total).unwrap_or(0);
            if mem > best_mem {
                best_mem = mem;
                best_idx = i;
            }
        }
    }
    (Some(nvml), best_idx)
}

pub fn classify_process(name: &str, exe_lower: &str, cmd: &[String]) -> Option<RuntimeId> {
    let n = name.to_ascii_lowercase();
    let stem = n.strip_suffix(".exe").unwrap_or(&n);
    let cmd_joined = cmd.join(" ").to_ascii_lowercase();

    // LM Studio bundles its own llama-server.exe inside .lmstudio / LM Studio folders.
    if exe_lower.contains(".lmstudio")
        || exe_lower.contains("lm studio")
        || exe_lower.contains("lm-studio")
        || stem == "lm-studio"
        || stem == "lm studio"
    {
        return Some(RuntimeId::LmStudio);
    }

    if stem == "ollama" || stem == "ollama_llama_server" || stem == "ollama app" {
        if stem == "ollama" && (cmd_joined.contains(" serve") || cmd_joined.contains(" runner")) {
            return Some(RuntimeId::Ollama);
        }
        if stem == "ollama_llama_server" || stem == "ollama app" {
            return Some(RuntimeId::Ollama);
        }
    }

    if stem == "llama-server"
        || stem == "llama-cli"
        || stem == "llama-tts"
        || stem == "llama-mtmd-cli"
        || stem == "llama-embedding"
    {
        return Some(RuntimeId::LlamaCpp);
    }

    if stem == "vllm"
        || cmd_joined.contains("vllm.entrypoints")
        || cmd_joined.contains("vllm::")
        || (cmd_joined.contains("vllm") && cmd_joined.contains(" serve"))
    {
        return Some(RuntimeId::Vllm);
    }

    None
}

fn port_from_cmdline(procs: &[ProcEntry]) -> Option<u16> {
    for p in procs {
        let mut iter = p.cmd.iter();
        while let Some(arg) = iter.next() {
            if arg == "--port" || arg == "-p" {
                if let Some(val) = iter.next() {
                    if let Ok(port) = val.parse::<u16>() {
                        if port > 0 {
                            return Some(port);
                        }
                    }
                }
            } else if let Some(val) = arg.strip_prefix("--port=") {
                if let Ok(port) = val.parse::<u16>() {
                    if port > 0 {
                        return Some(port);
                    }
                }
            }
        }
    }
    None
}

fn model_from_cmdline(procs: &[ProcEntry]) -> Option<String> {
    for p in procs {
        let mut iter = p.cmd.iter();
        while let Some(arg) = iter.next() {
            if arg == "-m" || arg == "--model" || arg == "-hf" || arg == "--hf-repo" {
                if let Some(val) = iter.next() {
                    let base = val
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or(val)
                        .trim_end_matches(".gguf")
                        .to_string();
                    if !base.is_empty() {
                        return Some(base);
                    }
                }
            }
        }
    }
    None
}

fn parse_llamacpp_models(val: Option<&Value>) -> Vec<ModelInfo> {
    let Some(v) = val else { return Vec::new() };
    let Some(arr) = v.get("data").and_then(|d| d.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let id = item
            .get("id")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim();
        if id.is_empty() {
            continue;
        }
        let state = item
            .get("status")
            .and_then(|s| s.get("value"))
            .and_then(|s| s.as_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "loaded".to_string());
        let name = id
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(id)
            .trim_end_matches(".gguf")
            .to_string();
        let ctx_total = item
            .get("meta")
            .and_then(|m| m.get("n_ctx_train"))
            .and_then(|n| n.as_u64());
        out.push(ModelInfo {
            name,
            state,
            context_total: ctx_total,
            ..Default::default()
        });
    }
    out
}

fn apply_llamacpp_slots(models: &mut [ModelInfo], val: &Value) {
    let Some(arr) = val.as_array() else { return };
    let mut best_ctx_total: Option<u64> = None;
    let mut best_ctx_used: Option<u64> = None;
    let mut best_out_used: Option<u64> = None;
    let mut best_out_total: Option<u64> = None;
    let mut generating = false;
    let mut slot_tps: Option<f64> = None;

    for slot in arr {
        let n_ctx = slot.get("n_ctx").and_then(|n| n.as_u64());
        if let Some(c) = n_ctx {
            best_ctx_total = Some(best_ctx_total.map_or(c, |p| p.max(c)));
        }
        let is_proc = slot
            .get("is_processing")
            .and_then(|b| b.as_bool())
            .unwrap_or(false);
        if is_proc {
            generating = true;
        }
        let next_tok = slot
            .get("next_token")
            .and_then(|n| n.as_array())
            .and_then(|a| a.first());
        let n_decoded = next_tok
            .and_then(|t| t.get("n_decoded"))
            .and_then(|n| n.as_u64())
            .or_else(|| slot.get("n_decoded").and_then(|n| n.as_u64()));
        let n_remain = next_tok
            .and_then(|t| t.get("n_remain"))
            .and_then(|n| n.as_i64())
            .or_else(|| slot.get("n_remain").and_then(|n| n.as_i64()));
        let n_past = slot.get("n_past").and_then(|n| n.as_u64());
        if let Some(used) = n_past {
            best_ctx_used = Some(best_ctx_used.map_or(used, |p| p.max(used)));
        }
        if let Some(dec) = n_decoded {
            if dec > 0 || is_proc {
                best_out_used = Some(dec);
                if let Some(rem) = n_remain {
                    if rem > 0 {
                        best_out_total = Some(dec.saturating_add(rem as u64));
                    }
                }
            }
        }
        if let Some(timings) = slot.get("timings") {
            if let Some(tps) = timings.get("predicted_per_second").and_then(|v| v.as_f64()) {
                if tps.is_finite() && tps > 0.0 {
                    slot_tps = Some(tps);
                }
            }
        }
    }

    let target_idx = models
        .iter()
        .position(|m| m.state == "loaded" || m.state == "loading")
        .or_else(|| (!models.is_empty()).then_some(0));
    if let Some(m) = target_idx.map(|i| &mut models[i]) {
        if best_ctx_total.is_some() {
            m.context_total = best_ctx_total;
        }
        if best_ctx_used.is_some() {
            m.context_used = best_ctx_used;
        }
        m.output_used = best_out_used;
        m.output_total = best_out_total;
        m.generating = generating;
        if let Some(tps) = slot_tps {
            m.speed = Some(SpeedStats {
                current: Some(tps),
                min: Some(tps),
                avg: Some(tps),
                max: Some(tps),
                since_load: true,
            });
        }
    }
}

fn parse_ollama_models(val: Option<&Value>) -> Vec<ModelInfo> {
    let Some(v) = val else { return Vec::new() };
    let Some(arr) = v.get("models").and_then(|m| m.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let name = item
            .get("name")
            .or_else(|| item.get("model"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim();
        if name.is_empty() {
            continue;
        }
        let vram = item.get("size_vram").and_then(|n| n.as_u64());
        let ctx_total = item.get("context_length").and_then(|n| n.as_u64());
        out.push(ModelInfo {
            name: name.to_string(),
            state: "loaded".to_string(),
            vram,
            context_total: ctx_total,
            ..Default::default()
        });
    }
    out
}

fn parse_lmstudio_models(val: Option<&Value>) -> Vec<ModelInfo> {
    let Some(v) = val else { return Vec::new() };
    let arr = v
        .get("models")
        .or_else(|| v.get("data"))
        .and_then(|m| m.as_array());
    let Some(arr) = arr else { return Vec::new() };
    let mut out = Vec::new();
    for item in arr {
        let loaded_instances = item
            .get("loaded_instances")
            .and_then(|a| a.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        let state = item
            .get("state")
            .and_then(|s| s.as_str())
            .unwrap_or("");
        if state != "loaded" && state != "loading" && loaded_instances == 0 {
            continue;
        }
        let name = item
            .get("display_name")
            .or_else(|| item.get("key"))
            .or_else(|| item.get("id"))
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim();
        if name.is_empty() {
            continue;
        }
        let ctx_total = item
            .get("max_context_length")
            .and_then(|n| n.as_u64());
        out.push(ModelInfo {
            name: name.to_string(),
            state: if state == "loading" {
                "loading".to_string()
            } else {
                "loaded".to_string()
            },
            context_total: ctx_total,
            ..Default::default()
        });
    }
    out
}

fn parse_vllm_models(val: Option<&Value>) -> Vec<ModelInfo> {
    let Some(v) = val else { return Vec::new() };
    let Some(arr) = v.get("data").and_then(|m| m.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let id = item.get("id").and_then(|s| s.as_str()).unwrap_or("").trim();
        if id.is_empty() {
            continue;
        }
        let ctx_total = item.get("max_model_len").and_then(|n| n.as_u64());
        out.push(ModelInfo {
            name: id.to_string(),
            state: "loaded".to_string(),
            context_total: ctx_total,
            ..Default::default()
        });
    }
    out
}

fn parse_prometheus_metric(text: &str, metric: &str) -> Option<f64> {
    let mut sum = 0.0f64;
    let mut found = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || !line.starts_with(metric) {
            continue;
        }
        let rest = &line[metric.len()..];
        if !rest.starts_with(' ') && !rest.starts_with('{') && !rest.starts_with('\t') {
            continue;
        }
        if let Some(tok) = line.split_whitespace().last() {
            if let Ok(v) = tok.parse::<f64>() {
                if v.is_finite() {
                    sum += v;
                    found = true;
                }
            }
        }
    }
    found.then_some(sum)
}

fn which_any(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn local_app_data(rel: &str) -> Option<PathBuf> {
    let base = dirs::data_local_dir()?;
    let p = base.join(rel);
    p.is_file().then_some(p)
}

fn home_path(rel: &str) -> Option<PathBuf> {
    let base = dirs::home_dir()?;
    let p = base.join(rel);
    p.is_file().then_some(p)
}

fn new_hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = &mut cmd;
    cmd
}

pub fn free_gpu_memory() -> FreeResult {
    let mut freed = Vec::new();
    let mut failed = Vec::new();

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(3))
        .build();

    // 1. Unload loaded Ollama models via local HTTP API (keeps Ollama daemon alive).
    if let Ok(resp) = agent.get("http://127.0.0.1:11434/api/ps").call() {
        let mut buf = String::new();
        if resp.into_reader().take(HTTP_MAX_BYTES).read_to_string(&mut buf).is_ok() {
            if let Ok(val) = serde_json::from_str::<Value>(&buf) {
                for m in parse_ollama_models(Some(&val)) {
                    let payload = serde_json::json!({
                        "model": m.name,
                        "keep_alive": 0,
                    });
                    match agent
                        .post("http://127.0.0.1:11434/api/generate")
                        .send_string(&payload.to_string())
                    {
                        Ok(_) => {
                            if !freed.iter().any(|s| s == "Ollama") {
                                freed.push("Ollama".to_string());
                            }
                        }
                        Err(_) => {
                            if !failed.iter().any(|s| s == "Ollama") {
                                failed.push("Ollama".to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Unload LM Studio models via `lms unload --all` if available and LM Studio is running.
    if let Some(lms) = which_any(&["lms.exe", "lms"]).or_else(|| home_path(".lmstudio/bin/lms.exe"))
    {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()),
        );
        sys.refresh_processes(ProcessesToUpdate::All, true);
        let lms_running = sys.processes().values().any(|p| {
            let n = p.name().to_string_lossy().to_ascii_lowercase();
            n.contains("lm studio") || n.contains("lm-studio")
        });
        if lms_running {
            match new_hidden_command(&lms.to_string_lossy())
                .args(["unload", "--all"])
                .status()
            {
                Ok(st) if st.success() => freed.push("LM Studio".to_string()),
                _ => failed.push("LM Studio".to_string()),
            }
        }
    }

    // 3. Stop standalone llama-server / vllm processes.
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing().with_processes(
            ProcessRefreshKind::nothing()
                .with_exe(UpdateKind::OnlyIfNotSet)
                .with_cmd(UpdateKind::OnlyIfNotSet),
        ),
    );
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let mut stopped_llama = false;
    let mut stopped_vllm = false;
    for proc_ in sys.processes().values() {
        let name = proc_.name().to_string_lossy().to_string();
        let exe_lower = proc_
            .exe()
            .map(|p| p.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let cmd: Vec<String> = proc_
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().to_string())
            .collect();
        match classify_process(&name, &exe_lower, &cmd) {
            Some(RuntimeId::LlamaCpp) => {
                if proc_.kill() {
                    stopped_llama = true;
                }
            }
            Some(RuntimeId::Vllm) => {
                if proc_.kill() {
                    stopped_vllm = true;
                }
            }
            _ => {}
        }
    }
    if stopped_llama {
        freed.push("llama.cpp".to_string());
    }
    if stopped_vllm {
        freed.push("vLLM".to_string());
    }

    FreeResult { freed, failed }
}

pub fn open_task_manager() {
    #[cfg(windows)]
    {
        let _ = new_hidden_command("taskmgr.exe").spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_lmstudio_engine_separately_from_llamacpp() {
        let cmd = vec!["llama-server.exe".into(), "--port".into(), "1234".into()];
        assert_eq!(
            classify_process(
                "llama-server.exe",
                r"c:\users\uwe\.lmstudio\extensions\backends\llama-server.exe",
                &cmd
            ),
            Some(RuntimeId::LmStudio)
        );
        assert_eq!(
            classify_process("llama-server.exe", r"c:\tools\llama\llama-server.exe", &cmd),
            Some(RuntimeId::LlamaCpp)
        );
    }

    #[test]
    fn parses_prometheus_counter() {
        let sample = "# HELP llamacpp:tokens_predicted_total Total\nllamacpp:tokens_predicted_total 1234\n";
        assert_eq!(
            parse_prometheus_metric(sample, "llamacpp:tokens_predicted_total"),
            Some(1234.0)
        );
    }

    #[test]
    fn parses_ollama_ps() {
        let v: Value = serde_json::json!({
            "models": [{"name": "qwen3:8b", "size_vram": 5368709120u64, "context_length": 32768}]
        });
        let models = parse_ollama_models(Some(&v));
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, "qwen3:8b");
        assert_eq!(models[0].vram, Some(5_368_709_120));
        assert_eq!(models[0].context_total, Some(32768));
    }
}
