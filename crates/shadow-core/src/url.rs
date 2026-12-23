//! Turning what the user typed into a URL (or a search) and pulling hosts out
//! of URLs without a heavyweight URL parser dependency.
//!
//! Omnibox rules mirror Chrome's: text that cannot be a host (spaces, a
//! single word, an email address, an invalid IP/port/TLD, a leading `?`)
//! becomes a search; plausible hosts navigate, with plain http for
//! loopback/private/LAN addresses and https for public hosts.

/// Storage settings key holding the chosen search-engine id
/// (`google` / `duckduckgo` / `bing`, see [`SearchEngine`]). The
/// Settings/Customize UI writes it; the omnibox and home search read
/// it. Absent/unknown value = [`SearchEngine::default`] (Google).
pub const SEARCH_ENGINE_SETTING_KEY: &str = "ui.search_engine";

/// Default search template (Google, PhiShadow 22/12/2026); `%s` is
/// replaced with the percent-encoded query.
pub const DEFAULT_SEARCH_TEMPLATE: &str = "https://www.google.com/search?q=%s";

/// A built-in search engine the omnibox can send keyword input to.
/// The persisted choice lives under [`SEARCH_ENGINE_SETTING_KEY`] in
/// the profile settings KV, so it survives restarts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SearchEngine {
    #[default]
    Google,
    DuckDuckGo,
    Bing,
}

impl SearchEngine {
    /// All engines offered in Settings, default first.
    pub const ALL: [SearchEngine; 3] = [
        SearchEngine::Google,
        SearchEngine::DuckDuckGo,
        SearchEngine::Bing,
    ];

    /// Persisted id stored under [`SEARCH_ENGINE_SETTING_KEY`].
    pub fn id(self) -> &'static str {
        match self {
            SearchEngine::Google => "google",
            SearchEngine::DuckDuckGo => "duckduckgo",
            SearchEngine::Bing => "bing",
        }
    }

    /// Human label for Settings and the omnibox search row
    /// (`Tìm Google: …`).
    pub fn label(self) -> &'static str {
        match self {
            SearchEngine::Google => "Google",
            SearchEngine::DuckDuckGo => "DuckDuckGo",
            SearchEngine::Bing => "Bing",
        }
    }

    /// Search URL template; `%s` is replaced with the encoded query.
    pub fn template(self) -> &'static str {
        match self {
            SearchEngine::Google => DEFAULT_SEARCH_TEMPLATE,
            SearchEngine::DuckDuckGo => "https://duckduckgo.com/?q=%s",
            SearchEngine::Bing => "https://www.bing.com/search?q=%s",
        }
    }

    /// Parse a persisted id; unknown/absent falls back to Google so a
    /// stale setting can never break searching.
    pub fn from_id(id: Option<&str>) -> SearchEngine {
        match id.map(str::trim) {
            Some("duckduckgo") => SearchEngine::DuckDuckGo,
            Some("bing") => SearchEngine::Bing,
            _ => SearchEngine::Google,
        }
    }

    /// Full search URL for `query` on this engine.
    pub fn search_url(self, query: &str) -> String {
        search_url_with(self.template(), query)
    }
}

/// How the omnibox interpreted the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OmniboxKind {
    /// Navigates to the returned URL.
    Url,
    /// Internal page (`shadow://…`, `about:blank`).
    Internal,
    /// Not a URL: the returned URL is a search for the typed text.
    Search,
}

/// Normalize address-bar input into a navigable URL (Google search
/// by default; see [`SearchEngine`] for the persisted choice).
pub fn normalize_user_input(input: &str) -> String {
    normalize_user_input_with_search(input, DEFAULT_SEARCH_TEMPLATE)
}

/// Like [`normalize_user_input`] with a custom search template containing
/// `%s` (or `{query}`). A template without a placeholder falls back to the
/// default so a bad setting can never swallow the query.
pub fn normalize_user_input_with_search(input: &str, search_template: &str) -> String {
    classify_user_input(input, search_template).1
}

