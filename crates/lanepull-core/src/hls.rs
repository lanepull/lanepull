use crate::config::AppSettings;
use crate::downloader::{compute_sha256, DownloadOutcome, LiveProgressTracker};
use crate::error::{EngineError, EngineResult};
use crate::models::{DownloadStatus, SegmentState, SegmentStatus};
use crate::probe::{headers_for_target, parse_hls_preview};
use crate::throttle::BandwidthLimiter;
use reqwest::header::HeaderMap;
use reqwest::Client;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use url::Url;

const MAX_PLAYLIST_BYTES: usize = 8 * 1024 * 1024; // 8 MiB cap against hostile playlists
const MAX_HLS_SEGMENTS: usize = 50_000;

pub struct HlsDownloadContext {
    pub url: String,
    pub part_path: String,
    pub file_path: String,
    pub max_connections: u32,
    pub expected_sha256: Option<String>,
    pub headers: HeaderMap,
    pub settings: AppSettings,
    pub client: Client,
    pub tracker: Arc<LiveProgressTracker>,
    pub global_limiter: BandwidthLimiter,
    pub task_limiter: BandwidthLimiter,
    pub cancel: CancellationToken,
}

struct MediaPlaylist {
    init_segment_url: Option<String>,
    segment_urls: Vec<String>,
}

