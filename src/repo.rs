use crate::model::{shorten_home, AttributionSource, ProcessInfo, RepoGroup};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const BUCKET_GUI_ID: &str = "__bucket_gui__";
pub const BUCKET_USER_ID: &str = "__bucket_user__";
pub const BUCKET_SYSTEM_ID: &str = "__bucket_system__";

const PROJECT_MARKERS: &[&str] = &[
    "pyproject.toml",
    "package.json",
    "Cargo.toml",
    "go.mod",
    "Makefile",
    "CMakeLists.txt",
    "requirements.txt",
    "uv.lock",
    ".venv",
    "CLAUDE.md",
    "AGENTS.md",
    "README.md",
];

const CONTAINER_DIR_NAMES: &[&str] = &[
    "Desktop",
    "Documents",
    "Downloads",
    "Dropbox",
    "iCloud Drive",
    "Library",
    "Applications",
    "Movies",
    "Music",
    "Pictures",
    "Public",
    "code",
    "Code",
    "projects",
    "Projects",
    "repos",
    "Repos",
    "src",
    "work",
    "Work",
    "workspace",
    "Workspace",
    "workspaces",
    "dev",
    "Dev",
    "A Working",
    "AAA Backup",
];

#[derive(Debug, Clone)]
pub struct RawProcess {
    pub pid: i32,
    pub ppid: i32,
    pub uid: u32,
    pub name: String,
    pub exe_path: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub cpu_pct: f64,
    pub mem_bytes: u64,
    pub gpu_pct: f64,
    pub age_secs: u64,
    pub ports: Vec<u16>,
}

#[derive(Debug, Clone)]
pub struct GroupMeta {
    pub root_path: String,
    pub display_name: String,
    pub branch: Option<String>,
    pub is_git_repo: bool,
    pub is_worktree: bool,
    pub is_dirty: bool,
}

#[derive(Debug, Clone)]
struct CachedPathLookup {
    repo_root: Option<PathBuf>,
    checked_at: Instant,
}

#[derive(Debug, Clone)]
struct CachedDirtyStatus {
    is_dirty: bool,
    checked_at: Instant,
}

pub struct RepoResolver {
    git_cache: HashMap<PathBuf, CachedPathLookup>,
    project_cache: HashMap<PathBuf, CachedPathLookup>,
    dirty_cache: Arc<Mutex<HashMap<PathBuf, CachedDirtyStatus>>>,
    dirty_in_flight: Arc<Mutex<BTreeSet<PathBuf>>>,
    home_dir: Option<PathBuf>,
    check_dirty: bool,
    git_only: bool,
}

impl RepoResolver {
    pub fn new(check_dirty: bool, git_only: bool) -> Self {
        let home_dir = std::env::var("HOME").ok().map(PathBuf::from);
        Self {
            git_cache: HashMap::new(),
            project_cache: HashMap::new(),
            dirty_cache: Arc::new(Mutex::new(HashMap::new())),
            dirty_in_flight: Arc::new(Mutex::new(BTreeSet::new())),
            home_dir,
            check_dirty,
            git_only,
        }
    }

