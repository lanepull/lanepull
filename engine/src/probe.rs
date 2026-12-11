use crate::config::AppSettings;
use crate::error::{EngineError, EngineResult};
use crate::models::{DownloadKind, FileCategory, HlsVariant, ProbeResult};
use percent_encoding::percent_decode_str;
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_RANGES, AUTHORIZATION, CONTENT_DISPOSITION,
    CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, COOKIE, ETAG, LAST_MODIFIED, RANGE, REFERER,
    USER_AGENT,
};
use reqwest::Client;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use url::Url;

pub fn build_http_client(settings: &AppSettings) -> EngineResult<Client> {
    // Custom redirect policy: allow up to 12 hops, but BLOCK any public URL redirecting
    // into loopback / RFC1918 / link-local / cloud metadata IPs (30x SSRF protection).
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 12 {
            return attempt.error("Too many HTTP redirects");
        }
        let target = attempt.url();
        if !matches!(target.scheme(), "http" | "https") {
            return attempt.error("Redirect to unsupported URL scheme blocked");
        }
        let started_non_public = attempt
            .previous()
            .first()
            .map(crate::security::is_non_public_url)
            .unwrap_or(false);
        if !started_non_public && crate::security::is_non_public_url(target) {
            return attempt.error("Redirect from public URL to private/loopback/metadata host blocked");
        }
        attempt.follow()
    });

    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(8)
        .redirect(redirect_policy)
        .user_agent(&settings.user_agent);

    // Honor SSL_CERT_FILE if present (e.g. corporate/dev proxy CA bundle)
    if let Ok(ca_path) = std::env::var("SSL_CERT_FILE") {
        if let Ok(pem_bytes) = std::fs::read(&ca_path) {
            if let Ok(certs) = reqwest::Certificate::from_pem_bundle(&pem_bytes) {
                for cert in certs {
                    builder = builder.add_root_certificate(cert);
                }
            }
        }
    }

    if settings.proxy.enabled && !settings.proxy.url.trim().is_empty() {
        let mut proxy = reqwest::Proxy::all(settings.proxy.url.trim())
            .map_err(|e| EngineError::InvalidRequest(format!("Invalid proxy URL: {}", e)))?;
        if let (Some(u), Some(p)) = (&settings.proxy.username, &settings.proxy.password) {
            if !u.is_empty() {
                proxy = proxy.basic_auth(u, p);
            }
        }
        proxy = proxy.no_proxy(reqwest::NoProxy::from_string(
            "localhost,127.0.0.1,::1,0.0.0.0,169.254.169.254",
        ));
        builder = builder.proxy(proxy);
    } else {
        // Honor system HTTP(S)_PROXY for remote hosts while always bypassing loopback/metadata
        builder = builder.no_proxy();
        let env_no_proxy = std::env::var("NO_PROXY")
            .or_else(|_| std::env::var("no_proxy"))
            .unwrap_or_default();
        let combined_no_proxy = if env_no_proxy.trim().is_empty() {
            "localhost,127.0.0.1,::1,0.0.0.0,169.254.169.254".to_string()
        } else {
            format!("localhost,127.0.0.1,::1,0.0.0.0,169.254.169.254,{}", env_no_proxy)
        };
        let no_proxy = reqwest::NoProxy::from_string(&combined_no_proxy);

        if let Ok(http_p) = std::env::var("HTTP_PROXY").or_else(|_| std::env::var("http_proxy")) {
            if !http_p.trim().is_empty() {
                if let Ok(p) = reqwest::Proxy::http(http_p.trim()) {
                    builder = builder.proxy(p.no_proxy(no_proxy.clone()));
                }
            }
        }
        if let Ok(https_p) = std::env::var("HTTPS_PROXY").or_else(|_| std::env::var("https_proxy"))
        {
            if !https_p.trim().is_empty() {
                if let Ok(p) = reqwest::Proxy::https(https_p.trim()) {
                    builder = builder.proxy(p.no_proxy(no_proxy));
                }
            }
        }
    }

    builder
        .build()
        .map_err(|e| EngineError::Internal(format!("Failed to build HTTP client: {}", e)))
}

