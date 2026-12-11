# Security Policy

## Reporting a vulnerability

If you discover a security issue in Lanepull — especially around the local RPC bridge (`127.0.0.1`), SSRF/redirect filtering, filename/path sanitization, DPAPI storage, or the browser extension — please **do not** open a public issue.

Instead, report it privately via GitHub's **Security Advisories** tab (`Security -> Report a vulnerability`) on https://github.com/lanepull/lanepull/security/advisories/new.

We aim to acknowledge reports within 48 hours and coordinate a fix before public disclosure.

## Security invariants we maintain

- **Loopback-only RPC:** `crates/lanepull-core/src/server.rs` binds strictly to `127.0.0.1`, enforces exact `Host` header + bound port matching (DNS-rebinding defense), rejects `Origin: null` and non-extension cross-origin requests with `403`, and verifies a 256-bit local token in constant time with rate limiting.
- **SSRF & redirect protection:** `crates/lanepull-core/src/security.rs` and `probe.rs` reject loopback, RFC1918, CGNAT, link-local, IPv6-mapped IPv4 (`::ffff:127.0.0.1`), and cloud metadata addresses both initially and across HTTP `30x` redirects.
- **Session privacy:** Captured cookies are encrypted at rest with Windows DPAPI, stripped on cross-origin redirects, and excluded from API/WebSocket serialization (`#[serde(skip_serializing)]`).
- **OS & filesystem hygiene:** Process startup enforces `PreferSystem32Images`, completed downloads receive Windows Mark-of-the-Web (`Zone.Identifier`), and filenames/paths reject traversal, mixed-slash UNC paths, ADS (`:`), and reserved DOS device names.

## Supported versions

| Version | Supported |
|---|---|
| `1.x` | Yes |