    pub fn group_processes(&mut self, raw_procs: Vec<RawProcess>, my_uid: u32) -> Vec<RepoGroup> {
        let mut by_pid: HashMap<i32, usize> = HashMap::with_capacity(raw_procs.len());
        for (idx, p) in raw_procs.iter().enumerate() {
            by_pid.insert(p.pid, idx);
        }

        // Pass 1: direct attribution via cwd (git), then args/exe_path (git), then non-git project folder
        // Tuple: (root_path, attribution_source, is_git_repo)
        let mut assigned: Vec<Option<(PathBuf, AttributionSource, bool)>> =
            vec![None; raw_procs.len()];

        for (idx, p) in raw_procs.iter().enumerate() {
            if p.uid == 0 && p.cwd.is_none() && p.args.is_empty() {
                continue;
            }

            // 1a. CWD inside a git repo
            if let Some(ref cwd) = p.cwd {
                let cwd_path = Path::new(cwd);
                if !self.is_runtime_or_hidden_tool_path(cwd_path) {
                    if let Some(root) = self.find_git_root(cwd_path) {
                        assigned[idx] = Some((root, AttributionSource::Cwd, true));
                        continue;
                    }
                }
            }

            // 1b. Executable path or CLI args pointing inside a git repo
            if let Some(root) = self.find_repo_from_args(p) {
                assigned[idx] = Some((root, AttributionSource::Args, true));
                continue;
            }

            // 1c. Optional non-git project directory (e.g. a Python/Node project folder without .git)
            if !self.git_only && p.uid == my_uid {
                if let Some(ref cwd) = p.cwd {
                    let cwd_path = Path::new(cwd);
                    if let Some(proj_root) = self.find_non_git_project_root(cwd_path, p) {
                        assigned[idx] = Some((proj_root, AttributionSource::Cwd, false));
                    }
                }
            }
        }

        // Pass 2: parent-process-tree inheritance (ppid)
        for idx in 0..raw_procs.len() {
            if assigned[idx].is_some() || raw_procs[idx].uid == 0 {
                continue;
            }
            let mut cur_ppid = raw_procs[idx].ppid;
            for _ in 0..16 {
                if cur_ppid <= 1 {
                    break;
                }
                let Some(&parent_idx) = by_pid.get(&cur_ppid) else {
                    break;
                };
                if let Some((ref root, _, is_git)) = assigned[parent_idx] {
                    assigned[idx] = Some((root.clone(), AttributionSource::Ppid, is_git));
                    break;
                }
                let next_ppid = raw_procs[parent_idx].ppid;
                if next_ppid == cur_ppid {
                    break;
                }
                cur_ppid = next_ppid;
            }
        }

        // Pass 3: assemble groups
        let mut meta_cache: HashMap<(PathBuf, bool), GroupMeta> = HashMap::new();
        let mut groups: HashMap<String, RepoGroup> = HashMap::new();

        for (idx, p) in raw_procs.into_iter().enumerate() {
            let (group_id, attr, repo_root_for_fmt) =
                if let Some((root, src, is_git)) = &assigned[idx] {
                    let root_str = root.to_string_lossy().to_string();
                    let meta = meta_cache
                        .entry((root.clone(), *is_git))
                        .or_insert_with(|| {
                            if *is_git {
                                self.read_git_meta(root)
                            } else {
                                read_dir_meta(root)
                            }
                        });
                    groups.entry(root_str.clone()).or_insert_with(|| RepoGroup {
                        id: root_str.clone(),
                        display_name: meta.display_name.clone(),
                        root_path: shorten_home(&meta.root_path),
                        branch: meta.branch.clone(),
                        is_git_repo: meta.is_git_repo,
                        is_dirty: meta.is_dirty,
                        is_worktree: meta.is_worktree,
                        is_system_bucket: false,
                        total_cpu_pct: 0.0,
                        total_mem_bytes: 0,
                        total_gpu_pct: 0.0,
                        proc_count: 0,
                        max_age_secs: 0,
                        ports: Vec::new(),
                        attribution_counts: BTreeMap::new(),
                        processes: Vec::new(),
                    });
                    (root_str, *src, Some(root.as_path()))
                } else {
                    let (bucket_id, bucket_name, bucket_path, src) =
                        classify_non_repo(&p, my_uid, self.home_dir.as_deref());
                    groups
                        .entry(bucket_id.to_string())
                        .or_insert_with(|| RepoGroup {
                            id: bucket_id.to_string(),
                            display_name: bucket_name.to_string(),
                            root_path: bucket_path.to_string(),
                            branch: None,
                            is_git_repo: false,
                            is_dirty: false,
                            is_worktree: false,
                            is_system_bucket: true,
                            total_cpu_pct: 0.0,
                            total_mem_bytes: 0,
                            total_gpu_pct: 0.0,
                            proc_count: 0,
                            max_age_secs: 0,
                            ports: Vec::new(),
                            attribution_counts: BTreeMap::new(),
                            processes: Vec::new(),
                        });
                    (bucket_id.to_string(), src, None)
                };

            let cmdline = if p.args.is_empty() {
                p.name.clone()
            } else {
                p.args.join(" ")
            };
            let display_cmd = format_display_cmd(&p, repo_root_for_fmt);

            let proc_info = ProcessInfo {
                pid: p.pid,
                ppid: p.ppid,
                uid: p.uid,
                name: p.name,
                cmdline,
                display_cmd,
                cwd: p.cwd,
                cpu_pct: p.cpu_pct,
                mem_bytes: p.mem_bytes,
                gpu_pct: p.gpu_pct,
                age_secs: p.age_secs,
                ports: p.ports,
                attribution: attr,
            };

            if let Some(group) = groups.get_mut(&group_id) {
                group.total_cpu_pct += proc_info.cpu_pct;
                group.total_mem_bytes = group.total_mem_bytes.saturating_add(proc_info.mem_bytes);
                group.total_gpu_pct += proc_info.gpu_pct;
                group.proc_count += 1;
                if proc_info.age_secs > group.max_age_secs {
                    group.max_age_secs = proc_info.age_secs;
                }
                *group
                    .attribution_counts
                    .entry(attr.badge().to_string())
                    .or_insert(0) += 1;
                group.processes.push(proc_info);
            }
        }

        let mut out: Vec<RepoGroup> = groups.into_values().collect();
        for g in &mut out {
            let mut port_set = BTreeSet::new();
            for p in &g.processes {
                for &port in &p.ports {
                    port_set.insert(port);
                }
            }
            g.ports = port_set.into_iter().collect();
            g.processes.sort_by(|a, b| {
                b.cpu_pct
                    .partial_cmp(&a.cpu_pct)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| b.mem_bytes.cmp(&a.mem_bytes))
                    .then_with(|| a.pid.cmp(&b.pid))
            });
        }

