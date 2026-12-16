use crate::app::{App, ModalState, SortBy};
use crate::model::{
    format_bytes, format_duration, AttributionSource, MemoryPressure, ProcessInfo, RepoGroup,
};
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;
use std::collections::{BTreeSet, VecDeque};

const BG_PANEL: Color = Color::Rgb(16, 20, 31);
const BG_ROW_SEL: Color = Color::Rgb(27, 36, 56);
const BG_CHILD: Color = Color::Rgb(13, 17, 26);
const BORDER_DIM: Color = Color::Rgb(42, 52, 74);
const BORDER_FOCUS: Color = Color::Rgb(70, 88, 126);
const TEXT_MAIN: Color = Color::Rgb(220, 227, 240);
const TEXT_DIM: Color = Color::Rgb(123, 136, 168);
const TEXT_MUTED: Color = Color::Rgb(78, 89, 118);
const CYAN: Color = Color::Rgb(88, 209, 235);
const GREEN: Color = Color::Rgb(105, 219, 124);
const PURPLE: Color = Color::Rgb(177, 151, 252);
const AMBER: Color = Color::Rgb(255, 209, 102);
const RED: Color = Color::Rgb(255, 107, 107);
const BLUE: Color = Color::Rgb(116, 192, 252);
const PINK: Color = Color::Rgb(247, 131, 172);

const SPARKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

enum TableLine<'a> {
    Repo {
        repo: &'a RepoGroup,
        selected: bool,
        expanded: bool,
    },
    Proc {
        proc_info: &'a ProcessInfo,
        is_last: bool,
        parent_selected: bool,
        is_system: bool,
    },
    Divider,
}

pub fn render(f: &mut Frame, app: &mut App) {
    let area = f.area();
    if area.width < 40 || area.height < 12 {
        let msg = Paragraph::new("Terminal too small for repotop (need >= 40x12)")
            .alignment(Alignment::Center)
            .style(Style::default().fg(AMBER));
        f.render_widget(msg, area);
        return;
    }

    let Some(snap) = app.snapshot.clone() else {
        let loading = Paragraph::new("Sampling macOS processes & Git repositories...")
            .alignment(Alignment::Center)
            .style(Style::default().fg(CYAN));
        f.render_widget(loading, centered_rect(60, 20, area));
        return;
    };

    let wide = area.width >= 96;
    let hw_height = if wide { 5 } else { 3 };
    let filter_height = if app.filter_open || !app.filter_query.is_empty() {
        3
    } else {
        0
    };
    let inspector_height = if app.show_inspector && area.height >= 22 {
        6
    } else {
        0
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),                // Top title line
            Constraint::Length(hw_height),        // Hardware panels
            Constraint::Length(1),                // Summary strip
            Constraint::Length(filter_height),    // Optional filter bar
            Constraint::Min(7),                   // Main repo table
            Constraint::Length(inspector_height), // Optional inspector split
            Constraint::Length(1),                // Keybinding footer
        ])
        .split(area);

    render_top_banner(f, chunks[0], app, &snap);
    render_hardware(f, chunks[1], app, &snap, wide);
    render_summary_strip(f, chunks[2], &snap);
    if filter_height > 0 {
        render_filter_bar(f, chunks[3], app);
    }
    render_repo_table(f, chunks[4], app);
    if inspector_height > 0 {
        render_inspector(f, chunks[5], app);
    }
    render_footer(f, chunks[6], app);

    if let Some(toast) = app.active_toast() {
        render_toast(f, area, toast);
    }

    match &app.modal {
        ModalState::None => {}
        ModalState::Help => render_help_modal(f, area),
        ModalState::ConfirmKill { repo_id } => render_kill_modal(f, area, app, repo_id),
    }
}

