use crate::model::{RepoGroup, Snapshot};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

const HISTORY_LEN: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortBy {
    Cpu,
    Mem,
    Gpu,
    Procs,
    Name,
}

impl SortBy {
    pub fn label(self) -> &'static str {
        match self {
            SortBy::Cpu => "CPU",
            SortBy::Mem => "MEM",
            SortBy::Gpu => "GPU",
            SortBy::Procs => "PROCS",
            SortBy::Name => "NAME",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RepoHistory {
    pub cpu: VecDeque<f64>,
    pub mem_gb: VecDeque<f64>,
    pub gpu: VecDeque<f64>,
}

impl RepoHistory {
    fn push(&mut self, cpu: f64, mem_bytes: u64, gpu: f64) {
        push_capped(&mut self.cpu, cpu);
        push_capped(
            &mut self.mem_gb,
            mem_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        );
        push_capped(&mut self.gpu, gpu);
    }
}

fn push_capped(q: &mut VecDeque<f64>, val: f64) {
    if q.len() >= HISTORY_LEN {
        q.pop_front();
    }
    q.push_back(val);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalState {
    None,
    Help,
    ConfirmKill { repo_id: String },
}

pub struct App {
    pub snapshot: Option<Snapshot>,
    pub selected_id: Option<String>,
    pub expanded: HashSet<String>,
    pub sort_by: SortBy,
    pub sort_desc: bool,
    pub show_system: bool,
    pub show_inspector: bool,
    pub paused: bool,
    pub filter_open: bool,
    pub filter_query: String,
    pub modal: ModalState,
    pub toast: Option<(String, Instant)>,
    pub scroll_offset: usize,
    pub sys_cpu_hist: VecDeque<f64>,
    pub sys_mem_hist: VecDeque<f64>,
    pub sys_gpu_hist: VecDeque<f64>,
    pub repo_hist: HashMap<String, RepoHistory>,
    pub should_quit: bool,
    pub interval_ms: u64,
}

impl App {
    pub fn new(sort_by: SortBy, show_system: bool, interval_ms: u64) -> Self {
        Self {
            snapshot: None,
            selected_id: None,
            expanded: HashSet::new(),
            sort_by,
            sort_desc: sort_by != SortBy::Name,
            show_system,
            show_inspector: true,
            paused: false,
            filter_open: false,
            filter_query: String::new(),
            modal: ModalState::None,
            toast: None,
            scroll_offset: 0,
            sys_cpu_hist: VecDeque::with_capacity(HISTORY_LEN),
            sys_mem_hist: VecDeque::with_capacity(HISTORY_LEN),
            sys_gpu_hist: VecDeque::with_capacity(HISTORY_LEN),
            repo_hist: HashMap::new(),
            should_quit: false,
            interval_ms,
        }
    }

    pub fn on_snapshot(&mut self, snap: Snapshot) {
        if self.paused {
            return;
        }

        push_capped(&mut self.sys_cpu_hist, snap.system.cpu_total_pct);
        let mem_pct = if snap.system.mem_total_bytes > 0 {
            (snap.system.mem_used_bytes as f64 / snap.system.mem_total_bytes as f64) * 100.0
        } else {
            0.0
        };
        push_capped(&mut self.sys_mem_hist, mem_pct);
        push_capped(
            &mut self.sys_gpu_hist,
            snap.system.gpu_util_pct.unwrap_or(0.0),
        );

        let mut active_ids = HashSet::with_capacity(snap.repos.len());
        for r in &snap.repos {
            active_ids.insert(r.id.clone());
            self.repo_hist.entry(r.id.clone()).or_default().push(
                r.total_cpu_pct,
                r.total_mem_bytes,
                r.total_gpu_pct,
            );
        }
        // Keep history map bounded
        if self.repo_hist.len() > 256 {
            self.repo_hist.retain(|k, _| active_ids.contains(k));
        }

        let is_first = self.snapshot.is_none();
        self.snapshot = Some(snap);

        // On first snapshot, auto-select top repo and expand it so user immediately sees the tree value
        let visible_summary: Vec<(String, bool)> = self
            .visible_repos()
            .into_iter()
            .map(|r| (r.id.clone(), r.is_system_bucket))
            .collect();
        if is_first {
            if let Some((first_id, is_sys)) = visible_summary.first() {
                self.selected_id = Some(first_id.clone());
                if !*is_sys {
                    self.expanded.insert(first_id.clone());
                }
            }
        } else if let Some(ref sel) = self.selected_id {
            if !visible_summary.iter().any(|(id, _)| id == sel) {
                self.selected_id = visible_summary.first().map(|(id, _)| id.clone());
            }
        } else {
            self.selected_id = visible_summary.first().map(|(id, _)| id.clone());
        }
    }

    pub fn visible_repos(&self) -> Vec<&RepoGroup> {
        let Some(ref snap) = self.snapshot else {
            return Vec::new();
        };
        let q = self.filter_query.trim().to_lowercase();

        let matches = |r: &&RepoGroup| -> bool {
            if !self.show_system && r.is_system_bucket {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            if r.display_name.to_lowercase().contains(&q)
                || r.root_path.to_lowercase().contains(&q)
                || r.branch
                    .as_deref()
                    .map(|b| b.to_lowercase().contains(&q))
                    .unwrap_or(false)
                || r.ports.iter().any(|p| p.to_string().contains(&q))
            {
                return true;
            }
            r.processes.iter().any(|p| {
                p.display_cmd.to_lowercase().contains(&q) || p.name.to_lowercase().contains(&q)
            })
        };

        let mut user_repos: Vec<&RepoGroup> = snap
            .repos
            .iter()
            .filter(|r| !r.is_system_bucket)
            .filter(matches)
            .collect();
        let mut sys_repos: Vec<&RepoGroup> = snap
            .repos
            .iter()
            .filter(|r| r.is_system_bucket)
            .filter(matches)
            .collect();

        let cmp = |a: &&RepoGroup, b: &&RepoGroup| {
            let ord = match self.sort_by {
                SortBy::Cpu => a
                    .total_cpu_pct
                    .partial_cmp(&b.total_cpu_pct)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.total_mem_bytes.cmp(&b.total_mem_bytes)),
                SortBy::Mem => a.total_mem_bytes.cmp(&b.total_mem_bytes).then_with(|| {
                    a.total_cpu_pct
                        .partial_cmp(&b.total_cpu_pct)
                        .unwrap_or(std::cmp::Ordering::Equal)
                }),
                SortBy::Gpu => a
                    .total_gpu_pct
                    .partial_cmp(&b.total_gpu_pct)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| {
                        a.total_cpu_pct
                            .partial_cmp(&b.total_cpu_pct)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    }),
                SortBy::Procs => a.proc_count.cmp(&b.proc_count),
                SortBy::Name => a
                    .display_name
                    .to_lowercase()
                    .cmp(&b.display_name.to_lowercase()),
            };
            if self.sort_desc {
                ord.reverse()
            } else {
                ord
            }
        };

        user_repos.sort_by(cmp);
        sys_repos.sort_by(cmp);
        user_repos.extend(sys_repos);
        user_repos
    }

    pub fn selected_repo(&self) -> Option<&RepoGroup> {
        let sel = self.selected_id.as_deref()?;
        self.visible_repos().into_iter().find(|r| r.id == sel)
    }

    pub fn move_selection(&mut self, delta: isize) {
        let visible_ids: Vec<String> = self
            .visible_repos()
            .into_iter()
            .map(|r| r.id.clone())
            .collect();
        if visible_ids.is_empty() {
            self.selected_id = None;
            return;
        }
        let cur_idx = self
            .selected_id
            .as_deref()
            .and_then(|s| visible_ids.iter().position(|id| id == s))
            .unwrap_or(0);
        let len = visible_ids.len() as isize;
        let next_idx = (cur_idx as isize + delta).rem_euclid(len) as usize;
        self.selected_id = Some(visible_ids[next_idx].clone());
    }

    pub fn toggle_expand_selected(&mut self) {
        if let Some(id) = self.selected_id.clone() {
            if !self.expanded.remove(&id) {
                self.expanded.insert(id);
            }
        }
    }

    pub fn toggle_expand_all(&mut self) {
        let ids: Vec<String> = self
            .visible_repos()
            .into_iter()
            .filter(|r| !r.is_system_bucket)
            .map(|r| r.id.clone())
            .collect();
        let any_collapsed = ids.iter().any(|id| !self.expanded.contains(id));
        if any_collapsed {
            for id in ids {
                self.expanded.insert(id);
            }
        } else {
            self.expanded.clear();
        }
    }

    pub fn set_sort(&mut self, col: SortBy) {
        if self.sort_by == col {
            self.sort_desc = !self.sort_desc;
        } else {
            self.sort_by = col;
            self.sort_desc = col != SortBy::Name;
        }
    }

    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    pub fn active_toast(&self) -> Option<&str> {
        let (msg, at) = self.toast.as_ref()?;
        if at.elapsed() < Duration::from_secs(3) {
            Some(msg.as_str())
        } else {
            None
        }
    }
}
