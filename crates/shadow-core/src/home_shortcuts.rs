//! Editable home-page shortcuts: the tile grid on `shadow://home`.
//!
//! Pure domain logic plus JSON persistence, kept in `shadow-core` so the UI
//! only renders tiles and forwards edits. The on-disk format is versioned
//! (`{"version":1,"items":[…]}`) for one crucial distinction: a *missing*
//! or corrupt file means "never customized" and yields
//! [`default_shortcuts`], while a valid file with `"items":[]` means the
//! user deliberately deleted every tile and must stay empty across loads.
//!
//! URLs are normalized on the way in ([`normalize_url`]): a missing scheme
//! gets `https://` (plain `http://` for loopback/private/LAN hosts, mirroring
//! the omnibox rules in [`crate::url`]), only `http`, `https`, `shadow` and
//! `about` schemes are allowed, and embedded credentials
//! (`https://user:pass@host/`) are stripped so a password is never persisted
//! in a shortcut.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::url::{host_of, strip_url_userinfo};

/// Maximum number of tiles on the home page.
pub const MAX_HOME_SHORTCUTS: usize = 20;

/// Maximum shortcut name length, in characters.
pub const MAX_HOME_SHORTCUT_NAME_CHARS: usize = 60;

/// Current on-disk format version written by [`save`].
pub const HOME_SHORTCUTS_FILE_VERSION: u32 = 1;

/// One editable tile on the home page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeShortcut {
    /// Stable identifier, unique within the list (e.g. `"default-wikipedia"`).
    pub id: String,
    /// Display name shown under the tile.
    pub name: String,
    /// Normalized URL the tile navigates to.
    pub url: String,
}

/// The six tiles shipped by default, in display order.
pub fn default_shortcuts() -> Vec<HomeShortcut> {
    [
        (
            "default-wikipedia",
            "Wikipedia",
            "https://en.wikipedia.org/wiki/Rust_(programming_language)",
        ),
        ("default-docs-rs", "docs.rs", "https://docs.rs/"),
        (
            "default-hacker-news",
            "Hacker News",
            "https://news.ycombinator.com/",
        ),
        ("default-example", "Example", "https://example.org/"),
        (
            "default-duckduckgo",
            "DuckDuckGo",
            "https://duckduckgo.com/",
        ),
        ("default-youtube", "YouTube", "https://www.youtube.com/"),
    ]
    .into_iter()
    .map(|(id, name, url)| HomeShortcut {
        id: id.to_string(),
        name: name.to_string(),
        url: url.to_string(),
    })
    .collect()
}

// ---------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct ShortcutFile {
    version: u32,
    items: Vec<HomeShortcut>,
}

/// Load shortcuts from `path`.
///
/// * File does not exist (never customized) → [`default_shortcuts`].
/// * File exists but is empty, unreadable, not the versioned JSON format,
///   or an unknown version (corrupt) → [`default_shortcuts`].
/// * Valid file → its items, sanitized: URLs re-normalized, blank names
///   replaced by the host, invalid/duplicate entries dropped, duplicate or
///   blank ids repaired, capped at [`MAX_HOME_SHORTCUTS`]. A valid file
///   with zero items therefore loads as an empty list, *not* the defaults.
pub fn load(path: &Path) -> Vec<HomeShortcut> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(_) => return default_shortcuts(),
    };
    if raw.trim().is_empty() {
        return default_shortcuts();
    }
    let file: ShortcutFile = match serde_json::from_str(&raw) {
        Ok(file) => file,
        Err(_) => return default_shortcuts(),
    };
    if file.version != HOME_SHORTCUTS_FILE_VERSION {
        return default_shortcuts();
    }
    sanitize(file.items)
}

