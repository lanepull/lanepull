use crate::config::AppSettings;
use crate::db::Database;
use crate::downloader::{run_http_download, HttpDownloadContext, LiveProgressTracker};
use crate::error::{EngineError, EngineResult};
use crate::hls::{run_hls_download, HlsDownloadContext};
use crate::models::{
    BatchCreateRequest, CaptureOutcome, CapturePrompt, CaptureRequest, ConfirmCaptureRequest,
    CreateDownloadRequest, DownloadKind, DownloadStatus, DownloadTask, EngineStats, FileCategory,
    ProbeRequest, ProbeResult, RefreshUrlRequest, TaskProgressUpdate, UpdateDownloadRequest,
    WsEvent,
};
use crate::probe::{
    build_http_client, build_request_headers, headers_for_target, is_hls_resource, probe_url,
    sanitize_filename, unique_file_path, validate_local_dir,
};
use crate::throttle::BandwidthLimiter;
use chrono::Utc;
use reqwest::Client;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch, Mutex as AsyncMutex, Notify, RwLock};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use url::Url;
use uuid::Uuid;

struct ActiveRuntime {
    cancel: CancellationToken,
    done_rx: watch::Receiver<bool>,
    tracker: Arc<LiveProgressTracker>,
    task_limiter: BandwidthLimiter,
    last_bytes: u64,
    last_tick: Instant,
    ema_speed_bps: f64,
}

struct StoredPendingCapture {
    prompt: CapturePrompt,
    headers: HashMap<String, String>,
    user_agent: Option<String>,
    cookies: Option<String>,
    created_at: Instant,
}

pub struct DownloadManager {
    db: Database,
    settings: RwLock<AppSettings>,
    client: RwLock<Client>,
    global_limiter: BandwidthLimiter,
    tasks: RwLock<HashMap<String, DownloadTask>>,
    runtimes: RwLock<HashMap<String, ActiveRuntime>>,
    pending_captures: RwLock<HashMap<String, StoredPendingCapture>>,
    schedule_lock: AsyncMutex<()>,
    telemetry_notify: Notify,
    events_tx: broadcast::Sender<WsEvent>,
    shutdown_token: CancellationToken,
}

