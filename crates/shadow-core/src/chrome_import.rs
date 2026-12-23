//! Explicit opt-in import of bookmarks, history and passwords from a local
//! Chrome/Chromium profile.
//!
//! Safety rules:
//! - Nothing is read unless at least one data category is selected.
//! - SQLite databases are copied to a private temp directory before opening so
//!   Chrome's live files are never modified or locked.
//! - Imported passwords are re-encrypted with the Trivane vault before
//!   they touch Trivane's database; plaintext never leaves this module.
//! - Only `http(s)` URLs are imported for bookmarks/history.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::crypto::{decrypt_chrome_linux_blob, CryptoError, Vault};
use crate::storage::Storage;
use crate::url::strip_url_userinfo;

pub const CHROME_EPOCH_OFFSET_SECS: i64 = 11_644_473_600;
pub const MAX_HISTORY_ROWS: i64 = 20_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportOptions {
    pub bookmarks: bool,
    pub history: bool,
    pub passwords: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        // Opt-in: nothing is selected until the user ticks a box.
        Self {
            bookmarks: false,
            history: false,
            passwords: false,
        }
    }
}

impl ImportOptions {
    pub fn any(&self) -> bool {
        self.bookmarks || self.history || self.passwords
    }

    /// Nothing selected (the default consent state).
    pub fn none() -> Self {
        Self::default()
    }

    pub fn only_bookmarks() -> Self {
        Self {
            bookmarks: true,
            ..Self::default()
        }
    }

    pub fn only_history() -> Self {
        Self {
            history: true,
            ..Self::default()
        }
    }

    pub fn only_passwords() -> Self {
        Self {
            passwords: true,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub bookmarks_imported: usize,
    pub bookmarks_skipped: usize,
    pub history_imported: usize,
    pub history_skipped: usize,
    pub passwords_imported: usize,
    pub passwords_skipped: usize,
    pub passwords_failed: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug)]
pub enum ImportError {
    NoDataSelected,
    ProfileNotFound(PathBuf),
    Io(std::io::Error),
    Json(serde_json::Error),
    Sqlite(rusqlite::Error),
    Crypto(CryptoError),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::NoDataSelected => f.write_str("chưa chọn mục dữ liệu nào để nhập"),
            ImportError::ProfileNotFound(p) => {
                write!(f, "không tìm thấy thư mục hồ sơ Chrome: {}", p.display())
            }
            ImportError::Io(e) => write!(f, "lỗi đọc hồ sơ Chrome: {e}"),
            ImportError::Json(e) => write!(f, "lỗi đọc Bookmarks: {e}"),
            ImportError::Sqlite(e) => write!(f, "lỗi đọc cơ sở dữ liệu Chrome: {e}"),
            ImportError::Crypto(e) => write!(f, "lỗi mã hóa: {e}"),
        }
    }
}

impl std::error::Error for ImportError {}

impl From<std::io::Error> for ImportError {
    fn from(value: std::io::Error) -> Self {
        ImportError::Io(value)
    }
}

impl From<serde_json::Error> for ImportError {
    fn from(value: serde_json::Error) -> Self {
        ImportError::Json(value)
    }
}

impl From<rusqlite::Error> for ImportError {
    fn from(value: rusqlite::Error) -> Self {
        ImportError::Sqlite(value)
    }
}

impl From<CryptoError> for ImportError {
    fn from(value: CryptoError) -> Self {
        ImportError::Crypto(value)
    }
}

/// Convert Chrome's microseconds-since-1601 timestamps to Unix seconds.
pub fn chrome_time_to_unix(micros: i64) -> i64 {
    if micros <= 0 {
        return 0;
    }
    micros / 1_000_000 - CHROME_EPOCH_OFFSET_SECS
}

/// Accept either a Chrome root directory (containing `Default/`) or a
/// specific profile directory (containing `Bookmarks`).
pub fn resolve_profile_dir(profile_dir: &Path) -> PathBuf {
    let default = profile_dir.join("Default");
    if default.is_dir()
        && (default.join("Bookmarks").exists()
            || default.join("History").exists()
            || default.join("Login Data").exists()
            || profile_dir.join("Local State").exists())
    {
        return default;
    }
    if profile_dir.join("Bookmarks").exists()
        || profile_dir.join("History").exists()
        || profile_dir.join("Login Data").exists()
    {
        return profile_dir.to_path_buf();
    }
    if default.is_dir() {
        return default;
    }
    profile_dir.to_path_buf()
}

/// Environment variable carrying an explicit Chrome Safe Storage secret.
const SAFE_STORAGE_KEY_ENV: &str = "SHADOW_CHROME_SAFE_STORAGE_KEY";

/// Read the env override secret and **remove it from the process
/// environment immediately**, whatever its value (empty / non-UTF-8
/// included). Left in place it would sit in `/proc/<pid>/environ` for
/// the process lifetime and be inherited by every child process
/// (engine helpers, extension hosts). The secret therefore works
/// exactly once per process: a second import falls back to the OS
/// keyring / "peanuts" instead of re-reading the environment.
fn take_env_safe_storage_key() -> Option<String> {
    let secret = std::env::var(SAFE_STORAGE_KEY_ENV);
    std::env::remove_var(SAFE_STORAGE_KEY_ENV);
    secret.ok().filter(|s| !s.is_empty())
}

/// Best-effort scrub of secret material before it is dropped (same
/// approach as `Vault`'s `Drop`; no `zeroize` dependency in core).
fn scrub_string(secret: &mut String) {
    // SAFETY: overwriting bytes with 0 keeps the buffer valid UTF-8,
    // and the string is cleared immediately afterwards.
    for b in unsafe { secret.as_mut_vec() }.iter_mut() {
        *b = 0;
    }
    std::hint::black_box(&*secret);
    secret.clear();
}

