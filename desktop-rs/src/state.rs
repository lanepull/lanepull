use dmanager_engine::config::AppSettings;
use dmanager_engine::models::{DownloadStatus, DownloadTask, EngineStats, FileCategory};
use std::collections::{HashMap, VecDeque};
use std::time::Instant;

pub const SPEED_HISTORY_LEN: usize = 48;

pub const SPEED_PRESETS: &[(&str, u64)] = &[
    ("Unlimited", 0),
    ("512 KB/s", 512 * 1024),
    ("2 MB/s", 2 * 1024 * 1024),
    ("5 MB/s", 5 * 1024 * 1024),
    ("10 MB/s", 10 * 1024 * 1024),
    ("25 MB/s", 25 * 1024 * 1024),
    ("50 MB/s", 50 * 1024 * 1024),
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StatusFilter {
    All,
    Active,
    Queued,
    Completed,
    Paused,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Error,
}

pub struct Toast {
    pub level: ToastLevel,
    pub title: String,
    pub message: String,
    pub created_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HitAction {
    StatusFilter(StatusFilter),
    CategoryFilter(FileCategory),
    AddDownload,
    ResumeAll,
    PauseAll,
    ClearDone,
    SpeedMenu,
    ToggleTheme,
    OpenSettings,
    OpenExtensionSettings,
    FocusSearch,
    ClearSearch,
    ResetFilters,
    ScrollTo(i32),
    SelectTask(String),
    PauseTask(String),
    ResumeTask(String),
    RefreshTask(String),
    OpenFile(String),
    ShowFolder(String),
    DeleteTask(String, bool),
    CopyText(String, String),
    CloseInspector,
    SetTaskLimit(String),
    DismissToast(usize),
}

#[derive(Clone, Debug)]
pub struct HitBox {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub action: HitAction,
}

impl HitBox {
    #[inline]
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

pub enum UiMessage {
    DownloadCreated(Result<DownloadTask, String>),
    BatchCreated(Result<usize, String>),
    RefreshFinished(Result<DownloadTask, String>),
    SettingsSaved(Result<AppSettings, String>),
}

pub struct UiState {
    pub theme: ThemeMode,
    pub downloads: Vec<DownloadTask>,
    pub stats: EngineStats,
    pub settings: AppSettings,
    pub rpc_endpoint: String,
    pub auth_token: String,

    pub status_filter: StatusFilter,
    pub category_filter: Option<FileCategory>,
    pub search: String,
    pub search_focused: bool,
    pub selected_id: Option<String>,
    pub scroll_y: i32,
    pub max_scroll_y: i32,
    pub hover_x: i32,
    pub hover_y: i32,

    pub global_speed_history: VecDeque<u64>,
    pub task_speed_histories: HashMap<String, VecDeque<u64>>,
    pub hitboxes: Vec<HitBox>,
    pub filtered_scratch: Vec<usize>,
    pub toasts: Vec<Toast>,
}

impl UiState {
    pub fn new(
        downloads: Vec<DownloadTask>,
        stats: EngineStats,
        settings: AppSettings,
        rpc_endpoint: String,
        auth_token: String,
    ) -> Self {
        Self {
            theme: ThemeMode::Dark,
            downloads,
            stats,
            settings,
            rpc_endpoint,
            auth_token,
            status_filter: StatusFilter::All,
            category_filter: None,
            search: String::new(),
            search_focused: false,
            selected_id: None,
            scroll_y: 0,
            max_scroll_y: 0,
            hover_x: -1,
            hover_y: -1,
            global_speed_history: VecDeque::from(vec![0; SPEED_HISTORY_LEN]),
            task_speed_histories: HashMap::new(),
            hitboxes: Vec::with_capacity(64),
            filtered_scratch: Vec::with_capacity(32),
            toasts: Vec::new(),
        }
    }

    pub fn push_toast(&mut self, level: ToastLevel, title: impl Into<String>, msg: impl Into<String>) {
        self.toasts.push(Toast {
            level,
            title: title.into(),
            message: msg.into(),
            created_at: Instant::now(),
        });
        if self.toasts.len() > 3 {
            self.toasts.remove(0);
        }
    }

    /// Populates `self.filtered_scratch` with matching indices in `self.downloads`
    /// using zero heap allocations per frame.
    pub fn compute_filtered_indices(&mut self) {
        self.filtered_scratch.clear();
        let q = self.search.trim().as_bytes();
        for (idx, d) in self.downloads.iter().enumerate() {
            if let Some(cat) = self.category_filter {
                if d.category != cat {
                    continue;
                }
            }
            match self.status_filter {
                StatusFilter::All => {}
                StatusFilter::Active => {
                    if !d.status.is_active() {
                        continue;
                    }
                }
                StatusFilter::Queued => {
                    if d.status != DownloadStatus::Queued {
                        continue;
                    }
                }
                StatusFilter::Completed => {
                    if d.status != DownloadStatus::Completed {
                        continue;
                    }
                }
                StatusFilter::Paused => {
                    if d.status != DownloadStatus::Paused {
                        continue;
                    }
                }
                StatusFilter::Failed => {
                    if d.status != DownloadStatus::Failed {
                        continue;
                    }
                }
            }
            if !q.is_empty() {
                let hit = contains_ascii_ci(d.filename.as_bytes(), q)
                    || contains_ascii_ci(d.url.as_bytes(), q)
                    || contains_ascii_ci(d.category.as_str().as_bytes(), q);
                if !hit {
                    continue;
                }
            }
            self.filtered_scratch.push(idx);
        }
    }
}

#[inline]
fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

pub fn category_label(cat: FileCategory) -> &'static str {
    match cat {
        FileCategory::Videos => "Videos & Streams",
        FileCategory::Music => "Audio & Music",
        FileCategory::Archives => "Archives",
        FileCategory::Programs => "Programs",
        FileCategory::Documents => "Documents",
        FileCategory::Images => "Images",
        FileCategory::Other => "Other Files",
    }
}
