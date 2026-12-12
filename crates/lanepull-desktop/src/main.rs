#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod dialogs;
mod format;
mod gdi;
mod state;

use dialogs::{
    apply_dark_titlebar, copy_to_clipboard, read_clipboard_http_url, show_add_download_dialog,
    show_confirm_capture_dialog, show_refresh_url_dialog, show_settings_dialog,
    show_shortcuts_dialog, show_speed_limit_dialog, AddDialogResult,
};
use lanepull_core::config::EngineConfig;
use lanepull_core::db::Database;
use lanepull_core::manager::DownloadManager;
use lanepull_core::models::{
    is_recognized_download_url, CapturePrompt, DownloadStatus, UpdateDownloadRequest, WsEvent,
};
use lanepull_core::security::{apply_process_mitigations, trim_process_working_set};
use lanepull_core::server::{build_router, AppState};
use format::format_speed;
use gdi::{compute_search_rect, paint_main_window, sc, to_wide, FontSet, Palette};
use state::{
    HitAction, StatusFilter, ThemeMode, ToastLevel, UiMessage, UiState, SPEED_HISTORY_LEN,
    SPEED_PRESETS,
};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT,
    WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
};
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL,
    VK_DELETE, VK_DOWN, VK_ESCAPE, VK_F1, VK_MENU, VK_UP,
};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO,
    NIIF_NOSOUND, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const MAIN_CLASS_NAME: &str = "LanepullPureWin32MainClass";
const SINGLE_INSTANCE_MUTEX: &str = "Local\\Lanepull_SingleInstance_Mutex_v1";
const ID_SEARCH_EDIT: u16 = 9001;

const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_APP_ENGINE_EVENT: u32 = WM_APP + 1;
const WM_APP_UI_MSG: u32 = WM_APP + 2;
const WM_APP_TRAY: u32 = WM_APP + 3;
const WM_APP_SHOW_MAIN: u32 = WM_APP + 4;
const WM_APP_PROCESS_PROMPT: u32 = WM_APP + 5;

const TIMER_TOAST: usize = 1;
const TIMER_STARTUP_TRIM: usize = 2;

const TRAY_ICON_UID: u32 = 1001;
const TRAY_CMD_OPEN: u32 = 4001;
const TRAY_CMD_ADD: u32 = 4002;
const TRAY_CMD_RESUME_ALL: u32 = 4003;
const TRAY_CMD_PAUSE_ALL: u32 = 4004;
const TRAY_CMD_QUIT: u32 = 4005;

const SPEED_CMD_BASE: u32 = 5000;

struct AppHost {
    rt: Arc<tokio::runtime::Runtime>,
    manager: Arc<DownloadManager>,
    state: UiState,
    fonts: FontSet,
    search_hwnd: HWND,
    search_bg_brush: HBRUSH,
    hicon: HICON,
    cursor_hand: HCURSOR,
    event_queue: Arc<Mutex<Vec<WsEvent>>>,
    ui_msg_queue: Arc<Mutex<Vec<UiMessage>>>,
    window_alive: Arc<AtomicBool>,
    pending_prompts: VecDeque<CapturePrompt>,
    clipboard_listening: bool,
    clipboard_prompt_open: bool,
    last_clipboard_url: Option<String>,
    modal_open: bool,
    last_hover_idx: Option<usize>,
    tracking_mouse: bool,
    toast_timer_active: bool,
    tray_added: bool,
    shown_tray_hint: bool,
    hidden_to_tray: bool,
    syncing_search: bool,
    taskbar_created_msg: u32,
    wheel_accum: i32,
    last_tray_tip_at: Instant,
    last_tray_tip: String,
}

impl AppHost {
    fn rebuild_search_brush(&mut self) {
        unsafe {
            if !self.search_bg_brush.is_null() {
                DeleteObject(self.search_bg_brush as _);
            }
            let p = Palette::for_mode(self.state.theme);
            self.search_bg_brush = CreateSolidBrush(p.bg_input);
        }
    }

    fn position_search_edit(&self, hwnd: HWND) {
        if self.search_hwnd.is_null() {
            return;
        }
        let mut rc: RECT = unsafe { core::mem::zeroed() };
        unsafe {
            GetClientRect(hwnd, &mut rc);
        }
        let w = rc.right - rc.left;
        if w <= 0 {
            return;
        }
        let dpi = self.fonts.dpi;
        let (l, t, r, b) = compute_search_rect(w, dpi);
        let pad_l = sc(24, dpi);
        let pad_r = if self.state.search.is_empty() {
            sc(6, dpi)
        } else {
            sc(24, dpi)
        };
        let pad_y = sc(6, dpi);
        unsafe {
            MoveWindow(
                self.search_hwnd,
                l + pad_l,
                t + pad_y,
                (r - l - pad_l - pad_r).max(16),
                (b - t - pad_y * 2).max(14),
                1,
            );
        }
    }

    fn clear_search_text(&mut self, hwnd: HWND) {
        self.state.search.clear();
        self.state.search_focused = false;
        self.state.scroll_y = 0;
        self.syncing_search = true;
        let empty = to_wide("");
        unsafe {
            SetWindowTextW(self.search_hwnd, empty.as_ptr());
            ShowWindow(self.search_hwnd, SW_HIDE);
            SetFocus(hwnd);
        }
        self.syncing_search = false;
        self.position_search_edit(hwnd);
        self.invalidate(hwnd);
    }

    fn set_clipboard_listening(&mut self, hwnd: HWND, enabled: bool) {
        if self.clipboard_listening == enabled {
            return;
        }
        unsafe {
            if enabled {
                if AddClipboardFormatListener(hwnd) != 0 {
                    self.clipboard_listening = true;
                }
            } else {
                RemoveClipboardFormatListener(hwnd);
                self.clipboard_listening = false;
            }
        }
    }

    fn sync_clipboard_listener(&mut self, hwnd: HWND) {
        let enabled = self.state.settings.clipboard_monitor;
        self.set_clipboard_listening(hwnd, enabled);
    }

    fn take_clipboard_download_url(&mut self, hwnd: HWND) -> Option<String> {
        if !self.clipboard_listening || self.modal_open || self.clipboard_prompt_open {
            return None;
        }
        let url = read_clipboard_http_url(hwnd)?;
        if !is_recognized_download_url(&url) {
            return None;
        }
        if self.last_clipboard_url.as_deref() == Some(url.as_str()) {
            return None;
        }
        self.last_clipboard_url = Some(url.clone());
        Some(url)
    }

    fn ensure_toast_timer(&mut self, hwnd: HWND) {
        if !self.state.toasts.is_empty() && !self.toast_timer_active {
            unsafe {
                SetTimer(hwnd, TIMER_TOAST, 500, None);
            }
            self.toast_timer_active = true;
        } else if self.state.toasts.is_empty() && self.toast_timer_active {
            unsafe {
                KillTimer(hwnd, TIMER_TOAST);
            }
            self.toast_timer_active = false;
        }
    }

    fn push_toast(&mut self, hwnd: HWND, level: ToastLevel, title: &str, msg: &str) {
        self.state.push_toast(level, title, msg);
        self.ensure_toast_timer(hwnd);
        self.invalidate(hwnd);
    }

    fn invalidate(&self, hwnd: HWND) {
        if !self.hidden_to_tray {
            unsafe {
                InvalidateRect(hwnd, core::ptr::null(), 0);
            }
        }
    }

    fn hide_to_tray(&mut self, hwnd: HWND) {
        self.add_tray_icon(hwnd);
        self.hidden_to_tray = true;
        unsafe {
            ShowWindow(hwnd, SW_HIDE);
        }
        if !self.shown_tray_hint {
            self.shown_tray_hint = true;
            self.show_tray_balloon(
                hwnd,
                "Lanepull is in System Tray",
                "Running in Show hidden icons (^). Browser downloads & confirm popup stay active.",
            );
        }
        // Stop toast timer & prune transient caches so standby stays ~0.6 MB RAM & 0.0% CPU!
        self.state.toasts.clear();
        self.ensure_toast_timer(hwnd);
        self.state.task_speed_histories.retain(|id, _| {
            self.state
                .downloads
                .iter()
                .any(|d| &d.id == id && d.status.is_active())
        });
        self.state.hitboxes.clear();
        self.state.hitboxes.shrink_to_fit();
        self.update_tray_tooltip(hwnd);
        trim_process_working_set();
    }

