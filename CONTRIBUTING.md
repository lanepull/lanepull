# Contributing to Lanepull

Thanks for taking the time to look at Lanepull. Whether it's a small typo, a tricky download URL that didn't resume cleanly, or a pull request, thoughtful contributions are welcome.

## Guiding principles

Before making larger changes, keep in mind what we try to protect:

1. **Stay light:** Avoid heavy dependencies, background polling timers, or runtime layers that bloat binary size or idle RAM.
2. **Stay safe by default:** Changes touching the local RPC server, browser extension, URL handling, or file paths should preserve strict localhost isolation, SSRF guards, and path sanitization (see [SECURITY.md](SECURITY.md)).
3. **Keep the UI calm and compact:** Prefer clear layout and native responsiveness over decorative clutter.

## Branching & pull requests

Please branch off **`develop`** and open pull requests targeting **`develop`** (we keep `main` strictly for tagged stable releases). See [docs/BRANCHING.md](docs/BRANCHING.md) for branch naming conventions (`feat/*`, `fix/*`, `docs/*`, `refactor/*`, `chore/*`).

## Local development

From the repository root:

```powershell
# Run the full Rust workspace test suite
cargo test --workspace

# Verify zero warnings across all crates
$env:RUSTFLAGS = "-D warnings"
cargo check --workspace

# Build the optimized Windows executable (target\release\lanepull.exe)
cargo build --release -p lanepull-desktop
```

To preview the static website locally:

```powershell
node web/serve.mjs
# Open http://127.0.0.1:4173
```

## Reporting bugs

If a download fails, stalls, or behaves unexpectedly, open a bug report with:

- Your Windows version (e.g. Windows 11 24H2)
- Whether it happened via a direct link, HLS stream, or the browser extension
- A public example URL if possible — please never paste private cookies, tokens, or personal credentials

For security vulnerabilities, see [SECURITY.md](SECURITY.md).