fn render_top_banner(f: &mut Frame, area: Rect, app: &App, snap: &crate::model::Snapshot) {
    let sys = &snap.system;
    let mem_gb = sys.mem_total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let cores_str = if sys.e_cores > 0 {
        format!("{}c ({}P+{}E)", sys.total_cores, sys.p_cores, sys.e_cores)
    } else {
        format!("{}c", sys.total_cores)
    };
    let left = format!(
        " repotop  {} · {} · {:.0} GB",
        sys.chip_name, cores_str, mem_gb
    );

    let (status_dot, status_text, status_color) = if app.paused {
        ("● ", "PAUSED", AMBER)
    } else {
        ("● ", "LIVE", GREEN)
    };
    let right = format!(
        "{}{} {:.1}s ({}ms) ",
        status_dot,
        status_text,
        app.interval_ms as f64 / 1000.0,
        snap.sample_duration_ms
    );

    let mut pad =
        (area.width as usize).saturating_sub(left.chars().count() + right.chars().count());
    let air = crate::air_banner()
        .map(|text| format!(" · {text}"))
        .filter(|text| text.chars().count() < pad)
        .unwrap_or_default();
    pad -= air.chars().count();
    let line = Line::from(vec![
        Span::styled(
            " repotop",
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {} · {} · {:.0} GB", sys.chip_name, cores_str, mem_gb),
            Style::default().fg(TEXT_DIM),
        ),
        Span::styled(air, Style::default().fg(CYAN)),
        Span::raw(" ".repeat(pad)),
        Span::styled(status_dot, Style::default().fg(status_color)),
        Span::styled(
            format!(
                "{} {:.1}s ({}ms) ",
                status_text,
                app.interval_ms as f64 / 1000.0,
                snap.sample_duration_ms
            ),
            Style::default().fg(TEXT_DIM),
        ),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn render_hardware(
    f: &mut Frame,
    area: Rect,
    app: &App,
    snap: &crate::model::Snapshot,
    wide: bool,
) {
    let sys = &snap.system;

    let mut repo_cpu = 0.0;
    let mut all_cpu = 0.0;
    let mut repo_mem = 0u64;
    let mut repo_gpu = 0.0;
    let mut all_gpu = 0.0;

    for r in &snap.repos {
        all_cpu += r.total_cpu_pct;
        all_gpu += r.total_gpu_pct;
        if !r.is_system_bucket {
            repo_cpu += r.total_cpu_pct;
            repo_mem = repo_mem.saturating_add(r.total_mem_bytes);
            repo_gpu += r.total_gpu_pct;
        }
    }

    let cpu_repo_share = if all_cpu > 0.1 {
        ((repo_cpu / all_cpu) * 100.0).min(100.0)
    } else {
        0.0
    };
    let gpu_repo_share = if all_gpu > 0.1 {
        ((repo_gpu / all_gpu) * 100.0).min(100.0)
    } else {
        0.0
    };

    if !wide {
        // Compact single bordered box for narrow split panes
        let mem_pct = if sys.mem_total_bytes > 0 {
            (sys.mem_used_bytes as f64 / sys.mem_total_bytes as f64) * 100.0
        } else {
            0.0
        };
        let gpu_str = sys
            .gpu_util_pct
            .map(|g| format!("{:.0}%", g))
            .unwrap_or_else(|| "n/a".into());
        let line = Line::from(vec![
            Span::styled(
                "CPU ",
                Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{:4.1}%", sys.cpu_total_pct),
                Style::default().fg(TEXT_MAIN),
            ),
            Span::styled(
                format!(" (repos {:.0}%)  ", cpu_repo_share),
                Style::default().fg(TEXT_DIM),
            ),
            Span::styled(
                "MEM ",
                Style::default().fg(GREEN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{} ({:.0}%)", format_bytes(sys.mem_used_bytes), mem_pct),
                Style::default().fg(TEXT_MAIN),
            ),
            Span::styled(
                format!(" (repos {})  ", format_bytes(repo_mem)),
                Style::default().fg(TEXT_DIM),
            ),
            Span::styled(
                "GPU ",
                Style::default().fg(PURPLE).add_modifier(Modifier::BOLD),
            ),
            Span::styled(gpu_str, Style::default().fg(TEXT_MAIN)),
        ]);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(BORDER_DIM))
            .style(Style::default().bg(BG_PANEL));
        f.render_widget(Paragraph::new(line).block(block), area);
        return;
    }

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Ratio(1, 3),
            Constraint::Ratio(1, 3),
            Constraint::Ratio(1, 3),
        ])
        .split(area);

    // 1. CPU Box
    let bar_w = (cols[0].width as usize).saturating_sub(4).clamp(10, 28);
    let cpu_color = if sys.cpu_total_pct >= 80.0 {
        RED
    } else if sys.cpu_total_pct >= 55.0 {
        AMBER
    } else {
        CYAN
    };
    let cpu_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER_DIM))
        .style(Style::default().bg(BG_PANEL))
        .title(Line::from(vec![
            Span::styled(
                " CPU ",
                Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("load {:.1} ", sys.load_avg[0]),
                Style::default().fg(TEXT_DIM),
            ),
        ]));
    let cpu_lines = vec![
        Line::from(vec![
            Span::styled(
                format!("{:5.1}% ", sys.cpu_total_pct),
                Style::default().fg(cpu_color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("usr {:.0}% · sys {:.0}%", sys.cpu_user_pct, sys.cpu_sys_pct),
                Style::default().fg(TEXT_DIM),
            ),
        ]),
        ascii_bar_line(sys.cpu_total_pct, bar_w, cpu_color),
        Line::from(vec![
            Span::styled("Repos: ", Style::default().fg(TEXT_DIM)),
            Span::styled(
                format!("{:3.0}% ", cpu_repo_share),
                Style::default().fg(TEXT_MAIN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                sparkline(&app.sys_cpu_hist, Some(100.0)),
                Style::default().fg(CYAN),
            ),
        ]),
    ];
    f.render_widget(Paragraph::new(cpu_lines).block(cpu_block), cols[0]);

    // 2. MEMORY Box
    let mem_pct = if sys.mem_total_bytes > 0 {
        (sys.mem_used_bytes as f64 / sys.mem_total_bytes as f64) * 100.0
    } else {
        0.0
    };
    let pressure_color = match sys.mem_pressure {
        MemoryPressure::Low => GREEN,
        MemoryPressure::Warn => AMBER,
        MemoryPressure::Critical => RED,
    };
    let mem_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER_DIM))
        .style(Style::default().bg(BG_PANEL))
        .title(Line::from(vec![
            Span::styled(
                " MEMORY ",
                Style::default().fg(GREEN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("pressure:{} ", sys.mem_pressure.label()),
                Style::default().fg(pressure_color),
            ),
        ]));
    let mem_lines = vec![
        Line::from(vec![
            Span::styled(
                format!("{} ", format_bytes(sys.mem_used_bytes)),
                Style::default().fg(GREEN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "{:.0}% · swap {}",
                    mem_pct,
                    format_bytes(sys.swap_used_bytes)
                ),
                Style::default().fg(TEXT_DIM),
            ),
        ]),
        ascii_bar_line(mem_pct, bar_w, if mem_pct > 85.0 { AMBER } else { GREEN }),
        Line::from(vec![
            Span::styled("Repos: ", Style::default().fg(TEXT_DIM)),
            Span::styled(
                format!("{} ", format_bytes(repo_mem)),
                Style::default().fg(TEXT_MAIN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                sparkline(&app.sys_mem_hist, Some(100.0)),
                Style::default().fg(GREEN),
            ),
        ]),
    ];
    f.render_widget(Paragraph::new(mem_lines).block(mem_block), cols[1]);

    // 3. GPU Box
    let gpu_pct = sys.gpu_util_pct.unwrap_or(0.0);
    let gpu_mem_label = sys
        .gpu_in_use_bytes
        .map(|b| format!("in-use {} ", format_bytes(b)))
        .unwrap_or_else(|| "Metal ".into());
    let gpu_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER_DIM))
        .style(Style::default().bg(BG_PANEL))
        .title(Line::from(vec![
            Span::styled(
                " GPU ",
                Style::default().fg(PURPLE).add_modifier(Modifier::BOLD),
            ),
            Span::styled(gpu_mem_label, Style::default().fg(TEXT_DIM)),
        ]));
    let gpu_sub = match (sys.gpu_renderer_pct, sys.gpu_tiler_pct) {
        (Some(r), Some(t)) => format!("rend {:.0}% · tiler {:.0}%", r, t),
        _ => "Apple Silicon / Metal".into(),
    };
    let gpu_lines = vec![
        Line::from(vec![
            Span::styled(
                sys.gpu_util_pct
                    .map(|g| format!("{:5.1}% ", g))
                    .unwrap_or_else(|| "  n/a ".into()),
                Style::default().fg(PURPLE).add_modifier(Modifier::BOLD),
            ),
            Span::styled(gpu_sub, Style::default().fg(TEXT_DIM)),
        ]),
        ascii_bar_line(gpu_pct, bar_w, PURPLE),
        Line::from(vec![
            Span::styled("Repos: ", Style::default().fg(TEXT_DIM)),
            Span::styled(
                format!("{:3.0}% ", gpu_repo_share),
                Style::default().fg(TEXT_MAIN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                sparkline(&app.sys_gpu_hist, Some(100.0)),
                Style::default().fg(PURPLE),
            ),
        ]),
    ];
    f.render_widget(Paragraph::new(gpu_lines).block(gpu_block), cols[2]);
}

