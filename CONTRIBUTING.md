# Contributing to `repotop`

Thanks for your interest in contributing to `repotop`! Bug reports, feature ideas, documentation fixes, and pull requests of any size are all warmly welcome.

## Development Setup

You'll need macOS and a recent stable Rust toolchain (`rustup` or `brew install rust`).

```bash
git clone https://github.com/ArjunDivecha/repotop.git
cd repotop

# Run the live TUI directly
cargo run

# Or inspect a quick one-shot snapshot while iterating
cargo run -- --once
```

## Before Opening a Pull Request

Please run the same checks CI runs:

```bash
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Architecture Overview

The codebase is intentionally small and modular so it's easy to jump in:

- `src/macos.rs` — Native macOS telemetry (`libproc`, Mach `host_statistics64`, `sysctl`, `ioreg`).
- `src/repo.rs` — Git root / worktree discovery, 4-stage attribution (`cwd` → `args` → `dir` → `ppid`), and command formatting. Pure logic with unit tests.
- `src/model.rs` — Serializable data structures (`Snapshot`, `RepoGroup`, `ProcessInfo`, `SystemMetrics`).
- `src/app.rs` — TUI state (selection, expansion, sorting, filtering, rolling history).
- `src/ui.rs` — `ratatui` layout and rendering (adaptive wide & compact layouts).
- `src/main.rs` — CLI argument parsing (`clap`), `--once` / `--json` modes, and event loop.

## Ideas & Good First Issues

- Optional Docker / OrbStack container attribution via `com.docker.compose.project.working_dir`
- Disk I/O (`ri_diskio_bytesread` / `ri_diskio_byteswritten` from `rusage_info_v4`) column or inspector row
- Linux (`/proc`) collector backend
- Mouse click & scroll-wheel support in the TUI
- Custom theme presets (e.g., Tokyo Night, Catppuccin, Light Terminal)

Feel free to open an issue first if you'd like to discuss a larger change before coding!
