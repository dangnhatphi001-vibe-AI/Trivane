//! Multi-connection download manager with end-to-end integrity checks.
//!
//! Design rules (PhiShadow, 23/12/2026 — "lỗi 1 bit mà nạp ISO hay kernel
//! thì chết"):
//!
//! - Bytes only ever land in `<name>.part`; the real filename appears via
//!   an atomic rename **after** verification. A file that failed
//!   verification is never presented as complete.
//! - When the server honours `Range` (proven with a real 1-byte probe,
//!   never trusted from `Accept-Ranges` alone) the file is split into
//!   chunks fetched by parallel workers. Otherwise it falls back to a
//!   single stream. Either way the transfer is chunked internally.
//! - Every completed chunk's SHA-256 is recorded in a `<name>.part.json`
//!   sidecar. Resume (pause, crash, app restart) re-hashes finished
//!   chunks from disk before trusting them; a chunk that changed on disk
//!   is re-downloaded, only that chunk. A half-written chunk is never
//!   trusted — it is fetched again whole.
//! - Official checksums next to the file (`<file>.sha512`, `<file>.sha256`,
//!   `SHA512SUMS`, `SHA256SUMS`, …) are discovered automatically and the
//!   finished file must match them. On mismatch a repair pass re-fetches
//!   chunks and replaces the ones whose bytes differ; if it still does
//!   not match, the download fails and **no rename happens**.
//! - Without a source checksum the local SHA-256 is still computed and
//!   reported as "CHỈ TÍNH LOCAL" so the user can compare by hand.
//!   Sensitive files (ISO/kernel/firmware/…) without source verification
//!   carry a red warning: do not flash/boot them.
//! - `ETag`/`Last-Modified`/`Content-Length` are pinned in the sidecar
//!   and re-checked on resume (plus `If-Range` per chunk): if the source
//!   file changed, the partial is discarded and the download restarts
//!   instead of splicing two different files together.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};

use crate::library::{filename_from_content_disposition, filename_from_url, sanitize_filename};
use crate::url::host_of;

/// Default parallel connections for a ranged download.
pub const DEFAULT_CONNECTIONS: usize = 4;
/// Hard ceiling on connections, whatever the caller asks for.
pub const MAX_CONNECTIONS: usize = 16;
/// Files smaller than this are fetched single-stream even when the
/// server supports ranges — parallelism buys nothing and costs requests.
pub const MIN_RANGED_BYTES: u64 = 2 * 1024 * 1024;
const MIN_CHUNK_BYTES: u64 = 512 * 1024;
const MAX_CHUNK_BYTES: u64 = 4 * 1024 * 1024;
const READ_BUF_BYTES: usize = 256 * 1024;
const CHUNK_MAX_ATTEMPTS: u32 = 5;
const CHECKSUM_FILE_MAX_BYTES: u64 = 2 * 1024 * 1024;
const USER_AGENT: &str = concat!("Trivane/", env!("CARGO_PKG_VERSION"));

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct DownloadOptions {
    /// Starting parallel connections (clamped to `1..=MAX_CONNECTIONS`).
    /// Default 4 ("tứ luồng"); the engine adapts between 1 and
    /// `max_connections` based on measured throughput, errors and 429s.
    pub connections: usize,
    /// Ceiling the adaptive controller may grow to.
    pub max_connections: usize,
    /// Resolve hostnames via Cloudflare DNS-over-HTTPS (1.1.1.1)
    /// instead of the system resolver. Off by default; enabling it
    /// changes which DNS provider sees download hostnames.
    pub doh_cloudflare: bool,
    /// Force a chunk size (tests / tuning). `None` = adaptive.
    pub chunk_size: Option<u64>,
    /// User-supplied expected hashes; override discovery for that algo.
    pub expected_sha256: Option<String>,
    pub expected_sha512: Option<String>,
    /// Look for `.sha256`/`.sha512`/`SHA256SUMS` next to the file.
    pub discover_checksums: bool,
    /// Extra request headers (e.g. `Cookie`, `Referer` from the engine).
    /// Only sent while the host matches the original URL's host, so a
    /// redirect to a CDN never leaks session cookies.
    pub headers: Vec<(String, String)>,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            connections: DEFAULT_CONNECTIONS,
            max_connections: 8,
            doh_cloudflare: false,
            chunk_size: None,
            expected_sha256: None,
            expected_sha512: None,
            discover_checksums: true,
            headers: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DownloadRequest {
    pub url: String,
    pub dest_dir: PathBuf,
    /// Known filename (panel retry / engine suggestion). `None` derives
    /// it from `Content-Disposition` or the URL after probing.
    pub filename: Option<String>,
    pub options: DownloadOptions,
}

/// Cooperative pause/cancel handle shared with the UI.
#[derive(Clone, Debug, Default)]
pub struct DownloadControl {
    state: Arc<AtomicU8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlState {
    Running,
    Paused,
    Cancelled,
}

impl DownloadControl {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn pause(&self) {
        self.state.store(1, Ordering::SeqCst);
    }
    pub fn resume(&self) {
        self.state.store(0, Ordering::SeqCst);
    }
    pub fn cancel(&self) {
        self.state.store(2, Ordering::SeqCst);
    }
    pub fn state(&self) -> ControlState {
        match self.state.load(Ordering::SeqCst) {
            1 => ControlState::Paused,
            2 => ControlState::Cancelled,
            _ => ControlState::Running,
        }
    }
    fn stopped(&self) -> bool {
        self.state() != ControlState::Running
    }
}

#[derive(Clone, Debug)]
pub struct DownloadProgress {
    pub received_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: Option<f64>,
    pub eta_secs: Option<u64>,
    pub segments_done: usize,
    pub segments_total: usize,
    /// "probing" | "downloading" | "verifying" | "repairing"
    pub phase: String,
}

impl DownloadProgress {
    pub fn percent(&self) -> Option<u8> {
        match self.total_bytes {
            Some(total) if total > 0 => {
                Some(((self.received_bytes as f64 / total as f64) * 100.0).floor() as u8)
            }
            _ => None,
        }
    }
}

/// How the finished file was verified. The distinction is user-facing:
/// a local hash only proves what landed on disk, a source checksum
/// proves it equals what the publisher shipped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VerifyStatus {
    SourceVerified {
        /// "sha256" | "sha512"
        algorithm: String,
        expected: String,
        actual: String,
        /// Where the expected hash came from (checksum file URL or
        /// "người dùng cung cấp").
        source: String,
    },
    LocalOnly {
        sha256: String,
    },
}

impl VerifyStatus {
    pub fn is_source_verified(&self) -> bool {
        matches!(self, Self::SourceVerified { .. })
    }
    /// Short badge text for the downloads panel.
    pub fn label_vi(&self) -> String {
        match self {
            Self::SourceVerified { algorithm, .. } => {
                format!("ĐÃ VERIFY NGUỒN ({})", algorithm.to_uppercase())
            }
            Self::LocalOnly { .. } => "CHỈ TÍNH LOCAL (chưa đối chiếu nguồn)".to_string(),
        }
    }
    /// Stable string persisted in storage.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SourceVerified { .. } => "source_verified",
            Self::LocalOnly { .. } => "local_only",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DownloadOutcome {
    pub path: PathBuf,
    pub filename: String,
    pub bytes: u64,
    pub sha256: String,
    pub sha512: String,
    pub verify: VerifyStatus,
    /// Chunks the file was split into.
    pub segments: usize,
    /// Workers actually used (1 = single-stream fallback).
    pub connections_used: usize,
    pub ranged: bool,
    /// Bytes already on disk and trusted after re-hashing (resume).
    pub resumed_bytes: u64,
    /// Chunks re-downloaded because their bytes were wrong.
    pub repaired_chunks: usize,
    pub etag: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum DownloadFailure {
    Paused {
        received_bytes: u64,
        total_bytes: Option<u64>,
        part_path: PathBuf,
    },
    Cancelled {
        received_bytes: u64,
        total_bytes: Option<u64>,
        part_path: PathBuf,
    },
    Error(String),
}

impl std::fmt::Display for DownloadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Paused { .. } => write!(f, "đã tạm dừng (giữ phần đã tải để tiếp tục)"),
            Self::Cancelled { .. } => write!(f, "đã hủy (giữ phần đã tải để thử lại)"),
            Self::Error(msg) => write!(f, "{msg}"),
        }
    }
}
impl std::error::Error for DownloadFailure {}

fn err<T>(msg: impl Into<String>) -> Result<T, DownloadFailure> {
    Err(DownloadFailure::Error(msg.into()))
}

