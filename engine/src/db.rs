use crate::config::AppSettings;
use crate::error::EngineResult;
use crate::models::{
    DownloadKind, DownloadStatus, DownloadTask, FileCategory, SegmentState, SegmentStatus,
};
use crate::security::{protect_headers_map, unprotect_headers_map};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

impl Database {
    pub fn open(path: &Path) -> EngineResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.pragma_update(None, "cache_size", -256)?; // Cap SQLite page cache to 256 KiB
        conn.pragma_update(None, "mmap_size", 0)?;     // Avoid extra memory-mapped pages
        conn.pragma_update(None, "journal_size_limit", 1_048_576)?;

        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> EngineResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS downloads (
                id TEXT PRIMARY KEY,
                url TEXT NOT NULL,
                final_url TEXT,
                filename TEXT NOT NULL,
                save_dir TEXT NOT NULL,
                file_path TEXT NOT NULL,
                part_path TEXT NOT NULL,
                category TEXT NOT NULL,
                kind TEXT NOT NULL DEFAULT 'http',
                status TEXT NOT NULL,
                total_size INTEGER,
                downloaded_bytes INTEGER NOT NULL DEFAULT 0,
                accept_ranges INTEGER NOT NULL DEFAULT 0,
                max_connections INTEGER NOT NULL DEFAULT 8,
                speed_limit_bps INTEGER NOT NULL DEFAULT 0,
                etag TEXT,
                last_modified TEXT,
                content_type TEXT,
                expected_sha256 TEXT,
                actual_sha256 TEXT,
                checksum_verified INTEGER,
                headers_json TEXT NOT NULL DEFAULT '{}',
                referer TEXT,
                user_agent TEXT,
                priority INTEGER NOT NULL DEFAULT 0,
                retry_count INTEGER NOT NULL DEFAULT 0,
                error_message TEXT,
                hls_total_segments INTEGER,
                hls_completed_segments INTEGER,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                completed_at TEXT
            );

            CREATE TABLE IF NOT EXISTS segments (
                download_id TEXT NOT NULL,
                segment_id INTEGER NOT NULL,
                start_byte INTEGER NOT NULL,
                current_byte INTEGER NOT NULL,
                end_byte INTEGER NOT NULL,
                status TEXT NOT NULL,
                retries INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (download_id, segment_id),
                FOREIGN KEY (download_id) REFERENCES downloads(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_segments_download_id ON segments(download_id);
            CREATE INDEX IF NOT EXISTS idx_downloads_status ON downloads(status);
            CREATE INDEX IF NOT EXISTS idx_downloads_created_at ON downloads(created_at DESC);

            CREATE TABLE IF NOT EXISTS kv_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            "#,
        )?;
        Ok(())
    }