/// Classify omnibox input and produce the URL to navigate to.
pub fn classify_user_input(input: &str, search_template: &str) -> (OmniboxKind, String) {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return (OmniboxKind::Internal, "shadow://home".to_string());
    }
    // Chrome: a leading '?' forces a search.
    if let Some(query) = trimmed.strip_prefix('?') {
        let query = query.trim();
        if !query.is_empty() {
            return (OmniboxKind::Search, search_url_with(search_template, query));
        }
    }
    // Pasted/typed javascript: must never execute from the omnibox.
    if trimmed.to_ascii_lowercase().starts_with("javascript:") {
        return (
            OmniboxKind::Search,
            search_url_with(search_template, trimmed),
        );
    }
    // Fix-up missing slashes for hierarchical schemes, like Chrome:
    // "https:example.com" / "https:/example.com" -> "https://example.com".
    if let Some(fixed) = fix_scheme_slashes(trimmed) {
        return (kind_of(&fixed), fixed);
    }
    if has_explicit_scheme(trimmed) {
        // "shadow:home" is shorthand for the internal page.
        if let Some(rest) = trimmed.to_ascii_lowercase().strip_prefix("shadow:") {
            if !rest.starts_with("//") {
                return (OmniboxKind::Internal, format!("shadow://{rest}"));
            }
        }
        return (kind_of(trimmed), trimmed.to_string());
    }
    if trimmed.chars().any(|c| c.is_whitespace()) {
        return (
            OmniboxKind::Search,
            search_url_with(search_template, trimmed),
        );
    }
    // Protocol-relative input.
    if let Some(rest) = trimmed.strip_prefix("//") {
        if looks_like_host(rest) {
            return (OmniboxKind::Url, format!("https://{rest}"));
        }
        return (
            OmniboxKind::Search,
            search_url_with(search_template, trimmed),
        );
    }
    match host_scheme(trimmed) {
        Some(scheme) => (OmniboxKind::Url, format!("{scheme}://{trimmed}")),
        None => (
            OmniboxKind::Search,
            search_url_with(search_template, trimmed),
        ),
    }
}

fn kind_of(url: &str) -> OmniboxKind {
    if is_internal_url(url) {
        OmniboxKind::Internal
    } else {
        OmniboxKind::Url
    }
}

fn fix_scheme_slashes(input: &str) -> Option<String> {
    let (scheme, rest) = input.split_once(':')?;
    let scheme_l = scheme.to_ascii_lowercase();
    if !matches!(scheme_l.as_str(), "http" | "https" | "ftp" | "ws" | "wss") {
        return None;
    }
    if rest.starts_with("//") {
        return None; // already well-formed; handled by explicit-scheme path
    }
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() || rest.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    Some(format!("{scheme_l}://{rest}"))
}

/// True when bare input (no scheme) should navigate instead of searching.
pub fn looks_like_url(input: &str) -> bool {
    classify_user_input(input, DEFAULT_SEARCH_TEMPLATE).0 != OmniboxKind::Search
}

fn looks_like_host(authority_and_path: &str) -> bool {
    host_scheme(authority_and_path).is_some()
}

/// Decide the scheme for scheme-less input, or `None` when it is not a host.
fn host_scheme(input: &str) -> Option<&'static str> {
    let authority = input.split(['/', '?', '#']).next().unwrap_or(input);
    if authority.is_empty() || authority.contains('@') {
        // "user@example.com" is an email address to Chrome, not a URL.
        return None;
    }
    // IPv6 literal, optionally with port: [::1], [2001:db8::1]:8443
    if let Some(rest) = authority.strip_prefix('[') {
        let (addr, tail) = rest.split_once(']')?;
        if !addr.contains(':')
            || !addr
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
        {
            return None;
        }
        if !tail.is_empty() {
            let port = tail.strip_prefix(':')?;
            if !valid_port(port) {
                return None;
            }
        }
        return Some(
            if addr == "::1" || addr.to_ascii_lowercase().starts_with("fe80") {
                "http"
            } else {
                "https"
            },
        );
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
            if !valid_port(p) {
                return None;
            }
            (h, Some(p))
        }
        Some(_) => return None, // colon with a non-numeric port: not a host
        None => (authority, None),
    };
    let host_l = host.trim_end_matches('.').to_ascii_lowercase();
    if host_l.is_empty() || host_l.starts_with('.') || host_l.contains("..") || host_l.contains('_')
    {
        return None;
    }
    if host_l == "localhost" || host_l.ends_with(".localhost") {
        return Some("http");
    }
    // Dotted all-numeric input must be a real IPv4 address, otherwise it is
    // a search ("256.1.1.1", "3.14"). Private/loopback/link-local use http
    // so LAN devices (routers, NAS) actually answer.
    if host_l.chars().all(|c| c.is_ascii_digit() || c == '.') {
        let octets = parse_ipv4(&host_l)?;
        return Some(if is_private_ipv4(octets) {
            "http"
        } else {
            "https"
        });
    }
    if !host_l.contains('.') {
        // Single label: a search word, unless a port makes it a LAN host
        // ("nas:8080", "router:80" navigate in Chrome).
        return port.map(|_| "http");
    }
    let labels: Vec<&str> = host_l.split('.').collect();
    if labels.iter().any(|l| {
        l.is_empty()
            || l.starts_with('-')
            || l.ends_with('-')
            || !l.chars().all(|c| c.is_alphanumeric() || c == '-')
    }) {
        return None;
    }
    let tld = labels[labels.len() - 1];
    let intranet = matches!(
        tld,
        "local" | "lan" | "home" | "internal" | "intranet" | "corp"
    );
    if intranet {
        return Some("http");
    }
    // Unknown/one-letter/numeric TLDs are searches in Chrome ("example.c",
    // "example.123"); real TLDs are alphabetic with at least two letters.
    if tld.len() < 2 || !tld.chars().all(|c| c.is_alphabetic()) {
        return None;
    }
    Some("https")
}

