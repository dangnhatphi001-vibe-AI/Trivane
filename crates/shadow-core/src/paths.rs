//! Filesystem locations for Trivane data, caches and bundled engines.
//!
//! Profile layout (the durable, Chrome-like user profile — everything
//! that must survive closing the app lives under [`ShadowPaths::root`],
//! by default `~/.local/share/shadowbrowser`):
//!
//! ```text
//! <root>/shadowbrowser.db      history, bookmarks, settings, session,
//!                               downloads, encrypted passwords
//! <root>/vault.key              AES-256-GCM key for the password vault
//! <root>/engines/webkit/        WebKitGTK website data (localStorage,
//!                               IndexedDB, HSTS, …) + cookies.sqlite
//! <root>/engines/cef/profile/   CEF/Chromium profile (cookies,
//!                               localStorage, cache) — root_cache_path
//!                               is <root>/engines/cef
//! <root>/engines/servo/         Servo data dir (XDG_DATA_HOME target
//!                               for the servoshell child; see
//!                               `servo_data_dir`)
//! <cache_root>/                 disposable only: logs, WebKit cache,
//!                               Servo cache (default
//!                               ~/.cache/shadowbrowser)
//! ```
//!
//! Before v0.4.12 the CEF profile lived under the cache root
//! (`<cache>/cef/profile`, on some machines behind a `~/.cache`
//! symlink) and WebKitGTK used its implicit default data manager
//! (dirs derived from the program name, cookies in memory only).
//! [`ShadowPaths::ensure`] migrates both into the profile by copying
//! — never moving or deleting the source, never overwriting an
//! existing target.

use std::env;
use std::path::{Path, PathBuf};