impl DownloadManager {
    pub fn new(db: Database) -> EngineResult<Arc<Self>> {
        let settings = db.load_settings()?;
        let client = build_http_client(&settings)?;
        let global_limiter = BandwidthLimiter::new(settings.global_speed_limit_bps);
        let initial_tasks = db.load_all_downloads()?;

        let mut map = HashMap::with_capacity(initial_tasks.len());
        for t in initial_tasks {
            map.insert(t.id.clone(), t);
        }

        let (events_tx, _) = broadcast::channel(512);
        let mgr = Arc::new(Self {
            db,
            settings: RwLock::new(settings),
            client: RwLock::new(client),
            global_limiter,
            tasks: RwLock::new(map),
            runtimes: RwLock::new(HashMap::new()),
            pending_captures: RwLock::new(HashMap::new()),
            schedule_lock: AsyncMutex::new(()),
            telemetry_notify: Notify::new(),
            events_tx,
            shutdown_token: CancellationToken::new(),
        });

        Self::spawn_telemetry_loop(mgr.clone());
        Ok(mgr)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<WsEvent> {
        self.events_tx.subscribe()
    }

    fn emit(&self, event: WsEvent) {
        let _ = self.events_tx.send(event);
    }

    fn spawn_telemetry_loop(mgr: Arc<Self>) {
        tokio::spawn(async move {
            let mut tick_count: u64 = 0;

            loop {
                // Zero-wake idle parking: when no downloads are active, sleep completely on Notify
                // (0 timer ticks/sec = true 0.0% idle CPU!).
                let notified = mgr.telemetry_notify.notified();
                if mgr.runtimes.read().await.is_empty() {
                    tokio::select! {
                        _ = mgr.shutdown_token.cancelled() => return,
                        _ = notified => {}
                    }
                }

                let mut interval = tokio::time::interval(Duration::from_millis(250));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

                loop {
                    tokio::select! {
                        _ = mgr.shutdown_token.cancelled() => return,
                        _ = interval.tick() => {}
                    }
                    tick_count += 1;

                    let mut updates = Vec::new();
                    let mut global_speed: u64 = 0;
                    let mut checkpoints: Vec<(String, u64, Vec<crate::models::SegmentState>, Option<u32>)> =
                        Vec::new();

                    {
                        let mut runtimes = mgr.runtimes.write().await;
                        if runtimes.is_empty() {
                            break;
                        }
                        let mut tasks = mgr.tasks.write().await;

                        for (id, rt) in runtimes.iter_mut() {
                            let now = Instant::now();
                            let dt = now.duration_since(rt.last_tick).as_secs_f64();
                            let cur_bytes = rt.tracker.downloaded_bytes();
                            let delta = cur_bytes.saturating_sub(rt.last_bytes);
                            if dt >= 0.05 {
                                let inst_speed = delta as f64 / dt;
                                if rt.ema_speed_bps <= 0.1 {
                                    rt.ema_speed_bps = inst_speed;
                                } else {
                                    // Smooth exponential moving average (alpha = 0.35)
                                    rt.ema_speed_bps = 0.35 * inst_speed + 0.65 * rt.ema_speed_bps;
                                }
                                rt.last_bytes = cur_bytes;
                                rt.last_tick = now;
                            }

                            let speed_bps = rt.ema_speed_bps.max(0.0) as u64;
                            global_speed = global_speed.saturating_add(speed_bps);

                            let total_size = rt.tracker.get_total_size();
                            let (hls_done, hls_total) = rt.tracker.get_hls_progress();
                            let segs = rt.tracker.snapshot_public();
                            let active_conns = rt.tracker.active_workers();

                            let eta_seconds = match (total_size, speed_bps) {
                                (Some(total), spd) if spd > 0 && total > cur_bytes => {
                                    Some((total - cur_bytes) / spd)
                                }
                                _ => None,
                            };

                            if let Some(task) = tasks.get_mut(id) {
                                task.downloaded_bytes = cur_bytes;
                                if total_size.is_some() {
                                    task.total_size = total_size;
                                }
                                task.speed_bps = speed_bps;
                                task.eta_seconds = eta_seconds;
                                task.active_connections = active_conns;
                                task.segments = segs.clone();
                                if hls_done.is_some() {
                                    task.hls_completed_segments = hls_done;
                                }
                                if hls_total.is_some() {
                                    task.hls_total_segments = hls_total;
                                }

                                updates.push(TaskProgressUpdate {
                                    id: id.clone(),
                                    status: task.status,
                                    downloaded_bytes: cur_bytes,
                                    total_size: task.total_size,
                                    speed_bps,
                                    eta_seconds,
                                    active_connections: active_conns,
                                    segments: segs,
                                    hls_completed_segments: task.hls_completed_segments,
                                    hls_total_segments: task.hls_total_segments,
                                    error_message: task.error_message.clone(),
                                });

                                // Checkpoint flushed offsets to SQLite every ~2 seconds
                                if tick_count % 8 == 0 && task.status == DownloadStatus::Downloading {
                                    let (flushed_total, persisted_segs) = rt.tracker.snapshot_persisted();
                                    checkpoints.push((
                                        id.clone(),
                                        flushed_total.max(cur_bytes),
                                        persisted_segs,
                                        hls_done,
                                    ));
                                }
                            }
                        }
                    }

                    if !checkpoints.is_empty() {
                        let db = mgr.db.clone();
                        tokio::task::spawn_blocking(move || {
                            for (id, dl, segs, hls_done) in checkpoints {
                                let _ = db.save_segments_checkpoint(&id, dl, &segs, hls_done);
                            }
                        });
                    }

                    if !updates.is_empty() {
                        let stats = mgr.compute_stats(global_speed).await;
                        mgr.emit(WsEvent::ProgressBatch { updates, stats });
                    }
                }
            }
        });
    }

    pub async fn compute_stats(&self, override_speed: u64) -> EngineStats {
        let tasks = self.tasks.read().await;
        let mut active = 0usize;
        let mut queued = 0usize;
        let mut completed = 0usize;
        let mut calc_speed = 0u64;

        for t in tasks.values() {
            match t.status {
                DownloadStatus::Probing
                | DownloadStatus::Downloading
                | DownloadStatus::Merging
                | DownloadStatus::Verifying => {
                    active += 1;
                    calc_speed = calc_speed.saturating_add(t.speed_bps);
                }
                DownloadStatus::Queued => queued += 1,
                DownloadStatus::Completed => completed += 1,
                _ => {}
            }
        }

        EngineStats {
            global_speed_bps: if override_speed > 0 {
                override_speed
            } else {
                calc_speed
            },
            active_downloads: active,
            queued_downloads: queued,
            completed_downloads: completed,
            total_downloads: tasks.len(),
            global_speed_limit_bps: self.global_limiter.limit(),
        }
    }

    pub async fn list_downloads(&self) -> Vec<DownloadTask> {
        let tasks = self.tasks.read().await;
        let mut list: Vec<DownloadTask> = tasks.values().cloned().collect();
        list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        list
    }

    pub async fn get_download(&self, id: &str) -> EngineResult<DownloadTask> {
        let tasks = self.tasks.read().await;
        tasks
            .get(id)
            .cloned()
            .ok_or_else(|| EngineError::NotFound(id.to_string()))
    }

    pub async fn get_settings(&self) -> AppSettings {
        self.settings.read().await.clone()
    }

    pub async fn update_settings(self: &Arc<Self>, new_settings: AppSettings) -> EngineResult<AppSettings> {
        let mut validated = new_settings;
        validated.max_concurrent_downloads = validated.max_concurrent_downloads.clamp(1, 16);
        validated.default_connections_per_download =
            validated.default_connections_per_download.clamp(1, 32);
        validated.min_split_size_bytes = validated.min_split_size_bytes.max(64 * 1024);

        validate_local_dir(Path::new(&validated.default_download_dir))?;
        for dir in validated.category_dirs.values() {
            if !dir.trim().is_empty() {
                validate_local_dir(Path::new(dir))?;
            }
        }
        if validated.proxy.enabled && !validated.proxy.url.trim().is_empty() {
            let parsed_proxy = Url::parse(validated.proxy.url.trim())?;
            if !matches!(
                parsed_proxy.scheme(),
                "http" | "https" | "socks5" | "socks5h"
            ) {
                return Err(EngineError::InvalidRequest(
                    "Proxy URL must use http://, https://, or socks5://".to_string(),
                ));
            }
        }

        let new_client = build_http_client(&validated)?;
        self.global_limiter.set_limit(validated.global_speed_limit_bps);
        self.db.save_settings(&validated)?;

        {
            *self.settings.write().await = validated.clone();
            *self.client.write().await = new_client;
        }

        let stats = self.compute_stats(0).await;
        self.emit(WsEvent::StatsUpdated { stats });
        self.schedule_queue().await;

        Ok(validated)
    }

    pub async fn set_global_speed_limit(self: &Arc<Self>, limit_bps: u64) -> EngineResult<AppSettings> {
        let mut settings = self.get_settings().await;
        settings.global_speed_limit_bps = limit_bps;
        self.update_settings(settings).await
    }

    pub async fn probe(&self, req: ProbeRequest) -> EngineResult<ProbeResult> {
        let client = self.client.read().await.clone();
        let headers = build_request_headers(
            &req.headers,
            req.referer.as_deref(),
            req.user_agent.as_deref(),
            req.cookies.as_deref(),
        );
        probe_url(&client, &req.url, &headers).await
    }

    pub async fn create_download(
        self: &Arc<Self>,
        req: CreateDownloadRequest,
    ) -> EngineResult<DownloadTask> {
        let parsed = Url::parse(req.url.trim())?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(EngineError::InvalidUrl(
                "Only http:// and https:// URLs are supported".to_string(),
            ));
        }

        let settings = self.get_settings().await;
        let client = self.client.read().await.clone();

        let mut merged_headers = req.headers.clone();
        if let Some(cookies) = &req.cookies {
            if !cookies.trim().is_empty() {
                merged_headers.insert("Cookie".to_string(), cookies.trim().to_string());
            }
        }
        let header_map = build_request_headers(
            &merged_headers,
            req.referer.as_deref(),
            req.user_agent.as_deref(),
            None,
        );

        // Quick probe to determine filename, size, resumability, ETag, and HLS kind
        let probe_res = probe_url(&client, req.url.trim(), &header_map).await;

        let (
            final_url,
            probed_filename,
            kind,
            total_size,
            accept_ranges,
            content_type,
            etag,
            last_modified,
            hls_total_segments,
        ) = match probe_res {
            Ok(p) => (
                Some(p.final_url),
                p.filename,
                p.kind,
                p.total_size,
                p.accept_ranges,
                p.content_type,
                p.etag,
                p.last_modified,
                p.hls_segment_count,
            ),
            Err(err) => {
                // Still allow creating if probe failed transiently? Only fail on hard HTTP 4xx/URL errors
                if matches!(
                    err,
                    EngineError::InvalidUrl(_) | EngineError::HttpStatus { status: 400..=499, .. }
                ) {
                    return Err(err);
                }
                let fallback_name = parsed
                    .path_segments()
                    .and_then(|s| s.filter(|x| !x.is_empty()).last())
                    .map(sanitize_filename)
                    .unwrap_or_else(|| "download.bin".to_string());
                let is_hls = is_hls_resource(req.url.trim(), None);
                (
                    None,
                    fallback_name,
                    if is_hls {
                        DownloadKind::Hls
                    } else {
                        DownloadKind::Http
                    },
                    None,
                    false,
                    None,
                    None,
                    None,
                    None,
                )
            }
        };

        let raw_filename = req
            .filename
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(sanitize_filename)
            .unwrap_or(probed_filename);

        let category = req
            .category
            .unwrap_or_else(|| {
                if kind == DownloadKind::Hls {
                    FileCategory::Videos
                } else {
                    FileCategory::from_filename(&raw_filename)
                }
            });

        let save_dir_buf = settings.resolve_save_dir(req.save_dir.as_deref(), category);
        validate_local_dir(&save_dir_buf)?;
        fs::create_dir_all(&save_dir_buf)?;

        let (unique_name, target_path) = unique_file_path(&save_dir_buf, &raw_filename);
        let part_path = save_dir_buf.join(format!("{}.dm.part", unique_name));

        let max_connections = req
            .max_connections
            .unwrap_or(settings.default_connections_per_download)
            .clamp(1, 32);

        let now = Utc::now();
        let task = DownloadTask {
            id: Uuid::new_v4().to_string(),
            url: req.url.trim().to_string(),
            final_url,
            filename: unique_name,
            save_dir: save_dir_buf.to_string_lossy().to_string(),
            file_path: target_path.to_string_lossy().to_string(),
            part_path: part_path.to_string_lossy().to_string(),
            category,
            kind,
            status: if req.auto_start {
                DownloadStatus::Queued
            } else {
                DownloadStatus::Paused
            },
            total_size,
            downloaded_bytes: 0,
            speed_bps: 0,
            eta_seconds: None,
            accept_ranges,
            max_connections,
            active_connections: 0,
            speed_limit_bps: req.speed_limit_bps.unwrap_or(0),
            etag,
            last_modified,
            content_type,
            expected_sha256: req
                .expected_sha256
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty()),
            actual_sha256: None,
            checksum_verified: None,
            headers: merged_headers,
            referer: req.referer,
            user_agent: req.user_agent,
            priority: req.priority.unwrap_or(0),
            retry_count: 0,
            error_message: None,
            hls_total_segments,
            hls_completed_segments: None,
            created_at: now,
            updated_at: now,
            completed_at: None,
            segments: Vec::new(),
        };

