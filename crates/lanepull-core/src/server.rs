use crate::config::AppSettings;
use crate::error::EngineResult;
use crate::manager::DownloadManager;
use crate::models::{
    BatchCreateRequest, CaptureOutcome, CaptureRequest, ConfirmCaptureRequest,
    CreateDownloadRequest, ProbeRequest, RefreshUrlRequest, UpdateDownloadRequest, WsEvent,
};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Path, Query, Request, State,
    },
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tower_http::cors::{AllowOrigin, CorsLayer};

#[derive(Clone)]
pub struct AppState {
    pub manager: Arc<DownloadManager>,
    pub auth_token: String,
    pub disable_auth: bool,
    pub bound_port: Option<u16>,
    pub failed_auth_window: Arc<Mutex<VecDeque<Instant>>>,
}

impl AppState {
    pub fn new(manager: Arc<DownloadManager>, auth_token: String, disable_auth: bool) -> Self {
        Self {
            manager,
            auth_token,
            disable_auth,
            bound_port: None,
            failed_auth_window: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn with_port(mut self, port: u16) -> Self {
        self.bound_port = Some(port);
        self
    }
}

#[derive(Deserialize)]
struct DeleteQuery {
    #[serde(default)]
    delete_file: bool,
}

#[derive(Deserialize)]
struct WsAuthQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
struct GlobalSpeedReq {
    speed_limit_bps: u64,
}

/// Constant-time token comparison to avoid timing side-channels.
fn ct_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_allowed_origin(origin: &HeaderValue, bound_port: Option<u16>) -> bool {
    let Ok(s) = origin.to_str() else {
        return false;
    };
    let lower = s.trim().to_ascii_lowercase();
    // Explicitly reject `Origin: null` (sandboxed iframe / data: URI bypass)
    if lower == "null" {
        return false;
    }
    if lower.starts_with("chrome-extension://")
        || lower.starts_with("edge-extension://")
        || lower.starts_with("moz-extension://")
    {
        return url::Url::parse(&lower)
            .map(|u| u.host_str().map(|h| !h.is_empty()).unwrap_or(false))
            .unwrap_or(false);
    }
    let Ok(parsed) = url::Url::parse(&lower) else {
        return false;
    };
    if parsed.scheme() != "http" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host != "127.0.0.1" && host != "localhost" && host != "[::1]" {
        return false;
    }
    if let Some(expected_port) = bound_port {
        return parsed.port_or_known_default() == Some(expected_port);
    }
    true
}

fn is_allowed_host(host: &str, bound_port: Option<u16>) -> bool {
    let trimmed = host.trim().to_ascii_lowercase();
    let (h_part, port_part) = if let Some(rest) = trimmed.strip_prefix("[::1]") {
        ("[::1]", rest.strip_prefix(':'))
    } else if let Some((h, p)) = trimmed.split_once(':') {
        (h, Some(p))
    } else {
        (trimmed.as_str(), None)
    };
    if h_part != "127.0.0.1" && h_part != "localhost" && h_part != "[::1]" {
        return false;
    }
    if let Some(p_str) = port_part {
        let Ok(port_num) = p_str.parse::<u16>() else {
            return false;
        };
        if let Some(expected) = bound_port {
            if port_num != expected {
                return false;
            }
        }
    }
    true
}

/// Fail-closed DNS-rebinding guard (`Host` header must be present, unique, and exact loopback)
/// plus strict security response headers.
async fn security_headers_and_host_guard(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let mut hosts = req.headers().get_all(header::HOST).iter();
    let host_ok = match (hosts.next(), hosts.next()) {
        (Some(hdr), None) => hdr
            .to_str()
            .map(|v| is_allowed_host(v, state.bound_port))
            .unwrap_or(false),
        _ => false,
    };
    if !host_ok {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": {
                    "code": "FORBIDDEN_HOST",
                    "message": "Invalid or missing Host header (DNS rebinding protection)"
                }
            })),
        )
            .into_response();
    }

    // Reject disallowed Origin headers directly at the HTTP layer (blocks null / cross-origin CSRF)
    for origin in req.headers().get_all(header::ORIGIN) {
        if !is_allowed_origin(origin, state.bound_port) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": {
                        "code": "FORBIDDEN_ORIGIN",
                        "message": "Origin header is not permitted"
                    }
                })),
            )
                .into_response();
        }
    }

    let mut resp = next.run(req).await;
    let hdrs = resp.headers_mut();
    hdrs.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    hdrs.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    hdrs.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    resp
}

fn check_and_record_auth_failure(window: &Arc<Mutex<VecDeque<Instant>>>, failed: bool) -> bool {
    const MAX_FAILS: usize = 12;
    const WINDOW_SECS: u64 = 60;
    let mut guard = window.lock().unwrap();
    let now = Instant::now();
    while let Some(&front) = guard.front() {
        if now.duration_since(front) > Duration::from_secs(WINDOW_SECS) {
            guard.pop_front();
        } else {
            break;
        }
    }
    if guard.len() >= MAX_FAILS {
        return true; // rate-limited
    }
    if failed {
        guard.push_back(now);
    }
    false
}