fn non_empty_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn home_dir() -> PathBuf {
    non_empty_env("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// Expand a leading `~` to `$HOME`. Does not touch the filesystem.
pub fn expand_tilde(input: &str) -> PathBuf {
    if input == "~" {
        return home_dir();
    }
    if let Some(rest) = input.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(input)
}

#[derive(Clone, Debug)]
pub struct ShadowPaths {
    /// User data (database, vault key).
    pub root: PathBuf,
    /// Cache / logs / engine scratch.
    pub cache_root: PathBuf,
}

impl ShadowPaths {
    pub fn discover() -> Self {
        let root = if let Some(custom) = non_empty_env("SHADOW_HOME") {
            expand_tilde(&custom)
        } else {
            let data_home = non_empty_env("XDG_DATA_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home_dir().join(".local/share"));
            data_home.join("shadowbrowser")
        };
        let cache_root = if let Some(custom) = non_empty_env("SHADOW_CACHE_DIR") {
            expand_tilde(&custom)
        } else {
            let cache_home = non_empty_env("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home_dir().join(".cache"));
            cache_home.join("shadowbrowser")
        };
        Self { root, cache_root }
    }

    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let cache_root = root.join("cache");
        Self { root, cache_root }
    }

    pub fn db_path(&self) -> PathBuf {
        self.root.join("shadowbrowser.db")
    }

    pub fn vault_key_path(&self) -> PathBuf {
        self.root.join("vault.key")
    }

    /// The durable user profile directory (see module docs).
    pub fn profile_dir(&self) -> &Path {
        &self.root
    }

    /// Legacy CEF location under the cache root (pre-v0.4.12). Only
    /// used as the migration source; new CEF data never goes here.
    pub fn cef_cache_dir(&self) -> PathBuf {
        self.cache_root.join("cef")
    }

    /// CEF `root_cache_path`: inside the profile so cookies/logins
    /// survive cache cleaners and a symlinked `~/.cache`. The helper
    /// puts the actual Chromium profile in `profile/` below this.
    pub fn cef_profile_root(&self) -> PathBuf {
        self.root.join("engines").join("cef")
    }

    /// WebKitGTK `base-data-directory`: localStorage/IndexedDB/HSTS.
    pub fn webkit_data_dir(&self) -> PathBuf {
        self.root.join("engines").join("webkit")
    }

    /// WebKitGTK cookie jar (SQLite persistent storage). Without an
    /// explicit file WebKit keeps cookies in memory only and every
    /// login is lost on restart — the original profile bug.
    pub fn webkit_cookie_file(&self) -> PathBuf {
        self.webkit_data_dir().join("cookies.sqlite")
    }

    /// WebKitGTK `base-cache-directory` (disposable HTTP cache).
    pub fn webkit_cache_dir(&self) -> PathBuf {
        self.cache_root.join("webkit")
    }

    /// Servo data root. servoshell stores localStorage under
    /// `$XDG_DATA_HOME/servoshell`, so the child should be launched
    /// with `XDG_DATA_HOME` pointing here (and `--config-dir` at
    /// [`Self::servo_config_dir`]) to keep Servo site data inside
    /// the Trivane profile instead of `~/.local/share/servoshell`.
    pub fn servo_data_dir(&self) -> PathBuf {
        self.root.join("engines").join("servo")
    }

    pub fn servo_config_dir(&self) -> PathBuf {
        self.servo_data_dir().join("config")
    }

    pub fn servo_cache_dir(&self) -> PathBuf {
        self.cache_root.join("servo")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.cache_root.join("logs")
    }

    pub fn ensure(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        // Cache is disposable: a broken cache path must never stop
        // the browser opening (chaos test 22/12: cache as a plain
        // file killed the GUI). Engines recreate what they can.
        let _ = std::fs::create_dir_all(&self.cache_root);
        std::fs::create_dir_all(self.logs_dir())?;
        for dir in [
            self.webkit_data_dir(),
            self.webkit_cache_dir(),
            self.cef_profile_root(),
            self.servo_data_dir(),
            self.servo_config_dir(),
            self.servo_cache_dir(),
        ] {
            std::fs::create_dir_all(&dir)?;
        }
        // The data root holds the vault key and the password database:
        // owner-only like a Chrome profile directory.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [
                &self.root,
                &self.webkit_data_dir(),
                &self.cef_profile_root(),
            ] {
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            }
        }
        self.migrate_legacy_engine_data();
        self.cleanup_google_cookies_once();
        Ok(())
    }

    /// One-time repair (23/12/2026): snapshot cookie injection created
    /// host-only duplicate Google cookies in both engine profiles and
    /// Google answered CookieMismatch on WebKit AND CEF. Delete only
    /// google/youtube-family cookies from both cookie stores, after
    /// backing the DB files up under `<root>/backups/`. Marker file
    /// prevents re-running (a fresh Google login must survive).
    /// Best-effort: any failure leaves data intact and retries next
    /// start (marker is only written after both stores are handled).
    fn cleanup_google_cookies_once(&self) {
        let marker = self.root.join("google-cookie-cleanup-v1.done");
        if marker.exists() {
            return;
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let backup_dir = self.root.join("backups").join(format!("google-cookies-{ts}"));
        let stores: [(std::path::PathBuf, &str, &str); 2] = [
            (
                self.webkit_cookie_file(),
                "moz_cookies",
                "host",
            ),
            (
                self.cef_profile_root().join("Default").join("Cookies"),
                "cookies",
                "host_key",
            ),
        ];
        let mut all_ok = true;
        for (db, table, host_col) in &stores {
            if !db.is_file() {
                continue;
            }
            // Backup first; if backup fails, do not touch this store.
            let backed = std::fs::create_dir_all(&backup_dir).is_ok()
                && std::fs::copy(
                    db,
                    backup_dir.join(format!(
                        "{}-{}",
                        table,
                        db.file_name().unwrap_or_default().to_string_lossy()
                    )),
                )
                .is_ok();
            if !backed {
                eprintln!("[profile] không backup được {} — bỏ qua dọn cookie Google", db.display());
                all_ok = false;
                continue;
            }
            match rusqlite::Connection::open(db) {
                Ok(conn) => {
                    let sql = format!(
                        "DELETE FROM {table} WHERE lower({host_col}) LIKE '%google%'                          OR lower({host_col}) LIKE '%youtube%'                          OR lower({host_col}) LIKE '%youtu.be%'"
                    );
                    match conn.execute(&sql, []) {
                        Ok(n) => eprintln!(
                            "[profile] đã dọn {n} cookie Google/YouTube hỏng khỏi {} (backup ở {})",
                            db.display(),
                            backup_dir.display()
                        ),
                        Err(e) => {
                            eprintln!("[profile] dọn cookie Google {} lỗi: {e}", db.display());
                            all_ok = false;
                        }
                    }
                }
                Err(e) => {
                    eprintln!("[profile] mở {} lỗi: {e}", db.display());
                    all_ok = false;
                }
            }
        }
        if all_ok {
            let _ = std::fs::write(&marker, format!("{ts}\n"));
        }
    }

    /// One-time, copy-only migration of pre-v0.4.12 engine data into
    /// the profile. Best-effort: a failure leaves the source intact
    /// and is retried on the next start (the target only appears
    /// once a copy completes — see [`copy_dir_if_absent`]).
    fn migrate_legacy_engine_data(&self) {
        // CEF: <cache>/cef/profile -> <root>/engines/cef/profile.
        let legacy_cef = self.cef_cache_dir().join("profile");
        let cef_profile = self.cef_profile_root().join("profile");
        match copy_dir_if_absent(&legacy_cef, &cef_profile) {
            Ok(true) => eprintln!(
                "[profile] đã chép profile CEF cũ {} -> {} (bản cũ giữ nguyên)",
                legacy_cef.display(),
                cef_profile.display()
            ),
            Ok(false) => {}
            Err(e) => eprintln!(
                "[profile] không chép được profile CEF cũ {}: {e} (bản cũ giữ nguyên, sẽ thử lại lần sau)",
                legacy_cef.display()
            ),
        }
        // WebKitGTK default data manager wrote straight into the
        // profile root (storage/, hsts-storage.sqlite, mediakeys/)
        // because the program name is "shadowbrowser". Move a copy
        // under engines/webkit/ where the explicit manager looks.
        for name in ["storage", "mediakeys"] {
            let src = self.root.join(name);
            let dst = self.webkit_data_dir().join(name);
            match copy_dir_if_absent(&src, &dst) {
                Ok(true) => eprintln!(
                    "[profile] đã chép dữ liệu WebKit cũ {} -> {} (bản cũ giữ nguyên)",
                    src.display(),
                    dst.display()
                ),
                Ok(false) => {}
                Err(e) => eprintln!("[profile] không chép được {}: {e}", src.display()),
            }
        }
        let legacy_hsts = self.root.join("hsts-storage.sqlite");
        let hsts = self.webkit_data_dir().join("hsts-storage.sqlite");
        if legacy_hsts.is_file() && !hsts.exists() {
            match copy_file_if_absent(&legacy_hsts, &hsts) {
                Ok(true) => eprintln!(
                    "[profile] đã chép {} -> {} (bản cũ giữ nguyên)",
                    legacy_hsts.display(),
                    hsts.display()
                ),
                Ok(false) => {}
                Err(e) => eprintln!("[profile] không chép được {}: {e}", legacy_hsts.display()),
            }
        }
    }
}

/// Copy a directory tree to `dst` only when `dst` does not exist yet.
/// The copy lands in a sibling temp directory first and is renamed
/// into place, so an interrupted migration never leaves a half-copied
/// profile that later starts would mistake for the real one. The
/// source is never modified or deleted. Symlinks and special files
/// (sockets, locks-by-symlink such as Chromium's `SingletonLock`)
/// are skipped rather than followed. Returns `true` when a copy was
/// made.
pub fn copy_dir_if_absent(src: &Path, dst: &Path) -> std::io::Result<bool> {
    if dst.exists() || !src.is_dir() {
        return Ok(false);
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = dst.with_extension(format!("migrating-{}", std::process::id()));
    // A stale temp from a crashed earlier attempt is ours to reuse
    // only by replacing it; it is never user data (the real target
    // does not exist yet, which is why we are here).
    remove_migration_temp(&tmp)?;
    let result = copy_dir_recursive(src, &tmp).and_then(|()| std::fs::rename(&tmp, dst));
    if result.is_err() {
        let _ = remove_migration_temp(&tmp);
    }
    result.map(|()| true)
}

/// Remove a migration temp path we created. A planted symlink is
/// unlinked, never followed into whatever it points at.
fn remove_migration_temp(tmp: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(tmp) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => std::fs::remove_file(tmp),
        Ok(_) => std::fs::remove_dir_all(tmp),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if file_type.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
        // Symlinks / sockets / fifos: skipped on purpose (see above).
    }
    Ok(())
}

/// Copy one file only when the target does not exist; source intact.
pub fn copy_file_if_absent(src: &Path, dst: &Path) -> std::io::Result<bool> {
    if dst.exists() || !src.is_file() {
        return Ok(false);
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // create_new so a racing creator wins instead of being clobbered.
    let mut input = std::fs::File::open(src)?;
    let mut output = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(e),
    };
    std::io::copy(&mut input, &mut output)?;
    Ok(true)
}

/// Locations of the bundled engines. None of these are loaded just by
/// discovering them.
#[derive(Clone, Debug)]
pub struct EnginePaths {
    pub root: PathBuf,
    pub servo_bin: PathBuf,
    pub cef_helper: PathBuf,
    pub cef_root: Option<PathBuf>,
}

impl EnginePaths {
    pub fn discover() -> Self {
        let root = non_empty_env("SHADOW_ROOT")
            .map(|p| expand_tilde(&p))
            .filter(|p| p.join("engines").is_dir())
            .unwrap_or_else(find_repo_root);

        let servo_bin = non_empty_env("SHADOW_SERVO_BIN")
            .map(|p| expand_tilde(&p))
            .unwrap_or_else(|| root.join("engines/servo/servo/servoshell"));

        let cef_helper = non_empty_env("SHADOW_CEF_HELPER")
            .map(|p| expand_tilde(&p))
            .unwrap_or_else(|| root.join("dist/cef/shadow-cef"));

        let cef_root = non_empty_env("SHADOW_CEF_ROOT")
            .map(|p| expand_tilde(&p))
            .or_else(|| find_cef_root(&root))
            .or_else(|| {
                // Packaged flat layout: dist/cef/{libcef.so,Resources,…}
                // next to the shadow-cef helper.
                let flat = root.join("dist/cef");
                flat.join("libcef.so").exists().then_some(flat)
            })
            .or_else(|| {
                // Allow CEF_ROOT set by developers.
                non_empty_env("CEF_ROOT").map(|p| expand_tilde(&p))
            });

        Self {
            root,
            servo_bin,
            cef_helper,
            cef_root,
        }
    }

    /// Directory containing `libcef.so`. Two layouts are supported: the
    /// upstream CEF binary distribution (`<root>/Release/libcef.so`) and
    /// the packaged flat layout (`<root>/libcef.so`, e.g. `dist/cef`).
    pub fn cef_release_dir(&self) -> Option<PathBuf> {
        self.cef_root.as_ref().map(|r| {
            let nested = r.join("Release");
            if nested.join("libcef.so").exists() || !r.join("libcef.so").exists() {
                nested
            } else {
                r.clone()
            }
        })
    }

    pub fn cef_resources_dir(&self) -> Option<PathBuf> {
        self.cef_root.as_ref().map(|r| {
            let nested = r.join("Resources");
            if nested.is_dir() {
                nested
            } else {
                r.clone()
            }
        })
    }

    pub fn cef_locales_dir(&self) -> Option<PathBuf> {
        let resources = self.cef_resources_dir()?;
        let nested = resources.join("locales");
        if nested.is_dir() {
            return Some(nested);
        }
        self.cef_root.as_ref().map(|r| r.join("locales"))
    }

    pub fn servo_available(&self) -> bool {
        is_executable(&self.servo_bin)
    }

    /// Whether this build can render with WebKitGTK. WebKitGTK is linked into
    /// the browser binary at compile time, so any Linux build has it.
    pub fn webkit_available(&self) -> bool {
        cfg!(target_os = "linux")
    }

    pub fn cef_available(&self) -> bool {
        if self.cef_root.is_none() || !is_executable(&self.cef_helper) {
            return false;
        }
        let (Some(release), Some(resources)) = (self.cef_release_dir(), self.cef_resources_dir())
        else {
            return false;
        };
        // Flat layout keeps icudtl.dat/resources.pak beside libcef.so.
        let data_dir = if resources.join("icudtl.dat").exists() {
            resources
        } else {
            release.clone()
        };
        release.join("libcef.so").exists()
            && data_dir.join("icudtl.dat").exists()
            && data_dir.join("resources.pak").exists()
    }
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(meta) => meta.is_file() && meta.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}

fn find_cef_root(root: &Path) -> Option<PathBuf> {
    let chromium_dir = root.join("engines/chromium");
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(&chromium_dir)
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("cef_binary_"))
                && p.join("Release/libcef.so").exists()
        })
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