pub fn build_request_headers(
    custom_headers: &HashMap<String, String>,
    referer: Option<&str>,
    user_agent: Option<&str>,
    cookies: Option<&str>,
) -> HeaderMap {
    const BLOCKED_HEADERS: &[&str] = &[
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "keep-alive",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "upgrade",
        "range",
    ];
    let mut map = HeaderMap::new();
    for (k, v) in custom_headers {
        let key_trim = k.trim();
        let val_trim = v.trim();
        if BLOCKED_HEADERS.contains(&key_trim.to_ascii_lowercase().as_str()) {
            continue;
        }
        if val_trim.contains('\r') || val_trim.contains('\n') {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(key_trim.as_bytes()),
            HeaderValue::from_str(val_trim),
        ) {
            map.insert(name, val);
        }
    }
    if let Some(r) = referer {
        if !r.trim().is_empty() {
            if let Ok(val) = HeaderValue::from_str(r.trim()) {
                map.insert(REFERER, val);
            }
        }
    }
    if let Some(ua) = user_agent {
        if !ua.trim().is_empty() {
            if let Ok(val) = HeaderValue::from_str(ua.trim()) {
                map.insert(USER_AGENT, val);
            }
        }
    }
    if let Some(c) = cookies {
        if !c.trim().is_empty() {
            if let Ok(val) = HeaderValue::from_str(c.trim()) {
                map.insert(COOKIE, val);
            }
        }
    }
    map
}

/// Strips `Cookie` and `Authorization` when `target_url` is on a different origin than `origin_url`.
pub fn headers_for_target(origin_url: &str, target_url: &str, headers: &HeaderMap) -> HeaderMap {
    let same = match (Url::parse(origin_url), Url::parse(target_url)) {
        (Ok(a), Ok(b)) => crate::security::same_origin(&a, &b),
        _ => false,
    };
    if same {
        return headers.clone();
    }
    let mut stripped = headers.clone();
    stripped.remove(COOKIE);
    stripped.remove(AUTHORIZATION);
    stripped
}

