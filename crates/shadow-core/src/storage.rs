//! SQLite persistence: browsing history, bookmarks, downloads (v0.3.2),
//! encrypted password records, per-host engine health, settings, the
//! flat session (`session_tabs`) and the vertical-tabs workspace
//! snapshot (one JSON value in `settings`).

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::engine::EngineKind;
use crate::health::HostHealth;
use crate::library::{sanitize_filename, DownloadCounts, DownloadItem, DownloadState};
use crate::tab::{SessionSnapshot, SessionTab};
use crate::url::strip_url_userinfo;
use crate::workspace::WorkspaceSnapshot;

/// The only form of a URL storage may keep or hand back for display:
/// userinfo (`user:password@`) stripped. Applied on every write and
/// on reads of rows written before stripping existed, so a password
/// embedded in a URL never reaches the DB or the UI from storage.
fn stored_url(url: &str) -> String {
    strip_url_userinfo(url.trim())
}

/// A title that is just the raw URL would re-introduce the embedded
/// password the stripped URL removed; swap it for the stripped form.
fn stored_title(title: &str, raw_url: &str, stripped_url: &str) -> String {
    if title.trim() == raw_url.trim() && raw_url.trim() != stripped_url {
        stripped_url.to_string()
    } else {
        title.to_string()
    }
}

/// The single `settings` key holding the [`WorkspaceSnapshot`] JSON.
/// One key (no new table/migration): the snapshot is always read and
/// written whole, and its tab positions refer to the `session_tabs`
/// order, so the two are saved together via
/// [`Storage::save_session_with_workspace`].
pub const WORKSPACE_SNAPSHOT_SETTING_KEY: &str = "workspace_snapshot";

/// Prefix of the `settings` keys holding per-host engine rules:
/// `host_engine_rule:<host>` -> an [`EngineKind`] name
/// (`EngineKind::as_str`), with `<host>` normalised by the writer
/// (trimmed, no trailing dot, lowercase). This is the canonical
/// spelling — UI code must build/list/delete rule keys through this
/// constant instead of duplicating the literal, so the fallback
/// offer (writer) and the settings dialog (reader) can never drift
/// apart. Enumerate rules with
/// [`Storage::list_settings_prefix`] and remove one with
/// [`Storage::delete_setting`]; note profiles written before
/// `delete_setting` existed may hold empty-string tombstones under
/// this prefix, which readers must treat as "no rule".
pub const HOST_ENGINE_RULE_SETTING_PREFIX: &str = "host_engine_rule:";

/// Ceiling on the stored snapshot JSON. A real snapshot is a few KB
/// (16 spaces, 32 groups/space, one small record per tab); anything
/// past 1 MiB is corruption or a hand-edited DB, and parsing it
/// unbounded at startup would be the actual bug.
pub const MAX_WORKSPACE_SNAPSHOT_JSON_BYTES: usize = 1 << 20;

/// Sanitise + serialise a snapshot for storage. Future-version
/// snapshots are rejected here so a save can never write a value this
/// build could not read back.
fn workspace_snapshot_json(snapshot: &WorkspaceSnapshot) -> rusqlite::Result<String> {
    let sanitized = snapshot
        .clone()
        .sanitized()
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let json = serde_json::to_string(&sanitized)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    if json.len() > MAX_WORKSPACE_SNAPSHOT_JSON_BYTES {
        return Err(rusqlite::Error::InvalidParameterName(format!(
            "workspace snapshot JSON is {} bytes, over the {MAX_WORKSPACE_SNAPSHOT_JSON_BYTES}-byte ceiling",
            json.len()
        )));
    }
    Ok(json)
}

/// Parse + sanitise stored snapshot JSON. `None` covers every
/// unusable value — corrupt/truncated JSON, wrong shape, oversized,
/// or a future snapshot version — so the caller can fall back to the
/// legacy session instead of failing startup.
fn parse_workspace_snapshot(raw: &str) -> Option<WorkspaceSnapshot> {
    if raw.len() > MAX_WORKSPACE_SNAPSHOT_JSON_BYTES {
        return None;
    }
    // Require a JSON object: serde would otherwise happily read `[]`
    // as an all-defaults struct (sequence form), turning corruption
    // into an empty workspace that shadows the legacy session.
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    if !value.is_object() {
        return None;
    }
    serde_json::from_value::<WorkspaceSnapshot>(value)
        .ok()?
        .sanitized()
        .ok()
}

/// Parse one tab's persisted shell history (`{"entries":[…],"index":n}`).
/// Anything unusable — empty, corrupt, oversized — yields an empty
/// stack. Entry URLs are userinfo-stripped on read as well as write,
/// so rows written by older builds cannot leak an embedded password.
fn parse_session_history(raw: &str) -> (Vec<crate::tab::HistoryEntry>, usize) {
    if raw.is_empty() || raw.len() > 256 * 1024 {
        return (Vec::new(), 0);
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return (Vec::new(), 0);
    };
    let Some(entries_value) = value.get("entries") else {
        return (Vec::new(), 0);
    };
    let Ok(mut entries) =
        serde_json::from_value::<Vec<crate::tab::HistoryEntry>>(entries_value.clone())
    else {
        return (Vec::new(), 0);
    };
    entries.retain(|e| SessionSnapshot::is_restorable_url(&e.url));
    if entries.len() > crate::tab::MAX_TAB_HISTORY_ENTRIES {
        let excess = entries.len() - crate::tab::MAX_TAB_HISTORY_ENTRIES;
        entries.drain(..excess);
    }
    for entry in &mut entries {
        let stripped = stored_url(&entry.url);
        entry.title = stored_title(&entry.title, &entry.url, &stripped);
        entry.url = stripped;
        entry.scroll_x = entry.scroll_x.max(0.0);
        entry.scroll_y = entry.scroll_y.max(0.0);
    }
    let index = value
        .get("index")
        .and_then(|v| v.as_u64())
        .map(|i| i as usize)
        .unwrap_or_else(|| entries.len().saturating_sub(1))
        .min(entries.len().saturating_sub(1));
    (entries, index)
}

/// Escape a user query for `LIKE ... ESCAPE '\\'` so `%`/`_` typed in the
/// history/bookmark search box match literally instead of as wildcards.
fn like_pattern(query: &str) -> String {
    let mut out = String::with_capacity(query.len() + 2);
    out.push('%');
    for c in query.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ------------------------------------------------------------- downloads
//
// Row mapping for `library::DownloadItem`. Byte counts and ids are `u64`
// in core but SQLite integers are signed 64-bit, so writes clamp to
// `i64::MAX` (a >9 EiB download is not a real case) and reads clamp
// negatives — only reachable via manual DB edits — back to 0.

const DOWNLOAD_COLUMNS: &str = "id, url, filename, mime_type, total_bytes, received_bytes, \
     state, started_at, updated_at, completed_at, error, save_path, \
     sha256, verify_status, verify_source";

fn bytes_to_i64(bytes: u64) -> i64 {
    i64::try_from(bytes).unwrap_or(i64::MAX)
}

fn i64_to_bytes(value: i64) -> u64 {
    value.max(0) as u64
}

/// Persisted download ids are positive rowids; 0 means "not yet stored"
/// in core and anything past `i64::MAX` cannot be a rowid.
fn download_rowid(id: u64) -> Option<i64> {
    i64::try_from(id).ok().filter(|&id| id > 0)
}

/// Enforce the invariants `DownloadItem`'s methods maintain, for items
/// built by struct literal (all fields are public): sanitised filename,
/// progress clamped to the known total, completed items timestamped.
fn normalized_download(item: &DownloadItem) -> DownloadItem {
    let mut item = item.clone();
    // Covers both writes and reads (`download_from_row`): a download
    // URL's embedded password is never persisted or displayed.
    item.url = stored_url(&item.url);
    item.filename = sanitize_filename(&item.filename);
    if let Some(total) = item.total_bytes {
        item.received_bytes = item.received_bytes.min(total);
    }
    if item.state == DownloadState::Completed && item.completed_at.is_none() {
        item.completed_at = Some(item.updated_at);
    }
    item
}

fn download_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DownloadItem> {
    let state_raw: String = row.get(6)?;
    let (state, unknown_state) = match DownloadState::from_str(&state_raw) {
        Some(state) => (state, None),
        // A state written by a newer build must not lose the row or fail
        // the whole list: surface it as failed (visible, retryable).
        None => (DownloadState::Failed, Some(state_raw)),
    };
    let total_bytes: Option<i64> = row.get(4)?;
    let updated_at: i64 = row.get(8)?;
    let completed_at: Option<i64> = row.get(9)?;
    let error: Option<String> = row.get(10)?;
    let item = DownloadItem {
        id: i64_to_bytes(row.get(0)?),
        url: row.get(1)?,
        filename: row.get(2)?,
        mime_type: row.get(3)?,
        total_bytes: total_bytes.map(i64_to_bytes),
        received_bytes: i64_to_bytes(row.get(5)?),
        state,
        started_at: row.get(7)?,
        updated_at,
        completed_at,
        error: error
            .or_else(|| unknown_state.map(|raw| format!("trạng thái tải xuống không rõ: {raw}"))),
        save_path: row.get(11)?,
        sha256: row.get(12)?,
        verify_status: row.get(13)?,
        verify_source: row.get(14)?,
    };
    Ok(normalized_download(&item))
}

/// Insert one download; `id = None` lets AUTOINCREMENT assign the rowid,
/// `Some(id)` preserves a core-allocated id (snapshot restore).
fn insert_download_row(
    conn: &Connection,
    item: &DownloadItem,
    id: Option<i64>,
) -> rusqlite::Result<()> {
    let item = normalized_download(item);
    conn.execute(
        &format!(
            "INSERT INTO downloads ({DOWNLOAD_COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)"
        ),
        params![
            id,
            item.url,
            item.filename,
            item.mime_type,
            item.total_bytes.map(bytes_to_i64),
            bytes_to_i64(item.received_bytes),
            item.state.as_str(),
            item.started_at,
            item.updated_at,
            item.completed_at,
            item.error,
            item.save_path,
            item.sha256,
            item.verify_status,
            item.verify_source,
        ],
    )?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub visited_at: i64,
    pub visit_count: i64,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub folder: String,
    pub added_at: i64,
    pub source: String,
}

/// Password metadata safe to show in lists; the ciphertext is never included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordRecord {
    pub id: i64,
    pub origin_url: String,
    pub username: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub source: String,
}

/// Force mode `0600` on a database file (or WAL/SHM sidecar),
/// creating it empty with that mode if absent. A missing sidecar is
/// reported as `InvalidPath` so the caller can tell "not created
/// yet" apart from a real permission failure. Symlinks are refused:
/// tightening (and then SQLite writing) through a planted link
/// would touch a file outside the data directory.
#[cfg(unix)]
fn tighten_db_file(path: &Path, create_if_missing: bool) -> rusqlite::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if path.as_os_str() == ":memory:" {
        return Ok(());
    }
    let io_err = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::NotFound {
            rusqlite::Error::InvalidPath(path.to_path_buf())
        } else {
            rusqlite::Error::ToSqlConversionFailure(Box::new(e))
        }
    };
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(rusqlite::Error::ToSqlConversionFailure(Box::new(
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "tệp cơ sở dữ liệu không phải tệp thường",
                    ),
                )));
            }
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(io_err)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Only the main DB file may be pre-created; a missing
            // sidecar is the caller's "not created yet" signal.
            if !create_if_missing {
                return Err(rusqlite::Error::InvalidPath(path.to_path_buf()));
            }
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
            {
                Ok(_) => Ok(()),
                // Lost a creation race: tighten what now exists.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                        .map_err(io_err)
                }
                Err(e) => Err(io_err(e)),
            }
        }
        Err(e) => Err(io_err(e)),
    }
}

