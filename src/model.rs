use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AttributionSource {
    Cwd,
    Args,
    Ppid,
    GuiApp,
    OtherUser,
    System,
}

impl AttributionSource {
    pub fn badge(self) -> &'static str {
        match self {
            AttributionSource::Cwd => "cwd",
            AttributionSource::Args => "args",
            AttributionSource::Ppid => "ppid",
            AttributionSource::GuiApp => "app",
            AttributionSource::OtherUser => "user",
            AttributionSource::System => "sys",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessInfo {
    pub pid: i32,
    pub ppid: i32,
    pub uid: u32,
    pub name: String,
    pub cmdline: String,
    pub display_cmd: String,
    pub cwd: Option<String>,
    pub cpu_pct: f64,
    pub mem_bytes: u64,
    pub gpu_pct: f64,
    pub age_secs: u64,
    pub ports: Vec<u16>,
    pub attribution: AttributionSource,
}

#[derive(Debug, Clone, Serialize)]
pub struct RepoGroup {
    pub id: String,
    pub display_name: String,
    pub root_path: String,
    pub branch: Option<String>,
    pub is_git_repo: bool,
    pub is_dirty: bool,
    pub is_worktree: bool,
    pub is_system_bucket: bool,
    pub total_cpu_pct: f64,
    pub total_mem_bytes: u64,
    pub total_gpu_pct: f64,
    pub proc_count: usize,
    pub max_age_secs: u64,
    pub ports: Vec<u16>,
    pub attribution_counts: BTreeMap<String, usize>,
    pub processes: Vec<ProcessInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryPressure {
    Low,
    Warn,
    Critical,
}

impl MemoryPressure {
    pub fn label(self) -> &'static str {
        match self {
            MemoryPressure::Low => "Low",
            MemoryPressure::Warn => "Warn",
            MemoryPressure::Critical => "Critical",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SystemMetrics {
    pub chip_name: String,
    pub total_cores: u32,
    pub p_cores: u32,
    pub e_cores: u32,
    pub cpu_total_pct: f64,
    pub cpu_user_pct: f64,
    pub cpu_sys_pct: f64,
    pub load_avg: [f64; 3],
    pub mem_total_bytes: u64,
    pub mem_used_bytes: u64,
    pub mem_app_bytes: u64,
    pub mem_wired_bytes: u64,
    pub mem_compressed_bytes: u64,
    pub swap_used_bytes: u64,
    pub swap_total_bytes: u64,
    pub mem_pressure: MemoryPressure,
    pub gpu_util_pct: Option<f64>,
    pub gpu_renderer_pct: Option<f64>,
    pub gpu_tiler_pct: Option<f64>,
    pub gpu_in_use_bytes: Option<u64>,
    pub gpu_alloc_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub timestamp_unix: u64,
    pub sample_duration_ms: u64,
    pub system: SystemMetrics,
    pub repos: Vec<RepoGroup>,
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.0} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

pub fn format_duration(secs: u64) -> String {
    if secs >= 86400 {
        let d = secs / 86400;
        let h = (secs % 86400) / 3600;
        format!("{}d {:02}h", d, h)
    } else if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        format!("{}h {:02}m", h, m)
    } else if secs >= 60 {
        let m = secs / 60;
        let s = secs % 60;
        format!("{}m {:02}s", m, s)
    } else {
        format!("{}s", secs)
    }
}

pub fn shorten_home(path: &str) -> String {
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() && path.starts_with(&home) {
            let rest = &path[home.len()..];
            if rest.is_empty() || rest.starts_with('/') {
                return format!("~{}", rest);
            }
        }
    }
    path.to_string()
}