fn render_summary_strip(f: &mut Frame, area: Rect, snap: &crate::model::Snapshot) {
    let mut active_repos = 0usize;
    let mut repo_procs = 0usize;
    let mut ports = BTreeSet::new();
    for r in &snap.repos {
        if !r.is_system_bucket {
            active_repos += 1;
            repo_procs += r.proc_count;
            for &p in &r.ports {
                ports.insert(p);
            }
        }
    }
    let ports_str: String = if ports.is_empty() {
        "none".into()
    } else {
        ports
            .iter()
            .take(6)
            .map(|p| format!(":{}", p))
            .collect::<Vec<_>>()
            .join(" ")
    };

    let line = Line::from(vec![
        Span::styled(" Tracked: ", Style::default().fg(TEXT_DIM)),
        Span::styled(
            format!("{} repos", active_repos),
            Style::default().fg(TEXT_MAIN).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" ({} procs)  │  Ports: ", repo_procs),
            Style::default().fg(TEXT_DIM),
        ),
        Span::styled(ports_str, Style::default().fg(GREEN)),
        Span::styled("  │  Match: ", Style::default().fg(TEXT_DIM)),
        Span::styled("■cwd ", Style::default().fg(CYAN)),
        Span::styled("■args ", Style::default().fg(BLUE)),
        Span::styled("■ppid", Style::default().fg(PURPLE)),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn render_filter_bar(f: &mut Frame, area: Rect, app: &App) {
    let border_col = if app.filter_open { CYAN } else { BORDER_DIM };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_col))
        .title(Span::styled(
            if app.filter_open {
                " FILTER (Enter to apply, Esc to clear) "
            } else {
                " FILTER ACTIVE (/ to edit, Esc to clear) "
            },
            Style::default().fg(CYAN),
        ));
    let cursor = if app.filter_open { "█" } else { "" };
    let text = Line::from(vec![
        Span::styled(
            " / ",
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
        ),
        Span::styled(&app.filter_query, Style::default().fg(TEXT_MAIN)),
        Span::styled(cursor, Style::default().fg(CYAN)),
    ]);
    f.render_widget(Paragraph::new(text).block(block), area);
}