fn find_repo_root() -> PathBuf {
    let mut starts = Vec::new();
    if let Ok(cwd) = env::current_dir() {
        starts.push(cwd);
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            starts.push(parent.to_path_buf());
        }
    }
    // During development the binary lives in <repo>/target/{debug,release}.
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    starts.push(manifest.join("../.."));

    for start in starts {
        for ancestor in start.ancestors() {
            if ancestor.join("engines/servo/servo/servoshell").exists()
                || ancestor.join("engines").is_dir()
                || ancestor.join("dist/cef/shadow-cef").exists()
            {
                return ancestor.to_path_buf();
            }
        }
    }
    manifest.join("../..")
}

// ---------------------------------------------------------------------------
// Extension directory validation
//
// An unpacked Chrome extension is arbitrary code running with broad
// privileges inside Chromium, so a directory is never trusted just because
// it was named in settings or in `SHADOW_EXTENSION_DIRS`. Validation here
// only *inspects* (stat + read `manifest.json`); it never loads anything.
// Callers decide consent: see `settings::Settings::apply_env`, which refuses
// to auto-enable directories the user has not already consented to.

/// Largest `manifest.json` we are willing to parse (real ones are a few KB).
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// Permissions / host patterns that give an extension reach far beyond a
/// single site. Presence is a warning for the report, not a rejection:
/// plenty of legitimate extensions (ad blockers) need them, but the user
/// should see them named before consenting.
pub const BROAD_EXTENSION_PERMISSIONS: &[&str] = &[
    "<all_urls>",
    "*://*/*",
    "http://*/*",
    "https://*/*",
    "cookies",
    "debugger",
    "history",
    "nativeMessaging",
    "privacy",
    "proxy",
    "tabs",
    "webRequest",
    "webRequestBlocking",
];