/// Files where one flipped bit can brick a boot/flash. Matched on the
/// filename, case-insensitive.
pub fn is_sensitive_filename(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    let stem = lower.rsplit('/').next().unwrap_or(&lower);
    const EXTS: &[&str] = &[
        ".iso", ".img", ".bin", ".fw", ".rom", ".efi", ".img.xz", ".iso.xz", ".img.gz",
        ".iso.gz", ".vhd", ".vhdx", ".vmdk", ".qcow2", ".dmg",
    ];
    if EXTS.iter().any(|ext| stem.ends_with(ext)) {
        return true;
    }
    const NAMES: &[&str] = &[
        "vmlinuz", "bzimage", "zimage", "kernel", "initrd", "initramfs", "u-boot", "uboot",
        "firmware", "boot.img", "recovery.img", "system.img", "vendor.img",
    ];
    NAMES.iter().any(|name| stem.contains(name))
}

/// Red warning for a sensitive file that only has a local hash.
pub fn sensitive_warning(filename: &str, verify: &VerifyStatus) -> Option<String> {
    if is_sensitive_filename(filename) && !verify.is_source_verified() {
        Some(format!(
            "⚠ CẢNH BÁO: “{filename}” là file ISO/kernel/firmware nhưng CHƯA verify checksum \
             nguồn — chỉ có SHA-256 tính local. Đừng nạp/flash/boot cho tới khi đối chiếu \
             checksum chính thức của nhà phát hành."
        ))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Sidecar metadata (resume state)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ChunkMeta {
    start: u64,
    /// Exclusive end.
    end: u64,
    done: bool,
    /// SHA-256 of the chunk bytes, recorded when the chunk completed.
    sha256: Option<String>,
}

impl ChunkMeta {
    fn len(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PartMeta {
    version: u32,
    url: String,
    final_url: String,
    filename: String,
    total_bytes: Option<u64>,
    etag: Option<String>,
    last_modified: Option<String>,
    chunk_size: u64,
    ranged: bool,
    chunks: Vec<ChunkMeta>,
}

impl PartMeta {
    fn done_bytes(&self) -> u64 {
        self.chunks.iter().filter(|c| c.done).map(|c| c.len()).sum()
    }
    fn done_chunks(&self) -> usize {
        self.chunks.iter().filter(|c| c.done).count()
    }
    fn all_done(&self) -> bool {
        !self.chunks.is_empty() && self.chunks.iter().all(|c| c.done)
    }
}

/// Positional write that works on Linux and Windows (the download
/// engine is portable; only the GTK shell is Linux-only today).
fn write_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.write_all_at(buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut written = 0usize;
        while written < buf.len() {
            let n = file.seek_write(&buf[written..], offset + written as u64)?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "seek_write returned 0",
                ));
            }
            written += n;
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (file, buf, offset);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "positional IO unsupported on this platform",
        ))
    }
}

fn read_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_at(buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        file.seek_read(buf, offset)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (file, buf, offset);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "positional IO unsupported on this platform",
        ))
    }
}

fn part_path(dest_dir: &Path, filename: &str) -> PathBuf {
    dest_dir.join(format!("{filename}.part"))
}
fn meta_path(dest_dir: &Path, filename: &str) -> PathBuf {
    dest_dir.join(format!("{filename}.part.json"))
}

fn save_meta(dest_dir: &Path, meta: &PartMeta) -> std::io::Result<()> {
    let path = meta_path(dest_dir, &meta.filename);
    let tmp = dest_dir.join(format!("{}.part.json.tmp", meta.filename));
    let json = serde_json::to_string(meta).unwrap_or_default();
    {
        let mut file = File::create(&tmp)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn load_meta(dest_dir: &Path, filename: &str) -> Option<PartMeta> {
    let raw = std::fs::read_to_string(meta_path(dest_dir, filename)).ok()?;
    let meta: PartMeta = serde_json::from_str(&raw).ok()?;
    (meta.version == 1).then_some(meta)
}

/// Find a sidecar for this URL under any filename (the name may only
/// become known after the first probe, and the panel may retry with a
/// deduped name).
fn find_meta_for_url(dest_dir: &Path, url: &str) -> Option<PartMeta> {
    let entries = std::fs::read_dir(dest_dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(filename) = name.strip_suffix(".part.json") {
            if let Some(meta) = load_meta(dest_dir, filename) {
                if meta.url == url {
                    return Some(meta);
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// HTTP plumbing (ureq + rustls)
// ---------------------------------------------------------------------------

/// Cloudflare DNS-over-HTTPS resolver (1.1.1.1, JSON API). Opt-in only:
/// enabling it changes the DNS provider for download hostnames. Strict
/// on failure — silently falling back to system DNS would defeat the
/// point of opting in; the error tells the user to turn it off.
struct DohResolver {
    cache: Mutex<std::collections::HashMap<String, (Instant, Vec<std::net::SocketAddr>)>>,
}

impl DohResolver {
    fn query(&self, host: &str, record_type: &str, port: u16) -> Vec<std::net::SocketAddr> {
        let url = format!("https://1.1.1.1/dns-query?name={host}&type={record_type}");
        let bootstrap = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout_read(Duration::from_secs(5))
            .build();
        let Ok(resp) = bootstrap
            .get(&url)
            .set("accept", "application/dns-json")
            .call()
        else {
            return Vec::new();
        };
        let Ok(body) = resp.into_string() else {
            return Vec::new();
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&body) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Some(answers) = json.get("Answer").and_then(|a| a.as_array()) {
            for answer in answers {
                if let Some(data) = answer.get("data").and_then(|d| d.as_str()) {
                    if let Ok(ip) = data.trim().parse::<std::net::IpAddr>() {
                        out.push(std::net::SocketAddr::new(ip, port));
                    }
                }
            }
        }
        out
    }
}

impl ureq::Resolver for DohResolver {
    fn resolve(&self, netloc: &str) -> std::io::Result<Vec<std::net::SocketAddr>> {
        let (host, port) = match netloc.rsplit_once(':') {
            Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => {
                (host.trim_matches(['[', ']']).to_string(), port.parse().unwrap_or(443))
            }
            _ => (netloc.to_string(), 443),
        };
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            return Ok(vec![std::net::SocketAddr::new(ip, port)]);
        }
        if let Some((at, addrs)) = self.cache.lock().unwrap().get(&host) {
            if at.elapsed() < Duration::from_secs(60) {
                return Ok(addrs
                    .iter()
                    .map(|a| std::net::SocketAddr::new(a.ip(), port))
                    .collect());
            }
        }
        let mut addrs = self.query(&host, "A", port);
        addrs.extend(self.query(&host, "AAAA", port));
        if addrs.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "DNS-over-HTTPS Cloudflare (1.1.1.1) không phân giải được {host} —                      mạng có thể chặn 1.1.1.1; tắt tùy chọn DoH trong cài đặt để dùng DNS hệ thống"
                ),
            ));
        }
        self.cache
            .lock()
            .unwrap()
            .insert(host, (Instant::now(), addrs.clone()));
        Ok(addrs)
    }
}

/// ureq's proxy-from-env ignores NO_PROXY; bypass the proxy ourselves
/// for localhost / NO_PROXY hosts so local downloads stay local.
fn proxy_bypassed(url: &str) -> bool {
    let Some(host) = host_of(url) else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    if matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") {
        return true;
    }
    for var in ["NO_PROXY", "no_proxy"] {
        if let Ok(list) = std::env::var(var) {
            for entry in list.split(',') {
                let entry = entry.trim().trim_start_matches('.').to_ascii_lowercase();
                if !entry.is_empty() && (host == entry || host.ends_with(&format!(".{entry}"))) {
                    return true;
                }
            }
        }
    }
    false
}

fn agent(options: &DownloadOptions, url: &str) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .timeout_write(Duration::from_secs(30))
        .redirects(10)
        .user_agent(USER_AGENT);
    if proxy_bypassed(url) {
        builder = builder.try_proxy_from_env(false);
    }
    if options.doh_cloudflare {
        builder = builder.resolver(DohResolver {
            cache: Mutex::new(std::collections::HashMap::new()),
        });
    }
    builder.build()
}

struct Probe {
    final_url: String,
    total_bytes: Option<u64>,
    etag: Option<String>,
    last_modified: Option<String>,
    ranged: bool,
    suggested_filename: Option<String>,
    mime_type: Option<String>,
}

fn header(resp: &ureq::Response, name: &str) -> Option<String> {
    resp.header(name)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    // "bytes 0-0/12345" or "bytes 0-0/*"
    let rest = value.trim().strip_prefix("bytes ")?.trim();
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start: u64 = start.trim().parse().ok()?;
    let end: u64 = end.trim().parse().ok()?;
    let total = if total.trim() == "*" {
        None
    } else {
        Some(total.trim().parse().ok()?)
    };
    Some((start, end, total))
}

fn apply_headers(
    mut req: ureq::Request,
    url: &str,
    original_url: &str,
    headers: &[(String, String)],
) -> ureq::Request {
    // Session headers (cookies) only travel to the host they came from.
    if host_of(url) == host_of(original_url) && host_of(url).is_some() {
        for (name, value) in headers {
            req = req.set(name, value);
        }
    }
    req
}