fn render_repo_table(f: &mut Frame, area: Rect, app: &mut App) {
    let sort_arrow = if app.sort_desc { "▼" } else { "▲" };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER_FOCUS))
        .style(Style::default().bg(BG_PANEL))
        .title(Line::from(vec![
            Span::styled(
                " REPOSITORIES ",
                Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
            ),
            Span::styled("· grouped by git root ", Style::default().fg(TEXT_DIM)),
        ]))
        .title_top(
            Line::from(Span::styled(
                format!(" sorted by {} {} ", app.sort_by.label(), sort_arrow),
                Style::default().fg(TEXT_DIM),
            ))
            .alignment(Alignment::Right),
        );

    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height < 2 || inner.width < 30 {
        return;
    }

    let w = inner.width as usize;
    let show_activity = w >= 92;
    let cpu_w: usize = 9;
    let mem_w: usize = 10;
    let gpu_w: usize = 8;
    let proc_w: usize = 6;
    let act_w: usize = if show_activity {
        (w / 4).clamp(18, 34)
    } else {
        0
    };
    let name_w = w.saturating_sub(cpu_w + mem_w + gpu_w + proc_w + act_w + 5);

    // Header row
    let hdr_style = |col: SortBy| {
        if app.sort_by == col {
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(TEXT_DIM).add_modifier(Modifier::BOLD)
        }
    };
    let h_label = |col: SortBy, text: &str| {
        if app.sort_by == col {
            format!("{}{}", text, sort_arrow)
        } else {
            text.to_string()
        }
    };

    let mut hdr_spans = vec![
        Span::styled(
            format!(
                " {:<width$}",
                truncate_str(
                    &h_label(SortBy::Name, "REPOSITORY / PROCESS TREE"),
                    name_w.saturating_sub(1)
                ),
                width = name_w
            ),
            hdr_style(SortBy::Name),
        ),
        Span::styled(
            format!("{:>width$} ", h_label(SortBy::Cpu, "CPU %"), width = cpu_w),
            hdr_style(SortBy::Cpu),
        ),
        Span::styled(
            format!("{:>width$} ", h_label(SortBy::Mem, "MEMORY"), width = mem_w),
            hdr_style(SortBy::Mem),
        ),
        Span::styled(
            format!("{:>width$} ", h_label(SortBy::Gpu, "GPU %"), width = gpu_w),
            hdr_style(SortBy::Gpu),
        ),
        Span::styled(
            format!(
                "{:>width$} ",
                h_label(SortBy::Procs, "PROCS"),
                width = proc_w
            ),
            hdr_style(SortBy::Procs),
        ),
    ];
    if show_activity {
        hdr_spans.push(Span::styled(
            format!(
                " {:<width$}",
                "TOP ACTIVITY",
                width = act_w.saturating_sub(1)
            ),
            Style::default().fg(TEXT_DIM).add_modifier(Modifier::BOLD),
        ));
    }

    let hdr_rect = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: 1,
    };
    f.render_widget(Paragraph::new(Line::from(hdr_spans)), hdr_rect);

    // Build flattened display rows
    let visible = app.visible_repos();
    let mut rows: Vec<TableLine> = Vec::new();
    let mut selected_line_idx: Option<usize> = None;
    let mut seen_system = false;

    for r in &visible {
        if r.is_system_bucket && !seen_system {
            seen_system = true;
            if !rows.is_empty() {
                rows.push(TableLine::Divider);
            }
        }
        let is_sel = app.selected_id.as_deref() == Some(r.id.as_str());
        let is_exp = app.expanded.contains(&r.id);
        if is_sel {
            selected_line_idx = Some(rows.len());
        }
        rows.push(TableLine::Repo {
            repo: r,
            selected: is_sel,
            expanded: is_exp,
        });
        if is_exp {
            let max_children = if r.is_system_bucket { 12 } else { 25 };
            let slice_len = r.processes.len().min(max_children);
            for (idx, p) in r.processes.iter().take(slice_len).enumerate() {
                rows.push(TableLine::Proc {
                    proc_info: p,
                    is_last: idx + 1 == slice_len,
                    parent_selected: is_sel,
                    is_system: r.is_system_bucket,
                });
            }
        }
    }

    let body_height = inner.height.saturating_sub(1) as usize;
    if body_height == 0 {
        return;
    }

    // Keep selected repo in view
    let mut scroll = app.scroll_offset;
    if let Some(sel_idx) = selected_line_idx {
        if sel_idx < scroll {
            scroll = sel_idx;
        } else if sel_idx >= scroll + body_height {
            scroll = sel_idx + 1 - body_height;
        }
    }
    let max_scroll = rows.len().saturating_sub(body_height);
    if scroll > max_scroll {
        scroll = max_scroll;
    }

    let body_rect = Rect {
        x: inner.x,
        y: inner.y + 1,
        width: inner.width,
        height: body_height as u16,
    };

    if rows.is_empty() {
        drop(rows);
        drop(visible);
        app.scroll_offset = scroll;
        let empty = Paragraph::new("  No repositories match current filter.")
            .style(Style::default().fg(TEXT_MUTED));
        f.render_widget(empty, body_rect);
        return;
    }

    let mut rendered_lines: Vec<Line> = Vec::with_capacity(body_height);
    for row in rows.iter().skip(scroll).take(body_height) {
        match row {
            TableLine::Divider => {
                let label = "─ Non-Repo & System Buckets (s to toggle) ";
                let rem = w.saturating_sub(label.chars().count());
                rendered_lines.push(Line::from(Span::styled(
                    format!("{}{}", label, "─".repeat(rem)),
                    Style::default().fg(TEXT_MUTED),
                )));
            }
            TableLine::Repo {
                repo,
                selected,
                expanded,
            } => {
                let bg = if *selected { BG_ROW_SEL } else { BG_PANEL };
                let bar_lead = if *selected { "▌" } else { " " };
                let caret = if *expanded { "▾ " } else { "▸ " };

                let branch_txt = if !repo.is_system_bucket {
                    if repo.is_git_repo {
                        repo.branch
                            .as_deref()
                            .map(|b| {
                                if repo.is_dirty {
                                    format!(" [{}*]", b)
                                } else {
                                    format!(" [{}]", b)
                                }
                            })
                            .unwrap_or_default()
                    } else {
                        " [dir]".to_string()
                    }
                } else {
                    String::new()
                };
                let port_txt = repo
                    .ports
                    .first()
                    .map(|p| format!(" :{}", p))
                    .unwrap_or_default();

                // Fit name + tags into name_w
                let fixed_len = 3 + branch_txt.chars().count() + port_txt.chars().count();
                let avail_name = name_w.saturating_sub(fixed_len).max(6);
                let title_trunc = truncate_str(&repo.display_name, avail_name);
                let used_len = 3
                    + title_trunc.chars().count()
                    + branch_txt.chars().count()
                    + port_txt.chars().count();
                let pad_name = name_w.saturating_sub(used_len);

                let name_style = if repo.is_system_bucket {
                    Style::default().fg(TEXT_DIM).bg(bg)
                } else {
                    Style::default()
                        .fg(TEXT_MAIN)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD)
                };
                let branch_color = if repo.is_worktree {
                    PINK
                } else if repo.is_dirty {
                    AMBER
                } else {
                    TEXT_DIM
                };
                let cpu_col = if repo.total_cpu_pct >= 120.0 {
                    RED
                } else if repo.total_cpu_pct >= 40.0 {
                    AMBER
                } else if repo.total_cpu_pct >= 1.0 {
                    CYAN
                } else {
                    TEXT_MUTED
                };
                let gpu_str = if repo.total_gpu_pct >= 0.1 {
                    format!("{:>width$.1}% ", repo.total_gpu_pct, width = gpu_w - 1)
                } else {
                    format!("{:>width$} ", "—", width = gpu_w)
                };
                let gpu_col = if repo.total_gpu_pct >= 0.1 {
                    PURPLE
                } else {
                    TEXT_MUTED
                };

                let mut spans = vec![
                    Span::styled(bar_lead, Style::default().fg(CYAN).bg(bg)),
                    Span::styled(caret, Style::default().fg(TEXT_DIM).bg(bg)),
                    Span::styled(title_trunc, name_style),
                    Span::styled(branch_txt, Style::default().fg(branch_color).bg(bg)),
                    Span::styled(port_txt, Style::default().fg(GREEN).bg(bg)),
                    Span::styled(" ".repeat(pad_name), Style::default().bg(bg)),
                    Span::styled(
                        format!("{:>width$.1}% ", repo.total_cpu_pct, width = cpu_w - 1),
                        Style::default().fg(cpu_col).bg(bg).add_modifier(
                            if repo.total_cpu_pct >= 40.0 {
                                Modifier::BOLD
                            } else {
                                Modifier::empty()
                            },
                        ),
                    ),
                    Span::styled(
                        format!(
                            "{:>width$} ",
                            format_bytes(repo.total_mem_bytes),
                            width = mem_w
                        ),
                        Style::default().fg(GREEN).bg(bg),
                    ),
                    Span::styled(gpu_str, Style::default().fg(gpu_col).bg(bg)),
                    Span::styled(
                        format!("{:>width$} ", repo.proc_count, width = proc_w),
                        Style::default().fg(TEXT_DIM).bg(bg),
                    ),
                ];

                if show_activity {
                    let top_act = repo
                        .processes
                        .first()
                        .map(|p| {
                            let extra = if repo.proc_count > 1 {
                                format!(" (+{})", repo.proc_count - 1)
                            } else {
                                String::new()
                            };
                            format!("{}{}", p.display_cmd, extra)
                        })
                        .unwrap_or_default();
                    spans.push(Span::styled(
                        format!(
                            " {:<width$}",
                            truncate_str(&top_act, act_w.saturating_sub(1)),
                            width = act_w.saturating_sub(1)
                        ),
                        Style::default().fg(TEXT_DIM).bg(bg),
                    ));
                }

                rendered_lines.push(Line::from(spans));
            }
            TableLine::Proc {
                proc_info,
                is_last,
                parent_selected,
                is_system,
            } => {
                let bg = BG_CHILD;
                let lead = if *parent_selected { "│" } else { " " };
                let branch = if *is_last { " └─ " } else { " ├─ " };
                let pid_str = format!("{:<6}", proc_info.pid);
                let badge = if *is_system {
                    String::new()
                } else {
                    format!(" [{}]", proc_info.attribution.badge())
                };
                let badge_col = match proc_info.attribution {
                    AttributionSource::Cwd => CYAN,
                    AttributionSource::Args => BLUE,
                    AttributionSource::Ppid => PURPLE,
                    _ => TEXT_MUTED,
                };
                let port_str = proc_info
                    .ports
                    .first()
                    .map(|p| format!(" :{}", p))
                    .unwrap_or_default();

                let prefix_len = 1 + 4 + pid_str.len() + badge.len() + port_str.len();
                let avail_cmd = name_w.saturating_sub(prefix_len).max(6);
                let cmd_trunc = truncate_str(&proc_info.display_cmd, avail_cmd);
                let used_len = prefix_len + cmd_trunc.chars().count();
                let pad_cmd = name_w.saturating_sub(used_len);

                let gpu_str = if proc_info.gpu_pct >= 0.1 {
                    format!("{:>width$.1}% ", proc_info.gpu_pct, width = gpu_w - 1)
                } else {
                    format!("{:>width$} ", "—", width = gpu_w)
                };

                let mut spans = vec![
                    Span::styled(
                        lead,
                        Style::default()
                            .fg(if *parent_selected { CYAN } else { BORDER_DIM })
                            .bg(bg),
                    ),
                    Span::styled(branch, Style::default().fg(TEXT_MUTED).bg(bg)),
                    Span::styled(pid_str, Style::default().fg(TEXT_MUTED).bg(bg)),
                    Span::styled(cmd_trunc, Style::default().fg(TEXT_MAIN).bg(bg)),
                    Span::styled(badge, Style::default().fg(badge_col).bg(bg)),
                    Span::styled(port_str, Style::default().fg(GREEN).bg(bg)),
                    Span::styled(" ".repeat(pad_cmd), Style::default().bg(bg)),
                    Span::styled(
                        format!("{:>width$.1}% ", proc_info.cpu_pct, width = cpu_w - 1),
                        Style::default()
                            .fg(if proc_info.cpu_pct >= 1.0 {
                                TEXT_MAIN
                            } else {
                                TEXT_MUTED
                            })
                            .bg(bg),
                    ),
                    Span::styled(
                        format!(
                            "{:>width$} ",
                            format_bytes(proc_info.mem_bytes),
                            width = mem_w
                        ),
                        Style::default().fg(Color::Rgb(140, 219, 160)).bg(bg),
                    ),
                    Span::styled(
                        gpu_str,
                        Style::default()
                            .fg(if proc_info.gpu_pct >= 0.1 {
                                PURPLE
                            } else {
                                TEXT_MUTED
                            })
                            .bg(bg),
                    ),
                    Span::styled(
                        format!("{:>width$} ", "", width = proc_w),
                        Style::default().fg(TEXT_MUTED).bg(bg),
                    ),
                ];

                if show_activity {
                    let age = if proc_info.age_secs > 0 {
                        format!("up {}", format_duration(proc_info.age_secs))
                    } else {
                        String::new()
                    };
                    spans.push(Span::styled(
                        format!(
                            " {:<width$}",
                            truncate_str(&age, act_w.saturating_sub(1)),
                            width = act_w.saturating_sub(1)
                        ),
                        Style::default().fg(TEXT_MUTED).bg(bg),
                    ));
                }

                rendered_lines.push(Line::from(spans));
            }
        }
    }

    drop(rows);
    drop(visible);
    app.scroll_offset = scroll;
    f.render_widget(Paragraph::new(rendered_lines), body_rect);
}

