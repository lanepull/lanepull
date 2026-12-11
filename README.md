<div align="center">

<img src="website/favicon.svg" width="80" height="80" alt="Lanepull" />

# Lanepull

**A quiet, lightweight download manager for Windows.**

[![Windows](https://img.shields.io/badge/Windows-10%20%26%2011-0078D4?style=flat-square)](#install)
[![Size](https://img.shields.io/badge/Binary-~3.9%20MB-2563EB?style=flat-square)](#footprint--measurements)
[![Idle RAM](https://img.shields.io/badge/Idle%20RAM-~0.54%20MB%20tray%20%7C%20~0.62%20MB%20open-10B981?style=flat-square)](#footprint--measurements)
[![License: MIT](https://img.shields.io/badge/License-MIT-64748B?style=flat-square)](LICENSE)

[Website](https://aisyalfawwaz.github.io/lanepull/) · [Releases](https://github.com/aisyalfawwaz/lanepull/releases) · [Install](#install) · [Browser Extension](#browser-extension) · [Measurements](#footprint--measurements) · [Known Trade-offs](#known-trade-offs)

</div>

---

## Why I built this

Most download tools on Windows tend to fall into one of three buckets: paid apps with frequent trial popups, older utilities whose interfaces feel frozen in 2003, or modern web-wrapped apps that sit at 150–300 MB of RAM just waiting in the background.

**Lanepull** is an attempt at something quieter: a small single executable (~3.9 MB) that stays near half a megabyte of RAM while idle in the tray, splits supported downloads across parallel connections, and writes directly to final file offsets so multi-gigabyte files don't freeze at 99% waiting to merge temporary chunks.

It is free, MIT-licensed, and has no telemetry, ads, or bundled updaters.

---

## What it does well

- **Small idle footprint:** Around `0.62 MB` private working set with the main window open at rest, and `~0.54 MB` when tucked into the Windows system tray, with ~0% idle CPU. *(Memory rises temporarily during active multi-lane transfers for network and disk buffers, then settles back down afterward.)*
- **Parallel lanes when servers allow it:** Opens up to 32 connections on servers that support HTTP byte ranges. When one lane finishes early, it can split the largest remaining range to help slower lanes catch up. If a server doesn't support range requests, it falls back cleanly to a single stream.
- **No 99% merge pause:** Chunks are written straight to their final file offsets on disk instead of concatenating temporary part files after completion.
- **Crash recovery & link refresh:** Transfer state is checkpointed in SQLite WAL. If your Wi-Fi drops, Windows restarts, or a temporary signed URL expires halfway through a large file, you can paste a fresh URL and keep your existing progress.
- **Browser companion (Chrome / Edge / Brave):** Manifest V3 extension with a clean dark/light confirm dialog (rename, pick folder, adjust lanes, or set a speed cap before starting) plus HLS (`.m3u8`) playlist detection.
- **Local-first security:** The extension bridge binds strictly to `127.0.0.1` with constant-time token auth, `Host` / `Origin` checks (rejecting cross-origin web pages and `Origin: null`), SSRF/redirect filtering, and Windows DPAPI encryption for captured cookies.

---

## Footprint & measurements

Measured on Windows 11 (x64) at rest using Windows Performance Counters (`Working Set - Private`) and a 3-second idle CPU sample. Results vary slightly across machines and Windows builds:

| Metric | Lanepull (measured) | Typical other download managers | Typical web-wrapped desktop apps |
|---|---:|---:|---:|
| Executable size | ~3.9 MB | 12 – 45 MB | 80 – 180 MB |
| Idle RAM (window open) | ~0.62 MB | 3 – 25 MB | 150 – 300 MB |
| Idle RAM (system tray) | ~0.54 MB | 3 – 15 MB | 100 – 220 MB |
| Idle CPU (3 s window) | ~0.0% (`0 ms`) | 0.0 – 0.3% | 0.2 – 2.0% |
| Post-download merge at 99% | None (direct offset I/O) | Often pauses on large files | Varies |

### Measure it yourself

Rather than taking numbers in a README at face value, you can check `lanepull.exe` directly on your own PC in PowerShell:

```powershell
# Private Working Set (matches Task Manager's Memory column)
[math]::Round((Get-Counter "\Process(lanepull)\Working Set - Private").CounterSamples[0].CookedValue / 1MB, 2)

# Idle CPU time over 3 seconds (in milliseconds)
$p = Get-Process lanepull; $t0 = $p.TotalProcessorTime.TotalMilliseconds; Start-Sleep 3; $p.Refresh(); [math]::Round($p.TotalProcessorTime.TotalMilliseconds - $t0, 2)
```

---

## Known trade-offs

Being upfront about what Lanepull *doesn't* have yet:

- **Windows SmartScreen prompt:** Releases aren't code-signed yet because EV/OV signing certificates cost a few hundred dollars per year. Every release includes `SHA256SUMS.txt`, and you can always inspect and compile it directly from source.
- **Windows only (for now):** The ultra-light UI talks directly to Windows APIs (`Win32` / `GDI` / `DWM`). macOS and Linux builds are not yet available.
- **No BitTorrent / Magnet links yet:** Focused strictly on HTTP/HTTPS downloads and HLS (`.m3u8`) streams for now.
- **Server speed limits still apply:** Parallel lanes help most when a server throttles per connection. If a host caps bandwidth per IP or disables range requests, speed will naturally match a single connection.

---

## Install

### Option 1 — Download a prebuilt release

Grab `lanepull.exe` and `lanepull-extension.zip` from [GitHub Releases](https://github.com/aisyalfawwaz/lanepull/releases/latest), verify against `SHA256SUMS.txt`, and run `lanepull.exe` directly (portable) or place it anywhere you like.

### Option 2 — Build & install from source (Windows 10/11, no admin required)

Requires the Rust toolchain (`msvc` target):

```powershell
cd desktop-rs
cargo build --release
cd ..
.\install-lanepull.ps1
```

`install-lanepull.ps1` installs into `%LOCALAPPDATA%\Programs\Lanepull\`, creates Start Menu & Desktop shortcuts, registers a clean uninstaller in Windows **Installed Apps**, and pre-pairs the browser extension with your local token.

### Browser extension

1. Open `chrome://extensions`, `edge://extensions`, or `brave://extensions`.
2. Enable **Developer mode**.
3. Click **Load unpacked** and select `%LOCALAPPDATA%\Programs\Lanepull\extension` (or the unzipped `lanepull-extension` folder from Releases).
4. Start **Lanepull** — the popup should show **Online**.

---

## Project layout

```text
├── engine/          # Async multi-lane HTTP/HLS engine, SQLite WAL persistence & local RPC
├── desktop-rs/      # Compact Windows UI, dark/light owner-draw dialogs & system tray
├── extension/       # Chrome / Edge / Brave Manifest V3 companion extension
├── website/         # Static product site & strict-CSP local preview server
└── install-lanepull.ps1
```

Run the engine test suite:

```powershell
cd engine
cargo test
```

---

## Contributing & support

Bug reports, edge-case URLs, and focused pull requests are always welcome — see [CONTRIBUTING.md](CONTRIBUTING.md).

If Lanepull happens to save you time, leaving a **Star** makes it easier for others to stumble across it. Optional sponsorships via [GitHub Sponsors](https://github.com/sponsors/aisyalfawwaz) go toward an official Windows code-signing certificate and browser store listings, though a thoughtful issue report helps just as much.

Released under the [MIT License](LICENSE).
