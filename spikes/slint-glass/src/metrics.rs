//! Startup / first-frame / memory / docking-latency metrics.
//!
//! One JSON line per flush is appended to `OA_METRICS_FILE` (default
//! `./metrics.jsonl`). JSON is hand-built (no serde in the spike).

use std::fs::OpenOptions;
use std::time::Instant;

use tracing::info;

/// Milestones and process memory sampling.
pub struct Metrics {
    start: Instant,
    milestones: std::sync::Mutex<Vec<(String, u128)>>,
}

impl Metrics {
    /// Create at the very first line of `main`.
    pub fn new() -> Self {
        Self { start: Instant::now(), milestones: std::sync::Mutex::new(Vec::new()) }
    }

    /// Record a milestone (ms since process start).
    pub fn mark(&self, name: &str) {
        let ms = self.start.elapsed().as_millis();
        tracing::info!("milestone {name}: {ms} ms");
        if let Ok(mut v) = self.milestones.lock() {
            v.push((name.to_string(), ms));
        }
    }

    /// Elapsed ms since process start.
    pub fn elapsed_ms(&self) -> u128 {
        self.start.elapsed().as_millis()
    }

    /// Append one JSON line with the given extra key/value pairs to the
    /// metrics file and mirror it through `info!`.
    pub fn log_line(&self, extra: &[(&str, String)]) {
        use std::fmt::Write as _;
        let mut json = String::from("{");
        for (k, v) in extra {
            let _ = write!(json, "\"{k}\":{v},");
        }
        let _ = write!(json, "\"milestones\":{{");
        if let Ok(v) = self.milestones.lock() {
            for (name, ms) in v.iter() {
                let _ = write!(json, "\"{name}\":{ms},");
            }
        }
        let _ = write!(json, "}}}}");

        info!("metrics {json}");

        let path = std::env::var("OA_METRICS_FILE").unwrap_or_else(|_| "metrics.jsonl".into());
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(mut f) => {
                if let Err(e) = std::io::Write::write_all(&mut f, format!("{json}\n").as_bytes()) {
                    tracing::warn!("failed to append {path}: {e}");
                }
            }
            Err(e) => tracing::warn!("failed to open {path}: {e}"),
        }
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

/// Process memory in MiB (0 on non-Windows).
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryInfo {
    pub working_set_mb: f64,
    pub private_mb: f64,
    pub peak_working_set_mb: f64,
}

const MIB: f64 = 1024.0 * 1024.0;

/// Current process memory counters.
#[cfg(windows)]
pub fn memory() -> MemoryInfo {
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    let mut counters = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: GetCurrentProcess returns a process pseudo-handle that is valid
    // for the whole process lifetime (and must not be closed); `counters` is
    // a properly sized PROCESS_MEMORY_COUNTERS_EX with its cb field set, so
    // the API may write into it. A failed call leaves the struct at zeros.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            std::ptr::addr_of_mut!(counters).cast(),
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    };
    if ok.is_err() {
        return MemoryInfo::default();
    }
    MemoryInfo {
        working_set_mb: counters.WorkingSetSize as f64 / MIB,
        private_mb: counters.PrivateUsage as f64 / MIB,
        peak_working_set_mb: counters.PeakWorkingSetSize as f64 / MIB,
    }
}

/// Current process memory counters (not available off Windows).
#[cfg(not(windows))]
pub fn memory() -> MemoryInfo {
    MemoryInfo::default()
}