fn render_inspector(f: &mut Frame, area: Rect, app: &App) {
    let Some(sel) = app.selected_repo() else {
        return;
    };

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(area);

    // Left: metadata
    let left_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER_DIM))
        .style(Style::default().bg(BG_PANEL))
        .title(Line::from(vec![
            Span::styled(
                " INSPECT ",
                Style::default().fg(AMBER).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("· {} ", sel.display_name),
                Style::default().fg(TEXT_MAIN),
            ),
        ]))
        .title_top(
            Line::from(Span::styled(
                format!(" max age {} ", format_duration(sel.max_age_secs)),
                Style::default().fg(TEXT_DIM),
            ))
            .alignment(Alignment::Right),
        );

    let branch_info = if !sel.is_git_repo && !sel.is_system_bucket {
        "non-git project directory".into()
    } else {
        match (&sel.branch, sel.is_worktree, sel.is_dirty) {
            (Some(b), true, true) => format!("{} (worktree, dirty)", b),
            (Some(b), true, false) => format!("{} (worktree)", b),
            (Some(b), false, true) => format!("{} (modified)", b),
            (Some(b), false, false) => format!("{} (clean)", b),
            (None, _, _) => "n/a".into(),
        }
    };
    let ports_info = if sel.ports.is_empty() {
        "none".into()
    } else {
        sel.ports
            .iter()
            .map(|p| format!(":{}", p))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let match_info = sel
        .attribution_counts
        .iter()
        .map(|(k, v)| format!("{} {}", v, k))
        .collect::<Vec<_>>()
        .join(" · ");

    let max_val_w = cols[0].width.saturating_sub(14) as usize;
    let left_lines = vec![
        kv_line("Root", &truncate_str(&sel.root_path, max_val_w), TEXT_MAIN),
        kv_line(
            "Branch",
            &truncate_str(&branch_info, max_val_w),
            if sel.is_dirty { AMBER } else { TEXT_MAIN },
        ),
        kv_line("Ports", &truncate_str(&ports_info, max_val_w), GREEN),
        kv_line("Matched", &truncate_str(&match_info, max_val_w), CYAN),
    ];
    f.render_widget(Paragraph::new(left_lines).block(left_block), cols[0]);

    // Right: rolling history sparklines
    let hist = app.repo_hist.get(&sel.id);
    let peak_cpu = hist
        .and_then(|h| h.cpu.iter().copied().reduce(f64::max))
        .unwrap_or(sel.total_cpu_pct);
    let right_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER_DIM))
        .style(Style::default().bg(BG_PANEL))
        .title(Line::from(vec![
            Span::styled(
                " HISTORY ",
                Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
            ),
            Span::styled("· rolling ", Style::default().fg(TEXT_DIM)),
        ]))
        .title_top(
            Line::from(Span::styled(
                format!(" peak {:.0}% CPU ", peak_cpu),
                Style::default().fg(TEXT_DIM),
            ))
            .alignment(Alignment::Right),
        );

    let cpu_sp = hist.map(|h| sparkline(&h.cpu, None)).unwrap_or_default();
    let mem_sp = hist.map(|h| sparkline(&h.mem_gb, None)).unwrap_or_default();
    let gpu_sp = hist
        .map(|h| sparkline(&h.gpu, Some(100.0)))
        .unwrap_or_default();

    let right_lines = vec![
        spark_row("CPU", &cpu_sp, &format!("{:6.1}%", sel.total_cpu_pct), CYAN),
        spark_row(
            "Memory",
            &mem_sp,
            &format!("{:>7}", format_bytes(sel.total_mem_bytes)),
            GREEN,
        ),
        spark_row(
            "GPU",
            &gpu_sp,
            &if sel.total_gpu_pct >= 0.1 {
                format!("{:6.1}%", sel.total_gpu_pct)
            } else {
                "   0.0%".into()
            },
            PURPLE,
        ),
    ];
    f.render_widget(Paragraph::new(right_lines).block(right_block), cols[1]);
}

