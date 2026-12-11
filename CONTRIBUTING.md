# Contributing to Lanepull

Thanks for taking the time to look at Lanepull. Whether it's a small typo, a tricky download URL that didn't resume cleanly, or a pull request, thoughtful contributions are very welcome.

## Guiding Principles

Before making large changes, keep in mind what Lanepull tries to protect:

1. **Stay light:** Avoid adding heavy dependencies, background polling timers, or runtime layers that bloat binary size or idle RAM.
2. **Stay safe by default:** Any change touching the local RPC server, browser extension, URL handling, or file paths should preserve strict localhost isolation, SSRF guards, and path sanitization.
3. **Keep the UI calm and compact:** Prefer clear layout and native responsiveness over decorative clutter.

## Local Development

```powershell
# Run core engine tests
cd engine
cargo test

# Type-check and build the Windows app
cd ..\desktop-rs
cargo check
cargo build --release
```

To preview the static website locally:

```powershell
node website/serve.mjs
# Open http://127.0.0.1:4173
```

## Reporting Bugs

If a download fails, stalls, or behaves unexpectedly, please open a bug report with:

- Your Windows version (e.g. Windows 11 24H2)
- Whether the issue happened via a direct link, HLS stream, or the browser extension
- A public example URL (if possible) — please never paste private cookies, tokens, or personal credentials

Thank you for helping make Lanepull better.