/// Candidate secrets for Chrome's Linux "Chrome Safe Storage" key.
/// Order: explicit env override (consumed and removed from the
/// environment, see [`take_env_safe_storage_key`]), OS keyring
/// entries, then Chrome's historical fallback "peanuts" (used when
/// no keyring is available).
pub fn chrome_key_candidates() -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    if let Some(secret) = take_env_safe_storage_key() {
        keys.push(secret);
    }
    let lookups = [
        ("chrome", "Chrome Safe Storage"),
        ("Chrome Safe Storage", "chrome"),
        ("chromium", "Chrome Safe Storage"),
        ("chrome", "chromium"),
    ];
    for (service, user) in lookups {
        if let Ok(entry) = keyring::Entry::new(service, user) {
            if let Ok(secret) = entry.get_password() {
                if !secret.is_empty() && !keys.contains(&secret) {
                    keys.push(secret);
                }
            }
        }
    }
    if !keys.iter().any(|k| k == "peanuts") {
        keys.push("peanuts".to_string());
    }
    keys
}

const TEMP_IMPORT_PREFIX: &str = "shadowbrowser-import-";

struct TempImportDir(PathBuf);

impl TempImportDir {
    fn new() -> std::io::Result<Self> {
        Self::new_in(&std::env::temp_dir())
    }

    fn new_in(base: &Path) -> std::io::Result<Self> {
        // A crashed/killed import never runs Drop; sweep its leftovers
        // (copies of Login Data / History) before creating a new one.
        sweep_stale_import_dirs(base, SystemTime::now());
        // Unpredictable name + create_dir (never create_dir_all): if a
        // symlink or directory was pre-planted at the candidate path,
        // creation fails with AlreadyExists and we retry another name
        // instead of following it.
        for _ in 0..16 {
            let mut rand = [0u8; 16];
            {
                use rand::RngCore;
                rand::rngs::OsRng.fill_bytes(&mut rand);
            }
            let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();
            let dir = base.join(format!(
                "{TEMP_IMPORT_PREFIX}{}-{suffix}",
                std::process::id()
            ));
            match Self::create_at(dir) {
                Ok(temp) => return Ok(temp),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "không tạo được thư mục tạm nhập dữ liệu duy nhất",
        ))
    }

    /// Create exactly this directory, owner-only. Fails if anything
    /// (including a symlink) already exists at `dir`.
    fn create_at(dir: PathBuf) -> std::io::Result<Self> {
        let mut builder = fs::DirBuilder::new();
        // The copy can contain Chrome's Login Data: owner-only, always.
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        // Verify what we created is a real directory, not a symlink
        // swapped in after creation, and enforce 0700 regardless of umask.
        let meta = fs::symlink_metadata(&dir)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            // Only unlink the link itself; never follow it.
            let _ = fs::remove_file(&dir);
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "thư mục tạm nhập dữ liệu không phải thư mục thật",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)) {
                let _ = fs::remove_dir(&dir);
                return Err(e);
            }
        }
        Ok(Self(dir))
    }
}

impl Drop for TempImportDir {
    fn drop(&mut self) {
        // If the path was swapped for a symlink, remove only the link.
        match fs::symlink_metadata(&self.0) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let _ = fs::remove_file(&self.0);
            }
            _ => {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }
}

/// Decide whether a leftover temp import dir is safe to sweep: old enough
/// that no live import can still be using it. A dead owner pid shortens
/// the wait; a (possibly reused) live pid only delays it to a day.
fn is_stale_import_dir(age_secs: u64, owner_pid_alive: bool) -> bool {
    if owner_pid_alive {
        age_secs > 24 * 60 * 60
    } else {
        age_secs > 5 * 60
    }
}

fn import_dir_owner_pid(name: &str) -> Option<u32> {
    name.strip_prefix(TEMP_IMPORT_PREFIX)?
        .split('-')
        .next()?
        .parse()
        .ok()
}

/// Best-effort removal of temp import dirs left behind by a crash.
/// Only exact-prefix, non-symlink directories owned by this user are
/// touched; anything else in the shared temp dir is left alone.
fn sweep_stale_import_dirs(base: &Path, now: SystemTime) {
    #[cfg(unix)]
    let own_uid = {
        use std::os::unix::fs::MetadataExt;
        match fs::metadata("/proc/self") {
            Ok(meta) => Some(meta.uid()),
            Err(_) => return, // Cannot prove ownership: sweep nothing.
        }
    };
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(TEMP_IMPORT_PREFIX) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if Some(meta.uid()) != own_uid {
                continue;
            }
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let age_secs = now
            .duration_since(modified)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let pid_alive = import_dir_owner_pid(name)
            .map(|pid| Path::new(&format!("/proc/{pid}")).exists())
            .unwrap_or(false);
        if is_stale_import_dir(age_secs, pid_alive) {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// Copy `src` to a brand-new owner-only file at `dst`. `create_new`
/// refuses to follow a pre-planted symlink or overwrite an existing
/// file; permission failures are errors, never silently ignored.
fn copy_file_create_new(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut input = fs::File::open(src)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options.open(dst)?;
    let result = std::io::copy(&mut input, &mut output).and_then(|_| output.sync_all());
    if let Err(e) = result {
        drop(output);
        let _ = fs::remove_file(dst);
        return Err(e);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Enforce 0600 regardless of umask; a copy we cannot lock down
        // must not be left behind.
        if let Err(e) = fs::set_permissions(dst, fs::Permissions::from_mode(0o600)) {
            let _ = fs::remove_file(dst);
            return Err(e);
        }
    }
    Ok(())
}

fn copy_sqlite_to_temp(
    src: &Path,
    temp: &TempImportDir,
    name: &str,
) -> Result<PathBuf, ImportError> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(ImportError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "tên tệp tạm không hợp lệ",
        )));
    }
    let dst = temp.0.join(name);
    copy_file_create_new(src, &dst)?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{}", src.display(), suffix));
        let side_dst = PathBuf::from(format!("{}{}", dst.display(), suffix));
        match copy_file_create_new(&sidecar, &side_dst) {
            Ok(()) => {}
            // No WAL/SHM sidecar is normal; anything else (including a
            // pre-planted destination) aborts instead of importing a
            // silently incomplete snapshot.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(ImportError::Io(e)),
        }
    }
    Ok(dst)
}