/// Result of inspecting one candidate extension directory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtensionDirCheck {
    /// Entry exactly as configured (env / persisted settings).
    pub input: String,
    /// Canonicalized directory, when it exists.
    pub resolved: Option<PathBuf>,
    /// `name` from `manifest.json` (may be an `__MSG_…__` i18n key).
    pub name: Option<String>,
    pub manifest_version: Option<u64>,
    /// Broad permissions found in the manifest, sorted, de-duplicated.
    pub broad_permissions: Vec<String>,
    /// Hard failures: this directory must not be loaded.
    pub errors: Vec<String>,
    /// Soft findings worth showing the user (symlink, group-writable,
    /// broad permissions, …).
    pub warnings: Vec<String>,
}

impl ExtensionDirCheck {
    pub fn is_valid(&self) -> bool {
        self.errors.is_empty() && self.resolved.is_some()
    }

    /// One-line human summary for logs / a future settings-dialog report.
    pub fn summary_line(&self) -> String {
        let label = match (&self.name, self.manifest_version) {
            (Some(name), Some(v)) => format!("{name} (manifest v{v})"),
            (Some(name), None) => name.clone(),
            _ => self.input.clone(),
        };
        if self.is_valid() {
            let mut line = format!("extension hợp lệ: {label} tại {}", self.input);
            if !self.broad_permissions.is_empty() {
                line.push_str(&format!(
                    " — quyền rộng: {}",
                    self.broad_permissions.join(", ")
                ));
            }
            line
        } else {
            format!(
                "extension bị loại: {} — {}",
                self.input,
                self.errors.join("; ")
            )
        }
    }
}