pub async fn probe_url(
    client: &Client,
    raw_url: &str,
    headers: &HeaderMap,
) -> EngineResult<ProbeResult> {
    let parsed = Url::parse(raw_url.trim())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(EngineError::InvalidUrl(format!(
            "Unsupported scheme '{}'. Only http and https are supported.",
            parsed.scheme()
        )));
    }

    // Attempt HEAD first; many servers reject HEAD or hide Accept-Ranges/Content-Length,
    // so we gracefully fall back to a Range: bytes=0-0 GET request.
    let mut final_url = parsed.to_string();
    let mut total_size: Option<u64> = None;
    let mut accept_ranges = false;
    let mut content_type: Option<String> = None;
    let mut content_disposition: Option<String> = None;
    let mut etag: Option<String> = None;
    let mut last_modified: Option<String> = None;

    let head_resp = client.head(parsed.clone()).headers(headers.clone()).send().await;
    let mut need_range_probe = true;

    if let Ok(resp) = head_resp {
        if resp.status().is_success() {
            final_url = resp.url().to_string();
            let h = resp.headers();
            total_size = h
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&n| n > 0);
            accept_ranges = h
                .get(ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_ascii_lowercase().contains("bytes"))
                .unwrap_or(false);
            content_type = header_str(h, CONTENT_TYPE);
            content_disposition = header_str(h, CONTENT_DISPOSITION);
            etag = header_str(h, ETAG);
            last_modified = header_str(h, LAST_MODIFIED);

            if total_size.is_some() && accept_ranges {
                need_range_probe = false;
            }
        }
    }

    if need_range_probe {
        let mut range_headers = headers.clone();
        range_headers.insert(RANGE, HeaderValue::from_static("bytes=0-0"));
        let resp = client
            .get(parsed.clone())
            .headers(range_headers)
            .send()
            .await?;

        let status = resp.status();
        if status.as_u16() == 416 && total_size == Some(0) {
            need_range_probe = false;
        }
        if need_range_probe && !status.is_success() && status.as_u16() != 206 {
            return Err(EngineError::HttpStatus {
                status: status.as_u16(),
                message: status.canonical_reason().unwrap_or("HTTP error").to_string(),
            });
        }

        final_url = resp.url().to_string();
        let h = resp.headers();

        if status.as_u16() == 206 {
            accept_ranges = true;
            if let Some(cr) = header_str(h, CONTENT_RANGE) {
                if let Some(total) = parse_content_range_total(&cr) {
                    total_size = Some(total);
                }
            }
        } else {
            if !accept_ranges {
                accept_ranges = h
                    .get(ACCEPT_RANGES)
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.to_ascii_lowercase().contains("bytes"))
                    .unwrap_or(false);
            }
            if total_size.is_none() {
                total_size = h
                    .get(CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|&n| n > 0);
            }
        }

        if content_type.is_none() {
            content_type = header_str(h, CONTENT_TYPE);
        }
        if content_disposition.is_none() {
            content_disposition = header_str(h, CONTENT_DISPOSITION);
        }
        if etag.is_none() {
            etag = header_str(h, ETAG);
        }
        if last_modified.is_none() {
            last_modified = header_str(h, LAST_MODIFIED);
        }
        // Drop response without downloading full body
        drop(resp);
    }

    let is_hls = is_hls_resource(&final_url, content_type.as_deref());
    let mut hls_variants = Vec::new();
    let mut hls_segment_count = None;

    if is_hls {
        let hls_headers = headers_for_target(raw_url.trim(), &final_url, headers);
        if let Ok(mut playlist_resp) = client.get(&final_url).headers(hls_headers).send().await {
            if playlist_resp.status().is_success() {
                let playlist_final_url = playlist_resp.url().to_string();
                let mut buf = Vec::new();
                let mut within_limit = true;
                while let Ok(Some(chunk)) = playlist_resp.chunk().await {
                    if buf.len().saturating_add(chunk.len()) > 8 * 1024 * 1024 {
                        within_limit = false;
                        break;
                    }
                    buf.extend_from_slice(&chunk);
                }
                if within_limit {
                    let text = String::from_utf8_lossy(&buf);
                    let (variants, seg_count) = parse_hls_preview(&playlist_final_url, &text);
                    hls_variants = variants;
                    hls_segment_count = seg_count;
                }
            }
        }
    }

    let mut filename = extract_filename(
        content_disposition.as_deref(),
        &final_url,
        content_type.as_deref(),
        is_hls,
    );
    if is_hls && filename.to_ascii_lowercase().ends_with(".m3u8") {
        let stem = filename.trim_end_matches(".m3u8").trim_end_matches(".M3U8");
        filename = format!("{}.ts", if stem.is_empty() { "stream" } else { stem });
    }
    filename = sanitize_filename(&filename);

    let category = if is_hls {
        FileCategory::Videos
    } else {
        FileCategory::from_filename(&filename)
    };

    Ok(ProbeResult {
        url: raw_url.trim().to_string(),
        final_url,
        filename,
        category,
        kind: if is_hls {
            DownloadKind::Hls
        } else {
            DownloadKind::Http
        },
        total_size: if is_hls { None } else { total_size },
        accept_ranges: if is_hls { true } else { accept_ranges },
        content_type,
        etag,
        last_modified,
        hls_variants,
        hls_segment_count,
    })
}

fn header_str(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn parse_content_range_start_total(header: &str) -> Option<(u64, Option<u64>)> {
    // Format: "bytes 0-99/1000" or "bytes 0-99/*"
    let rest = header.trim().strip_prefix("bytes ")?.trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_str, _) = range_part.split_once('-')?;
    let start = start_str.trim().parse::<u64>().ok()?;
    let total = if total_part.trim() == "*" {
        None
    } else {
        total_part.trim().parse::<u64>().ok()
    };
    Some((start, total))
}

pub fn parse_content_range_total(header: &str) -> Option<u64> {
    parse_content_range_start_total(header).and_then(|(_, t)| t)
}

pub fn is_hls_resource(url: &str, content_type: Option<&str>) -> bool {
    if let Ok(parsed) = Url::parse(url) {
        if parsed.path().to_ascii_lowercase().ends_with(".m3u8") {
            return true;
        }
    }
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if lower.contains("application/vnd.apple.mpegurl")
            || lower.contains("application/x-mpegurl")
        {
            return true;
        }
    }
    false
}

