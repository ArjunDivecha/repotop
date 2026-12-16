// repotop | macOS resource monitor. Optional input $HOME/.tb/banner
// for the current user. No TB network access or file writes.
mod app;
mod macos;
mod model;
mod repo;
mod ui;

use app::{App, ModalState, SortBy};
use clap::{Parser, ValueEnum};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use macos::{signal_processes, MacCollector};
use model::{format_bytes, Snapshot};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use std::io::{self, Write};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

// The TB monitor refreshes separately, so a stalled Air cannot delay rendering.
fn air_banner() -> Option<String> {
    let file = std::path::PathBuf::from(std::env::var_os("HOME")?).join(".tb/banner");
    let meta = file.metadata().ok()?;
    if meta.len() > 128 || meta.modified().ok()?.elapsed().ok()?.as_secs() > 65 {
        return None;
    }
    let text = std::fs::read_to_string(file).ok()?;
    (text.starts_with("Air ") && !text.chars().any(char::is_control)).then_some(text)
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliSort {
    Cpu,
    Mem,
    Gpu,
    Procs,
    Name,
}

impl From<CliSort> for SortBy {
    fn from(s: CliSort) -> Self {
        match s {
            CliSort::Cpu => SortBy::Cpu,
            CliSort::Mem => SortBy::Mem,
            CliSort::Gpu => SortBy::Gpu,
            CliSort::Procs => SortBy::Procs,
            CliSort::Name => SortBy::Name,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "repotop",
    version,
    about = "macOS terminal resource monitor grouped by Git repository"
)]
struct Cli {
    /// Refresh interval in milliseconds
    #[arg(short, long, default_value_t = 1500)]
    interval: u64,

    /// Initial sort column
    #[arg(short, long, value_enum, default_value_t = CliSort::Cpu)]
    sort: CliSort,

    /// Hide non-repo system and shared GUI buckets on startup
    #[arg(long)]
    no_system: bool,

    /// Disable Apple Silicon GPU IORegistry sampling
    #[arg(long)]
    no_gpu: bool,

    /// Disable per-process listening TCP port inspection
    #[arg(long)]
    no_ports: bool,

    /// Disable git dirty-state checks
    #[arg(long)]
    no_dirty: bool,

    /// Only track Git repositories (do not group non-git project folders)
    #[arg(long)]
    git_only: bool,

    /// Print a single formatted table snapshot to stdout and exit
    #[arg(long)]
    once: bool,

    /// Print a single JSON snapshot to stdout and exit
    #[arg(long)]
    json: bool,

    /// Warm-up sampling window in ms for --once / --json accurate CPU & GPU deltas
    #[arg(long, default_value_t = 450)]
    warmup_ms: u64,
}

fn main() -> io::Result<()> {
    let cli = Cli::parse();
    let interval_ms = cli.interval.clamp(250, 60_000);

    if cli.once || cli.json {
        let mut collector =
            MacCollector::new(!cli.no_dirty, cli.git_only, !cli.no_gpu, !cli.no_ports);
        collector.prime();
        thread::sleep(Duration::from_millis(cli.warmup_ms.clamp(100, 5000)));
        let snap = collector.collect();
        let res = if cli.json {
            let out = serde_json::to_string_pretty(&snap).map_err(io::Error::other)?;
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{}", out)
        } else {
            print_once_table(&snap, cli.sort.into(), !cli.no_system)
        };
        return match res {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            Err(e) => Err(e),
        };
    }

    run_tui(cli, interval_ms)
}

fn print_once_table(snap: &Snapshot, sort_by: SortBy, show_system: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let sys = &snap.system;
    let mem_pct = if sys.mem_total_bytes > 0 {
        (sys.mem_used_bytes as f64 / sys.mem_total_bytes as f64) * 100.0
    } else {
        0.0
    };
    let gpu_str = sys
        .gpu_util_pct
        .map(|g| format!("{:.0}%", g))
        .unwrap_or_else(|| "n/a".into());

    writeln!(
        out,
        "repotop — {} ({}c) | CPU {:4.1}% (load {:.1}) | MEM {}/{} ({:.0}%, swap {}) | GPU {}",
        sys.chip_name,
        sys.total_cores,
        sys.cpu_total_pct,
        sys.load_avg[0],
        format_bytes(sys.mem_used_bytes),
        format_bytes(sys.mem_total_bytes),
        mem_pct,
        format_bytes(sys.swap_used_bytes),
        gpu_str
    )?;
    if let Some(air) = air_banner() {
        writeln!(out, "{air}")?;
    }
    writeln!(out, "{}", "─".repeat(106))?;
    writeln!(
        out,
        "{:<34} {:>8} {:>10} {:>7} {:>6}  TOP ACTIVITY",
        "REPOSITORY", "CPU %", "MEMORY", "GPU %", "PROCS"
    )?;
    writeln!(out, "{}", "─".repeat(106))?;

    let mut app = App::new(sort_by, show_system, 1500);
    app.on_snapshot(snap.clone());
    let mut printed_divider = false;

    for r in app.visible_repos() {
        if r.is_system_bucket && !printed_divider {
            printed_divider = true;
            writeln!(out, "{}", "┄".repeat(106))?;
        }
        let branch = if !r.is_system_bucket {
            if r.is_git_repo {
                r.branch
                    .as_deref()
                    .map(|b| format!(" [{}]", b))
                    .unwrap_or_default()
            } else {
                " [dir]".to_string()
            }
        } else {
            String::new()
        };
        let mut title = format!("{}{}", r.display_name, branch);
        if title.chars().count() > 34 {
            title = format!("{}…", title.chars().take(33).collect::<String>());
        }
        let gpu_cell = if r.total_gpu_pct >= 0.1 {
            format!("{:>6.1}%", r.total_gpu_pct)
        } else {
            format!("{:>7}", "—")
        };
        let top = r
            .processes
            .first()
            .map(|p| p.display_cmd.as_str())
            .unwrap_or("");
        let top_short = if top.chars().count() > 36 {
            format!("{}…", top.chars().take(35).collect::<String>())
        } else {
            top.to_string()
        };
        writeln!(
            out,
            "{:<34} {:>7.1}% {:>10} {} {:>6}  {}",
            title,
            r.total_cpu_pct,
            format_bytes(r.total_mem_bytes),
            gpu_cell,
            r.proc_count,
            top_short
        )?;
    }
    Ok(())
}

fn run_tui(cli: Cli, interval_ms: u64) -> io::Result<()> {
    // Ensure terminal is cleanly restored even if a panic occurs
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        prev_hook(info);
    }));

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let (tx, rx) = mpsc::channel::<Snapshot>();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();

    let check_dirty = !cli.no_dirty;
    let git_only = cli.git_only;
    let include_gpu = !cli.no_gpu;
    let include_ports = !cli.no_ports;

    let collector_handle = thread::spawn(move || {
        let mut collector = MacCollector::new(check_dirty, git_only, include_gpu, include_ports);
        collector.prime();
        // Quick initial warm-up so frame 1 shows live CPU & GPU deltas immediately
        if stop_rx.recv_timeout(Duration::from_millis(350)).is_ok() {
            return;
        }
        loop {
            let snap = collector.collect();
            if tx.send(snap).is_err() {
                break;
            }
            if stop_rx
                .recv_timeout(Duration::from_millis(interval_ms))
                .is_ok()
            {
                break;
            }
        }
    });

    let mut app = App::new(cli.sort.into(), !cli.no_system, interval_ms);

    let res = event_loop(&mut terminal, &mut app, &rx);

    let _ = stop_tx.send(());
    let _ = collector_handle.join();

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    res
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    rx: &mpsc::Receiver<Snapshot>,
) -> io::Result<()> {
    while !app.should_quit {
        // Drain any newly arrived snapshots (keep the freshest one)
        let mut latest = None;
        while let Ok(snap) = rx.try_recv() {
            latest = Some(snap);
        }
        if let Some(snap) = latest {
            app.on_snapshot(snap);
        }

        terminal.draw(|f| ui::render(f, app))?;

        if event::poll(Duration::from_millis(60))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                handle_key(app, key.code, key.modifiers);
            }
        }
    }
    Ok(())
}