    pub fn checkpoint_truncate(&self) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }
    }

    pub fn load_settings(&self) -> EngineResult<AppSettings> {
        let conn = self.conn.lock().unwrap();
        let val: Option<String> = conn
            .query_row(
                "SELECT value FROM kv_settings WHERE key = 'app_settings'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        match val {
            Some(json) => match serde_json::from_str::<AppSettings>(&json) {
                Ok(settings) => Ok(settings),
                Err(_) => Ok(AppSettings::default()),
            },
            None => Ok(AppSettings::default()),
        }
    }

    pub fn save_settings(&self, settings: &AppSettings) -> EngineResult<()> {
        let conn = self.conn.lock().unwrap();
        let json = serde_json::to_string(settings)
            .map_err(|e| crate::error::EngineError::Internal(e.to_string()))?;
        conn.execute(
            "INSERT INTO kv_settings (key, value) VALUES ('app_settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

    pub fn get_or_create_token(&self, override_token: Option<String>) -> EngineResult<String> {
        if let Some(tok) = override_token {
            if !tok.trim().is_empty() {
                return Ok(tok);
            }
        }
        let conn = self.conn.lock().unwrap();
        let existing: Option<String> = conn
            .query_row(
                "SELECT value FROM kv_settings WHERE key = 'auth_token'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(tok) = existing {
            return Ok(tok);
        }
        use rand::Rng;
        let bytes: [u8; 24] = rand::thread_rng().gen();
        let tok = format!("lp_{}", hex::encode(bytes));
        conn.execute(
            "INSERT INTO kv_settings (key, value) VALUES ('auth_token', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![tok],
        )?;
        Ok(tok)
    }

    pub fn upsert_download(&self, task: &DownloadTask) -> EngineResult<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;

        let headers_json = protect_headers_map(&task.headers);

        tx.execute(
            r#"
            INSERT INTO downloads (
                id, url, final_url, filename, save_dir, file_path, part_path,
                category, kind, status, total_size, downloaded_bytes, accept_ranges,
                max_connections, speed_limit_bps, etag, last_modified, content_type,
                expected_sha256, actual_sha256, checksum_verified, headers_json,
                referer, user_agent, priority, retry_count, error_message,
                hls_total_segments, hls_completed_segments, created_at, updated_at, completed_at
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17, ?18,
                ?19, ?20, ?21, ?22,
                ?23, ?24, ?25, ?26, ?27,
                ?28, ?29, ?30, ?31, ?32
            )
            ON CONFLICT(id) DO UPDATE SET
                url = excluded.url,
                final_url = excluded.final_url,
                filename = excluded.filename,
                save_dir = excluded.save_dir,
                file_path = excluded.file_path,
                part_path = excluded.part_path,
                category = excluded.category,
                kind = excluded.kind,
                status = excluded.status,
                total_size = excluded.total_size,
                downloaded_bytes = excluded.downloaded_bytes,
                accept_ranges = excluded.accept_ranges,
                max_connections = excluded.max_connections,
                speed_limit_bps = excluded.speed_limit_bps,
                etag = excluded.etag,
                last_modified = excluded.last_modified,
                content_type = excluded.content_type,
                expected_sha256 = excluded.expected_sha256,
                actual_sha256 = excluded.actual_sha256,
                checksum_verified = excluded.checksum_verified,
                headers_json = excluded.headers_json,
                referer = excluded.referer,
                user_agent = excluded.user_agent,
                priority = excluded.priority,
                retry_count = excluded.retry_count,
                error_message = excluded.error_message,
                hls_total_segments = excluded.hls_total_segments,
                hls_completed_segments = excluded.hls_completed_segments,
                updated_at = excluded.updated_at,
                completed_at = excluded.completed_at
            "#,
            params![
                task.id,
                task.url,
                task.final_url,
                task.filename,
                task.save_dir,
                task.file_path,
                task.part_path,
                task.category.as_str(),
                task.kind.as_str(),
                task.status.as_str(),
                task.total_size.map(|v| v as i64),
                task.downloaded_bytes as i64,
                if task.accept_ranges { 1i64 } else { 0i64 },
                task.max_connections as i64,
                task.speed_limit_bps as i64,
                task.etag,
                task.last_modified,
                task.content_type,
                task.expected_sha256,
                task.actual_sha256,
                task.checksum_verified.map(|b| if b { 1i64 } else { 0i64 }),
                headers_json,
                task.referer,
                task.user_agent,
                task.priority,
                task.retry_count as i64,
                task.error_message,
                task.hls_total_segments.map(|v| v as i64),
                task.hls_completed_segments.map(|v| v as i64),
                task.created_at.to_rfc3339(),
                task.updated_at.to_rfc3339(),
                task.completed_at.map(|d| d.to_rfc3339()),
            ],
        )?;

        tx.execute("DELETE FROM segments WHERE download_id = ?1", params![task.id])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO segments (download_id, segment_id, start_byte, current_byte, end_byte, status, retries)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for seg in &task.segments {
                stmt.execute(params![
                    task.id,
                    seg.id as i64,
                    seg.start as i64,
                    seg.current as i64,
                    seg.end as i64,
                    seg.status.as_str(),
                    seg.retries as i64,
                ])?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    pub fn save_segments_checkpoint(
        &self,
        download_id: &str,
        downloaded_bytes: u64,
        segments: &[SegmentState],
        hls_completed: Option<u32>,
    ) -> EngineResult<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;

        tx.execute(
            "UPDATE downloads SET downloaded_bytes = ?1, hls_completed_segments = COALESCE(?2, hls_completed_segments), updated_at = ?3 WHERE id = ?4",
            params![
                downloaded_bytes as i64,
                hls_completed.map(|v| v as i64),
                Utc::now().to_rfc3339(),
                download_id,
            ],
        )?;

        tx.execute(
            "DELETE FROM segments WHERE download_id = ?1",
            params![download_id],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO segments (download_id, segment_id, start_byte, current_byte, end_byte, status, retries)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for seg in segments {
                stmt.execute(params![
                    download_id,
                    seg.id as i64,
                    seg.start as i64,
                    seg.current as i64,
                    seg.end as i64,
                    seg.status.as_str(),
                    seg.retries as i64,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_download(&self, id: &str) -> EngineResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM downloads WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn load_all_downloads(&self) -> EngineResult<Vec<DownloadTask>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            r#"
            SELECT
                id, url, final_url, filename, save_dir, file_path, part_path,
                category, kind, status, total_size, downloaded_bytes, accept_ranges,
                max_connections, speed_limit_bps, etag, last_modified, content_type,
                expected_sha256, actual_sha256, checksum_verified, headers_json,
                referer, user_agent, priority, retry_count, error_message,
                hls_total_segments, hls_completed_segments, created_at, updated_at, completed_at
            FROM downloads
            ORDER BY created_at DESC
            "#,
        )?;

        let mut tasks = Vec::new();
        let rows = stmt.query_map([], |row| {
            let status_str: String = row.get(9)?;
            let mut status = DownloadStatus::from_str(&status_str);
            // Any task that was active when engine crashed/shut down cleanly resumes as Paused
            if status.is_active() {
                status = DownloadStatus::Paused;
            }
            let headers_str: String = row.get(21)?;
            let headers: HashMap<String, String> = unprotect_headers_map(&headers_str);

            let created_str: String = row.get(29)?;
            let updated_str: String = row.get(30)?;
            let completed_str: Option<String> = row.get(31)?;

            Ok(DownloadTask {
                id: row.get(0)?,
                url: row.get(1)?,
                final_url: row.get(2)?,
                filename: row.get(3)?,
                save_dir: row.get(4)?,
                file_path: row.get(5)?,
                part_path: row.get(6)?,
                category: FileCategory::from_str(&row.get::<_, String>(7)?),
                kind: DownloadKind::from_str(&row.get::<_, String>(8)?),
                status,
                total_size: row.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u64),
                downloaded_bytes: row.get::<_, i64>(11)?.max(0) as u64,
                speed_bps: 0,
                eta_seconds: None,
                accept_ranges: row.get::<_, i64>(12)? != 0,
                max_connections: row.get::<_, i64>(13)?.max(1) as u32,
                active_connections: 0,
                speed_limit_bps: row.get::<_, i64>(14)?.max(0) as u64,
                etag: row.get(15)?,
                last_modified: row.get(16)?,
                content_type: row.get(17)?,
                expected_sha256: row.get(18)?,
                actual_sha256: row.get(19)?,
                checksum_verified: row.get::<_, Option<i64>>(20)?.map(|v| v != 0),
                headers,
                referer: row.get(22)?,
                user_agent: row.get(23)?,
                priority: row.get(24)?,
                retry_count: row.get::<_, i64>(25)?.max(0) as u32,
                error_message: row.get(26)?,
                hls_total_segments: row.get::<_, Option<i64>>(27)?.map(|v| v.max(0) as u32),
                hls_completed_segments: row.get::<_, Option<i64>>(28)?.map(|v| v.max(0) as u32),
                created_at: DateTime::parse_from_rfc3339(&created_str)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                updated_at: DateTime::parse_from_rfc3339(&updated_str)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                completed_at: completed_str.and_then(|s| {
                    DateTime::parse_from_rfc3339(&s)
                        .ok()
                        .map(|d| d.with_timezone(&Utc))
                }),
                segments: Vec::new(),
            })
        })?;

        for row in rows {
            tasks.push(row?);
        }
        drop(stmt);

        let mut seg_stmt = conn.prepare(
            "SELECT segment_id, start_byte, current_byte, end_byte, status, retries
             FROM segments WHERE download_id = ?1 ORDER BY segment_id ASC",
        )?;

        for task in &mut tasks {
            let segs = seg_stmt
                .query_map(params![task.id], |row| {
                    let mut st = SegmentStatus::from_str(&row.get::<_, String>(4)?);
                    if st == SegmentStatus::Active {
                        st = SegmentStatus::Pending;
                    }
                    Ok(SegmentState {
                        id: row.get::<_, i64>(0)? as u32,
                        start: row.get::<_, i64>(1)?.max(0) as u64,
                        current: row.get::<_, i64>(2)?.max(0) as u64,
                        end: row.get::<_, i64>(3)?.max(0) as u64,
                        status: st,
                        speed_bps: 0,
                        worker_id: None,
                        retries: row.get::<_, i64>(5)?.max(0) as u32,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            task.segments = segs;
        }

        Ok(tasks)
    }
}
