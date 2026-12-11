use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadStatus {
    Queued,
    Probing,
    Downloading,
    Merging,
    Verifying,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl DownloadStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            DownloadStatus::Queued => "queued",
            DownloadStatus::Probing => "probing",
            DownloadStatus::Downloading => "downloading",
            DownloadStatus::Merging => "merging",
            DownloadStatus::Verifying => "verifying",
            DownloadStatus::Paused => "paused",
            DownloadStatus::Completed => "completed",
            DownloadStatus::Failed => "failed",
            DownloadStatus::Cancelled => "cancelled",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "queued" => DownloadStatus::Queued,
            "probing" => DownloadStatus::Probing,
            "downloading" => DownloadStatus::Downloading,
            "merging" => DownloadStatus::Merging,
            "verifying" => DownloadStatus::Verifying,
            "paused" => DownloadStatus::Paused,
            "completed" => DownloadStatus::Completed,
            "failed" => DownloadStatus::Failed,
            "cancelled" => DownloadStatus::Cancelled,
            _ => DownloadStatus::Paused,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self,
            DownloadStatus::Probing
                | DownloadStatus::Downloading
                | DownloadStatus::Merging
                | DownloadStatus::Verifying
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadKind {
    Http,
    Hls,
}

impl DownloadKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            DownloadKind::Http => "http",
            DownloadKind::Hls => "hls",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "hls" => DownloadKind::Hls,
            _ => DownloadKind::Http,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileCategory {
    Videos,
    Music,
    Documents,
    Archives,
    Programs,
    Images,
    Other,
}

impl FileCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            FileCategory::Videos => "videos",
            FileCategory::Music => "music",
            FileCategory::Documents => "documents",
            FileCategory::Archives => "archives",
            FileCategory::Programs => "programs",
            FileCategory::Images => "images",
            FileCategory::Other => "other",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "videos" => FileCategory::Videos,
            "music" => FileCategory::Music,
            "documents" => FileCategory::Documents,
            "archives" => FileCategory::Archives,
            "programs" => FileCategory::Programs,
            "images" => FileCategory::Images,
            _ => FileCategory::Other,
        }
    }

    pub fn from_filename(filename: &str) -> Self {
        let ext = filename
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "mp4" | "mkv" | "webm" | "avi" | "mov" | "flv" | "wmv" | "m4v" | "ts" | "m3u8"
            | "mpd" => FileCategory::Videos,
            "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "opus" | "wma" => FileCategory::Music,
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "epub"
            | "csv" | "rtf" => FileCategory::Documents,
            "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "zst" | "iso" => {
                FileCategory::Archives
            }
            "exe" | "msi" | "dmg" | "pkg" | "deb" | "rpm" | "appimage" | "apk" | "msix" => {
                FileCategory::Programs
            }
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "avif" => {
                FileCategory::Images
            }
            _ => FileCategory::Other,
        }
    }
}

