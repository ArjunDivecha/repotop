# repotop

**A macOS terminal resource monitor that groups CPU, memory, GPU, and listening ports by Git repository instead of raw process names.**

`mactop` shows total machine load and Activity Monitor shows dozens of anonymous `python3` or `node` processes. `repotop` bridges the gap: it attributes every running process back to the Git repository (or worktree) that spawned it, rolls up accurate macOS `phys_footprint` memory, CPU%, Apple Silicon GPU%, and open TCP ports, and lets you drill into or terminate a repo's entire process tree from a fast terminal UI.

```text
 repotop  Apple M4 Max · 16c (12P+4E) · 128 GB                         ● LIVE 1.5s (48ms)
╭ CPU load 6.2 ───────────────╮╭ MEMORY pressure:Low ────────╮╭ GPU in-use 24.1 GB ────────╮
│ 42.8% usr 34% · sys 9%      ││ 46.8 GB 37% · swap 0 B      ││ 38.4% rend 38% · tiler 3%  │
│ ██████████░░░░░░░░░░░░░░░░  ││ █████████░░░░░░░░░░░░░░░░░  ││ █████████░░░░░░░░░░░░░░░░░ │
│ Repos:  81% ▃▄▅▆▆▇▆▆▅▆▆▇▆▆  ││ Repos: 29.0 GB ▅▅▆▆▆▇▇▇▇▇▇  ││ Repos:  80% ▂▃▄▅▆▆▅▆▆▇▆▆ │
╰─────────────────────────────╯╰─────────────────────────────╯╰────────────────────────────╯
 Tracked: 6 repos (37 procs)  │  Ports: :3000 :5173 :8000  │  Match: ■cwd ■args ■ppid
╭ REPOSITORIES · grouped by git root ─────────────────────────────────── sorted by CPU ▼ ──╮
│ REPOSITORY / PROCESS TREE                  CPU %     MEMORY    GPU %  PROCS TOP ACTIVITY │
│▌▾ alpha-backtest [main*] :8000            184.2%    11.4 GB    28.5%      9 python3 tr… │
││ ├─ 48219  python3 train.py --mlx [cwd]   108.4%     6.8 GB    28.5%        up 18m 42s  │
││ ├─ 48241  python3 worker.py [ppid]        64.2%     3.1 GB        —        up 18m 38s  │
││ └─ 47902  uvicorn server:app [cwd] :8000   7.8%     912 MB        —        up 42m 10s  │
│ ▸ agent-workbench [feat/ui*] :3000         68.4%     5.8 GB     2.1%     11 next-server… │
│ ▸ alpha-backtest@exp-v2 [exp/vol]          26.8%     3.1 GB        —      4 pytest -n 4  │
│─ Non-Repo & System Buckets (s to toggle) ────────────────────────────────────────────────│
│ ▸ [Browsers & GUI Apps]                    24.5%    12.1 GB     6.2%     38 Arc Helper…  │
│ ▸ [macOS System & Daemons]                  9.2%     5.7 GB     1.8%    142 WindowServer │
╰──────────────────────────────────────────────────────────────────────────────────────────╯
```

## Features

- **Zero `sudo` required**: Uses native macOS `libproc` (`proc_pidinfo`, `proc_pid_rusage`), Mach `host_statistics64`, `sysctl` (`KERN_PROCARGS2`), and IORegistry (`IOAccelerator` / `AGXDeviceUserClient`).
- **3-stage process → repository attribution**:
  1. **`cwd`** — Walks each process's current working directory up to the nearest `.git` directory or Git worktree `.git` file.
  2. **`args`** — Inspects the executable path (catching repo-local `.venv/bin/python`, `node_modules/.bin/*`, `target/release/*`) and command-line path arguments (`python ~/code/repo/train.py`).
  3. **`ppid`** — Walks the parent process tree to attribute spawned worker pools (`multiprocessing`, `pytest -n`, `esbuild`, language servers) back to their parent's repo.
- **Non-git project folder fallback**: Active scripts/agents in non-git project folders (detected via `pyproject.toml`, `package.json`, `Cargo.toml`, `README.md`, `.venv`, etc.) are automatically grouped with a `[dir]` badge instead of getting lost in generic buckets (pass `--git-only` to strictly track `.git` repos).
- **Git worktree aware**: Distinct worktrees render as `parent-repo@worktree` with their own branch and resource totals.
- **Accurate macOS memory (`phys_footprint`)**: Reads `ri_phys_footprint` via `proc_pid_rusage`—matching Activity Monitor's Memory column and avoiding RSS double-counting across forked Python workers.
- **Apple Silicon GPU telemetry**: Shows system-wide Metal GPU utilization & in-use memory plus per-PID / per-repo GPU% deltas from `AGXDeviceUserClient`.
- **Listening port detection**: Uses `PROC_PIDLISTFDS` + `PROC_PIDFDSOCKETINFO` directly (no `lsof` spawning) to tag repos with active dev server ports (`:3000`, `:8000`, etc.).
- **Safe process-group termination**: Press `K` on any repo row to send `SIGTERM` or `SIGKILL` to that repo's processes (system & GUI buckets are protected, and `repotop` never kills itself or its parent shell).
- **Scriptable CLI modes**: `--once` for a quick terminal snapshot and `--json` for machine-readable output.