fn render_footer(f: &mut Frame, area: Rect, app: &App) {
    let items: Vec<(&str, &str, Color)> = vec![
        ("↑↓", "Nav", CYAN),
        ("Enter", "Expand", CYAN),
        ("e", "All", CYAN),
        ("c/m/g/n", "Sort", CYAN),
        ("/", "Filter", CYAN),
        (
            "s",
            if app.show_system {
                "HideSys"
            } else {
                "ShowSys"
            },
            CYAN,
        ),
        ("i", "Inspect", CYAN),
        ("K", "KillRepo", RED),
        ("p", if app.paused { "Resume" } else { "Pause" }, CYAN),
        ("?", "Help", CYAN),
        ("q", "Quit", CYAN),
    ];
    let mut spans = vec![Span::raw(" ")];
    for (k, label, col) in items {
        spans.push(Span::styled(
            format!("[{}]", k),
            Style::default().fg(col).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!("{} ", label),
            Style::default().fg(TEXT_DIM),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_kill_modal(f: &mut Frame, area: Rect, app: &App, repo_id: &str) {
    let Some(repo) = app
        .snapshot
        .as_ref()
        .and_then(|s| s.repos.iter().find(|r| r.id == repo_id))
    else {
        return;
    };

    let popup = centered_rect(58, 34, area);
    f.render_widget(Clear, popup);

    let pids_preview: String = repo
        .processes
        .iter()
        .take(10)
        .map(|p| p.pid.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let suffix = if repo.processes.len() > 10 {
        format!(" (+{} more)", repo.processes.len() - 10)
    } else {
        String::new()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(RED))
        .style(Style::default().bg(Color::Rgb(20, 24, 38)))
        .title(Span::styled(
            " ⚠ Terminate Repository Process Group ",
            Style::default().fg(RED).add_modifier(Modifier::BOLD),
        ));

    let lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled(" Target repo: ", Style::default().fg(TEXT_DIM)),
            Span::styled(
                &repo.display_name,
                Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    " ({} procs · {:.1}% CPU · {})",
                    repo.proc_count,
                    repo.total_cpu_pct,
                    format_bytes(repo.total_mem_bytes)
                ),
                Style::default().fg(TEXT_MAIN),
            ),
        ]),
        Line::from(vec![
            Span::styled(" PIDs: ", Style::default().fg(TEXT_DIM)),
            Span::styled(
                format!("{}{}", pids_preview, suffix),
                Style::default().fg(TEXT_MUTED),
            ),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::styled(
                " [y / Enter]",
                Style::default().fg(AMBER).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" SIGTERM (graceful)   ", Style::default().fg(TEXT_MAIN)),
            Span::styled("[9]", Style::default().fg(RED).add_modifier(Modifier::BOLD)),
            Span::styled(" SIGKILL (force)   ", Style::default().fg(TEXT_MAIN)),
            Span::styled(
                "[Esc / n]",
                Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" Cancel", Style::default().fg(TEXT_MAIN)),
        ]),
    ];

    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

fn render_help_modal(f: &mut Frame, area: Rect) {
    let popup = centered_rect(66, 56, area);
    f.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(CYAN))
        .style(Style::default().bg(Color::Rgb(20, 24, 38)))
        .title(Span::styled(
            " repotop — Help & Attribution ",
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
        ));

    let lines = vec![
        Line::raw(""),
        Line::from(Span::styled(
            " Process → Repo Attribution (no sudo required):",
            Style::default().fg(TEXT_MAIN).add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::styled(
                "  • cwd  ",
                Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Working directory walked up to nearest .git / worktree",
                Style::default().fg(TEXT_DIM),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                "  • args ",
                Style::default().fg(BLUE).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Executable (.venv/node_modules) & CLI path arguments",
                Style::default().fg(TEXT_DIM),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                "  • ppid ",
                Style::default().fg(PURPLE).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Parent-process inheritance for worker pools & children",
                Style::default().fg(TEXT_DIM),
            ),
        ]),
        Line::raw(""),
        Line::from(Span::styled(
            " Metrics:",
            Style::default().fg(TEXT_MAIN).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "  • Memory uses macOS phys_footprint (matches Activity Monitor)",
            Style::default().fg(TEXT_DIM),
        )),
        Line::from(Span::styled(
            "  • CPU% sums across cores (100% = 1 full core)",
            Style::default().fg(TEXT_DIM),
        )),
        Line::from(Span::styled(
            "  • GPU% uses Apple Silicon IORegistry AGXDeviceUserClient",
            Style::default().fg(TEXT_DIM),
        )),
        Line::raw(""),
        Line::from(Span::styled(
            " Press Esc or ? to close",
            Style::default().fg(CYAN),
        )),
    ];

    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
}

fn render_toast(f: &mut Frame, area: Rect, msg: &str) {
    let w = (msg.chars().count() + 4).min(area.width.saturating_sub(4) as usize) as u16;
    let rect = Rect {
        x: area.width.saturating_sub(w + 2),
        y: area.height.saturating_sub(4),
        width: w,
        height: 3,
    };
    f.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(CYAN))
        .style(Style::default().bg(Color::Rgb(20, 28, 44)));
    f.render_widget(
        Paragraph::new(format!(" {}", msg))
            .style(Style::default().fg(TEXT_MAIN))
            .block(block),
        rect,
    );
}