/// Probe with a real 1-byte range request. A server that answers 206
/// with a sane `Content-Range` supports ranges; 200 means single-stream.
fn probe(agent: &ureq::Agent, req: &DownloadRequest) -> Result<Probe, DownloadFailure> {
    let request = apply_headers(
        agent.get(&req.url).set("Range", "bytes=0-0"),
        &req.url,
        &req.url,
        &req.options.headers,
    );
    let resp = match request.call() {
        Ok(resp) => resp,
        Err(ureq::Error::Status(code, resp)) => {
            // 416 with "bytes */total" still proves range support and
            // gives the total (empty-file edge); anything else is fatal.
            if code == 416 {
                if let Some(cr) = header(&resp, "content-range") {
                    if let Some(total) = cr
                        .trim()
                        .strip_prefix("bytes */")
                        .and_then(|t| t.trim().parse::<u64>().ok())
                    {
                        return Ok(Probe {
                            final_url: resp.get_url().to_string(),
                            total_bytes: Some(total),
                            etag: header(&resp, "etag"),
                            last_modified: header(&resp, "last-modified"),
                            ranged: true,
                            suggested_filename: header(&resp, "content-disposition")
                                .and_then(|cd| filename_from_content_disposition(&cd)),
                            mime_type: header(&resp, "content-type"),
                        });
                    }
                }
            }
            return err(format!(
                "máy chủ trả HTTP {code} khi thăm dò file ({}). \
                 Link có thể đã hết hạn hoặc cần đăng nhập.",
                req.url
            ));
        }
        Err(e) => return err(format!("không kết nối được tới máy chủ: {e}")),
    };
    let status = resp.status();
    let final_url = resp.get_url().to_string();
    let etag = header(&resp, "etag");
    let last_modified = header(&resp, "last-modified");
    let suggested_filename = header(&resp, "content-disposition")
        .and_then(|cd| filename_from_content_disposition(&cd));
    let mime_type = header(&resp, "content-type");
    if status == 206 {
        let total = header(&resp, "content-range")
            .and_then(|cr| parse_content_range(&cr))
            .and_then(|(_, _, total)| total);
        Ok(Probe {
            final_url,
            total_bytes: total,
            etag,
            last_modified,
            ranged: total.is_some(),
            suggested_filename,
            mime_type,
        })
    } else if status == 200 {
        let total = header(&resp, "content-length").and_then(|v| v.parse::<u64>().ok());
        Ok(Probe {
            final_url,
            total_bytes: total,
            etag,
            last_modified,
            ranged: false,
            suggested_filename,
            mime_type,
        })
    } else {
        err(format!("máy chủ trả HTTP {status} khi thăm dò file"))
    }
}

// ---------------------------------------------------------------------------
// Checksum discovery + parsing
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct SourceChecksum {
    algorithm: &'static str, // "sha256" | "sha512"
    hash: String,
    source: String,
}

fn is_hex_hash(s: &str, len: usize) -> bool {
    s.len() == len && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Parse a checksum file body and return the hash for `filename`.
/// Handles GNU (`hash  name`, `hash *name`), BSD (`SHA256 (name) = hash`)
/// and bare-hash (per-file `.sha256`) formats. Bare hashes are only
/// accepted when `allow_bare` (single-file checksum), never from a SUMS
/// listing where they would be ambiguous.
pub fn parse_checksum_file(
    text: &str,
    filename: &str,
    algorithm: &str,
    allow_bare: bool,
) -> Option<String> {
    let hash_len = if algorithm == "sha512" { 128 } else { 64 };
    let base = filename.rsplit('/').next().unwrap_or(filename);
    let mut bare: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // BSD: SHA256 (name) = hash
        if let Some(open) = line.find('(') {
            if line[..open].trim().eq_ignore_ascii_case(algorithm) {
                if let Some(close) = line.find(')') {
                    let name = line[open + 1..close].trim();
                    let hash = line[close + 1..].trim().trim_start_matches('=').trim();
                    if (name == base || name == filename) && is_hex_hash(hash, hash_len) {
                        return Some(hash.to_ascii_lowercase());
                    }
                    continue;
                }
            }
        }
        let mut parts = line.splitn(2, |c: char| c.is_whitespace());
        let first = parts.next().unwrap_or("");
        if !is_hex_hash(first, hash_len) {
            continue;
        }
        match parts.next() {
            None => bare = Some(first.to_ascii_lowercase()),
            Some(rest) => {
                let name = rest.trim().trim_start_matches('*').trim();
                let name_base = name.rsplit('/').next().unwrap_or(name);
                if name == base || name_base == base || name == filename {
                    return Some(first.to_ascii_lowercase());
                }
            }
        }
    }
    if allow_bare {
        bare
    } else {
        None
    }
}

fn fetch_checksum(
    agent: &ureq::Agent,
    url: &str,
    filename: &str,
    algorithm: &'static str,
    allow_bare: bool,
    headers: &[(String, String)],
    original_url: &str,
) -> Option<SourceChecksum> {
    let resp = apply_headers(agent.get(url), url, original_url, headers)
        .call()
        .ok()?;
    if resp.status() != 200 {
        return None;
    }
    let mut body = Vec::new();
    resp.into_reader()
        .take(CHECKSUM_FILE_MAX_BYTES)
        .read_to_end(&mut body)
        .ok()?;
    let text = String::from_utf8_lossy(&body);
    let hash = parse_checksum_file(&text, filename, algorithm, allow_bare)?;
    Some(SourceChecksum {
        algorithm,
        hash,
        source: url.to_string(),
    })
}

/// Look for official checksums beside the file. Returns up to one per
/// algorithm (sha512 preferred when both exist — both are checked).
fn discover_checksums(
    agent: &ureq::Agent,
    req: &DownloadRequest,
    final_url: &str,
    filename: &str,
) -> Vec<SourceChecksum> {
    let mut found = Vec::new();
    let dir_url = match final_url.rfind('/') {
        Some(pos) => &final_url[..=pos],
        None => return found,
    };
    let clean_url = final_url.split(['?', '#']).next().unwrap_or(final_url);
    for (algorithm, per_file_ext, sums_names) in [
        ("sha512", ".sha512", &["SHA512SUMS", "sha512sums.txt"][..]),
        (
            "sha256",
            ".sha256",
            &["SHA256SUMS", "SHA256SUMS.txt", "sha256sums.txt"][..],
        ),
    ] {
        let user_expected = match algorithm {
            "sha512" => &req.options.expected_sha512,
            _ => &req.options.expected_sha256,
        };
        if let Some(expected) = user_expected {
            let hash = expected.trim().to_ascii_lowercase();
            let len = if algorithm == "sha512" { 128 } else { 64 };
            if is_hex_hash(&hash, len) {
                found.push(SourceChecksum {
                    algorithm,
                    hash,
                    source: "người dùng cung cấp".to_string(),
                });
                continue;
            }
        }
        if !req.options.discover_checksums {
            continue;
        }
        let per_file = format!("{clean_url}{per_file_ext}");
        if let Some(sum) = fetch_checksum(
            agent,
            &per_file,
            filename,
            algorithm,
            true,
            &req.options.headers,
            &req.url,
        ) {
            found.push(sum);
            continue;
        }
        for sums in sums_names {
            let url = format!("{dir_url}{sums}");
            if let Some(sum) = fetch_checksum(
                agent,
                &url,
                filename,
                algorithm,
                false,
                &req.options.headers,
                &req.url,
            ) {
                found.push(sum);
                break;
            }
        }
    }
    found
}

// ---------------------------------------------------------------------------
// Chunk planning
// ---------------------------------------------------------------------------

fn plan_chunks(total: u64, chunk_size: u64) -> Vec<ChunkMeta> {
    let mut chunks = Vec::new();
    let mut start = 0u64;
    while start < total {
        let end = (start + chunk_size).min(total);
        chunks.push(ChunkMeta {
            start,
            end,
            done: false,
            sha256: None,
        });
        start = end;
    }
    if chunks.is_empty() {
        chunks.push(ChunkMeta {
            start: 0,
            end: 0,
            done: true,
            sha256: Some(hex(&Sha256::digest(b""))),
        });
    }
    chunks
}

fn adaptive_chunk_size(total: u64, connections: usize, forced: Option<u64>) -> u64 {
    if let Some(size) = forced {
        return size.clamp(64 * 1024, 64 * 1024 * 1024);
    }
    let target = total / (connections.max(1) as u64 * 16).max(1);
    target.clamp(MIN_CHUNK_BYTES, MAX_CHUNK_BYTES)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_file(path: &Path) -> std::io::Result<(String, String, u64)> {
    let mut file = File::open(path)?;
    let mut sha256 = Sha256::new();
    let mut sha512 = Sha512::new();
    let mut buf = vec![0u8; READ_BUF_BYTES];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        sha256.update(&buf[..n]);
        sha512.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex(&sha256.finalize()), hex(&sha512.finalize()), total))
}