/// True for `http(s)` URLs whose path ends in a recognizable download extension
/// (including HLS `.m3u8` playlists). Used by the optional clipboard-link prompt.
pub fn is_recognized_download_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let name = parsed.path().rsplit('/').next().unwrap_or("");
    FileCategory::from_filename(name) != FileCategory::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognized_download_urls_include_files_and_hls() {
        for raw in [
            "https://example.com/movie.mp4",
            "http://example.com/live/stream.m3u8?token=1",
            "https://example.com/files/archive.ZIP",
        ] {
            assert!(is_recognized_download_url(raw), "{}", raw);
        }
    }

    #[test]
    fn recognized_download_urls_reject_pages_and_other_schemes() {
        for raw in [
            "https://example.com/",
            "https://example.com/article",
            "https://example.com/download?id=movie.mp4",
            "ftp://example.com/movie.mp4",
            "file:///C:/movie.mp4",
            "not a url",
            "",
        ] {
            assert!(!is_recognized_download_url(raw), "{}", raw);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentStatus {
    Pending,
    Active,
    Completed,
    Failed,
}

impl SegmentStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            SegmentStatus::Pending => "pending",
            SegmentStatus::Active => "active",
            SegmentStatus::Completed => "completed",
            SegmentStatus::Failed => "failed",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "pending" => SegmentStatus::Pending,
            "active" => SegmentStatus::Active,
            "completed" => SegmentStatus::Completed,
            "failed" => SegmentStatus::Failed,
            _ => SegmentStatus::Pending,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentState {
    pub id: u32,
    /// Inclusive byte start offset
    pub start: u64,
    /// Flushed/downloaded byte offset (start <= current <= end when end > 0)
    pub current: u64,
    /// Exclusive byte end offset (0 indicates unknown total length)
    pub end: u64,
    pub status: SegmentStatus,
    pub speed_bps: u64,
    pub worker_id: Option<u32>,
    pub retries: u32,
}

impl SegmentState {
    pub fn downloaded(&self) -> u64 {
        self.current.saturating_sub(self.start)
    }

    pub fn remaining(&self) -> u64 {
        if self.end == 0 {
            0
        } else {
            self.end.saturating_sub(self.current)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadTask {
    pub id: String,
    pub url: String,
    pub final_url: Option<String>,
    pub filename: String,
    pub save_dir: String,
    pub file_path: String,
    pub part_path: String,
    pub category: FileCategory,
    pub kind: DownloadKind,
    pub status: DownloadStatus,
    pub total_size: Option<u64>,
    pub downloaded_bytes: u64,
    pub speed_bps: u64,
    pub eta_seconds: Option<u64>,
    pub accept_ranges: bool,
    pub max_connections: u32,
    pub active_connections: u32,
    pub speed_limit_bps: u64,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_type: Option<String>,
    pub expected_sha256: Option<String>,
    pub actual_sha256: Option<String>,
    pub checksum_verified: Option<bool>,
    #[serde(skip_serializing, default)]
    pub headers: HashMap<String, String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub priority: i32,
    pub retry_count: u32,
    pub error_message: Option<String>,
    pub hls_total_segments: Option<u32>,
    pub hls_completed_segments: Option<u32>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub segments: Vec<SegmentState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HlsVariant {
    pub url: String,
    pub bandwidth: Option<u64>,
    pub resolution: Option<String>,
    pub codecs: Option<String>,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeRequest {
    pub url: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub cookies: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeResult {
    pub url: String,
    pub final_url: String,
    pub filename: String,
    pub category: FileCategory,
    pub kind: DownloadKind,
    pub total_size: Option<u64>,
    pub accept_ranges: bool,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub hls_variants: Vec<HlsVariant>,
    pub hls_segment_count: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateDownloadRequest {
    pub url: String,
    pub filename: Option<String>,
    pub save_dir: Option<String>,
    pub category: Option<FileCategory>,
    pub max_connections: Option<u32>,
    pub speed_limit_bps: Option<u64>,
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub cookies: Option<String>,
    pub priority: Option<i32>,
    #[serde(default = "default_true")]
    pub auto_start: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchCreateRequest {
    pub urls: Vec<String>,
    pub save_dir: Option<String>,
    pub max_connections: Option<u32>,
    pub speed_limit_bps: Option<u64>,
    #[serde(default = "default_true")]
    pub auto_start: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureRequest {
    pub url: String,
    pub filename: Option<String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub cookies: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default = "default_true")]
    pub auto_start: bool,
    /// When `Some(true)` (or `None` when settings.confirm_extension_downloads is enabled),
    /// prompts the native IDM-style confirmation dialog before starting the download.
    #[serde(default)]
    pub confirm: Option<bool>,
}

/// Metadata pushed to the UI for IDM-style download confirmation.
/// Sensitive cookies/headers are intentionally excluded here and kept privately in memory
/// inside `DownloadManager` keyed by `prompt_id`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturePrompt {
    pub prompt_id: String,
    pub url: String,
    pub final_url: Option<String>,
    pub filename: String,
    pub save_dir: String,
    pub category: FileCategory,
    pub kind: DownloadKind,
    pub total_size: Option<u64>,
    pub accept_ranges: bool,
    pub content_type: Option<String>,
    pub max_connections: u32,
    pub hls_variants: Vec<HlsVariant>,
    pub hls_segment_count: Option<u32>,
    pub referer: Option<String>,
    pub has_cookies: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfirmCaptureRequest {
    pub url: Option<String>,
    pub filename: Option<String>,
    pub save_dir: Option<String>,
    pub category: Option<FileCategory>,
    pub max_connections: Option<u32>,
    pub speed_limit_bps: Option<u64>,
    #[serde(default = "default_true")]
    pub auto_start: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CaptureOutcome {
    Started { task: DownloadTask },
    AwaitingConfirmation { prompt: CapturePrompt },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshUrlRequest {
    pub url: String,
    pub headers: Option<HashMap<String, String>>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub cookies: Option<String>,
    #[serde(default = "default_true")]
    pub auto_resume: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateDownloadRequest {
    pub speed_limit_bps: Option<u64>,
    pub max_connections: Option<u32>,
    pub priority: Option<i32>,
    pub expected_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskProgressUpdate {
    pub id: String,
    pub status: DownloadStatus,
    pub downloaded_bytes: u64,
    pub total_size: Option<u64>,
    pub speed_bps: u64,
    pub eta_seconds: Option<u64>,
    pub active_connections: u32,
    pub segments: Vec<SegmentState>,
    pub hls_completed_segments: Option<u32>,
    pub hls_total_segments: Option<u32>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineStats {
    pub global_speed_bps: u64,
    pub active_downloads: usize,
    pub queued_downloads: usize,
    pub completed_downloads: usize,
    pub total_downloads: usize,
    pub global_speed_limit_bps: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsEvent {
    Snapshot {
        downloads: Vec<DownloadTask>,
        stats: EngineStats,
    },
    TaskUpdated {
        task: DownloadTask,
    },
    ProgressBatch {
        updates: Vec<TaskProgressUpdate>,
        stats: EngineStats,
    },
    TaskRemoved {
        id: String,
    },
    StatsUpdated {
        stats: EngineStats,
    },
    Notification {
        level: String,
        title: String,
        message: String,
        task_id: Option<String>,
    },
    CapturePrompt {
        prompt: CapturePrompt,
    },
}