        if self.git_cache.len() > 4096 {
            let cutoff = Instant::now() - Duration::from_secs(60);
            self.git_cache.retain(|_, v| v.checked_at > cutoff);
        }
        if self.project_cache.len() > 4096 {
            let cutoff = Instant::now() - Duration::from_secs(60);
            self.project_cache.retain(|_, v| v.checked_at > cutoff);
        }

        out
    }

    fn find_repo_from_args(&mut self, p: &RawProcess) -> Option<PathBuf> {
        // Check executable path (catches project-local .venv/bin/python, node_modules/.bin/*, target/release/*)
        // Skip global runtime managers (~/.nvm, ~/.pyenv, ~/.cargo, etc.)
        if let Some(ref exe) = p.exe_path {
            if let Some(root) = self.find_git_root_from_arg_path(exe) {
                return Some(root);
            }
        }

        // Skip argv[0] (already checked via exe_path or may be a symlink into ~/.nvm)
        for arg in p.args.iter().skip(1) {
            if let Some(candidate) = extract_path_candidate(arg, self.home_dir.as_deref()) {
                if let Some(root) = self.find_git_root_from_arg_path(&candidate) {
                    return Some(root);
                }
            }
        }

        None
    }

    fn find_git_root_from_arg_path(&mut self, raw_path: &str) -> Option<PathBuf> {
        let path = Path::new(raw_path);
        if !path.is_absolute()
            || is_ignored_prefix(path)
            || self.is_runtime_or_hidden_tool_path(path)
        {
            return None;
        }
        let dir = if path.is_dir() {
            path
        } else {
            path.parent().filter(|p| p.is_dir())?
        };
        let root = self.find_git_root(dir)?;
        // Never attribute via args/exe to a hidden dot-directory directly under $HOME (e.g. ~/.nvm, ~/.claude)
        if self.is_top_level_home_dotdir(&root) {
            return None;
        }
        Some(root)
    }

    pub fn find_git_root(&mut self, start_dir: &Path) -> Option<PathBuf> {
        if !start_dir.is_absolute() || is_ignored_prefix(start_dir) {
            return None;
        }

        let now = Instant::now();
        if let Some(cached) = self.git_cache.get(start_dir) {
            if now.duration_since(cached.checked_at) < Duration::from_secs(30) {
                return cached.repo_root.clone();
            }
        }

        let mut cur = Some(start_dir);
        let mut found = None;
        while let Some(dir) = cur {
            if is_ignored_prefix(dir) {
                break;
            }
            if let Some(ref home) = self.home_dir {
                if dir == home.as_path() && start_dir != home.as_path() {
                    break;
                }
            }

            if dir.join(".git").exists() {
                found = Some(dir.to_path_buf());
                break;
            }
            cur = dir.parent();
        }

        self.git_cache.insert(
            start_dir.to_path_buf(),
            CachedPathLookup {
                repo_root: found.clone(),
                checked_at: now,
            },
        );
        found
    }

    fn find_non_git_project_root(&mut self, start_dir: &Path, p: &RawProcess) -> Option<PathBuf> {
        if !start_dir.is_absolute()
            || is_ignored_prefix(start_dir)
            || self.is_runtime_or_hidden_tool_path(start_dir)
        {
            return None;
        }
        if let Some(ref home) = self.home_dir {
            if start_dir == home.as_path() {
                return None;
            }
            // Ignore ~/Library, ~/Applications, ~/Desktop, ~/Downloads, etc. directly
            if let Ok(rel) = start_dir.strip_prefix(home) {
                let first = rel.components().next()?.as_os_str().to_string_lossy();
                if first.starts_with('.') || first == "Library" || first == "Applications" {
                    return None;
                }
            }
        }

        // Skip if this is a macOS GUI app bundle whose cwd just happened to stay somewhere
        if is_gui_app_exe(p.exe_path.as_deref(), self.home_dir.as_deref()) {
            return None;
        }

        let now = Instant::now();
        if let Some(cached) = self.project_cache.get(start_dir) {
            if now.duration_since(cached.checked_at) < Duration::from_secs(30) {
                return cached.repo_root.clone();
            }
        }

        // Walk up looking for a project marker, stopping before $HOME and generic container folders
        let mut cur = Some(start_dir);
        let mut found: Option<PathBuf> = None;
        while let Some(dir) = cur {
            if is_ignored_prefix(dir) {
                break;
            }
            if let Some(ref home) = self.home_dir {
                if dir == home.as_path() {
                    break;
                }
            }
            if is_container_dir(dir) {
                break;
            }
            if PROJECT_MARKERS.iter().any(|m| dir.join(m).exists()) {
                found = Some(dir.to_path_buf());
                // Keep walking up one more level? No, take the nearest project root marker.
                break;
            }
            cur = dir.parent();
        }

        // Fallback: if no marker was found, still attribute meaningful project folders
        // (e.g. an active script or workspace folder strictly inside a container like ~/code/my-exp)
        if found.is_none() && !is_container_dir(start_dir) {
            let meaningful_load = p.mem_bytes >= 100 * 1024 * 1024
                || p.cpu_pct >= 1.0
                || p.gpu_pct >= 0.5
                || !p.ports.is_empty();
            if meaningful_load {
                found = Some(start_dir.to_path_buf());
            }
        }

        self.project_cache.insert(
            start_dir.to_path_buf(),
            CachedPathLookup {
                repo_root: found.clone(),
                checked_at: now,
            },
        );
        found
    }

    fn is_top_level_home_dotdir(&self, path: &Path) -> bool {
        let Some(ref home) = self.home_dir else {
            return false;
        };
        if let Ok(rel) = path.strip_prefix(home) {
            let mut comps = rel.components();
            if let Some(first) = comps.next() {
                if comps.next().is_none() && first.as_os_str().to_string_lossy().starts_with('.') {
                    return true;
                }
            }
        }
        false
    }

    fn is_runtime_or_hidden_tool_path(&self, path: &Path) -> bool {
        let s = path.to_string_lossy();
        if s.contains("/.nvm/")
            || s.contains("/.pyenv/")
            || s.contains("/.rbenv/")
            || s.contains("/.rustup/")
            || s.contains("/.cargo/")
            || s.contains("/.asdf/")
            || s.contains("/.mise/")
            || s.contains("/.local/share/")
            || s.contains("/.local/state/")
            || s.contains("/.cache/")
            || s.contains("/.Trash/")
            || s.contains("/.claude/")
            || s.contains("/.cmuxterm/")
            || s.contains("/.codex/")
            || s.contains("/.gemini/")
            || s.contains("/.cursor/")
            || s.contains("/.antigravity/")
            || s.contains("/.mtplx/")
            || s.contains("/.oh-my-zsh/")
        {
            return true;
        }
        if let Some(ref home) = self.home_dir {
            if let Ok(rel) = path.strip_prefix(home) {
                if let Some(first) = rel.components().next() {
                    let f = first.as_os_str().to_string_lossy();
                    if matches!(
                        f.as_ref(),
                        ".nvm"
                            | ".pyenv"
                            | ".rbenv"
                            | ".rustup"
                            | ".cargo"
                            | ".asdf"
                            | ".mise"
                            | ".local"
                            | ".cache"
                            | ".Trash"
                            | ".claude"
                            | ".cmuxterm"
                            | ".codex"
                            | ".gemini"
                            | ".cursor"
                            | ".antigravity"
                            | ".mtplx"
                            | ".oh-my-zsh"
                            | ".npm"
                            | ".bun"
                            | ".pnpm"
                    ) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn read_git_meta(&mut self, root: &Path) -> GroupMeta {
        let dot_git = root.join(".git");
        let base_name = root
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| root.to_string_lossy().to_string());

        let mut is_worktree = false;
        let mut display_name = base_name.clone();
        let mut git_dir = dot_git.clone();

        if dot_git.is_file() {
            if let Ok(contents) = fs::read_to_string(&dot_git) {
                if let Some(rest) = contents.trim().strip_prefix("gitdir:") {
                    let gd_raw = rest.trim();
                    let gd_path = if Path::new(gd_raw).is_absolute() {
                        PathBuf::from(gd_raw)
                    } else {
                        root.join(gd_raw)
                    };
                    if gd_path.to_string_lossy().contains("/.git/worktrees/") {
                        is_worktree = true;
                        if let Some(main_repo_name) = extract_worktree_parent_name(&gd_path) {
                            if main_repo_name != base_name {
                                display_name = format!("{}@{}", main_repo_name, base_name);
                            }
                        }
                    }
                    git_dir = gd_path;
                }
            }
        }

        let branch = read_git_head_branch(&git_dir);
        let is_dirty = if self.check_dirty {
            self.is_repo_dirty(root)
        } else {
            false
        };

        GroupMeta {
            root_path: root.to_string_lossy().to_string(),
            display_name,
            branch,
            is_git_repo: true,
            is_worktree,
            is_dirty,
        }
    }

    fn is_repo_dirty(&mut self, root: &Path) -> bool {
        let now = Instant::now();
        let cached_val = {
            let guard = self.dirty_cache.lock().unwrap();
            guard.get(root).map(|c| {
                let fresh = now.duration_since(c.checked_at) < Duration::from_secs(20);
                (c.is_dirty, fresh)
            })
        };

        if let Some((dirty, true)) = cached_val {
            return dirty;
        }

        // Refresh dirty status asynchronously so 50+ repos never block the TUI frame
        let should_spawn = {
            let mut inflight = self.dirty_in_flight.lock().unwrap();
            if inflight.len() < 16 && !inflight.contains(root) {
                inflight.insert(root.to_path_buf());
                true
            } else {
                false
            }
        };

        if should_spawn {
            let root_owned = root.to_path_buf();
            let cache = Arc::clone(&self.dirty_cache);
            let inflight = Arc::clone(&self.dirty_in_flight);
            std::thread::spawn(move || {
                let dirty = Command::new("git")
                    .args(["status", "--porcelain", "-uno"])
                    .current_dir(&root_owned)
                    .output()
                    .map(|out| out.status.success() && !out.stdout.is_empty())
                    .unwrap_or(false);
                if let Ok(mut guard) = cache.lock() {
                    guard.insert(
                        root_owned.clone(),
                        CachedDirtyStatus {
                            is_dirty: dirty,
                            checked_at: Instant::now(),
                        },
                    );
                }
                if let Ok(mut guard) = inflight.lock() {
                    guard.remove(&root_owned);
                }
            });
        }

        cached_val.map(|(d, _)| d).unwrap_or(false)
    }
}

fn read_dir_meta(root: &Path) -> GroupMeta {
    let base_name = root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| root.to_string_lossy().to_string());
    // If parent is also meaningful (not a generic container), show `parent/name` for clarity
    let display_name = match root.parent() {
        Some(parent) if !is_container_dir(parent) => {
            let pname = parent
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if !pname.is_empty() && pname != "/" && !pname.starts_with('.') {
                format!("{}/{}", pname, base_name)
            } else {
                base_name
            }
        }
        _ => base_name,
    };

    GroupMeta {
        root_path: root.to_string_lossy().to_string(),
        display_name,
        branch: None,
        is_git_repo: false,
        is_worktree: false,
        is_dirty: false,
    }
}

fn is_container_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return true;
    };
    CONTAINER_DIR_NAMES.contains(&name)
}