        self.db.upsert_download(&task)?;
        self.tasks.write().await.insert(task.id.clone(), task.clone());
        self.emit(WsEvent::TaskUpdated { task: task.clone() });

        if req.auto_start {
            self.schedule_queue().await;
        }

        // Return latest snapshot (it may already have transitioned Queued -> Downloading)
        self.get_download(&task.id).await
    }

    pub async fn batch_create(
        self: &Arc<Self>,
        req: BatchCreateRequest,
    ) -> EngineResult<Vec<DownloadTask>> {
        let mut created = Vec::new();
        for url in req.urls {
            let trimmed = url.trim();
            if trimmed.is_empty() {
                continue;
            }
            let single = CreateDownloadRequest {
                url: trimmed.to_string(),
                filename: None,
                save_dir: req.save_dir.clone(),
                category: None,
                max_connections: req.max_connections,
                speed_limit_bps: req.speed_limit_bps,
                expected_sha256: None,
                headers: HashMap::new(),
                referer: None,
                user_agent: None,
                cookies: None,
                priority: None,
                auto_start: req.auto_start,
            };
            match self.create_download(single).await {
                Ok(t) => created.push(t),
                Err(e) => warn!("Batch skip {}: {}", trimmed, e),
            }
        }
        Ok(created)
    }

    pub async fn capture_from_browser(
        self: &Arc<Self>,
        req: CaptureRequest,
    ) -> EngineResult<DownloadTask> {
        crate::security::validate_capture_url(&req.url)?;
        let create_req = CreateDownloadRequest {
            url: req.url,
            filename: req.filename,
            save_dir: None,
            category: None,
            max_connections: None,
            speed_limit_bps: None,
            expected_sha256: None,
            headers: req.headers,
            referer: req.referer,
            user_agent: req.user_agent,
            cookies: req.cookies,
            priority: Some(10),
            auto_start: req.auto_start,
        };
        let task = self.create_download(create_req).await?;
        self.emit(WsEvent::Notification {
            level: "info".to_string(),
            title: "Captured from Browser".to_string(),
            message: format!("Started downloading {}", task.filename),
            task_id: Some(task.id.clone()),
        });
        Ok(task)
    }

    /// Captures a download from Chrome/Edge. When confirmation is enabled and a UI subscriber
    /// is attached, probes metadata quickly and emits `WsEvent::CapturePrompt` so the user
    /// gets an instant IDM-style confirmation dialog before downloading.
    pub async fn capture_from_browser_ex(
        self: &Arc<Self>,
        req: CaptureRequest,
    ) -> EngineResult<CaptureOutcome> {
        crate::security::validate_capture_url(&req.url)?;
        let parsed = Url::parse(req.url.trim())?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(EngineError::InvalidUrl(
                "Only http:// and https:// URLs are supported".to_string(),
            ));
        }

        let settings = self.get_settings().await;
        let wants_confirm = req
            .confirm
            .unwrap_or(settings.confirm_extension_downloads);

        if !wants_confirm || self.events_tx.receiver_count() == 0 {
            let task = self.capture_from_browser(req).await?;
            return Ok(CaptureOutcome::Started { task });
        }

        let client = self.client.read().await.clone();
        let header_map = build_request_headers(
            &req.headers,
            req.referer.as_deref(),
            req.user_agent.as_deref(),
            req.cookies.as_deref(),
        );

        // Fast metadata probe (capped at 5s so the confirmation dialog always feels snappy)
        let probe_res = tokio::time::timeout(
            Duration::from_secs(5),
            probe_url(&client, req.url.trim(), &header_map),
        )
        .await
        .ok()
        .and_then(|r| r.ok());

        let (
            final_url,
            probed_filename,
            kind,
            total_size,
            accept_ranges,
            content_type,
            hls_variants,
            hls_segment_count,
        ) = match probe_res {
            Some(p) => (
                Some(p.final_url),
                p.filename,
                p.kind,
                p.total_size,
                p.accept_ranges,
                p.content_type,
                p.hls_variants,
                p.hls_segment_count,
            ),
            None => {
                let fallback_name = parsed
                    .path_segments()
                    .and_then(|s| s.filter(|x| !x.is_empty()).last())
                    .map(sanitize_filename)
                    .unwrap_or_else(|| "download.bin".to_string());
                let is_hls = is_hls_resource(req.url.trim(), None);
                (
                    None,
                    fallback_name,
                    if is_hls {
                        DownloadKind::Hls
                    } else {
                        DownloadKind::Http
                    },
                    None,
                    false,
                    None,
                    Vec::new(),
                    None,
                )
            }
        };

        let filename = req
            .filename
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(sanitize_filename)
            .unwrap_or(probed_filename);

        let category = if kind == DownloadKind::Hls {
            FileCategory::Videos
        } else {
            FileCategory::from_filename(&filename)
        };
        let save_dir = settings
            .resolve_save_dir(None, category)
            .to_string_lossy()
            .to_string();

        let prompt_id = Uuid::new_v4().to_string();
        let has_cookies = req
            .cookies
            .as_deref()
            .map(|c| !c.trim().is_empty())
            .unwrap_or(false)
            || req
                .headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("cookie"));

        let prompt = CapturePrompt {
            prompt_id: prompt_id.clone(),
            url: req.url.trim().to_string(),
            final_url,
            filename,
            save_dir,
            category,
            kind,
            total_size,
            accept_ranges,
            content_type,
            max_connections: settings.default_connections_per_download,
            hls_variants,
            hls_segment_count,
            referer: req.referer,
            has_cookies,
        };

        {
            let mut pending = self.pending_captures.write().await;
            // Evict expired prompts (>30 min) and enforce hard cap of 32 pending prompts
            let now = Instant::now();
            pending.retain(|_, v| now.duration_since(v.created_at) < Duration::from_secs(1800));
            if pending.len() >= 32 {
                if let Some(oldest_key) = pending
                    .iter()
                    .min_by_key(|(_, v)| v.created_at)
                    .map(|(k, _)| k.clone())
                {
                    pending.remove(&oldest_key);
                }
            }
            pending.insert(
                prompt_id,
                StoredPendingCapture {
                    prompt: prompt.clone(),
                    headers: req.headers,
                    user_agent: req.user_agent,
                    cookies: req.cookies,
                    created_at: now,
                },
            );
        }

        self.emit(WsEvent::CapturePrompt {
            prompt: prompt.clone(),
        });
        Ok(CaptureOutcome::AwaitingConfirmation { prompt })
    }

    pub async fn confirm_capture(
        self: &Arc<Self>,
        prompt_id: &str,
        req: ConfirmCaptureRequest,
    ) -> EngineResult<DownloadTask> {
        let stored = self
            .pending_captures
            .write()
            .await
            .remove(prompt_id)
            .ok_or_else(|| {
                EngineError::NotFound(format!("Pending capture {} not found or expired", prompt_id))
            })?;

        let target_url = req
            .url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&stored.prompt.url)
            .trim()
            .to_string();

        crate::security::validate_capture_url(&target_url)?;

        let create_req = CreateDownloadRequest {
            url: target_url,
            filename: req
                .filename
                .filter(|s| !s.trim().is_empty())
                .or(Some(stored.prompt.filename)),
            save_dir: req
                .save_dir
                .filter(|s| !s.trim().is_empty())
                .or(Some(stored.prompt.save_dir)),
            category: req.category.or(Some(stored.prompt.category)),
            max_connections: req
                .max_connections
                .or(Some(stored.prompt.max_connections)),
            speed_limit_bps: req.speed_limit_bps,
            expected_sha256: None,
            headers: stored.headers,
            referer: stored.prompt.referer,
            user_agent: stored.user_agent,
            cookies: stored.cookies,
            priority: Some(10),
            auto_start: req.auto_start,
        };
        let task = self.create_download(create_req).await?;
        self.emit(WsEvent::Notification {
            level: "success".to_string(),
            title: if req.auto_start {
                "Download Started".to_string()
            } else {
                "Added for Later".to_string()
            },
            message: task.filename.clone(),
            task_id: Some(task.id.clone()),
        });
        Ok(task)
    }

    pub async fn cancel_capture(&self, prompt_id: &str) -> bool {
        self.pending_captures
            .write()
            .await
            .remove(prompt_id)
            .is_some()
    }

    pub async fn start_or_resume(self: &Arc<Self>, id: &str) -> EngineResult<DownloadTask> {
        {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .get_mut(id)
                .ok_or_else(|| EngineError::NotFound(id.to_string()))?;
            if task.status == DownloadStatus::Completed {
                return Err(EngineError::InvalidState(
                    "Download is already completed".to_string(),
                ));
            }
            if task.status.is_active() {
                return Ok(task.clone());
            }
            task.status = DownloadStatus::Queued;
            task.error_message = None;
            task.updated_at = Utc::now();
            self.db.upsert_download(task)?;
            self.emit(WsEvent::TaskUpdated { task: task.clone() });
        }
        self.schedule_queue().await;
        self.get_download(id).await
    }

    async fn cancel_and_wait_worker(&self, id: &str) {
        let maybe_rt = {
            let runtimes = self.runtimes.read().await;
            runtimes
                .get(id)
                .map(|rt| (rt.cancel.clone(), rt.done_rx.clone()))
        };
        if let Some((cancel, mut done_rx)) = maybe_rt {
            cancel.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(10), async move {
                while !*done_rx.borrow() {
                    if done_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
        }
    }

    pub async fn pause(self: &Arc<Self>, id: &str) -> EngineResult<DownloadTask> {
        self.pause_inner(id, true).await
    }

    async fn pause_inner(
        self: &Arc<Self>,
        id: &str,
        reschedule: bool,
    ) -> EngineResult<DownloadTask> {
        self.cancel_and_wait_worker(id).await;

        let updated = {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .get_mut(id)
                .ok_or_else(|| EngineError::NotFound(id.to_string()))?;
            if task.status != DownloadStatus::Completed {
                task.status = DownloadStatus::Paused;
                task.speed_bps = 0;
                task.eta_seconds = None;
                task.active_connections = 0;
                task.updated_at = Utc::now();
                self.db.upsert_download(task)?;
            }
            task.clone()
        };

        self.emit(WsEvent::TaskUpdated {
            task: updated.clone(),
        });
        let stats = self.compute_stats(0).await;
        self.emit(WsEvent::StatsUpdated { stats });
        if reschedule {
            self.schedule_queue().await;
        }

        Ok(updated)
    }

    pub async fn pause_all(self: &Arc<Self>) -> EngineResult<usize> {
        let (queued_ids, active_ids): (Vec<String>, Vec<String>) = {
            let mut tasks = self.tasks.write().await;
            let mut q = Vec::new();
            let mut a = Vec::new();
            for t in tasks.values_mut() {
                if t.status == DownloadStatus::Queued {
                    t.status = DownloadStatus::Paused;
                    t.updated_at = Utc::now();
                    let _ = self.db.upsert_download(t);
                    self.emit(WsEvent::TaskUpdated { task: t.clone() });
                    q.push(t.id.clone());
                } else if t.status.is_active() {
                    a.push(t.id.clone());
                }
            }
            (q, a)
        };
        let count = queued_ids.len() + active_ids.len();
        for id in active_ids {
            let _ = self.pause_inner(&id, false).await;
        }
        let stats = self.compute_stats(0).await;
        self.emit(WsEvent::StatsUpdated { stats });
        Ok(count)
    }

    pub async fn resume_all(self: &Arc<Self>) -> EngineResult<usize> {
        let ids: Vec<String> = {
            let tasks = self.tasks.read().await;
            tasks
                .values()
                .filter(|t| {
                    matches!(
                        t.status,
                        DownloadStatus::Paused | DownloadStatus::Failed
                    )
                })
                .map(|t| t.id.clone())
                .collect()
        };
        let count = ids.len();
        {
            let mut tasks = self.tasks.write().await;
            for id in &ids {
                if let Some(t) = tasks.get_mut(id) {
                    t.status = DownloadStatus::Queued;
                    t.error_message = None;
                    t.updated_at = Utc::now();
                    let _ = self.db.upsert_download(t);
                    self.emit(WsEvent::TaskUpdated { task: t.clone() });
                }
            }
        }
        self.schedule_queue().await;
        Ok(count)
    }

    pub async fn refresh_url(
        self: &Arc<Self>,
        id: &str,
        req: RefreshUrlRequest,
    ) -> EngineResult<DownloadTask> {
        let parsed = Url::parse(req.url.trim())?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(EngineError::InvalidUrl(
                "Only http:// and https:// URLs are supported".to_string(),
            ));
        }

        // Pause first if currently running
        let _ = self.pause(id).await;

        let updated = {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .get_mut(id)
                .ok_or_else(|| EngineError::NotFound(id.to_string()))?;
            if task.status == DownloadStatus::Completed {
                return Err(EngineError::InvalidState(
                    "Cannot refresh URL of completed download".to_string(),
                ));
            }
            task.url = req.url.trim().to_string();
            task.final_url = None;
            if let Some(h) = req.headers {
                task.headers = h;
            }
            if let Some(r) = req.referer {
                task.referer = Some(r);
            }
            if let Some(ua) = req.user_agent {
                task.user_agent = Some(ua);
            }
            if let Some(c) = req.cookies {
                if !c.trim().is_empty() {
                    task.headers.insert("Cookie".to_string(), c.trim().to_string());
                }
            }
            task.error_message = None;
            task.updated_at = Utc::now();
            self.db.upsert_download(task)?;
            task.clone()
        };

        self.emit(WsEvent::TaskUpdated {
            task: updated.clone(),
        });

        if req.auto_resume {
            return self.start_or_resume(id).await;
        }
        Ok(updated)
    }

    pub async fn update_download(
        self: &Arc<Self>,
        id: &str,
        req: UpdateDownloadRequest,
    ) -> EngineResult<DownloadTask> {
        if let Some(limit) = req.speed_limit_bps {
            if let Some(rt) = self.runtimes.read().await.get(id) {
                rt.task_limiter.set_limit(limit);
            }
        }

        let updated = {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .get_mut(id)
                .ok_or_else(|| EngineError::NotFound(id.to_string()))?;
            if let Some(limit) = req.speed_limit_bps {
                task.speed_limit_bps = limit;
            }
            if let Some(conns) = req.max_connections {
                task.max_connections = conns.clamp(1, 32);
            }
            if let Some(prio) = req.priority {
                task.priority = prio;
            }
            if let Some(sha) = req.expected_sha256 {
                let clean = sha.trim().to_ascii_lowercase();
                task.expected_sha256 = if clean.is_empty() { None } else { Some(clean) };
            }
            task.updated_at = Utc::now();
            self.db.upsert_download(task)?;
            task.clone()
        };

        self.emit(WsEvent::TaskUpdated {
            task: updated.clone(),
        });
        Ok(updated)
    }

    pub async fn delete_download(
        self: &Arc<Self>,
        id: &str,
        delete_file: bool,
    ) -> EngineResult<()> {
        self.cancel_and_wait_worker(id).await;

        let removed = self.tasks.write().await.remove(id);
        let Some(task) = removed else {
            return Err(EngineError::NotFound(id.to_string()));
        };

        self.db.delete_download(id)?;

        // Always clean up incomplete .dm.part / .hls temp files
        let part = PathBuf::from(&task.part_path);
        if part.exists() {
            let _ = fs::remove_file(&part);
        }
        let hls_dir = PathBuf::from(format!("{}.hls", task.part_path));
        if hls_dir.exists() {
            let _ = fs::remove_dir_all(&hls_dir);
        }
        if delete_file {
            let target = Path::new(&task.file_path);
            if target.exists() && target.is_file() {
                let _ = fs::remove_file(target);
            }
        }

        self.emit(WsEvent::TaskRemoved { id: id.to_string() });
        let stats = self.compute_stats(0).await;
        self.emit(WsEvent::StatsUpdated { stats });
        self.schedule_queue().await;
        Ok(())
    }

    pub async fn clear_completed(self: &Arc<Self>) -> EngineResult<usize> {
        let ids: Vec<String> = {
            let tasks = self.tasks.read().await;
            tasks
                .values()
                .filter(|t| t.status == DownloadStatus::Completed)
                .map(|t| t.id.clone())
                .collect()
        };
        let count = ids.len();
        for id in ids {
            let _ = self.delete_download(&id, false).await;
        }
        Ok(count)
    }

    pub fn schedule_queue<'a>(
        self: &'a Arc<Self>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let _guard = self.schedule_lock.lock().await;
            let max_concurrent = self.settings.read().await.max_concurrent_downloads;

            loop {
                let active_count = self.runtimes.read().await.len();
                if active_count >= max_concurrent {
                    break;
                }

                let next_id: Option<String> = {
                    let tasks = self.tasks.read().await;
                    let runtimes = self.runtimes.read().await;
                    let mut candidates: Vec<&DownloadTask> = tasks
                        .values()
                        .filter(|t| {
                            t.status == DownloadStatus::Queued && !runtimes.contains_key(&t.id)
                        })
                        .collect();
                    // Higher priority first, then oldest created_at first
                    candidates.sort_by(|a, b| {
                        b.priority
                            .cmp(&a.priority)
                            .then_with(|| a.created_at.cmp(&b.created_at))
                    });
                    candidates.first().map(|t| t.id.clone())
                };

                let Some(id) = next_id else {
                    break;
                };

                self.spawn_download_worker(id).await;
            }
        })
    }

    async fn spawn_download_worker(self: &Arc<Self>, id: String) {
        let settings = self.get_settings().await;
        let client = self.client.read().await.clone();

        let (done_tx, done_rx) = watch::channel(false);
        let cancel = CancellationToken::new();

        // Atomically transition task to Downloading AND register ActiveRuntime under locks
        let (task_snapshot, tracker, task_limiter) = {
            let mut runtimes = self.runtimes.write().await;
            if runtimes.contains_key(&id) {
                return;
            }
            let mut tasks = self.tasks.write().await;
            let Some(t) = tasks.get_mut(&id) else {
                return;
            };
            if t.status != DownloadStatus::Queued {
                return;
            }
            t.status = DownloadStatus::Downloading;
            t.error_message = None;
            t.updated_at = Utc::now();
            let _ = self.db.upsert_download(t);
            let snap = t.clone();

            let tracker = Arc::new(LiveProgressTracker::new(
                snap.segments.clone(),
                snap.total_size,
                settings.min_split_size_bytes,
            ));
            let task_limiter = BandwidthLimiter::new(snap.speed_limit_bps);

            runtimes.insert(
                id.clone(),
                ActiveRuntime {
                    cancel: cancel.clone(),
                    done_rx,
                    tracker: tracker.clone(),
                    task_limiter: task_limiter.clone(),
                    last_bytes: tracker.downloaded_bytes(),
                    last_tick: Instant::now(),
                    ema_speed_bps: 0.0,
                },
            );
            (snap, tracker, task_limiter)
        };

        self.telemetry_notify.notify_one();
        self.emit(WsEvent::TaskUpdated {
            task: task_snapshot.clone(),
        });

        let mgr = self.clone();
        tokio::spawn(async move {
            let raw_headers = build_request_headers(
                &task_snapshot.headers,
                task_snapshot.referer.as_deref(),
                task_snapshot.user_agent.as_deref(),
                None,
            );
            let effective_url = task_snapshot
                .final_url
                .clone()
                .unwrap_or_else(|| task_snapshot.url.clone());
            // Strip Cookie/Authorization if final_url redirected to a different origin!
            let headers = headers_for_target(&task_snapshot.url, &effective_url, &raw_headers);

            let mgr_for_status = mgr.clone();
            let id_for_status = id.clone();
            let on_status = move |st: DownloadStatus| {
                let m = mgr_for_status.clone();
                let tid = id_for_status.clone();
                tokio::spawn(async move {
                    let updated = {
                        let runtimes = m.runtimes.read().await;
                        if !runtimes.contains_key(&tid) {
                            return;
                        }
                        let mut tasks = m.tasks.write().await;
                        if let Some(t) = tasks.get_mut(&tid) {
                            if t.status.is_active() {
                                t.status = st;
                                t.updated_at = Utc::now();
                                Some(t.clone())
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    if let Some(t) = updated {
                        m.emit(WsEvent::TaskUpdated { task: t });
                    }
                });
            };

            let outcome = match task_snapshot.kind {
                DownloadKind::Hls => {
                    let hls_ctx = HlsDownloadContext {
                        url: effective_url,
                        part_path: task_snapshot.part_path.clone(),
                        file_path: task_snapshot.file_path.clone(),
                        max_connections: task_snapshot.max_connections,
                        expected_sha256: task_snapshot.expected_sha256.clone(),
                        headers,
                        settings: settings.clone(),
                        client,
                        tracker: tracker.clone(),
                        global_limiter: mgr.global_limiter.clone(),
                        task_limiter,
                        cancel: cancel.clone(),
                    };
                    run_hls_download(hls_ctx, on_status).await
                }
                DownloadKind::Http => {
                    let http_ctx = HttpDownloadContext {
                        url: effective_url,
                        part_path: task_snapshot.part_path.clone(),
                        file_path: task_snapshot.file_path.clone(),
                        total_size: task_snapshot.total_size,
                        accept_ranges: task_snapshot.accept_ranges,
                        max_connections: task_snapshot.max_connections,
                        etag: task_snapshot.etag.clone(),
                        last_modified: task_snapshot.last_modified.clone(),
                        expected_sha256: task_snapshot.expected_sha256.clone(),
                        headers,
                        settings: settings.clone(),
                        client,
                        tracker: tracker.clone(),
                        global_limiter: mgr.global_limiter.clone(),
                        task_limiter,
                        cancel: cancel.clone(),
                    };
                    run_http_download(http_ctx, on_status).await
                }
            };

            // Remove active runtime & notify waiters cleanly after file handles are dropped
            mgr.runtimes.write().await.remove(&id);
            let _ = done_tx.send(true);

            let (flushed_bytes, persisted_segs) = tracker.snapshot_persisted();
            let (hls_done, hls_total) = tracker.get_hls_progress();

            let final_task = {
                let mut tasks = mgr.tasks.write().await;
                if let Some(task) = tasks.get_mut(&id) {
                    task.speed_bps = 0;
                    task.eta_seconds = None;
                    task.active_connections = 0;
                    task.updated_at = Utc::now();
                    if hls_done.is_some() {
                        task.hls_completed_segments = hls_done;
                    }
                    if hls_total.is_some() {
                        task.hls_total_segments = hls_total;
                    }

                    match outcome {
                        Ok(done) => {
                            info!("Download completed: {} ({} bytes)", task.filename, done.total_size);
                            task.status = DownloadStatus::Completed;
                            task.total_size = Some(done.total_size);
                            task.downloaded_bytes = done.total_size;
                            task.actual_sha256 = done.actual_sha256;
                            task.checksum_verified = done.checksum_verified;
                            task.error_message = None;
                            task.completed_at = Some(Utc::now());
                            task.segments = persisted_segs;
                        }
                        Err(EngineError::Cancelled) => {
                            task.status = DownloadStatus::Paused;
                            task.downloaded_bytes = flushed_bytes.max(tracker.downloaded_bytes());
                            task.segments = persisted_segs;
                        }
                        Err(err) => {
                            error!("Download failed ({}): {}", task.filename, err);
                            if matches!(err, EngineError::ChecksumMismatch { .. }) {
                                task.checksum_verified = Some(false);
                            }
                            task.status = DownloadStatus::Failed;
                            task.downloaded_bytes = flushed_bytes;
                            task.segments = persisted_segs;
                            task.error_message = Some(err.to_string());
                        }
                    }

                    let _ = mgr.db.upsert_download(task);
                    Some(task.clone())
                } else {
                    None
                }
            };

            if let Some(t) = final_task {
                if t.status == DownloadStatus::Completed {
                    mgr.emit(WsEvent::Notification {
                        level: "success".to_string(),
                        title: "Download Completed".to_string(),
                        message: t.filename.clone(),
                        task_id: Some(t.id.clone()),
                    });
                } else if t.status == DownloadStatus::Failed {
                    mgr.emit(WsEvent::Notification {
                        level: "error".to_string(),
                        title: "Download Failed".to_string(),
                        message: format!(
                            "{}: {}",
                            t.filename,
                            t.error_message.as_deref().unwrap_or("Unknown error")
                        ),
                        task_id: Some(t.id.clone()),
                    });
                }
                mgr.emit(WsEvent::TaskUpdated { task: t });
            }

            let stats = mgr.compute_stats(0).await;
            mgr.emit(WsEvent::StatsUpdated { stats });
            let mgr_next = mgr.clone();
            tokio::spawn(async move {
                mgr_next.schedule_queue().await;
            });
        });
    }

    pub async fn graceful_shutdown(self: &Arc<Self>) {
        info!("Shutting down Lanepull DownloadManager gracefully...");
        self.shutdown_token.cancel();
        let _ = self.pause_all().await;
        self.db.checkpoint_truncate();
    }
}
