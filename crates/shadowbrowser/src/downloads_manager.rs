//! Download manager glue: queue + per-host limits + storage rows around
//! `shadow_core::download` (multi-connection, checksum-verified).
//!
//! Concurrency model ("song song trong song song", bounded):
//! - up to [`MAX_CONCURRENT_DOWNLOADS`] files at once, FIFO queue;
//! - up to [`MAX_PER_HOST`] files per host so one CDN is not hammered;
//! - inside each file, adaptive segment connections (default 4, grows
//!   to the configured max, shrinks on errors/429 — see core).
//!
//! Each transfer runs on its own thread with its own SQLite connection
//! (WAL + busy_timeout in storage), so progress/completion land in the
//! same `downloads` table the panel polls — no GTK access from threads.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use shadow_core::download::{
    download_file, DownloadControl, DownloadFailure, DownloadOptions, DownloadRequest,
};
use shadow_core::library::{DownloadItem, DownloadState};
use shadow_core::settings::Settings;
use shadow_core::storage::{unix_now, Storage};
use shadow_core::url::host_of;

pub const MAX_CONCURRENT_DOWNLOADS: usize = 3;
pub const MAX_PER_HOST: usize = 2;

struct QueueState {
    running_total: usize,
    running_by_host: HashMap<String, usize>,
    controls: HashMap<u64, DownloadControl>,
}

struct Manager {
    state: Mutex<QueueState>,
    slot_free: Condvar,
}

fn manager() -> &'static Manager {
    static MANAGER: OnceLock<Manager> = OnceLock::new();
    MANAGER.get_or_init(|| Manager {
        state: Mutex::new(QueueState {
            running_total: 0,
            running_by_host: HashMap::new(),
            controls: HashMap::new(),
        }),
        slot_free: Condvar::new(),
    })
}

