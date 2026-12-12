# Changelog

All notable changes to Lanepull are documented here, following [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Native Dark/Light keyboard shortcuts reference dialog opened via `F1` ([#9](https://github.com/lanepull/lanepull/pull/9), thanks [@amirplop](https://github.com/amirplop)!).

## [1.1.0] - 2026-12-11

### Added
- Opt-in event-driven clipboard URL detection setting (`AddClipboardFormatListener` / `WM_CLIPBOARDUPDATE`, zero polling) with tray-safe prompt, Inspector self-copy guard, and UTF-8-safe URL truncation ([#8](https://github.com/lanepull/lanepull/pull/8), thanks [@flaviomartil](https://github.com/flaviomartil)!).
- Mobile-responsive website overhaul with quick-nav bar, thumb-sized CTAs, and stacked comparison cards.
- Validated Winget manifests (`packaging/winget/`), `docs/ARCHITECTURE.md`, `docs/BRANCHING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md`, `.github/CODEOWNERS`, `justfile`, `deny.toml`, and `rust-toolchain.toml`.

### Changed
- Reorganized repository into a unified Cargo workspace (`crates/lanepull-core`, `crates/lanepull-desktop`, `extensions/chromium`, `web`, `packaging`, `docs`, `assets/brand`).
- Renamed internal core crate from `dmanager-engine` to `lanepull-core` with centralized `[workspace.dependencies]` and `[workspace.lints]`.

## [1.0.0] - 2026-12-11

### Added
- Initial public release of Lanepull for Windows 10 & 11 (`3.91 MB` single binary, `~0.62 MB` idle RAM open, `~0.54 MB` in system tray, `~0%` idle CPU).
- Multi-lane HTTP/HTTPS downloader (up to 32 work-stealing lanes) with direct-offset disk I/O (no 99% merge pause) and SQLite WAL crash recovery.
- Native HLS (`.m3u8`) playlist parser and parallel segment downloader with optional FFmpeg remux.
- Compact Dark & Light Win32/GDI UI with owner-draw rounded dialogs, system tray standby, and single-instance mutex wakeup.
- Chrome / Microsoft Edge / Brave Manifest V3 companion extension with pause-first handoff, confirm download popup, and tab media detection.
- Localhost security hardening (`Host`/`Origin` 403 guards, constant-time token auth, SSRF redirect filtering, DPAPI cookie encryption, Mark-of-the-Web tagging).