fn is_ignored_prefix(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s == "/"
        || s.starts_with("/System")
        || s.starts_with("/Library")
        || s.starts_with("/Applications")
        || s.starts_with("/usr")
        || s.starts_with("/bin")
        || s.starts_with("/sbin")
        || s.starts_with("/dev")
        || s.starts_with("/private/var")
        || s.starts_with("/private/tmp")
        || s.starts_with("/tmp")
        || s.starts_with("/opt/homebrew")
}

fn is_gui_app_exe(exe_path: Option<&str>, home_dir: Option<&Path>) -> bool {
    let Some(exe) = exe_path else {
        return false;
    };
    if exe.starts_with("/Applications/") || exe.starts_with("/System/Applications/") {
        return true;
    }
    if let Some(home) = home_dir {
        let user_apps = format!("{}/Applications/", home.to_string_lossy());
        if exe.starts_with(&user_apps) {
            return true;
        }
    }
    // Exclude Python.framework/.../Python.app and similar CLI runtime bundles
    if exe.contains(".framework/") || exe.contains("/Cellar/") || exe.contains("/.venv/") {
        return false;
    }
    exe.contains(".app/Contents/MacOS/")
}

fn extract_path_candidate(arg: &str, home_dir: Option<&Path>) -> Option<String> {
    let trimmed = arg.trim_matches(|c| c == '"' || c == '\'');
    if trimmed.is_empty() {
        return None;
    }

    let val = if let Some((_, rhs)) = trimmed.split_once('=') {
        rhs.trim_matches(|c| c == '"' || c == '\'')
    } else {
        trimmed
    };

    let val = val.strip_prefix("file://").unwrap_or(val);

    if val.starts_with('/') && val.len() > 2 {
        return Some(val.to_string());
    }

    if let Some(rest) = val.strip_prefix("~/") {
        if let Some(home) = home_dir {
            return Some(home.join(rest).to_string_lossy().to_string());
        }
    }

    None
}

