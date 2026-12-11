use crate::config::AppSettings;
use crate::error::{EngineError, EngineResult};
use crate::models::{DownloadStatus, SegmentState, SegmentStatus};
use crate::throttle::BandwidthLimiter;
use reqwest::header::{HeaderMap, HeaderValue, ETAG, LAST_MODIFIED, RANGE};
use reqwest::Client;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const FLUSH_BUFFER_SIZE: usize = 256 * 1024; // 256 KiB per-worker write buffer

#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let written = file.seek_write(buf, offset)?;
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "failed to write whole buffer to disk",
            ));
        }
        buf = &buf[written..];
        offset += written as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        let written = file.write_at(buf, offset)?;
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "failed to write whole buffer to disk",
            ));
        }
        buf = &buf[written..];
        offset += written as u64;
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct InternalSegment {
    id: u32,
    start: u64,
    claimed: u64,
    flushed: u64,
    end: u64,
    status: SegmentStatus,
    worker_id: Option<u32>,
    retries: u32,
    speed_bps: u64,
}

impl InternalSegment {
    fn to_public(&self) -> SegmentState {
        SegmentState {
            id: self.id,
            start: self.start,
            current: self.flushed.max(self.claimed),
            end: self.end,
            status: self.status,
            speed_bps: self.speed_bps,
            worker_id: self.worker_id,
            retries: self.retries,
        }
    }

    fn to_persisted(&self) -> SegmentState {
        SegmentState {
            id: self.id,
            start: self.start,
            current: self.flushed,
            end: self.end,
            status: match self.status {
                SegmentStatus::Active | SegmentStatus::Failed if self.flushed < self.end => {
                    SegmentStatus::Pending
                }
                SegmentStatus::Active | SegmentStatus::Failed => SegmentStatus::Completed,
                other => other,
            },
            speed_bps: 0,
            worker_id: None,
            retries: self.retries,
        }
    }
}

pub struct LiveProgressTracker {
    segments: Mutex<Vec<InternalSegment>>,
    next_seg_id: Mutex<u32>,
    downloaded_bytes: AtomicU64,
    total_size: AtomicU64,
    hls_completed: AtomicU64,
    hls_total: AtomicU64,
    min_split_size: u64,
}

impl LiveProgressTracker {
    pub fn new(initial_segments: Vec<SegmentState>, total_size: Option<u64>, min_split_size: u64) -> Self {
        let mut max_id = 0u32;
        let mut downloaded = 0u64;
        let internal: Vec<InternalSegment> = initial_segments
            .into_iter()
            .map(|s| {
                max_id = max_id.max(s.id + 1);
                downloaded += s.current.saturating_sub(s.start);
                InternalSegment {
                    id: s.id,
                    start: s.start,
                    claimed: s.current,
                    flushed: s.current,
                    end: s.end,
                    status: match s.status {
                        SegmentStatus::Active | SegmentStatus::Failed if s.current < s.end => {
                            SegmentStatus::Pending
                        }
                        SegmentStatus::Active | SegmentStatus::Failed => SegmentStatus::Completed,
                        other => other,
                    },
                    worker_id: None,
                    retries: 0,
                    speed_bps: 0,
                }
            })
            .collect();

        Self {
            segments: Mutex::new(internal),
            next_seg_id: Mutex::new(max_id),
            downloaded_bytes: AtomicU64::new(downloaded),
            total_size: AtomicU64::new(total_size.unwrap_or(0)),
            hls_completed: AtomicU64::new(0),
            hls_total: AtomicU64::new(0),
            min_split_size: min_split_size.max(64 * 1024),
        }
    }

    pub fn set_total_size(&self, total: u64) {
        self.total_size.store(total, Ordering::Relaxed);
    }

    pub fn get_total_size(&self) -> Option<u64> {
        let v = self.total_size.load(Ordering::Relaxed);
        if v == 0 {
            None
        } else {
            Some(v)
        }
    }

    pub fn set_hls_progress(&self, completed: u32, total: u32) {
        self.hls_completed.store(completed as u64, Ordering::Relaxed);
        self.hls_total.store(total as u64, Ordering::Relaxed);
    }

    pub fn get_hls_progress(&self) -> (Option<u32>, Option<u32>) {
        let total = self.hls_total.load(Ordering::Relaxed);
        if total == 0 {
            (None, None)
        } else {
            (
                Some(self.hls_completed.load(Ordering::Relaxed) as u32),
                Some(total as u32),
            )
        }
    }