/// Persist `items` to `path` atomically (write a temp file in the same
/// directory, fsync, then rename over the target), creating parent
/// directories as needed. The stored copy is sanitized first, so direct
/// field mutation by the UI can never write an invalid, duplicate or
/// over-limit list. Saving an empty slice writes a valid empty list that
/// [`load`] returns as empty.
pub fn save(path: &Path, items: &[HomeShortcut]) -> io::Result<()> {
    let file = ShortcutFile {
        version: HOME_SHORTCUTS_FILE_VERSION,
        items: sanitize(items.to_vec()),
    };
    let mut json = serde_json::to_string_pretty(&file)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    json.push('\n');

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = temp_path_for(path);
    let write_result = (|| -> io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result
}

/// A [`load`]/[`save`] pair bound to one file path, for UI code that keeps
/// the path around.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HomeShortcutStore {
    path: PathBuf,
}

impl HomeShortcutStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// See [`load`].
    pub fn load(&self) -> Vec<HomeShortcut> {
        load(&self.path)
    }

    /// See [`save`].
    pub fn save(&self, items: &[HomeShortcut]) -> io::Result<()> {
        save(&self.path, items)
    }
}

fn temp_path_for(path: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "home-shortcuts.json".to_string());
    let tmp_name = format!(".{file_name}.tmp-{}-{n}", std::process::id());
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

/// Normalize/repair a list coming from disk or direct UI mutation: valid
/// entries only, first occurrence wins on duplicate URLs, ids unique.
fn sanitize(items: Vec<HomeShortcut>) -> Vec<HomeShortcut> {
    let mut out: Vec<HomeShortcut> = Vec::new();
    for item in items {
        if out.len() >= MAX_HOME_SHORTCUTS {
            break;
        }
        let Ok(url) = normalize_url(&item.url) else {
            continue;
        };
        if out.iter().any(|s| s.url == url) {
            continue;
        }
        let Ok(name) = normalize_name(&item.name, &url) else {
            continue;
        };
        let mut id = item.id.trim().to_string();
        if id.is_empty() || out.iter().any(|s| s.id == id) {
            id = unique_id(&out, &url);
        }
        out.push(HomeShortcut { id, name, url });
    }
    out
}

// ---------------------------------------------------------------------------
// Pure list operations
// ---------------------------------------------------------------------------

/// Validate `name`/`url` and append a new shortcut to `list`, returning the
/// created entry (with its generated id). A blank name falls back to the
/// URL's host. Fails when the list is already at [`MAX_HOME_SHORTCUTS`], the
/// URL is invalid/disallowed, the name is too long, or another shortcut
/// already points at the same normalized URL.
pub fn add(list: &mut Vec<HomeShortcut>, name: &str, url: &str) -> Result<HomeShortcut, String> {
    if list.len() >= MAX_HOME_SHORTCUTS {
        return Err(format!(
            "Đã đạt giới hạn tối đa {MAX_HOME_SHORTCUTS} shortcut, hãy xóa bớt trước khi thêm."
        ));
    }
    let url = normalize_url(url)?;
    if let Some(existing) = list.iter().find(|s| s.url == url) {
        return Err(format!(
            "URL này đã có trong shortcut \"{}\" rồi.",
            existing.name
        ));
    }
    let name = normalize_name(name, &url)?;
    let shortcut = HomeShortcut {
        id: unique_id(list, &url),
        name,
        url,
    };
    list.push(shortcut.clone());
    Ok(shortcut)
}

/// Replace the name/URL of the shortcut with `id`, keeping its position and
/// id. Same validation as [`add`]; keeping its own current URL is not a
/// duplicate, but colliding with a *different* shortcut is an error.
pub fn update(list: &mut [HomeShortcut], id: &str, name: &str, url: &str) -> Result<(), String> {
    let Some(index) = list.iter().position(|s| s.id == id) else {
        return Err("Không tìm thấy shortcut cần sửa.".to_string());
    };
    let url = normalize_url(url)?;
    if let Some(existing) = list.iter().find(|s| s.id != id && s.url == url) {
        return Err(format!(
            "URL này đã có trong shortcut \"{}\" rồi.",
            existing.name
        ));
    }
    let name = normalize_name(name, &url)?;
    list[index].name = name;
    list[index].url = url;
    Ok(())
}