fn handle_key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
        app.should_quit = true;
        return;
    }

    // Modal handling takes priority
    match app.modal.clone() {
        ModalState::Help => {
            if matches!(
                code,
                KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('h') | KeyCode::Char('q')
            ) {
                app.modal = ModalState::None;
            }
            return;
        }
        ModalState::ConfirmKill { repo_id } => {
            match code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    app.modal = ModalState::None;
                }
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    execute_kill(app, &repo_id, false);
                    app.modal = ModalState::None;
                }
                KeyCode::Char('9') => {
                    execute_kill(app, &repo_id, true);
                    app.modal = ModalState::None;
                }
                _ => {}
            }
            return;
        }
        ModalState::None => {}
    }

    // Filter typing mode
    if app.filter_open {
        match code {
            KeyCode::Esc => {
                app.filter_open = false;
                app.filter_query.clear();
            }
            KeyCode::Enter => {
                app.filter_open = false;
            }
            KeyCode::Backspace => {
                app.filter_query.pop();
            }
            KeyCode::Char(c) => {
                app.filter_query.push(c);
            }
            _ => {}
        }
        return;
    }

    // Normal navigation mode
    match code {
        KeyCode::Char('q') => app.should_quit = true,
        KeyCode::Down | KeyCode::Char('j') => app.move_selection(1),
        KeyCode::Up | KeyCode::Char('k') => app.move_selection(-1),
        KeyCode::PageDown => app.move_selection(8),
        KeyCode::PageUp => app.move_selection(-8),
        KeyCode::Enter | KeyCode::Char(' ') => app.toggle_expand_selected(),
        KeyCode::Char('e') => app.toggle_expand_all(),
        KeyCode::Char('c') => app.set_sort(SortBy::Cpu),
        KeyCode::Char('m') => app.set_sort(SortBy::Mem),
        KeyCode::Char('g') => app.set_sort(SortBy::Gpu),
        KeyCode::Char('P') => app.set_sort(SortBy::Procs),
        KeyCode::Char('n') => app.set_sort(SortBy::Name),
        KeyCode::Char('s') => app.show_system = !app.show_system,
        KeyCode::Char('i') => app.show_inspector = !app.show_inspector,
        KeyCode::Char('p') => {
            app.paused = !app.paused;
            app.set_toast(if app.paused { "Paused" } else { "Resumed" });
        }
        KeyCode::Char('/') => {
            app.filter_open = true;
        }
        KeyCode::Esc => {
            if !app.filter_query.is_empty() {
                app.filter_query.clear();
            }
        }
        KeyCode::Char('K') => {
            if let Some(sel) = app.selected_repo() {
                if sel.is_system_bucket {
                    app.set_toast("Protected bucket: cannot batch-kill system/shared GUI apps");
                } else {
                    app.modal = ModalState::ConfirmKill {
                        repo_id: sel.id.clone(),
                    };
                }
            }
        }
        KeyCode::Char('?') | KeyCode::Char('h') => {
            app.modal = ModalState::Help;
        }
        _ => {}
    }
}

fn execute_kill(app: &mut App, repo_id: &str, force: bool) {
    let Some(repo) = app
        .snapshot
        .as_ref()
        .and_then(|s| s.repos.iter().find(|r| r.id == repo_id))
    else {
        return;
    };
    if repo.is_system_bucket {
        return;
    }
    let name = repo.display_name.clone();
    let pids: Vec<i32> = repo.processes.iter().map(|p| p.pid).collect();
    let (sent, failed) = signal_processes(&pids, force);
    let sig_name = if force { "SIGKILL" } else { "SIGTERM" };
    if failed > 0 {
        app.set_toast(format!(
            "Sent {} to {} procs in {} ({} failed)",
            sig_name, sent, name, failed
        ));
    } else {
        app.set_toast(format!("Sent {} to {} procs in {}", sig_name, sent, name));
    }
}