#[cfg(unix)]
fn current_uid() -> Option<u32> {
    // No libc dependency in shadow-core; /proc/self/status is authoritative
    // on the Linux target and absent elsewhere (check is then skipped).
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("Uid:"))?;
    // Uid: real effective saved fs — effective is what the process runs as.
    line.split_whitespace().nth(2)?.parse().ok()
}

#[cfg(not(unix))]
fn current_uid() -> Option<u32> {
    None
}

/// Owner / writability checks for a path that will supply executable code.
/// Another local user owning it, or anyone being able to write it, means
/// that user can swap the extension's code under us.
fn check_code_path_ownership(path: &Path, what: &str, check: &mut ExtensionDirCheck) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        if let Some(uid) = current_uid() {
            if meta.uid() != uid {
                check.errors.push(format!(
                    "{what} thuộc user khác (uid {} ≠ uid {uid})",
                    meta.uid()
                ));
            }
        }
        let mode = meta.permissions().mode();
        if mode & 0o002 != 0 {
            check
                .errors
                .push(format!("{what} ai cũng ghi được (mode {:o})", mode & 0o777));
        } else if mode & 0o020 != 0 {
            check.warnings.push(format!(
                "{what} ghi được bởi group (mode {:o})",
                mode & 0o777
            ));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, what, check);
    }
}

