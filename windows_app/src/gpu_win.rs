//! Windows GPU fallback backend (AMD / Intel / generic) using Windows Registry
//! for 64-bit VRAM size + adapter name and PDH performance counters for live
//! VRAM usage, per-PID VRAM, and GPU utilization.

#[cfg(not(windows))]
use std::collections::HashMap;

#[cfg(not(windows))]
use crate::model::GpuStats;

#[cfg(not(windows))]
pub struct WinGpuProbe;

#[cfg(not(windows))]
impl WinGpuProbe {
    pub fn new() -> Option<Self> {
        None
    }

    pub fn poll(&mut self) -> Option<(GpuStats, HashMap<u32, u64>)> {
        None
    }
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::ptr;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
        PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_FMT_LARGE,
        PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    };
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        REG_BINARY, REG_DWORD, REG_QWORD, REG_SZ,
    };

    use crate::model::GpuStats;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_primary_adapter_from_registry() -> Option<(String, u64)> {
        let base = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002b10318a}";
        let mut best: Option<(String, u64)> = None;
        for idx in 0..16u32 {
            let sub = format!("{base}\\{idx:04}");
            let sub_w = wide(&sub);
            let mut key: HKEY = ptr::null_mut();
            let rc = unsafe {
                RegOpenKeyExW(HKEY_LOCAL_MACHINE, sub_w.as_ptr(), 0, KEY_READ, &mut key)
            };
            if rc != ERROR_SUCCESS {
                continue;
            }
            let name = query_reg_string(key, "DriverDesc").unwrap_or_default();
            let mem = query_reg_u64(key, "HardwareInformation.qwMemorySize")
                .or_else(|| query_reg_u64(key, "HardwareInformation.MemorySize"))
                .unwrap_or(0);
            unsafe { RegCloseKey(key) };

            let lower = name.to_ascii_lowercase();
            if name.is_empty()
                || lower.contains("microsoft basic")
                || lower.contains("remote display")
                || lower.contains("virtual")
            {
                continue;
            }
            match &best {
                Some((_, prev_mem)) if mem <= *prev_mem => {}
                _ => best = Some((name, mem)),
            }
        }
        best
    }

    fn query_reg_string(key: HKEY, value: &str) -> Option<String> {
        let name_w = wide(value);
        let mut kind = 0u32;
        let mut len = 0u32;
        let rc = unsafe {
            RegQueryValueExW(
                key,
                name_w.as_ptr(),
                ptr::null_mut(),
                &mut kind,
                ptr::null_mut(),
                &mut len,
            )
        };
        if rc != ERROR_SUCCESS || kind != REG_SZ || len < 2 || len > 4096 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize + 1) / 2];
        let rc = unsafe {
            RegQueryValueExW(
                key,
                name_w.as_ptr(),
                ptr::null_mut(),
                &mut kind,
                buf.as_mut_ptr() as *mut u8,
                &mut len,
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]).trim().to_string())
    }

    fn query_reg_u64(key: HKEY, value: &str) -> Option<u64> {
        let name_w = wide(value);
        let mut kind = 0u32;
        let mut buf = [0u8; 8];
        let mut len = buf.len() as u32;
        let rc = unsafe {
            RegQueryValueExW(
                key,
                name_w.as_ptr(),
                ptr::null_mut(),
                &mut kind,
                buf.as_mut_ptr(),
                &mut len,
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        match kind {
            REG_QWORD if len >= 8 => Some(u64::from_le_bytes(buf)),
            REG_DWORD if len >= 4 => Some(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as u64),
            REG_BINARY if len >= 8 => Some(u64::from_le_bytes(buf)),
            REG_BINARY if len >= 4 => Some(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as u64),
            _ => None,
        }
    }

    fn read_counter_large(counter: PDH_HCOUNTER) -> Vec<(String, i64)> {
        if counter.is_null() {
            return Vec::new();
        }
        let mut buf_size = 0u32;
        let mut item_count = 0u32;
        let rc = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_LARGE,
                &mut buf_size,
                &mut item_count,
                ptr::null_mut(),
            )
        };
        if rc != PDH_MORE_DATA || buf_size == 0 || item_count == 0 {
            return Vec::new();
        }
        let mut raw = vec![0u8; buf_size as usize];
        let rc = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_LARGE,
                &mut buf_size,
                &mut item_count,
                raw.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
            )
        };
        if rc != ERROR_SUCCESS {
            return Vec::new();
        }
        let items = unsafe {
            std::slice::from_raw_parts(
                raw.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W,
                item_count as usize,
            )
        };
        let mut out = Vec::with_capacity(items.len());
        for it in items {
            if it.FmtValue.CStatus != 0 || it.szName.is_null() {
                continue;
            }
            let name = unsafe { pwstr_to_string(it.szName) };
            let val = unsafe { it.FmtValue.Anonymous.largeValue };
            out.push((name, val));
        }
        out
    }

    fn read_counter_double(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
        if counter.is_null() {
            return Vec::new();
        }
        let mut buf_size = 0u32;
        let mut item_count = 0u32;
        let rc = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                ptr::null_mut(),
            )
        };
        if rc != PDH_MORE_DATA || buf_size == 0 || item_count == 0 {
            return Vec::new();
        }
        let mut raw = vec![0u8; buf_size as usize];
        let rc = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                raw.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
            )
        };
        if rc != ERROR_SUCCESS {
            return Vec::new();
        }
        let items = unsafe {
            std::slice::from_raw_parts(
                raw.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W,
                item_count as usize,
            )
        };
        let mut out = Vec::with_capacity(items.len());
        for it in items {
            if it.FmtValue.CStatus != 0 || it.szName.is_null() {
                continue;
            }
            let name = unsafe { pwstr_to_string(it.szName) };
            let val = unsafe { it.FmtValue.Anonymous.doubleValue };
            if val.is_finite() {
                out.push((name, val));
            }
        }
        out
    }

    unsafe fn pwstr_to_string(p: *const u16) -> String {
        let mut len = 0usize;
        while *p.add(len) != 0 && len < 1024 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }

    fn parse_pid_from_instance(name: &str) -> Option<u32> {
        let rest = name.strip_prefix("pid_")?;
        let end = rest.find('_').unwrap_or(rest.len());
        rest[..end].parse::<u32>().ok()
    }

    pub struct WinGpuProbe {
        name: String,
        vram_total: u64,
        query: PDH_HQUERY,
        adapter_dedicated: PDH_HCOUNTER,
        proc_dedicated: PDH_HCOUNTER,
        engine_util: PDH_HCOUNTER,
        primed: bool,
    }

    // PDH query handles are only owned and accessed by the single collector thread.
    unsafe impl Send for WinGpuProbe {}

    impl WinGpuProbe {
        pub fn new() -> Option<Self> {
            let (name, vram_total) = read_primary_adapter_from_registry()?;
            let mut query: PDH_HQUERY = ptr::null_mut();
            let rc = unsafe { PdhOpenQueryW(ptr::null(), 0, &mut query) };
            if rc != ERROR_SUCCESS {
                return Some(Self {
                    name,
                    vram_total,
                    query: ptr::null_mut(),
                    adapter_dedicated: ptr::null_mut(),
                    proc_dedicated: ptr::null_mut(),
                    engine_util: ptr::null_mut(),
                    primed: false,
                });
            }
            let adapter_dedicated = add_counter(query, r"\GPU Adapter Memory(*)\Dedicated Usage");
            let proc_dedicated = add_counter(query, r"\GPU Process Memory(*)\Dedicated Usage");
            let engine_util = add_counter(query, r"\GPU Engine(*)\Utilization Percentage");
            unsafe {
                let _ = PdhCollectQueryData(query);
            }
            Some(Self {
                name,
                vram_total,
                query,
                adapter_dedicated,
                proc_dedicated,
                engine_util,
                primed: true,
            })
        }

        pub fn poll(&mut self) -> Option<(GpuStats, HashMap<u32, u64>)> {
            let mut vram_used = 0u64;
            let mut proc_vram = HashMap::new();
            let mut busy: Option<u32> = None;

            if !self.query.is_null() {
                let rc = unsafe { PdhCollectQueryData(self.query) };
                if rc == ERROR_SUCCESS {
                    for (_inst, val) in read_counter_large(self.adapter_dedicated) {
                        if val > 0 {
                            vram_used = vram_used.max(val as u64);
                        }
                    }
                    for (inst, val) in read_counter_large(self.proc_dedicated) {
                        if val > 0 {
                            if let Some(pid) = parse_pid_from_instance(&inst) {
                                *proc_vram.entry(pid).or_insert(0) += val as u64;
                            }
                        }
                    }
                    if self.primed {
                        let mut by_engine: HashMap<String, f64> = HashMap::new();
                        for (inst, val) in read_counter_double(self.engine_util) {
                            let lower = inst.to_ascii_lowercase();
                            if !(lower.contains("engtype_3d")
                                || lower.contains("engtype_compute")
                                || lower.contains("engtype_cuda")
                                || lower.contains("engtype_copy"))
                            {
                                continue;
                            }
                            if let Some(pos) = lower.find("luid_") {
                                *by_engine.entry(lower[pos..].to_string()).or_insert(0.0) += val;
                            }
                        }
                        let peak = by_engine.values().copied().fold(0.0_f64, f64::max);
                        busy = Some(peak.round().clamp(0.0, 100.0) as u32);
                    }
                }
            }

            if vram_used == 0 && !proc_vram.is_empty() {
                vram_used = proc_vram.values().copied().sum();
            }
            let total = self.vram_total.max(vram_used);
            Some((
                GpuStats {
                    name: self.name.clone(),
                    backend: "PDH".to_string(),
                    vram_total: total,
                    vram_used,
                    busy,
                    temp_c: None,
                    power_w: None,
                },
                proc_vram,
            ))
        }
    }

    impl Drop for WinGpuProbe {
        fn drop(&mut self) {
            if !self.query.is_null() {
                unsafe {
                    let _ = PdhCloseQuery(self.query);
                }
            }
        }
    }

    fn add_counter(query: PDH_HQUERY, path: &str) -> PDH_HCOUNTER {
        let path_w = wide(path);
        let mut counter: PDH_HCOUNTER = ptr::null_mut();
        let rc = unsafe { PdhAddEnglishCounterW(query, path_w.as_ptr(), 0, &mut counter) };
        if rc == ERROR_SUCCESS {
            counter
        } else {
            ptr::null_mut()
        }
    }
}

#[cfg(windows)]
pub use imp::WinGpuProbe;
