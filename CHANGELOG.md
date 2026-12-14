# Changelog

All notable changes to `repotop` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-13

### Added
- Native macOS TUI (`ratatui` + `crossterm`) grouping CPU%, `phys_footprint` memory, Apple Silicon GPU%, and listening TCP ports by Git repository.
- 4-stage process attribution (`cwd`, `args`/executable, non-git project `[dir]` fallback, and `ppid` inheritance) with zero `sudo` required.
- Git worktree awareness (`parent@worktree`), branch labels, and async background dirty-status checks.
- Expandable child process tree (`Enter`/`Space`), live filter (`/`), Inspector & rolling history sparklines (`i`), and safe repo process-group termination (`K`).
- Scriptable `--once` table and `--json` snapshot CLI modes with clean `BrokenPipe` handling.
- Automated GitHub Actions CI (`rustfmt`, `clippy`, `test`, release build) and tagged `arm64` + `x86_64` macOS release tarballs.