fn hash_chunk_on_disk(file: &File, chunk: &ChunkMeta) -> Option<String> {
    let mut hasher = Sha256::new();
    let mut offset = chunk.start;
    let mut buf = vec![0u8; READ_BUF_BYTES];
    while offset < chunk.end {
        let want = ((chunk.end - offset) as usize).min(buf.len());
        match read_at(file, &mut buf[..want], offset) {
            Ok(0) => return None,
            Ok(n) => {
                hasher.update(&buf[..n]);
                offset += n as u64;
            }
            Err(_) => return None,
        }
    }
    Some(hex(&hasher.finalize()))
}

// ---------------------------------------------------------------------------
// Transfer engine
// ---------------------------------------------------------------------------

struct Shared {
    meta: PartMeta,
    queue: VecDeque<usize>,
    fatal: Option<String>,
    last_progress_at: Instant,
    last_sample_at: Instant,
    last_sample_bytes: u64,
    speed_bps: Option<f64>,
}

struct Engine<'a> {
    agent: ureq::Agent,
    req: &'a DownloadRequest,
    control: &'a DownloadControl,
    on_progress: &'a (dyn Fn(DownloadProgress) + Send + Sync),
    dest_dir: PathBuf,
    received: AtomicU64,
    /// Adaptive-controller signals from workers.
    chunk_errors: AtomicUsize,
    rate_limited: AtomicBool,
    peak_connections: AtomicUsize,
}