/// Remove the shortcut with `id`. Returns `true` if one was removed.
pub fn remove(list: &mut Vec<HomeShortcut>, id: &str) -> bool {
    let Some(index) = list.iter().position(|s| s.id == id) else {
        return false;
    };
    list.remove(index);
    true
}

/// Trim and validate a shortcut name. A blank name falls back to the host of
/// the (already normalized) `url`. Runs of whitespace collapse to one space.
pub fn normalize_name(name: &str, url: &str) -> Result<String, String> {
    if name.chars().any(|c| c.is_control()) {
        return Err("Tên shortcut không được chứa ký tự điều khiển.".to_string());
    }
    let collapsed = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let name = if collapsed.is_empty() {
        host_label(url).ok_or_else(|| "Tên shortcut không được để trống.".to_string())?
    } else {
        collapsed
    };
    if name.chars().count() > MAX_HOME_SHORTCUT_NAME_CHARS {
        return Err(format!(
            "Tên shortcut tối đa {MAX_HOME_SHORTCUT_NAME_CHARS} ký tự."
        ));
    }
    Ok(name)
}

/// The single letter shown in a tile's letter-favicon: the first
/// alphanumeric character of `name`, upper-cased; falls back to the URL's
/// host, then to `"?"` when neither has one.
pub fn initial_letter(name: &str, url: &str) -> String {
    let from_name = name.chars().find(|c| c.is_alphanumeric());
    let letter = from_name
        .or_else(|| host_label(url).and_then(|host| host.chars().find(|c| c.is_alphanumeric())));
    match letter {
        Some(c) => c.to_uppercase().collect(),
        None => "?".to_string(),
    }
}

// ---------------------------------------------------------------------------
// URL normalization
// ---------------------------------------------------------------------------

/// Normalize user-typed shortcut input into a storable URL.
///
/// * Trims surrounding whitespace; empty input is an error.
/// * Missing scheme → `https://` is added (`http://` for loopback, private
///   and LAN hosts such as `localhost:3000` or `192.168.1.1`, mirroring the
///   omnibox). Protocol-relative `//example.com` becomes `https://…`.
/// * Only `http`, `https`, `shadow` and `about` schemes are allowed;
///   `javascript:`, `data:`, `file:` and everything else is rejected.
/// * Scheme and host are lower-cased, a trailing host dot and a default
///   port (`:80`/`:443`) are dropped, an empty path becomes `/`, and any
///   embedded credentials are stripped — so two spellings of the same
///   address normalize identically and duplicate detection is exact.
pub fn normalize_url(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("URL không được để trống.".to_string());
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("URL không được chứa khoảng trắng.".to_string());
    }
    // Protocol-relative input.
    if let Some(rest) = trimmed.strip_prefix("//") {
        return normalize_hierarchical("https", rest);
    }
    if let Some((scheme, rest)) = split_scheme(trimmed) {
        match scheme.as_str() {
            "http" | "https" | "shadow" => {
                let rest = rest.trim_start_matches('/');
                if rest.is_empty() {
                    return Err("URL thiếu địa chỉ sau scheme.".to_string());
                }
                return normalize_hierarchical(&scheme, rest);
            }
            "about" => {
                let page = rest.trim_start_matches('/');
                if page.is_empty()
                    || !page
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '#'))
                {
                    return Err("URL about: không hợp lệ.".to_string());
                }
                return Ok(format!("about:{}", page.to_ascii_lowercase()));
            }
            other => {
                return Err(format!(
                    "Scheme \"{other}:\" không được phép cho shortcut, chỉ dùng http, https, shadow hoặc about."
                ));
            }
        }
    }
    // No scheme: bare host[/path]. It must actually look like a host so a
    // stray search term does not become a broken tile.
    let authority = trimmed.split(['/', '?', '#']).next().unwrap_or(trimmed);
    let Some(scheme) = bare_host_scheme(authority) else {
        return Err(
            "URL không hợp lệ, hãy nhập dạng example.com hoặc https://example.com/.".to_string(),
        );
    };
    normalize_hierarchical(scheme, trimmed)
}