pub async fn run_hls_download<FStatus>(
    ctx: HlsDownloadContext,
    on_status: FStatus,
) -> EngineResult<DownloadOutcome>
where
    FStatus: Fn(DownloadStatus) + Send + Sync,
{
    let playlist = resolve_media_playlist(&ctx.client, &ctx.url, &ctx.headers, &ctx.cancel).await?;
    if playlist.segment_urls.is_empty() {
        return Err(EngineError::InvalidRequest(
            "HLS playlist contains no media segments".to_string(),
        ));
    }

    let total_segments = playlist.segment_urls.len() as u32;
    ctx.tracker.set_hls_progress(0, total_segments);

    // Visual segment slots in UI representing HLS segments grouped neatly
    let temp_dir = PathBuf::from(format!("{}.hls", ctx.part_path));
    fs::create_dir_all(&temp_dir)?;

    if let Some(parent) = Path::new(&ctx.file_path).parent() {
        fs::create_dir_all(parent)?;
    }

    // Download optional fMP4 init segment first
    let init_path = temp_dir.join("init.seg");
    if let Some(init_url) = &playlist.init_segment_url {
        if !init_path.exists() {
            let init_hdrs = headers_for_target(&ctx.url, init_url, &ctx.headers);
            download_one_hls_segment(
                &ctx.client,
                init_url,
                &init_hdrs,
                &init_path,
                &ctx.tracker,
                &ctx.global_limiter,
                &ctx.task_limiter,
                &ctx.cancel,
                ctx.settings.max_retries,
                ctx.settings.retry_backoff_ms,
            )
            .await?;
        }
    }

    // Pre-populate visual segment chunks (up to 32 visual buckets so UI stays ultra-smooth)
    let bucket_count = total_segments.min(32).max(1);
    let initial_visual: Vec<SegmentState> = (0..bucket_count)
        .map(|i| {
            let start = (i as u64 * total_segments as u64) / bucket_count as u64;
            let end = (((i + 1) as u64) * total_segments as u64) / bucket_count as u64;
            SegmentState {
                id: i,
                start,
                current: start,
                end: end.max(start + 1),
                status: SegmentStatus::Pending,
                speed_bps: 0,
                worker_id: None,
                retries: 0,
            }
        })
        .collect();
    ctx.tracker.reset_segments(initial_visual);

    let concurrency = ctx.max_connections.clamp(1, 16) as usize;
    let semaphore = Arc::new(Semaphore::new(concurrency));
    let completed_count = Arc::new(AtomicU32::new(0));
    let fatal_err: Arc<std::sync::Mutex<Option<EngineError>>> =
        Arc::new(std::sync::Mutex::new(None));
    let child_cancel = ctx.cancel.child_token();

    let mut handles = Vec::with_capacity(playlist.segment_urls.len());
    for (idx, seg_url) in playlist.segment_urls.into_iter().enumerate() {
        let seg_path = temp_dir.join(format!("seg_{:06}.ts", idx));
        if seg_path.exists() && fs::metadata(&seg_path).map(|m| m.len() > 0).unwrap_or(false) {
            let len = fs::metadata(&seg_path).map(|m| m.len()).unwrap_or(0);
            ctx.tracker.add_downloaded(len);
            let done = completed_count.fetch_add(1, Ordering::Relaxed) + 1;
            ctx.tracker.set_hls_progress(done, total_segments);
            continue;
        }

        let sem = semaphore.clone();
        let client = ctx.client.clone();
        let headers = headers_for_target(&ctx.url, &seg_url, &ctx.headers);
        let tracker = ctx.tracker.clone();
        let global_limiter = ctx.global_limiter.clone();
        let task_limiter = ctx.task_limiter.clone();
        let cancel = child_cancel.clone();
        let completed = completed_count.clone();
        let fatal = fatal_err.clone();
        let max_retries = ctx.settings.max_retries;
        let backoff_ms = ctx.settings.retry_backoff_ms;

        let handle = tokio::spawn(async move {
            let permit = tokio::select! {
                _ = cancel.cancelled() => return,
                p = sem.acquire_owned() => match p {
                    Ok(p) => p,
                    Err(_) => return,
                }
            };

            let res = download_one_hls_segment(
                &client,
                &seg_url,
                &headers,
                &seg_path,
                &tracker,
                &global_limiter,
                &task_limiter,
                &cancel,
                max_retries,
                backoff_ms,
            )
            .await;

            drop(permit);

            match res {
                Ok(()) => {
                    let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
                    tracker.set_hls_progress(done, total_segments);
                }
                Err(EngineError::Cancelled) => {}
                Err(e) => {
                    let mut g = fatal.lock().unwrap();
                    if g.is_none() {
                        *g = Some(e);
                    }
                    cancel.cancel();
                }
            }
        });
        handles.push(handle);
    }

    for h in handles {
        let _ = h.await;
    }

    if let Some(err) = fatal_err.lock().unwrap().take() {
        return Err(err);
    }
    if ctx.cancel.is_cancelled() {
        return Err(EngineError::Cancelled);
    }

    // Merge segments sequentially into part_path (cancellable)
    on_status(DownloadStatus::Merging);
    let part_path_buf = PathBuf::from(&ctx.part_path);
    let temp_dir_clone = temp_dir.clone();
    let has_init = playlist.init_segment_url.is_some();
    let merge_cancel = ctx.cancel.clone();
    let merged_size = tokio::task::spawn_blocking(move || -> EngineResult<u64> {
        let mut out = File::create(&part_path_buf)?;
        let mut copy_buf = vec![0u8; 512 * 1024];
        let mut total_written = 0u64;

        if has_init {
            let init_file = temp_dir_clone.join("init.seg");
            if init_file.exists() {
                total_written += copy_into(&init_file, &mut out, &mut copy_buf, &merge_cancel)?;
            }
        }
        for idx in 0..total_segments {
            if merge_cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            let seg_file = temp_dir_clone.join(format!("seg_{:06}.ts", idx));
            total_written += copy_into(&seg_file, &mut out, &mut copy_buf, &merge_cancel)?;
        }
        out.sync_data()?;
        Ok(total_written)
    })
    .await
    .map_err(|e| EngineError::Internal(e.to_string()))??;

    // Try optional lossless MP4 remux into a staged temp file BEFORE verifying & finalizing
    let final_target = PathBuf::from(&ctx.file_path);
    let staged_remux = PathBuf::from(format!("{}.remux.mp4", ctx.part_path));
    let mut staged_ready = PathBuf::from(&ctx.part_path);
    if ctx.settings.auto_remux_hls_with_ffmpeg
        && final_target
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("mp4"))
            .unwrap_or(false)
    {
        if let Ok(mut child) = tokio::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-i",
                &ctx.part_path,
                "-c",
                "copy",
                "-movflags",
                "+faststart",
                &staged_remux.to_string_lossy(),
            ])
            .spawn()
        {
            let status_res = tokio::select! {
                _ = ctx.cancel.cancelled() => {
                    let _ = child.kill().await;
                    let _ = fs::remove_file(&staged_remux);
                    return Err(EngineError::Cancelled);
                }
                s = child.wait() => s,
            };
            if let Ok(st) = status_res {
                if st.success() && staged_remux.exists() {
                    staged_ready = staged_remux.clone();
                } else {
                    let _ = fs::remove_file(&staged_remux);
                }
            }
        }
    }

    // Verify SHA-256 BEFORE promoting into final_target and BEFORE deleting temp_dir!
    let mut actual_sha256 = None;
    let mut checksum_verified = None;
    if ctx.settings.verify_checksum_on_complete || ctx.expected_sha256.is_some() {
        on_status(DownloadStatus::Verifying);
        let verify_path = staged_ready.clone();
        let cancel_clone = ctx.cancel.clone();
        let hash = tokio::task::spawn_blocking(move || compute_sha256(&verify_path, &cancel_clone))
            .await
            .map_err(|e| EngineError::Internal(e.to_string()))??;

        if let Some(expected) = &ctx.expected_sha256 {
            let exp_clean = expected.trim().to_ascii_lowercase();
            if !exp_clean.is_empty() {
                if hash != exp_clean {
                    return Err(EngineError::ChecksumMismatch {
                        expected: exp_clean,
                        actual: hash,
                    });
                }
                checksum_verified = Some(true);
            }
        }
        actual_sha256 = Some(hash);
    }

    if final_target.exists() {
        let _ = fs::remove_file(&final_target);
    }
    fs::rename(&staged_ready, &final_target)?;
    if staged_ready != Path::new(&ctx.part_path) {
        let _ = fs::remove_file(&ctx.part_path);
    }
    let _ = fs::remove_dir_all(&temp_dir);

    // Stamp Windows Mark-of-the-Web (ZoneId=3) on completed HLS output
    let referer_str = ctx
        .headers
        .get(reqwest::header::REFERER)
        .and_then(|v| v.to_str().ok());
    crate::security::apply_mark_of_the_web(&final_target, &ctx.url, referer_str);

    let final_size = fs::metadata(&final_target)
        .map(|m| m.len())
        .unwrap_or(merged_size);
    ctx.tracker.set_total_size(final_size);
    ctx.tracker.set_downloaded(final_size);

    Ok(DownloadOutcome {
        total_size: final_size,
        actual_sha256,
        checksum_verified,
    })
}

