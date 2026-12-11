use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
    Router,
};
use bytes::Bytes;
use dmanager_engine::db::Database;
use dmanager_engine::manager::DownloadManager;
use dmanager_engine::models::{
    CaptureOutcome, CaptureRequest, ConfirmCaptureRequest, CreateDownloadRequest, DownloadStatus,
    RefreshUrlRequest, WsEvent,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[derive(Clone)]
struct MockFileState {
    payload: Arc<Vec<u8>>,
    etag: String,
    hls_seg1: Arc<Vec<u8>>,
    hls_seg2: Arc<Vec<u8>>,
    hls_seg3: Arc<Vec<u8>>,
}

async fn start_mock_server(payload: Vec<u8>) -> (String, String) {
    let mut hasher = Sha256::new();
    hasher.update(&payload);
    let expected_sha = hex::encode(hasher.finalize());

    let state = MockFileState {
        payload: Arc::new(payload),
        etag: "\"test-etag-v1\"".to_string(),
        hls_seg1: Arc::new(b"HLS_SEGMENT_ONE_DATA_1111111111".to_vec()),
        hls_seg2: Arc::new(b"HLS_SEGMENT_TWO_DATA_2222222222".to_vec()),
        hls_seg3: Arc::new(b"HLS_SEGMENT_THREE_DATA_33333333".to_vec()),
    };

    let app = Router::new()
        .route("/file.bin", get(serve_ranged).head(serve_head))
        .route("/file_v2.bin", get(serve_ranged).head(serve_head))
        .route("/slow.bin", get(serve_slow_ranged).head(serve_head))
        .route("/no_range.bin", get(serve_no_range))
        .route("/expired.bin", get(serve_expired))
        .route("/stream/index.m3u8", get(serve_hls_playlist))
        .route("/stream/seg1.ts", get(serve_hls_seg1))
        .route("/stream/seg2.ts", get(serve_hls_seg2))
        .route("/stream/seg3.ts", get(serve_hls_seg3))
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    (format!("http://{}", addr), expected_sha)
}

async fn serve_head(State(state): State<MockFileState>) -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_LENGTH, state.payload.len().to_string()),
            (header::ACCEPT_RANGES, "bytes".to_string()),
            (header::ETAG, state.etag.clone()),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"sample-archive.zip\"".to_string(),
            ),
        ],
    )
}

async fn serve_ranged(State(state): State<MockFileState>, headers: HeaderMap) -> impl IntoResponse {
    let total = state.payload.len();
    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some((start, end)) = parse_range(range_hdr, total) {
            let slice = state.payload[start..=end].to_vec();
            let content_range = format!("bytes {}-{}/{}", start, end, total);
            return (
                StatusCode::PARTIAL_CONTENT,
                [
                    (header::CONTENT_LENGTH, slice.len().to_string()),
                    (header::CONTENT_RANGE, content_range),
                    (header::ACCEPT_RANGES, "bytes".to_string()),
                    (header::ETAG, state.etag.clone()),
                ],
                Body::from(slice),
            )
                .into_response();
        }
    }

    (
        StatusCode::OK,
        [
            (header::CONTENT_LENGTH, total.to_string()),
            (header::ACCEPT_RANGES, "bytes".to_string()),
            (header::ETAG, state.etag.clone()),
        ],
        Body::from(state.payload.as_ref().clone()),
    )
        .into_response()
}