/// Split `scheme:rest` when the part before the first `:` really is a scheme
/// and not a `host:port` authority (`example.com:8080`, `localhost:3000`,
/// `nas:8080` are hosts, not schemes).
fn split_scheme(input: &str) -> Option<(String, &str)> {
    let (candidate, rest) = input.split_once(':')?;
    let mut chars = candidate.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let lower = candidate.to_ascii_lowercase();
    // host:port — a dotted/localhost candidate, or a purely numeric tail
    // (optionally followed by a path), is an authority, not a scheme.
    let tail_authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let numeric_port =
        !tail_authority.is_empty() && tail_authority.chars().all(|c| c.is_ascii_digit());
    if candidate.contains('.') || lower == "localhost" || numeric_port {
        return None;
    }
    Some((lower, rest))
}

/// Which scheme a scheme-less authority gets, or `None` if it is not a
/// plausible host at all.
fn bare_host_scheme(authority: &str) -> Option<&'static str> {
    let (host, port) = split_host_port(authority).ok()?;
    if let Some(port) = port {
        if !(1..=65535).contains(&port) {
            return None;
        }
    }
    let host_l = host.trim_end_matches('.').to_ascii_lowercase();
    if host_l == "localhost" || host_l.ends_with(".localhost") {
        return Some("http");
    }
    if let Some(octets) = parse_ipv4(&host_l) {
        return Some(if is_private_ipv4(octets) {
            "http"
        } else {
            "https"
        });
    }
    if host_l.starts_with('[') {
        // IPv6 literal (brackets kept by split_host_port validation).
        return Some(if host_l == "[::1]" { "http" } else { "https" });
    }
    if !valid_host_labels(&host_l) {
        return None;
    }
    if !host_l.contains('.') {
        // Single label: only a LAN host when a port pins it down
        // ("nas:8080"); a bare word is a search term, not a shortcut.
        return port.map(|_| "http");
    }
    let tld = host_l.rsplit('.').next().unwrap_or("");
    if matches!(
        tld,
        "local" | "lan" | "home" | "internal" | "intranet" | "corp"
    ) {
        return Some("http");
    }
    if tld.len() < 2 || !tld.chars().all(|c| c.is_alphabetic()) {
        return None;
    }
    Some("https")
}

/// Canonicalize `scheme://authority[/path][?query][#fragment]`, where
/// `rest` is everything after the scheme (slashes already stripped).
fn normalize_hierarchical(scheme: &str, rest: &str) -> Result<String, String> {
    // Strip credentials before anything is stored or compared.
    let stripped = strip_url_userinfo(&format!("{scheme}://{rest}"));
    let rest = stripped
        .strip_prefix(&format!("{scheme}://"))
        .unwrap_or(&stripped);
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    if authority.is_empty() {
        return Err("URL thiếu tên miền.".to_string());
    }
    let (host, port) = split_host_port(authority)?;
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if scheme == "shadow" {
        // Internal pages: shadow://home, shadow://settings, …
        if !valid_host_labels(&host) {
            return Err("URL shadow:// không hợp lệ.".to_string());
        }
    } else {
        validate_web_host(&host)?;
    }
    let port = match (scheme, port) {
        ("http", Some(80)) | ("https", Some(443)) => None,
        (_, port) => port,
    };
    let mut out = format!("{scheme}://{host}");
    if let Some(port) = port {
        out.push_str(&format!(":{port}"));
    }
    if tail.is_empty() {
        // Internal pages keep their canonical slash-less form
        // (`shadow://home`, not `shadow://home/`).
        if scheme != "shadow" {
            out.push('/');
        }
    } else if tail.starts_with(['?', '#']) {
        out.push('/');
        out.push_str(tail);
    } else {
        out.push_str(tail);
    }
    Ok(out)
}