fn open_snapshot(path: &Path) -> Result<Connection, ImportError> {
    // The file is our private temp copy, so read-write is safe and lets
    // SQLite recover a copied WAL if needed.
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(std::time::Duration::from_secs(2))?;
    Ok(conn)
}

/// Import from a Chrome profile using the default key candidates.
pub fn import_chrome(
    profile_dir: &Path,
    options: &ImportOptions,
    storage: &Storage,
    vault: &Vault,
) -> Result<ImportReport, ImportError> {
    import_chrome_impl(profile_dir, options, storage, vault, None)
}

/// Same as [`import_chrome`] but with explicit Chrome Safe Storage key
/// candidates (used by tests/fixtures and advanced callers).
pub fn import_chrome_with_keys(
    profile_dir: &Path,
    options: &ImportOptions,
    storage: &Storage,
    vault: &Vault,
    keys: &[String],
) -> Result<ImportReport, ImportError> {
    import_chrome_impl(profile_dir, options, storage, vault, Some(keys))
}

fn import_chrome_impl(
    profile_dir: &Path,
    options: &ImportOptions,
    storage: &Storage,
    vault: &Vault,
    keys: Option<&[String]>,
) -> Result<ImportReport, ImportError> {
    if !options.any() {
        return Err(ImportError::NoDataSelected);
    }
    if !profile_dir.is_dir() {
        return Err(ImportError::ProfileNotFound(profile_dir.to_path_buf()));
    }
    let profile = resolve_profile_dir(profile_dir);
    let mut report = ImportReport::default();

    if options.bookmarks {
        import_bookmarks(&profile, storage, &mut report)?;
    }
    if options.history {
        import_history(&profile, storage, &mut report)?;
    }
    if options.passwords {
        // Only probe the OS keyring when there is actually a Login Data file.
        let mut candidates_owned: Vec<String> = Vec::new();
        let candidates: &[String] = match keys {
            Some(k) => k,
            None => {
                if profile.join("Login Data").exists() {
                    candidates_owned = chrome_key_candidates();
                    &candidates_owned
                } else {
                    &[]
                }
            }
        };
        let result = import_passwords(&profile, storage, vault, candidates, &mut report);
        // Candidate secrets (env override / keyring) do not outlive
        // the import in readable form, success or failure.
        for candidate in candidates_owned.iter_mut() {
            scrub_string(candidate);
        }
        result?;
    }
    Ok(report)
}

fn is_http_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn import_bookmarks(
    profile: &Path,
    storage: &Storage,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let path = profile.join("Bookmarks");
    if !path.exists() {
        report
            .warnings
            .push("Không tìm thấy tệp Bookmarks trong hồ sơ.".to_string());
        return Ok(());
    }
    let raw = fs::read_to_string(&path)?;
    let root: serde_json::Value = serde_json::from_str(&raw)?;
    let roots = root.get("roots").and_then(|v| v.as_object());
    let Some(roots) = roots else {
        report
            .warnings
            .push("Tệp Bookmarks không có mục roots.".to_string());
        return Ok(());
    };

    // Each root node's own name becomes the first folder segment, e.g.
    // "Thanh dấu trang/Tài liệu" — do not prepend a second root label.
    let mut entries: Vec<(String, String, String, i64)> = Vec::new();
    let mut skipped_non_http = 0usize;
    for key in ["bookmark_bar", "other", "synced"] {
        if let Some(node) = roots.get(key) {
            collect_bookmark_nodes(node, "", 0, &mut entries, &mut skipped_non_http);
        }
    }
    report.bookmarks_skipped += skipped_non_http;

    for (url, title, folder, added_at) in entries {
        let is_new = storage.import_bookmark(&url, &title, &folder, added_at, "chrome")?;
        if is_new {
            report.bookmarks_imported += 1;
        } else {
            report.bookmarks_skipped += 1;
        }
    }
    Ok(())
}

/// Bounds against pathological Bookmarks files (deeply nested folders
/// would otherwise overflow the stack; unbounded entries would bloat the DB).
const MAX_BOOKMARK_DEPTH: usize = 64;
const MAX_BOOKMARK_ENTRIES: usize = 50_000;