    fn show_tray_balloon(&self, hwnd: HWND, title: &str, body: &str) {
        if !self.tray_added {
            return;
        }
        unsafe {
            let mut nid: NOTIFYICONDATAW = core::mem::zeroed();
            nid.cbSize = core::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = TRAY_ICON_UID;
            nid.uFlags = NIF_INFO;
            nid.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
            for (i, ch) in title.encode_utf16().take(63).enumerate() {
                nid.szInfoTitle[i] = ch;
            }
            for (i, ch) in body.encode_utf16().take(255).enumerate() {
                nid.szInfo[i] = ch;
            }
            Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    fn update_tray_tooltip(&mut self, hwnd: HWND) {
        if !self.tray_added {
            return;
        }
        let next_tip = if self.state.stats.active_downloads > 0 {
            format!(
                "Lanepull — {} active · {}",
                self.state.stats.active_downloads,
                format_speed(self.state.stats.global_speed_bps)
            )
        } else {
            "Lanepull — Ready (Click to Open)".to_string()
        };
        if next_tip == self.last_tray_tip {
            return;
        }
        if self.state.stats.active_downloads > 0
            && self.last_tray_tip_at.elapsed() < Duration::from_secs(1)
        {
            return;
        }
        self.last_tray_tip_at = Instant::now();
        self.last_tray_tip = next_tip.clone();
        unsafe {
            let mut nid: NOTIFYICONDATAW = core::mem::zeroed();
            nid.cbSize = core::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = TRAY_ICON_UID;
            nid.uFlags = NIF_TIP;
            for (i, ch) in next_tip.encode_utf16().take(127).enumerate() {
                nid.szTip[i] = ch;
            }
            Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    fn restore_from_tray(&mut self, hwnd: HWND) {
        self.hidden_to_tray = false;
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            // Only SW_RESTORE if minimized — preserves previously maximized window state!
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
            InvalidateRect(hwnd, core::ptr::null(), 0);
        }
    }

    fn drain_engine_events(&mut self, hwnd: HWND) {
        let drained = {
            let mut q = self.event_queue.lock().unwrap();
            if q.is_empty() {
                return;
            }
            std::mem::take(&mut *q)
        };
        for ev in drained {
            match ev {
                WsEvent::Snapshot { downloads, stats } => {
                    self.state.downloads = downloads;
                    self.state.stats = stats;
                }
                WsEvent::TaskUpdated { task } => {
                    if let Some(slot) = self.state.downloads.iter_mut().find(|d| d.id == task.id) {
                        *slot = task;
                    } else {
                        self.state.downloads.insert(0, task);
                    }
                    self.recompute_counts();
                }
                WsEvent::ProgressBatch { updates, stats } => {
                    for u in updates {
                        if let Some(d) = self.state.downloads.iter_mut().find(|x| x.id == u.id) {
                            d.status = u.status;
                            d.downloaded_bytes = u.downloaded_bytes;
                            if u.total_size.is_some() {
                                d.total_size = u.total_size;
                            }
                            d.speed_bps = u.speed_bps;
                            d.eta_seconds = u.eta_seconds;
                            d.active_connections = u.active_connections;
                            d.segments = u.segments;
                            if u.hls_completed_segments.is_some() {
                                d.hls_completed_segments = u.hls_completed_segments;
                            }
                            if u.hls_total_segments.is_some() {
                                d.hls_total_segments = u.hls_total_segments;
                            }
                            if u.error_message.is_some() {
                                d.error_message = u.error_message;
                            }
                        }
                        let hist = self
                            .state
                            .task_speed_histories
                            .entry(u.id)
                            .or_insert_with(|| VecDeque::from(vec![0; SPEED_HISTORY_LEN]));
                        if hist.len() >= SPEED_HISTORY_LEN {
                            hist.pop_front();
                        }
                        hist.push_back(u.speed_bps);
                    }
                    if self.state.global_speed_history.len() >= SPEED_HISTORY_LEN {
                        self.state.global_speed_history.pop_front();
                    }
                    self.state.global_speed_history.push_back(stats.global_speed_bps);
                    self.state.stats = stats;
                }
                WsEvent::TaskRemoved { id } => {
                    self.state.downloads.retain(|d| d.id != id);
                    self.state.task_speed_histories.remove(&id);
                    if self.state.selected_id.as_deref() == Some(id.as_str()) {
                        self.state.selected_id = None;
                    }
                    self.recompute_counts();
                }
                WsEvent::StatsUpdated { stats } => {
                    self.state.stats = stats;
                }
                WsEvent::Notification {
                    level,
                    title,
                    message,
                    ..
                } => {
                    if !self.hidden_to_tray {
                        let lvl = match level.as_str() {
                            "success" => ToastLevel::Success,
                            "error" => ToastLevel::Error,
                            _ => ToastLevel::Info,
                        };
                        self.state.push_toast(lvl, title, message);
                        self.ensure_toast_timer(hwnd);
                    }
                }
                WsEvent::CapturePrompt { prompt } => {
                    self.pending_prompts.push_back(prompt);
                    unsafe {
                        PostMessageW(hwnd, WM_APP_PROCESS_PROMPT, 0, 0);
                    }
                }
            }
        }
        self.update_tray_tooltip(hwnd);
        self.invalidate(hwnd);
    }

    fn drain_ui_messages(&mut self, hwnd: HWND) {
        let drained = {
            let mut q = self.ui_msg_queue.lock().unwrap();
            if q.is_empty() {
                return;
            }
            std::mem::take(&mut *q)
        };
        for msg in drained {
            match msg {
                UiMessage::DownloadCreated(res) => match res {
                    Ok(task) => {
                        if !self.hidden_to_tray {
                            self.push_toast(
                                hwnd,
                                ToastLevel::Success,
                                "Download Added",
                                &task.filename,
                            );
                        }
                    }
                    Err(err) => {
                        self.push_toast(hwnd, ToastLevel::Error, "Add Download Failed", &err);
                    }
                },
                UiMessage::BatchCreated(res) => match res {
                    Ok(n) => {
                        self.push_toast(
                            hwnd,
                            ToastLevel::Success,
                            "Batch Queued",
                            &format!("Queued {} downloads", n),
                        );
                    }
                    Err(err) => {
                        self.push_toast(hwnd, ToastLevel::Error, "Batch Failed", &err);
                    }
                },
                UiMessage::RefreshFinished(res) => match res {
                    Ok(task) => {
                        self.push_toast(
                            hwnd,
                            ToastLevel::Success,
                            "Link Refreshed",
                            &format!("Resumed {}", task.filename),
                        );
                    }
                    Err(err) => {
                        self.push_toast(hwnd, ToastLevel::Error, "Refresh Failed", &err);
                    }
                },
                UiMessage::SettingsSaved(res) => match res {
                    Ok(s) => {
                        let was_monitoring = self.state.settings.clipboard_monitor;
                        self.state.settings = s;
                        if was_monitoring != self.state.settings.clipboard_monitor {
                            self.last_clipboard_url = None;
                        }
                        self.sync_clipboard_listener(hwnd);
                        self.push_toast(
                            hwnd,
                            ToastLevel::Success,
                            "Settings Saved",
                            "Preferences saved",
                        );
                    }
                    Err(err) => {
                        self.push_toast(hwnd, ToastLevel::Error, "Settings Error", &err);
                    }
                },
            }
        }
        self.invalidate(hwnd);
    }

    fn recompute_counts(&mut self) {
        let mut active = 0usize;
        let mut queued = 0usize;
        let mut completed = 0usize;
        for d in &self.state.downloads {
            if d.status.is_active() {
                active += 1;
            } else if d.status == DownloadStatus::Queued {
                queued += 1;
            } else if d.status == DownloadStatus::Completed {
                completed += 1;
            }
        }
        self.state.stats.active_downloads = active;
        self.state.stats.queued_downloads = queued;
        self.state.stats.completed_downloads = completed;
        self.state.stats.total_downloads = self.state.downloads.len();
    }

    fn add_tray_icon(&mut self, hwnd: HWND) {
        if self.tray_added {
            return;
        }
        unsafe {
            let mut nid: NOTIFYICONDATAW = core::mem::zeroed();
            nid.cbSize = core::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = TRAY_ICON_UID;
            nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            nid.uCallbackMessage = WM_APP_TRAY;
            nid.hIcon = self.hicon;
            let tip = "Lanepull — Ready (Click to Open)";
            for (i, ch) in tip.encode_utf16().take(127).enumerate() {
                nid.szTip[i] = ch;
            }
            if Shell_NotifyIconW(NIM_ADD, &nid) != 0 {
                self.tray_added = true;
                self.last_tray_tip = tip.to_string();
            }
        }
    }

    fn remove_tray_icon(&mut self, hwnd: HWND) {
        if !self.tray_added {
            return;
        }
        unsafe {
            let mut nid: NOTIFYICONDATAW = core::mem::zeroed();
            nid.cbSize = core::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = TRAY_ICON_UID;
            Shell_NotifyIconW(NIM_DELETE, &nid);
        }
        self.tray_added = false;
    }

    fn step_selection(&mut self, hwnd: HWND, delta: isize) {
        self.state.compute_filtered_indices();
        let n = self.state.filtered_scratch.len();
        if n == 0 {
            return;
        }
        let cur_pos = self.state.selected_id.as_deref().and_then(|sel| {
            self.state
                .filtered_scratch
                .iter()
                .position(|&idx| self.state.downloads[idx].id == sel)
        });
        let next_pos = match cur_pos {
            Some(pos) => ((pos as isize + delta).clamp(0, (n - 1) as isize)) as usize,
            None => 0,
        };
        let dl_idx = self.state.filtered_scratch[next_pos];
        self.state.selected_id = Some(self.state.downloads[dl_idx].id.clone());
        let stride = sc(74, self.fonts.dpi);
        let item_y = (next_pos as i32) * stride;
        if item_y < self.state.scroll_y {
            self.state.scroll_y = item_y;
        } else {
            let mut rc: RECT = unsafe { core::mem::zeroed() };
            unsafe { GetClientRect(hwnd, &mut rc); }
            let vp_h = (rc.bottom - rc.top - sc(44, self.fonts.dpi)).max(stride);
            if item_y + stride > self.state.scroll_y + vp_h {
                self.state.scroll_y = (item_y + stride - vp_h).clamp(0, self.state.max_scroll_y);
            }
        }
        self.invalidate(hwnd);
    }
}

impl Drop for AppHost {
    fn drop(&mut self) {
        self.fonts.destroy();
        unsafe {
            if !self.search_bg_brush.is_null() {
                DeleteObject(self.search_bg_brush as _);
            }
            if !self.hicon.is_null() {
                DestroyIcon(self.hicon);
            }
        }
    }
}

/// Dispatches UI actions while releasing `RefCell<AppHost>` borrow before ANY nested modal loop,
/// `TrackPopupMenu`, or `DestroyWindow` call (guarantees 100% sound Rust with zero aliasing UB!).
fn dispatch_action(cell: &RefCell<AppHost>, hwnd: HWND, action: HitAction) {
    match action {
        HitAction::StatusFilter(f) => {
            let mut host = cell.borrow_mut();
            host.state.status_filter = f;
            host.state.category_filter = None;
            host.state.scroll_y = 0;
            host.invalidate(hwnd);
        }
        HitAction::CategoryFilter(c) => {
            let mut host = cell.borrow_mut();
            if host.state.category_filter == Some(c) {
                host.state.category_filter = None;
            } else {
                host.state.category_filter = Some(c);
                host.state.status_filter = StatusFilter::All;
            }
            host.state.scroll_y = 0;
            host.invalidate(hwnd);
        }
        HitAction::ResetFilters => {
            let mut host = cell.borrow_mut();
            host.state.status_filter = StatusFilter::All;
            host.state.category_filter = None;
            host.clear_search_text(hwnd);
        }
        HitAction::ClearSearch => {
            cell.borrow_mut().clear_search_text(hwnd);
        }
        HitAction::ScrollTo(y) => {
            let mut host = cell.borrow_mut();
            host.state.scroll_y = y.clamp(0, host.state.max_scroll_y);
            host.invalidate(hwnd);
        }
        HitAction::DismissToast(idx) => {
            let mut host = cell.borrow_mut();
            if idx < host.state.toasts.len() {
                host.state.toasts.remove(idx);
                host.ensure_toast_timer(hwnd);
                host.invalidate(hwnd);
            }
        }
        HitAction::FocusSearch => {
            let mut host = cell.borrow_mut();
            host.state.search_focused = true;
            let sh = host.search_hwnd;
            host.position_search_edit(hwnd);
            host.invalidate(hwnd);
            drop(host);
            unsafe {
                ShowWindow(sh, SW_SHOW);
                SetFocus(sh);
            }
        }
        HitAction::ToggleTheme => {
            let mut host = cell.borrow_mut();
            host.state.theme = match host.state.theme {
                ThemeMode::Dark => ThemeMode::Light,
                ThemeMode::Light => ThemeMode::Dark,
            };
            let dark = host.state.theme == ThemeMode::Dark;
            let sh = host.search_hwnd;
            host.rebuild_search_brush();
            host.invalidate(hwnd);
            drop(host);
            apply_dark_titlebar(hwnd, dark);
            unsafe {
                InvalidateRect(sh, core::ptr::null(), 1);
            }
        }
        HitAction::AddDownload => run_add_dialog(cell, hwnd),
        HitAction::OpenSettings => run_settings_dialog(cell, hwnd, false),
        HitAction::OpenExtensionSettings => run_settings_dialog(cell, hwnd, true),
        HitAction::SpeedMenu => run_speed_popup(cell, hwnd),
        HitAction::ResumeAll => {
            let mut host = cell.borrow_mut();
            let mgr = host.manager.clone();
            host.rt.spawn(async move {
                let _ = mgr.resume_all().await;
            });
            host.push_toast(hwnd, ToastLevel::Info, "Queue Resumed", "Starting paused downloads");
        }
        HitAction::PauseAll => {
            let mut host = cell.borrow_mut();
            let mgr = host.manager.clone();
            host.rt.spawn(async move {
                let _ = mgr.pause_all().await;
            });
            host.push_toast(hwnd, ToastLevel::Info, "Queue Paused", "All active transfers paused");
        }
        HitAction::ClearDone => {
            let mut host = cell.borrow_mut();
            let mgr = host.manager.clone();
            host.rt.spawn(async move {
                let _ = mgr.clear_completed().await;
            });
            host.push_toast(
                hwnd,
                ToastLevel::Info,
                "Cleared Completed",
                "Removed completed items from list (files kept on disk)",
            );
        }
        HitAction::SelectTask(id) => {
            let mut host = cell.borrow_mut();
            if host.state.selected_id.as_deref() == Some(id.as_str()) {
                host.state.selected_id = None;
            } else {
                host.state.selected_id = Some(id);
            }
            host.invalidate(hwnd);
        }
        HitAction::CloseInspector => {
            let mut host = cell.borrow_mut();
            host.state.selected_id = None;
            host.invalidate(hwnd);
        }
        HitAction::PauseTask(id) => {
            let host = cell.borrow();
            let mgr = host.manager.clone();
            host.rt.spawn(async move {
                let _ = mgr.pause(&id).await;
            });
        }
        HitAction::ResumeTask(id) => {
            let host = cell.borrow();
            let mgr = host.manager.clone();
            host.rt.spawn(async move {
                let _ = mgr.start_or_resume(&id).await;
            });
        }
        HitAction::RefreshTask(id) => {
            let (theme, dpi, fname, cur_url) = {
                let mut host = cell.borrow_mut();
                if host.modal_open {
                    return;
                }
                let Some((fname, cur_url)) = host
                    .state
                    .downloads
                    .iter()
                    .find(|d| d.id == id)
                    .map(|t| (t.filename.clone(), t.url.clone()))
                else {
                    return;
                };
                host.modal_open = true;
                (host.state.theme, host.fonts.dpi, fname, cur_url)
            };
            let maybe = show_refresh_url_dialog(hwnd, theme, dpi, &fname, &cur_url);
            let mut host = cell.borrow_mut();
            host.modal_open = false;
            if let Some(req) = maybe {
                let mgr = host.manager.clone();
                let queue = host.ui_msg_queue.clone();
                let alive = host.window_alive.clone();
                let hwnd_num = hwnd as usize;
                host.rt.spawn(async move {
                    let r = mgr.refresh_url(&id, req).await.map_err(|e| e.to_string());
                    queue.lock().unwrap().push(UiMessage::RefreshFinished(r));
                    if alive.load(Ordering::Acquire) {
                        unsafe { PostMessageW(hwnd_num as HWND, WM_APP_UI_MSG, 0, 0); }
                    }
                });
            }
        }
        HitAction::SetTaskLimit(id) => {
            let (theme, dpi, fname, cur_bps) = {
                let mut host = cell.borrow_mut();
                if host.modal_open {
                    return;
                }
                let Some((fname, cur_bps)) = host
                    .state
                    .downloads
                    .iter()
                    .find(|d| d.id == id)
                    .map(|t| (t.filename.clone(), t.speed_limit_bps))
                else {
                    return;
                };
                host.modal_open = true;
                (host.state.theme, host.fonts.dpi, fname, cur_bps)
            };
            let maybe = show_speed_limit_dialog(hwnd, theme, dpi, &fname, cur_bps);
            let mut host = cell.borrow_mut();
            host.modal_open = false;
            if let Some(bps) = maybe {
                let mgr = host.manager.clone();
                host.rt.spawn(async move {
                    let _ = mgr
                        .update_download(
                            &id,
                            UpdateDownloadRequest {
                                speed_limit_bps: Some(bps),
                                max_connections: None,
                                priority: None,
                                expected_sha256: None,
                            },
                        )
                        .await;
                });
                let label = if bps == 0 {
                    "Unlimited".to_string()
                } else {
                    format_speed(bps)
                };
                host.push_toast(
                    hwnd,
                    ToastLevel::Success,
                    "Per-File Speed Cap",
                    &format!("{} capped to {}", fname, label),
                );
            }
        }
        HitAction::OpenFile(path) => {
            if let Err(err) = open_local_file_safe(hwnd, &path) {
                cell.borrow_mut()
                    .push_toast(hwnd, ToastLevel::Error, "Cannot Open File", &err);
            }
        }
        HitAction::ShowFolder(path) => {
            if let Err(err) = reveal_in_folder_safe(&path) {
                cell.borrow_mut()
                    .push_toast(hwnd, ToastLevel::Error, "Cannot Show Folder", &err);
            }
        }
        HitAction::DeleteTask(id, delete_file) => {
            let mut host = cell.borrow_mut();
            let mgr = host.manager.clone();
            host.rt.spawn(async move {
                let _ = mgr.delete_download(&id, delete_file).await;
            });
            host.push_toast(
                hwnd,
                ToastLevel::Info,
                "Removed Transfer",
                "Removed from list (file preserved on disk)",
            );
        }
        HitAction::CopyText(text, label) => {
            cell.borrow_mut().last_clipboard_url = Some(text.trim().to_string());
            if copy_to_clipboard(hwnd, &text) {
                cell.borrow_mut().push_toast(
                    hwnd,
                    ToastLevel::Success,
                    "Copied to Clipboard",
                    &format!("Copied {}", label),
                );
            }
        }
    }
}

const CLIPBOARD_URL_PREVIEW_LEN: usize = 140;

fn clipboard_url_preview(url: &str) -> String {
    let max_chars = CLIPBOARD_URL_PREVIEW_LEN - 3;
    if url.chars().count() <= max_chars {
        return url.to_string();
    }
    let mut preview: String = url.chars().take(max_chars).collect();
    preview.push_str("...");
    preview
}

fn offer_clipboard_download(cell: &RefCell<AppHost>, hwnd: HWND, url: &str) {
    let hidden = {
        let mut host = cell.borrow_mut();
        if host.modal_open || host.clipboard_prompt_open {
            return;
        }
        host.clipboard_prompt_open = true;
        host.hidden_to_tray
    };
    let text = to_wide(&format!(
        "Download link detected in your clipboard:\n{}\n\nOpen the Add Download dialog?",
        clipboard_url_preview(url)
    ));
    let caption = to_wide("Lanepull — Clipboard Link");
    let owner = if hidden { core::ptr::null_mut() } else { hwnd };
    let answer = unsafe {
        MessageBoxW(
            owner,
            text.as_ptr(),
            caption.as_ptr(),
            MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND,
        )
    };
    {
        let mut host = cell.borrow_mut();
        host.clipboard_prompt_open = false;
        if answer == IDYES && host.hidden_to_tray {
            host.restore_from_tray(hwnd);
        }
    }
    if answer == IDYES {
        run_add_dialog(cell, hwnd);
    }
}

fn run_add_dialog(cell: &RefCell<AppHost>, hwnd: HWND) {
    let (rt, mgr, theme, dpi, settings) = {
        let mut host = cell.borrow_mut();
        if host.modal_open {
            return;
        }
        host.modal_open = true;
        (
            host.rt.clone(),
            host.manager.clone(),
            host.state.theme,
            host.fonts.dpi,
            host.state.settings.clone(),
        )
    };
    let outcome = show_add_download_dialog(hwnd, &rt, &mgr, theme, dpi, &settings);
    let mut host = cell.borrow_mut();
    host.modal_open = false;
    let Some(res) = outcome else {
        return;
    };
    let queue = host.ui_msg_queue.clone();
    let alive = host.window_alive.clone();
    let hwnd_num = hwnd as usize;
    match res {
        AddDialogResult::Single(req) => {
            host.push_toast(hwnd, ToastLevel::Info, "Starting Download", &req.url);
            rt.spawn(async move {
                let r = mgr.create_download(req).await.map_err(|e| e.to_string());
                queue.lock().unwrap().push(UiMessage::DownloadCreated(r));
                if alive.load(Ordering::Acquire) {
                    unsafe { PostMessageW(hwnd_num as HWND, WM_APP_UI_MSG, 0, 0); }
                }
            });
        }
        AddDialogResult::Batch(req) => {
            let cnt = req.urls.len();
            host.push_toast(
                hwnd,
                ToastLevel::Info,
                "Queueing Batch",
                &format!("Processing {} URLs...", cnt),
            );
            rt.spawn(async move {
                let r = mgr
                    .batch_create(req)
                    .await
                    .map(|v| v.len())
                    .map_err(|e| e.to_string());
                queue.lock().unwrap().push(UiMessage::BatchCreated(r));
                if alive.load(Ordering::Acquire) {
                    unsafe { PostMessageW(hwnd_num as HWND, WM_APP_UI_MSG, 0, 0); }
                }
            });
        }
    }
}

fn run_settings_dialog(cell: &RefCell<AppHost>, hwnd: HWND, focus_extension: bool) {
    let (theme, dpi, settings, rpc, tok) = {
        let mut host = cell.borrow_mut();
        if host.modal_open {
            return;
        }
        host.modal_open = true;
        (
            host.state.theme,
            host.fonts.dpi,
            host.state.settings.clone(),
            host.state.rpc_endpoint.clone(),
            host.state.auth_token.clone(),
        )
    };
    let maybe = show_settings_dialog(hwnd, theme, dpi, &settings, &rpc, &tok, focus_extension);
    let mut host = cell.borrow_mut();
    host.modal_open = false;
    if let Some(next) = maybe {
        let mgr = host.manager.clone();
        let queue = host.ui_msg_queue.clone();
        let alive = host.window_alive.clone();
        let hwnd_num = hwnd as usize;
        host.rt.spawn(async move {
            let r = mgr.update_settings(next).await.map_err(|e| e.to_string());
            queue.lock().unwrap().push(UiMessage::SettingsSaved(r));
            if alive.load(Ordering::Acquire) {
                unsafe { PostMessageW(hwnd_num as HWND, WM_APP_UI_MSG, 0, 0); }
            }
        });
    }
}

fn run_speed_popup(cell: &RefCell<AppHost>, hwnd: HWND) {
    let cur = cell.borrow().state.stats.global_speed_limit_bps;
    let cmd = unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        for (idx, (label, bps)) in SPEED_PRESETS.iter().enumerate() {
            let flags = MF_STRING | if *bps == cur { MF_CHECKED } else { 0 };
            let w = to_wide(label);
            AppendMenuW(menu, flags, (SPEED_CMD_BASE as usize) + idx, w.as_ptr());
        }
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let c = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            core::ptr::null(),
        ) as u32;
        PostMessageW(hwnd, WM_NULL, 0, 0); // KB135788 menu flush
        DestroyMenu(menu);
        c
    };

    if cmd >= SPEED_CMD_BASE {
        let idx = (cmd - SPEED_CMD_BASE) as usize;
        if let Some((label, bps)) = SPEED_PRESETS.get(idx) {
            let bps_val = *bps;
            let mut host = cell.borrow_mut();
            let mgr = host.manager.clone();
            host.rt.spawn(async move {
                let _ = mgr.set_global_speed_limit(bps_val).await;
            });
            host.state.stats.global_speed_limit_bps = bps_val;
            host.push_toast(
                hwnd,
                ToastLevel::Info,
                "Global Speed Limit",
                &format!("Set to {}", label),
            );
        }
    }
}

fn run_tray_menu(cell: &RefCell<AppHost>, hwnd: HWND) {
    let (hidden, modal_open) = {
        let h = cell.borrow();
        (h.hidden_to_tray, h.modal_open)
    };
    let open_label = if hidden { "Open Lanepull" } else { "Hide to Tray" };
    let cmd = unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let items: &[(u32, Option<&str>)] = &[
            (TRAY_CMD_OPEN, Some(open_label)),
            (TRAY_CMD_ADD, Some("Add Download...")),
            (0, None),
            (TRAY_CMD_RESUME_ALL, Some("Resume All")),
            (TRAY_CMD_PAUSE_ALL, Some("Pause All")),
            (0, None),
            (TRAY_CMD_QUIT, Some("Quit Lanepull")),
        ];
        for (id, maybe_lbl) in items {
            match maybe_lbl {
                Some(lbl) => {
                    let w = to_wide(lbl);
                    AppendMenuW(menu, MF_STRING, *id as usize, w.as_ptr());
                }
                None => {
                    AppendMenuW(menu, MF_SEPARATOR, 0, core::ptr::null());
                }
            }
        }
        SetMenuDefaultItem(menu, TRAY_CMD_OPEN, 0);
        SetForegroundWindow(hwnd);
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let c = TrackPopupMenu(
            menu,
            TPM_RIGHTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            core::ptr::null(),
        ) as u32;
        PostMessageW(hwnd, WM_NULL, 0, 0); // KB135788 reliable dismissal flush
        DestroyMenu(menu);
        c
    };

