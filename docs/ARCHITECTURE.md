# Architecture

A brief map of how Lanepull is organized so new contributors can find their way around quickly.

## Design goals

1. **Zero idle wakeups:** When no transfers are running, neither `lanepull-core` nor `lanepull-desktop` runs periodic polling timers. State updates are event-driven (`tokio::sync::Notify` + `PostMessageW`).
2. **Direct Win32 UI without a web runtime:** Keeping the interface on Win32 / GDI / DWM avoids bundling Chromium or WebView2, keeping the single binary near 3.9 MB and idle RAM under 1 MB.
3. **Hostile-local-network assumption:** Anything arriving on `127.0.0.1` is treated as untrusted until `Host`, `Origin`, and constant-time auth token checks pass.

## Workspace layout

```text
Cargo.toml                          Unified Rust workspace (shared metadata & release profile)
crates/
  lanepull-core/                    Core async HTTP/HLS download engine (library + optional CLI)
    src/
      config.rs                     Settings, data directory paths, WAL-safe legacy DB migration
      db.rs                         SQLite WAL persistence for tasks, segments, settings & token
      downloader.rs                 Work-stealing HTTP range worker + direct-offset disk I/O
      hls.rs                        HLS (.m3u8) parser, parallel segment fetcher, optional ffmpeg remux
      manager.rs                    Queue scheduler, event-driven telemetry, graceful shutdown
      models.rs                     Shared request/response & task types (headers never serialized)
      probe.rs                      HEAD/Range probe, filename sanitization, SSRF redirect guard
      security.rs                   DPAPI encryption, MOTW tagging, DLL hardening, IP range guards
      server.rs                     Localhost-only Axum REST + WebSocket API for browser extensions
      throttle.rs                   Global & per-task async token-bucket bandwidth limiter
    tests/
      integration_test.rs           End-to-end tests against a local HTTP/HLS server
  lanepull-desktop/                 Windows desktop app (links `lanepull-core` in-process)
    src/
      main.rs                       Win32 message loop, single-instance mutex, system tray, Tokio bridge
      state.rs                      UI state, zero-clone filtering, hitbox definitions
      gdi.rs                        Compact Dark/Light GDI renderer, brand emblem, segment map
      dialogs.rs                    Dark/Light modal dialogs with owner-draw buttons & folder picker
      format.rs                     Byte/speed/ETA formatting helpers
extensions/
  chromium/                         Chrome / Edge / Brave Manifest V3 companion
    manifest.json                   Permissions & strict extension CSP
    background.js                   Pause-first download interception, session media sniffer, RPC
    popup.{html,css,js}             Compact toggle UI, tab media list, collapsible pairing settings
web/                                Static product page & strict-CSP local preview server
packaging/
  windows/install.ps1               Per-user Windows installer, multi-res `.ico` builder & pre-pairing
  winget/                           Validated Winget manifests for `microsoft/winget-pkgs`
assets/brand/                       Canonical SVG & 512x512 PNG brand assets
docs/                               Architecture & branching documentation
```

## Request & data flow

1. **Browser -> Desktop:** When Chrome/Edge starts a download, `extensions/chromium/background.js` pauses the browser download first, verifies `GET /health` (`engine === "lanepull-engine"`), and posts to `/api/capture` with `X-LP-Token`. Only after Lanepull accepts the handoff is the browser download cancelled; otherwise it resumes seamlessly.
2. **Confirmation & Scheduling:** When `confirm: true`, `DownloadManager` emits a prompt over an internal channel to the Win32 UI thread (`WM_APP_UI_MSG`), which displays the modal confirm dialog. Submitting calls `confirm_capture` and schedules workers.
3. **Disk & Durability:** `downloader.rs` pre-allocates a `.dm.part` file and writes chunks directly to their target offsets (`seek_write`). Progress is credited only after buffers flush to disk, and segment checkpoints persist in SQLite WAL. On completion, the file is atomically renamed and tagged with Windows Mark-of-the-Web.
4. **Tray Standby:** Minimizing or closing hides the window to the system tray, drops transient UI caches, and trims the working set so standby memory settles around ~0.54 MB.

## Running checks locally

```powershell
# Run core engine unit & integration tests
cargo test --workspace

# Check all crates with warnings treated as errors
$env:RUSTFLAGS = "-D warnings"
cargo check --workspace

# Build release binary (target/release/lanepull.exe)
cargo build --release -p lanepull-desktop
```
