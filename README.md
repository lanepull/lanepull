<div align="center">

<img src="assets/brand/lanepull-logo.svg" width="76" height="76" alt="Lanepull" />

# Lanepull

A small, quiet download manager for Windows 10 & 11.

[![Release](https://img.shields.io/github/v/release/lanepull/lanepull?style=flat-square&color=2563EB)](https://github.com/lanepull/lanepull/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/lanepull/lanepull/total?style=flat-square&color=059669)](https://github.com/lanepull/lanepull/releases)
[![Stars](https://img.shields.io/github/stars/lanepull/lanepull?style=flat-square&color=F59E0B)](https://github.com/lanepull/lanepull/stargazers)
[![Good First Issues](https://img.shields.io/github/issues/lanepull/lanepull/good%20first%20issue?style=flat-square&color=7C3AED&label=good%20first%20issues)](https://github.com/lanepull/lanepull/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22)
<br />
[![Windows](https://img.shields.io/badge/Windows-10%20%26%2011-0078D4?style=flat-square)](#install)
[![Binary](https://img.shields.io/badge/Size-3.91%20MB-2563EB?style=flat-square)](#footprint)
[![Idle RAM](https://img.shields.io/badge/Idle%20RAM-~0.54%20MB%20tray%20%7C%20~0.62%20MB%20open-10B981?style=flat-square)](#footprint)
[![License: MIT](https://img.shields.io/badge/License-MIT-64748B?style=flat-square)](LICENSE)

[Website](https://lanepull.github.io/) · [Releases](https://github.com/lanepull/lanepull/releases) · [Architecture](docs/ARCHITECTURE.md) · [Branching](docs/BRANCHING.md) · [Good First Issues](https://github.com/lanepull/lanepull/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22)

</div>

---

We built Lanepull because we wanted a Windows download manager that stays out of the way: no paid nags, no 200 MB idle background process, and no long freeze at 99% waiting to stitch temporary chunks back together.

It ships as a single `3.91 MB` executable with a Manifest V3 companion extension for Chrome, Edge, and Brave.

## What it does

- **Stays light at rest:** Around `0.62 MB` private working set while open and `~0.54 MB` in the system tray, with ~0% idle CPU. Memory rises temporarily during active multi-lane transfers for buffers, then drops back down.
- **Parallel lanes when supported:** Uses up to 32 connections on servers that allow HTTP byte ranges, splitting remaining work when a lane finishes early. Falls back to a single stream otherwise.
- **Direct offset writes:** Writes chunks straight to their final positions on disk, avoiding a separate post-download merge step on multi-gigabyte files.
- **Safe resume & URL refresh:** Checkpoints progress in SQLite WAL so dropped connections, restarts, or expired signed URLs don't cost your progress.
- **Local browser bridge:** Catches browser downloads and HLS (`.m3u8`) streams over `127.0.0.1` only, with a confirm popup before starting, token auth, and Windows DPAPI cookie encryption.

## Footprint

Measured on Windows 11 (x64) at rest via Windows Performance Counters (`Working Set - Private`) and a 3-second idle CPU sample. Numbers will vary slightly across machines:

| Metric | Lanepull | Typical other download managers | Typical web-wrapped apps |
|---|---:|---:|---:|
| Executable size | 3.91 MB | 12 – 45 MB | 80 – 180 MB |
| Idle RAM (open) | ~0.62 MB | 3 – 25 MB | 150 – 300 MB |
| Idle RAM (tray) | ~0.54 MB | 3 – 15 MB | 100 – 220 MB |
| Idle CPU (3 s) | ~0.0% (`0 ms`) | 0.0 – 0.3% | 0.2 – 2.0% |

Verify on your own PC in PowerShell:

```powershell
# Private Working Set (matches Task Manager's Memory column)
[math]::Round((Get-Counter "\Process(lanepull)\Working Set - Private").CounterSamples[0].CookedValue / 1MB, 2)

# Idle CPU time across 3 seconds (ms)
$p = Get-Process lanepull; $t0 = $p.TotalProcessorTime.TotalMilliseconds; Start-Sleep 3; $p.Refresh(); [math]::Round($p.TotalProcessorTime.TotalMilliseconds - $t0, 2)
```

## Current limitations

- **Unsigned binary:** Windows SmartScreen may show an "Unknown publisher" notice on first run until we can fund a code-signing certificate. Releases include `SHA256SUMS.txt`, and building from source takes ~2 minutes.
- **Windows only for now:** The UI talks directly to Win32 / GDI / DWM.
- **HTTP/HTTPS & HLS only:** No BitTorrent or Magnet links yet.
- **Server caps still apply:** Parallel lanes help when a host throttles per connection, not when it caps total speed per IP.

## Install

**Prebuilt:** Download `lanepull.exe` and `lanepull-extension.zip` from [GitHub Releases](https://github.com/lanepull/lanepull/releases/latest) and verify against `SHA256SUMS.txt`.

**From source (Windows 10/11, no admin required):**

```powershell
cargo build --release -p lanepull-desktop
.\packaging\windows\install.ps1
```

**Browser extension (Chrome / Edge / Brave):** Open `chrome://extensions` or `edge://extensions`, turn on **Developer mode**, click **Load unpacked**, and select `%LOCALAPPDATA%\Programs\Lanepull\extension` (or the extracted release zip).

## Repository structure

```text
crates/lanepull-core/       Core async HTTP/HLS download engine, SQLite WAL & localhost RPC
crates/lanepull-desktop/    Windows Win32/GDI UI, dark/light dialogs & system tray host
extensions/chromium/        Chrome / Edge / Brave Manifest V3 companion extension
web/                        Static landing page & strict-CSP local preview server
packaging/                  Windows per-user installer & Winget manifests
docs/                       Architecture & Git branching guides
```

## Contributing & maintainers welcome :)

Pull requests target **`develop`** — see [docs/BRANCHING.md](docs/BRANCHING.md), [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), and [CONTRIBUTING.md](CONTRIBUTING.md). Look for [`good first issue`](https://github.com/lanepull/lanepull/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22) if you want a small starting point.

This project is very open: whether you want to fix a tiny bug, suggest an improvement, or even step in to share maintainer responsibilities, feel free to say hi in [Discussions](https://github.com/lanepull/lanepull/discussions) :)

If Lanepull helps you out, starring the repo makes it easier for others to find. Optional sponsorships via [GitHub Sponsors](https://github.com/sponsors/aisyalfawwaz) help cover code-signing and browser store fees.

MIT License — see [LICENSE](LICENSE).