    match cmd {
        TRAY_CMD_OPEN => {
            let mut host = cell.borrow_mut();
            if host.hidden_to_tray {
                host.restore_from_tray(hwnd);
            } else {
                host.hide_to_tray(hwnd);
            }
        }
        TRAY_CMD_ADD => {
            cell.borrow_mut().restore_from_tray(hwnd);
            run_add_dialog(cell, hwnd);
        }
        TRAY_CMD_RESUME_ALL => dispatch_action(cell, hwnd, HitAction::ResumeAll),
        TRAY_CMD_PAUSE_ALL => dispatch_action(cell, hwnd, HitAction::PauseAll),
        TRAY_CMD_QUIT => {
            if !modal_open {
                quit_app_gracefully(cell, hwnd);
            }
        }
        _ => {}
    }
}

fn run_next_capture_prompt(cell: &RefCell<AppHost>, hwnd: HWND) {
    let (prompt, hidden, icon, theme, dpi, settings) = {
        let mut host = cell.borrow_mut();
        if host.modal_open {
            return;
        }
        let Some(p) = host.pending_prompts.pop_front() else {
            return;
        };
        host.modal_open = true;
        (
            p,
            host.hidden_to_tray,
            host.hicon,
            host.state.theme,
            host.fonts.dpi,
            host.state.settings.clone(),
        )
    };

    let maybe_outcome = show_confirm_capture_dialog(
        hwnd, hidden, icon, theme, dpi, &settings, &prompt,
    );

    let (more_pending, still_hidden) = {
        let mut host = cell.borrow_mut();
        host.modal_open = false;
        let mgr = host.manager.clone();
        let pid = prompt.prompt_id.clone();

        if let Some(outcome) = maybe_outcome {
            if outcome.open_main_window && host.hidden_to_tray {
                host.restore_from_tray(hwnd);
            }
            let queue = host.ui_msg_queue.clone();
            let alive = host.window_alive.clone();
            let hwnd_num = hwnd as usize;
            host.rt.spawn(async move {
                let res = mgr
                    .confirm_capture(&pid, outcome.request)
                    .await
                    .map_err(|e| e.to_string());
                queue.lock().unwrap().push(UiMessage::DownloadCreated(res));
                if alive.load(Ordering::Acquire) {
                    unsafe { PostMessageW(hwnd_num as HWND, WM_APP_UI_MSG, 0, 0); }
                }
            });
        } else {
            host.rt.spawn(async move {
                let _ = mgr.cancel_capture(&pid).await;
            });
        }
        (!host.pending_prompts.is_empty(), host.hidden_to_tray)
    };

    if more_pending {
        unsafe {
            PostMessageW(hwnd, WM_APP_PROCESS_PROMPT, 0, 0);
        }
    } else if still_hidden {
        trim_process_working_set();
    }
}