fn extract_worktree_parent_name(git_dir: &Path) -> Option<String> {
    let s = git_dir.to_string_lossy();
    let (prefix, _) = s.split_once("/.git/worktrees/")?;
    Path::new(prefix)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
}

fn read_git_head_branch(git_dir: &Path) -> Option<String> {
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let line = head.lines().next()?.trim();
    if let Some(r) = line.strip_prefix("ref: refs/heads/") {
        Some(r.to_string())
    } else if let Some(r) = line.strip_prefix("ref: ") {
        Some(r.to_string())
    } else if line.len() >= 7 {
        Some(format!("@{}", &line[..7]))
    } else {
        None
    }
}

fn classify_non_repo(
    p: &RawProcess,
    my_uid: u32,
    home_dir: Option<&Path>,
) -> (&'static str, &'static str, &'static str, AttributionSource) {
    let exe = p.exe_path.as_deref().unwrap_or("");
    if p.uid == 0
        || p.uid < 500
        || exe.starts_with("/System/Library/")
        || exe.starts_with("/usr/libexec/")
        || exe.starts_with("/sbin/")
        || exe.starts_with("/usr/sbin/")
    {
        return (
            BUCKET_SYSTEM_ID,
            "[macOS System & Daemons]",
            "/System (kernel & OS services)",
            AttributionSource::System,
        );
    }

    if is_gui_app_exe(p.exe_path.as_deref(), home_dir)
        || (p.uid == my_uid && p.name.contains("Helper ("))
    {
        return (
            BUCKET_GUI_ID,
            "[Browsers & GUI Apps]",
            "/Applications (shared user apps)",
            AttributionSource::GuiApp,
        );
    }

    (
        BUCKET_USER_ID,
        "[Other User Processes]",
        "~ (non-repo shells & tools)",
        AttributionSource::OtherUser,
    )
}