/// Inspect one extension directory entry. Never panics on bad input and
/// never follows through to loading: every problem lands in
/// [`ExtensionDirCheck::errors`] / `warnings` for the caller to report.
pub fn check_extension_dir(input: &str) -> ExtensionDirCheck {
    let mut check = ExtensionDirCheck {
        input: input.to_string(),
        ..ExtensionDirCheck::default()
    };
    let trimmed = input.trim();
    if trimmed.is_empty() {
        check.errors.push("đường dẫn rỗng".to_string());
        return check;
    }
    if trimmed.chars().any(|c| c.is_control()) {
        check
            .errors
            .push("đường dẫn chứa ký tự điều khiển".to_string());
        return check;
    }
    let expanded = expand_tilde(trimmed);
    if !expanded.is_absolute() {
        // Relative entries silently depend on the process CWD — exactly how
        // an extension the user never picked gets loaded from a stray dir.
        check.errors.push(format!(
            "đường dẫn tương đối {trimmed:?}; cần đường dẫn tuyệt đối hoặc ~/…"
        ));
        return check;
    }
    if std::fs::symlink_metadata(&expanded)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        check
            .warnings
            .push("là symlink; đích thật được kiểm tra bên dưới".to_string());
    }
    let resolved = match std::fs::canonicalize(&expanded) {
        Ok(p) => p,
        Err(e) => {
            check
                .errors
                .push(format!("không tồn tại / không đọc được: {e}"));
            return check;
        }
    };
    if !resolved.is_dir() {
        check.errors.push("không phải thư mục".to_string());
        return check;
    }
    check.resolved = Some(resolved.clone());
    check_code_path_ownership(&resolved, "thư mục extension", &mut check);

    let manifest_path = resolved.join("manifest.json");
    let manifest_meta = match std::fs::metadata(&manifest_path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => {
            check
                .errors
                .push("manifest.json không phải file".to_string());
            return check;
        }
        Err(_) => {
            check
                .errors
                .push("thiếu manifest.json (không phải extension unpacked)".to_string());
            return check;
        }
    };
    if manifest_meta.len() > MAX_MANIFEST_BYTES {
        check.errors.push(format!(
            "manifest.json quá lớn ({} byte > {MAX_MANIFEST_BYTES})",
            manifest_meta.len()
        ));
        return check;
    }
    check_code_path_ownership(&manifest_path, "manifest.json", &mut check);
    let raw = match std::fs::read_to_string(&manifest_path) {
        Ok(r) => r,
        Err(e) => {
            check
                .errors
                .push(format!("không đọc được manifest.json: {e}"));
            return check;
        }
    };
    let manifest: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            check
                .errors
                .push(format!("manifest.json không phải JSON hợp lệ: {e}"));
            return check;
        }
    };
    let Some(obj) = manifest.as_object() else {
        check
            .errors
            .push("manifest.json không phải object JSON".to_string());
        return check;
    };
    match obj.get("manifest_version").and_then(|v| v.as_u64()) {
        Some(v @ (2 | 3)) => check.manifest_version = Some(v),
        Some(v) => check
            .errors
            .push(format!("manifest_version {v} không hỗ trợ (chỉ 2 hoặc 3)")),
        None => check
            .errors
            .push("manifest thiếu manifest_version".to_string()),
    }
    match obj.get("name").and_then(|v| v.as_str()).map(str::trim) {
        Some(name) if !name.is_empty() => check.name = Some(name.to_string()),
        _ => check.errors.push("manifest thiếu name".to_string()),
    }
    match obj.get("version").and_then(|v| v.as_str()).map(str::trim) {
        Some(version) if !version.is_empty() => {}
        _ => check.errors.push("manifest thiếu version".to_string()),
    }
    let mut broad: Vec<String> = Vec::new();
    for key in [
        "permissions",
        "host_permissions",
        "optional_host_permissions",
    ] {
        if let Some(items) = obj.get(key).and_then(|v| v.as_array()) {
            for item in items.iter().filter_map(|v| v.as_str()) {
                if BROAD_EXTENSION_PERMISSIONS.contains(&item) && !broad.iter().any(|b| b == item) {
                    broad.push(item.to_string());
                }
            }
        }
    }
    broad.sort();
    if !broad.is_empty() {
        check.warnings.push(format!(
            "xin quyền rộng: {} (extension chạy code với quyền này trong Chromium)",
            broad.join(", ")
        ));
    }
    check.broad_permissions = broad;
    check
}