/// Where downloads land: `SHADOW_DOWNLOAD_DIR` override, else XDG
/// Downloads, else `~/Downloads`. (Mirrors the WebKit path helper.)
pub fn download_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("SHADOW_DOWNLOAD_DIR") {
        if !custom.trim().is_empty() {
            return shadow_core::paths::expand_tilde(custom.trim());
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DOWNLOAD_DIR") {
        if !xdg.trim().is_empty() {
            return shadow_core::paths::expand_tilde(xdg.trim());
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join("Downloads")
}

pub struct StartDownload {
    pub url: String,
    pub filename: Option<String>,
    /// Extra headers from the engine (Cookie/Referer). Host-scoped in core.
    pub headers: Vec<(String, String)>,
    /// Existing row to resume/retry; `None` creates a new row.
    pub existing_id: Option<u64>,
}

/// Queue a download. Creates/updates the storage row immediately (so the
/// panel shows it as queued), then transfers on a worker thread.
/// Returns the download id.
pub fn start_download(
    db_path: PathBuf,
    settings: &Settings,
    start: StartDownload,
) -> Result<u64, String> {
    let storage = Storage::open(&db_path).map_err(|e| e.to_string())?;
    let now = unix_now();
    let id = match start.existing_id {
        Some(id) => {
            let mut item = storage
                .get_download(id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "bản ghi tải xuống không còn tồn tại".to_string())?;
            // Retry/resume from any non-active state.
            item.state = DownloadState::Queued;
            item.error = None;
            item.updated_at = now;
            storage.update_download(&item).map_err(|e| e.to_string())?;
            id
        }
        None => {
            let mut item = DownloadItem::from_url(0, &start.url, None, now);
            if let Some(name) = &start.filename {
                item.filename = shadow_core::library::sanitize_filename(name);
            }
            storage.create_download(&item).map_err(|e| e.to_string())?
        }
    };
    drop(storage);

    let control = DownloadControl::new();
    {
        let mut state = manager().state.lock().unwrap();
        state.controls.insert(id, control.clone());
    }

    let options = DownloadOptions {
        connections: settings.download_connections.clamp(1, 16),
        max_connections: settings.download_max_connections.clamp(1, 16),
        doh_cloudflare: settings.doh_cloudflare,
        headers: start.headers,
        ..Default::default()
    };
    let host = host_of(&start.url).unwrap_or_default();
    std::thread::spawn(move || {
        run_queued(db_path, id, start.url, start.filename, host, options, control);
    });
    Ok(id)
}

fn acquire_slot(host: &str, control: &DownloadControl) -> bool {
    let manager = manager();
    let mut state = manager.state.lock().unwrap();
    loop {
        if control.state() == shadow_core::download::ControlState::Cancelled {
            return false;
        }
        let host_running = state.running_by_host.get(host).copied().unwrap_or(0);
        if state.running_total < MAX_CONCURRENT_DOWNLOADS && host_running < MAX_PER_HOST {
            state.running_total += 1;
            *state.running_by_host.entry(host.to_string()).or_insert(0) += 1;
            return true;
        }
        let (guard, _) = manager
            .slot_free
            .wait_timeout(state, Duration::from_millis(250))
            .unwrap();
        state = guard;
    }
}

fn release_slot(host: &str) {
    let manager = manager();
    let mut state = manager.state.lock().unwrap();
    state.running_total = state.running_total.saturating_sub(1);
    if let Some(count) = state.running_by_host.get_mut(host) {
        *count = count.saturating_sub(1);
    }
    manager.slot_free.notify_all();
}

fn run_queued(
    db_path: PathBuf,
    id: u64,
    url: String,
    filename: Option<String>,
    host: String,
    options: DownloadOptions,
    control: DownloadControl,
) {
    if !acquire_slot(&host, &control) {
        update_row(&db_path, id, |item| {
            item.state = DownloadState::Cancelled;
            item.updated_at = unix_now();
        });
        manager().state.lock().unwrap().controls.remove(&id);
        return;
    }
    // Filename for resume: the stored row knows the real name even when
    // the caller only had a URL.
    let filename = filename.or_else(|| {
        Storage::open(&db_path)
            .ok()
            .and_then(|s| s.get_download(id).ok().flatten())
            .map(|item| item.filename)
    });
    update_row(&db_path, id, |item| {
        item.state = DownloadState::Active;
        item.error = None;
        item.updated_at = unix_now();
    });

    let request = DownloadRequest {
        url,
        dest_dir: download_dir(),
        filename,
        options,
    };
    let progress_db = db_path.clone();
    let last_write = Mutex::new(Instant::now() - Duration::from_secs(1));
    let result = download_file(&request, &control, &|progress| {
        let mut last = last_write.lock().unwrap();
        if last.elapsed() < Duration::from_millis(500) {
            return;
        }
        *last = Instant::now();
        drop(last);
        update_row(&progress_db, id, |item| {
            item.received_bytes = progress.received_bytes;
            if progress.total_bytes.is_some() {
                item.total_bytes = progress.total_bytes;
            }
            item.state = DownloadState::Active;
            item.updated_at = unix_now();
        });
    });

    match result {
        Ok(outcome) => {
            let warning = outcome.warnings.join(" ");
            update_row(&db_path, id, |item| {
                item.state = DownloadState::Completed;
                item.filename = outcome.filename.clone();
                item.received_bytes = outcome.bytes;
                item.total_bytes = Some(outcome.bytes);
                item.save_path = Some(outcome.path.to_string_lossy().into_owned());
                item.sha256 = Some(outcome.sha256.clone());
                item.verify_status = Some(outcome.verify.as_str().to_string());
                item.verify_source = match &outcome.verify {
                    shadow_core::download::VerifyStatus::SourceVerified { source, .. } => {
                        Some(source.clone())
                    }
                    shadow_core::download::VerifyStatus::LocalOnly { .. } => None,
                };
                item.completed_at = Some(unix_now());
                item.error = if warning.is_empty() {
                    None
                } else {
                    Some(warning.clone())
                };
                item.updated_at = unix_now();
            });
        }
        Err(DownloadFailure::Paused { received_bytes, total_bytes, .. }) => {
            update_row(&db_path, id, |item| {
                item.state = DownloadState::Paused;
                item.received_bytes = received_bytes;
                if total_bytes.is_some() {
                    item.total_bytes = total_bytes;
                }
                item.updated_at = unix_now();
            });
        }
        Err(DownloadFailure::Cancelled { received_bytes, total_bytes, .. }) => {
            update_row(&db_path, id, |item| {
                item.state = DownloadState::Cancelled;
                item.received_bytes = received_bytes;
                if total_bytes.is_some() {
                    item.total_bytes = total_bytes;
                }
                item.updated_at = unix_now();
            });
        }
        Err(DownloadFailure::Error(msg)) => {
            update_row(&db_path, id, |item| {
                item.state = DownloadState::Failed;
                item.error = Some(msg.clone());
                item.updated_at = unix_now();
            });
        }
    }
    release_slot(&host);
    manager().state.lock().unwrap().controls.remove(&id);
}

fn update_row(db_path: &PathBuf, id: u64, edit: impl FnOnce(&mut DownloadItem)) {
    if let Ok(storage) = Storage::open(db_path) {
        if let Ok(Some(mut item)) = storage.get_download(id) {
            edit(&mut item);
            let _ = storage.update_download(&item);
        }
    }
}

/// Pause a running download (partial kept, resumable).
pub fn pause_download(id: u64) -> bool {
    match manager().state.lock().unwrap().controls.get(&id) {
        Some(control) => {
            control.pause();
            true
        }
        None => false,
    }
}

/// Cancel a running/queued download (partial kept for retry).
pub fn cancel_download(id: u64) -> bool {
    match manager().state.lock().unwrap().controls.get(&id) {
        Some(control) => {
            control.cancel();
            true
        }
        None => false,
    }
}

pub fn is_managed(id: u64) -> bool {
    manager().state.lock().unwrap().controls.contains_key(&id)
}

/// Shared handle type re-export for callers that keep their own registry.
pub type SharedControl = Arc<DownloadControl>;