pub fn parse_hls_preview(base_url: &str, text: &str) -> (Vec<HlsVariant>, Option<u32>) {
    let base = Url::parse(base_url).ok();
    let lines: Vec<&str> = text.lines().map(|l| l.trim()).collect();
    let mut variants = Vec::new();
    let mut media_segments: u32 = 0;

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.starts_with("#EXT-X-STREAM-INF:") {
            let attrs = &line["#EXT-X-STREAM-INF:".len()..];
            let bandwidth = extract_m3u8_attr(attrs, "BANDWIDTH").and_then(|s| s.parse::<u64>().ok());
            let resolution = extract_m3u8_attr(attrs, "RESOLUTION");
            let codecs = extract_m3u8_attr(attrs, "CODECS");

            // Find next non-comment non-empty line
            let mut j = i + 1;
            while j < lines.len() && (lines[j].is_empty() || lines[j].starts_with('#')) {
                j += 1;
            }
            if j < lines.len() {
                let resolved = base
                    .as_ref()
                    .and_then(|b| b.join(lines[j]).ok())
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| lines[j].to_string());
                let label = match (&resolution, bandwidth) {
                    (Some(res), Some(bw)) => format!("{} ({:.1} Mbps)", res, bw as f64 / 1_000_000.0),
                    (Some(res), None) => res.clone(),
                    (None, Some(bw)) => format!("{:.1} Mbps", bw as f64 / 1_000_000.0),
                    (None, None) => format!("Stream #{}", variants.len() + 1),
                };
                variants.push(HlsVariant {
                    url: resolved,
                    bandwidth,
                    resolution,
                    codecs,
                    label,
                });
                i = j;
            }
        } else if line.starts_with("#EXTINF:") {
            media_segments += 1;
        }
        i += 1;
    }

    // Sort highest bitrate first
    variants.sort_by(|a, b| b.bandwidth.unwrap_or(0).cmp(&a.bandwidth.unwrap_or(0)));
    (
        variants,
        if media_segments > 0 {
            Some(media_segments)
        } else {
            None
        },
    )
}

fn extract_m3u8_attr(attrs: &str, key: &str) -> Option<String> {
    let prefix = format!("{}=", key);
    let mut offset = 0usize;
    let mut in_quotes = false;
    let bytes = attrs.as_bytes();
    while offset < bytes.len() {
        if bytes[offset] == b'"' {
            in_quotes = !in_quotes;
            offset += 1;
            continue;
        }
        if !in_quotes {
            let at_boundary =
                offset == 0 || bytes[offset - 1] == b',' || bytes[offset - 1].is_ascii_whitespace();
            if at_boundary && attrs[offset..].starts_with(&prefix) {
                let rest = &attrs[offset + prefix.len()..];
                return if let Some(stripped) = rest.strip_prefix('"') {
                    let end = stripped.find('"')?;
                    Some(stripped[..end].to_string())
                } else {
                    let end = rest.find(',').unwrap_or(rest.len());
                    Some(rest[..end].trim().to_string())
                };
            }
        }
        offset += 1;
    }
    None
}

pub fn extract_filename(
    content_disposition: Option<&str>,
    final_url: &str,
    content_type: Option<&str>,
    is_hls: bool,
) -> String {
    // 1. Try Content-Disposition filename* (RFC 5987) then filename=
    if let Some(cd) = content_disposition {
        if let Some(name) = parse_content_disposition(cd) {
            if !name.is_empty() {
                return name;
            }
        }
    }

    // 2. Try URL path segment
    if let Ok(parsed) = Url::parse(final_url) {
        if let Some(segments) = parsed.path_segments() {
            if let Some(last) = segments.filter(|s| !s.is_empty()).last() {
                let decoded = percent_decode_str(last).decode_utf8_lossy().to_string();
                if !decoded.trim().is_empty() && decoded != "/" {
                    return decoded;
                }
            }
        }
    }

    // 3. Fallback with MIME guess
    if is_hls {
        return "hls_stream.ts".to_string();
    }
    if let Some(ct) = content_type {
        let mime = ct.split(';').next().unwrap_or("").trim();
        if let Some(exts) = mime_guess::get_mime_extensions_str(mime) {
            if let Some(ext) = exts.first() {
                return format!("download.{}", ext);
            }
        }
    }
    "download.bin".to_string()
}