/// Inspect every entry, preserving order. Duplicate detection is the
/// caller's job (it owns the consent/report policy).
pub fn check_extension_dirs<'a>(dirs: impl IntoIterator<Item = &'a str>) -> Vec<ExtensionDirCheck> {
    dirs.into_iter().map(check_extension_dir).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tilde_expands() {
        let expanded = expand_tilde("~/foo");
        assert!(expanded.ends_with("foo"));
        assert!(!expanded.to_string_lossy().starts_with('~'));
    }

    #[test]
    fn with_root_derives_paths() {
        let p = ShadowPaths::with_root("/tmp/sb-test");
        assert_eq!(p.db_path(), PathBuf::from("/tmp/sb-test/shadowbrowser.db"));
        assert_eq!(p.vault_key_path(), PathBuf::from("/tmp/sb-test/vault.key"));
        assert!(p.logs_dir().starts_with("/tmp/sb-test/cache"));
    }

    #[test]
    fn profile_layout_keeps_engine_data_out_of_cache() {
        let p = ShadowPaths {
            root: PathBuf::from("/home/u/.local/share/shadowbrowser"),
            cache_root: PathBuf::from("/home/u/.cache/shadowbrowser"),
        };
        // Durable site data (cookies/logins/localStorage) is profile
        // data, never cache: a cache cleaner must not log the user out.
        for dir in [
            p.webkit_data_dir(),
            p.webkit_cookie_file(),
            p.cef_profile_root(),
            p.servo_data_dir(),
            p.db_path(),
            p.vault_key_path(),
        ] {
            assert!(dir.starts_with(&p.root), "{dir:?} must be in the profile");
            assert!(!dir.starts_with(&p.cache_root), "{dir:?} must not be cache");
        }
        assert!(p.webkit_cache_dir().starts_with(&p.cache_root));
        assert!(p.logs_dir().starts_with(&p.cache_root));
        assert_eq!(
            p.cef_profile_root(),
            PathBuf::from("/home/u/.local/share/shadowbrowser/engines/cef")
        );
        assert_eq!(
            p.webkit_cookie_file(),
            PathBuf::from("/home/u/.local/share/shadowbrowser/engines/webkit/cookies.sqlite")
        );
    }

    #[test]
    fn ensure_creates_profile_and_migrates_legacy_engine_data_by_copy() {
        let base = std::env::temp_dir().join(format!("shadow-profile-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let paths = ShadowPaths::with_root(base.join("profile"));
        // Legacy layout: CEF profile under cache, WebKit storage in root.
        let legacy_cef = paths.cef_cache_dir().join("profile");
        std::fs::create_dir_all(legacy_cef.join("Local Storage")).unwrap();
        std::fs::write(legacy_cef.join("Cookies"), b"cef-cookie-jar").unwrap();
        std::fs::write(legacy_cef.join("Local Storage/leveldb.log"), b"ls").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/nonexistent-target", legacy_cef.join("SingletonLock"))
            .unwrap();
        std::fs::create_dir_all(paths.root.join("storage/origin1")).unwrap();
        std::fs::write(paths.root.join("storage/salt"), b"salt").unwrap();
        std::fs::write(paths.root.join("storage/origin1/data"), b"wk-ls").unwrap();
        std::fs::write(paths.root.join("hsts-storage.sqlite"), b"hsts").unwrap();

        paths.ensure().unwrap();

        // New locations hold copies; sources are untouched.
        let cef_profile = paths.cef_profile_root().join("profile");
        assert_eq!(
            std::fs::read(cef_profile.join("Cookies")).unwrap(),
            b"cef-cookie-jar"
        );
        assert_eq!(
            std::fs::read(cef_profile.join("Local Storage/leveldb.log")).unwrap(),
            b"ls"
        );
        assert!(
            !cef_profile.join("SingletonLock").exists(),
            "symlinks are not copied"
        );
        assert_eq!(
            std::fs::read(legacy_cef.join("Cookies")).unwrap(),
            b"cef-cookie-jar",
            "legacy source must stay intact"
        );
        assert_eq!(
            std::fs::read(paths.webkit_data_dir().join("storage/origin1/data")).unwrap(),
            b"wk-ls"
        );
        assert_eq!(
            std::fs::read(paths.webkit_data_dir().join("hsts-storage.sqlite")).unwrap(),
            b"hsts"
        );
        assert!(paths.root.join("storage/salt").exists());
        for dir in [
            paths.webkit_data_dir(),
            paths.webkit_cache_dir(),
            paths.cef_profile_root(),
            paths.servo_data_dir(),
            paths.logs_dir(),
        ] {
            assert!(dir.is_dir(), "{dir:?} created by ensure");
        }

        // Second ensure never overwrites migrated (now live) data.
        std::fs::write(cef_profile.join("Cookies"), b"newer").unwrap();
        paths.ensure().unwrap();
        assert_eq!(
            std::fs::read(cef_profile.join("Cookies")).unwrap(),
            b"newer"
        );

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn discovers_bundled_engines_from_repo() {
        let paths = EnginePaths::discover();
        assert!(
            paths.root.join("engines").is_dir(),
            "root was {:?}",
            paths.root
        );
        assert!(paths.servo_bin.ends_with("servoshell"));
        // This checkout ships CEF in the flat dist/cef layout; when a CEF
        // root is discovered its release dir must contain libcef.so.
        if let Some(release) = paths.cef_release_dir() {
            assert!(
                release.join("libcef.so").exists(),
                "release was {release:?}"
            );
        }
    }

    #[test]
    fn flat_and_nested_cef_layouts_both_resolve() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("shadow-paths-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // Flat: <root>/{libcef.so,icudtl.dat,resources.pak,locales/}
        let flat = base.join("flat");
        std::fs::create_dir_all(flat.join("locales")).unwrap();
        for f in ["libcef.so", "icudtl.dat", "resources.pak"] {
            std::fs::write(flat.join(f), b"x").unwrap();
        }
        let helper = base.join("shadow-cef");
        std::fs::write(&helper, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let paths = EnginePaths {
            root: base.clone(),
            servo_bin: base.join("servoshell"),
            cef_helper: helper.clone(),
            cef_root: Some(flat.clone()),
        };
        assert_eq!(paths.cef_release_dir(), Some(flat.clone()));
        assert_eq!(paths.cef_locales_dir(), Some(flat.join("locales")));
        assert!(paths.cef_available());

        // Nested upstream layout: <root>/Release + <root>/Resources.
        let nested = base.join("nested");
        std::fs::create_dir_all(nested.join("Release")).unwrap();
        std::fs::create_dir_all(nested.join("Resources/locales")).unwrap();
        std::fs::write(nested.join("Release/libcef.so"), b"x").unwrap();
        std::fs::write(nested.join("Resources/icudtl.dat"), b"x").unwrap();
        std::fs::write(nested.join("Resources/resources.pak"), b"x").unwrap();
        let paths = EnginePaths {
            cef_root: Some(nested.clone()),
            ..paths
        };
        assert_eq!(paths.cef_release_dir(), Some(nested.join("Release")));
        assert_eq!(paths.cef_resources_dir(), Some(nested.join("Resources")));
        assert_eq!(
            paths.cef_locales_dir(),
            Some(nested.join("Resources/locales"))
        );
        assert!(paths.cef_available());

        std::fs::remove_dir_all(&base).unwrap();
    }

    fn ext_fixture(tag: &str, manifest: Option<&str>) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("shadow-ext-check-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        if let Some(m) = manifest {
            std::fs::write(dir.join("manifest.json"), m).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(
                    dir.join("manifest.json"),
                    std::fs::Permissions::from_mode(0o644),
                )
                .unwrap();
            }
        }
        dir
    }

    #[test]
    fn valid_extension_passes_and_reports_broad_permissions() {
        let dir = ext_fixture(
            "valid",
            Some(
                r#"{"manifest_version":3,"name":"Blocker","version":"1.0",
                    "permissions":["storage","cookies"],
                    "host_permissions":["<all_urls>"]}"#,
            ),
        );
        let check = check_extension_dir(dir.to_str().unwrap());
        assert!(check.is_valid(), "errors: {:?}", check.errors);
        assert_eq!(check.name.as_deref(), Some("Blocker"));
        assert_eq!(check.manifest_version, Some(3));
        assert_eq!(check.broad_permissions, vec!["<all_urls>", "cookies"]);
        assert!(check.warnings.iter().any(|w| w.contains("quyền rộng")));
        assert!(check.summary_line().contains("Blocker"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invalid_extension_dirs_are_rejected_with_reasons() {
        // Relative: CWD-dependent, never trusted.
        let check = check_extension_dir("relative/ext");
        assert!(!check.is_valid() && check.errors[0].contains("tương đối"));
        // Missing directory.
        let check = check_extension_dir("/nonexistent/shadow-ext-xyz");
        assert!(!check.is_valid() && check.errors[0].contains("không tồn tại"));
        // Directory without a manifest.
        let dir = ext_fixture("nomanifest", None);
        let check = check_extension_dir(dir.to_str().unwrap());
        assert!(!check.is_valid() && check.errors.iter().any(|e| e.contains("manifest.json")));
        std::fs::remove_dir_all(&dir).unwrap();
        // Broken JSON, unsupported version, missing name/version.
        for (tag, manifest) in [
            ("badjson", "{not json"),
            ("v1", r#"{"manifest_version":1,"name":"X","version":"1"}"#),
            ("noname", r#"{"manifest_version":3,"version":"1"}"#),
            ("noversion", r#"{"manifest_version":2,"name":"X"}"#),
        ] {
            let dir = ext_fixture(tag, Some(manifest));
            let check = check_extension_dir(dir.to_str().unwrap());
            assert!(!check.is_valid(), "{tag} must be rejected: {check:?}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
        // A regular file is not an extension directory.
        let dir = ext_fixture("afile", Some("{}"));
        let check = check_extension_dir(dir.join("manifest.json").to_str().unwrap());
        assert!(!check.is_valid());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn world_writable_extension_dir_is_rejected() {
        use std::os::unix::fs::PermissionsExt;
        let dir = ext_fixture(
            "worldwritable",
            Some(r#"{"manifest_version":3,"name":"X","version":"1"}"#),
        );
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let check = check_extension_dir(dir.to_str().unwrap());
        assert!(!check.is_valid(), "{check:?}");
        assert!(check.errors.iter().any(|e| e.contains("ai cũng ghi được")));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