    pub fn downloaded_bytes(&self) -> u64 {
        self.downloaded_bytes.load(Ordering::Relaxed)
    }

    pub fn add_downloaded(&self, delta: u64) {
        self.downloaded_bytes.fetch_add(delta, Ordering::Relaxed);
    }

    pub fn set_downloaded(&self, total: u64) {
        self.downloaded_bytes.store(total, Ordering::Relaxed);
    }

    pub fn active_workers(&self) -> u32 {
        let segs = self.segments.lock().unwrap();
        segs.iter()
            .filter(|s| s.status == SegmentStatus::Active)
            .count() as u32
    }

    pub fn snapshot_public(&self) -> Vec<SegmentState> {
        let segs = self.segments.lock().unwrap();
        let mut out: Vec<SegmentState> = segs.iter().map(|s| s.to_public()).collect();
        out.sort_by_key(|s| s.start);
        out
    }

    pub fn snapshot_persisted(&self) -> (u64, Vec<SegmentState>) {
        let segs = self.segments.lock().unwrap();
        let flushed_total: u64 = segs
            .iter()
            .map(|s| s.flushed.saturating_sub(s.start))
            .sum();
        let mut out: Vec<SegmentState> = segs.iter().map(|s| s.to_persisted()).collect();
        out.sort_by_key(|s| s.start);
        (flushed_total, out)
    }

    pub fn reset_segments(&self, new_segments: Vec<SegmentState>) {
        let mut segs = self.segments.lock().unwrap();
        let mut next_id = self.next_seg_id.lock().unwrap();
        let mut max_id = 0u32;
        let mut dl = 0u64;
        *segs = new_segments
            .into_iter()
            .map(|s| {
                max_id = max_id.max(s.id + 1);
                dl += s.current.saturating_sub(s.start);
                InternalSegment {
                    id: s.id,
                    start: s.start,
                    claimed: s.current,
                    flushed: s.current,
                    end: s.end,
                    status: match s.status {
                        SegmentStatus::Active | SegmentStatus::Failed if s.current < s.end => {
                            SegmentStatus::Pending
                        }
                        SegmentStatus::Active | SegmentStatus::Failed => SegmentStatus::Completed,
                        other => other,
                    },
                    worker_id: s.worker_id,
                    retries: s.retries,
                    speed_bps: 0,
                }
            })
            .collect();
        *next_id = max_id;
        self.downloaded_bytes.store(dl, Ordering::Relaxed);
    }

    /// Claims a Pending segment or dynamically steals the tail half of the largest Active segment.
    fn claim_or_steal(&self, worker_id: u32) -> Option<u32> {
        let mut segs = self.segments.lock().unwrap();

        // 1. Prefer any pending (unstarted or previously paused) segment
        for seg in segs.iter_mut() {
            if seg.status == SegmentStatus::Pending && seg.flushed < seg.end {
                seg.claimed = seg.flushed;
                seg.status = SegmentStatus::Active;
                seg.worker_id = Some(worker_id);
                seg.speed_bps = 0;
                return Some(seg.id);
            }
        }

        // 2. Dynamic Work-Stealing: find active segment with largest remaining tail
        let mut best_idx: Option<usize> = None;
        let mut best_remaining: u64 = 0;
        for (idx, seg) in segs.iter().enumerate() {
            if seg.status == SegmentStatus::Active && seg.end > seg.claimed {
                let rem = seg.end - seg.claimed;
                if rem > best_remaining {
                    best_remaining = rem;
                    best_idx = Some(idx);
                }
            }
        }

        let min_steal = self.min_split_size;
        if let Some(idx) = best_idx {
            if best_remaining >= min_steal * 2 {
                let donor = &mut segs[idx];
                let raw_mid = donor.claimed + (best_remaining / 2);
                // Align to 4 KiB page boundary for optimal disk I/O
                let aligned_mid = (raw_mid / 4096) * 4096;
                if aligned_mid > donor.claimed + 4096 && aligned_mid + 4096 < donor.end {
                    let old_end = donor.end;
                    donor.end = aligned_mid;

                    let mut next_id = self.next_seg_id.lock().unwrap();
                    let stolen_id = *next_id;
                    *next_id += 1;

                    segs.push(InternalSegment {
                        id: stolen_id,
                        start: aligned_mid,
                        claimed: aligned_mid,
                        flushed: aligned_mid,
                        end: old_end,
                        status: SegmentStatus::Active,
                        worker_id: Some(worker_id),
                        retries: 0,
                        speed_bps: 0,
                    });
                    return Some(stolen_id);
                }
            }
        }

        None
    }