async fn serve_slow_ranged(
    State(state): State<MockFileState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let total = state.payload.len();
    let (start, end) = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|r| parse_range(r, total))
        .unwrap_or((0, total - 1));

    let slice = state.payload[start..=end].to_vec();
    let content_range = format!("bytes {}-{}/{}", start, end, total);

    // Stream in 16 KiB chunks with small delay so pause/resume and work-stealing can be observed
    let stream = async_stream_chunks(slice, 16 * 1024, Duration::from_millis(8));
    (
        StatusCode::PARTIAL_CONTENT,
        [
            (header::CONTENT_LENGTH, (end - start + 1).to_string()),
            (header::CONTENT_RANGE, content_range),
            (header::ACCEPT_RANGES, "bytes".to_string()),
            (header::ETAG, state.etag.clone()),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

fn async_stream_chunks(
    data: Vec<u8>,
    chunk_size: usize,
    delay: Duration,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> {
    futures_util::stream::unfold((data, 0usize, chunk_size, delay), |(buf, pos, cs, d)| async move {
        if pos >= buf.len() {
            return None;
        }
        tokio::time::sleep(d).await;
        let end = (pos + cs).min(buf.len());
        let chunk = Bytes::copy_from_slice(&buf[pos..end]);
        Some((Ok(chunk), (buf, end, cs, d)))
    })
}

async fn serve_no_range(State(state): State<MockFileState>) -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/octet-stream".to_string())],
        Body::from(state.payload.as_ref().clone()),
    )
}

async fn serve_expired() -> impl IntoResponse {
    (StatusCode::GONE, "Link expired")
}

async fn serve_hls_playlist() -> impl IntoResponse {
    let m3u8 = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg1.ts\n#EXTINF:4.0,\nseg2.ts\n#EXTINF:4.0,\nseg3.ts\n#EXT-X-ENDLIST\n";
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "application/vnd.apple.mpegurl".to_string(),
        )],
        m3u8,
    )
}

async fn serve_hls_seg1(State(s): State<MockFileState>) -> impl IntoResponse {
    (StatusCode::OK, s.hls_seg1.as_ref().clone())
}
async fn serve_hls_seg2(State(s): State<MockFileState>) -> impl IntoResponse {
    (StatusCode::OK, s.hls_seg2.as_ref().clone())
}
async fn serve_hls_seg3(State(s): State<MockFileState>) -> impl IntoResponse {
    (StatusCode::OK, s.hls_seg3.as_ref().clone())
}

fn parse_range(hdr: &str, total: usize) -> Option<(usize, usize)> {
    let rest = hdr.strip_prefix("bytes=")?;
    let mut parts = rest.split('-');
    let start: usize = parts.next()?.parse().ok()?;
    let end_str = parts.next().unwrap_or("");
    let end = if end_str.is_empty() {
        total - 1
    } else {
        end_str.parse::<usize>().ok()?.min(total - 1)
    };
    if start <= end && start < total {
        Some((start, end))
    } else {
        None
    }
}