fn ascii_bar_line(pct: f64, width: usize, color: Color) -> Line<'static> {
    let clamped = pct.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    Line::from(vec![
        Span::styled("█".repeat(filled), Style::default().fg(color)),
        Span::styled(
            "░".repeat(empty),
            Style::default().fg(Color::Rgb(38, 48, 71)),
        ),
    ])
}

fn sparkline(data: &VecDeque<f64>, forced_max: Option<f64>) -> String {
    if data.is_empty() {
        return String::new();
    }
    let max_val = forced_max
        .unwrap_or_else(|| data.iter().copied().fold(0.0f64, f64::max))
        .max(0.001);
    data.iter()
        .map(|&v| {
            let norm = (v / max_val).clamp(0.0, 1.0);
            let idx = (norm * (SPARKS.len() - 1) as f64).round() as usize;
            SPARKS[idx]
        })
        .collect()
}

fn kv_line(key: &str, val: &str, val_color: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!(" {:<8} ", key), Style::default().fg(TEXT_MUTED)),
        Span::styled(val.to_string(), Style::default().fg(val_color)),
    ])
}

fn spark_row(label: &str, spark: &str, val: &str, col: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!(" {:<7} ", label), Style::default().fg(TEXT_DIM)),
        Span::styled(format!("{:<24}", spark), Style::default().fg(col)),
        Span::styled(val.to_string(), Style::default().fg(col)),
    ])
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}