## Installation

### Prebuilt macOS binary (GitHub Releases)

Download the latest Apple Silicon (`arm64`) or Intel (`x86_64`) tarball from [Releases](https://github.com/ArjunDivecha/repotop/releases):

```bash
curl -fsSL https://github.com/ArjunDivecha/repotop/releases/latest/download/repotop-macos-arm64.tar.gz \
  | tar -xz -C ~/.local/bin
```

### From source (Rust 1.75+, macOS)

```bash
git clone https://github.com/ArjunDivecha/repotop.git
cd repotop
cargo install --path .
```

Or build a standalone release binary:

```bash
cargo build --release
cp target/release/repotop ~/.local/bin/repotop
```

## Usage

```bash
# Launch live TUI (default 1.5s refresh)
repotop

# Faster refresh, sorted by memory, hiding system buckets
repotop --interval 1000 --sort mem --no-system

# One-shot formatted table snapshot
repotop --once

# Machine-readable JSON snapshot (great with jq)
repotop --json
```

### CLI Options

| Flag | Description | Default |
|---|---|---|
| `-i, --interval <MS>` | Refresh interval in milliseconds (`250`–`60000`) | `1500` |
| `-s, --sort <COL>` | Initial sort column: `cpu`, `mem`, `gpu`, `procs`, `name` | `cpu` |
| `--no-system` | Hide `[Browsers & GUI Apps]`, `[Other User Processes]`, and `[macOS System & Daemons]` | `false` |
| `--no-gpu` | Skip Apple Silicon `ioreg` GPU sampling | `false` |
| `--no-ports` | Skip per-process listening TCP port inspection | `false` |
| `--no-dirty` | Skip cached `git status --porcelain -uno` dirty checks | `false` |
| `--git-only` | Strictly track `.git` repositories (ignore non-git project folders) | `false` |
| `--once` | Print a single table snapshot to stdout and exit | `false` |
| `--json` | Print a single JSON snapshot to stdout and exit | `false` |
| `--warmup-ms <MS>` | Delta sampling window for `--once` / `--json` | `450` |

### Keybindings

| Key | Action |
|---|---|
| `↑` / `↓` or `j` / `k` | Navigate repositories (`PgUp` / `PgDn` to jump) |
| `Enter` / `Space` | Expand or collapse selected repo's process tree |
| `e` | Expand or collapse all user repositories |
| `c` / `m` / `g` / `P` / `n` | Sort by CPU / Memory / GPU / Procs / Name (press again to flip order) |
| `/` | Live filter by repo name, path, branch, port, or command (`Esc` to clear) |
| `s` | Show / hide non-repo & system buckets |
| `i` | Show / hide bottom Inspector & rolling history pane |
| `K` | Terminate all processes in the selected repo (`y`/`Enter` = `SIGTERM`, `9` = `SIGKILL`) |
| `p` | Pause / resume live sampling |
| `?` / `h` | Toggle help overlay |
| `q` / `Ctrl-C` | Quit |

## How It Works

1. **Process Enumeration (`src/macos.rs`)**: Calls `proc_listallpids`, `proc_pidinfo` (`PROC_PIDTBSDINFO`, `PROC_PIDVNODEPATHINFO`, `PROC_PIDLISTFDS`), `proc_pid_rusage` (`RUSAGE_INFO_V4`), and `sysctl` (`KERN_PROCARGS2`). Root-owned system processes that return `EPERM` from `proc_pid_rusage` gracefully fall back to a lightweight `ps` read so system buckets remain accurate without requiring `sudo`.
2. **Git Resolution (`src/repo.rs`)**: Caches directory → Git root lookups with a 30s TTL and parses `.git/HEAD` (and worktree `gitdir:` pointers) directly from disk without spawning `git` per process.
3. **TUI (`src/ui.rs`, `src/app.rs`)**: Built with [`ratatui`](https://github.com/ratatui/ratatui) and [`crossterm`](https://github.com/crossterm-rs/crossterm), running telemetry collection on a dedicated background thread so keyboard input stays instant.

## License

MIT — see [LICENSE](LICENSE).
