use crate::models::FileCategory;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxySettings {
    pub enabled: bool,
    pub url: String, // e.g. http://127.0.0.1:8080 or socks5://127.0.0.1:1080
    pub username: Option<String>,
    pub password: Option<String>,
}

impl Default for ProxySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            username: None,
            password: None,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub default_download_dir: String,
    pub organize_by_category: bool,
    pub category_dirs: HashMap<String, String>,
    pub max_concurrent_downloads: usize,
    pub default_connections_per_download: u32,
    pub global_speed_limit_bps: u64,
    pub max_retries: u32,
    pub retry_backoff_ms: u64,
    pub min_split_size_bytes: u64,
    pub user_agent: String,
    pub verify_checksum_on_complete: bool,
    pub auto_remux_hls_with_ffmpeg: bool,
    pub proxy: ProxySettings,
    #[serde(default)]
    pub clipboard_monitor: bool,
    pub show_notifications: bool,
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default = "default_true")]
    pub confirm_extension_downloads: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        let base_downloads = dirs::download_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Lanepull");
        let base_str = base_downloads.to_string_lossy().to_string();

        let mut category_dirs = HashMap::new();
        for cat in [
            FileCategory::Videos,
            FileCategory::Music,
            FileCategory::Documents,
            FileCategory::Archives,
            FileCategory::Programs,
            FileCategory::Images,
            FileCategory::Other,
        ] {
            let folder_name = match cat {
                FileCategory::Videos => "Videos",
                FileCategory::Music => "Music",
                FileCategory::Documents => "Documents",
                FileCategory::Archives => "Archives",
                FileCategory::Programs => "Programs",
                FileCategory::Images => "Images",
                FileCategory::Other => "Other",
            };
            category_dirs.insert(
                cat.as_str().to_string(),
                base_downloads.join(folder_name).to_string_lossy().to_string(),
            );
        }

        Self {
            default_download_dir: base_str,
            organize_by_category: true,
            category_dirs,
            max_concurrent_downloads: 4,
            default_connections_per_download: 8,
            global_speed_limit_bps: 0,
            max_retries: 5,
            retry_backoff_ms: 1500,
            min_split_size_bytes: 512 * 1024, // 512 KiB minimum chunk to steal/split
            user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36 Lanepull/1.0".to_string(),
            verify_checksum_on_complete: true,
            auto_remux_hls_with_ffmpeg: true,
            proxy: ProxySettings::default(),
            clipboard_monitor: false,
            show_notifications: true,
            minimize_to_tray: true,
            confirm_extension_downloads: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_monitor_is_opt_in() {
        assert!(!AppSettings::default().clipboard_monitor);
    }

    #[test]
    fn clipboard_monitor_defaults_false_when_missing_from_saved_settings() {
        let mut saved = serde_json::to_value(AppSettings::default()).unwrap();
        saved
            .as_object_mut()
            .unwrap()
            .remove("clipboard_monitor");
        let loaded: AppSettings = serde_json::from_value(saved).unwrap();
        assert!(!loaded.clipboard_monitor);
    }
}

impl AppSettings {
    pub fn resolve_save_dir(&self, explicit_dir: Option<&str>, category: FileCategory) -> PathBuf {
        if let Some(dir) = explicit_dir {
            if !dir.trim().is_empty() {
                return PathBuf::from(dir);
            }
        }
        if self.organize_by_category {
            if let Some(cat_dir) = self.category_dirs.get(category.as_str()) {
                if !cat_dir.trim().is_empty() {
                    return PathBuf::from(cat_dir);
                }
            }
        }
        PathBuf::from(&self.default_download_dir)
    }
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub auth_token: String,
    pub disable_auth: bool,
}

impl EngineConfig {
    pub fn default_data_dir() -> PathBuf {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Lanepull")
    }

    pub fn legacy_data_dir() -> PathBuf {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("DManager")
    }

    pub fn db_path_for(data_dir: &Path) -> PathBuf {
        data_dir.join("lanepull.db")
    }

    /// Zero-data-loss WAL-safe migration from legacy `%LOCALAPPDATA%\DManager\dmanager.db*`
    /// into `%LOCALAPPDATA%\Lanepull\lanepull.db`. Leaves legacy files untouched as backup.
    pub fn migrate_legacy_db_if_needed(target_data_dir: &Path) -> PathBuf {
        let _ = std::fs::create_dir_all(target_data_dir);
        let target_db = Self::db_path_for(target_data_dir);
        if target_db.exists() {
            return target_db;
        }
        let legacy_dir = Self::legacy_data_dir();
        let legacy_db = legacy_dir.join("dmanager.db");
        if !legacy_db.exists() {
            return target_db;
        }

        let staging_db = target_data_dir.join("lanepull.db.migrating");
        let _ = std::fs::remove_file(&staging_db);
        let _ = std::fs::remove_file(target_data_dir.join("lanepull.db.migrating-wal"));
        let _ = std::fs::remove_file(target_data_dir.join("lanepull.db.migrating-shm"));
        let _ = std::fs::remove_file(target_data_dir.join("lanepull.db.migrating-journal"));

        if std::fs::copy(&legacy_db, &staging_db).is_ok() {
            for suffix in ["-wal", "-shm", "-journal"] {
                let src_sidecar = legacy_dir.join(format!("dmanager.db{}", suffix));
                if src_sidecar.exists() {
                    let dst_sidecar = target_data_dir.join(format!("lanepull.db.migrating{}", suffix));
                    let _ = std::fs::copy(&src_sidecar, &dst_sidecar);
                }
            }

            let integrity_ok = (|| -> rusqlite::Result<bool> {
                let conn = rusqlite::Connection::open(&staging_db)?;
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
                let check: String =
                    conn.query_row("PRAGMA integrity_check;", [], |r| r.get(0))?;
                Ok(check.eq_ignore_ascii_case("ok"))
            })()
            .unwrap_or(false);

            let _ = std::fs::remove_file(target_data_dir.join("lanepull.db.migrating-wal"));
            let _ = std::fs::remove_file(target_data_dir.join("lanepull.db.migrating-shm"));
            let _ = std::fs::remove_file(target_data_dir.join("lanepull.db.migrating-journal"));

            if integrity_ok {
                let _ = std::fs::rename(&staging_db, &target_db);
            } else {
                let _ = std::fs::remove_file(&staging_db);
            }
        }
        target_db
    }

    pub fn from_dir(data_dir: &Path, port: u16, auth_token: String) -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port,
            data_dir: data_dir.to_path_buf(),
            db_path: Self::db_path_for(data_dir),
            auth_token,
            disable_auth: false,
        }
    }
}