async fn wait_for_terminal(mgr: &Arc<DownloadManager>, id: &str, timeout_secs: u64) -> DownloadStatus {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        let task = mgr.get_download(id).await.unwrap();
        if matches!(
            task.status,
            DownloadStatus::Completed | DownloadStatus::Failed | DownloadStatus::Cancelled
        ) {
            return task.status;
        }
        assert!(
            Instant::now() < deadline,
            "Timed out waiting for download {} (last status {:?}, {}/{:?})",
            id,
            task.status,
            task.downloaded_bytes,
            task.total_size
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn make_deterministic_payload(size: usize) -> Vec<u8> {
    (0..size)
        .map(|i| ((i.wrapping_mul(31) ^ (i >> 7)) & 0xFF) as u8)
        .collect()
}

#[tokio::test]
async fn test_multi_segment_download_with_sha256_verification() {
    let tmp = TempDir::new().unwrap();
    let payload = make_deterministic_payload(3 * 1024 * 1024 + 12345); // ~3.01 MiB
    let (base_url, expected_sha) = start_mock_server(payload.clone()).await;

    let db = Database::open(&tmp.path().join("test.db")).unwrap();
    let mgr = DownloadManager::new(db).unwrap();
    let mut settings = mgr.get_settings().await;
    settings.min_split_size_bytes = 128 * 1024;
    settings.organize_by_category = false;
    mgr.update_settings(settings).await.unwrap();

    let task = mgr
        .create_download(CreateDownloadRequest {
            url: format!("{}/file.bin", base_url),
            filename: None,
            save_dir: Some(tmp.path().join("out").to_string_lossy().to_string()),
            category: None,
            max_connections: Some(8),
            speed_limit_bps: None,
            expected_sha256: Some(expected_sha.clone()),
            headers: HashMap::new(),
            referer: None,
            user_agent: None,
            cookies: None,
            priority: None,
            auto_start: true,
        })
        .await
        .unwrap();

    assert_eq!(task.filename, "sample-archive.zip");
    let status = wait_for_terminal(&mgr, &task.id, 15).await;
    assert_eq!(status, DownloadStatus::Completed);

    let done = mgr.get_download(&task.id).await.unwrap();
    assert_eq!(done.actual_sha256.as_deref(), Some(expected_sha.as_str()));
    assert_eq!(done.checksum_verified, Some(true));
    assert_eq!(done.total_size, Some(payload.len() as u64));
    assert!(done.segments.len() >= 4);

    let disk_bytes = std::fs::read(&done.file_path).unwrap();
    assert_eq!(disk_bytes, payload);
}

#[tokio::test]
async fn test_pause_resume_and_refresh_url_preserves_integrity() {
    let tmp = TempDir::new().unwrap();
    let payload = make_deterministic_payload(2 * 1024 * 1024 + 777); // ~2 MiB
    let (base_url, expected_sha) = start_mock_server(payload.clone()).await;

    let db = Database::open(&tmp.path().join("test.db")).unwrap();
    let mgr = DownloadManager::new(db).unwrap();
    let mut settings = mgr.get_settings().await;
    settings.min_split_size_bytes = 128 * 1024;
    settings.organize_by_category = false;
    mgr.update_settings(settings).await.unwrap();

    let task = mgr
        .create_download(CreateDownloadRequest {
            url: format!("{}/slow.bin", base_url),
            filename: Some("resumable.bin".to_string()),
            save_dir: Some(tmp.path().join("out").to_string_lossy().to_string()),
            category: None,
            max_connections: Some(4),
            speed_limit_bps: None,
            expected_sha256: Some(expected_sha.clone()),
            headers: HashMap::new(),
            referer: None,
            user_agent: None,
            cookies: None,
            priority: None,
            auto_start: true,
        })
        .await
        .unwrap();

    // Let it download part of the file, then pause
    tokio::time::sleep(Duration::from_millis(200)).await;
    let paused = mgr.pause(&task.id).await.unwrap();
    assert_eq!(paused.status, DownloadStatus::Paused);
    assert!(paused.downloaded_bytes > 0);
    assert!(paused.downloaded_bytes < payload.len() as u64);

    // Refresh URL to fast endpoint /file_v2.bin and resume WITHOUT losing downloaded progress!
    mgr.refresh_url(
        &task.id,
        RefreshUrlRequest {
            url: format!("{}/file_v2.bin", base_url),
            headers: None,
            referer: None,
            user_agent: None,
            cookies: None,
            auto_resume: true,
        },
    )
    .await
    .unwrap();

    let status = wait_for_terminal(&mgr, &task.id, 15).await;
    assert_eq!(status, DownloadStatus::Completed);

    let done = mgr.get_download(&task.id).await.unwrap();
    assert_eq!(done.actual_sha256.as_deref(), Some(expected_sha.as_str()));
    assert_eq!(done.checksum_verified, Some(true));
    let disk_bytes = std::fs::read(&done.file_path).unwrap();
    assert_eq!(disk_bytes, payload);
}

#[tokio::test]
async fn test_non_range_server_fallback_and_hls_stream() {
    let tmp = TempDir::new().unwrap();
    let payload = make_deterministic_payload(400 * 1024);
    let (base_url, expected_sha) = start_mock_server(payload.clone()).await;

    let db = Database::open(&tmp.path().join("test.db")).unwrap();
    let mgr = DownloadManager::new(db).unwrap();
    let mut settings = mgr.get_settings().await;
    settings.organize_by_category = false;
    mgr.update_settings(settings).await.unwrap();

    // 1. Single-stream fallback when server doesn't support Range
    let t1 = mgr
        .create_download(CreateDownloadRequest {
            url: format!("{}/no_range.bin", base_url),
            filename: Some("single.bin".to_string()),
            save_dir: Some(tmp.path().join("out").to_string_lossy().to_string()),
            category: None,
            max_connections: Some(8),
            speed_limit_bps: None,
            expected_sha256: Some(expected_sha.clone()),
            headers: HashMap::new(),
            referer: None,
            user_agent: None,
            cookies: None,
            priority: None,
            auto_start: true,
        })
        .await
        .unwrap();

    assert_eq!(wait_for_terminal(&mgr, &t1.id, 15).await, DownloadStatus::Completed);
    let d1 = mgr.get_download(&t1.id).await.unwrap();
    assert_eq!(std::fs::read(&d1.file_path).unwrap(), payload);

    // 2. HLS .m3u8 parallel download & stitch
    let t2 = mgr
        .create_download(CreateDownloadRequest {
            url: format!("{}/stream/index.m3u8", base_url),
            filename: Some("video.ts".to_string()),
            save_dir: Some(tmp.path().join("out").to_string_lossy().to_string()),
            category: None,
            max_connections: Some(4),
            speed_limit_bps: None,
            expected_sha256: None,
            headers: HashMap::new(),
            referer: None,
            user_agent: None,
            cookies: None,
            priority: None,
            auto_start: true,
        })
        .await
        .unwrap();

    assert_eq!(wait_for_terminal(&mgr, &t2.id, 15).await, DownloadStatus::Completed);
    let d2 = mgr.get_download(&t2.id).await.unwrap();
    let hls_bytes = std::fs::read(&d2.file_path).unwrap();
    let expected_hls = [
        &b"HLS_SEGMENT_ONE_DATA_1111111111"[..],
        &b"HLS_SEGMENT_TWO_DATA_2222222222"[..],
        &b"HLS_SEGMENT_THREE_DATA_33333333"[..],
    ]
    .concat();
    assert_eq!(hls_bytes, expected_hls);
}

#[tokio::test]
async fn test_bandwidth_limiter_and_checksum_mismatch_detection() {
    let tmp = TempDir::new().unwrap();
    let payload = make_deterministic_payload(512 * 1024); // 512 KiB
    let (base_url, _expected_sha) = start_mock_server(payload.clone()).await;

    let db = Database::open(&tmp.path().join("test.db")).unwrap();
    let mgr = DownloadManager::new(db).unwrap();
    let mut settings = mgr.get_settings().await;
    settings.organize_by_category = false;
    mgr.update_settings(settings).await.unwrap();

    // 1. Cap speed at 512 KiB/s -> 512 KiB should take >= ~600ms (accounting for 25% burst allowance)
    let started = Instant::now();
    let t_capped = mgr
        .create_download(CreateDownloadRequest {
            url: format!("{}/file.bin", base_url),
            filename: Some("throttled.bin".to_string()),
            save_dir: Some(tmp.path().join("out").to_string_lossy().to_string()),
            category: None,
            max_connections: Some(4),
            speed_limit_bps: Some(512 * 1024),
            expected_sha256: None,
            headers: HashMap::new(),
            referer: None,
            user_agent: None,
            cookies: None,
            priority: None,
            auto_start: true,
        })
        .await
        .unwrap();

    assert_eq!(
        wait_for_terminal(&mgr, &t_capped.id, 15).await,
        DownloadStatus::Completed
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(450),
        "Expected bandwidth cap to throttle download, but finished in {:?}",
        elapsed
    );

    // 2. Deliberate bad SHA-256 must fail with checksum_verified == Some(false)
    let t_bad_sha = mgr
        .create_download(CreateDownloadRequest {
            url: format!("{}/file.bin", base_url),
            filename: Some("bad_hash.bin".to_string()),
            save_dir: Some(tmp.path().join("out").to_string_lossy().to_string()),
            category: None,
            max_connections: Some(4),
            speed_limit_bps: None,
            expected_sha256: Some(
                "0000000000000000000000000000000000000000000000000000000000000000".to_string(),
            ),
            headers: HashMap::new(),
            referer: None,
            user_agent: None,
            cookies: None,
            priority: None,
            auto_start: true,
        })
        .await
        .unwrap();

    assert_eq!(
        wait_for_terminal(&mgr, &t_bad_sha.id, 15).await,
        DownloadStatus::Failed
    );
    let failed_task = mgr.get_download(&t_bad_sha.id).await.unwrap();
    assert_eq!(failed_task.checksum_verified, Some(false));
    assert!(failed_task
        .error_message
        .unwrap_or_default()
        .contains("Checksum mismatch"));
}

#[tokio::test]
async fn test_dynamic_work_stealing_and_sqlite_persistence() {
    let tmp = TempDir::new().unwrap();
    let payload = make_deterministic_payload(3 * 1024 * 1024); // 3 MiB
    let (base_url, expected_sha) = start_mock_server(payload.clone()).await;

    let db_path = tmp.path().join("persist.db");
    {
        let db = Database::open(&db_path).unwrap();
        let mgr = DownloadManager::new(db).unwrap();
        let mut settings = mgr.get_settings().await;
        settings.min_split_size_bytes = 64 * 1024;
        settings.organize_by_category = false;
        mgr.update_settings(settings).await.unwrap();

        let task = mgr
            .create_download(CreateDownloadRequest {
                url: format!("{}/slow.bin", base_url),
                filename: Some("steal_test.bin".to_string()),
                save_dir: Some(tmp.path().join("out").to_string_lossy().to_string()),
                category: None,
                max_connections: Some(8),
                speed_limit_bps: None,
                expected_sha256: Some(expected_sha.clone()),
                headers: HashMap::new(),
                referer: None,
                user_agent: None,
                cookies: None,
                priority: None,
                auto_start: true,
            })
            .await
            .unwrap();

        assert_eq!(
            wait_for_terminal(&mgr, &task.id, 20).await,
            DownloadStatus::Completed
        );
        mgr.graceful_shutdown().await;
    }

    // Reopen SQLite DB from disk and verify completed download & SHA-256 survived restart
    let db2 = Database::open(&db_path).unwrap();
    let mgr2 = DownloadManager::new(db2).unwrap();
    let loaded = mgr2.list_downloads().await;
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].status, DownloadStatus::Completed);
    assert_eq!(loaded[0].actual_sha256.as_deref(), Some(expected_sha.as_str()));
    assert_eq!(loaded[0].checksum_verified, Some(true));
}