    fn get_segment_bounds(&self, seg_id: u32) -> Option<(u64, u64)> {
        let segs = self.segments.lock().unwrap();
        segs.iter()
            .find(|s| s.id == seg_id)
            .map(|s| (s.flushed, s.end))
    }

    /// Atomically clamps incoming bytes to the live (possibly stolen) segment end.
    /// Returns `(take_len, reached_end)`.
    fn claim_bytes(&self, seg_id: u32, incoming_len: usize, speed_bps: u64) -> (usize, bool) {
        let mut segs = self.segments.lock().unwrap();
        if let Some(seg) = segs.iter_mut().find(|s| s.id == seg_id) {
            let remaining = seg.end.saturating_sub(seg.claimed);
            let take = (incoming_len as u64).min(remaining) as usize;
            seg.claimed += take as u64;
            seg.speed_bps = speed_bps;
            let reached = seg.claimed >= seg.end;
            (take, reached)
        } else {
            (0, true)
        }
    }

    fn mark_flushed(&self, seg_id: u32, new_flushed: u64) {
        let mut segs = self.segments.lock().unwrap();
        if let Some(seg) = segs.iter_mut().find(|s| s.id == seg_id) {
            if new_flushed > seg.flushed {
                seg.flushed = new_flushed.min(seg.end);
            }
        }
    }

    fn finish_segment(&self, seg_id: u32, status: SegmentStatus) {
        let mut segs = self.segments.lock().unwrap();
        if let Some(seg) = segs.iter_mut().find(|s| s.id == seg_id) {
            seg.status = status;
            seg.worker_id = None;
            seg.speed_bps = 0;
            if status == SegmentStatus::Pending {
                // Rewind claimed to flushed on pause/retry so no byte is ever skipped
                seg.claimed = seg.flushed;
            }
        }
    }

    fn increment_retry(&self, seg_id: u32) -> u32 {
        let mut segs = self.segments.lock().unwrap();
        if let Some(seg) = segs.iter_mut().find(|s| s.id == seg_id) {
            seg.retries += 1;
            seg.claimed = seg.flushed;
            seg.speed_bps = 0;
            seg.retries
        } else {
            u32::MAX
        }
    }

    fn all_completed(&self) -> bool {
        let segs = self.segments.lock().unwrap();
        !segs.is_empty()
            && segs
                .iter()
                .all(|s| s.status == SegmentStatus::Completed && s.flushed >= s.end)
    }

    fn update_single_stream(&self, downloaded: u64, total: u64, speed_bps: u64, active: bool) {
        let mut segs = self.segments.lock().unwrap();
        if segs.is_empty() {
            segs.push(InternalSegment {
                id: 0,
                start: 0,
                claimed: downloaded,
                flushed: downloaded,
                end: total,
                status: if active {
                    SegmentStatus::Active
                } else {
                    SegmentStatus::Pending
                },
                worker_id: if active { Some(0) } else { None },
                retries: 0,
                speed_bps,
            });
        } else {
            let s = &mut segs[0];
            s.claimed = downloaded;
            s.flushed = downloaded;
            s.end = total;
            s.speed_bps = speed_bps;
            s.status = if active {
                SegmentStatus::Active
            } else {
                SegmentStatus::Completed
            };
            s.worker_id = if active { Some(0) } else { None };
        }
        self.downloaded_bytes.store(downloaded, Ordering::Relaxed);
    }
}

pub fn create_initial_segments(total_size: u64, max_connections: u32, min_split: u64) -> Vec<SegmentState> {
    let min_chunk = min_split.max(64 * 1024);
    let max_conns = max_connections.clamp(1, 32) as u64;
    let count = (total_size / min_chunk).clamp(1, max_conns) as u32;
    let chunk_size = total_size / count as u64;
    let mut segments = Vec::with_capacity(count as usize);

    let mut offset = 0u64;
    for i in 0..count {
        let end = if i == count - 1 {
            total_size
        } else {
            let raw_end = offset + chunk_size;
            let aligned = ((raw_end + 4095) / 4096) * 4096;
            aligned.min(total_size)
        };
        if offset >= total_size {
            break;
        }
        segments.push(SegmentState {
            id: i,
            start: offset,
            current: offset,
            end,
            status: SegmentStatus::Pending,
            speed_bps: 0,
            worker_id: None,
            retries: 0,
        });
        offset = end;
    }
    segments
}