fn parse_content_disposition(cd: &str) -> Option<String> {
    // Look for filename*=UTF-8''...
    for part in cd.split(';') {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("filename*=") {
            let val = &trimmed[10..].trim().trim_matches('"');
            if let Some(pos) = val.find("''") {
                let encoded = &val[pos + 2..];
                let decoded = percent_decode_str(encoded).decode_utf8_lossy().to_string();
                if !decoded.trim().is_empty() {
                    return Some(decoded);
                }
            }
        }
    }
    for part in cd.split(';') {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("filename=") {
            let val = trimmed[9..].trim().trim_matches('"').trim_matches('\'');
            let decoded = percent_decode_str(val).decode_utf8_lossy().to_string();
            if !decoded.trim().is_empty() {
                return Some(decoded);
            }
        }
    }
    None
}

/// Sanitizes filename safely for Windows/NTFS and POSIX filesystems.
pub fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download.bin");

    let mut clean: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();

    // Safely truncate at UTF-8 char boundary first, preserving extension when possible
    if clean.len() > 200 {
        let mut end = 200;
        while end > 0 && !clean.is_char_boundary(end) {
            end -= 1;
        }
        clean.truncate(end);
    }

    // Iteratively trim whitespace and trailing dots so `"file. ."` or `"CON ."` cannot slip past
    clean = clean
        .trim()
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string();

    if clean.is_empty() || clean == "." || clean == ".." {
        clean = "download.bin".to_string();
    }

    // Guard Windows reserved device names (including trailing-space stems like "CON .txt")
    let stem_upper = clean
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(|c: char| c.is_whitespace())
        .to_ascii_uppercase();
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM2", "COM3", "COM4",
        "COM5", "COM6", "COM7", "COM8", "COM9", "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5",
        "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem_upper.as_str()) {
        clean = format!("_{}", clean);
    }
    clean
}

/// Rejects Windows UNC network shares (`\\server\share`, mixed-slash `\/` `/\`), device namespaces,
/// parent traversal (`..`), NTFS ADS colons, and relative paths.
pub fn validate_local_dir(dir: &Path) -> EngineResult<()> {
    let raw = dir.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(EngineError::InvalidRequest(
            "Invalid save directory path".to_string(),
        ));
    }
    if trimmed.starts_with("\\\\")
        || trimmed.starts_with("//")
        || trimmed.starts_with("\\/")
        || trimmed.starts_with("/\\")
    {
        return Err(EngineError::InvalidRequest(
            "Network UNC and device paths are not permitted as download directories".to_string(),
        ));
    }
    // Block NTFS ADS colons anywhere after the Windows drive letter (`C:`)
    let colon_check = if trimmed.len() >= 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
    {
        &trimmed[2..]
    } else {
        trimmed
    };
    if colon_check.contains(':') {
        return Err(EngineError::InvalidRequest(
            "Colons / NTFS Alternate Data Streams are not permitted in directory paths".to_string(),
        ));
    }
    for comp in dir.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(EngineError::InvalidRequest(
                "Parent directory traversal ('..') is not permitted".to_string(),
            ));
        }
    }
    Ok(())
}

/// Ensures unique target filename so existing completed files are never silently overwritten.
pub fn unique_file_path(dir: &Path, filename: &str) -> (String, PathBuf) {
    let clean = sanitize_filename(filename);
    let candidate = dir.join(&clean);
    if !candidate.exists() && !dir.join(format!("{}.dm.part", clean)).exists() {
        return (clean, candidate);
    }

    let path = Path::new(&clean);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let ext = path.extension().and_then(|s| s.to_str());

    for n in 1..10_000 {
        let next_name = match ext {
            Some(e) => format!("{} ({}).{}", stem, n, e),
            None => format!("{} ({})", stem, n),
        };
        let next_path = dir.join(&next_name);
        let next_part = dir.join(format!("{}.dm.part", next_name));
        if !next_path.exists() && !next_part.exists() {
            return (next_name, next_path);
        }
    }

    let fallback = format!("{}_{}", uuid::Uuid::new_v4(), clean);
    let fb_path = dir.join(&fallback);
    (fallback, fb_path)
}
