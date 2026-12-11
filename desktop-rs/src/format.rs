use dmanager_engine::models::{DownloadKind, DownloadStatus, DownloadTask};
use url::Url;

pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut val = bytes as f64;
    let mut idx = 0usize;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    if val >= 100.0 || idx == 0 {
        format!("{:.0} {}", val, UNITS[idx])
    } else if val >= 10.0 {
        format!("{:.1} {}", val, UNITS[idx])
    } else {
        format!("{:.2} {}", val, UNITS[idx])
    }
}

pub fn format_speed(bps: u64) -> String {
    if bps == 0 {
        "0 B/s".to_string()
    } else {
        format!("{}/s", format_bytes(bps))
    }
}

pub fn format_eta(seconds: Option<u64>) -> String {
    let Some(s) = seconds else {
        return "—".to_string();
    };
    if s < 60 {
        format!("{}s", s)
    } else if s < 3600 {
        format!("{}m {}s", s / 60, s % 60)
    } else {
        format!("{}h {}m", s / 3600, (s % 3600) / 60)
    }
}

pub fn compute_percent(task: &DownloadTask) -> f32 {
    if task.status == DownloadStatus::Completed {
        return 100.0;
    }
    if task.kind == DownloadKind::Hls {
        if let Some(total) = task.hls_total_segments {
            if total > 0 {
                let done = task.hls_completed_segments.unwrap_or(0);
                return ((done as f32 / total as f32) * 100.0).min(99.9);
            }
        }
    }
    match task.total_size {
        Some(t) if t > 0 => ((task.downloaded_bytes as f64 / t as f64) * 100.0).min(100.0) as f32,
        _ => 0.0,
    }
}

pub fn extract_domain(raw_url: &str) -> String {
    Url::parse(raw_url)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_string()))
        .unwrap_or_else(|| raw_url.to_string())
}