fn quit_app_gracefully(cell: &RefCell<AppHost>, hwnd: HWND) {
    let (rt, mgr) = {
        let mut host = cell.borrow_mut();
        host.window_alive.store(false, Ordering::Release);
        host.remove_tray_icon(hwnd);
        (host.rt.clone(), host.manager.clone())
    };
    rt.block_on(async move {
        mgr.graceful_shutdown().await;
    });
    unsafe {
        DestroyWindow(hwnd);
    }
}

fn is_safe_local_file(raw: &str) -> Result<std::path::PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("Empty or invalid file path".into());
    }
    if trimmed.starts_with(r"\\")
        || trimmed.starts_with("//")
        || trimmed.starts_with(r"\/")
        || trimmed.starts_with(r"/\")
    {
        return Err("Blocked remote UNC or device path".into());
    }
    let colon_check = if trimmed.len() >= 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
    {
        &trimmed[2..]
    } else {
        trimmed
    };
    if colon_check.contains(':') {
        return Err("Blocked NTFS ADS or colon path".into());
    }
    let p = Path::new(trimmed);
    if !p.is_absolute() {
        return Err("Only absolute local paths are allowed".into());
    }
    if !p.exists() || !p.is_file() {
        return Err("File no longer exists on disk".into());
    }
    let canon = std::fs::canonicalize(p).map_err(|e| e.to_string())?;
    let s = canon.to_string_lossy();
    if s.starts_with(r"\\?\UNC\") {
        return Err("Blocked UNC network share".into());
    }
    Ok(canon)
}