impl Engine<'_> {
    fn report(&self, shared: &mut Shared, phase: &str, force: bool) {
        let now = Instant::now();
        let received = self.received.load(Ordering::SeqCst);
        let dt = now.duration_since(shared.last_sample_at).as_secs_f64();
        if dt >= 0.25 {
            let instant = received.saturating_sub(shared.last_sample_bytes) as f64 / dt;
            shared.speed_bps = Some(match shared.speed_bps {
                Some(prev) => 0.35 * instant + 0.65 * prev,
                None => instant,
            });
            shared.last_sample_at = now;
            shared.last_sample_bytes = received;
        }
        if !force && now.duration_since(shared.last_progress_at) < Duration::from_millis(50) {
            return;
        }
        shared.last_progress_at = now;
        let total = shared.meta.total_bytes;
        let eta = match (total, shared.speed_bps) {
            (Some(total), Some(speed)) if speed > 0.0 && total > received => {
                Some(((total - received) as f64 / speed).ceil() as u64)
            }
            _ => None,
        };
        (self.on_progress)(DownloadProgress {
            received_bytes: received,
            total_bytes: total,
            speed_bps: shared.speed_bps,
            eta_secs: eta,
            segments_done: shared.meta.done_chunks(),
            segments_total: shared.meta.chunks.len(),
            phase: phase.to_string(),
        });
    }

    fn chunk_request(
        &self,
        final_url: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
        start: u64,
        end_exclusive: u64,
    ) -> ureq::Request {
        let mut request = apply_headers(
            self.agent
                .get(final_url)
                .set("Range", &format!("bytes={}-{}", start, end_exclusive - 1)),
            final_url,
            &self.req.url,
            &self.req.options.headers,
        );
        if let Some(validator) = etag.or(last_modified) {
            request = request.set("If-Range", validator);
        }
        request
    }

    /// Fetch one chunk's bytes (repair path; chunk ≤ MAX_CHUNK_BYTES in
    /// adaptive mode, bounded by the caller's forced size otherwise).
    fn fetch_chunk_bytes(
        &self,
        meta: &PartMeta,
        chunk: &ChunkMeta,
    ) -> Result<Vec<u8>, String> {
        let resp = self
            .chunk_request(
                &meta.final_url,
                meta.etag.as_deref(),
                meta.last_modified.as_deref(),
                chunk.start,
                chunk.end,
            )
            .call()
            .map_err(|e| format!("tải lại đoạn {}-{} thất bại: {e}", chunk.start, chunk.end))?;
        if resp.status() != 206 {
            return Err(format!(
                "máy chủ trả HTTP {} thay vì 206 khi tải đoạn — file nguồn có thể đã đổi",
                resp.status()
            ));
        }
        let mut body = Vec::with_capacity(chunk.len() as usize);
        resp.into_reader()
            .take(chunk.len())
            .read_to_end(&mut body)
            .map_err(|e| format!("đọc đoạn tải lại thất bại: {e}"))?;
        if body.len() as u64 != chunk.len() {
            return Err(format!(
                "đoạn tải lại thiếu byte: nhận {} / {}",
                body.len(),
                chunk.len()
            ));
        }
        Ok(body)
    }

    /// Stream one chunk straight to its offset in `.part`, hashing as it
    /// goes. Returns the chunk SHA-256 on exact-length success.
    fn download_chunk(
        &self,
        meta: &PartMeta,
        chunk: &ChunkMeta,
        part: &File,
        shared: Option<&Arc<Mutex<Shared>>>,
    ) -> Result<String, ChunkError> {
        let resp = self
            .chunk_request(
                &meta.final_url,
                meta.etag.as_deref(),
                meta.last_modified.as_deref(),
                chunk.start,
                chunk.end,
            )
            .call()
            .map_err(|e| match e {
                ureq::Error::Status(429, _) => ChunkError::RateLimited,
                ureq::Error::Status(code, _) if (400..500).contains(&code) => {
                    ChunkError::Fatal(format!(
                        "máy chủ trả HTTP {code} cho đoạn tải — link có thể đã hết hạn                          hoặc cần đăng nhập"
                    ))
                }
                other => ChunkError::Retry(format!("{other}")),
            })?;
        if resp.status() == 200 {
            return Err(ChunkError::Fatal(
                "máy chủ bỏ qua Range hoặc file nguồn đã đổi giữa chừng (If-Range không khớp) \
                 — dừng để không ghép hai bản file khác nhau; thử lại sẽ tải từ đầu"
                    .to_string(),
            ));
        }
        if resp.status() != 206 {
            return Err(ChunkError::Retry(format!("HTTP {}", resp.status())));
        }
        if let Some(cr) = header(&resp, "content-range") {
            if let Some((start, end, total)) = parse_content_range(&cr) {
                if start != chunk.start || end != chunk.end - 1 {
                    return Err(ChunkError::Retry(format!(
                        "Content-Range lệch: {cr} cho đoạn {}-{}",
                        chunk.start,
                        chunk.end - 1
                    )));
                }
                if let (Some(total), Some(expected)) = (total, meta.total_bytes) {
                    if total != expected {
                        return Err(ChunkError::Fatal(
                            "tổng dung lượng file nguồn đã đổi giữa chừng — dừng để không \
                             ghép hai bản file khác nhau; thử lại sẽ tải từ đầu"
                                .to_string(),
                        ));
                    }
                }
            }
        }
        let mut reader = resp.into_reader();
        let mut hasher = Sha256::new();
        let mut offset = chunk.start;
        let mut buf = vec![0u8; READ_BUF_BYTES];
        while offset < chunk.end {
            if self.control.stopped() {
                return Err(ChunkError::Stopped);
            }
            let want = ((chunk.end - offset) as usize).min(buf.len());
            match reader.read(&mut buf[..want]) {
                Ok(0) => {
                    return Err(ChunkError::Retry(format!(
                        "kết nối đóng sớm ở byte {offset} / {}",
                        chunk.end
                    )))
                }
                Ok(n) => {
                    write_at(&part, &buf[..n], offset)
                        .map_err(|e| ChunkError::Fatal(format!("ghi file tạm thất bại: {e}")))?;
                    hasher.update(&buf[..n]);
                    offset += n as u64;
                    self.received.fetch_add(n as u64, Ordering::SeqCst);
                    // Live progress (and therefore responsive pause)
                    // even mid-chunk: report at most every ~150ms,
                    // never blocking on the shared lock.
                    if let Some(shared) = shared {
                        if let Ok(mut guard) = shared.try_lock() {
                            self.report(&mut guard, "downloading", false);
                        }
                    }
                }
                Err(e) => return Err(ChunkError::Retry(format!("đứt kết nối: {e}"))),
            }
        }
        Ok(hex(&hasher.finalize()))
    }

    /// Parallel ranged transfer over the queued chunks.
    fn run_ranged(
        &self,
        shared: &Arc<Mutex<Shared>>,
        part: &Arc<File>,
        start_connections: usize,
        max_connections: usize,
    ) -> Result<(), DownloadFailure> {
        let meta_snapshot = shared.lock().unwrap().meta.clone();
        let max_workers = max_connections
            .clamp(1, MAX_CONNECTIONS)
            .min(meta_snapshot.chunks.len().max(1));
        let active_limit = Arc::new(AtomicUsize::new(
            start_connections.clamp(1, max_workers),
        ));
        self.peak_connections
            .store(active_limit.load(Ordering::SeqCst), Ordering::SeqCst);
        std::thread::scope(|scope| {
            // Adaptive controller: 1s windows, AIMD on errors/429/speed.
            {
                let shared = Arc::clone(shared);
                let active_limit = Arc::clone(&active_limit);
                scope.spawn(move || {
                    let mut learned_cap = max_workers;
                    let mut prev_speed = 0.0f64;
                    let mut prev_received = self.received.load(Ordering::SeqCst);
                    let mut prev_at = Instant::now();
                    let mut grew = false;
                    loop {
                        std::thread::sleep(Duration::from_millis(1000));
                        let (queue_len, fatal) = {
                            let guard = shared.lock().unwrap();
                            (guard.queue.len(), guard.fatal.is_some())
                        };
                        if queue_len == 0 || fatal || self.control.stopped() {
                            return;
                        }
                        let now = Instant::now();
                        let received = self.received.load(Ordering::SeqCst);
                        let dt = now.duration_since(prev_at).as_secs_f64().max(0.001);
                        let speed =
                            received.saturating_sub(prev_received) as f64 / dt;
                        let errors = self.chunk_errors.swap(0, Ordering::SeqCst);
                        let limited = self.rate_limited.swap(false, Ordering::SeqCst);
                        let limit = active_limit.load(Ordering::SeqCst);
                        let (next, cap) = adapt_limit(
                            limit,
                            max_workers,
                            errors,
                            limited,
                            speed,
                            prev_speed,
                            grew,
                            learned_cap,
                        );
                        learned_cap = cap;
                        grew = next > limit;
                        if next != limit {
                            active_limit.store(next, Ordering::SeqCst);
                            self.peak_connections
                                .fetch_max(next, Ordering::SeqCst);
                        }
                        prev_speed = speed;
                        prev_received = received;
                        prev_at = now;
                    }
                });
            }
            for worker_index in 0..max_workers {
                let active_limit = Arc::clone(&active_limit);
                let shared = Arc::clone(shared);
                let part = Arc::clone(part);
                let meta_snapshot = &meta_snapshot;
                scope.spawn(move || loop {
                    if self.control.stopped() {
                        return;
                    }
                    // Adaptive gate: workers past the current limit idle
                    // until the controller grows it (or work runs out).
                    if worker_index >= active_limit.load(Ordering::SeqCst) {
                        let (queue_len, fatal) = {
                            let guard = shared.lock().unwrap();
                            (guard.queue.len(), guard.fatal.is_some())
                        };
                        if queue_len == 0 || fatal {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                    let next = {
                        let mut guard = shared.lock().unwrap();
                        if guard.fatal.is_some() {
                            return;
                        }
                        guard.queue.pop_front()
                    };
                    let Some(index) = next else { return };
                    let chunk = meta_snapshot.chunks[index].clone();
                    let mut attempt = 0u32;
                    loop {
                        attempt += 1;
                        let before = self.received.load(Ordering::SeqCst);
                        match self.download_chunk(meta_snapshot, &chunk, &part, Some(&shared)) {
                            Ok(hash) => {
                                let mut guard = shared.lock().unwrap();
                                guard.meta.chunks[index].done = true;
                                guard.meta.chunks[index].sha256 = Some(hash);
                                let meta = guard.meta.clone();
                                drop(guard);
                                let _ = save_meta(&self.dest_dir, &meta);
                                let mut guard = shared.lock().unwrap();
                                self.report(&mut guard, "downloading", false);
                                break;
                            }
                            Err(ChunkError::Stopped) => {
                                // Roll the progress counter back: this
                                // chunk is not trusted, resume refetches
                                // it whole.
                                let now = self.received.load(Ordering::SeqCst);
                                self.received
                                    .fetch_sub(now.saturating_sub(before), Ordering::SeqCst);
                                return;
                            }
                            Err(ChunkError::Fatal(msg)) => {
                                let mut guard = shared.lock().unwrap();
                                if guard.fatal.is_none() {
                                    guard.fatal = Some(msg);
                                }
                                return;
                            }
                            Err(ChunkError::RateLimited) => {
                                self.rate_limited.store(true, Ordering::SeqCst);
                                let now = self.received.load(Ordering::SeqCst);
                                self.received
                                    .fetch_sub(now.saturating_sub(before), Ordering::SeqCst);
                                if attempt >= CHUNK_MAX_ATTEMPTS {
                                    let mut guard = shared.lock().unwrap();
                                    if guard.fatal.is_none() {
                                        guard.fatal = Some(
                                            "máy chủ giới hạn tốc độ (HTTP 429) liên tục —                                              đã giảm luồng và chờ mà vẫn bị chặn; thử lại sau"
                                                .to_string(),
                                        );
                                    }
                                    return;
                                }
                                let wait = Duration::from_millis(2000u64 << (attempt - 1));
                                let deadline = Instant::now() + wait;
                                while Instant::now() < deadline && !self.control.stopped() {
                                    std::thread::sleep(Duration::from_millis(50));
                                }
                                if self.control.stopped() {
                                    return;
                                }
                            }
                            Err(ChunkError::Retry(msg)) => {
                                self.chunk_errors.fetch_add(1, Ordering::SeqCst);
                                // Bytes from the failed attempt were
                                // counted; uncount them before retrying.
                                let now = self.received.load(Ordering::SeqCst);
                                self.received
                                    .fetch_sub(now.saturating_sub(before), Ordering::SeqCst);
                                if attempt >= CHUNK_MAX_ATTEMPTS {
                                    let mut guard = shared.lock().unwrap();
                                    if guard.fatal.is_none() {
                                        guard.fatal = Some(format!(
                                            "đoạn {}-{} thất bại sau {attempt} lần thử: {msg}",
                                            chunk.start, chunk.end
                                        ));
                                    }
                                    return;
                                }
                                // Backoff, but wake immediately on pause/cancel.
                                let wait = Duration::from_millis(300u64 << (attempt - 1));
                                let deadline = Instant::now() + wait;
                                while Instant::now() < deadline && !self.control.stopped() {
                                    std::thread::sleep(Duration::from_millis(50));
                                }
                                if self.control.stopped() {
                                    return;
                                }
                            }
                        }
                    }
                });
            }
        });
        let guard = shared.lock().unwrap();
        if let Some(msg) = &guard.fatal {
            return err(msg.clone());
        }
        Ok(())
    }

    /// Single-stream transfer (server without ranges, or tiny file).
    /// Chunks are filled sequentially; resume uses `Range` from the last
    /// verified chunk boundary when the server allows it, otherwise the
    /// partial is discarded and the stream restarts — never spliced.
    fn run_single(
        &self,
        shared: &Arc<Mutex<Shared>>,
        part: &Arc<File>,
        can_resume_range: bool,
    ) -> Result<(), DownloadFailure> {
        let meta_snapshot = shared.lock().unwrap().meta.clone();
        let total = meta_snapshot.total_bytes;
        let mut offset = meta_snapshot.done_bytes();
        if offset > 0 && !can_resume_range {
            // Cannot seek in the stream: restart cleanly.
            {
                let mut guard = shared.lock().unwrap();
                for chunk in &mut guard.meta.chunks {
                    chunk.done = false;
                    chunk.sha256 = None;
                }
                let meta = guard.meta.clone();
                drop(guard);
                let _ = save_meta(&self.dest_dir, &meta);
            }
            self.received.store(0, Ordering::SeqCst);
            offset = 0;
        }
        if total.is_some_and(|t| offset >= t) && meta_snapshot.all_done() {
            return Ok(());
        }
        let mut request = apply_headers(
            self.agent.get(&meta_snapshot.final_url),
            &meta_snapshot.final_url,
            &self.req.url,
            &self.req.options.headers,
        );
        if offset > 0 {
            request = request.set("Range", &format!("bytes={offset}-"));
            if let Some(validator) = meta_snapshot
                .etag
                .as_deref()
                .or(meta_snapshot.last_modified.as_deref())
            {
                request = request.set("If-Range", validator);
            }
        }
        let resp = match request.call() {
            Ok(resp) => resp,
            Err(e) => return err(format!("tải file thất bại: {e}")),
        };
        if offset > 0 && resp.status() != 206 {
            return err(
                "máy chủ không cho tải tiếp từ vị trí đã có — thử lại sẽ tải từ đầu \
                 thay vì ghép nối file"
                    .to_string(),
            );
        }
        if resp.status() != 200 && resp.status() != 206 {
            return err(format!("máy chủ trả HTTP {} khi tải file", resp.status()));
        }
        let mut reader = resp.into_reader();
        let chunk_size = meta_snapshot.chunk_size.max(1);
        let mut buf = vec![0u8; READ_BUF_BYTES];
        // Current open chunk: index, hasher, bytes filled.
        let mut chunk_index = (offset / chunk_size) as usize;
        let mut chunk_filled = offset % chunk_size;
        let mut hasher = Sha256::new();
        if chunk_filled > 0 {
            // Resume landed mid-chunk only when a previous run recorded a
            // partial chunk as done — it never does, so this is defensive:
            // re-hash the trusted prefix of the chunk from disk.
            let chunk = ChunkMeta {
                start: offset - chunk_filled,
                end: offset,
                done: false,
                sha256: None,
            };
            let mut disk = vec![0u8; chunk_filled as usize];
            read_at(&part, &mut disk, chunk.start).and_then(|n| if n == disk.len() { Ok(()) } else { Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "short read")) })
                .map_err(|e| DownloadFailure::Error(format!("đọc file tạm thất bại: {e}")))?;
            hasher.update(&disk);
        }
        loop {
            if self.control.stopped() {
                return Ok(());
            }
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let mut written = 0usize;
                    while written < n {
                        let room = (chunk_size - chunk_filled) as usize;
                        let take = room.min(n - written);
                        write_at(&part, &buf[written..written + take], offset)
                            .map_err(|e| {
                                DownloadFailure::Error(format!("ghi file tạm thất bại: {e}"))
                            })?;
                        hasher.update(&buf[written..written + take]);
                        offset += take as u64;
                        chunk_filled += take as u64;
                        written += take;
                        self.received.fetch_add(take as u64, Ordering::SeqCst);
                        if chunk_filled == chunk_size {
                            let hash = hex(&hasher.finalize_reset());
                            let mut guard = shared.lock().unwrap();
                            while guard.meta.chunks.len() <= chunk_index {
                                let start = guard.meta.chunks.len() as u64 * chunk_size;
                                guard.meta.chunks.push(ChunkMeta {
                                    start,
                                    end: start + chunk_size,
                                    done: false,
                                    sha256: None,
                                });
                            }
                            guard.meta.chunks[chunk_index].done = true;
                            guard.meta.chunks[chunk_index].sha256 = Some(hash);
                            let meta = guard.meta.clone();
                            drop(guard);
                            let _ = save_meta(&self.dest_dir, &meta);
                            chunk_index += 1;
                            chunk_filled = 0;
                        }
                    }
                    let mut guard = shared.lock().unwrap();
                    self.report(&mut guard, "downloading", false);
                }
                Err(e) => {
                    return err(format!(
                        "đứt kết nối khi đang tải ở byte {offset}: {e} \
                         (phần đã tải được giữ, thử lại sẽ tải tiếp)"
                    ))
                }
            }
        }
        // Final partial chunk.
        if chunk_filled > 0 {
            let hash = hex(&hasher.finalize());
            let mut guard = shared.lock().unwrap();
            while guard.meta.chunks.len() <= chunk_index {
                let start = guard.meta.chunks.len() as u64 * chunk_size;
                guard.meta.chunks.push(ChunkMeta {
                    start,
                    end: start,
                    done: false,
                    sha256: None,
                });
            }
            guard.meta.chunks[chunk_index].end = offset;
            guard.meta.chunks[chunk_index].done = true;
            guard.meta.chunks[chunk_index].sha256 = Some(hash);
            if guard.meta.total_bytes.is_none() {
                guard.meta.total_bytes = Some(offset);
            }
            let meta = guard.meta.clone();
            drop(guard);
            let _ = save_meta(&self.dest_dir, &meta);
        } else if total == Some(0) || offset == 0 {
            let mut guard = shared.lock().unwrap();
            if guard.meta.chunks.is_empty() {
                guard.meta.chunks = plan_chunks(0, chunk_size);
            }
            if guard.meta.total_bytes.is_none() {
                guard.meta.total_bytes = Some(0);
            }
            let meta = guard.meta.clone();
            drop(guard);
            let _ = save_meta(&self.dest_dir, &meta);
        }
        if let Some(total) = total {
            if offset < total {
                return err(format!(
                    "kết nối đóng sớm: nhận {offset} / {total} byte \
                     (phần đã tải được giữ, thử lại sẽ tải tiếp)"
                ));
            }
            if offset > total {
                return err(format!(
                    "máy chủ gửi thừa byte: nhận {offset} > {total} đã khai — \
                     không tin file này, đã giữ ở dạng .part"
                ));
            }
        }
        Ok(())
    }
}