pub fn build_router(state: AppState) -> Router {
    let bound_port = state.bound_port;
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _req_parts| {
            is_allowed_origin(origin, bound_port)
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            HeaderName::from_static("x-lp-token"),
            HeaderName::from_static("x-dm-token"),
        ]);

    let api_routes = Router::new()
        .route("/api/probe", post(handle_probe))
        .route("/api/downloads", get(handle_list).post(handle_create))
        .route("/api/downloads/batch", post(handle_batch_create))
        .route("/api/downloads/pause-all", post(handle_pause_all))
        .route("/api/downloads/resume-all", post(handle_resume_all))
        .route("/api/downloads/clear-completed", post(handle_clear_completed))
        .route("/api/downloads/:id", get(handle_get).patch(handle_update).delete(handle_delete))
        .route("/api/downloads/:id/pause", post(handle_pause))
        .route("/api/downloads/:id/resume", post(handle_resume))
        .route("/api/downloads/:id/refresh-url", patch(handle_refresh_url))
        .route("/api/capture", post(handle_capture))
        .route("/api/captures/:id/confirm", post(handle_confirm_capture))
        .route("/api/captures/:id/cancel", post(handle_cancel_capture))
        .route("/api/stats", get(handle_stats))
        .route("/api/settings", get(handle_get_settings).put(handle_update_settings))
        .route("/api/settings/speed-limit", post(handle_set_global_speed))
        .route_layer(middleware::from_fn_with_state(state.clone(), auth_middleware));

    Router::new()
        .route("/health", get(handle_health))
        .route("/ws", get(handle_ws))
        .merge(api_routes)
        .layer(cors)
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_headers_and_host_guard,
        ))
        .with_state(state)
}

async fn auth_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if state.disable_auth || req.method() == Method::OPTIONS {
        return next.run(req).await;
    }

    if check_and_record_auth_failure(&state.failed_auth_window, false) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "error": {
                    "code": "RATE_LIMITED",
                    "message": "Too many failed authentication attempts. Retry after 60s."
                }
            })),
        )
            .into_response();
    }

    let token_ok = extract_token_from_headers(req.headers())
        .map(|t| ct_eq(t, &state.auth_token))
        .unwrap_or(false);

    if !token_ok {
        let _ = check_and_record_auth_failure(&state.failed_auth_window, true);
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": {
                    "code": "UNAUTHORIZED",
                    "message": "Invalid or missing X-DM-Token header"
                }
            })),
        )
            .into_response();
    }
    next.run(req).await
}

fn extract_token_from_headers(headers: &HeaderMap) -> Option<&str> {
    if let Some(val) = headers.get("x-lp-token").and_then(|v: &HeaderValue| v.to_str().ok()) {
        return Some(val.trim());
    }
    if let Some(val) = headers.get("x-dm-token").and_then(|v: &HeaderValue| v.to_str().ok()) {
        return Some(val.trim());
    }
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        if let Some(stripped) = auth.strip_prefix("Bearer ") {
            return Some(stripped.trim());
        }
    }
    None
}

async fn handle_health() -> impl IntoResponse {
    Json(json!({
        "status": "ok",
        "engine": "lanepull-engine",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn handle_probe(
    State(state): State<AppState>,
    Json(req): Json<ProbeRequest>,
) -> EngineResult<impl IntoResponse> {
    let result = state.manager.probe(req).await?;
    Ok(Json(result))
}

async fn handle_list(State(state): State<AppState>) -> impl IntoResponse {
    let downloads = state.manager.list_downloads().await;
    let stats = state.manager.compute_stats(0).await;
    Json(json!({
        "downloads": downloads,
        "stats": stats,
    }))
}

async fn handle_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> EngineResult<impl IntoResponse> {
    let task = state.manager.get_download(&id).await?;
    Ok(Json(task))
}

async fn handle_create(
    State(state): State<AppState>,
    Json(req): Json<CreateDownloadRequest>,
) -> EngineResult<impl IntoResponse> {
    let task = state.manager.create_download(req).await?;
    Ok((StatusCode::CREATED, Json(task)))
}

async fn handle_batch_create(
    State(state): State<AppState>,
    Json(req): Json<BatchCreateRequest>,
) -> EngineResult<impl IntoResponse> {
    let tasks = state.manager.batch_create(req).await?;
    Ok((StatusCode::CREATED, Json(json!({ "downloads": tasks }))))
}

async fn handle_capture(
    State(state): State<AppState>,
    Json(req): Json<CaptureRequest>,
) -> EngineResult<Response> {
    match state.manager.capture_from_browser_ex(req).await? {
        CaptureOutcome::Started { task } => Ok((StatusCode::CREATED, Json(task)).into_response()),
        CaptureOutcome::AwaitingConfirmation { prompt } => Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "status": "awaiting_confirmation",
                "filename": prompt.filename,
                "prompt": prompt,
            })),
        )
            .into_response()),
    }
}