fn valid_port(port: &str) -> bool {
    port.parse::<u32>()
        .map(|p| (1..=65535).contains(&p))
        .unwrap_or(false)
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

pub fn search_url(query: &str) -> String {
    search_url_with(DEFAULT_SEARCH_TEMPLATE, query)
}

pub fn search_url_with(template: &str, query: &str) -> String {
    let encoded = percent_encode(query);
    if template.contains("%s") {
        template.replacen("%s", &encoded, 1)
    } else if template.contains("{query}") {
        template.replacen("{query}", &encoded, 1)
    } else {
        format!("https://www.google.com/search?q={encoded}")
    }
}

pub fn has_explicit_scheme(input: &str) -> bool {
    let Some(pos) = input.find(':') else {
        return false;
    };
    if pos == 0 {
        return false;
    }
    let scheme = &input[..pos];
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return false;
    }
    let lower = scheme.to_ascii_lowercase();
    let rest = &input[pos + 1..];
    // Hierarchical schemes require "scheme://". This also prevents
    // "example.com:8080/path" or "localhost:3000" from looking like a scheme.
    if rest.starts_with("//") {
        return matches!(
            lower.as_str(),
            "http" | "https" | "file" | "ftp" | "shadow" | "view-source" | "chrome" | "ws" | "wss"
        );
    }
    // Non-hierarchical schemes we can hand to an engine or the internal UI.
    matches!(
        lower.as_str(),
        "data" | "about" | "javascript" | "blob" | "shadow" | "file"
    )
}

pub fn is_internal_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("shadow://") || lower == "about:blank" || lower.starts_with("about:srcdoc")
}

pub fn is_web_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Remove the userinfo (`user:password@`) from a hierarchical URL.
///
/// This is the form that may be **stored or displayed**: history,
/// bookmarks, password origins, downloads and session tabs must never
/// persist or show a password embedded in a URL
/// (`https://user:pass@host/` -> `https://host/`). Navigation itself
/// is unaffected — callers strip only at the storage/display boundary,
/// so a URL the user deliberately navigates to keeps working for that
/// one load.
///
/// Only the authority component is touched: `@` in the path, query or
/// fragment (`https://host/@user`, `?email=a@b`) is preserved, as are
/// the scheme's original case, host, port and everything after the
/// authority. URLs without an authority (`about:blank`, `data:…`,
/// bare text) are returned unchanged.
pub fn strip_url_userinfo(url: &str) -> String {
    // Locate the authority: after "scheme://" or a protocol-relative
    // "//". Anything else has no userinfo component to strip.
    let authority_start = if let Some(pos) = url.find("://") {
        // The scheme must look like a scheme, so "a b://x" or a path
        // that merely contains "://" is left alone.
        let scheme = &url[..pos];
        let mut chars = scheme.chars();
        let valid_scheme = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if !valid_scheme {
            return url.to_string();
        }
        pos + 3
    } else if url.starts_with("//") {
        2
    } else {
        return url.to_string();
    };
    let rest = &url[authority_start..];
    // Authority ends at the first path/query/fragment delimiter.
    // '\\' counts too: engines treat it as '/' for special schemes,
    // so "https://u:p@host\path" must not smuggle the password past.
    let authority_end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    // Userinfo ends at the LAST '@' in the authority (a password may
    // itself contain an encoded or even raw '@' in sloppy URLs; the
    // host is whatever follows the final one).
    let Some(at) = authority.rfind('@') else {
        return url.to_string();
    };
    let mut out = String::with_capacity(url.len() - (at + 1));
    out.push_str(&url[..authority_start]);
    out.push_str(&authority[at + 1..]);
    out.push_str(&rest[authority_end..]);
    out
}