enum ChunkError {
    Retry(String),
    /// HTTP 429: back off hard and shrink the connection limit.
    RateLimited,
    Fatal(String),
    Stopped,
}

/// Adaptive connection controller (AIMD): grow by one per calm window
/// up to `max`, halve on errors, collapse to half on 429, and stop
/// growing past the point where throughput fell after an increase.
/// Pure function so the policy is unit-testable.
fn adapt_limit(
    limit: usize,
    max: usize,
    errors_in_window: usize,
    rate_limited: bool,
    speed_bps: f64,
    prev_speed_bps: f64,
    grew_last_window: bool,
    learned_cap: usize,
) -> (usize, usize) {
    if rate_limited {
        return ((limit / 2).max(1), (limit / 2).max(1));
    }
    if errors_in_window > 0 {
        let next = (limit / 2).max(1);
        return (next, learned_cap.min(next.max(1)));
    }
    if grew_last_window && prev_speed_bps > 0.0 && speed_bps < prev_speed_bps * 0.7 {
        // The extra connection hurt (server throttling / link saturated
        // with retransmits): back off and remember the ceiling.
        let next = (limit - 1).max(1);
        return (next, next);
    }
    if limit < max.min(learned_cap) {
        return (limit + 1, learned_cap);
    }
    (limit, learned_cap)
}

// ---------------------------------------------------------------------------
// Orchestration
// ---------------------------------------------------------------------------

fn unique_final_path(dest_dir: &Path, filename: &str) -> PathBuf {
    let mut taken = std::collections::BTreeSet::new();
    if let Ok(entries) = std::fs::read_dir(dest_dir) {
        for entry in entries.flatten() {
            taken.insert(entry.file_name().to_string_lossy().to_lowercase());
        }
    }
    // The .part/.part.json siblings must not count as the final name.
    taken.remove(&filename.to_lowercase());
    if std::fs::symlink_metadata(dest_dir.join(filename)).is_err() {
        return dest_dir.join(filename);
    }
    dest_dir.join(crate::library::unique_filename(filename, &taken))
}

fn fsync_dir(dir: &Path) {
    if let Ok(file) = File::open(dir) {
        let _ = file.sync_all();
    }
}