fn strip_verbatim_prefix(p: &Path) -> String {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.to_string()
    }
}

fn open_local_file_safe(hwnd: HWND, raw: &str) -> Result<(), String> {
    let canon = is_safe_local_file(raw)?;
    // Block shortcut files (.lnk/.url/.scf) that can transparently trigger remote UNC/NTLM relay
    if let Some(ext) = canon.extension().and_then(|e| e.to_str()) {
        if matches!(
            ext.to_ascii_lowercase().as_str(),
            "lnk" | "url" | "scf" | "pif" | "hta" | "reg"
        ) {
            return Err(format!(
                "Direct launch of .{} shortcut/script files is blocked; use Show Folder instead",
                ext
            ));
        }
    }
    let clean = strip_verbatim_prefix(&canon);
    let parent_dir = canon
        .parent()
        .map(strip_verbatim_prefix)
        .unwrap_or_default();
    let op = to_wide("open");
    let file_w = to_wide(&clean);
    let dir_w = to_wide(&parent_dir);
    let ret = unsafe {
        ShellExecuteW(
            hwnd,
            op.as_ptr(),
            file_w.as_ptr(),
            core::ptr::null(),
            if parent_dir.is_empty() {
                core::ptr::null()
            } else {
                dir_w.as_ptr()
            },
            SW_SHOWNORMAL,
        )
    };
    if (ret as usize) <= 32 {
        Err(format!("Windows ShellExecute failed (code {})", ret as usize))
    } else {
        Ok(())
    }
}

fn reveal_in_folder_safe(raw: &str) -> Result<(), String> {
    let canon = is_safe_local_file(raw)?;
    let clean = strip_verbatim_prefix(&canon);
    // Reject commas or control characters to eliminate Explorer /select, argument parsing edge cases
    if clean.chars().any(|c| c == ',' || c.is_control()) {
        if let Some(parent) = canon.parent() {
            let p_clean = strip_verbatim_prefix(parent);
            let explorer = resolve_system_explorer();
            Command::new(explorer)
                .arg(p_clean)
                .spawn()
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
    }
    let explorer = resolve_system_explorer();
    Command::new(explorer)
        .arg(format!("/select,{}", clean))
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn resolve_system_explorer() -> String {
    let mut buf = [0u16; 260];
    let n = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) as usize };
    if n > 0 && n < buf.len() {
        let win_dir = String::from_utf16_lossy(&buf[..n]);
        format!(r"{}\explorer.exe", win_dir.trim_end_matches('\\'))
    } else {
        r"C:\Windows\explorer.exe".to_string()
    }
}