/// Split an authority into host (brackets kept for IPv6) and optional port,
/// validating the port's shape and range.
fn split_host_port(authority: &str) -> Result<(&str, Option<u32>), String> {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((addr, tail)) = rest.split_once(']') else {
            return Err("URL không hợp lệ: thiếu dấu ] cho địa chỉ IPv6.".to_string());
        };
        if !addr.contains(':')
            || !addr
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
        {
            return Err("Địa chỉ IPv6 trong URL không hợp lệ.".to_string());
        }
        let host = &authority[..addr.len() + 2];
        if tail.is_empty() {
            return Ok((host, None));
        }
        let Some(port) = tail.strip_prefix(':') else {
            return Err("URL không hợp lệ sau địa chỉ IPv6.".to_string());
        };
        return Ok((host, Some(parse_port(port)?)));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => {
            if host.contains(':') {
                return Err("URL không hợp lệ: địa chỉ IPv6 phải nằm trong [ ].".to_string());
            }
            Ok((host, Some(parse_port(port)?)))
        }
        None => Ok((authority, None)),
    }
}

fn parse_port(port: &str) -> Result<u32, String> {
    let value: u32 = port
        .parse()
        .map_err(|_| "Cổng (port) trong URL không hợp lệ.".to_string())?;
    if !(1..=65535).contains(&value) {
        return Err("Cổng (port) trong URL phải từ 1 đến 65535.".to_string());
    }
    Ok(value)
}

fn validate_web_host(host: &str) -> Result<(), String> {
    if host.is_empty() {
        return Err("URL thiếu tên miền.".to_string());
    }
    if host.starts_with('[') {
        return Ok(()); // IPv6 shape already checked in split_host_port.
    }
    // Dotted all-numeric input must be a real IPv4 address.
    if host.chars().all(|c| c.is_ascii_digit() || c == '.') {
        if parse_ipv4(host).is_none() {
            return Err("Địa chỉ IP trong URL không hợp lệ.".to_string());
        }
        return Ok(());
    }
    if !valid_host_labels(host) {
        return Err("Tên miền trong URL không hợp lệ.".to_string());
    }
    Ok(())
}

fn valid_host_labels(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('.')
        && !host.contains("..")
        && host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_alphanumeric() || c == '-')
        })
}

fn parse_ipv4(host: &str) -> Option<[u8; 4]> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut octets = [0u8; 4];
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || part.len() > 3 {
            return None;
        }
        octets[i] = part.parse().ok()?;
    }
    Some(octets)
}

fn is_private_ipv4(o: [u8; 4]) -> bool {
    o[0] == 127
        || o[0] == 10
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 169 && o[1] == 254)
        || o == [0, 0, 0, 0]
}

/// Human label for a normalized URL: its host without a leading `www.`
/// (`shadow://home` → `home`, `about:blank` → `blank`).
fn host_label(url: &str) -> Option<String> {
    if let Some(host) = host_of(url) {
        let host = host.strip_prefix("www.").unwrap_or(&host);
        return Some(host.to_string());
    }
    if let Some(rest) = url.strip_prefix("shadow://") {
        let page = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        if !page.is_empty() {
            return Some(page.to_string());
        }
    }
    if let Some(page) = url.strip_prefix("about:") {
        if !page.is_empty() {
            return Some(page.to_string());
        }
    }
    None
}