/// Download `req` to completion (or pause/cancel/failure), reporting
/// progress. Blocking — run it on a worker thread. The final file only
/// appears after verification passes; see module docs.
pub fn download_file(
    req: &DownloadRequest,
    control: &DownloadControl,
    on_progress: &(dyn Fn(DownloadProgress) + Send + Sync),
) -> Result<DownloadOutcome, DownloadFailure> {
    if !(req.url.starts_with("http://") || req.url.starts_with("https://")) {
        return err(format!("chỉ tải được qua http/https: {}", req.url));
    }
    std::fs::create_dir_all(&req.dest_dir)
        .map_err(|e| DownloadFailure::Error(format!("không tạo được thư mục đích: {e}")))?;
    let dest_dir = req
        .dest_dir
        .canonicalize()
        .unwrap_or_else(|_| req.dest_dir.clone());
    let agent = agent(&req.options, &req.url);
    let engine = Engine {
        agent: agent.clone(),
        req,
        control,
        on_progress,
        dest_dir: dest_dir.clone(),
        received: AtomicU64::new(0),
        chunk_errors: AtomicUsize::new(0),
        rate_limited: AtomicBool::new(false),
        peak_connections: AtomicUsize::new(0),
    };
    let mut warnings: Vec<String> = Vec::new();

    let probe = probe(&agent, req)?;
    let filename = sanitize_filename(
        req.filename
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .or(probe.suggested_filename.as_deref())
            .unwrap_or(&filename_from_url(&probe.final_url)),
    );

    // Resume state: sidecar for this filename, else any sidecar for the URL.
    let existing = load_meta(&dest_dir, &filename)
        .filter(|m| m.url == req.url)
        .or_else(|| find_meta_for_url(&dest_dir, &req.url));
    let mut resumed_bytes = 0u64;
    let mut meta: PartMeta;
    match existing {
        Some(old) => {
            let source_changed = (old.total_bytes.is_some()
                && probe.total_bytes.is_some()
                && old.total_bytes != probe.total_bytes)
                || (old.etag.is_some() && probe.etag.is_some() && old.etag != probe.etag)
                || (old.etag.is_none()
                    && old.last_modified.is_some()
                    && probe.last_modified.is_some()
                    && old.last_modified != probe.last_modified);
            if source_changed {
                warnings.push(
                    "File nguồn đã thay đổi so với lần tải dở (ETag/dung lượng khác) — \
                     đã bỏ phần tải dở và tải lại từ đầu để không ghép hai bản khác nhau."
                        .to_string(),
                );
                let _ = std::fs::remove_file(part_path(&dest_dir, &old.filename));
                let _ = std::fs::remove_file(meta_path(&dest_dir, &old.filename));
                meta = fresh_meta(req, &probe, &filename);
            } else {
                meta = old;
                meta.final_url = probe.final_url.clone();
                if meta.etag.is_none() {
                    meta.etag = probe.etag.clone();
                }
                if meta.last_modified.is_none() {
                    meta.last_modified = probe.last_modified.clone();
                }
                if meta.total_bytes.is_none() {
                    meta.total_bytes = probe.total_bytes;
                }
                // Ranged-ness can only be gained, never lost silently:
                // if the server stopped honouring ranges, single-stream
                // resume handles it via Range-from-offset or restart.
                meta.ranged = meta.ranged && probe.ranged;
            }
        }
        None => meta = fresh_meta(req, &probe, &filename),
    }
    let filename = meta.filename.clone();
    let part_file_path = part_path(&dest_dir, &filename);

    // Open/create .part and pre-size it for ranged random access.
    let part = Arc::new(
        OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&part_file_path)
            .map_err(|e| DownloadFailure::Error(format!("không mở được file tạm: {e}")))?,
    );
    if let Some(total) = meta.total_bytes {
        if part.metadata().map(|m| m.len()).unwrap_or(0) != total {
            part.set_len(total).map_err(|e| {
                DownloadFailure::Error(format!(
                    "không cấp đủ dung lượng file tạm ({total} byte): {e} — kiểm tra ổ đĩa còn trống"
                ))
            })?;
        }
    }

    // Re-hash finished chunks from disk before trusting them (bit rot,
    // half-flushed writes, tampering). Bad chunks go back in the queue.
    let mut repaired_chunks = 0usize;
    for chunk in &mut meta.chunks {
        if chunk.done {
            let ok = chunk
                .sha256
                .as_deref()
                .is_some_and(|expected| hash_chunk_on_disk(&part, chunk).as_deref() == Some(expected));
            if ok {
                resumed_bytes += chunk.len();
            } else {
                chunk.done = false;
                chunk.sha256 = None;
                repaired_chunks += 1;
            }
        }
    }
    if repaired_chunks > 0 {
        warnings.push(format!(
            "Phát hiện {repaired_chunks} đoạn đã tải bị hỏng trên đĩa (hash không khớp) — \
             sẽ tải lại riêng các đoạn đó."
        ));
    }
    save_meta(&dest_dir, &meta)
        .map_err(|e| DownloadFailure::Error(format!("không ghi được trạng thái tải: {e}")))?;

    let connections = req.options.connections.clamp(1, MAX_CONNECTIONS);
    let use_ranged = meta.ranged
        && meta.total_bytes.is_some_and(|t| t >= MIN_RANGED_BYTES || req.options.chunk_size.is_some())
        && meta.chunks.len() > 1;
    let max_connections = req
        .options
        .max_connections
        .clamp(connections, MAX_CONNECTIONS);

    let queue: VecDeque<usize> = meta
        .chunks
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.done)
        .map(|(i, _)| i)
        .collect();
    engine
        .received
        .store(meta.done_bytes(), Ordering::SeqCst);
    let shared = Arc::new(Mutex::new(Shared {
        last_progress_at: Instant::now() - Duration::from_secs(1),
        last_sample_at: Instant::now(),
        last_sample_bytes: meta.done_bytes(),
        speed_bps: None,
        queue,
        fatal: None,
        meta,
    }));
    {
        let mut guard = shared.lock().unwrap();
        engine.report(&mut guard, "downloading", true);
    }

    // Checksum discovery runs while bytes flow would be nicer, but it is
    // a handful of tiny requests; doing it up front keeps the verify
    // step deterministic. (Skipped entirely when the user supplied both.)
    let checksums = discover_checksums(&agent, req, &probe.final_url, &filename);

    if use_ranged {
        engine.run_ranged(&shared, &part, connections, max_connections)?;
    } else {
        engine.run_single(&shared, &part, probe.ranged)?;
    }

    // Pause/cancel: state is already persisted chunk-by-chunk.
    if control.stopped() {
        let guard = shared.lock().unwrap();
        let received = guard.meta.done_bytes();
        let total = guard.meta.total_bytes;
        let meta = guard.meta.clone();
        drop(guard);
        let _ = save_meta(&dest_dir, &meta);
        return Err(match control.state() {
            ControlState::Paused => DownloadFailure::Paused {
                received_bytes: received,
                total_bytes: total,
                part_path: part_file_path,
            },
            _ => DownloadFailure::Cancelled {
                received_bytes: received,
                total_bytes: total,
                part_path: part_file_path,
            },
        });
    }

    // ---- Verify ------------------------------------------------------------
    {
        let mut guard = shared.lock().unwrap();
        engine.report(&mut guard, "verifying", true);
    }
    part.sync_all()
        .map_err(|e| DownloadFailure::Error(format!("đồng bộ file tạm xuống đĩa thất bại: {e}")))?;

    // Chunk-level disk verification: catches corruption introduced after
    // a chunk was recorded done. Bad chunks are re-downloaded alone.
    for _round in 0..2 {
        let bad: Vec<usize> = {
            let guard = shared.lock().unwrap();
            guard
                .meta
                .chunks
                .iter()
                .enumerate()
                .filter(|(_, c)| {
                    c.done
                        && c.sha256.as_deref().is_some_and(|expected| {
                            hash_chunk_on_disk(&part, c).as_deref() != Some(expected)
                        })
                })
                .map(|(i, _)| i)
                .collect()
        };
        if bad.is_empty() {
            break;
        }
        repaired_chunks += bad.len();
        warnings.push(format!(
            "Phát hiện {} đoạn hỏng khi kiểm tra trên đĩa — tải lại riêng các đoạn đó.",
            bad.len()
        ));
        {
            let mut guard = shared.lock().unwrap();
            for &index in &bad {
                guard.meta.chunks[index].done = false;
                guard.meta.chunks[index].sha256 = None;
            }
            guard.queue = bad.iter().copied().collect();
            guard.fatal = None;
            let meta = guard.meta.clone();
            drop(guard);
            let _ = save_meta(&dest_dir, &meta);
        }
        if use_ranged {
            engine.run_ranged(&shared, &part, connections, max_connections)?;
        } else {
            // Single-stream: refetch bad chunks by range when possible.
            let meta_snapshot = shared.lock().unwrap().meta.clone();
            for &index in &bad {
                let chunk = meta_snapshot.chunks[index].clone();
                let bytes = engine
                    .fetch_chunk_bytes(&meta_snapshot, &chunk)
                    .map_err(DownloadFailure::Error)?;
                write_at(&part, &bytes, chunk.start).map_err(|e| {
                    DownloadFailure::Error(format!("ghi đoạn sửa chữa thất bại: {e}"))
                })?;
                let mut guard = shared.lock().unwrap();
                guard.meta.chunks[index].done = true;
                guard.meta.chunks[index].sha256 = Some(hex(&Sha256::digest(&bytes)));
            }
            let meta = shared.lock().unwrap().meta.clone();
            let _ = save_meta(&dest_dir, &meta);
        }
        part.sync_all().ok();
    }

    let (mut sha256, mut sha512, bytes_on_disk) = hash_file(&part_file_path)
        .map_err(|e| DownloadFailure::Error(format!("không tính được hash file: {e}")))?;
    let expected_total = shared.lock().unwrap().meta.total_bytes;
    if let Some(total) = expected_total {
        if bytes_on_disk != total {
            return err(format!(
                "dung lượng file tạm ({bytes_on_disk}) không khớp dung lượng nguồn ({total}) — \
                 không đổi tên thành file hoàn chỉnh, đã giữ ở dạng .part"
            ));
        }
    }

    // Source checksum gate. Mismatch => one repair pass, then fail hard.
    let mismatch = |sha256: &str, sha512: &str| -> Option<SourceChecksum> {
        checksums.iter().find(|sum| {
            let actual = if sum.algorithm == "sha512" { sha512 } else { sha256 };
            actual != sum.hash
        }).cloned()
    };
    if let Some(bad) = mismatch(&sha256, &sha512) {
        {
            let mut guard = shared.lock().unwrap();
            engine.report(&mut guard, "repairing", true);
        }
        let meta_snapshot = shared.lock().unwrap().meta.clone();
        if meta_snapshot.ranged || use_ranged {
            // Re-fetch every chunk; replace the ones whose bytes differ
            // from what is on disk. A 1-bit network corruption shows up
            // as exactly one differing chunk.
            let mut replaced = 0usize;
            for (index, chunk) in meta_snapshot.chunks.iter().enumerate() {
                if chunk.len() == 0 {
                    continue;
                }
                if control.stopped() {
                    break;
                }
                let bytes = engine
                    .fetch_chunk_bytes(&meta_snapshot, chunk)
                    .map_err(DownloadFailure::Error)?;
                let new_hash = hex(&Sha256::digest(&bytes));
                if chunk.sha256.as_deref() != Some(new_hash.as_str()) {
                    write_at(&part, &bytes, chunk.start).map_err(|e| {
                        DownloadFailure::Error(format!("ghi đoạn sửa chữa thất bại: {e}"))
                    })?;
                    replaced += 1;
                    let mut guard = shared.lock().unwrap();
                    guard.meta.chunks[index].sha256 = Some(new_hash);
                    guard.meta.chunks[index].done = true;
                }
            }
            repaired_chunks += replaced;
            if replaced > 0 {
                warnings.push(format!(
                    "Checksum nguồn không khớp — đã tải lại và thay {replaced} đoạn có byte khác."
                ));
            }
            let meta = shared.lock().unwrap().meta.clone();
            let _ = save_meta(&dest_dir, &meta);
            part.sync_all().ok();
            let hashed = hash_file(&part_file_path)
                .map_err(|e| DownloadFailure::Error(format!("không tính được hash file: {e}")))?;
            sha256 = hashed.0;
            sha512 = hashed.1;
        }
        if let Some(still_bad) = mismatch(&sha256, &sha512) {
            let actual = if still_bad.algorithm == "sha512" {
                &sha512
            } else {
                &sha256
            };
            return err(format!(
                "CHECKSUM KHÔNG KHỚP: {} nguồn ({}) = {} nhưng file tải về = {}. \
                 Đã thử tải lại các đoạn hỏng mà vẫn lệch — KHÔNG đổi tên thành file hoàn chỉnh, \
                 file giữ ở dạng .part để kiểm tra. Tuyệt đối đừng nạp/flash file này.",
                still_bad.algorithm.to_uppercase(),
                still_bad.source,
                still_bad.hash,
                actual
            ));
        }
        let _ = bad;
    }

    // ---- Commit: atomic rename only now ------------------------------------
    let verify = if let Some(sum) = checksums
        .iter()
        .find(|s| s.algorithm == "sha512")
        .or_else(|| checksums.first())
    {
        VerifyStatus::SourceVerified {
            algorithm: sum.algorithm.to_string(),
            expected: sum.hash.clone(),
            actual: if sum.algorithm == "sha512" {
                sha512.clone()
            } else {
                sha256.clone()
            },
            source: sum.source.clone(),
        }
    } else {
        VerifyStatus::LocalOnly {
            sha256: sha256.clone(),
        }
    };
    if let Some(warning) = sensitive_warning(&filename, &verify) {
        warnings.push(warning);
    }

    let final_path = unique_final_path(&dest_dir, &filename);
    std::fs::rename(&part_file_path, &final_path).map_err(|e| {
        DownloadFailure::Error(format!(
            "không đổi tên file tạm thành file hoàn chỉnh được: {e}"
        ))
    })?;
    fsync_dir(&dest_dir);
    let _ = std::fs::remove_file(meta_path(&dest_dir, &filename));

    let guard = shared.lock().unwrap();
    Ok(DownloadOutcome {
        filename: final_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(filename),
        path: final_path,
        bytes: bytes_on_disk,
        sha256,
        sha512,
        verify,
        segments: guard.meta.chunks.len(),
        connections_used: if use_ranged {
            engine.peak_connections.load(Ordering::SeqCst).max(1)
        } else {
            1
        },
        ranged: use_ranged,
        resumed_bytes,
        repaired_chunks,
        etag: guard.meta.etag.clone(),
        warnings,
    })
}