#[tokio::test]
async fn test_security_guards_reject_unc_paths_and_strip_dangerous_headers() {
    let tmp = TempDir::new().unwrap();
    let db = Database::open(&tmp.path().join("sec.db")).unwrap();
    let mgr = DownloadManager::new(db).unwrap();

    // 1. Reject Windows UNC paths to prevent outbound SMB / NTLM credential leaks
    let unc_res = mgr
        .create_download(CreateDownloadRequest {
            url: "https://example.com/file.zip".to_string(),
            filename: Some("safe.zip".to_string()),
            save_dir: Some(r"\\attacker.invalid\share".to_string()),
            category: None,
            max_connections: Some(4),
            speed_limit_bps: None,
            expected_sha256: None,
            headers: HashMap::new(),
            referer: None,
            user_agent: None,
            cookies: None,
            priority: None,
            auto_start: false,
        })
        .await;
    assert!(unc_res.is_err(), "UNC save_dir must be rejected");

    // 2. Strip dangerous hop-by-hop / smuggling / CRLF headers
    let mut bad_headers = HashMap::new();
    bad_headers.insert("Host".to_string(), "evil.com".to_string());
    bad_headers.insert("Transfer-Encoding".to_string(), "chunked".to_string());
    bad_headers.insert("Range".to_string(), "bytes=0-1".to_string());
    bad_headers.insert("X-Injected".to_string(), "ok\r\nX-Evil: 1".to_string());
    bad_headers.insert("X-Safe-Header".to_string(), "allowed-value".to_string());

    let built = dmanager_engine::probe::build_request_headers(&bad_headers, None, None, None);
    assert!(built.get("host").is_none());
    assert!(built.get("transfer-encoding").is_none());
    assert!(built.get("range").is_none());
    assert!(built.get("x-injected").is_none());
    assert_eq!(
        built.get("x-safe-header").and_then(|v| v.to_str().ok()),
        Some("allowed-value")
    );

    // 3. Windows DPAPI encryption-at-rest for session cookies & headers
    let mut secret_headers = HashMap::new();
    secret_headers.insert("Cookie".to_string(), "session=super_secret_token_123".to_string());
    let encrypted = dmanager_engine::security::protect_headers_map(&secret_headers);
    #[cfg(windows)]
    {
        assert!(encrypted.starts_with("dpapi:v1:"));
        assert!(!encrypted.contains("super_secret_token_123"));
    }
    let decrypted = dmanager_engine::security::unprotect_headers_map(&encrypted);
    assert_eq!(
        decrypted.get("Cookie").map(|s| s.as_str()),
        Some("session=super_secret_token_123")
    );

    // 4. Capture SSRF guard blocks loopback, RFC1918, IPv6-mapped IPv4, & cloud metadata endpoints
    assert!(dmanager_engine::security::validate_capture_url("http://127.0.0.1:17654/api/stats").is_err());
    assert!(dmanager_engine::security::validate_capture_url("http://127.0.0.2/secret").is_err());
    assert!(dmanager_engine::security::validate_capture_url("http://[::ffff:127.0.0.1]:17654/").is_err());
    assert!(dmanager_engine::security::validate_capture_url("http://169.254.169.254/latest/meta-data").is_err());
    assert!(dmanager_engine::security::validate_capture_url("http://[fd00:ec2::254]/latest/meta-data").is_err());
    assert!(dmanager_engine::security::validate_capture_url("http://10.0.0.1/admin").is_err());
    assert!(dmanager_engine::security::validate_capture_url("http://localhost./api").is_err());
    assert!(dmanager_engine::security::validate_capture_url("https://example.com/file.zip").is_ok());

    // 4b. Hardened filename & local dir sanitization (UTF-8 boundary, CON .txt, mixed-slash UNC, ADS)
    assert_eq!(dmanager_engine::probe::sanitize_filename("CON .txt"), "_CON .txt");
    assert_eq!(dmanager_engine::probe::sanitize_filename("file. ."), "file");
    let long_utf8 = "日本語ファイル名🚀".repeat(30);
    let sanitized_utf8 = dmanager_engine::probe::sanitize_filename(&long_utf8);
    assert!(sanitized_utf8.len() <= 200);
    assert!(dmanager_engine::probe::validate_local_dir(std::path::Path::new(r"\/evil\share")).is_err());
    assert!(dmanager_engine::probe::validate_local_dir(std::path::Path::new(r"C:\tmp\..\Windows")).is_err());
    assert!(dmanager_engine::probe::validate_local_dir(std::path::Path::new(r"C:\tmp\dir:ads")).is_err());

    // 5. Mark-of-the-Web (Zone.Identifier) ADS stamping strips query secrets
    #[cfg(windows)]
    {
        let sample = tmp.path().join("downloaded.bin");
        std::fs::write(&sample, b"hello").unwrap();
        dmanager_engine::security::apply_mark_of_the_web(
            &sample,
            "https://cdn.example.com/app.exe?sig=TOP_SECRET_TOKEN",
            Some("https://site.example.com/dl?auth=PRIVATE"),
        );
        let ads = std::fs::read_to_string(format!("{}:Zone.Identifier", sample.display())).unwrap();
        assert!(ads.contains("ZoneId=3"));
        assert!(ads.contains("HostUrl=https://cdn.example.com/app.exe"));
        assert!(!ads.contains("TOP_SECRET_TOKEN"));
        assert!(!ads.contains("PRIVATE"));
    }
}