fn point_in_poly(px: f32, py: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        let intersect = ((yi > py) != (yj > py))
            && (px < (xj - xi) * (py - yi) / ((yj - yi) + 1e-7) + xi);
        if intersect {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Generates the authentic 32x32 **Lanepull "Converging Trifecta"** HICON
/// with 4x4 subpixel anti-aliasing and deterministic zeroed 1bpp AND mask.
fn create_brand_hicon(size: i32) -> HICON {
    const LEFT_LANE: &[(f32, f32)] = &[
        (0.200, 0.240),
        (0.300, 0.240),
        (0.300, 0.390),
        (0.385, 0.520),
        (0.275, 0.520),
        (0.200, 0.410),
    ];
    const CENTER_LANE: &[(f32, f32)] = &[
        (0.450, 0.160),
        (0.550, 0.160),
        (0.550, 0.520),
        (0.500, 0.585),
        (0.450, 0.520),
    ];
    const RIGHT_LANE: &[(f32, f32)] = &[
        (0.700, 0.320),
        (0.800, 0.320),
        (0.800, 0.410),
        (0.725, 0.520),
        (0.615, 0.520),
        (0.700, 0.390),
    ];
    const CHEVRON: &[(f32, f32)] = &[
        (0.312, 0.575),
        (0.420, 0.575),
        (0.500, 0.695),
        (0.580, 0.575),
        (0.688, 0.575),
        (0.500, 0.850),
    ];

    let s = size as usize;
    let mut bgra = vec![0u8; s * s * 4];
    let inv_s = 1.0 / s as f32;

    for y in 0..s {
        for x in 0..s {
            let mut r_acc = 0.0f32;
            let mut g_acc = 0.0f32;
            let mut b_acc = 0.0f32;
            let mut a_acc = 0.0f32;

            // 4x4 supersampling for razor-sharp diagonals at 16px & 32px
            for sy in 0..4 {
                for sx in 0..4 {
                    let u = (x as f32 + (sx as f32 + 0.5) * 0.25) * inv_s;
                    let v = (y as f32 + (sy as f32 + 0.5) * 0.25) * inv_s;
                    let dx = (u - 0.5).abs();
                    let dy = (v - 0.5).abs();
                    let half = 0.46;
                    let rad = 0.22;
                    let qx = (dx - (half - rad)).max(0.0);
                    let qy = (dy - (half - rad)).max(0.0);
                    let dist = (qx * qx + qy * qy).sqrt() - rad;

                    if dist <= 0.0 {
                        // Deep slate (#0F172A) -> Cobalt (#1D4ED8) diagonal gradient
                        let t = ((u + v) * 0.5).clamp(0.0, 1.0);
                        let mut cr = 15.0 + t * (29.0 - 15.0);
                        let mut cg = 23.0 + t * (78.0 - 23.0);
                        let mut cb = 42.0 + t * (216.0 - 42.0);

                        if dist > -0.032 {
                            // Subtle bright cobalt rim
                            cr = 59.0;
                            cg = 130.0;
                            cb = 246.0;
                        }

                        if point_in_poly(u, v, LEFT_LANE)
                            || point_in_poly(u, v, CENTER_LANE)
                            || point_in_poly(u, v, RIGHT_LANE)
                        {
                            // Electric Cyan #38BDF8
                            cr = 56.0;
                            cg = 189.0;
                            cb = 248.0;
                        }
                        if point_in_poly(u, v, CHEVRON) {
                            // Pure White #FFFFFF
                            cr = 255.0;
                            cg = 255.0;
                            cb = 255.0;
                        }
                        r_acc += cr;
                        g_acc += cg;
                        b_acc += cb;
                        a_acc += 1.0;
                    }
                }
            }

            let idx = (y * s + x) * 4;
            if a_acc > 0.0 {
                let cov = a_acc / 16.0;
                bgra[idx] = (b_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                bgra[idx + 1] = (g_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                bgra[idx + 2] = (r_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                bgra[idx + 3] = (cov * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    unsafe {
        let mut bi: BITMAPV5HEADER = core::mem::zeroed();
        bi.bV5Size = core::mem::size_of::<BITMAPV5HEADER>() as u32;
        bi.bV5Width = size;
        bi.bV5Height = -size;
        bi.bV5Planes = 1;
        bi.bV5BitCount = 32;
        bi.bV5Compression = BI_BITFIELDS;
        bi.bV5RedMask = 0x00FF_0000;
        bi.bV5GreenMask = 0x0000_FF00;
        bi.bV5BlueMask = 0x0000_00FF;
        bi.bV5AlphaMask = 0xFF00_0000;

        let hdc = GetDC(core::ptr::null_mut());
        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let hbm_color = CreateDIBSection(
            hdc,
            &bi as *const BITMAPV5HEADER as *const BITMAPINFO,
            DIB_RGB_COLORS,
            &mut bits,
            core::ptr::null_mut(),
            0,
        );
        if !bits.is_null() {
            core::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
        }
        // Deterministic zeroed 1bpp AND mask (word-aligned stride per Win32 spec)
        let stride = (((size as usize + 15) / 16) * 2).max(2);
        let mask_bits = vec![0u8; stride * (size as usize)];
        let hbm_mask = CreateBitmap(size, size, 1, 1, mask_bits.as_ptr().cast());
        ReleaseDC(core::ptr::null_mut(), hdc);

        let ii = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let hicon = CreateIconIndirect(&ii);
        DeleteObject(hbm_color as _);
        DeleteObject(hbm_mask as _);
        hicon
    }
}

fn read_edit_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<AppHost>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let cell = &*ptr;

    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = core::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = core::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            if w > 0 && h > 0 {
                if let Ok(mut host) = cell.try_borrow_mut() {
                    let mem_dc = CreateCompatibleDC(hdc);
                    if !mem_dc.is_null() {
                        let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
                        if !mem_bmp.is_null() {
                            let old_bmp = SelectObject(mem_dc, mem_bmp as _);
                            let h_ref = &mut *host;
                            paint_main_window(mem_dc, w, h, &mut h_ref.state, &h_ref.fonts);
                            BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
                            SelectObject(mem_dc, old_bmp);
                            DeleteObject(mem_bmp as _);
                        }
                        DeleteDC(mem_dc);
                    }
                    // Keep hover index coherent across repaint/scroll updates
                    let (hx, hy) = (host.state.hover_x, host.state.hover_y);
                    host.last_hover_idx = if hx >= 0 && hy >= 0 {
                        host.state
                            .hitboxes
                            .iter()
                            .enumerate()
                            .rev()
                            .find(|(_, hb)| hb.contains(hx, hy))
                            .map(|(i, _)| i)
                    } else {
                        None
                    };
                }
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_SIZE => {
            if wparam != SIZE_MINIMIZED as WPARAM {
                if let Ok(host) = cell.try_borrow() {
                    host.position_search_edit(hwnd);
                    host.invalidate(hwnd);
                }
            }
            0
        }
        WM_GETMINMAXINFO => {
            if let Ok(host) = cell.try_borrow() {
                let mmi = &mut *(lparam as *mut MINMAXINFO);
                let dpi = host.fonts.dpi;
                mmi.ptMinTrackSize.x = sc(900, dpi);
                mmi.ptMinTrackSize.y = sc(560, dpi);
            }
            0
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam & 0xFFFF) as i32;
            if new_dpi >= 72 {
                if let Ok(mut host) = cell.try_borrow_mut() {
                    // Create new FontSet & assign to child BEFORE destroying old HFONT!
                    let new_fonts = FontSet::new(new_dpi);
                    SendMessageW(host.search_hwnd, WM_SETFONT, new_fonts.ui_reg as WPARAM, 1);
                    let mut old_fonts = std::mem::replace(&mut host.fonts, new_fonts);
                    old_fonts.destroy();
                    let suggested = &*(lparam as *const RECT);
                    SetWindowPos(
                        hwnd,
                        core::ptr::null_mut(),
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    host.position_search_edit(hwnd);
                    host.invalidate(hwnd);
                }
            }
            0
        }
        WM_CTLCOLOREDIT => {
            if let Ok(host) = cell.try_borrow() {
                let hdc = wparam as HDC;
                let p = Palette::for_mode(host.state.theme);
                SetTextColor(hdc, p.text_primary);
                SetBkColor(hdc, p.bg_input);
                return host.search_bg_brush as LRESULT;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as u16;
            let code = ((wparam >> 16) & 0xFFFF) as u16;
            if id == ID_SEARCH_EDIT {
                if let Ok(mut host) = cell.try_borrow_mut() {
                    if code == EN_CHANGE as u16 && !host.syncing_search {
                        let was_empty = host.state.search.is_empty();
                        host.state.search = read_edit_text(host.search_hwnd);
                        host.state.scroll_y = 0;
                        if was_empty != host.state.search.is_empty() {
                            host.position_search_edit(hwnd);
                        }
                        host.invalidate(hwnd);
                    } else if code == EN_SETFOCUS as u16 {
                        host.state.search_focused = true;
                        host.invalidate(hwnd);
                    } else if code == EN_KILLFOCUS as u16 {
                        host.state.search_focused = false;
                        if host.state.search.is_empty() {
                            ShowWindow(host.search_hwnd, SW_HIDE);
                        }
                        host.invalidate(hwnd);
                    }
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if let Ok(mut host) = cell.try_borrow_mut() {
                host.state.hover_x = x;
                host.state.hover_y = y;

                if !host.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: core::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    if TrackMouseEvent(&mut tme) != 0 {
                        host.tracking_mouse = true;
                    }
                }

                let new_idx = host
                    .state
                    .hitboxes
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, hb)| hb.contains(x, y))
                    .map(|(idx, _)| idx);

                if new_idx != host.last_hover_idx {
                    host.last_hover_idx = new_idx;
                    host.invalidate(hwnd);
                }
            }
            0
        }
        WM_MOUSELEAVE => {
            if let Ok(mut host) = cell.try_borrow_mut() {
                host.tracking_mouse = false;
                host.state.hover_x = -1;
                host.state.hover_y = -1;
                if host.last_hover_idx.is_some() {
                    host.last_hover_idx = None;
                    host.invalidate(hwnd);
                }
            }
            0
        }
        WM_SETCURSOR => {
            let hit_code = (lparam & 0xFFFF) as u16;
            if hit_code == HTCLIENT as u16 {
                if let Ok(host) = cell.try_borrow() {
                    if host.last_hover_idx.is_some() {
                        SetCursor(host.cursor_hand);
                        return 1;
                    }
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let maybe_action = cell.try_borrow().ok().and_then(|host| {
                host.state
                    .hitboxes
                    .iter()
                    .rev()
                    .find(|hb| hb.contains(x, y))
                    .map(|hb| hb.action.clone())
            });
            // Skip SetFocus(hwnd) when clicking Search box so EN_KILLFOCUS never flickers!
            if maybe_action != Some(HitAction::FocusSearch) {
                SetFocus(hwnd);
            }
            if let Some(action) = maybe_action {
                dispatch_action(cell, hwnd, action);
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) & 0xFFFF) as i16 as i32;
            if let Ok(mut host) = cell.try_borrow_mut() {
                host.wheel_accum += delta;
                let notches = host.wheel_accum / 120;
                if notches != 0 {
                    host.wheel_accum -= notches * 120;
                    let step = sc(44, host.fonts.dpi);
                    let prev = host.state.scroll_y;
                    let next = (prev - notches * step).clamp(0, host.state.max_scroll_y);
                    if next != prev {
                        host.state.scroll_y = next;
                        host.invalidate(hwnd);
                    }
                }
            }
            0
        }
        WM_TIMER => {
            if wparam == TIMER_TOAST {
                if let Ok(mut host) = cell.try_borrow_mut() {
                    let now = Instant::now();
                    let before = host.state.toasts.len();
                    host.state
                        .toasts
                        .retain(|t| now.duration_since(t.created_at) < Duration::from_secs(4));
                    host.ensure_toast_timer(hwnd);
                    if host.state.toasts.len() != before {
                        host.invalidate(hwnd);
                    }
                }
            } else if wparam == TIMER_STARTUP_TRIM {
                KillTimer(hwnd, TIMER_STARTUP_TRIM);
                trim_process_working_set();
            }
            0
        }
        WM_APP_ENGINE_EVENT => {
            if let Ok(mut host) = cell.try_borrow_mut() {
                host.drain_engine_events(hwnd);
            }
            0
        }
        WM_APP_UI_MSG => {
            if let Ok(mut host) = cell.try_borrow_mut() {
                host.drain_ui_messages(hwnd);
            }
            0
        }
        WM_APP_TRAY => {
            let ev = (lparam & 0xFFFF) as u32;
            match ev {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    if let Ok(mut host) = cell.try_borrow_mut() {
                        host.restore_from_tray(hwnd);
                    }
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    run_tray_menu(cell, hwnd);
                }
                _ => {}
            }
            0
        }
        WM_APP_SHOW_MAIN => {
            if let Ok(mut host) = cell.try_borrow_mut() {
                host.restore_from_tray(hwnd);
            }
            0
        }
        WM_APP_PROCESS_PROMPT => {
            run_next_capture_prompt(cell, hwnd);
            0
        }
        WM_CLIPBOARDUPDATE => {
            let maybe_url = cell
                .try_borrow_mut()
                .ok()
                .and_then(|mut host| host.take_clipboard_download_url(hwnd));
            if let Some(url) = maybe_url {
                offer_clipboard_download(cell, hwnd, &url);
            }
            0
        }
        WM_SYSCOMMAND => {
            let min_to_tray = cell
                .try_borrow()
                .map(|h| h.state.settings.minimize_to_tray)
                .unwrap_or(true);
            if ((wparam & 0xFFF0) as u32) == SC_MINIMIZE && min_to_tray {
                if let Ok(mut host) = cell.try_borrow_mut() {
                    host.hide_to_tray(hwnd);
                }
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CLOSE => {
            let (min_to_tray, modal_open) = cell
                .try_borrow()
                .map(|h| (h.state.settings.minimize_to_tray, h.modal_open))
                .unwrap_or((true, false));
            if min_to_tray {
                if let Ok(mut host) = cell.try_borrow_mut() {
                    host.hide_to_tray(hwnd);
                }
            } else if !modal_open {
                quit_app_gracefully(cell, hwnd);
            }
            0
        }
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wparam != 0 {
                quit_app_gracefully(cell, hwnd);
            }
            0
        }
        WM_DESTROY => {
            if let Ok(mut host) = cell.try_borrow_mut() {
                host.window_alive.store(false, Ordering::Release);
                host.remove_tray_icon(hwnd);
                host.set_clipboard_listening(hwnd, false);
            }
            PostQuitMessage(0);
            0
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        other => {
            let is_tb = cell
                .try_borrow()
                .map(|h| h.taskbar_created_msg != 0 && other == h.taskbar_created_msg)
                .unwrap_or(false);
            if is_tb {
                if let Ok(mut host) = cell.try_borrow_mut() {
                    host.tray_added = false;
                    host.last_tray_tip.clear();
                    host.add_tray_icon(hwnd);
                }
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

/// Handles global main-window keyboard shortcuts even when the Search EDIT child has focus.
fn try_handle_shortcut(cell: &RefCell<AppHost>, main_hwnd: HWND, msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN {
        return false;
    }
    let is_repeat = (msg.lParam & (1 << 30)) != 0;
    let target_ok = msg.hwnd == main_hwnd || unsafe { IsChild(main_hwnd, msg.hwnd) != 0 };
    if !target_ok {
        return false;
    }
    let vk = msg.wParam as u16;
    let ctrl = unsafe { (GetKeyState(VK_CONTROL as i32) as u16 & 0x8000) != 0 };
    let alt = unsafe { (GetKeyState(VK_MENU as i32) as u16 & 0x8000) != 0 };

    if !ctrl && !alt && vk == VK_F1 {
        if !is_repeat {
            let (theme, dpi) = {
                let mut host = cell.borrow_mut();
                if host.modal_open {
                    return true;
                }
                host.modal_open = true;
                (host.state.theme, host.fonts.dpi)
            };
            show_shortcuts_dialog(main_hwnd, theme, dpi);
            cell.borrow_mut().modal_open = false;
        }
        return true;
    }

    if ctrl && !alt && !is_repeat && vk == b'N' as u16 {
        run_add_dialog(cell, main_hwnd);
        return true;
    }
    if ctrl && !alt && !is_repeat && vk == b'F' as u16 {
        dispatch_action(cell, main_hwnd, HitAction::FocusSearch);
        return true;
    }
    if vk == VK_ESCAPE && !is_repeat {
        let search_focused = unsafe { GetFocus() == cell.borrow().search_hwnd };
        if search_focused || !cell.borrow().state.search.is_empty() {
            cell.borrow_mut().clear_search_text(main_hwnd);
            return true;
        }
        if cell.borrow().state.selected_id.is_some() {
            dispatch_action(cell, main_hwnd, HitAction::CloseInspector);
            return true;
        }
    }
    // Navigation & Delete only when Search EDIT is NOT focused
    let in_search = unsafe { GetFocus() == cell.borrow().search_hwnd };
    if !in_search {
        if vk == VK_UP {
            cell.borrow_mut().step_selection(main_hwnd, -1);
            return true;
        }
        if vk == VK_DOWN {
            cell.borrow_mut().step_selection(main_hwnd, 1);
            return true;
        }
        if vk == VK_DELETE && !is_repeat {
            let sel = cell.borrow().state.selected_id.clone();
            if let Some(id) = sel {
                dispatch_action(cell, main_hwnd, HitAction::DeleteTask(id, false));
                return true;
            }
        }
    }
    false
}

fn main() {
    // 1. Strict Windows kernel exploit mitigations + System32-only DLL search policy
    apply_process_mitigations();

    let args: Vec<String> = std::env::args().collect();

    // Synchronous headless DB init/migration mode for installer (zero race conditions!)
    if args.iter().any(|a| a == "--init-db") {
        let data_dir = EngineConfig::default_data_dir();
        let db_path = EngineConfig::migrate_legacy_db_if_needed(&data_dir);
        let db = Database::open(&db_path).expect("Failed to open Lanepull SQLite DB");
        let token = db
            .get_or_create_token(None)
            .expect("Failed to initialize Lanepull auth token");
        db.checkpoint_truncate();
        // Optional: --write-token <file> for safe installer pairing without scanning WAL bytes
        if let Some(pos) = args.iter().position(|a| a == "--write-token") {
            if let Some(out_path) = args.get(pos + 1) {
                let _ = std::fs::write(out_path, &token);
            }
        }
        return;
    }

    // 2. Atomic Single-Instance Kernel Mutex (eliminates FindWindowW TOCTOU race!)
    let mutex_w = to_wide(SINGLE_INSTANCE_MUTEX);
    let single_mutex: HANDLE = unsafe { CreateMutexW(core::ptr::null(), 0, mutex_w.as_ptr()) };
    if !single_mutex.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let cls_w_check = to_wide(MAIN_CLASS_NAME);
        for _ in 0..20 {
            let existing = unsafe { FindWindowW(cls_w_check.as_ptr(), core::ptr::null()) };
            if !existing.is_null() {
                let mut pid: u32 = 0;
                unsafe {
                    GetWindowThreadProcessId(existing, &mut pid);
                    if pid != 0 {
                        AllowSetForegroundWindow(pid);
                    }
                    PostMessageW(existing, WM_APP_SHOW_MAIN, 0, 0);
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        unsafe { CloseHandle(single_mutex); }
        return;
    }

    let start_in_tray = args.iter().any(|a| a == "--tray" || a == "--minimized");

    // 3. Per-Monitor V2 DPI Awareness
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: core::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES,
        };
        InitCommonControlsEx(&icc);
    }

    // 4. Ultra-Lean 1-Worker Tokio Runtime
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(2)
            .thread_stack_size(1024 * 1024)
            .enable_all()
            .build()
            .expect("Failed to build Tokio runtime"),
    );

    let data_dir = EngineConfig::default_data_dir();
    let db_path = EngineConfig::migrate_legacy_db_if_needed(&data_dir);
    let db = Database::open(&db_path).expect("Failed to open SQLite DB");
    let auth_token = db
        .get_or_create_token(None)
        .expect("Failed to initialize auth token");

    let (manager, initial_downloads, initial_stats, initial_settings, rpc_endpoint) =
        rt.block_on(async {
            let manager = DownloadManager::new(db).expect("Failed to initialize DownloadManager");

            let default_addr: SocketAddr = "127.0.0.1:17654".parse().unwrap();
            let listener = match TcpListener::bind(default_addr).await {
                Ok(l) => l,
                Err(_) => TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("Failed to bind local RPC port"),
            };
            let local_addr = listener.local_addr().unwrap();
            let endpoint = format!("http://{}", local_addr);

            let state =
                AppState::new(manager.clone(), auth_token.clone(), false).with_port(local_addr.port());
            let router = build_router(state);

            tokio::spawn(async move {
                let _ = axum::serve(listener, router).await;
            });

            let downloads = manager.list_downloads().await;
            let stats = manager.compute_stats(0).await;
            let settings = manager.get_settings().await;
            (manager, downloads, stats, settings, endpoint)
        });

    let ui_state = UiState::new(
        initial_downloads,
        initial_stats,
        initial_settings,
        rpc_endpoint,
        auth_token,
    );

    let hinst = unsafe { GetModuleHandleW(core::ptr::null()) };
    let hicon = create_brand_hicon(32);
    let cursor_arrow = unsafe { LoadCursorW(core::ptr::null_mut(), IDC_ARROW) };
    let cursor_hand = unsafe { LoadCursorW(core::ptr::null_mut(), IDC_HAND) };

    let cls_w = to_wide(MAIN_CLASS_NAME);
    let title_w = to_wide("Lanepull — Ultra-Light High-Speed Download Manager");

    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: core::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(main_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: hicon,
            hCursor: cursor_arrow,
            hbrBackground: core::ptr::null_mut(),
            lpszMenuName: core::ptr::null(),
            lpszClassName: cls_w.as_ptr(),
            hIconSm: hicon,
        };
        RegisterClassExW(&wc);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            0,
            cls_w.as_ptr(),
            title_w.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1060,
            640,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            hinst,
            core::ptr::null(),
        )
    };
    if hwnd.is_null() {
        panic!("Failed to create Lanepull Win32 window");
    }

    let dpi = unsafe {
        let d = GetDpiForWindow(hwnd) as i32;
        if d > 0 { d } else { 96 }
    };
    unsafe {
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: sc(1060, dpi),
            bottom: sc(640, dpi),
        };
        AdjustWindowRectExForDpi(&mut rc, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, 0, 0, dpi as u32);
        SetWindowPos(
            hwnd,
            core::ptr::null_mut(),
            0,
            0,
            rc.right - rc.left,
            rc.bottom - rc.top,
            SWP_NOMOVE | SWP_NOZORDER,
        );
    }

    apply_dark_titlebar(hwnd, true);

    let fonts = FontSet::new(dpi);
    let edit_cls = to_wide("EDIT");
    let empty_w = to_wide("");
    let search_hwnd = unsafe {
        let h = CreateWindowExW(
            0,
            edit_cls.as_ptr(),
            empty_w.as_ptr(),
            WS_CHILD | ES_AUTOHSCROLL as u32,
            0,
            0,
            120,
            18,
            hwnd,
            ID_SEARCH_EDIT as usize as HMENU,
            hinst,
            core::ptr::null(),
        );
        SendMessageW(h, WM_SETFONT, fonts.ui_reg as WPARAM, 1);
        h
    };

    let event_queue = Arc::new(Mutex::new(Vec::<WsEvent>::new()));
    let ui_msg_queue = Arc::new(Mutex::new(Vec::<UiMessage>::new()));
    let window_alive = Arc::new(AtomicBool::new(true));

    let mut rx = manager.subscribe();
    let eq_clone = event_queue.clone();
    let alive_clone = window_alive.clone();
    let hwnd_num = hwnd as usize;
    rt.spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    eq_clone.lock().unwrap().push(ev);
                    if alive_clone.load(Ordering::Acquire) {
                        unsafe {
                            PostMessageW(hwnd_num as HWND, WM_APP_ENGINE_EVENT, 0, 0);
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let p = Palette::for_mode(ThemeMode::Dark);
    let taskbar_msg_w = to_wide("TaskbarCreated");
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(taskbar_msg_w.as_ptr()) };

    let host_cell = Box::new(RefCell::new(AppHost {
        rt,
        manager,
        state: ui_state,
        fonts,
        search_hwnd,
        search_bg_brush: unsafe { CreateSolidBrush(p.bg_input) },
        hicon,
        cursor_hand,
        event_queue,
        ui_msg_queue,
        window_alive,
        pending_prompts: VecDeque::new(),
        clipboard_listening: false,
        clipboard_prompt_open: false,
        last_clipboard_url: None,
        modal_open: false,
        last_hover_idx: None,
        tracking_mouse: false,
        toast_timer_active: false,
        tray_added: false,
        shown_tray_hint: false,
        hidden_to_tray: start_in_tray,
        syncing_search: false,
        taskbar_created_msg,
        wheel_accum: 0,
        last_tray_tip_at: Instant::now() - Duration::from_secs(10),
        last_tray_tip: String::new(),
    }));

    unsafe {
        let raw_cell = &*host_cell as *const RefCell<AppHost>;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_cell as isize);
    }

    {
        let mut h = host_cell.borrow_mut();
        h.add_tray_icon(hwnd);
        h.position_search_edit(hwnd);
        h.sync_clipboard_listener(hwnd);
    }

    unsafe {
        if start_in_tray {
            ShowWindow(hwnd, SW_HIDE);
            trim_process_working_set();
        } else {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
            SetTimer(hwnd, TIMER_STARTUP_TRIM, 600, None);
        }

        let mut msg: MSG = core::mem::zeroed();
        while GetMessageW(&mut msg, core::ptr::null_mut(), 0, 0) > 0 {
            if try_handle_shortcut(&host_cell, hwnd, &msg) {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if !single_mutex.is_null() {
            CloseHandle(single_mutex);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{clipboard_url_preview, CLIPBOARD_URL_PREVIEW_LEN};

    #[test]
    fn clipboard_url_preview_keeps_short_urls_unchanged() {
        let url = "https://example.com/releases/lanepull-1.0.0.zip";
        assert_eq!(clipboard_url_preview(url), url);
    }

    #[test]
    fn clipboard_url_preview_truncates_long_signed_urls() {
        let url = format!("https://cdn.example.com/{}?X-Amz-Signature=abc", "a".repeat(400));
        let preview = clipboard_url_preview(&url);
        assert_eq!(preview.chars().count(), CLIPBOARD_URL_PREVIEW_LEN);
        assert!(url.starts_with(preview.strip_suffix("...").unwrap()));
    }
}