fn collect_bookmark_nodes(
    node: &serde_json::Value,
    folder: &str,
    depth: usize,
    out: &mut Vec<(String, String, String, i64)>,
    skipped_non_http: &mut usize,
) {
    if depth > MAX_BOOKMARK_DEPTH || out.len() >= MAX_BOOKMARK_ENTRIES {
        return;
    }
    let kind = node.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if kind == "url" {
        let url = node
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if is_http_url(&url) {
            // Never store/display an embedded password: strip the
            // userinfo before the URL (or a title that is just the
            // URL) reaches storage.
            let stripped = strip_url_userinfo(&url);
            let raw_title = node
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let title = if raw_title == url {
                stripped.clone()
            } else {
                raw_title.to_string()
            };
            let url = stripped;
            let added_at = node
                .get("date_added")
                .and_then(|v| {
                    v.as_str()
                        .and_then(|s| s.parse::<i64>().ok())
                        .or_else(|| v.as_i64())
                })
                .map(chrome_time_to_unix)
                .unwrap_or(0);
            out.push((url, title, folder.to_string(), added_at));
        } else {
            // javascript:/chrome:/file: bookmarks are not imported.
            *skipped_non_http += 1;
        }
        return;
    }
    if kind == "folder" || node.get("children").is_some() {
        let name = node
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let child_folder = if name.is_empty() {
            folder.to_string()
        } else if folder.is_empty() {
            name.to_string()
        } else {
            format!("{folder}/{name}")
        };
        if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
            for child in children {
                collect_bookmark_nodes(child, &child_folder, depth + 1, out, skipped_non_http);
            }
        }
    }
}

fn import_history(
    profile: &Path,
    storage: &Storage,
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let src = profile.join("History");
    if !src.exists() {
        report
            .warnings
            .push("Không tìm thấy tệp History trong hồ sơ.".to_string());
        return Ok(());
    }
    let temp = TempImportDir::new()?;
    let snapshot = copy_sqlite_to_temp(&src, &temp, "History.sqlite")?;
    let conn = open_snapshot(&snapshot)?;

    let query_with_hidden = "SELECT url, title, visit_count, last_visit_time FROM urls \
                             WHERE hidden = 0 ORDER BY last_visit_time DESC LIMIT ?1";
    let query_plain = "SELECT url, title, visit_count, last_visit_time FROM urls \
                       ORDER BY last_visit_time DESC LIMIT ?1";
    let rows: Vec<(String, String, i64, i64)> = {
        let mut stmt = match conn.prepare(query_with_hidden) {
            Ok(stmt) => stmt,
            Err(_) => conn.prepare(query_plain)?,
        };
        let mapped = stmt.query_map([MAX_HISTORY_ROWS], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1).unwrap_or_default(),
                row.get::<_, i64>(2).unwrap_or(1),
                row.get::<_, i64>(3).unwrap_or(0),
            ))
        })?;
        mapped.filter_map(|r| r.ok()).collect()
    };

    for (url, title, visit_count, last_visit_time) in rows {
        if !is_http_url(&url) {
            report.history_skipped += 1;
            continue;
        }
        // Strip userinfo before storage — including the title
        // fallback below, which would otherwise copy a URL-embedded
        // password into the title column.
        let stripped = strip_url_userinfo(&url);
        let title = if title.trim().is_empty() || title.trim() == url {
            stripped.clone()
        } else {
            title.trim().to_string()
        };
        let url = stripped;
        let is_new = storage.import_history_entry(
            &url,
            &title,
            chrome_time_to_unix(last_visit_time),
            visit_count.max(1),
            "chrome",
        )?;
        if is_new {
            report.history_imported += 1;
        } else {
            report.history_skipped += 1;
        }
    }
    Ok(())
}