#[tokio::test]
async fn test_browser_capture_confirm_and_cancel_workflow() {
    let tmp = TempDir::new().unwrap();
    let db = Database::open(&tmp.path().join("confirm.db")).unwrap();
    let mgr = DownloadManager::new(db).unwrap();
    let mut rx = mgr.subscribe();

    // 1. SSRF guard must still block loopback even in confirm mode
    let ssrf = mgr
        .capture_from_browser_ex(CaptureRequest {
            url: "http://127.0.0.1:17654/api/stats".to_string(),
            filename: None,
            referer: None,
            user_agent: None,
            cookies: None,
            headers: HashMap::new(),
            auto_start: true,
            confirm: Some(true),
        })
        .await;
    assert!(ssrf.is_err());

    // 2. Public URL with confirm=true emits WsEvent::CapturePrompt without leaking raw cookie string
    let outcome = mgr
        .capture_from_browser_ex(CaptureRequest {
            url: "https://downloads.example.invalid/archive.zip".to_string(),
            filename: Some("custom-archive.zip".to_string()),
            referer: Some("https://downloads.example.invalid/page".to_string()),
            user_agent: Some("DManagerTest/1.0".to_string()),
            cookies: Some("auth_sid=top_secret_cookie_value".to_string()),
            headers: HashMap::new(),
            auto_start: true,
            confirm: Some(true),
        })
        .await
        .unwrap();

    let prompt = match outcome {
        CaptureOutcome::AwaitingConfirmation { prompt } => prompt,
        CaptureOutcome::Started { .. } => panic!("Expected AwaitingConfirmation"),
    };
    assert_eq!(prompt.filename, "custom-archive.zip");
    assert!(prompt.has_cookies);
    let serialized = serde_json::to_string(&prompt).unwrap();
    assert!(!serialized.contains("top_secret_cookie_value"));

    // Verify subscriber received CapturePrompt event
    let ev = rx.recv().await.unwrap();
    assert!(matches!(ev, WsEvent::CapturePrompt { .. }));

    // 3. Confirm with Download Later (auto_start = false) preserves private cookie safely
    let task = mgr
        .confirm_capture(
            &prompt.prompt_id,
            ConfirmCaptureRequest {
                url: None,
                filename: Some("renamed-archive.zip".to_string()),
                save_dir: Some(tmp.path().join("saved").to_string_lossy().to_string()),
                category: None,
                max_connections: Some(16),
                speed_limit_bps: Some(2 * 1024 * 1024),
                auto_start: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(task.filename, "renamed-archive.zip");
    assert_eq!(task.status, DownloadStatus::Paused);
    assert_eq!(task.max_connections, 16);
    assert_eq!(task.speed_limit_bps, 2 * 1024 * 1024);
    assert_eq!(
        task.headers.get("Cookie").map(|s| s.as_str()),
        Some("auth_sid=top_secret_cookie_value")
    );

    // Confirming same prompt twice must fail (one-time use)
    assert!(mgr
        .confirm_capture(
            &prompt.prompt_id,
            ConfirmCaptureRequest {
                url: None,
                filename: None,
                save_dir: None,
                category: None,
                max_connections: None,
                speed_limit_bps: None,
                auto_start: false,
            },
        )
        .await
        .is_err());

    // 4. Cancel workflow drops pending prompt immediately
    let outcome2 = mgr
        .capture_from_browser_ex(CaptureRequest {
            url: "https://downloads.example.invalid/cancel-me.bin".to_string(),
            filename: None,
            referer: None,
            user_agent: None,
            cookies: None,
            headers: HashMap::new(),
            auto_start: true,
            confirm: Some(true),
        })
        .await
        .unwrap();
    let pid2 = match outcome2 {
        CaptureOutcome::AwaitingConfirmation { prompt } => prompt.prompt_id,
        _ => panic!("Expected AwaitingConfirmation"),
    };
    assert!(mgr.cancel_capture(&pid2).await);
    assert!(!mgr.cancel_capture(&pid2).await);
}