fn fresh_meta(req: &DownloadRequest, probe: &Probe, filename: &str) -> PartMeta {
    let connections = req.options.connections.clamp(1, MAX_CONNECTIONS);
    let chunk_size = match probe.total_bytes {
        Some(total) if total > 0 => adaptive_chunk_size(total, connections, req.options.chunk_size),
        _ => req
            .options
            .chunk_size
            .map(|s| s.clamp(64 * 1024, 64 * 1024 * 1024))
            .unwrap_or(MAX_CHUNK_BYTES),
    };
    let chunks = match probe.total_bytes {
        Some(total) => plan_chunks(total, chunk_size),
        None => Vec::new(),
    };
    PartMeta {
        version: 1,
        url: req.url.clone(),
        final_url: probe.final_url.clone(),
        filename: filename.to_string(),
        total_bytes: probe.total_bytes,
        etag: probe.etag.clone(),
        last_modified: probe.last_modified.clone(),
        chunk_size,
        ranged: probe.ranged,
        chunks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_names_detected() {
        for name in [
            "ubuntu-24.04.iso",
            "openwrt.img.gz",
            "vmlinuz-6.8",
            "firmware.bin",
            "boot.img",
            "BIOS.ROM",
            "kernel-6.12.tar.xz",
        ] {
            assert!(is_sensitive_filename(name), "{name}");
        }
        for name in ["report.pdf", "photo.jpg", "archive.zip", "song.mp3"] {
            assert!(!is_sensitive_filename(name), "{name}");
        }
    }

    #[test]
    fn checksum_parsing_formats() {
        let hash = "a".repeat(64);
        let sums = format!("{hash}  ubuntu.iso\n{}  other.iso\n", "b".repeat(64));
        assert_eq!(
            parse_checksum_file(&sums, "ubuntu.iso", "sha256", false),
            Some(hash.clone())
        );
        assert_eq!(
            parse_checksum_file(&format!("{hash} *ubuntu.iso"), "ubuntu.iso", "sha256", false),
            Some(hash.clone())
        );
        assert_eq!(
            parse_checksum_file(
                &format!("SHA256 (ubuntu.iso) = {hash}"),
                "ubuntu.iso",
                "sha256",
                false
            ),
            Some(hash.clone())
        );
        // Bare hash only for per-file checksums.
        assert_eq!(
            parse_checksum_file(&hash, "ubuntu.iso", "sha256", true),
            Some(hash.clone())
        );
        assert_eq!(parse_checksum_file(&hash, "ubuntu.iso", "sha256", false), None);
        // Wrong filename in SUMS must not match.
        assert_eq!(
            parse_checksum_file(&sums, "debian.iso", "sha256", false),
            None
        );
        // sha512 length enforced.
        let hash512 = "c".repeat(128);
        assert_eq!(
            parse_checksum_file(&format!("{hash512}  f.iso"), "f.iso", "sha512", false),
            Some(hash512)
        );
        assert_eq!(
            parse_checksum_file(&format!("{hash}  f.iso"), "f.iso", "sha512", false),
            None
        );
    }

    #[test]
    fn chunk_plan_covers_exactly() {
        let chunks = plan_chunks(10, 4);
        assert_eq!(
            chunks.iter().map(|c| (c.start, c.end)).collect::<Vec<_>>(),
            vec![(0, 4), (4, 8), (8, 10)]
        );
        let empty = plan_chunks(0, 4);
        assert_eq!(empty.len(), 1);
        assert!(empty[0].done);
    }

    #[test]
    fn adaptive_controller_aimd() {
        // Calm window: grow 4 -> 5 toward max 8.
        assert_eq!(adapt_limit(4, 8, 0, false, 10.0, 9.0, false, 8), (5, 8));
        // Errors: halve.
        assert_eq!(adapt_limit(8, 8, 2, false, 10.0, 9.0, false, 8).0, 4);
        // 429: halve and cap there.
        assert_eq!(adapt_limit(8, 8, 0, true, 10.0, 9.0, false, 8), (4, 4));
        // Grew but throughput collapsed: back off, remember ceiling.
        assert_eq!(adapt_limit(5, 8, 0, false, 5.0, 10.0, true, 8), (4, 4));
        // At learned cap: stay.
        assert_eq!(adapt_limit(4, 8, 0, false, 10.0, 9.0, false, 4), (4, 4));
        // Never below 1.
        assert_eq!(adapt_limit(1, 8, 5, true, 0.0, 0.0, false, 8).0, 1);
    }

    #[test]
    fn sensitive_warning_only_when_unverified() {
        let local = VerifyStatus::LocalOnly {
            sha256: "x".into(),
        };
        assert!(sensitive_warning("a.iso", &local).is_some());
        assert!(sensitive_warning("a.pdf", &local).is_none());
        let verified = VerifyStatus::SourceVerified {
            algorithm: "sha256".into(),
            expected: "x".into(),
            actual: "x".into(),
            source: "s".into(),
        };
        assert!(sensitive_warning("a.iso", &verified).is_none());
    }
}