fn copy_into(
    src_path: &Path,
    out: &mut File,
    buf: &mut [u8],
    cancel: &CancellationToken,
) -> EngineResult<u64> {
    let mut src = File::open(src_path)?;
    let mut written = 0u64;
    loop {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let n = src.read(buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        written += n as u64;
    }
    Ok(written)
}

async fn resolve_media_playlist(
    client: &Client,
    playlist_url: &str,
    headers: &HeaderMap,
    cancel: &CancellationToken,
) -> EngineResult<MediaPlaylist> {
    let (master_final_url, text) = fetch_text(client, playlist_url, headers, cancel).await?;
    let (variants, _) = parse_hls_preview(&master_final_url, &text);

    let (media_url, media_text) = if !variants.is_empty() {
        let best = &variants[0].url;
        let var_hdrs = headers_for_target(playlist_url, best, headers);
        fetch_text(client, best, &var_hdrs, cancel).await?
    } else {
        (master_final_url, text)
    };

    let base = Url::parse(&media_url)?;
    let mut init_segment_url = None;
    let mut segment_urls = Vec::new();

    for raw_line in media_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("#EXT-X-KEY:") && !line.contains("METHOD=NONE") {
            return Err(EngineError::InvalidRequest(
                "Encrypted/DRM HLS streams are not supported".to_string(),
            ));
        }
        if line.starts_with("#EXT-X-MAP:") {
            if let Some(uri_idx) = line.find("URI=\"") {
                let rest = &line[uri_idx + 5..];
                if let Some(end) = rest.find('"') {
                    if let Ok(resolved) = base.join(&rest[..end]) {
                        if matches!(resolved.scheme(), "http" | "https") {
                            init_segment_url = Some(resolved.to_string());
                        }
                    }
                }
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Ok(resolved) = base.join(line) {
            if matches!(resolved.scheme(), "http" | "https") {
                segment_urls.push(resolved.to_string());
                if segment_urls.len() > MAX_HLS_SEGMENTS {
                    return Err(EngineError::InvalidRequest(format!(
                        "HLS playlist exceeds maximum supported segments ({})",
                        MAX_HLS_SEGMENTS
                    )));
                }
            }
        }
    }

    Ok(MediaPlaylist {
        init_segment_url,
        segment_urls,
    })
}

async fn fetch_text(
    client: &Client,
    url: &str,
    headers: &HeaderMap,
    cancel: &CancellationToken,
) -> EngineResult<(String, String)> {
    let mut resp = tokio::select! {
        _ = cancel.cancelled() => return Err(EngineError::Cancelled),
        r = client.get(url).headers(headers.clone()).send() => r?,
    };
    let final_url = resp.url().to_string();
    let status = resp.status();
    if !status.is_success() {
        return Err(EngineError::HttpStatus {
            status: status.as_u16(),
            message: status.canonical_reason().unwrap_or("HTTP error").to_string(),
        });
    }
    if let Some(cl) = resp.content_length() {
        if cl as usize > MAX_PLAYLIST_BYTES {
            return Err(EngineError::InvalidRequest(
                "HLS playlist exceeds 8 MiB safety limit".to_string(),
            ));
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = tokio::select! {
        _ = cancel.cancelled() => return Err(EngineError::Cancelled),
        c = resp.chunk() => c?,
    } {
        if buf.len().saturating_add(chunk.len()) > MAX_PLAYLIST_BYTES {
            return Err(EngineError::InvalidRequest(
                "HLS playlist exceeds 8 MiB safety limit".to_string(),
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((final_url, String::from_utf8_lossy(&buf).to_string()))
}

#[allow(clippy::too_many_arguments)]
async fn download_one_hls_segment(
    client: &Client,
    url: &str,
    headers: &HeaderMap,
    dest_path: &Path,
    tracker: &Arc<LiveProgressTracker>,
    global_limiter: &BandwidthLimiter,
    task_limiter: &BandwidthLimiter,
    cancel: &CancellationToken,
    max_retries: u32,
    backoff_ms: u64,
) -> EngineResult<()> {
    let tmp_path = dest_path.with_extension("tmp");
    let mut attempt = 0u32;

    loop {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }

        let resp_res = tokio::select! {
            _ = cancel.cancelled() => return Err(EngineError::Cancelled),
            r = client.get(url).headers(headers.clone()).send() => r,
        };

        let mut resp = match resp_res {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                attempt += 1;
                if attempt > max_retries {
                    return Err(EngineError::HttpStatus {
                        status: r.status().as_u16(),
                        message: r.status().canonical_reason().unwrap_or("HTTP error").to_string(),
                    });
                }
                let delay = Duration::from_millis(backoff_ms * (1u64 << (attempt - 1).min(4)));
                tokio::select! {
                    _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                    _ = tokio::time::sleep(delay) => continue,
                }
            }
            Err(e) => {
                attempt += 1;
                if attempt > max_retries {
                    return Err(e.into());
                }
                let delay = Duration::from_millis(backoff_ms * (1u64 << (attempt - 1).min(4)));
                tokio::select! {
                    _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                    _ = tokio::time::sleep(delay) => continue,
                }
            }
        };

        let mut data = Vec::new();
        let mut failed = None;
        loop {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                c = resp.chunk() => c,
            };
            match chunk {
                Ok(Some(b)) => {
                    if !global_limiter.acquire(b.len(), cancel).await
                        || !task_limiter.acquire(b.len(), cancel).await
                    {
                        return Err(EngineError::Cancelled);
                    }
                    data.extend_from_slice(&b);
                }
                Ok(None) => break,
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }

        if let Some(e) = failed {
            attempt += 1;
            if attempt > max_retries {
                return Err(e.into());
            }
            let delay = Duration::from_millis(backoff_ms * (1u64 << (attempt - 1).min(4)));
            tokio::select! {
                _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                _ = tokio::time::sleep(delay) => continue,
            }
        }

        let seg_bytes = data.len() as u64;
        let tp = tmp_path.clone();
        let dp = dest_path.to_path_buf();
        tokio::task::spawn_blocking(move || -> EngineResult<()> {
            fs::write(&tp, &data)?;
            if dp.exists() {
                let _ = fs::remove_file(&dp);
            }
            fs::rename(&tp, &dp)?;
            Ok(())
        })
        .await
        .map_err(|e| EngineError::Internal(e.to_string()))??;
        tracker.add_downloaded(seg_bytes);

        return Ok(());
    }
}
