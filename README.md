<div align="center">

# `repotop`

**See which Git repositories are using your Mac's CPU, RAM, GPU, and ports — not 40 anonymous `python3` processes.**

[![CI](https://github.com/ArjunDivecha/repotop/actions/workflows/ci.yml/badge.svg)](https://github.com/ArjunDivecha/repotop/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/ArjunDivecha/repotop?color=58d1eb)](https://github.com/ArjunDivecha/repotop/releases/latest)
[![Platform](https://img.shields.io/badge/platform-macOS%20(Apple%20Silicon%20%26%20Intel)-lightgrey)](https://github.com/ArjunDivecha/repotop/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-69db7c.svg)](LICENSE)

<br />

<img src="docs/preview.svg" alt="repotop terminal UI preview" width="900" />

</div>

---

## Why `repotop`?

`mactop` tells you **how hard** your Mac is working. Activity Monitor tells you **which PIDs** are busy—usually a wall of identical `Python`, `node`, `bun`, or `java` rows.

When you have five repos, three AI coding agents, two dev servers, and a training job running at once, what you actually want to know is:

> **"Which repo is eating 50 GB of RAM and 80% of my GPU right now—and how do I inspect or stop just that repo?"**

`repotop` is a fast, native Rust terminal monitor for macOS that maps running processes back to their **Git repository** (or project folder), rolls up real CPU, `phys_footprint` memory, Apple Silicon GPU%, and open TCP ports, and lets you drill into or stop a repo's entire process group in one keystroke—with **no `sudo` required**.

---

## Quick Install

### Prebuilt macOS Binary (fastest)

**Apple Silicon (M1 / M2 / M3 / M4):**
```bash
mkdir -p ~/.local/bin
curl -fsSL https://github.com/ArjunDivecha/repotop/releases/latest/download/repotop-macos-arm64.tar.gz \
  | tar -xz -C ~/.local/bin
```

**Intel Mac:**
```bash
mkdir -p ~/.local/bin
curl -fsSL https://github.com/ArjunDivecha/repotop/releases/latest/download/repotop-macos-x86_64.tar.gz \
  | tar -xz -C ~/.local/bin
```

> **Tip:** Make sure `~/.local/bin` is on your `PATH` (e.g., `export PATH="$HOME/.local/bin:$PATH"` in `~/.zshrc`).

### Install with Cargo

```bash
cargo install --git https://github.com/ArjunDivecha/repotop.git
```

### Build from Source

```bash
git clone https://github.com/ArjunDivecha/repotop.git
cd repotop
cargo install --path .
```

---

## Highlights

- **Grouped by Git repo & worktree** — Automatically distinguishes Git worktrees as `parent-repo@worktree` alongside branch and dirty (`*`) indicators.
- **Smart non-git project fallback** — Active workloads in non-git project folders (detected via `pyproject.toml`, `package.json`, `Cargo.toml`, `.venv`, `README.md`, etc.) show up cleanly with a `[dir]` badge instead of getting buried (pass `--git-only` if you strictly want `.git` repos).
- **Accurate macOS memory (`phys_footprint`)** — Reads `ri_phys_footprint` via `proc_pid_rusage` to match Activity Monitor's Memory column and avoid RSS double-counting across forked Python worker pools.
- **Apple Silicon GPU telemetry** — Displays system-wide Metal GPU utilization and in-use memory plus per-PID / per-repo GPU% deltas from `AGXDeviceUserClient`.
- **Instant listening port detection** — Uses `PROC_PIDLISTFDS` + `PROC_PIDFDSOCKETINFO` directly (no slow `lsof` calls) to surface `:3000`, `:8000`, `:5173`, etc. right next to each repo.
- **Zero `sudo`, ~140 ms refresh** — Reads native macOS `libproc`, Mach `host_statistics64`, `sysctl`, and IORegistry on a background thread so keyboard navigation stays instant even with 50+ active repos.
- **Safe repo process-group kill** — Press `K` to cleanly `SIGTERM` (or `9` for `SIGKILL`) every process belonging to a stuck repo. System/GUI buckets are protected, and `repotop` never kills itself or its parent shell.
- **Scriptable CLI modes** — Use `--once` for a quick formatted snapshot or `--json` to pipe straight into `jq`.

---

## Usage

```bash
# Launch the live interactive TUI (1.5s refresh)
repotop

# Sort by memory, refresh every second, hide system/GUI buckets
repotop --sort mem --interval 1000 --no-system

# One-shot formatted summary table
repotop --once

# Machine-readable JSON snapshot
repotop --json | jq '.repos[:5] | map({repo: .display_name, cpu: .total_cpu_pct, mem_gb: (.total_mem_bytes / 1e9)})'
```

### Keybindings

| Key | Action |
|---|---|
| `↑` / `↓` or `j` / `k` | Navigate repositories (`PgUp` / `PgDn` to jump) |
| `Enter` / `Space` | Expand or collapse selected repo's child process tree |
| `e` | Expand or collapse all user repositories |
| `c` / `m` / `g` / `P` / `n` | Sort by **C**PU / **M**emory / **G**PU / **P**rocs / **N**ame (press again to reverse) |
| `/` | Live filter by repo name, path, branch, port, or command (`Esc` to clear) |
| `s` | Toggle `[Browsers & GUI Apps]`, `[Other User Processes]`, and `[macOS System & Daemons]` |
| `i` | Toggle bottom Inspector & rolling history sparklines |
| `K` | Terminate all processes in the selected repo (`y`/`Enter` = `SIGTERM`, `9` = `SIGKILL`) |
| `p` | Pause / resume live updates |
| `?` / `h` | Toggle help overlay |
| `q` / `Ctrl-C` | Quit |

### CLI Flags

| Flag | Description | Default |
|---|---|---|
| `-i, --interval <MS>` | Refresh interval in milliseconds (`250`–`60000`) | `1500` |
| `-s, --sort <COL>` | Initial sort column (`cpu`, `mem`, `gpu`, `procs`, `name`) | `cpu` |
| `--no-system` | Hide non-repo & system buckets on startup | `false` |
| `--git-only` | Strictly track `.git` repositories (disable `[dir]` fallback) | `false` |
| `--no-gpu` | Disable Apple Silicon GPU IORegistry sampling | `false` |
| `--no-ports` | Disable per-process listening TCP port inspection | `false` |
| `--no-dirty` | Disable async `git status` dirty checks | `false` |
| `--once` | Print a single table snapshot to stdout and exit | `false` |
| `--json` | Print a single JSON snapshot to stdout and exit | `false` |
| `--warmup-ms <MS>` | Delta sampling window for `--once` / `--json` | `450` |

---

## How Process → Repo Attribution Works

Every user-owned process passes through a fast, deterministic attribution chain:

```text
  Process PID
     │
     ├─ 1. cwd   ──▶ Walk working directory up to nearest .git (or worktree)
     ├─ 2. args  ──▶ Inspect executable (.venv, node_modules/.bin) & CLI file path arguments
     ├─ 3. dir   ──▶ (optional) Match non-git project folder via pyproject.toml, package.json, etc.
     ├─ 4. ppid  ──▶ Walk parent PID chain to inherit repo for worker pools & language servers
     └─ 5. fallback ─▶ [Browsers & GUI Apps] · [Other User Processes] · [macOS System & Daemons]
```

> **Good to know:** Global toolchain/runtime directories (like `~/.nvm`, `~/.pyenv`, `~/.cargo`, `~/.claude`) are ignored during argument scanning so a `node` or `python` runtime never steals attribution away from your actual project. Shared multi-window apps (like browsers or Finder) stay in `[Browsers & GUI Apps]` so total machine numbers still add up.

---

## Contributing

Contributions, bug reports, and ideas are very welcome! Whether you want to add Docker container attribution, Disk/Network I/O columns, Homebrew packaging, or Linux support, check out [CONTRIBUTING.md](CONTRIBUTING.md) to get started in two minutes.

If `repotop` saves you from hunting through 30 anonymous `Python` processes, consider giving the repo a ⭐!

## License

MIT — see [LICENSE](LICENSE).