#[cfg(not(unix))]
fn tighten_db_file(_path: &Path, _create_if_missing: bool) -> rusqlite::Result<()> {
    Ok(())
}

fn history_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    let raw_url: String = row.get(1)?;
    let url = stored_url(&raw_url);
    Ok(HistoryEntry {
        id: row.get(0)?,
        title: stored_title(&row.get::<_, String>(2)?, &raw_url, &url),
        url,
        visited_at: row.get(3)?,
        visit_count: row.get(4)?,
        source: row.get(5)?,
    })
}

fn bookmark_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Bookmark> {
    let raw_url: String = row.get(1)?;
    let url = stored_url(&raw_url);
    Ok(Bookmark {
        id: row.get(0)?,
        title: stored_title(&row.get::<_, String>(2)?, &raw_url, &url),
        url,
        folder: row.get(3)?,
        added_at: row.get(4)?,
        source: row.get(5)?,
    })
}

pub struct Storage {
    conn: Connection,
}

impl Storage {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                // A failure here surfaces again, with a clearer
                // cause, when SQLite tries to open the file.
                let _ = std::fs::create_dir_all(parent);
            }
        }
        // The DB holds history/bookmarks/usernames in plaintext plus
        // password ciphertext: owner-only (0600) regardless of umask
        // or a loose parent directory, not just when the data root
        // happens to be 0700. Pre-create/tighten before SQLite opens
        // it so there is no window with a world-readable file, and
        // tighten the WAL/SHM sidecars after init creates them.
        tighten_db_file(path, true)?;
        let storage = match Connection::open(path).and_then(Self::init) {
            Ok(s) => s,
            Err(e) => {
                // Chaos rule (poteto): half a database gone must not
                // brick the browser. Quarantine the corrupt files
                // (never delete — sqlite3 .recover can still mine
                // them) and start fresh, loudly on stderr.
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs()).unwrap_or(0);
                for suffix in ["", "-wal", "-shm"] {
                    let src = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
                    if src.exists() {
                        let dst = std::path::PathBuf::from(
                            format!("{}.corrupt-{stamp}{suffix}", path.display()));
                        let _ = std::fs::rename(&src, &dst);
                        eprintln!("[storage] DB hỏng ({e}); đã cách ly {} -> {}",
                            src.display(), dst.display());
                    }
                }
                tighten_db_file(path, true)?;
                Self::init(Connection::open(path)?)?
            }
        };
        for suffix in ["-wal", "-shm"] {
            let sidecar = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
            match tighten_db_file(&sidecar, false) {
                Ok(()) => {}
                // Sidecars may not exist yet (or were checkpointed
                // away); SQLite creates them with the DB file's mode.
                Err(rusqlite::Error::InvalidPath(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(storage)
    }

    pub fn open_in_memory() -> rusqlite::Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> rusqlite::Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL UNIQUE,
                title TEXT NOT NULL DEFAULT '',
                visited_at INTEGER NOT NULL,
                visit_count INTEGER NOT NULL DEFAULT 1,
                source TEXT NOT NULL DEFAULT 'local'
            );
            CREATE INDEX IF NOT EXISTS idx_history_visited ON history(visited_at DESC);

            CREATE TABLE IF NOT EXISTS bookmarks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                folder TEXT NOT NULL DEFAULT '',
                added_at INTEGER NOT NULL,
                source TEXT NOT NULL DEFAULT 'local',
                UNIQUE(url, title)
            );

            CREATE TABLE IF NOT EXISTS downloads (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                filename TEXT NOT NULL,
                mime_type TEXT,
                total_bytes INTEGER CHECK(total_bytes IS NULL OR total_bytes >= 0),
                received_bytes INTEGER NOT NULL DEFAULT 0 CHECK(received_bytes >= 0),
                state TEXT NOT NULL DEFAULT 'queued',
                started_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                completed_at INTEGER,
                error TEXT,
                save_path TEXT,
                sha256 TEXT,
                verify_status TEXT,
                verify_source TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_downloads_started
                ON downloads(started_at DESC, id DESC);
            CREATE INDEX IF NOT EXISTS idx_downloads_state
                ON downloads(state, started_at DESC, id DESC);

            CREATE TABLE IF NOT EXISTS passwords (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                origin_url TEXT NOT NULL,
                username TEXT NOT NULL,
                password_enc TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                source TEXT NOT NULL DEFAULT 'local',
                UNIQUE(origin_url, username)
            );

            CREATE TABLE IF NOT EXISTS engine_host_health (
                host TEXT PRIMARY KEY,
                preferred TEXT,
                failures_servo INTEGER NOT NULL DEFAULT 0,
                failures_webkit INTEGER NOT NULL DEFAULT 0,
                failures_chromium INTEGER NOT NULL DEFAULT 0,
                disabled_servo INTEGER NOT NULL DEFAULT 0,
                disabled_webkit INTEGER NOT NULL DEFAULT 0,
                disabled_chromium INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS session_tabs (
                position INTEGER PRIMARY KEY,
                url TEXT NOT NULL,
                title TEXT NOT NULL DEFAULT '',
                pinned INTEGER NOT NULL DEFAULT 0,
                is_active INTEGER NOT NULL DEFAULT 0,
                saved_at INTEGER NOT NULL DEFAULT 0,
                preference TEXT NOT NULL DEFAULT '',
                history_json TEXT NOT NULL DEFAULT ''
            );
            "#,
        )?;
        // Migration for profiles created before per-tab engine
        // preference + shell history were persisted: add the columns
        // in place, existing session rows keep working with defaults.
        let mut stmt = conn.prepare("PRAGMA table_info(session_tabs)")?;
        let columns: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        // v0.4.17 download-manager verification columns.
        {
            let mut stmt = conn.prepare("PRAGMA table_info(downloads)")?;
            let columns: Vec<String> = stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for column in ["sha256", "verify_status", "verify_source"] {
                if !columns.iter().any(|c| c == column) {
                    conn.execute_batch(&format!(
                        "ALTER TABLE downloads ADD COLUMN {column} TEXT"
                    ))?;
                }
            }
        }
        for (column, ddl) in [
            (
                "preference",
                "ALTER TABLE session_tabs ADD COLUMN preference TEXT NOT NULL DEFAULT ''",
            ),
            (
                "history_json",
                "ALTER TABLE session_tabs ADD COLUMN history_json TEXT NOT NULL DEFAULT ''",
            ),
        ] {
            if !columns.iter().any(|c| c == column) {
                conn.execute_batch(ddl)?;
            }
        }
        Ok(Self { conn })
    }

    // ---------------------------------------------------------------- history

    /// Record a local browsing visit (increments the visit count).
    /// Internal/transient URLs (`shadow://`, `about:`, `data:`,
    /// `javascript:`) are silently ignored so they never pollute history or
    /// omnibox suggestions.
    pub fn record_visit(&self, url: &str, title: &str, visited_at: i64) -> rusqlite::Result<()> {
        let lower = url.trim().to_ascii_lowercase();
        if !(lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("file://"))
        {
            return Ok(());
        }
        let stripped = stored_url(url);
        let title = stored_title(title, url, &stripped);
        self.conn.execute(
            r#"
            INSERT INTO history (url, title, visited_at, visit_count, source)
            VALUES (?1, ?2, ?3, 1, 'local')
            ON CONFLICT(url) DO UPDATE SET
                title = CASE WHEN excluded.title <> '' THEN excluded.title ELSE history.title END,
                visited_at = MAX(history.visited_at, excluded.visited_at),
                visit_count = history.visit_count + 1
            "#,
            params![stripped, title, visited_at],
        )?;
        Ok(())
    }

    /// Insert a history entry from an importer without incrementing counts.
    /// Returns true when the URL was not present before.
    pub fn import_history_entry(
        &self,
        url: &str,
        title: &str,
        visited_at: i64,
        visit_count: i64,
        source: &str,
    ) -> rusqlite::Result<bool> {
        let stripped = stored_url(url);
        let title = stored_title(title, url, &stripped);
        let existed: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM history WHERE url = ?1)",
            params![stripped],
            |row| row.get(0),
        )?;
        self.conn.execute(
            r#"
            INSERT INTO history (url, title, visited_at, visit_count, source)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(url) DO UPDATE SET
                title = CASE WHEN excluded.title <> '' THEN excluded.title ELSE history.title END,
                visited_at = MAX(history.visited_at, excluded.visited_at),
                visit_count = MAX(history.visit_count, excluded.visit_count)
            "#,
            params![stripped, title, visited_at, visit_count.max(1), source],
        )?;
        Ok(!existed)
    }

    pub fn history(
        &self,
        limit: usize,
        query: Option<&str>,
    ) -> rusqlite::Result<Vec<HistoryEntry>> {
        let limit = limit as i64;
        match query.map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => {
                let pattern = like_pattern(q);
                let mut stmt = self.conn.prepare(
                    "SELECT id, url, title, visited_at, visit_count, source FROM history
                     WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
                     ORDER BY visited_at DESC, id DESC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![pattern, limit], history_from_row)?;
                rows.collect()
            }
            None => {
                let mut stmt = self.conn.prepare(
                    "SELECT id, url, title, visited_at, visit_count, source FROM history
                     ORDER BY visited_at DESC, id DESC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![limit], history_from_row)?;
                rows.collect()
            }
        }
    }

    pub fn clear_history(&self) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM history", [])?;
        Ok(())
    }

    pub fn delete_history_entry(&self, id: i64) -> rusqlite::Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM history WHERE id = ?1", params![id])?
            > 0)
    }

    pub fn delete_history_url(&self, url: &str) -> rusqlite::Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM history WHERE url = ?1 OR url = ?2",
            params![stored_url(url), url.trim()],
        )? > 0)
    }

    /// Bound history growth: drop entries last visited before
    /// `older_than` (when > 0), then keep at most `max_rows` newest.
    /// Returns how many rows were removed.
    pub fn prune_history(&self, max_rows: usize, older_than: i64) -> rusqlite::Result<usize> {
        let mut removed = 0usize;
        if older_than > 0 {
            removed += self.conn.execute(
                "DELETE FROM history WHERE visited_at < ?1",
                params![older_than],
            )?;
        }
        removed += self.conn.execute(
            "DELETE FROM history WHERE id NOT IN
             (SELECT id FROM history ORDER BY visited_at DESC, id DESC LIMIT ?1)",
            params![max_rows as i64],
        )?;
        Ok(removed)
    }

    /// Omnibox suggestions: history matching `query`, most-visited first,
    /// then most recent. Empty query returns the most recent entries.
    pub fn history_suggestions(
        &self,
        query: &str,
        limit: usize,
    ) -> rusqlite::Result<Vec<HistoryEntry>> {
        let q = query.trim();
        if q.is_empty() {
            let mut stmt = self.conn.prepare(
                "SELECT id, url, title, visited_at, visit_count, source FROM history
                 ORDER BY visited_at DESC, id DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], history_from_row)?;
            rows.collect()
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, url, title, visited_at, visit_count, source FROM history
                 WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
                 ORDER BY visit_count DESC, visited_at DESC, id DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![like_pattern(q), limit as i64], history_from_row)?;
            rows.collect()
        }
    }

    // -------------------------------------------------------------- bookmarks

    /// Add a bookmark if missing; returns its id. Existing rows keep their id.
    pub fn add_bookmark(
        &self,
        url: &str,
        title: &str,
        folder: &str,
        added_at: i64,
        source: &str,
    ) -> rusqlite::Result<i64> {
        let stripped = stored_url(url);
        let title = stored_title(title, url, &stripped);
        // One bookmark per URL: adding an existing URL returns its id and
        // refreshes the title/folder instead of creating a near-duplicate.
        if let Some(id) = self.find_bookmark_by_url(&stripped)? {
            self.conn.execute(
                "UPDATE bookmarks SET title = ?1, folder = CASE WHEN ?2 <> '' THEN ?2 ELSE folder END WHERE id = ?3",
                params![title, folder, id],
            )?;
            return Ok(id);
        }
        self.conn.execute(
            "INSERT INTO bookmarks (url, title, folder, added_at, source) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![stripped, title, folder, added_at, source],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Import a bookmark; returns true when a new row was created.
    pub fn import_bookmark(
        &self,
        url: &str,
        title: &str,
        folder: &str,
        added_at: i64,
        source: &str,
    ) -> rusqlite::Result<bool> {
        let stripped = stored_url(url);
        let title = stored_title(title, url, &stripped);
        let changed = self.conn.execute(
            "INSERT OR IGNORE INTO bookmarks (url, title, folder, added_at, source) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![stripped, title, folder, added_at, source],
        )?;
        Ok(changed > 0)
    }

    pub fn list_bookmarks(&self, query: Option<&str>) -> rusqlite::Result<Vec<Bookmark>> {
        match query.map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => {
                let pattern = like_pattern(q);
                let mut stmt = self.conn.prepare(
                    "SELECT id, url, title, folder, added_at, source FROM bookmarks
                     WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\' OR folder LIKE ?1 ESCAPE '\\'
                     ORDER BY added_at DESC, id DESC",
                )?;
                let rows = stmt.query_map(params![pattern], bookmark_from_row)?;
                rows.collect()
            }
            None => {
                let mut stmt = self.conn.prepare(
                    "SELECT id, url, title, folder, added_at, source FROM bookmarks
                     ORDER BY added_at DESC, id DESC",
                )?;
                let rows = stmt.query_map([], bookmark_from_row)?;
                rows.collect()
            }
        }
    }

    pub fn find_bookmark_by_url(&self, url: &str) -> rusqlite::Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT id FROM bookmarks WHERE url = ?1 OR url = ?2 ORDER BY id LIMIT 1",
                params![stored_url(url), url.trim()],
                |row| row.get(0),
            )
            .optional()
    }

    pub fn delete_bookmark(&self, id: i64) -> rusqlite::Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM bookmarks WHERE id = ?1", params![id])?
            > 0)
    }

    pub fn is_bookmarked(&self, url: &str) -> rusqlite::Result<bool> {
        Ok(self.find_bookmark_by_url(url)?.is_some())
    }

    /// Star-button behaviour: bookmark `url` if absent, remove it if present.
    /// Returns true when the URL is bookmarked after the call.
    pub fn toggle_bookmark(&self, url: &str, title: &str, added_at: i64) -> rusqlite::Result<bool> {
        if let Some(id) = self.find_bookmark_by_url(url)? {
            self.delete_bookmark(id)?;
            Ok(false)
        } else {
            self.add_bookmark(url, title, "", added_at, "local")?;
            Ok(true)
        }
    }

    // -------------------------------------------------------------- downloads
    //
    // v0.3.2 persistence for `library::DownloadItem`. Two write shapes:
    // per-item CRUD for engine callbacks (`create_download` /
    // `update_download` / `record_download_progress`), and
    // `replace_downloads` to persist a whole `DownloadList` snapshot
    // atomically. Reads come in panel order (`list_downloads`, newest
    // first) and restore order (`load_downloads`, oldest first, ready
    // for `DownloadList::from_items`).

    /// Insert a new download and return its assigned id (`item.id` is
    /// ignored; store the returned id back into the item). The filename
    /// is sanitised and progress clamped to the known total.
    pub fn create_download(&self, item: &DownloadItem) -> rusqlite::Result<u64> {
        insert_download_row(&self.conn, item, None)?;
        Ok(i64_to_bytes(self.conn.last_insert_rowid()))
    }

    /// Overwrite the stored row for `item.id`. Returns false when no such
    /// download exists (deleted, or never created) instead of inserting.
    pub fn update_download(&self, item: &DownloadItem) -> rusqlite::Result<bool> {
        let Some(id) = download_rowid(item.id) else {
            return Ok(false);
        };
        let item = normalized_download(item);
        let changed = self.conn.execute(
            "UPDATE downloads SET url = ?2, filename = ?3, mime_type = ?4,
                 total_bytes = ?5, received_bytes = ?6, state = ?7,
                 started_at = ?8, updated_at = ?9, completed_at = ?10,
                 error = ?11, save_path = ?12, sha256 = ?13,
                 verify_status = ?14, verify_source = ?15
             WHERE id = ?1",
            params![
                id,
                item.url,
                item.filename,
                item.mime_type,
                item.total_bytes.map(bytes_to_i64),
                bytes_to_i64(item.received_bytes),
                item.state.as_str(),
                item.started_at,
                item.updated_at,
                item.completed_at,
                item.error,
                item.save_path,
                item.sha256,
                item.verify_status,
                item.verify_source,
            ],
        )?;
        Ok(changed > 0)
    }

    /// Replace the whole persisted snapshot in one transaction, preserving
    /// item ids (so a restored `DownloadList` keeps allocating past them).
    /// An empty slice clears the table. Duplicate or invalid (0 /
    /// oversized) ids fail the call and leave the previous snapshot
    /// untouched — a crash or bad snapshot can never half-apply.
    pub fn replace_downloads(&self, items: &[DownloadItem]) -> rusqlite::Result<()> {
        let mut ids = Vec::with_capacity(items.len());
        for item in items {
            match download_rowid(item.id) {
                Some(id) => ids.push(id),
                None => {
                    return Err(rusqlite::Error::InvalidParameterName(format!(
                        "download id {} cannot be persisted; create the download first",
                        item.id
                    )))
                }
            }
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM downloads", [])?;
        for (item, id) in items.iter().zip(ids) {
            insert_download_row(&tx, item, Some(id))?;
        }
        tx.commit()
    }

    pub fn get_download(&self, id: u64) -> rusqlite::Result<Option<DownloadItem>> {
        let Some(id) = download_rowid(id) else {
            return Ok(None);
        };
        self.conn
            .query_row(
                &format!("SELECT {DOWNLOAD_COLUMNS} FROM downloads WHERE id = ?1"),
                params![id],
                download_from_row,
            )
            .optional()
    }

    /// All downloads oldest first — the restore order for
    /// `DownloadList::from_items`, whose panel iteration reverses it.
    pub fn load_downloads(&self) -> rusqlite::Result<Vec<DownloadItem>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {DOWNLOAD_COLUMNS} FROM downloads ORDER BY started_at ASC, id ASC"
        ))?;
        let rows = stmt.query_map([], download_from_row)?;
        rows.collect()
    }

    /// Downloads newest first for the panel; `query` matches filename or
    /// URL literally (`%`/`_` are not wildcards). `limit == 0` is
    /// unlimited, matching the library search convention.
    pub fn list_downloads(
        &self,
        limit: usize,
        query: Option<&str>,
    ) -> rusqlite::Result<Vec<DownloadItem>> {
        let limit = if limit == 0 {
            -1
        } else {
            limit.min(i64::MAX as usize) as i64
        };
        match query.map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => {
                let mut stmt = self.conn.prepare(&format!(
                    "SELECT {DOWNLOAD_COLUMNS} FROM downloads
                     WHERE filename LIKE ?1 ESCAPE '\\' OR url LIKE ?1 ESCAPE '\\'
                     ORDER BY started_at DESC, id DESC LIMIT ?2"
                ))?;
                let rows = stmt.query_map(params![like_pattern(q), limit], download_from_row)?;
                rows.collect()
            }
            None => {
                let mut stmt = self.conn.prepare(&format!(
                    "SELECT {DOWNLOAD_COLUMNS} FROM downloads
                     ORDER BY started_at DESC, id DESC LIMIT ?1"
                ))?;
                let rows = stmt.query_map(params![limit], download_from_row)?;
                rows.collect()
            }
        }
    }

    /// Record engine progress without rewriting the whole row. Mirrors
    /// `DownloadItem::record_progress` in SQL: monotonic (a stale callback
    /// cannot rewind), clamped to the known total, and a queued download
    /// receiving bytes becomes active. Returns false when the download is
    /// missing or not queued/active (paused/terminal rows are untouched).
    pub fn record_download_progress(
        &self,
        id: u64,
        received_bytes: u64,
        updated_at: i64,
    ) -> rusqlite::Result<bool> {
        let Some(id) = download_rowid(id) else {
            return Ok(false);
        };
        let changed = self.conn.execute(
            "UPDATE downloads SET
                 received_bytes = CASE
                     WHEN total_bytes IS NOT NULL
                         THEN MIN(MAX(received_bytes, ?2), total_bytes)
                     ELSE MAX(received_bytes, ?2)
                 END,
                 state = CASE WHEN state = 'queued' THEN 'active' ELSE state END,
                 updated_at = MAX(updated_at, ?3)
             WHERE id = ?1 AND state IN ('queued', 'active')",
            params![id, bytes_to_i64(received_bytes), updated_at],
        )?;
        Ok(changed > 0)
    }

    /// Startup recovery: downloads left `active` by a previous process
    /// have no engine stream anymore, so park them as paused (resumable
    /// when the server supports ranges) instead of showing them stuck at
    /// "downloading" forever. Queued rows stay queued and can start
    /// afresh. Returns how many were parked.
    pub fn mark_interrupted_downloads(&self, now: i64) -> rusqlite::Result<usize> {
        Ok(self.conn.execute(
            "UPDATE downloads SET state = 'paused',
                 updated_at = MAX(updated_at, ?1),
                 error = COALESCE(error, 'Tải xuống bị gián đoạn khi trình duyệt đóng')
             WHERE state = 'active'",
            params![now],
        )?)
    }

    /// Per-state counts for the toolbar badge / panel header. Rows with a
    /// state this build does not know count as failed, matching reads.
    pub fn download_counts(&self) -> rusqlite::Result<DownloadCounts> {
        let mut stmt = self
            .conn
            .prepare("SELECT state, COUNT(*) FROM downloads GROUP BY state")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut counts = DownloadCounts::default();
        for row in rows {
            let (state, n) = row?;
            let n = n.max(0) as usize;
            match DownloadState::from_str(&state) {
                Some(DownloadState::Queued) => counts.queued += n,
                Some(DownloadState::Active) => counts.active += n,
                Some(DownloadState::Paused) => counts.paused += n,
                Some(DownloadState::Completed) => counts.completed += n,
                Some(DownloadState::Cancelled) => counts.cancelled += n,
                Some(DownloadState::Failed) | None => counts.failed += n,
            }
        }
        Ok(counts)
    }

    pub fn delete_download(&self, id: u64) -> rusqlite::Result<bool> {
        let Some(id) = download_rowid(id) else {
            return Ok(false);
        };
        Ok(self
            .conn
            .execute("DELETE FROM downloads WHERE id = ?1", params![id])?
            > 0)
    }

    /// "Clear finished": drop completed/cancelled rows, keep failed ones
    /// so the user can still retry — same rule as
    /// `DownloadList::clear_finished`. Returns how many were removed.
    /// Only the records go; files on disk are the caller's business.
    pub fn clear_finished_downloads(&self) -> rusqlite::Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM downloads WHERE state IN ('completed', 'cancelled')",
            [],
        )?)
    }

    /// Drop every download record (files on disk are untouched).
    /// Returns how many were removed.
    pub fn clear_downloads(&self) -> rusqlite::Result<usize> {
        Ok(self.conn.execute("DELETE FROM downloads", [])?)
    }

    // -------------------------------------------------------------- passwords

    /// Insert or update a password record. Returns true if it was newly added.
    pub fn upsert_password(
        &self,
        origin_url: &str,
        username: &str,
        password_enc: &str,
        now: i64,
        source: &str,
    ) -> rusqlite::Result<bool> {
        let origin_url = stored_url(origin_url);
        let existed: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM passwords WHERE origin_url = ?1 AND username = ?2)",
            params![origin_url, username],
            |row| row.get(0),
        )?;
        self.conn.execute(
            r#"
            INSERT INTO passwords (origin_url, username, password_enc, created_at, updated_at, source)
            VALUES (?1, ?2, ?3, ?4, ?4, ?5)
            ON CONFLICT(origin_url, username) DO UPDATE SET
                password_enc = excluded.password_enc,
                updated_at = excluded.updated_at,
                source = excluded.source
            "#,
            params![origin_url, username, password_enc, now, source],
        )?;
        Ok(!existed)
    }

    pub fn list_passwords(&self) -> rusqlite::Result<Vec<PasswordRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, origin_url, username, created_at, updated_at, source FROM passwords ORDER BY origin_url, username",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(PasswordRecord {
                id: row.get(0)?,
                origin_url: stored_url(&row.get::<_, String>(1)?),
                username: row.get(2)?,
                created_at: row.get(3)?,
                updated_at: row.get(4)?,
                source: row.get(5)?,
            })
        })?;
        rows.collect()
    }

    /// Returns the encrypted blob for one record. Callers must decrypt through
    /// the vault and should not log the result.
    pub fn password_ciphertext(&self, id: i64) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT password_enc FROM passwords WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
    }

    pub fn delete_password(&self, id: i64) -> rusqlite::Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM passwords WHERE id = ?1", params![id])?
            > 0)
    }

    pub fn password_count(&self) -> rusqlite::Result<i64> {
        self.conn
            .query_row("SELECT COUNT(*) FROM passwords", [], |row| row.get(0))
    }

    // ----------------------------------------------------------------- health

    pub fn load_host_health(&self, host: &str) -> rusqlite::Result<Option<HostHealth>> {
        self.conn
            .query_row(
                r#"
                SELECT host, preferred, failures_servo, failures_webkit, failures_chromium,
                       disabled_servo, disabled_webkit, disabled_chromium, updated_at
                FROM engine_host_health WHERE host = ?1
                "#,
                params![host.to_ascii_lowercase()],
                |row| {
                    let preferred: Option<String> = row.get(1)?;
                    let f_servo: i64 = row.get(2)?;
                    let f_webkit: i64 = row.get(3)?;
                    let f_chromium: i64 = row.get(4)?;
                    let d_servo: i64 = row.get(5)?;
                    let d_webkit: i64 = row.get(6)?;
                    let d_chromium: i64 = row.get(7)?;
                    Ok(HostHealth {
                        host: row.get(0)?,
                        preferred: preferred.as_deref().and_then(EngineKind::parse),
                        failures: [
                            f_servo.max(0) as u32,
                            f_webkit.max(0) as u32,
                            f_chromium.max(0) as u32,
                        ],
                        disabled_until: [d_servo, d_webkit, d_chromium],
                        updated_at: row.get(8)?,
                    })
                },
            )
            .optional()
    }

    pub fn save_host_health(&self, health: &HostHealth) -> rusqlite::Result<()> {
        self.conn.execute(
            r#"
            INSERT INTO engine_host_health (
                host, preferred, failures_servo, failures_webkit, failures_chromium,
                disabled_servo, disabled_webkit, disabled_chromium, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(host) DO UPDATE SET
                preferred = excluded.preferred,
                failures_servo = excluded.failures_servo,
                failures_webkit = excluded.failures_webkit,
                failures_chromium = excluded.failures_chromium,
                disabled_servo = excluded.disabled_servo,
                disabled_webkit = excluded.disabled_webkit,
                disabled_chromium = excluded.disabled_chromium,
                updated_at = excluded.updated_at
            "#,
            params![
                health.host.to_ascii_lowercase(),
                health.preferred.map(|e| e.as_str().to_string()),
                health.failures[0] as i64,
                health.failures[1] as i64,
                health.failures[2] as i64,
                health.disabled_until[0],
                health.disabled_until[1],
                health.disabled_until[2],
                health.updated_at,
            ],
        )?;
        Ok(())
    }

    // --------------------------------------------------------------- settings

    pub fn get_setting(&self, key: &str) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Write several settings atomically: a crash mid-save can never leave
    /// a half-old/half-new configuration behind.
    pub fn set_settings(&self, pairs: &[(&str, &str)]) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for (key, value) in pairs {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        tx.commit()
    }

    /// Every setting whose key starts with `prefix`, as full
    /// `(key, value)` pairs ordered by key — e.g. all per-host
    /// engine rules via [`HOST_ENGINE_RULE_SETTING_PREFIX`], without
    /// having to guess candidate hosts from history first.
    ///
    /// The prefix matches literally and case-sensitively: `%`, `_`
    /// and `\` in it are ordinary characters, not `LIKE` wildcards
    /// (hence `substr` comparison instead of `LIKE`, which is also
    /// ASCII case-insensitive in SQLite). An empty prefix lists the
    /// whole table. Values are returned raw — including empty
    /// tombstones left by older builds — so callers validate them
    /// (e.g. `EngineKind::parse` for host rules) rather than
    /// assuming every row under a prefix is meaningful.
    pub fn list_settings_prefix(&self, prefix: &str) -> rusqlite::Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT key, value FROM settings
             WHERE substr(key, 1, length(?1)) = ?1
             ORDER BY key",
        )?;
        let rows = stmt.query_map(params![prefix], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.collect()
    }

    /// Delete one setting. Returns true when a row was present.
    /// A single `DELETE` is atomic on its own, so no explicit
    /// transaction is needed; use [`Self::delete_settings`] to
    /// remove several keys all-or-nothing. This replaces the old
    /// "write an empty value" tombstone for clearing a host rule.
    pub fn delete_setting(&self, key: &str) -> rusqlite::Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM settings WHERE key = ?1", params![key])?
            > 0)
    }

    /// Delete several settings in one transaction: either every
    /// listed key is removed or (on error) none is, so a failure
    /// mid-batch can never leave a half-cleared configuration.
    /// Returns how many rows were actually present and removed;
    /// missing or repeated keys simply do not count.
    pub fn delete_settings(&self, keys: &[&str]) -> rusqlite::Result<usize> {
        let tx = self.conn.unchecked_transaction()?;
        let mut removed = 0usize;
        for key in keys {
            removed += tx.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
        }
        tx.commit()?;
        Ok(removed)
    }

    // ---------------------------------------------------------------- session

    /// Replace the persisted session atomically. An empty snapshot clears
    /// the stored session (clean exit with no tabs to restore).
    ///
    /// Prefer [`Self::save_session_with_workspace`] once a workspace
    /// exists: workspace tab positions refer to this session's order,
    /// so saving one without the other can leave a stale snapshot
    /// pointing at unrelated tabs.
    pub fn save_session(&self, snapshot: &SessionSnapshot) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        Self::replace_session_rows(&tx, snapshot)?;
        tx.commit()
    }

    fn replace_session_rows(conn: &Connection, snapshot: &SessionSnapshot) -> rusqlite::Result<()> {
        conn.execute("DELETE FROM session_tabs", [])?;
        for (i, tab) in snapshot.tabs.iter().enumerate() {
            // Shell history rides as one JSON value; URLs get the same
            // userinfo stripping as every other stored URL, and the
            // stack is capped so a hand-edited session cannot bloat.
            let history: Vec<crate::tab::HistoryEntry> = tab
                .history
                .iter()
                .rev()
                .take(crate::tab::MAX_TAB_HISTORY_ENTRIES)
                .rev()
                .map(|e| crate::tab::HistoryEntry {
                    url: stored_url(&e.url),
                    title: stored_title(&e.title, &e.url, &stored_url(&e.url)),
                    scroll_x: e.scroll_x.max(0.0),
                    scroll_y: e.scroll_y.max(0.0),
                })
                .collect();
            let history_json = if history.is_empty() {
                String::new()
            } else {
                serde_json::to_string(&serde_json::json!({
                    "entries": history,
                    "index": tab.history_index.min(history.len() - 1),
                }))
                .unwrap_or_default()
            };
            conn.execute(
                "INSERT INTO session_tabs (position, url, title, pinned, is_active, saved_at,
                                           preference, history_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    i as i64,
                    stored_url(&tab.url),
                    stored_title(&tab.title, &tab.url, &stored_url(&tab.url)),
                    tab.pinned as i64,
                    (i == snapshot.active_index) as i64,
                    snapshot.saved_at,
                    tab.preference.trim().to_ascii_lowercase(),
                    history_json,
                ],
            )?;
        }
        Ok(())
    }

    /// Load the persisted session, if any. Returns `None` when no session
    /// was saved (first run or after [`Self::clear_session`]).
    pub fn load_session(&self) -> rusqlite::Result<Option<SessionSnapshot>> {
        let mut stmt = self.conn.prepare(
            "SELECT url, title, pinned, is_active, saved_at, preference, history_json
             FROM session_tabs ORDER BY position",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)? != 0,
                row.get::<_, i64>(3)? != 0,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
            ))
        })?;
        let mut tabs = Vec::new();
        let mut active_index = 0usize;
        let mut saved_at = 0i64;
        for row in rows {
            let (url, title, pinned, is_active, at, preference, history_json) = row?;
            if is_active {
                active_index = tabs.len();
            }
            saved_at = saved_at.max(at);
            let stripped = stored_url(&url);
            let title = stored_title(&title, &url, &stripped);
            // Corrupt/oversized history JSON degrades to "no stack",
            // never to a failed startup.
            let (history, history_index) = parse_session_history(&history_json);
            tabs.push(SessionTab {
                url: stripped,
                title,
                pinned,
                preference,
                history,
                history_index,
            });
        }
        if tabs.is_empty() {
            return Ok(None);
        }
        Ok(Some(SessionSnapshot {
            tabs,
            active_index,
            saved_at,
        }))
    }

    pub fn clear_session(&self) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM session_tabs", [])?;
        Ok(())
    }

    // -------------------------------------------------------------- workspace
    //
    // The workspace snapshot lives as JSON under one `settings` key
    // (`WORKSPACE_SNAPSHOT_SETTING_KEY`); no new table, so old
    // profiles need no migration. Its tab positions index into the
    // `session_tabs` order — the two must be written together
    // (`save_session_with_workspace`) or a crash between writes
    // leaves placements pointing at the wrong tabs.

    /// Persist the workspace snapshot (sanitised first, so the stored
    /// JSON is always clean). A future-version or oversized snapshot
    /// is rejected and the previously stored value is left untouched.
    pub fn save_workspace_snapshot(&self, snapshot: &WorkspaceSnapshot) -> rusqlite::Result<()> {
        let json = workspace_snapshot_json(snapshot)?;
        self.set_setting(WORKSPACE_SNAPSHOT_SETTING_KEY, &json)
    }

    /// Load the workspace snapshot, sanitised and pruned to the saved
    /// session length.
    ///
    /// Backward compatibility / corruption policy — this never fails
    /// startup over a bad snapshot value:
    /// - stored JSON parses and sanitises → that snapshot;
    /// - key absent (pre-workspace profile), corrupt/truncated/
    ///   oversized JSON, or a future snapshot version → a workspace
    ///   synthesised from the legacy flat session
    ///   ([`WorkspaceSnapshot::from_legacy_session`]: default space,
    ///   pins and active tab preserved), or `None` when there is no
    ///   session either;
    /// - an unusable stored value is left in place, not deleted: a
    ///   future-version snapshot survives a downgrade-then-upgrade,
    ///   and the next successful save overwrites it anyway.
    ///
    /// A stored snapshot with no session is returned unpruned —
    /// spaces/groups are the user's organisation even with no tabs
    /// to restore, and `Workspace::from_snapshot` drops the dangling
    /// tab placements.
    pub fn load_workspace_snapshot(&self) -> rusqlite::Result<Option<WorkspaceSnapshot>> {
        let session = self.load_session()?;
        if let Some(raw) = self.get_setting(WORKSPACE_SNAPSHOT_SETTING_KEY)? {
            if let Some(mut snapshot) = parse_workspace_snapshot(&raw) {
                if let Some(session) = &session {
                    snapshot.prune_to_tab_count(session.tabs.len());
                }
                return Ok(Some(snapshot));
            }
            // Corrupt / oversized / future version: fall through to
            // the legacy session, stored value untouched.
        }
        Ok(session.as_ref().map(WorkspaceSnapshot::from_legacy_session))
    }

    /// Delete the stored workspace snapshot. Returns true when a
    /// value was present. Note the next
    /// [`Self::load_workspace_snapshot`] still synthesises a default
    /// workspace from any saved session — clearing removes the
    /// user's spaces/groups/splits, not their tabs.
    pub fn clear_workspace_snapshot(&self) -> rusqlite::Result<bool> {
        self.delete_setting(WORKSPACE_SNAPSHOT_SETTING_KEY)
    }

    /// Save session + workspace in one transaction — the write path
    /// the UI should use, since workspace tab positions index into
    /// the session order and the pair must never be observed
    /// half-updated. `workspace: None` deletes any stored snapshot
    /// (a session saved without its workspace must not keep stale
    /// placements). The snapshot is validated/serialised before the
    /// transaction opens, so a rejected snapshot leaves both the old
    /// session and the old workspace untouched.
    pub fn save_session_with_workspace(
        &self,
        session: &SessionSnapshot,
        workspace: Option<&WorkspaceSnapshot>,
    ) -> rusqlite::Result<()> {
        let json = workspace.map(workspace_snapshot_json).transpose()?;
        let tx = self.conn.unchecked_transaction()?;
        Self::replace_session_rows(&tx, session)?;
        match json {
            Some(json) => {
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![WORKSPACE_SNAPSHOT_SETTING_KEY, json],
                )?;
            }
            None => {
                tx.execute(
                    "DELETE FROM settings WHERE key = ?1",
                    params![WORKSPACE_SNAPSHOT_SETTING_KEY],
                )?;
            }
        }
        tx.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::HostHealth;

    #[test]
    fn history_roundtrip_and_increment() {
        let s = Storage::open_in_memory().unwrap();
        s.record_visit("https://example.com/", "Example", 100)
            .unwrap();
        s.record_visit("https://example.com/", "Example mới", 200)
            .unwrap();
        s.record_visit("https://docs.rs/", "docs.rs", 150).unwrap();
        let all = s.history(10, None).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].url, "https://example.com/");
        assert_eq!(all[0].title, "Example mới");
        assert_eq!(all[0].visit_count, 2);
        assert_eq!(all[0].visited_at, 200);
        let filtered = s.history(10, Some("docs")).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].url, "https://docs.rs/");
        s.clear_history().unwrap();
        assert!(s.history(10, None).unwrap().is_empty());
    }

    #[test]
    fn imported_history_does_not_increment_counts() {
        let s = Storage::open_in_memory().unwrap();
        assert!(s
            .import_history_entry("https://a.example/", "A", 50, 7, "chrome")
            .unwrap());
        assert!(!s
            .import_history_entry("https://a.example/", "A2", 60, 3, "chrome")
            .unwrap());
        let rows = s.history(10, None).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "A2");
        assert_eq!(rows[0].visit_count, 7);
        assert_eq!(rows[0].visited_at, 60);
        assert_eq!(rows[0].source, "chrome");
    }

    #[test]
    fn bookmarks_dedupe_and_toggle() {
        let s = Storage::open_in_memory().unwrap();
        let id = s
            .add_bookmark("https://example.com/", "Example", "", 10, "local")
            .unwrap();
        let again = s
            .add_bookmark("https://example.com/", "Example", "", 11, "local")
            .unwrap();
        assert_eq!(id, again);
        let renamed = s
            .add_bookmark("https://example.com/", "Example 2", "", 12, "local")
            .unwrap();
        assert_eq!(id, renamed);
        assert_eq!(s.list_bookmarks(None).unwrap().len(), 1);
        assert_eq!(s.list_bookmarks(None).unwrap()[0].title, "Example 2");
        assert_eq!(
            s.find_bookmark_by_url("https://example.com/").unwrap(),
            Some(id)
        );
        assert!(s.delete_bookmark(id).unwrap());
        assert_eq!(
            s.find_bookmark_by_url("https://example.com/").unwrap(),
            None
        );
        assert!(s
            .import_bookmark("https://a.example/", "A", "Bar", 1, "chrome")
            .unwrap());
        assert!(!s
            .import_bookmark("https://a.example/", "A", "Bar", 1, "chrome")
            .unwrap());
        assert_eq!(s.list_bookmarks(Some("Bar")).unwrap().len(), 1);
    }

    #[test]
    fn passwords_store_and_dedupe() {
        let s = Storage::open_in_memory().unwrap();
        assert!(s
            .upsert_password("https://a.example", "alice", "enc1", 10, "chrome")
            .unwrap());
        assert!(!s
            .upsert_password("https://a.example", "alice", "enc2", 20, "chrome")
            .unwrap());
        assert!(s
            .upsert_password("https://b.example", "bob", "enc3", 30, "local")
            .unwrap());
        let list = s.list_passwords().unwrap();
        assert_eq!(list.len(), 2);
        let alice = list.iter().find(|p| p.username == "alice").unwrap();
        assert_eq!(
            s.password_ciphertext(alice.id).unwrap().as_deref(),
            Some("enc2")
        );
        let json = serde_json::to_string(&list).unwrap();
        assert!(
            !json.contains("enc2"),
            "metadata listing must not leak ciphertext"
        );
        assert!(s.delete_password(alice.id).unwrap());
        assert_eq!(s.password_count().unwrap(), 1);
    }

    #[test]
    fn health_roundtrip() {
        let s = Storage::open_in_memory().unwrap();
        assert!(s.load_host_health("example.com").unwrap().is_none());
        let mut h = HostHealth::new("example.com");
        h.record_failure(EngineKind::Servo, 100);
        h.record_success(EngineKind::WebKit, 101);
        h.record_failure(EngineKind::Servo, 102);
        s.save_host_health(&h).unwrap();
        let loaded = s.load_host_health("EXAMPLE.COM").unwrap().unwrap();
        assert_eq!(loaded, h);
        assert_eq!(loaded.preferred, Some(EngineKind::WebKit));
        assert!(loaded.is_disabled(EngineKind::Servo, 103));
    }

    #[test]
    fn session_roundtrip_replace_and_clear() {
        let s = Storage::open_in_memory().unwrap();
        assert!(s.load_session().unwrap().is_none());
        let snap = SessionSnapshot {
            tabs: vec![
                SessionTab {
                    url: "https://a.example/".into(),
                    title: "A".into(),
                    pinned: true,
                    ..Default::default()
                },
                SessionTab {
                    url: "https://b.example/".into(),
                    title: "B".into(),
                    pinned: false,
                    ..Default::default()
                },
                SessionTab {
                    url: "shadow://home".into(),
                    title: "Tab mới".into(),
                    pinned: false,
                    ..Default::default()
                },
            ],
            active_index: 1,
            saved_at: 1234,
        };
        s.save_session(&snap).unwrap();
        assert_eq!(s.load_session().unwrap(), Some(snap));
        // Saving again replaces, never appends.
        let snap2 = SessionSnapshot {
            tabs: vec![SessionTab {
                url: "https://c.example/".into(),
                title: "C".into(),
                pinned: false,
                ..Default::default()
            }],
            active_index: 0,
            saved_at: 2000,
        };
        s.save_session(&snap2).unwrap();
        assert_eq!(s.load_session().unwrap(), Some(snap2));
        s.clear_session().unwrap();
        assert!(s.load_session().unwrap().is_none());
    }

    #[test]
    fn session_persists_engine_preference_and_shell_history() {
        let s = Storage::open_in_memory().unwrap();
        let snap = SessionSnapshot {
            tabs: vec![SessionTab {
                url: "https://b.example/".into(),
                title: "B".into(),
                pinned: false,
                preference: "chromium".into(),
                history: vec![
                    crate::tab::HistoryEntry {
                        url: "https://a.example/".into(),
                        title: "A".into(),
                        scroll_x: 0.0,
                        scroll_y: 120.0,
                    },
                    crate::tab::HistoryEntry {
                        url: "https://b.example/".into(),
                        title: "B".into(),
                        scroll_x: 0.0,
                        scroll_y: 640.0,
                    },
                ],
                history_index: 1,
            }],
            active_index: 0,
            saved_at: 42,
        };
        s.save_session(&snap).unwrap();
        assert_eq!(s.load_session().unwrap(), Some(snap));
    }

    #[test]
    fn old_session_schema_migrates_in_place() {
        // A profile DB from before preference/history columns existed.
        let dir = std::env::temp_dir().join(format!("shadow-old-db-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("shadowbrowser.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE session_tabs (
                    position INTEGER PRIMARY KEY,
                    url TEXT NOT NULL,
                    title TEXT NOT NULL DEFAULT '',
                    pinned INTEGER NOT NULL DEFAULT 0,
                    is_active INTEGER NOT NULL DEFAULT 0,
                    saved_at INTEGER NOT NULL DEFAULT 0
                );
                INSERT INTO session_tabs VALUES (0, 'https://old.example/', 'Old', 1, 1, 99);",
            )
            .unwrap();
        }
        let s = Storage::open(&db).unwrap();
        let loaded = s.load_session().unwrap().unwrap();
        assert_eq!(loaded.tabs.len(), 1);
        assert_eq!(loaded.tabs[0].url, "https://old.example/");
        assert!(loaded.tabs[0].pinned);
        assert_eq!(loaded.tabs[0].preference, "");
        assert!(loaded.tabs[0].history.is_empty());
        // And the migrated DB accepts the new fields.
        let mut snap = loaded.clone();
        snap.tabs[0].preference = "webkit".into();
        s.save_session(&snap).unwrap();
        assert_eq!(
            s.load_session().unwrap().unwrap().tabs[0].preference,
            "webkit"
        );
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn history_ignores_internal_urls_and_like_wildcards_are_literal() {
        let s = Storage::open_in_memory().unwrap();
        s.record_visit("shadow://home", "Home", 1).unwrap();
        s.record_visit("about:blank", "", 2).unwrap();
        s.record_visit("javascript:alert(1)", "", 3).unwrap();
        s.record_visit("https://example.com/100%_done", "Pct", 4)
            .unwrap();
        s.record_visit("https://example.com/other", "Other", 5)
            .unwrap();
        assert_eq!(s.history(10, None).unwrap().len(), 2);
        // "%_" in the query must match literally, not as wildcards.
        let hits = s.history(10, Some("100%_")).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].url.contains("100%_done"));
    }

    #[test]
    fn prune_and_suggestions_and_toggle() {
        let s = Storage::open_in_memory().unwrap();
        for i in 0..5 {
            s.record_visit(&format!("https://site{i}.example/"), "Site", 100 + i)
                .unwrap();
        }
        s.record_visit("https://site4.example/", "Site", 200)
            .unwrap();
        s.record_visit("https://site4.example/", "Site", 201)
            .unwrap();
        let sugg = s.history_suggestions("site", 3).unwrap();
        assert_eq!(sugg[0].url, "https://site4.example/", "most visited first");
        assert_eq!(s.prune_history(2, 0).unwrap(), 3);
        assert_eq!(s.history(10, None).unwrap().len(), 2);
        assert_eq!(
            s.prune_history(100, 150).unwrap(),
            1,
            "only the t>=150 entry survives"
        );
        let left = s.history(10, None).unwrap();
        assert_eq!(left.len(), 1);
        assert!(s.delete_history_url(&left[0].url).unwrap());
        assert!(s.history(10, None).unwrap().is_empty());

        assert!(s.toggle_bookmark("https://a.example/", "A", 1).unwrap());
        assert!(s.is_bookmarked("https://a.example/").unwrap());
        assert!(!s.toggle_bookmark("https://a.example/", "A", 2).unwrap());
        assert!(!s.is_bookmarked("https://a.example/").unwrap());
    }

    fn download(url: &str, filename: &str, total: Option<u64>, started_at: i64) -> DownloadItem {
        DownloadItem::new(0, url, filename, total, started_at)
    }

    #[test]
    fn downloads_roundtrip_crud_and_order() {
        let s = Storage::open_in_memory().unwrap();
        let mut first = download(
            "https://a.example/tai-lieu.pdf",
            "tài liệu.pdf",
            Some(1000),
            10,
        );
        first.mime_type = Some("application/pdf".into());
        first.save_path = Some("/home/user/Downloads/tài liệu.pdf".into());
        first.record_progress(1000, 11).unwrap();
        first.complete(12).unwrap();
        let first_id = s.create_download(&first).unwrap();
        assert!(first_id > 0);
        first.id = first_id;
        assert_eq!(s.get_download(first_id).unwrap(), Some(first.clone()));

        let mut second = download("https://b.example/setup.zip", "setup.zip", None, 20);
        second.record_progress(42, 21).unwrap();
        let second_id = s.create_download(&second).unwrap();
        assert_ne!(first_id, second_id);
        second.id = second_id;

        // Panel order is newest first; restore order is oldest first.
        let listed = s.list_downloads(0, None).unwrap();
        assert_eq!(
            listed.iter().map(|d| d.id).collect::<Vec<_>>(),
            vec![second_id, first_id]
        );
        assert_eq!(s.list_downloads(1, None).unwrap()[0].id, second_id);
        assert_eq!(
            s.load_downloads()
                .unwrap()
                .iter()
                .map(|d| d.id)
                .collect::<Vec<_>>(),
            vec![first_id, second_id]
        );
        // Search matches filename/URL; % and _ stay literal.
        assert_eq!(s.list_downloads(0, Some("setup")).unwrap().len(), 1);
        assert_eq!(s.list_downloads(0, Some("a.example")).unwrap().len(), 1);
        assert!(s.list_downloads(0, Some("%")).unwrap().is_empty());

        // Update overwrites in place; unknown ids do not insert.
        second.pause(22).unwrap();
        assert!(s.update_download(&second).unwrap());
        assert_eq!(
            s.get_download(second_id).unwrap().unwrap().state,
            DownloadState::Paused
        );
        let ghost = download("https://c.example/x", "x", None, 30);
        assert!(!s.update_download(&ghost).unwrap(), "id 0 never stored");
        assert_eq!(s.get_download(0).unwrap(), None);
        assert_eq!(s.get_download(u64::MAX).unwrap(), None);

        let counts = s.download_counts().unwrap();
        assert_eq!(counts.completed, 1);
        assert_eq!(counts.paused, 1);
        assert_eq!(counts.total(), 2);

        assert!(s.delete_download(first_id).unwrap());
        assert!(!s.delete_download(first_id).unwrap());
        assert_eq!(s.load_downloads().unwrap().len(), 1);
    }

    #[test]
    fn downloads_replace_snapshot_is_transactional() {
        let s = Storage::open_in_memory().unwrap();
        let mut a = download("https://a.example/f.zip", "f.zip", Some(10), 10);
        a.id = 41;
        let mut b = download("https://b.example/g.zip", "g.zip", Some(20), 20);
        b.id = 42;
        s.replace_downloads(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(s.load_downloads().unwrap(), vec![a.clone(), b.clone()]);

        // Duplicate ids abort the whole replace; the old snapshot survives.
        let mut dup = b.clone();
        dup.id = a.id;
        assert!(s.replace_downloads(&[a.clone(), dup]).is_err());
        assert_eq!(s.load_downloads().unwrap(), vec![a.clone(), b.clone()]);

        // An unstored id (0) is rejected before anything is touched.
        let unstored = download("https://c.example/h.zip", "h.zip", None, 30);
        assert!(s.replace_downloads(&[unstored]).is_err());
        assert_eq!(s.load_downloads().unwrap(), vec![a, b]);

        // AUTOINCREMENT continues past preserved ids, never colliding.
        let next = s
            .create_download(&download("https://d.example/i.zip", "i.zip", None, 40))
            .unwrap();
        assert!(next > 42, "got {next}");

        // Empty snapshot clears, like save_session.
        s.replace_downloads(&[]).unwrap();
        assert!(s.load_downloads().unwrap().is_empty());
    }

    #[test]
    fn download_progress_sql_is_monotonic_clamped_and_guarded() {
        let s = Storage::open_in_memory().unwrap();
        let item = download("https://a.example/f.bin", "f.bin", Some(100), 10);
        let id = s.create_download(&item).unwrap();

        assert!(s.record_download_progress(id, 40, 11).unwrap());
        let row = s.get_download(id).unwrap().unwrap();
        assert_eq!(row.state, DownloadState::Active, "bytes imply active");
        assert_eq!(row.received_bytes, 40);

        assert!(s.record_download_progress(id, 10, 12).unwrap());
        assert_eq!(
            s.get_download(id).unwrap().unwrap().received_bytes,
            40,
            "stale callback must not rewind"
        );
        assert!(s.record_download_progress(id, 999, 13).unwrap());
        assert_eq!(
            s.get_download(id).unwrap().unwrap().received_bytes,
            100,
            "clamped to total"
        );

        // Paused/terminal/missing rows reject progress.
        let mut paused = s.get_download(id).unwrap().unwrap();
        paused.pause(14).unwrap();
        assert!(s.update_download(&paused).unwrap());
        assert!(!s.record_download_progress(id, 100, 15).unwrap());
        assert!(!s.record_download_progress(9999, 1, 15).unwrap());
        assert!(!s.record_download_progress(0, 1, 15).unwrap());
    }

    #[test]
    fn downloads_interrupted_clear_finished_and_unknown_state() {
        let s = Storage::open_in_memory().unwrap();
        let mk = |name: &str, at: i64| {
            let item = download(&format!("https://a.example/{name}"), name, Some(10), at);
            s.create_download(&item).unwrap()
        };
        let active = mk("active.bin", 10);
        s.record_download_progress(active, 5, 11).unwrap();
        let queued = mk("queued.bin", 20);
        let completed = mk("done.bin", 30);
        let cancelled = mk("cancelled.bin", 40);
        let failed = mk("failed.bin", 50);
        for (id, mutate) in [
            (completed, DownloadState::Completed),
            (cancelled, DownloadState::Cancelled),
            (failed, DownloadState::Failed),
        ] {
            let mut item = s.get_download(id).unwrap().unwrap();
            item.state = mutate;
            item.updated_at = 60;
            assert!(s.update_download(&item).unwrap());
        }

        // Startup recovery parks only the interrupted active download.
        assert_eq!(s.mark_interrupted_downloads(70).unwrap(), 1);
        let parked = s.get_download(active).unwrap().unwrap();
        assert_eq!(parked.state, DownloadState::Paused);
        assert!(parked.error.is_some());
        assert_eq!(parked.received_bytes, 5, "progress survives for resume");
        assert_eq!(
            s.get_download(queued).unwrap().unwrap().state,
            DownloadState::Queued
        );
        assert_eq!(s.mark_interrupted_downloads(71).unwrap(), 0);

        // Clear finished keeps failed (retryable) and in-flight rows.
        assert_eq!(s.clear_finished_downloads().unwrap(), 2);
        assert_eq!(s.get_download(completed).unwrap(), None);
        assert_eq!(s.get_download(cancelled).unwrap(), None);
        assert!(s.get_download(failed).unwrap().is_some());

        // A state from a newer build reads back as failed, not an error.
        s.conn
            .execute(
                "UPDATE downloads SET state = 'holographic' WHERE id = ?1",
                params![failed as i64],
            )
            .unwrap();
        let row = s.get_download(failed).unwrap().unwrap();
        assert_eq!(row.state, DownloadState::Failed);
        assert!(row.error.unwrap().contains("holographic"));
        assert_eq!(s.download_counts().unwrap().failed, 1);

        assert_eq!(s.clear_downloads().unwrap(), 3);
        assert!(s.load_downloads().unwrap().is_empty());
    }

    #[test]
    fn downloads_sanitise_and_clamp_on_write_and_survive_reopen() {
        let path = std::env::temp_dir().join(format!(
            "shadowbrowser-downloads-test-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let id = {
            let s = Storage::open(&path).unwrap();
            // Struct-literal style item bypassing DownloadItem::new's
            // sanitising and the progress clamp.
            let mut item = download("https://a.example/passwd", "passwd", Some(10), 10);
            item.filename = "../../etc/passwd".into();
            item.received_bytes = 999;
            let id = s.create_download(&item).unwrap();
            let row = s.get_download(id).unwrap().unwrap();
            assert_eq!(row.filename, "passwd");
            assert_eq!(row.received_bytes, 10);
            id
        };
        // Reopening the same file (next browser launch) sees the row.
        let s = Storage::open(&path).unwrap();
        let rows = s.load_downloads().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);
        drop(s);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn userinfo_is_stripped_on_write_and_legacy_read() {
        let s = Storage::open_in_memory().unwrap();
        // Writes: history / bookmark / password origin / download /
        // session all store the stripped form only.
        s.record_visit(
            "https://u:hist-pass@hist.example/",
            "https://u:hist-pass@hist.example/",
            100,
        )
        .unwrap();
        s.add_bookmark("https://u:bm-pass@bm.example/", "BM", "", 100, "local")
            .unwrap();
        s.upsert_password(
            "https://u:origin-pass@login.example/",
            "alice",
            "enc",
            100,
            "chrome",
        )
        .unwrap();
        let dl = download("https://u:dl-pass@dl.example/file", "file", Some(1), 100);
        let dl_id = s.create_download(&dl).unwrap();
        s.save_session(&SessionSnapshot {
            tabs: vec![SessionTab {
                url: "https://u:sess-pass@sess.example/".into(),
                title: "S".into(),
                pinned: false,
                ..Default::default()
            }],
            active_index: 0,
            saved_at: 100,
        })
        .unwrap();
        // Legacy rows written before stripping existed (raw SQL):
        // reads must still never hand the password back for display.
        s.conn
            .execute(
                "INSERT INTO history (url,title,visited_at,visit_count,source) VALUES (?1,?1,90,1,'local')",
                params!["https://u:legacy-pass@legacy.example/"],
            )
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO bookmarks (url,title,folder,added_at,source) VALUES (?1,'L','',90,'local')",
                params!["https://u:legacy-bm@legacy-bm.example/"],
            )
            .unwrap();

        let hist = s.history(10, None).unwrap();
        assert!(hist
            .iter()
            .all(|h| !h.url.contains('@') && !h.title.contains("pass")));
        assert!(hist.iter().any(|h| h.url == "https://hist.example/"));
        assert!(hist.iter().any(|h| h.url == "https://legacy.example/"));
        assert!(s
            .history_suggestions("example", 10)
            .unwrap()
            .iter()
            .all(|h| !h.url.contains('@')));
        let bms = s.list_bookmarks(None).unwrap();
        assert!(bms.iter().all(|b| !b.url.contains('@')));
        // Lookup by the raw (userinfo) URL still finds the bookmark.
        assert!(s.is_bookmarked("https://u:bm-pass@bm.example/").unwrap());
        assert_eq!(
            s.list_passwords().unwrap()[0].origin_url,
            "https://login.example/"
        );
        assert_eq!(
            s.get_download(dl_id).unwrap().unwrap().url,
            "https://dl.example/file"
        );
        assert_eq!(
            s.load_session().unwrap().unwrap().tabs[0].url,
            "https://sess.example/"
        );
        // Nothing with a password remains in the raw tables either
        // (except the two legacy rows planted above).
        for table in ["bookmarks", "passwords", "downloads", "session_tabs"] {
            let n: i64 = s
                .conn
                .query_row(
                    &format!(
                        "SELECT COUNT(*) FROM {table} WHERE CAST({} AS TEXT) LIKE '%-pass@%'",
                        match table {
                            "passwords" => "origin_url",
                            _ => "url",
                        }
                    ),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 0, "{table} still holds userinfo");
        }
    }

    #[cfg(unix)]
    #[test]
    fn database_files_are_0600_even_in_a_0755_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "shadowbrowser-dbmode-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.join("shadowbrowser.db");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        {
            let s = Storage::open(&path).unwrap();
            s.record_visit("https://example.com/", "Example", 1)
                .unwrap();
            assert_eq!(mode(&path), 0o600, "DB file must be owner-only");
            for suffix in ["-wal", "-shm"] {
                let sidecar = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
                if sidecar.exists() {
                    assert_eq!(mode(&sidecar), 0o600, "{suffix} must be owner-only");
                }
            }
        }
        // A DB loosened after the fact is re-tightened on next open.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        {
            let _s = Storage::open(&path).unwrap();
            assert_eq!(mode(&path), 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_kv() {
        let s = Storage::open_in_memory().unwrap();
        assert!(s.get_setting("x").unwrap().is_none());
        s.set_setting("x", "1").unwrap();
        s.set_setting("x", "2").unwrap();
        assert_eq!(s.get_setting("x").unwrap().as_deref(), Some("2"));
    }

    #[test]
    fn settings_prefix_list_and_delete() {
        let s = Storage::open_in_memory().unwrap();
        // Host rules inserted out of order, plus near-miss keys that
        // must not match: a longer first segment, different case,
        // and an unrelated setting.
        s.set_setting(
            &format!("{HOST_ENGINE_RULE_SETTING_PREFIX}example.com"),
            "webkit",
        )
        .unwrap();
        s.set_setting(
            &format!("{HOST_ENGINE_RULE_SETTING_PREFIX}docs.example"),
            "chromium",
        )
        .unwrap();
        // Legacy tombstone from before delete_setting existed: listed
        // raw so the caller can see (and now truly delete) it.
        s.set_setting(&format!("{HOST_ENGINE_RULE_SETTING_PREFIX}old.example"), "")
            .unwrap();
        s.set_setting("host_engine_rule2:example.com", "servo")
            .unwrap();
        s.set_setting("HOST_ENGINE_RULE:example.com", "servo")
            .unwrap();
        s.set_setting("theme", "dark").unwrap();

        let rules = s
            .list_settings_prefix(HOST_ENGINE_RULE_SETTING_PREFIX)
            .unwrap();
        assert_eq!(
            rules,
            vec![
                (
                    "host_engine_rule:docs.example".to_string(),
                    "chromium".to_string()
                ),
                (
                    "host_engine_rule:example.com".to_string(),
                    "webkit".to_string()
                ),
                ("host_engine_rule:old.example".to_string(), String::new()),
            ],
            "full keys, ordered by key, prefix matched case-sensitively"
        );
        assert!(s
            .list_settings_prefix("no_such_prefix:")
            .unwrap()
            .is_empty());
        // Empty prefix = whole table.
        assert_eq!(s.list_settings_prefix("").unwrap().len(), 6);

        // `%`/`_` in the prefix are literal, not LIKE wildcards.
        s.set_setting("a%b:1", "pct").unwrap();
        s.set_setting("a_b:1", "under").unwrap();
        s.set_setting("aXb:1", "other").unwrap();
        assert_eq!(
            s.list_settings_prefix("a%b:").unwrap(),
            vec![("a%b:1".to_string(), "pct".to_string())]
        );
        assert_eq!(
            s.list_settings_prefix("a_b:").unwrap(),
            vec![("a_b:1".to_string(), "under".to_string())]
        );

        // Delete reports presence, removes only that key, and a
        // second delete is a no-op rather than an error.
        let key = format!("{HOST_ENGINE_RULE_SETTING_PREFIX}example.com");
        assert!(s.delete_setting(&key).unwrap());
        assert!(!s.delete_setting(&key).unwrap());
        assert!(s.get_setting(&key).unwrap().is_none());
        assert_eq!(
            s.list_settings_prefix(HOST_ENGINE_RULE_SETTING_PREFIX)
                .unwrap()
                .len(),
            2
        );
        assert_eq!(s.get_setting("theme").unwrap().as_deref(), Some("dark"));
    }

    #[test]
    fn delete_settings_is_transactional() {
        let s = Storage::open_in_memory().unwrap();
        s.set_settings(&[("keep:a", "1"), ("keep:b", "2"), ("keep:c", "3")])
            .unwrap();
        // Force the second delete in the batch to abort: the first
        // delete must roll back with it, not half-apply.
        s.conn
            .execute_batch(
                "CREATE TRIGGER fail_delete_b BEFORE DELETE ON settings
                 WHEN OLD.key = 'keep:b'
                 BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )
            .unwrap();
        assert!(s.delete_settings(&["keep:a", "keep:b"]).is_err());
        assert_eq!(s.get_setting("keep:a").unwrap().as_deref(), Some("1"));
        assert_eq!(s.get_setting("keep:b").unwrap().as_deref(), Some("2"));

        s.conn.execute_batch("DROP TRIGGER fail_delete_b").unwrap();
        // Missing and repeated keys do not count towards the total.
        assert_eq!(
            s.delete_settings(&["keep:a", "keep:missing", "keep:a", "keep:c"])
                .unwrap(),
            2
        );
        assert_eq!(
            s.list_settings_prefix("keep:").unwrap(),
            vec![("keep:b".to_string(), "2".to_string())]
        );
        assert_eq!(s.delete_settings(&[]).unwrap(), 0);
    }

    // ---------------------------------------------------------- workspace

    use crate::palette::SplitLayout;
    use crate::workspace::{
        GroupColor, PinKind, Space, SplitPane, SplitSnapshot, TabGroup, WorkspaceTabSnapshot,
        WORKSPACE_SNAPSHOT_VERSION,
    };

    fn session3() -> SessionSnapshot {
        SessionSnapshot {
            tabs: vec![
                SessionTab {
                    url: "https://a.example/".into(),
                    title: "A".into(),
                    pinned: true,
                    ..Default::default()
                },
                SessionTab {
                    url: "https://b.example/".into(),
                    title: "B".into(),
                    pinned: false,
                    ..Default::default()
                },
                SessionTab {
                    url: "https://c.example/".into(),
                    title: "C".into(),
                    pinned: false,
                    ..Default::default()
                },
            ],
            active_index: 2,
            saved_at: 4242,
        }
    }

    fn workspace3() -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            version: WORKSPACE_SNAPSHOT_VERSION,
            spaces: vec![
                Space {
                    id: 1,
                    name: "Mặc định".into(),
                    color: GroupColor::Blue,
                    icon: String::new(),
                },
                Space {
                    id: 2,
                    name: "Work".into(),
                    color: GroupColor::Green,
                    icon: "💼".into(),
                },
            ],
            groups: vec![TabGroup {
                id: 7,
                space_id: 1,
                name: "Học".into(),
                color: GroupColor::Yellow,
                collapsed: true,
            }],
            tabs: vec![
                WorkspaceTabSnapshot {
                    tab_index: 0,
                    space_id: 1,
                    group_id: None,
                    pin: PinKind::Essential,
                    keep_awake: false,
                    last_accessed_at: 100,
                },
                WorkspaceTabSnapshot {
                    tab_index: 1,
                    space_id: 1,
                    group_id: Some(7),
                    pin: PinKind::None,
                    keep_awake: false,
                    last_accessed_at: 200,
                },
                WorkspaceTabSnapshot {
                    tab_index: 2,
                    space_id: 2,
                    group_id: None,
                    pin: PinKind::None,
                    keep_awake: true,
                    last_accessed_at: 300,
                },
            ],
            splits: vec![SplitSnapshot {
                primary_index: 0,
                secondary_index: 1,
                layout: SplitLayout::SideBySide,
                ratio_permille: 650,
                focused: SplitPane::Secondary,
            }],
            active_space: Some(2),
            active_tab_index: Some(2),
        }
    }

    #[test]
    fn workspace_snapshot_roundtrip_one_settings_key() {
        let s = Storage::open_in_memory().unwrap();
        assert!(s.load_workspace_snapshot().unwrap().is_none());
        s.save_session(&session3()).unwrap();
        let snap = workspace3();
        s.save_workspace_snapshot(&snap).unwrap();

        // Exactly one settings row, holding the versioned JSON.
        let rows: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM settings", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        let raw = s
            .get_setting(WORKSPACE_SNAPSHOT_SETTING_KEY)
            .unwrap()
            .unwrap();
        assert!(raw.contains("\"version\":1"), "stored JSON: {raw}");
        assert_eq!(s.load_workspace_snapshot().unwrap(), Some(snap.clone()));

        // Saving again replaces the same key, never appends.
        let mut snap2 = snap;
        snap2.active_space = Some(1);
        s.save_workspace_snapshot(&snap2).unwrap();
        assert_eq!(s.load_workspace_snapshot().unwrap(), Some(snap2));
        let rows: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM settings", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);

        // Stored snapshot survives without a session (spaces/groups
        // are kept; dangling placements drop in from_snapshot).
        s.clear_session().unwrap();
        assert_eq!(
            s.load_workspace_snapshot().unwrap().unwrap().spaces.len(),
            2
        );

        assert!(s.clear_workspace_snapshot().unwrap());
        assert!(!s.clear_workspace_snapshot().unwrap());
        assert!(s.load_workspace_snapshot().unwrap().is_none());
    }

    #[test]
    fn workspace_legacy_session_without_snapshot_key() {
        // Pre-workspace profile: session_tabs only, no settings key.
        let s = Storage::open_in_memory().unwrap();
        s.save_session(&session3()).unwrap();
        let snap = s.load_workspace_snapshot().unwrap().unwrap();
        assert_eq!(snap.spaces.len(), 1);
        assert_eq!(snap.active_space, Some(1));
        assert_eq!(snap.active_tab_index, Some(2), "active tab preserved");
        assert_eq!(snap.tabs.len(), 3);
        assert_eq!(snap.tabs[0].pin, PinKind::Pinned, "pin preserved");
        assert_eq!(snap.tabs[1].pin, PinKind::None);
        assert!(snap.groups.is_empty() && snap.splits.is_empty());
        // Synthesis is read-only: nothing was written back.
        assert!(s
            .get_setting(WORKSPACE_SNAPSHOT_SETTING_KEY)
            .unwrap()
            .is_none());
    }

    #[test]
    fn workspace_corrupt_json_falls_back_to_legacy_session() {
        let s = Storage::open_in_memory().unwrap();
        s.save_session(&session3()).unwrap();
        for raw in [
            "",
            "not json",
            "{\"version\":1,\"spaces\":[", // truncated
            "[]",                          // wrong shape (serde seq form)
            "null",
            "42",
            "{\"version\":\"một\"}", // wrong field type
            "{\"spaces\":[{\"id\":1,\"name\":\"x\",\"color\":\"chartreuse\"}]}",
        ] {
            s.set_setting(WORKSPACE_SNAPSHOT_SETTING_KEY, raw).unwrap();
            let snap = s.load_workspace_snapshot().unwrap().unwrap();
            assert_eq!(snap.tabs.len(), 3, "legacy fallback for {raw:?}");
            assert_eq!(snap.tabs[0].pin, PinKind::Pinned);
            assert_eq!(
                s.get_setting(WORKSPACE_SNAPSHOT_SETTING_KEY)
                    .unwrap()
                    .as_deref(),
                Some(raw),
                "unusable value left untouched"
            );
        }
        // Oversized values are not parsed at all.
        let huge = "x".repeat(MAX_WORKSPACE_SNAPSHOT_JSON_BYTES + 1);
        s.set_setting(WORKSPACE_SNAPSHOT_SETTING_KEY, &huge)
            .unwrap();
        assert_eq!(s.load_workspace_snapshot().unwrap().unwrap().tabs.len(), 3);

        // A later valid save overwrites the corruption.
        s.save_workspace_snapshot(&workspace3()).unwrap();
        assert_eq!(s.load_workspace_snapshot().unwrap(), Some(workspace3()));

        // Corrupt with no session to fall back to: None, not an error.
        let s = Storage::open_in_memory().unwrap();
        s.set_setting(WORKSPACE_SNAPSHOT_SETTING_KEY, "{oops")
            .unwrap();
        assert!(s.load_workspace_snapshot().unwrap().is_none());
    }

    #[test]
    fn workspace_snapshot_version_handling() {
        let s = Storage::open_in_memory().unwrap();
        s.save_session(&session3()).unwrap();

        // Missing version field: defaults to current, loads fine.
        s.set_setting(WORKSPACE_SNAPSHOT_SETTING_KEY, "{}").unwrap();
        let snap = s.load_workspace_snapshot().unwrap().unwrap();
        assert_eq!(snap.version, WORKSPACE_SNAPSHOT_VERSION);
        assert_eq!(snap.spaces.len(), 1, "default space synthesised");

        // Explicit version 0 (pre-versioning): upgraded on load.
        s.set_setting(
            WORKSPACE_SNAPSHOT_SETTING_KEY,
            "{\"version\":0,\"active_space\":1}",
        )
        .unwrap();
        let snap = s.load_workspace_snapshot().unwrap().unwrap();
        assert_eq!(snap.version, WORKSPACE_SNAPSHOT_VERSION);

        // Future version: legacy fallback, stored value preserved for
        // a later upgrade back to the newer build.
        let future = "{\"version\":99,\"spaces\":[]}";
        s.set_setting(WORKSPACE_SNAPSHOT_SETTING_KEY, future)
            .unwrap();
        let snap = s.load_workspace_snapshot().unwrap().unwrap();
        assert_eq!(snap.tabs.len(), 3, "legacy session wins over v99");
        assert_eq!(
            s.get_setting(WORKSPACE_SNAPSHOT_SETTING_KEY)
                .unwrap()
                .as_deref(),
            Some(future)
        );

        // Saving a future-version snapshot is rejected and does not
        // clobber the stored value.
        let mut bad = workspace3();
        bad.version = 99;
        assert!(s.save_workspace_snapshot(&bad).is_err());
        assert_eq!(
            s.get_setting(WORKSPACE_SNAPSHOT_SETTING_KEY)
                .unwrap()
                .as_deref(),
            Some(future)
        );

        // Future version with no session: None, value still preserved.
        let s = Storage::open_in_memory().unwrap();
        s.set_setting(WORKSPACE_SNAPSHOT_SETTING_KEY, future)
            .unwrap();
        assert!(s.load_workspace_snapshot().unwrap().is_none());
        assert_eq!(
            s.get_setting(WORKSPACE_SNAPSHOT_SETTING_KEY)
                .unwrap()
                .as_deref(),
            Some(future)
        );
    }

    #[test]
    fn workspace_load_sanitises_and_prunes_to_session() {
        let s = Storage::open_in_memory().unwrap();
        s.save_session(&session3()).unwrap();
        // Dangling space/group, pinned+grouped, duplicate tab, a tab
        // past the session end, self-split, ratio out of range.
        let raw = r#"{
            "version": 1,
            "spaces": [{"id": 5, "name": "  A  ", "color": "red"}],
            "groups": [{"id": 9, "space_id": 404, "name": "Ghost", "color": "blue"}],
            "tabs": [
                {"tab_index": 0, "space_id": 404, "group_id": 9, "pin": "pinned"},
                {"tab_index": 0, "space_id": 5},
                {"tab_index": 1, "space_id": 5, "group_id": 9},
                {"tab_index": 99, "space_id": 5, "pin": "essential"}
            ],
            "splits": [
                {"primary_index": 0, "secondary_index": 0, "layout": "side_by_side", "ratio_permille": 9999},
                {"primary_index": 0, "secondary_index": 1, "layout": "stacked", "ratio_permille": 9999}
            ],
            "active_space": 404,
            "active_tab_index": 99
        }"#;
        s.set_setting(WORKSPACE_SNAPSHOT_SETTING_KEY, raw).unwrap();
        let snap = s.load_workspace_snapshot().unwrap().unwrap();
        assert_eq!(snap.spaces.len(), 1);
        assert_eq!(snap.spaces[0].name, "A");
        assert_eq!(snap.active_space, Some(5));
        assert!(snap.groups.is_empty(), "ghost group dropped");
        assert_eq!(snap.tabs.len(), 2, "duplicate + past-session pruned");
        assert_eq!(snap.tabs[0].space_id, 5, "dangling space repaired");
        assert_eq!(snap.tabs[0].group_id, None, "pinned loses group");
        assert_eq!(snap.tabs[1].group_id, None, "dangling group dropped");
        assert_eq!(snap.splits.len(), 1, "self-split dropped");
        assert_eq!(snap.splits[0].ratio_permille, 800, "ratio clamped");
        assert_eq!(snap.active_tab_index, None, "past-session active pruned");
    }

    #[test]
    fn session_with_workspace_saves_atomically() {
        let s = Storage::open_in_memory().unwrap();
        s.save_session_with_workspace(&session3(), Some(&workspace3()))
            .unwrap();
        assert_eq!(s.load_session().unwrap(), Some(session3()));
        assert_eq!(s.load_workspace_snapshot().unwrap(), Some(workspace3()));

        // A rejected snapshot leaves session and workspace untouched.
        let mut bad = workspace3();
        bad.version = 99;
        let mut other_session = session3();
        other_session.tabs.truncate(1);
        other_session.active_index = 0;
        assert!(s
            .save_session_with_workspace(&other_session, Some(&bad))
            .is_err());
        assert_eq!(s.load_session().unwrap(), Some(session3()));
        assert_eq!(s.load_workspace_snapshot().unwrap(), Some(workspace3()));

        // None deletes the stored workspace with the session write,
        // so no stale placements survive; load then synthesises the
        // legacy default from the new session.
        s.save_session_with_workspace(&other_session, None).unwrap();
        assert!(s
            .get_setting(WORKSPACE_SNAPSHOT_SETTING_KEY)
            .unwrap()
            .is_none());
        let snap = s.load_workspace_snapshot().unwrap().unwrap();
        assert_eq!(snap.tabs.len(), 1);
        assert_eq!(snap.tabs[0].pin, PinKind::Pinned);
    }

    #[test]
    fn workspace_oversized_snapshot_save_rejected() {
        let s = Storage::open_in_memory().unwrap();
        let mut snap = workspace3();
        snap.tabs = (0..20_000)
            .map(|i| WorkspaceTabSnapshot {
                tab_index: i,
                space_id: 1,
                group_id: None,
                pin: PinKind::None,
                keep_awake: false,
                last_accessed_at: 0,
            })
            .collect();
        snap.splits.clear();
        assert!(s.save_workspace_snapshot(&snap).is_err());
        assert!(s
            .get_setting(WORKSPACE_SNAPSHOT_SETTING_KEY)
            .unwrap()
            .is_none());
    }
}