fn format_display_cmd(p: &RawProcess, repo_root: Option<&Path>) -> String {
    if p.args.is_empty() {
        return p.name.clone();
    }

    let mut parts: Vec<String> = Vec::with_capacity(p.args.len().min(6));
    let root_prefix = repo_root.map(|r| format!("{}/", r.to_string_lossy()));

    for (i, arg) in p.args.iter().take(8).enumerate() {
        if i == 0 {
            let base = Path::new(arg)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| arg.clone());
            parts.push(base);
        } else if let Some(ref prefix) = root_prefix {
            if let Some(rel) = arg.strip_prefix(prefix) {
                parts.push(rel.to_string());
            } else {
                parts.push(shorten_home(arg));
            }
        } else {
            parts.push(shorten_home(arg));
        }
    }

    let joined = parts.join(" ");
    if joined.trim().is_empty() {
        p.name.clone()
    } else {
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_test_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        // Use a non-/tmp path or explicit root? Note: on macOS temp_dir is /var/folders/...
        let dir = std::env::temp_dir().join(format!("repotop_test_{}_{}", tag, nanos));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_git_root_and_worktree_resolution() {
        let base = temp_test_dir("gitroot");
        let main_repo = base.join("alpha-engine");
        let nested = main_repo.join("src/models");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(main_repo.join(".git/worktrees/exp-v2")).unwrap();
        fs::write(main_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            main_repo.join(".git/worktrees/exp-v2/HEAD"),
            "ref: refs/heads/feat/vol-target\n",
        )
        .unwrap();

        let wt_dir = base.join("exp-v2");
        fs::create_dir_all(&wt_dir).unwrap();
        fs::write(
            wt_dir.join(".git"),
            format!(
                "gitdir: {}\n",
                main_repo.join(".git/worktrees/exp-v2").display()
            ),
        )
        .unwrap();

        let mut resolver = RepoResolver::new(false, false);
        assert_eq!(resolver.find_git_root(&nested), Some(main_repo.clone()));
        assert_eq!(resolver.find_git_root(&wt_dir), Some(wt_dir.clone()));

        let main_meta = resolver.read_git_meta(&main_repo);
        assert_eq!(main_meta.display_name, "alpha-engine");
        assert_eq!(main_meta.branch.as_deref(), Some("main"));
        assert!(!main_meta.is_worktree);

        let wt_meta = resolver.read_git_meta(&wt_dir);
        assert_eq!(wt_meta.display_name, "alpha-engine@exp-v2");
        assert_eq!(wt_meta.branch.as_deref(), Some("feat/vol-target"));
        assert!(wt_meta.is_worktree);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_attribution_cwd_args_and_ppid() {
        let base = temp_test_dir("attr");
        let repo = base.join("my-service");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(repo.join(".git/HEAD"), "ref: refs/heads/dev\n").unwrap();
        let script = repo.join("train.py");
        fs::write(&script, "print('hi')\n").unwrap();

        let procs = vec![
            RawProcess {
                pid: 100,
                ppid: 1,
                uid: 501,
                name: "python3".into(),
                exe_path: Some("/usr/bin/python3".into()),
                args: vec!["/usr/bin/python3".into(), script.to_string_lossy().into()],
                cwd: Some("/tmp".into()),
                cpu_pct: 80.0,
                mem_bytes: 500_000_000,
                gpu_pct: 25.0,
                age_secs: 120,
                ports: vec![8000],
            },
            RawProcess {
                pid: 101,
                ppid: 100,
                uid: 501,
                name: "python3".into(),
                exe_path: Some("/usr/bin/python3".into()),
                args: vec!["/usr/bin/python3".into(), "-c".into(), "worker()".into()],
                cwd: Some("/tmp".into()),
                cpu_pct: 40.0,
                mem_bytes: 250_000_000,
                gpu_pct: 0.0,
                age_secs: 118,
                ports: vec![],
            },
        ];

        let mut resolver = RepoResolver::new(false, false);
        let groups = resolver.group_processes(procs, 501);
        assert_eq!(groups.len(), 1);
        let g = &groups[0];
        assert_eq!(g.display_name, "my-service");
        assert_eq!(g.proc_count, 2);
        assert!((g.total_cpu_pct - 120.0).abs() < 0.01);
        assert_eq!(g.total_mem_bytes, 750_000_000);
        assert_eq!(g.ports, vec![8000]);
        assert_eq!(g.processes[0].attribution, AttributionSource::Args);
        assert_eq!(g.processes[1].attribution, AttributionSource::Ppid);
        assert_eq!(g.processes[0].display_cmd, "python3 train.py");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_python_framework_app_is_not_gui_app() {
        let py = "/opt/homebrew/Cellar/python@3.12/3.12.7/Frameworks/Python.framework/Versions/3.12/Resources/Python.app/Contents/MacOS/Python";
        assert!(!is_gui_app_exe(Some(py), None));
        assert!(is_gui_app_exe(
            Some("/Applications/Arc.app/Contents/MacOS/Arc"),
            None
        ));
    }
}