/// Deterministic, collision-free id derived from the URL
/// (`shortcut-example-com`, then `-2`, `-3`, … if taken).
fn unique_id(list: &[HomeShortcut], url: &str) -> String {
    let slug: String = url
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    // Drop the scheme part ("https-example-com" -> "example-com") and keep
    // ids short; uniqueness is guaranteed by the suffix loop below.
    let slug = slug
        .strip_prefix("https-")
        .or_else(|| slug.strip_prefix("http-"))
        .unwrap_or(slug);
    let mut base = String::from("shortcut-");
    for part in slug.split('-').filter(|p| !p.is_empty()) {
        if base.len() > "shortcut-".len() {
            if base.len() + 1 + part.len() > 48 {
                break;
            }
            base.push('-');
        }
        base.push_str(part);
    }
    if base == "shortcut-" {
        base.push_str("tile");
    }
    if !list.iter().any(|s| s.id == base) {
        return base;
    }
    for n in 2.. {
        let candidate = format!("{base}-{n}");
        if !list.iter().any(|s| s.id == candidate) {
            return candidate;
        }
    }
    unreachable!("suffix search always finds a free id")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "shadow-home-shortcuts-test-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_are_the_six_shipped_tiles() {
        let defaults = default_shortcuts();
        assert_eq!(defaults.len(), 6);
        let got: Vec<(&str, &str, &str)> = defaults
            .iter()
            .map(|s| (s.id.as_str(), s.name.as_str(), s.url.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                (
                    "default-wikipedia",
                    "Wikipedia",
                    "https://en.wikipedia.org/wiki/Rust_(programming_language)"
                ),
                ("default-docs-rs", "docs.rs", "https://docs.rs/"),
                (
                    "default-hacker-news",
                    "Hacker News",
                    "https://news.ycombinator.com/"
                ),
                ("default-example", "Example", "https://example.org/"),
                (
                    "default-duckduckgo",
                    "DuckDuckGo",
                    "https://duckduckgo.com/"
                ),
                ("default-youtube", "YouTube", "https://www.youtube.com/"),
            ]
        );
        // Every default is already normalized and unique.
        for s in &defaults {
            assert_eq!(normalize_url(&s.url).unwrap(), s.url);
        }
    }

    #[test]
    fn normalize_adds_scheme_and_canonicalizes() {
        assert_eq!(
            normalize_url("example.com").unwrap(),
            "https://example.com/"
        );
        assert_eq!(
            normalize_url("  docs.rs/serde  ").unwrap(),
            "https://docs.rs/serde"
        );
        assert_eq!(
            normalize_url("//example.com/x").unwrap(),
            "https://example.com/x"
        );
        assert_eq!(
            normalize_url("HTTPS://Example.COM.:443").unwrap(),
            "https://example.com/"
        );
        assert_eq!(
            normalize_url("http://example.com:80/a?b=1#c").unwrap(),
            "http://example.com/a?b=1#c"
        );
        assert_eq!(
            normalize_url("https://example.com:8443").unwrap(),
            "https://example.com:8443/"
        );
        assert_eq!(
            normalize_url("https:example.com").unwrap(),
            "https://example.com/"
        );
        assert_eq!(normalize_url("shadow://home").unwrap(), "shadow://home");
        assert_eq!(
            normalize_url("shadow:settings").unwrap(),
            "shadow://settings"
        );
        assert_eq!(normalize_url("about:blank").unwrap(), "about:blank");
        // Credentials never survive into a stored shortcut.
        assert_eq!(
            normalize_url("https://user:pass@example.com/x").unwrap(),
            "https://example.com/x"
        );
    }

    #[test]
    fn normalize_uses_http_for_local_hosts() {
        assert_eq!(
            normalize_url("localhost:3000").unwrap(),
            "http://localhost:3000/"
        );
        assert_eq!(normalize_url("192.168.1.1").unwrap(), "http://192.168.1.1/");
        assert_eq!(normalize_url("nas:8080").unwrap(), "http://nas:8080/");
        assert_eq!(
            normalize_url("printer.local").unwrap(),
            "http://printer.local/"
        );
        assert_eq!(normalize_url("[::1]:8080").unwrap(), "http://[::1]:8080/");
        // Public hosts still get https.
        assert_eq!(normalize_url("8.8.8.8").unwrap(), "https://8.8.8.8/");
        assert_eq!(
            normalize_url("example.com:8080").unwrap(),
            "https://example.com:8080/"
        );
    }

    #[test]
    fn normalize_rejects_dangerous_and_invalid_input() {
        for input in [
            "",
            "   ",
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "file:///etc/passwd",
            "vbscript:msgbox",
            "ftp://example.com/",
            "hello world",
            "rust",
            "example.com:99999",
            "example.com:abc",
            "256.256.256.256",
            "https://",
            "https://exa mple.com/",
            "about:",
        ] {
            assert!(normalize_url(input).is_err(), "{input:?} must be rejected");
        }
        // The blocked-scheme error names the scheme.
        let err = normalize_url("javascript:alert(1)").unwrap_err();
        assert!(err.contains("javascript"), "{err}");
    }

    #[test]
    fn add_update_remove_roundtrip() {
        let mut list = default_shortcuts();
        let added = add(&mut list, "  Rust   Blog ", "blog.rust-lang.org").unwrap();
        assert_eq!(added.name, "Rust Blog");
        assert_eq!(added.url, "https://blog.rust-lang.org/");
        assert_eq!(list.len(), 7);
        assert_eq!(list.last(), Some(&added));

        // Blank name falls back to the host (www. stripped).
        let added2 = add(&mut list, "   ", "https://www.rust-lang.org/tools").unwrap();
        assert_eq!(added2.name, "rust-lang.org");
        assert_ne!(added.id, added2.id);

        update(
            &mut list,
            &added.id,
            "Blog",
            "https://blog.rust-lang.org/2026",
        )
        .unwrap();
        let updated = list.iter().find(|s| s.id == added.id).unwrap();
        assert_eq!(updated.name, "Blog");
        assert_eq!(updated.url, "https://blog.rust-lang.org/2026");
        // Position is kept.
        assert_eq!(list[6].id, added.id);

        assert!(remove(&mut list, &added.id));
        assert!(!remove(&mut list, &added.id));
        assert!(!remove(&mut list, "no-such-id"));
        assert_eq!(list.len(), 7);
    }

    #[test]
    fn duplicates_are_detected_after_normalization() {
        let mut list = default_shortcuts();
        // Same address, different spelling: no scheme, no trailing slash,
        // different case, default port.
        for url in [
            "docs.rs",
            "https://docs.rs",
            "HTTPS://DOCS.RS:443/",
            "https://user:pass@docs.rs/",
        ] {
            let err = add(&mut list, "Docs again", url).unwrap_err();
            assert!(err.contains("docs.rs"), "{url}: {err}");
        }
        assert_eq!(list.len(), 6);

        // Updating one tile onto another tile's URL is also a duplicate…
        let wiki = list[0].id.clone();
        assert!(update(&mut list, &wiki, "Wiki", "docs.rs").is_err());
        // …but keeping its own URL while renaming is fine.
        let own = list[0].url.clone();
        update(&mut list, &wiki, "Wiki", &own).unwrap();
        assert_eq!(list[0].name, "Wiki");
        // Unknown id is an error, not a silent no-op.
        assert!(update(&mut list, "nope", "X", "example.com").is_err());
    }

    #[test]
    fn add_enforces_limit_and_name_rules() {
        let mut list = Vec::new();
        for i in 0..MAX_HOME_SHORTCUTS {
            add(
                &mut list,
                &format!("Site {i}"),
                &format!("site{i}.example.com"),
            )
            .unwrap();
        }
        let err = add(&mut list, "One more", "extra.example.com").unwrap_err();
        assert!(err.contains("20"), "{err}");
        assert_eq!(list.len(), MAX_HOME_SHORTCUTS);

        let mut list = Vec::new();
        let long = "x".repeat(MAX_HOME_SHORTCUT_NAME_CHARS + 1);
        assert!(add(&mut list, &long, "example.com").is_err());
        assert!(list.is_empty());
    }

    #[test]
    fn initial_letter_fallbacks() {
        assert_eq!(
            initial_letter("Wikipedia", "https://en.wikipedia.org/"),
            "W"
        );
        assert_eq!(initial_letter("docs.rs", "https://docs.rs/"), "D");
        assert_eq!(
            initial_letter("  hacker news", "https://news.ycombinator.com/"),
            "H"
        );
        assert_eq!(initial_letter("", "https://www.youtube.com/"), "Y");
        assert_eq!(initial_letter("🚀 Rocket", "https://example.com/"), "R");
        assert_eq!(initial_letter("Đà Nẵng", "https://example.com/"), "Đ");
        assert_eq!(initial_letter("", "shadow://home"), "H");
        assert_eq!(initial_letter("", ""), "?");
    }

    #[test]
    fn save_load_roundtrip_and_parent_creation() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("nested/deeper/home-shortcuts.json");

        // Missing file (and missing parents) → defaults.
        assert_eq!(load(&path), default_shortcuts());

        let mut list = default_shortcuts();
        remove(&mut list, "default-example");
        add(&mut list, "Rust", "rust-lang.org").unwrap();
        save(&path, &list).unwrap();
        assert_eq!(load(&path), list);

        // The on-disk format is the versioned envelope.
        let raw = fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["items"].as_array().unwrap().len(), list.len());

        // No temp file is left behind by the atomic write.
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        // The store wrapper agrees with the free functions.
        let store = HomeShortcutStore::new(&path);
        assert_eq!(store.path(), path.as_path());
        assert_eq!(store.load(), list);
        store.save(&default_shortcuts()).unwrap();
        assert_eq!(store.load(), default_shortcuts());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_everything_stays_empty_after_reload() {
        let dir = temp_dir("empty");
        let path = dir.join("home-shortcuts.json");

        let mut list = default_shortcuts();
        for id in list.iter().map(|s| s.id.clone()).collect::<Vec<_>>() {
            assert!(remove(&mut list, &id));
        }
        assert!(list.is_empty());
        save(&path, &list).unwrap();
        // A valid empty list is the user's choice, not "never customized".
        assert_eq!(load(&path), Vec::<HomeShortcut>::new());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_files_fall_back_to_defaults() {
        let dir = temp_dir("corrupt");
        let path = dir.join("home-shortcuts.json");
        for raw in [
            "",
            "   \n",
            "not json at all",
            "{\"version\":1,\"items\":[",    // truncated
            "{\"version\":99,\"items\":[]}", // unknown version
            "{\"items\":[]}",                // missing version
            "[]",                            // not the versioned envelope
            "{\"version\":1,\"items\":{}}",  // items not a list
        ] {
            fs::write(&path, raw).unwrap();
            assert_eq!(load(&path), default_shortcuts(), "input: {raw:?}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_sanitizes_hand_edited_files() {
        let dir = temp_dir("sanitize");
        let path = dir.join("home-shortcuts.json");
        fs::write(
            &path,
            r#"{"version":1,"items":[
                {"id":"a","name":"  Spaced   Name ","url":"example.com"},
                {"id":"a","name":"","url":"https://www.rust-lang.org/"},
                {"id":"","name":"Dupe","url":"https://example.com/"},
                {"id":"bad","name":"Bad","url":"javascript:alert(1)"}
            ]}"#,
        )
        .unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.len(), 2, "{loaded:?}");
        assert_eq!(loaded[0].name, "Spaced Name");
        assert_eq!(loaded[0].url, "https://example.com/");
        assert_eq!(loaded[1].name, "rust-lang.org");
        assert_ne!(loaded[0].id, loaded[1].id);
        assert!(!loaded[1].id.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