fn import_passwords(
    profile: &Path,
    storage: &Storage,
    vault: &Vault,
    candidates: &[String],
    report: &mut ImportReport,
) -> Result<(), ImportError> {
    let src = profile.join("Login Data");
    if !src.exists() {
        report
            .warnings
            .push("Không tìm thấy tệp Login Data trong hồ sơ.".to_string());
        return Ok(());
    }
    let temp = TempImportDir::new()?;
    let snapshot = copy_sqlite_to_temp(&src, &temp, "LoginData.sqlite")?;
    let conn = open_snapshot(&snapshot)?;

    let rows: Vec<(String, String, Vec<u8>, i64, i64)> = {
        let mut stmt = conn.prepare(
            "SELECT origin_url, username_value, password_value, date_created, blacklisted_by_user \
             FROM logins ORDER BY origin_url, username_value",
        )?;
        let mapped = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1).unwrap_or_default(),
                row.get::<_, Vec<u8>>(2).unwrap_or_default(),
                row.get::<_, i64>(3).unwrap_or(0),
                row.get::<_, i64>(4).unwrap_or(0),
            ))
        })?;
        mapped.filter_map(|r| r.ok()).collect()
    };

    // Never silently overwrite a password already in the vault: importing
    // an old profile must not roll back a newer password. Existing
    // (origin, username) pairs are skipped before decryption, so their
    // plaintext is not even materialised. (storage.upsert_password would
    // overwrite on conflict, so this guard is what makes the reported
    // "skipped" count true.)
    let mut existing: std::collections::HashSet<(String, String)> = storage
        .list_passwords()?
        .into_iter()
        .map(|rec| (rec.origin_url, rec.username))
        .collect();
    let mut warned_kept_existing = false;

    let mut warned_unsupported = false;
    for (origin, username, blob, date_created, blacklisted) in rows {
        if blacklisted != 0 || blob.is_empty() || !is_http_url(&origin) {
            report.passwords_skipped += 1;
            continue;
        }
        // The origin is stored and shown in the password list: an
        // embedded userinfo password must not ride along. Strip
        // before the existing-record check so it matches the form
        // storage keeps.
        let origin = strip_url_userinfo(&origin);
        if existing.contains(&(origin.clone(), username.clone())) {
            report.passwords_skipped += 1;
            if !warned_kept_existing {
                warned_kept_existing = true;
                report.warnings.push(
                    "Một số mật khẩu đã có trong kho được giữ nguyên, không ghi đè bằng bản từ Chrome."
                        .to_string(),
                );
            }
            continue;
        }
        if !(blob.starts_with(b"v10") || blob.starts_with(b"v11")) {
            // Never log blob contents.
            report.passwords_failed += 1;
            if !warned_unsupported {
                warned_unsupported = true;
                report.warnings.push(
                    "Một số mật khẩu Chrome dùng định dạng mã hóa mới chưa hỗ trợ.".to_string(),
                );
            }
            continue;
        }
        match decrypt_chrome_linux_blob(&blob, candidates) {
            Ok((mut password, _idx)) => {
                let encrypted = vault.encrypt(password.as_bytes());
                scrub_string(&mut password);
                let encrypted = encrypted?;
                let is_new = storage.upsert_password(
                    &origin,
                    &username,
                    &encrypted,
                    chrome_time_to_unix(date_created).max(0),
                    "chrome",
                )?;
                if is_new {
                    // A duplicate row later in this same import is now
                    // "existing" too and will be skipped, not overwritten.
                    existing.insert((origin, username));
                    report.passwords_imported += 1;
                } else {
                    report.passwords_skipped += 1;
                }
            }
            Err(_) => {
                report.passwords_failed += 1;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::encrypt_chrome_linux_blob;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::UNIX_EPOCH;

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "shadow-import-{label}-{}-{nanos}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_fixture_profile(root: &Path) {
        let profile = root.join("Default");
        fs::create_dir_all(&profile).unwrap();

        let bookmarks = serde_json::json!({
            "roots": {
                "bookmark_bar": {
                    "type": "folder", "name": "Thanh dấu trang",
                    "children": [
                        {"type": "url", "name": "Example", "url": "https://example.com/", "date_added": "13370000000000000"},
                        {"type": "folder", "name": "Tài liệu", "children": [
                            {"type": "url", "name": "Rust", "url": "https://doc.rust-lang.org/", "date_added": "13370000001000000"},
                            {"type": "url", "name": "Scriptlet", "url": "javascript:alert(1)"}
                        ]}
                    ]
                },
                "other": {
                    "type": "folder", "name": "Other",
                    "children": [
                        {"type": "url", "name": "Tin", "url": "http://127.0.0.1:8765/light"}
                    ]
                },
                "synced": {"type": "folder", "name": "Synced", "children": []}
            }
        });
        fs::write(
            profile.join("Bookmarks"),
            serde_json::to_string_pretty(&bookmarks).unwrap(),
        )
        .unwrap();

        let conn = Connection::open(profile.join("History")).unwrap();
        conn.execute_batch(
            "CREATE TABLE urls (id INTEGER PRIMARY KEY, url TEXT, title TEXT, visit_count INTEGER, last_visit_time INTEGER, hidden INTEGER DEFAULT 0);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO urls (url,title,visit_count,last_visit_time,hidden) VALUES (?1,?2,?3,?4,?5)",
            rusqlite::params!["https://example.com/", "Example Domain", 5, 13370000000000000i64, 0],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO urls (url,title,visit_count,last_visit_time,hidden) VALUES (?1,?2,?3,?4,?5)",
            rusqlite::params!["https://www.youtube.com/", "YouTube", 2, 13370000010000000i64, 0],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO urls (url,title,visit_count,last_visit_time,hidden) VALUES (?1,?2,?3,?4,?5)",
            rusqlite::params!["chrome://settings/", "Settings", 1, 13370000020000000i64, 0],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO urls (url,title,visit_count,last_visit_time,hidden) VALUES (?1,?2,?3,?4,?5)",
            rusqlite::params!["https://hidden.example/", "Hidden", 1, 13370000020000000i64, 1],
        )
        .unwrap();
        drop(conn);

        let conn = Connection::open(profile.join("Login Data")).unwrap();
        conn.execute_batch(
            "CREATE TABLE logins (origin_url TEXT, username_value TEXT, password_value BLOB, date_created INTEGER, blacklisted_by_user INTEGER);",
        )
        .unwrap();
        let good = encrypt_chrome_linux_blob("peanuts", "mật-khẩu-1");
        let good2 = encrypt_chrome_linux_blob("peanuts", "hunter2");
        let wrong_key = encrypt_chrome_linux_blob("some-keyring-secret", "not-importable");
        conn.execute(
            "INSERT INTO logins VALUES (?1,?2,?3,?4,0)",
            rusqlite::params![
                "https://example.com/login",
                "alice@example.com",
                good,
                13370000000000000i64
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO logins VALUES (?1,?2,?3,?4,0)",
            rusqlite::params![
                "https://shop.example/login",
                "alice@example.com",
                good2,
                13370000000000000i64
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO logins VALUES (?1,?2,?3,?4,0)",
            rusqlite::params![
                "https://other.example/login",
                "bob",
                wrong_key,
                13370000000000000i64
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO logins VALUES (?1,?2,?3,?4,1)",
            rusqlite::params![
                "https://never.example/login",
                "eve",
                good,
                13370000000000000i64
            ],
        )
        .unwrap();
        // Unsupported (e.g. app-bound) format.
        conn.execute(
            "INSERT INTO logins VALUES (?1,?2,?3,?4,0)",
            rusqlite::params![
                "https://future.example/login",
                "frank",
                b"v20-unsupported".to_vec(),
                13370000000000000i64
            ],
        )
        .unwrap();
        drop(conn);
    }

    #[test]
    fn no_selection_reads_nothing() {
        let dir = temp_dir("noselect");
        let storage = Storage::open_in_memory().unwrap();
        let vault = Vault::from_key([1u8; 32]);
        let opts = ImportOptions::default();
        assert!(!opts.any());
        let err = import_chrome_with_keys(
            &dir.join("missing"),
            &opts,
            &storage,
            &vault,
            &["peanuts".into()],
        )
        .unwrap_err();
        assert!(matches!(err, ImportError::NoDataSelected));
        // The error must be NoDataSelected, not ProfileNotFound: nothing was touched.
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn full_import_of_synthetic_profile() {
        let dir = temp_dir("full");
        write_fixture_profile(&dir);
        let storage = Storage::open_in_memory().unwrap();
        let vault = Vault::from_key([42u8; 32]);
        let opts = ImportOptions {
            bookmarks: true,
            history: true,
            passwords: true,
        };
        let report =
            import_chrome_with_keys(&dir, &opts, &storage, &vault, &["peanuts".into()]).unwrap();

        assert_eq!(report.bookmarks_imported, 3, "three http(s) bookmarks");
        assert_eq!(
            report.bookmarks_skipped, 1,
            "javascript: bookmark counted as skipped"
        );
        assert_eq!(
            report.history_imported, 2,
            "chrome:// and hidden rows excluded"
        );
        assert_eq!(
            report.history_skipped, 1,
            "chrome:// row counted as skipped"
        );
        assert_eq!(report.passwords_imported, 2);
        assert_eq!(report.passwords_skipped, 1, "blacklisted entry skipped");
        assert_eq!(report.passwords_failed, 2, "wrong key + unsupported format");

        // Bookmarks are nested with folder paths and converted timestamps.
        let marks = storage.list_bookmarks(None).unwrap();
        assert_eq!(marks.len(), 3);
        let rust = marks.iter().find(|b| b.title == "Rust").unwrap();
        assert_eq!(rust.url, "https://doc.rust-lang.org/");
        assert_eq!(rust.folder, "Thanh dấu trang/Tài liệu");
        assert_eq!(rust.added_at, 13370000001 - CHROME_EPOCH_OFFSET_SECS);
        assert_eq!(rust.source, "chrome");

        // History.
        let hist = storage.history(10, None).unwrap();
        assert_eq!(hist.len(), 2);
        assert!(hist.iter().any(|h| h.url == "https://www.youtube.com/"));
        assert!(!hist.iter().any(|h| h.url.starts_with("chrome://")));
        let example = hist
            .iter()
            .find(|h| h.url == "https://example.com/")
            .unwrap();
        assert_eq!(example.visit_count, 5);
        assert_eq!(example.source, "chrome");

        // Passwords are stored encrypted and decrypt through the vault.
        let records = storage.list_passwords().unwrap();
        assert_eq!(records.len(), 2);
        for rec in &records {
            let ct = storage.password_ciphertext(rec.id).unwrap().unwrap();
            let plain = vault.decrypt_string(&ct).unwrap();
            match rec.username.as_str() {
                "alice@example.com" if rec.origin_url.contains("example.com/login") => {
                    assert_eq!(plain, "mật-khẩu-1")
                }
                "alice@example.com" => assert_eq!(plain, "hunter2"),
                other => panic!("unexpected imported account {other}"),
            }
        }

        // Nothing in the report may contain a password plaintext.
        let serialized = serde_json::to_string(&report).unwrap();
        assert!(!serialized.contains("mật-khẩu-1"));
        assert!(!serialized.contains("hunter2"));
        assert!(!serialized.contains("not-importable"));

        // A second import does not duplicate anything.
        let report2 =
            import_chrome_with_keys(&dir, &opts, &storage, &vault, &["peanuts".into()]).unwrap();
        assert_eq!(report2.bookmarks_imported, 0);
        assert_eq!(report2.bookmarks_skipped, 4, "3 duplicates + javascript:");
        assert_eq!(report2.history_imported, 0);
        assert_eq!(report2.history_skipped, 3, "2 duplicates + chrome://");
        assert_eq!(report2.passwords_imported, 0);
        assert_eq!(report2.passwords_skipped, 3);
        assert_eq!(storage.list_bookmarks(None).unwrap().len(), 3);
        assert_eq!(storage.history(10, None).unwrap().len(), 2);
        assert_eq!(storage.password_count().unwrap(), 2);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn selecting_one_category_only_imports_that_category() {
        let dir = temp_dir("one");
        write_fixture_profile(&dir);
        let storage = Storage::open_in_memory().unwrap();
        let vault = Vault::from_key([3u8; 32]);
        let opts = ImportOptions {
            bookmarks: false,
            history: false,
            passwords: true,
        };
        let report =
            import_chrome_with_keys(&dir, &opts, &storage, &vault, &["peanuts".into()]).unwrap();
        assert_eq!(report.bookmarks_imported, 0);
        assert_eq!(report.history_imported, 0);
        assert_eq!(report.passwords_imported, 2);
        assert!(storage.list_bookmarks(None).unwrap().is_empty());
        assert!(storage.history(10, None).unwrap().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_profile_file_becomes_warning_not_crash() {
        let dir = temp_dir("warn");
        let profile = dir.join("Default");
        fs::create_dir_all(&profile).unwrap();
        let storage = Storage::open_in_memory().unwrap();
        let vault = Vault::from_key([4u8; 32]);
        let opts = ImportOptions {
            bookmarks: true,
            history: true,
            passwords: true,
        };
        let report =
            import_chrome_with_keys(&dir, &opts, &storage, &vault, &["peanuts".into()]).unwrap();
        assert_eq!(report.warnings.len(), 3);
        assert_eq!(
            report.bookmarks_imported + report.history_imported + report.passwords_imported,
            0
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unconsented_categories_are_never_read() {
        // Corrupt files for the categories the user did NOT tick must not
        // affect (or even be opened by) an import of one category.
        let dir = temp_dir("consent");
        write_fixture_profile(&dir);
        let profile = dir.join("Default");
        fs::write(profile.join("History"), b"not a sqlite database").unwrap();
        fs::write(profile.join("Login Data"), b"also not sqlite").unwrap();

        let storage = Storage::open_in_memory().unwrap();
        let vault = Vault::from_key([9u8; 32]);
        let report = import_chrome_with_keys(
            &dir,
            &ImportOptions::only_bookmarks(),
            &storage,
            &vault,
            &["peanuts".into()],
        )
        .unwrap();
        assert_eq!(report.bookmarks_imported, 3);
        assert_eq!(report.history_imported, 0);
        assert_eq!(report.passwords_imported, 0);
        assert!(storage.history(10, None).unwrap().is_empty());
        assert_eq!(storage.password_count().unwrap(), 0);

        // And the mirror image: history-only import ignores a corrupt
        // Bookmarks file and Login Data.
        let dir2 = temp_dir("consent2");
        write_fixture_profile(&dir2);
        let profile2 = dir2.join("Default");
        fs::write(profile2.join("Bookmarks"), b"{broken json").unwrap();
        fs::write(profile2.join("Login Data"), b"not sqlite").unwrap();
        let storage = Storage::open_in_memory().unwrap();
        let report = import_chrome_with_keys(
            &dir2,
            &ImportOptions::only_history(),
            &storage,
            &vault,
            &["peanuts".into()],
        )
        .unwrap();
        assert_eq!(report.history_imported, 2);
        assert!(storage.list_bookmarks(None).unwrap().is_empty());
        assert_eq!(storage.password_count().unwrap(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&dir2).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn temp_import_dir_refuses_preplanted_symlink_and_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let base = temp_dir("tempsymlink");
        let target = base.join("victim");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("marker"), b"keep").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();

        // A symlink pre-planted at the candidate path must be refused,
        // not followed (and its target must not be chmodded to 0700).
        let planted = base.join(format!("{TEMP_IMPORT_PREFIX}1234-deadbeef"));
        std::os::unix::fs::symlink(&target, &planted).unwrap();
        let err = match TempImportDir::create_at(planted.clone()) {
            Ok(_) => panic!("pre-planted symlink must be refused"),
            Err(e) => e,
        };
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(target.join("marker")).unwrap(), b"keep");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o755
        );

        // An existing real directory is refused too.
        match TempImportDir::create_at(target.clone()) {
            Ok(_) => panic!("existing directory must be refused"),
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists),
        }

        // Fresh dirs are unpredictable-named, real, and 0700; Drop removes.
        let temp = TempImportDir::new_in(&base).unwrap();
        let path = temp.0.clone();
        assert!(path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(TEMP_IMPORT_PREFIX));
        assert!(!fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        drop(temp);
        assert!(!path.exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn copy_to_temp_refuses_preplanted_destination_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let base = temp_dir("copysymlink");
        let src = base.join("Login Data");
        fs::write(&src, b"fixture-login-data").unwrap();
        let victim = base.join("victim");
        fs::write(&victim, b"original").unwrap();

        let temp = TempImportDir::new_in(&base).unwrap();
        // Destination already exists as a symlink: copy must fail and
        // must not write through the link.
        std::os::unix::fs::symlink(&victim, temp.0.join("LoginData.sqlite")).unwrap();
        assert!(copy_sqlite_to_temp(&src, &temp, "LoginData.sqlite").is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"original");

        // Normal copy lands owner-only with identical contents.
        let dst = copy_sqlite_to_temp(&src, &temp, "History.sqlite").unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"fixture-login-data");
        assert_eq!(
            fs::metadata(&dst).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(temp);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn stale_temp_import_dirs_are_swept_after_crash() {
        let base = temp_dir("sweep");
        // Leftover from a crashed import: owner pid cannot exist.
        let stale = base.join(format!("{TEMP_IMPORT_PREFIX}4294967295-cafe"));
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join("LoginData.sqlite"), b"leftover").unwrap();
        // Same age but owner still alive (this process): keep.
        let live = base.join(format!("{TEMP_IMPORT_PREFIX}{}-beef", std::process::id()));
        fs::create_dir_all(&live).unwrap();
        // Unrelated directory: keep.
        let other = base.join("someone-elses-dir");
        fs::create_dir_all(&other).unwrap();
        #[cfg(unix)]
        let link = {
            let link = base.join(format!("{TEMP_IMPORT_PREFIX}4294967295-link"));
            std::os::unix::fs::symlink(&other, &link).unwrap();
            link
        };

        // Two hours later: dead-pid leftover is swept, the rest survive.
        let later = SystemTime::now() + std::time::Duration::from_secs(2 * 60 * 60);
        sweep_stale_import_dirs(&base, later);
        assert!(!stale.exists(), "crashed import leftover swept");
        assert!(live.exists(), "live owner's dir kept");
        assert!(other.exists(), "unrelated dir kept");
        #[cfg(unix)]
        assert!(
            fs::symlink_metadata(&link).is_ok(),
            "symlink never followed/removed by sweep"
        );

        // Fresh leftovers are not swept immediately.
        let fresh = base.join(format!("{TEMP_IMPORT_PREFIX}4294967295-fresh"));
        fs::create_dir_all(&fresh).unwrap();
        sweep_stale_import_dirs(&base, SystemTime::now());
        assert!(fresh.exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn reimport_never_overwrites_existing_password() {
        let dir = temp_dir("nooverwrite");
        write_fixture_profile(&dir);
        let storage = Storage::open_in_memory().unwrap();
        let vault = Vault::from_key([7u8; 32]);
        let opts = ImportOptions::only_passwords();
        let report =
            import_chrome_with_keys(&dir, &opts, &storage, &vault, &["peanuts".into()]).unwrap();
        assert_eq!(report.passwords_imported, 2);

        // The profile now carries a *different* (e.g. older) password for
        // the same origin+username; re-importing must keep the vault copy.
        let login_data = dir.join("Default").join("Login Data");
        let conn = Connection::open(&login_data).unwrap();
        conn.execute(
            "UPDATE logins SET password_value = ?1 WHERE origin_url = ?2",
            rusqlite::params![
                encrypt_chrome_linux_blob("peanuts", "rolled-back-password"),
                "https://example.com/login"
            ],
        )
        .unwrap();
        drop(conn);

        let report2 =
            import_chrome_with_keys(&dir, &opts, &storage, &vault, &["peanuts".into()]).unwrap();
        assert_eq!(report2.passwords_imported, 0);
        // 2 already-in-vault + 1 blacklisted; wrong-key + unsupported fail.
        assert_eq!(report2.passwords_skipped, 3);
        assert_eq!(report2.passwords_failed, 2);
        assert!(
            report2.warnings.iter().any(|w| w.contains("không ghi đè")),
            "keeping existing passwords is reported, not silent: {:?}",
            report2.warnings
        );

        let records = storage.list_passwords().unwrap();
        assert_eq!(records.len(), 2);
        let example = records
            .iter()
            .find(|r| r.origin_url.contains("example.com/login"))
            .unwrap();
        let ct = storage.password_ciphertext(example.id).unwrap().unwrap();
        assert_eq!(vault.decrypt_string(&ct).unwrap(), "mật-khẩu-1");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn env_safe_storage_key_is_consumed_and_removed() {
        // Serialised by construction: no other test touches this var,
        // and the helper is exercised directly so the OS keyring is
        // never probed from a unit test.
        std::env::set_var(SAFE_STORAGE_KEY_ENV, "env-secret-fixture");
        assert_eq!(
            take_env_safe_storage_key().as_deref(),
            Some("env-secret-fixture")
        );
        // Gone from the environment: child processes spawned later
        // cannot inherit it, and a second read gets nothing.
        assert!(std::env::var_os(SAFE_STORAGE_KEY_ENV).is_none());
        assert_eq!(take_env_safe_storage_key(), None);
        // Even an empty value is removed, not left behind.
        std::env::set_var(SAFE_STORAGE_KEY_ENV, "");
        assert_eq!(take_env_safe_storage_key(), None);
        assert!(std::env::var_os(SAFE_STORAGE_KEY_ENV).is_none());
    }

    #[test]
    fn import_strips_url_userinfo_everywhere() {
        let dir = temp_dir("userinfo");
        let profile = dir.join("Default");
        fs::create_dir_all(&profile).unwrap();
        let bookmarks = serde_json::json!({
            "roots": {"bookmark_bar": {"type": "folder", "name": "Bar", "children": [
                {"type": "url", "name": "https://u:bm-pass@bm.example/",
                 "url": "https://u:bm-pass@bm.example/"}
            ]}, "other": {"type": "folder", "name": "Other", "children": []},
             "synced": {"type": "folder", "name": "Synced", "children": []}}
        });
        fs::write(
            profile.join("Bookmarks"),
            serde_json::to_string(&bookmarks).unwrap(),
        )
        .unwrap();
        let conn = Connection::open(profile.join("History")).unwrap();
        conn.execute_batch(
            "CREATE TABLE urls (id INTEGER PRIMARY KEY, url TEXT, title TEXT, visit_count INTEGER, last_visit_time INTEGER, hidden INTEGER DEFAULT 0);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO urls (url,title,visit_count,last_visit_time,hidden) VALUES (?1,'',1,?2,0)",
            rusqlite::params!["https://u:hist-pass@hist.example/", 13370000000000000i64],
        )
        .unwrap();
        drop(conn);
        let conn = Connection::open(profile.join("Login Data")).unwrap();
        conn.execute_batch(
            "CREATE TABLE logins (origin_url TEXT, username_value TEXT, password_value BLOB, date_created INTEGER, blacklisted_by_user INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO logins VALUES (?1,'alice',?2,?3,0)",
            rusqlite::params![
                "https://u:origin-pass@login.example/",
                encrypt_chrome_linux_blob("peanuts", "vault-pass"),
                13370000000000000i64
            ],
        )
        .unwrap();
        drop(conn);

        let storage = Storage::open_in_memory().unwrap();
        let vault = Vault::from_key([3u8; 32]);
        let opts = ImportOptions {
            bookmarks: true,
            history: true,
            passwords: true,
        };
        let report =
            import_chrome_with_keys(&dir, &opts, &storage, &vault, &["peanuts".into()]).unwrap();
        assert_eq!(report.bookmarks_imported, 1);
        assert_eq!(report.history_imported, 1);
        assert_eq!(report.passwords_imported, 1);

        let bm = storage.list_bookmarks(None).unwrap();
        assert_eq!(bm[0].url, "https://bm.example/");
        assert_eq!(bm[0].title, "https://bm.example/");
        let hist = storage.history(10, None).unwrap();
        assert_eq!(hist[0].url, "https://hist.example/");
        // Empty title fell back to the stripped URL, not the raw one.
        assert_eq!(hist[0].title, "https://hist.example/");
        let pw = storage.list_passwords().unwrap();
        assert_eq!(pw[0].origin_url, "https://login.example/");
        for secret in ["bm-pass", "hist-pass", "origin-pass"] {
            assert!(!format!("{bm:?}{hist:?}{pw:?}").contains(secret));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn chrome_timestamps_convert() {
        assert_eq!(chrome_time_to_unix(0), 0);
        assert_eq!(
            chrome_time_to_unix((CHROME_EPOCH_OFFSET_SECS + 1_700_000_000) * 1_000_000),
            1_700_000_000
        );
    }
}
