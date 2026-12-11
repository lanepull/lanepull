# Architecture

A brief map of how Lanepull is organized so new contributors can find their way around quickly.

## Design goals

1. **Zero idle wakeups:** When no transfers are running, neither the engine nor the UI runs periodic polling timers. State updates are event-driven (`tokio::sync::Notify` + `PostMessageW`).
2. **Direct Win32 UI without a web runtime:** Keeping the interface on Win32 / GDI / DWM avoids bundling Chromium or WebView2, keeping the single binary near 3.9 MB and idle RAM under 1 MB.
3. **Hostile-local-network assumption:** Anything arriving on `127.0.0.1` is treated as untrusted until `Host`, `Origin`, and constant-time auth token checks pass.

## Repository layout

```text
engine/                     Core download engine (library + optional CLI)
  src/
    config.rs               Settings, data directory paths, WAL-safe legacy DB migration
    db.rs                   SQLite WAL persistence for tasks, segments, settings, and auth token
    downloader.rs           Dynamic work-stealing HTTP range worker + direct-offset file writes
    hls.rs                  HLS (.m3u8) playlist parser, parallel segment fetcher, optional ffmpeg remux
    manager.rs              Queue scheduler, live telemetry broadcast, graceful shutdown
    models.rs               Shared request/response & task types (headers excluded from serialization)
    probe.rs                HEAD / Range metadata probe, filename sanitization, SSRF redirect guard
    security.rs             DPAPI cookie encryption, MOTW tagging, DLL search-path hardening, IP guards
    server.rs               Localhost-only Axum REST + WebSocket API for the browser extension
    throttle.rs             Global & per-task async token-bucket rate limiter
  tests/
    integration_test.rs     End-to-end tests against a local HTTP/HLS test server

desktop-rs/                 Windows desktop application (links `engine` in-process)
  src/
    main.rs                 Win32 message loop, single-instance mutex, system tray, Tokio bridge
    state.rs                In-memory UI state, zero-clone filtering, hitbox definitions
    gdi.rs                  Compact Dark/Light GDI renderer, Converging Trifecta logo, segment map
    dialogs.rs              Dark/Light modal dialogs with owner-draw rounded buttons & folder picker
    format.rs               Byte/speed/ETA formatting helpers

extension/                  Chrome / Edge / Brave Manifest V3 companion
  manifest.json             Permissions & strict extension CSP
  background.js             Pause-first download interception, session-persisted media sniffer, RPC
  popup.{html,css,js}       Compact toggle UI, tab media list, collapsible pairing settings

website/                    Static product page & strict-CSP local preview server
packaging/winget/           Winget package manifests for `microsoft/winget-pkgs`
install-lanepull.ps1        Per-user Windows installer, multi-res `.ico` builder & token pre-pairing
```

## Request & data flow

1. **Browser → Desktop:** When Chrome/Edge starts a download, `extension/background.js` pauses the browser download first, verifies `GET /health` (`engine === "lanepull-engine"`), and sends `POST /api/capture` with `X-LP-Token`. Only after Lanepull accepts the handoff is the browser's download cancelled; otherwise it resumes seamlessly.
2. **Confirmation & Scheduling:** If `confirm: true`, `DownloadManager` emits a prompt over an internal channel to the Win32 UI thread (`WM_APP_UI_MSG`), which displays the modal confirm dialog. Submitting calls `confirm_capture` and schedules workers.
3. **Disk & Durability:** `downloader.rs` pre-allocates a `.dm.part` file and writes chunks directly to their target offsets (`seek_write`). Progress is only credited after buffers flush to disk, and segment checkpoints persist in SQLite WAL. On completion, the file is atomically renamed and tagged with Windows Mark-of-the-Web.
4. **Tray Standby:** Minimizing or closing hides the window to the system tray, drops transient UI caches, and calls `EmptyWorkingSet` so standby memory settles around ~0.54 MB.

## Running tests locally

```powershell
# Core engine unit & integration tests
cd engine
cargo test

# Desktop app check (zero warnings)
cd ..\desktop-rs
$env:RUSTFLAGS = "-D warnings"
cargo check
```