/// Extract a lower-cased hostname from `http(s)` URLs. Returns `None` for
/// non-web or malformed URLs.
pub fn host_of(url: &str) -> Option<String> {
    if !is_web_url(url) {
        return None;
    }
    let after_scheme = match url.find("://") {
        Some(i) => &url[i + 3..],
        None => return None,
    };
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = match authority.rsplit_once('@') {
        Some((_, h)) => h,
        None => authority,
    };
    let host = if host_port.starts_with('[') {
        // IPv6 literal, keep brackets out.
        let end = host_port.find(']')?;
        &host_port[1..end]
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

pub fn is_loopback_host(host: &str) -> bool {
    host == "localhost" || host.ends_with(".localhost") || host == "::1" || is_ipv4_loopback(host)
}

fn is_ipv4_loopback(host: &str) -> bool {
    let mut parts = host.split('.');
    let first = parts.next();
    if first != Some("127") {
        return false;
    }
    let rest: Vec<&str> = parts.collect();
    rest.len() == 3
        && rest.iter().all(|p| {
            !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) && p.parse::<u8>().is_ok()
        })
}

pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_is_home() {
        assert_eq!(normalize_user_input("   "), "shadow://home");
    }

    #[test]
    fn explicit_schemes_pass_through() {
        assert_eq!(
            normalize_user_input("https://example.com/a"),
            "https://example.com/a"
        );
        assert_eq!(normalize_user_input("about:blank"), "about:blank");
        assert_eq!(normalize_user_input("shadow://home"), "shadow://home");
        assert_eq!(
            normalize_user_input("data:text/html,<h1>hi</h1>"),
            "data:text/html,<h1>hi</h1>"
        );
    }

    #[test]
    fn bare_hosts_become_urls() {
        assert_eq!(normalize_user_input("example.com"), "https://example.com");
        assert_eq!(
            normalize_user_input("docs.rs/serde"),
            "https://docs.rs/serde"
        );
        assert_eq!(
            normalize_user_input("127.0.0.1:8765/light"),
            "http://127.0.0.1:8765/light"
        );
        assert_eq!(
            normalize_user_input("localhost:3000"),
            "http://localhost:3000"
        );
        assert_eq!(
            normalize_user_input("example.com:8443/x"),
            "https://example.com:8443/x"
        );
        assert_eq!(
            normalize_user_input("example.com:8080"),
            "https://example.com:8080"
        );
    }

    #[test]
    fn non_urls_become_search() {
        assert_eq!(
            normalize_user_input("trình duyệt lai"),
            "https://www.google.com/search?q=tr%C3%ACnh%20duy%E1%BB%87t%20lai"
        );
        assert_eq!(
            normalize_user_input("rust"),
            "https://www.google.com/search?q=rust"
        );
    }

    #[test]
    fn host_extraction() {
        assert_eq!(
            host_of("https://Example.COM:8443/x?y=1").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            host_of("http://user:pw@localhost:8765/").as_deref(),
            Some("localhost")
        );
        assert_eq!(host_of("https://[::1]:8080/").as_deref(), Some("::1"));
        assert_eq!(host_of("shadow://home"), None);
        assert_eq!(host_of("not a url"), None);
    }

    #[test]
    fn chrome_omnibox_search_cases() {
        for input in [
            "rust",
            "hello world",
            "user@example.com",
            "256.256.256.256",
            "3.14",
            "example.c",
            "example.123",
            "example.com:99999",
            "example.com:abc",
            ".example.com",
            "my_host.example.com",
            "?example.com",
            "javascript:alert(1)",
        ] {
            let (kind, url) = classify_user_input(input, DEFAULT_SEARCH_TEMPLATE);
            assert_eq!(kind, OmniboxKind::Search, "{input} -> {url}");
            assert!(
                url.starts_with("https://www.google.com/search?q="),
                "{input} -> {url}"
            );
        }
        // Leading '?' searches for the rest, without the '?'.
        assert_eq!(
            normalize_user_input("?rust lang"),
            "https://www.google.com/search?q=rust%20lang"
        );
    }

    #[test]
    fn chrome_omnibox_url_cases() {
        assert_eq!(normalize_user_input("192.168.1.1"), "http://192.168.1.1");
        assert_eq!(
            normalize_user_input("10.0.0.5:8080/admin"),
            "http://10.0.0.5:8080/admin"
        );
        assert_eq!(normalize_user_input("8.8.8.8"), "https://8.8.8.8");
        assert_eq!(normalize_user_input("nas:8080"), "http://nas:8080");
        assert_eq!(
            normalize_user_input("printer.local"),
            "http://printer.local"
        );
        assert_eq!(normalize_user_input("example.com."), "https://example.com.");
        assert_eq!(
            normalize_user_input("//example.com/x"),
            "https://example.com/x"
        );
        assert_eq!(normalize_user_input("[::1]:8080"), "http://[::1]:8080");
        assert_eq!(
            normalize_user_input("[2001:db8::1]"),
            "https://[2001:db8::1]"
        );
        assert_eq!(
            normalize_user_input("https:example.com"),
            "https://example.com"
        );
        assert_eq!(
            normalize_user_input("https:/example.com"),
            "https://example.com"
        );
        assert_eq!(normalize_user_input("shadow:home"), "shadow://home");
        assert!(looks_like_url("example.com"));
        assert!(!looks_like_url("just some words"));
    }

    #[test]
    fn custom_search_template() {
        assert_eq!(
            normalize_user_input_with_search("a b", "https://search.example/?q=%s"),
            "https://search.example/?q=a%20b"
        );
        assert_eq!(
            normalize_user_input_with_search("a b", "https://search.example/?q={query}"),
            "https://search.example/?q=a%20b"
        );
        // Broken template falls back instead of swallowing the query.
        assert_eq!(
            normalize_user_input_with_search("a b", "https://search.example/"),
            "https://www.google.com/search?q=a%20b"
        );
        // URLs are unaffected by the template.
        assert_eq!(
            normalize_user_input_with_search("example.com", "https://search.example/?q=%s"),
            "https://example.com"
        );
    }

    #[test]
    fn strip_userinfo_for_storage_and_display() {
        // The password (and username) never survive.
        assert_eq!(
            strip_url_userinfo("https://user:pass@example.com/path?q=1#frag"),
            "https://example.com/path?q=1#frag"
        );
        assert_eq!(
            strip_url_userinfo("http://user@example.com/"),
            "http://example.com/"
        );
        assert_eq!(
            strip_url_userinfo("https://:pass@example.com:8443/"),
            "https://example.com:8443/"
        );
        assert_eq!(
            strip_url_userinfo("https://@example.com/"),
            "https://example.com/"
        );
        // Last '@' wins; IPv6 host + port preserved.
        assert_eq!(
            strip_url_userinfo("https://u:p@ss@[::1]:8080/x"),
            "https://[::1]:8080/x"
        );
        // Protocol-relative and backslash-delimited authorities.
        assert_eq!(strip_url_userinfo("//u:p@example.com/x"), "//example.com/x");
        assert_eq!(
            strip_url_userinfo(r"https://u:p@example.com\path"),
            r"https://example.com\path"
        );
        // Scheme case preserved.
        assert_eq!(
            strip_url_userinfo("HTTPS://u:p@Example.COM/"),
            "HTTPS://Example.COM/"
        );
        // '@' outside the authority is not userinfo.
        assert_eq!(
            strip_url_userinfo("https://example.com/@user?email=a@b.example#@x"),
            "https://example.com/@user?email=a@b.example#@x"
        );
        // No authority / no userinfo: unchanged.
        for url in [
            "https://example.com/",
            "about:blank",
            "data:text/html,hi@there",
            "shadow://home",
            "user@example.com",
            "not a url",
        ] {
            assert_eq!(strip_url_userinfo(url), url, "{url}");
        }
    }

    #[test]
    fn classification_matrix_vietnamese_localhost_ip_internal_keyword() {
        // Vietnamese keyword text (with diacritics) -> Google search,
        // percent-encoded UTF-8, spaces as %20.
        let (kind, url) = classify_user_input("tìm kiếm trình duyệt", DEFAULT_SEARCH_TEMPLATE);
        assert_eq!(kind, OmniboxKind::Search);
        assert_eq!(
            url,
            "https://www.google.com/search?q=t%C3%ACm%20ki%E1%BA%BFm%20tr%C3%ACnh%20duy%E1%BB%87t"
        );
        // One-word keyword and a long sentence are searches too.
        assert_eq!(
            classify_user_input("bóng chuyền", DEFAULT_SEARCH_TEMPLATE).0,
            OmniboxKind::Search
        );
        assert_eq!(
            classify_user_input(
                "cách sửa lỗi màn hình xanh trên linux",
                DEFAULT_SEARCH_TEMPLATE
            )
            .0,
            OmniboxKind::Search
        );
        assert_eq!(
            classify_user_input("rust", DEFAULT_SEARCH_TEMPLATE),
            (
                OmniboxKind::Search,
                "https://www.google.com/search?q=rust".to_string()
            )
        );
        // URL with path/query navigates over https.
        assert_eq!(
            classify_user_input("example.com/docs?q=1", DEFAULT_SEARCH_TEMPLATE),
            (OmniboxKind::Url, "https://example.com/docs?q=1".to_string())
        );
        // localhost / LAN IP navigate over plain http.
        assert_eq!(
            classify_user_input("localhost:3000", DEFAULT_SEARCH_TEMPLATE),
            (OmniboxKind::Url, "http://localhost:3000".to_string())
        );
        assert_eq!(
            classify_user_input("192.168.1.1", DEFAULT_SEARCH_TEMPLATE),
            (OmniboxKind::Url, "http://192.168.1.1".to_string())
        );
        // Internal pages stay internal, never a web search.
        for internal in ["shadow://home", "shadow://gpu", "shadow://settings"] {
            assert_eq!(
                classify_user_input(internal, DEFAULT_SEARCH_TEMPLATE),
                (OmniboxKind::Internal, internal.to_string()),
                "{internal}"
            );
        }
    }

    #[test]
    fn search_engine_setting_key_and_templates() {
        assert_eq!(SEARCH_ENGINE_SETTING_KEY, "ui.search_engine");
        assert_eq!(SearchEngine::default(), SearchEngine::Google);
        assert_eq!(SearchEngine::from_id(None), SearchEngine::Google);
        assert_eq!(SearchEngine::from_id(Some("google")), SearchEngine::Google);
        assert_eq!(
            SearchEngine::from_id(Some("duckduckgo")),
            SearchEngine::DuckDuckGo
        );
        assert_eq!(SearchEngine::from_id(Some("bing")), SearchEngine::Bing);
        // Unknown/stale ids fall back to Google instead of breaking.
        assert_eq!(
            SearchEngine::from_id(Some("altavista")),
            SearchEngine::Google
        );
        for engine in SearchEngine::ALL {
            assert_eq!(SearchEngine::from_id(Some(engine.id())), engine);
            assert!(engine.template().contains("%s"), "{}", engine.id());
        }
        assert_eq!(
            SearchEngine::Google.search_url("bóng chuyền"),
            "https://www.google.com/search?q=b%C3%B3ng%20chuy%E1%BB%81n"
        );
        assert_eq!(
            SearchEngine::DuckDuckGo.search_url("rust lang"),
            "https://duckduckgo.com/?q=rust%20lang"
        );
        assert_eq!(
            SearchEngine::Bing.search_url("rust lang"),
            "https://www.bing.com/search?q=rust%20lang"
        );
        assert_eq!(SearchEngine::Google.label(), "Google");
    }

    #[test]
    fn internal_and_web_classification() {
        assert!(is_internal_url("shadow://home"));
        assert!(is_internal_url("about:blank"));
        assert!(!is_internal_url("https://example.com"));
        assert!(is_web_url("HTTPS://example.com"));
        assert!(!is_web_url("data:text/html,hi"));
    }
}