pub struct HttpDownloadContext {
    pub url: String,
    pub part_path: String,
    pub file_path: String,
    pub total_size: Option<u64>,
    pub accept_ranges: bool,
    pub max_connections: u32,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub expected_sha256: Option<String>,
    pub headers: HeaderMap,
    pub settings: AppSettings,
    pub client: Client,
    pub tracker: Arc<LiveProgressTracker>,
    pub global_limiter: BandwidthLimiter,
    pub task_limiter: BandwidthLimiter,
    pub cancel: CancellationToken,
}

pub struct DownloadOutcome {
    pub total_size: u64,
    pub actual_sha256: Option<String>,
    pub checksum_verified: Option<bool>,
}

pub async fn run_http_download<FStatus>(
    ctx: HttpDownloadContext,
    on_status: FStatus,
) -> EngineResult<DownloadOutcome>
where
    FStatus: Fn(DownloadStatus) + Send + Sync,
{
    let part_path = Path::new(&ctx.part_path);
    if let Some(parent) = part_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let use_multi_segment = ctx.accept_ranges
        && ctx.total_size.map(|s| s > 0).unwrap_or(false)
        && ctx.max_connections > 1
        && ctx.total_size.unwrap_or(0) >= ctx.settings.min_split_size_bytes.max(64 * 1024);

    if use_multi_segment {
        let total_size = ctx.total_size.unwrap();
        run_multi_segment(&ctx, total_size).await?;
    } else {
        run_single_stream(&ctx).await?;
    }

    let final_size = std::fs::metadata(part_path)?.len();
    ctx.tracker.set_total_size(final_size);
    ctx.tracker.set_downloaded(final_size);

    // Integrity verification & SHA-256 calculation
    let mut actual_sha256 = None;
    let mut checksum_verified = None;

    if ctx.settings.verify_checksum_on_complete || ctx.expected_sha256.is_some() {
        on_status(DownloadStatus::Verifying);
        let p = part_path.to_path_buf();
        let cancel_clone = ctx.cancel.clone();
        let hash = tokio::task::spawn_blocking(move || compute_sha256(&p, &cancel_clone))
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

    // Atomic finalize: move .dm.part -> target file & stamp Mark-of-the-Web (ZoneId=3)
    let target_path = Path::new(&ctx.file_path);
    if target_path.exists() {
        let _ = std::fs::remove_file(target_path);
    }
    std::fs::rename(part_path, target_path)?;
    let referer_str = ctx
        .headers
        .get(reqwest::header::REFERER)
        .and_then(|v| v.to_str().ok());
    crate::security::apply_mark_of_the_web(target_path, &ctx.url, referer_str);

    Ok(DownloadOutcome {
        total_size: final_size,
        actual_sha256,
        checksum_verified,
    })
}

async fn run_multi_segment(ctx: &HttpDownloadContext, total_size: u64) -> EngineResult<()> {
    let part_path = Path::new(&ctx.part_path);

    // Ensure segment table matches file state
    let need_init = {
        let segs = ctx.tracker.snapshot_public();
        segs.is_empty()
            || !part_path.exists()
            || segs.iter().any(|s| s.end > total_size || s.end == 0)
    };
    if need_init {
        let initial = create_initial_segments(
            total_size,
            ctx.max_connections,
            ctx.settings.min_split_size_bytes,
        );
        ctx.tracker.reset_segments(initial);
    }

    // Open & pre-allocate sparse/target size on disk once
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(part_path)?;
    if file.metadata()?.len() != total_size {
        file.set_len(total_size)?;
    }
    let shared_file = Arc::new(file);

    let worker_count = ctx.max_connections.clamp(1, 32);
    let fatal_error: Arc<Mutex<Option<EngineError>>> = Arc::new(Mutex::new(None));
    let worker_cancel = ctx.cancel.child_token();

    let mut handles = Vec::with_capacity(worker_count as usize);
    for worker_id in 0..worker_count {
        let client = ctx.client.clone();
        let url = ctx.url.clone();
        let headers = ctx.headers.clone();
        let etag = ctx.etag.clone();
        let last_modified = ctx.last_modified.clone();
        let file_ref = shared_file.clone();
        let tracker = ctx.tracker.clone();
        let global_limiter = ctx.global_limiter.clone();
        let task_limiter = ctx.task_limiter.clone();
        let cancel = worker_cancel.clone();
        let fatal = fatal_error.clone();
        let max_retries = ctx.settings.max_retries;
        let retry_backoff_ms = ctx.settings.retry_backoff_ms;

        let handle = tokio::spawn(async move {
            loop {
                if cancel.is_cancelled() {
                    break;
                }
                let Some(seg_id) = tracker.claim_or_steal(worker_id) else {
                    break;
                };

                let res = download_segment_loop(
                    &client,
                    &url,
                    &headers,
                    etag.as_deref(),
                    last_modified.as_deref(),
                    seg_id,
                    &file_ref,
                    &tracker,
                    &global_limiter,
                    &task_limiter,
                    &cancel,
                    max_retries,
                    retry_backoff_ms,
                )
                .await;

                match res {
                    Ok(()) => {}
                    Err(EngineError::Cancelled) => {
                        tracker.finish_segment(seg_id, SegmentStatus::Pending);
                        break;
                    }
                    Err(err) => {
                        tracker.finish_segment(seg_id, SegmentStatus::Failed);
                        let mut guard = fatal.lock().unwrap();
                        if guard.is_none() {
                            *guard = Some(err);
                        }
                        cancel.cancel();
                        break;
                    }
                }
            }
        });
        handles.push(handle);
    }

    for h in handles {
        let _ = h.await;
    }

    // Ensure file data is flushed and handle is dropped before potential rename
    let sync_file = shared_file.clone();
    let _ = tokio::task::spawn_blocking(move || sync_file.sync_data()).await;
    drop(shared_file);

    if let Some(err) = fatal_error.lock().unwrap().take() {
        return Err(err);
    }
    if ctx.cancel.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    if !ctx.tracker.all_completed() {
        return Err(EngineError::Internal(
            "Download ended with incomplete segments".to_string(),
        ));
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn download_segment_loop(
    client: &Client,
    url: &str,
    base_headers: &HeaderMap,
    expected_etag: Option<&str>,
    expected_last_modified: Option<&str>,
    seg_id: u32,
    file: &Arc<File>,
    tracker: &Arc<LiveProgressTracker>,
    global_limiter: &BandwidthLimiter,
    task_limiter: &BandwidthLimiter,
    cancel: &CancellationToken,
    max_retries: u32,
    retry_backoff_ms: u64,
) -> EngineResult<()> {
    loop {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }

        let Some((req_start, req_end)) = tracker.get_segment_bounds(seg_id) else {
            return Ok(());
        };
        if req_start >= req_end {
            tracker.finish_segment(seg_id, SegmentStatus::Completed);
            return Ok(());
        }

        let mut req_headers = base_headers.clone();
        let range_val = format!("bytes={}-{}", req_start, req_end - 1);
        req_headers.insert(
            RANGE,
            HeaderValue::from_str(&range_val)
                .map_err(|e| EngineError::Internal(e.to_string()))?,
        );

        let send_res = tokio::select! {
            _ = cancel.cancelled() => return Err(EngineError::Cancelled),
            r = client.get(url).headers(req_headers).send() => r,
        };

        let mut resp = match send_res {
            Ok(r) => r,
            Err(e) => {
                handle_retry(tracker, seg_id, max_retries, retry_backoff_ms, cancel, e.into())
                    .await?;
                continue;
            }
        };

        let status = resp.status();
        if status.as_u16() == 416 {
            // Range not satisfiable -> check if already done
            if let Some((cur, end)) = tracker.get_segment_bounds(seg_id) {
                if cur >= end {
                    tracker.finish_segment(seg_id, SegmentStatus::Completed);
                    return Ok(());
                }
            }
            return Err(EngineError::HttpStatus {
                status: 416,
                message: "Requested range not satisfiable".to_string(),
            });
        }

        if status.as_u16() != 206 && !(req_start == 0 && status.is_success()) {
            let err = EngineError::HttpStatus {
                status: status.as_u16(),
                message: status.canonical_reason().unwrap_or("HTTP error").to_string(),
            };
            if status.is_server_error() || status.as_u16() == 429 || status.as_u16() == 408 {
                handle_retry(tracker, seg_id, max_retries, retry_backoff_ms, cancel, err).await?;
                continue;
            }
            return Err(err);
        }

        if status.as_u16() == 206 {
            if let Some(cr) = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
            {
                if let Some((got_start, _)) = crate::probe::parse_content_range_start_total(cr) {
                    if got_start != req_start {
                        return Err(EngineError::RemoteFileChanged);
                    }
                }
            }
        }

        // Validate server ETag / Last-Modified consistency to prevent corrupt resumes
        if let Some(exp_etag) = expected_etag {
            if let Some(got_etag) = resp.headers().get(ETAG).and_then(|v| v.to_str().ok()) {
                if got_etag.trim() != exp_etag.trim() {
                    return Err(EngineError::RemoteFileChanged);
                }
            }
        }
        if let Some(exp_lm) = expected_last_modified {
            if let Some(got_lm) = resp
                .headers()
                .get(LAST_MODIFIED)
                .and_then(|v| v.to_str().ok())
            {
                if got_lm.trim() != exp_lm.trim() {
                    return Err(EngineError::RemoteFileChanged);
                }
            }
        }

        let mut buf = Vec::with_capacity(FLUSH_BUFFER_SIZE);
        let mut buf_offset = req_start;
        let mut speed_window_bytes: u64 = 0;
        let mut speed_window_start = Instant::now();
        let mut current_speed: u64 = 0;
        let mut stream_err: Option<EngineError> = None;

        loop {
            let next_chunk = tokio::select! {
                _ = cancel.cancelled() => {
                    // Flush buffered bytes before pausing
                    if !buf.is_empty() {
                        flush_buffer(file, std::mem::take(&mut buf), buf_offset, tracker, seg_id).await?;
                    }
                    return Err(EngineError::Cancelled);
                }
                c = resp.chunk() => c,
            };

            match next_chunk {
                Ok(Some(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    if !global_limiter.acquire(chunk.len(), cancel).await
                        || !task_limiter.acquire(chunk.len(), cancel).await
                    {
                        if !buf.is_empty() {
                            flush_buffer(file, std::mem::take(&mut buf), buf_offset, tracker, seg_id)
                                .await?;
                        }
                        return Err(EngineError::Cancelled);
                    }

                    speed_window_bytes += chunk.len() as u64;
                    let elapsed = speed_window_start.elapsed();
                    if elapsed >= Duration::from_millis(350) {
                        current_speed =
                            ((speed_window_bytes as f64) / elapsed.as_secs_f64()) as u64;
                        speed_window_bytes = 0;
                        speed_window_start = Instant::now();
                    }

                    let (take, reached_end) =
                        tracker.claim_bytes(seg_id, chunk.len(), current_speed);

                    if take > 0 {
                        buf.extend_from_slice(&chunk[..take]);
                    }

                    if buf.len() >= FLUSH_BUFFER_SIZE || reached_end {
                        let data = std::mem::take(&mut buf);
                        let written_len = data.len() as u64;
                        flush_buffer(file, data, buf_offset, tracker, seg_id).await?;
                        buf_offset += written_len;
                    }

                    if reached_end {
                        tracker.finish_segment(seg_id, SegmentStatus::Completed);
                        return Ok(());
                    }
                }
                Ok(None) => {
                    // Stream EOF
                    if !buf.is_empty() {
                        let data = std::mem::take(&mut buf);
                        flush_buffer(file, data, buf_offset, tracker, seg_id).await?;
                    }
                    break;
                }
                Err(e) => {
                    if !buf.is_empty() {
                        let data = std::mem::take(&mut buf);
                        let _ = flush_buffer(file, data, buf_offset, tracker, seg_id).await;
                    }
                    stream_err = Some(e.into());
                    break;
                }
            }
        }

        // Check if segment reached its exact end
        if let Some((flushed, end)) = tracker.get_segment_bounds(seg_id) {
            if flushed >= end {
                tracker.finish_segment(seg_id, SegmentStatus::Completed);
                return Ok(());
            }
        }

        let err = stream_err.unwrap_or_else(|| {
            EngineError::Network("Connection closed prematurely before segment completed".into())
        });
        handle_retry(tracker, seg_id, max_retries, retry_backoff_ms, cancel, err).await?;
    }
}

async fn flush_buffer(
    file: &Arc<File>,
    data: Vec<u8>,
    offset: u64,
    tracker: &Arc<LiveProgressTracker>,
    seg_id: u32,
) -> EngineResult<()> {
    let len = data.len() as u64;
    if len == 0 {
        return Ok(());
    }
    let f = file.clone();
    tokio::task::spawn_blocking(move || write_all_at(&f, &data, offset))
        .await
        .map_err(|e| EngineError::Internal(e.to_string()))??;
    tracker.mark_flushed(seg_id, offset + len);
    tracker.add_downloaded(len);
    Ok(())
}

async fn handle_retry(
    tracker: &Arc<LiveProgressTracker>,
    seg_id: u32,
    max_retries: u32,
    base_backoff_ms: u64,
    cancel: &CancellationToken,
    err: EngineError,
) -> EngineResult<()> {
    let retries = tracker.increment_retry(seg_id);
    if retries > max_retries {
        return Err(err);
    }
    let exp = 1u64.checked_shl((retries - 1).min(5)).unwrap_or(32);
    let jitter = (rand::random::<u64>() % 350) + 50;
    let delay = Duration::from_millis(base_backoff_ms.saturating_mul(exp).min(30_000) + jitter);
    tokio::select! {
        _ = cancel.cancelled() => Err(EngineError::Cancelled),
        _ = tokio::time::sleep(delay) => Ok(()),
    }
}

async fn run_single_stream(ctx: &HttpDownloadContext) -> EngineResult<()> {
    let part_path = Path::new(&ctx.part_path);
    let mut attempt = 0u32;

    loop {
        if ctx.cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }

        let existing_len = if ctx.accept_ranges && part_path.exists() {
            std::fs::metadata(part_path).map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };

        let mut req_headers = ctx.headers.clone();
        if existing_len > 0 && ctx.accept_ranges {
            req_headers.insert(
                RANGE,
                HeaderValue::from_str(&format!("bytes={}-", existing_len))
                    .map_err(|e| EngineError::Internal(e.to_string()))?,
            );
        }

        let send_res = tokio::select! {
            _ = ctx.cancel.cancelled() => return Err(EngineError::Cancelled),
            r = ctx.client.get(&ctx.url).headers(req_headers).send() => r,
        };

        let mut resp = match send_res {
            Ok(r) => r,
            Err(e) => {
                attempt += 1;
                if attempt > ctx.settings.max_retries {
                    return Err(e.into());
                }
                sleep_retry(attempt, ctx.settings.retry_backoff_ms, &ctx.cancel).await?;
                continue;
            }
        };

        let status = resp.status();
        if status.as_u16() == 416 && existing_len > 0 && ctx.total_size == Some(existing_len) {
            ctx.tracker
                .update_single_stream(existing_len, existing_len, 0, false);
            return Ok(());
        }
        if !status.is_success() && status.as_u16() != 206 {
            let err = EngineError::HttpStatus {
                status: status.as_u16(),
                message: status.canonical_reason().unwrap_or("HTTP error").to_string(),
            };
            if (status.is_server_error() || status.as_u16() == 429) && attempt < ctx.settings.max_retries {
                attempt += 1;
                sleep_retry(attempt, ctx.settings.retry_backoff_ms, &ctx.cancel).await?;
                continue;
            }
            return Err(err);
        }

        let resuming = status.as_u16() == 206 && existing_len > 0;
        if resuming {
            if let Some(exp_etag) = &ctx.etag {
                if let Some(got_etag) = resp.headers().get(ETAG).and_then(|v| v.to_str().ok()) {
                    if got_etag.trim() != exp_etag.trim() {
                        return Err(EngineError::RemoteFileChanged);
                    }
                }
            }
            if let Some(exp_lm) = &ctx.last_modified {
                if let Some(got_lm) = resp.headers().get(LAST_MODIFIED).and_then(|v| v.to_str().ok()) {
                    if got_lm.trim() != exp_lm.trim() {
                        return Err(EngineError::RemoteFileChanged);
                    }
                }
            }
            if let Some(cr) = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
            {
                if let Some((got_start, _)) = crate::probe::parse_content_range_start_total(cr) {
                    if got_start != existing_len {
                        return Err(EngineError::RemoteFileChanged);
                    }
                }
            }
        }
        let mut offset = if resuming { existing_len } else { 0 };
        let total = ctx.total_size.or_else(|| {
            resp.content_length()
                .map(|cl| if resuming { existing_len + cl } else { cl })
        });
        if let Some(t) = total {
            ctx.tracker.set_total_size(t);
        }

        let file = if resuming {
            OpenOptions::new().create(true).write(true).open(part_path)?
        } else {
            OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(part_path)?
        };
        let shared_file = Arc::new(file);

        let mut buf = Vec::with_capacity(FLUSH_BUFFER_SIZE);
        let mut buf_offset = offset;
        let mut speed_window_bytes = 0u64;
        let mut speed_window_start = Instant::now();
        let mut current_speed = 0u64;
        let mut stream_err: Option<EngineError> = None;

        ctx.tracker
            .update_single_stream(offset, total.unwrap_or(0), 0, true);

        loop {
            let next_chunk = tokio::select! {
                _ = ctx.cancel.cancelled() => {
                    if !buf.is_empty() {
                        let f = shared_file.clone();
                        let data = std::mem::take(&mut buf);
                        let dlen = data.len() as u64;
                        if tokio::task::spawn_blocking(move || write_all_at(&f, &data, buf_offset))
                            .await
                            .ok()
                            .and_then(|r| r.ok())
                            .is_some()
                        {
                            buf_offset += dlen;
                        }
                    }
                    ctx.tracker.update_single_stream(buf_offset, total.unwrap_or(0), 0, false);
                    return Err(EngineError::Cancelled);
                }
                c = resp.chunk() => c,
            };

            match next_chunk {
                Ok(Some(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    if !ctx.global_limiter.acquire(chunk.len(), &ctx.cancel).await
                        || !ctx.task_limiter.acquire(chunk.len(), &ctx.cancel).await
                    {
                        if !buf.is_empty() {
                            let f = shared_file.clone();
                            let data = std::mem::take(&mut buf);
                            let _ = tokio::task::spawn_blocking(move || {
                                write_all_at(&f, &data, buf_offset)
                            })
                            .await;
                        }
                        return Err(EngineError::Cancelled);
                    }

                    buf.extend_from_slice(&chunk);
                    offset += chunk.len() as u64;
                    speed_window_bytes += chunk.len() as u64;
                    let elapsed = speed_window_start.elapsed();
                    if elapsed >= Duration::from_millis(350) {
                        current_speed =
                            ((speed_window_bytes as f64) / elapsed.as_secs_f64()) as u64;
                        speed_window_bytes = 0;
                        speed_window_start = Instant::now();
                    }

                    if buf.len() >= FLUSH_BUFFER_SIZE {
                        let data = std::mem::take(&mut buf);
                        let dlen = data.len() as u64;
                        let f = shared_file.clone();
                        tokio::task::spawn_blocking(move || write_all_at(&f, &data, buf_offset))
                            .await
                            .map_err(|e| EngineError::Internal(e.to_string()))??;
                        buf_offset += dlen;
                    }
                    ctx.tracker
                        .update_single_stream(buf_offset, total.unwrap_or(0), current_speed, true);
                }
                Ok(None) => {
                    if !buf.is_empty() {
                        let data = std::mem::take(&mut buf);
                        let f = shared_file.clone();
                        tokio::task::spawn_blocking(move || write_all_at(&f, &data, buf_offset))
                            .await
                            .map_err(|e| EngineError::Internal(e.to_string()))??;
                    }
                    break;
                }
                Err(e) => {
                    if !buf.is_empty() {
                        let data = std::mem::take(&mut buf);
                        let f = shared_file.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            write_all_at(&f, &data, buf_offset)
                        })
                        .await;
                    }
                    stream_err = Some(e.into());
                    break;
                }
            }
        }

        let sync_file = shared_file.clone();
        let _ = tokio::task::spawn_blocking(move || sync_file.sync_data()).await;
        drop(shared_file);

        if let Some(err) = stream_err {
            attempt += 1;
            if attempt > ctx.settings.max_retries {
                return Err(err);
            }
            sleep_retry(attempt, ctx.settings.retry_backoff_ms, &ctx.cancel).await?;
            continue;
        }

        if let Some(expected_total) = total {
            if offset < expected_total {
                attempt += 1;
                if attempt > ctx.settings.max_retries {
                    return Err(EngineError::Network(format!(
                        "Stream ended early ({} / {} bytes)",
                        offset, expected_total
                    )));
                }
                sleep_retry(attempt, ctx.settings.retry_backoff_ms, &ctx.cancel).await?;
                continue;
            }
        }

        ctx.tracker
            .update_single_stream(offset, total.unwrap_or(offset), 0, false);
        return Ok(());
    }
}

async fn sleep_retry(
    attempt: u32,
    base_ms: u64,
    cancel: &CancellationToken,
) -> EngineResult<()> {
    let exp = 1u64.checked_shl((attempt - 1).min(5)).unwrap_or(32);
    let delay = Duration::from_millis(base_ms.saturating_mul(exp).min(30_000));
    tokio::select! {
        _ = cancel.cancelled() => Err(EngineError::Cancelled),
        _ = tokio::time::sleep(delay) => Ok(()),
    }
}

pub fn compute_sha256(path: &Path, cancel: &CancellationToken) -> EngineResult<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}