async fn handle_confirm_capture(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ConfirmCaptureRequest>,
) -> EngineResult<impl IntoResponse> {
    let task = state.manager.confirm_capture(&id, req).await?;
    Ok((StatusCode::CREATED, Json(task)))
}

async fn handle_cancel_capture(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let removed = state.manager.cancel_capture(&id).await;
    Json(json!({ "cancelled": removed }))
}

async fn handle_pause(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> EngineResult<impl IntoResponse> {
    let task = state.manager.pause(&id).await?;
    Ok(Json(task))
}

async fn handle_resume(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> EngineResult<impl IntoResponse> {
    let task = state.manager.start_or_resume(&id).await?;
    Ok(Json(task))
}

async fn handle_pause_all(State(state): State<AppState>) -> EngineResult<impl IntoResponse> {
    let count = state.manager.pause_all().await?;
    Ok(Json(json!({ "paused": count })))
}

async fn handle_resume_all(State(state): State<AppState>) -> EngineResult<impl IntoResponse> {
    let count = state.manager.resume_all().await?;
    Ok(Json(json!({ "resumed": count })))
}

async fn handle_clear_completed(State(state): State<AppState>) -> EngineResult<impl IntoResponse> {
    let count = state.manager.clear_completed().await?;
    Ok(Json(json!({ "cleared": count })))
}

async fn handle_refresh_url(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<RefreshUrlRequest>,
) -> EngineResult<impl IntoResponse> {
    let task = state.manager.refresh_url(&id, req).await?;
    Ok(Json(task))
}

async fn handle_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateDownloadRequest>,
) -> EngineResult<impl IntoResponse> {
    let task = state.manager.update_download(&id, req).await?;
    Ok(Json(task))
}

async fn handle_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<DeleteQuery>,
) -> EngineResult<impl IntoResponse> {
    state.manager.delete_download(&id, q.delete_file).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn handle_stats(State(state): State<AppState>) -> impl IntoResponse {
    let stats = state.manager.compute_stats(0).await;
    Json(stats)
}

async fn handle_get_settings(State(state): State<AppState>) -> impl IntoResponse {
    let mut settings = state.manager.get_settings().await;
    if settings.proxy.password.is_some() {
        settings.proxy.password = None;
    }
    Json(settings)
}

async fn handle_update_settings(
    State(state): State<AppState>,
    Json(req): Json<AppSettings>,
) -> EngineResult<impl IntoResponse> {
    let updated = state.manager.update_settings(req).await?;
    Ok(Json(updated))
}

async fn handle_set_global_speed(
    State(state): State<AppState>,
    Json(req): Json<GlobalSpeedReq>,
) -> EngineResult<impl IntoResponse> {
    let updated = state
        .manager
        .set_global_speed_limit(req.speed_limit_bps)
        .await?;
    Ok(Json(updated))
}

async fn handle_ws(
    State(state): State<AppState>,
    Query(query): Query<WsAuthQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if let Some(origin) = headers.get(header::ORIGIN) {
        if !is_allowed_origin(origin, state.bound_port) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": { "code": "FORBIDDEN_ORIGIN", "message": "Origin not allowed for WebSocket" } })),
            )
                .into_response();
        }
    }

    if !state.disable_auth {
        if check_and_record_auth_failure(&state.failed_auth_window, false) {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": { "code": "RATE_LIMITED", "message": "Too many failed authentication attempts" } })),
            )
                .into_response();
        }
        let provided = extract_token_from_headers(&headers).or(query.token.as_deref());
        let ok = provided.map(|t| ct_eq(t, &state.auth_token)).unwrap_or(false);
        if !ok {
            let _ = check_and_record_auth_failure(&state.failed_auth_window, true);
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": { "code": "UNAUTHORIZED", "message": "Invalid WebSocket token" } })),
            )
                .into_response();
        }
    }

    ws.on_upgrade(move |socket| ws_session(socket, state))
}

async fn ws_session(socket: WebSocket, state: AppState) {
    let (mut sender, mut receiver) = socket.split();

    // Send initial full snapshot right upon connection
    let downloads = state.manager.list_downloads().await;
    let stats = state.manager.compute_stats(0).await;
    let init_event = WsEvent::Snapshot { downloads, stats };
    if let Ok(text) = serde_json::to_string(&init_event) {
        if sender.send(Message::Text(text)).await.is_err() {
            return;
        }
    }

    let mut rx = state.manager.subscribe();

    loop {
        tokio::select! {
            evt = rx.recv() => {
                match evt {
                    Ok(event) => {
                        if let Ok(text) = serde_json::to_string(&event) {
                            if sender.send(Message::Text(text)).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // Send fresh snapshot to resync UI cleanly
                        let downloads = state.manager.list_downloads().await;
                        let stats = state.manager.compute_stats(0).await;
                        let snap = WsEvent::Snapshot { downloads, stats };
                        if let Ok(text) = serde_json::to_string(&snap) {
                            if sender.send(Message::Text(text)).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = sender.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}
