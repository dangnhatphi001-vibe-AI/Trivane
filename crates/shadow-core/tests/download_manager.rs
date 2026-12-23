//! Integration tests for the multi-connection download manager against a
//! real local HTTP server: ranged parallel fetch, single-stream
//! fallback, resume after pause, 1-bit corruption repair, checksum
//! mismatch refusing to rename, and disk-corruption chunk refetch.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use shadow_core::download::{
    download_file, DownloadControl, DownloadFailure, DownloadOptions, DownloadRequest,
    VerifyStatus,
};
use sha2::{Digest, Sha256};

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Deterministic pseudo-random payload (xorshift) so hashes are stable.
fn payload(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

#[derive(Clone, Default)]
struct ServerCfg {
    /// Honour Range with 206; otherwise always 200 full body.
    ranged: bool,
    /// Flip one bit at this absolute offset, only on the first ranged
    /// response covering it (transient corruption the repair pass must
    /// fix), or on every response when `corrupt_always`.
    corrupt_at: Option<usize>,
    corrupt_always: bool,
    /// Serve `<file>.sha256` / `SHA256SUMS` next to the file.
    serve_sha256_file: bool,
    serve_sha256sums: bool,
    /// ETag value; change it between runs to simulate a replaced file.
    etag: String,
    /// Sleep this long per 64 KiB slice written (pause/resume tests
    /// must not race localhost speed).
    throttle_ms_per_64k: u64,
}

struct Server {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
    corrupted_once: Arc<AtomicBool>,
    range_requests: Arc<AtomicUsize>,
}

fn read_request(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => return None,
        }
    }
    String::from_utf8_lossy(&buf).into_owned().into()
}

fn start_server(data: Arc<Vec<u8>>, filename: &'static str, cfg: ServerCfg) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let corrupted_once = Arc::new(AtomicBool::new(false));
    let range_requests = Arc::new(AtomicUsize::new(0));
    let (req_log, corr, range_count) = (
        Arc::clone(&requests),
        Arc::clone(&corrupted_once),
        Arc::clone(&range_requests),
    );
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (data, cfg, req_log, corr, range_count) = (
                Arc::clone(&data),
                cfg.clone(),
                Arc::clone(&req_log),
                Arc::clone(&corr),
                Arc::clone(&range_count),
            );
            std::thread::spawn(move || {
                let Some(request) = read_request(&mut stream) else {
                    return;
                };
                let first_line = request.lines().next().unwrap_or("").to_string();
                req_log.lock().unwrap().push(first_line.clone());
                let path = first_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let range = request
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                    .and_then(|l| l.split(':').nth(1))
                    .map(|v| v.trim().to_string());

                let respond = |stream: &mut TcpStream,
                               status: &str,
                               headers: &[String],
                               body: &[u8]| {
                    let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
                    for h in headers {
                        head.push_str(h);
                        head.push_str("\r\n");
                    }
                    head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
                    let _ = stream.write_all(head.as_bytes());
                    if cfg.throttle_ms_per_64k > 0 {
                        for slice in body.chunks(64 * 1024) {
                            if stream.write_all(slice).is_err() {
                                return;
                            }
                            let _ = stream.flush();
                            std::thread::sleep(Duration::from_millis(
                                cfg.throttle_ms_per_64k,
                            ));
                        }
                    } else {
                        let _ = stream.write_all(body);
                    }
                    let _ = stream.flush();
                };

                if path.ends_with(".sha256") {
                    if cfg.serve_sha256_file {
                        let body = format!("{}  {filename}\n", sha256_hex(&data));
                        respond(&mut stream, "200 OK", &[], body.as_bytes());
                    } else {
                        respond(&mut stream, "404 Not Found", &[], b"nope");
                    }
                    return;
                }
                if path.ends_with("SHA256SUMS") {
                    if cfg.serve_sha256sums {
                        let body = format!(
                            "{}  other.bin\n{}  {filename}\n",
                            "0".repeat(64),
                            sha256_hex(&data)
                        );
                        respond(&mut stream, "200 OK", &[], body.as_bytes());
                    } else {
                        respond(&mut stream, "404 Not Found", &[], b"nope");
                    }
                    return;
                }
                if path.ends_with(".sha512") || path.contains("SHA512SUMS") {
                    respond(&mut stream, "404 Not Found", &[], b"nope");
                    return;
                }

                let etag = if cfg.etag.is_empty() {
                    "\"v1\"".to_string()
                } else {
                    cfg.etag.clone()
                };
                let mut body: Vec<u8>;
                let (status, mut headers) = if cfg.ranged {
                    if let Some(range) = &range {
                        range_count.fetch_add(1, Ordering::SeqCst);
                        let spec = range.trim_start_matches("bytes=");
                        let (start_s, end_s) = spec.split_once('-').unwrap_or(("0", ""));
                        let start: usize = start_s.parse().unwrap_or(0);
                        let end: usize = if end_s.is_empty() {
                            data.len() - 1
                        } else {
                            end_s.parse().unwrap_or(data.len() - 1)
                        };
                        let end = end.min(data.len() - 1);
                        body = data[start..=end].to_vec();
                        if let Some(at) = cfg.corrupt_at {
                            if at >= start && at <= end {
                                let should = cfg.corrupt_always
                                    || !corr.swap(true, Ordering::SeqCst);
                                if should {
                                    body[at - start] ^= 0x01; // flip exactly 1 bit
                                }
                            }
                        }
                        (
                            "206 Partial Content",
                            vec![
                                format!(
                                    "Content-Range: bytes {start}-{end}/{}",
                                    data.len()
                                ),
                                "Accept-Ranges: bytes".to_string(),
                            ],
                        )
                    } else {
                        body = (*data).clone();
                        ("200 OK", vec!["Accept-Ranges: bytes".to_string()])
                    }
                } else {
                    body = (*data).clone();
                    if let Some(at) = cfg.corrupt_at {
                        if cfg.corrupt_always || !corr.swap(true, Ordering::SeqCst) {
                            body[at] ^= 0x01;
                        }
                    }
                    ("200 OK", Vec::new())
                };
                headers.push(format!("ETag: {etag}"));
                headers.push(format!(
                    "Content-Disposition: attachment; filename=\"{filename}\""
                ));
                respond(&mut stream, status, &headers, &body);
            });
        }
    });
    Server {
        base: format!("http://{addr}"),
        requests,
        corrupted_once,
        range_requests,
    }
}

fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "shadow-dl-test-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn request(url: String, dir: PathBuf, chunk: u64, connections: usize) -> DownloadRequest {
    DownloadRequest {
        url,
        dest_dir: dir,
        filename: None,
        options: DownloadOptions {
            connections,
            chunk_size: Some(chunk),
            ..Default::default()
        },
    }
}

#[test]
fn ranged_parallel_download_verifies_source_checksum() {
    let data = Arc::new(payload(6 * 1024 * 1024 + 12345, 42));
    let server = start_server(
        Arc::clone(&data),
        "ubuntu.iso",
        ServerCfg {
            ranged: true,
            serve_sha256_file: true,
            ..Default::default()
        },
    );
    let dir = scratch_dir("ranged");
    let outcome = download_file(
        &request(
            format!("{}/ubuntu.iso", server.base),
            dir.clone(),
            512 * 1024,
            4,
        ),
        &DownloadControl::new(),
        &|_| {},
    )
    .expect("download must succeed");
    assert!(outcome.ranged, "must use ranged mode");
    assert_eq!(outcome.connections_used, 4);
    assert!(outcome.segments >= 12, "segments={}", outcome.segments);
    assert_eq!(outcome.sha256, sha256_hex(&data));
    assert!(outcome.verify.is_source_verified(), "{:?}", outcome.verify);
    assert_eq!(std::fs::read(&outcome.path).unwrap(), *data);
    assert!(!dir.join("ubuntu.iso.part").exists(), ".part must be renamed away");
    assert!(!dir.join("ubuntu.iso.part.json").exists());
    assert!(
        server.range_requests.load(Ordering::SeqCst) >= 12,
        "server must see parallel range requests"
    );
}

#[test]
fn no_range_server_falls_back_to_single_stream() {
    let data = Arc::new(payload(3 * 1024 * 1024 + 777, 7));
    let server = start_server(
        Arc::clone(&data),
        "file.bin",
        ServerCfg {
            ranged: false,
            serve_sha256sums: true,
            ..Default::default()
        },
    );
    let dir = scratch_dir("single");
    let outcome = download_file(
        &request(format!("{}/file.bin", server.base), dir, 512 * 1024, 4),
        &DownloadControl::new(),
        &|_| {},
    )
    .expect("single-stream download must succeed");
    assert!(!outcome.ranged);
    assert_eq!(outcome.connections_used, 1);
    assert_eq!(outcome.sha256, sha256_hex(&data));
    assert!(
        outcome.verify.is_source_verified(),
        "SHA256SUMS discovery must verify: {:?}",
        outcome.verify
    );
}

#[test]
fn local_only_hash_and_sensitive_warning_without_checksum() {
    let data = Arc::new(payload(1024 * 1024, 9));
    let server = start_server(
        Arc::clone(&data),
        "kernel.img",
        ServerCfg {
            ranged: true,
            ..Default::default()
        },
    );
    let dir = scratch_dir("localonly");
    let outcome = download_file(
        &request(format!("{}/kernel.img", server.base), dir, 256 * 1024, 4),
        &DownloadControl::new(),
        &|_| {},
    )
    .expect("download must succeed");
    assert!(matches!(outcome.verify, VerifyStatus::LocalOnly { .. }));
    assert_eq!(outcome.sha256, sha256_hex(&data));
    assert!(
        outcome.warnings.iter().any(|w| w.contains("CHƯA verify")),
        "sensitive unverified warning required: {:?}",
        outcome.warnings
    );
}

#[test]
fn pause_then_resume_reuses_verified_chunks() {
    let data = Arc::new(payload(8 * 1024 * 1024, 1234));
    let server = start_server(
        Arc::clone(&data),
        "big.iso",
        ServerCfg {
            ranged: true,
            serve_sha256_file: true,
            throttle_ms_per_64k: 20,
            ..Default::default()
        },
    );
    let dir = scratch_dir("resume");
    let url = format!("{}/big.iso", server.base);
    let control = DownloadControl::new();
    let control_cb = control.clone();
    let paused_at = Arc::new(AtomicUsize::new(0));
    let paused_cb = Arc::clone(&paused_at);
    let first = download_file(
        &request(url.clone(), dir.clone(), 512 * 1024, 4),
        &control,
        &move |progress| {
            if progress.received_bytes >= 2 * 1024 * 1024
                && paused_cb.swap(1, Ordering::SeqCst) == 0
            {
                control_cb.pause();
            }
        },
    );
    match first {
        Err(DownloadFailure::Paused { part_path, .. }) => {
            assert!(part_path.exists(), ".part kept for resume");
            assert!(!dir.join("big.iso").exists(), "no final file before verify");
        }
        other => panic!("expected Paused, got {other:?}"),
    }
    let ranges_before = server.range_requests.load(Ordering::SeqCst);
    let outcome = download_file(
        &request(url, dir.clone(), 512 * 1024, 4),
        &DownloadControl::new(),
        &|_| {},
    )
    .expect("resume must succeed");
    assert_eq!(outcome.sha256, sha256_hex(&data));
    assert!(outcome.resumed_bytes >= 2 * 1024 * 1024, "resumed={}", outcome.resumed_bytes);
    let ranges_after = server.range_requests.load(Ordering::SeqCst);
    assert!(
        ranges_after - ranges_before < outcome.segments,
        "resume must not refetch everything ({} new range requests for {} segments)",
        ranges_after - ranges_before,
        outcome.segments
    );
}

#[test]
fn one_bit_network_corruption_is_detected_and_repaired() {
    let data = Arc::new(payload(4 * 1024 * 1024, 555));
    let server = start_server(
        Arc::clone(&data),
        "debian.iso",
        ServerCfg {
            ranged: true,
            serve_sha256_file: true,
            corrupt_at: Some(1_500_000),
            corrupt_always: false,
            ..Default::default()
        },
    );
    let dir = scratch_dir("repair");
    let outcome = download_file(
        &request(format!("{}/debian.iso", server.base), dir, 512 * 1024, 4),
        &DownloadControl::new(),
        &|_| {},
    )
    .expect("repair pass must fix the flipped bit");
    assert!(server.corrupted_once.load(Ordering::SeqCst));
    assert_eq!(outcome.sha256, sha256_hex(&data), "final file must be bit-exact");
    assert!(outcome.repaired_chunks >= 1, "repaired={}", outcome.repaired_chunks);
    assert!(outcome.verify.is_source_verified());
}

#[test]
fn persistent_checksum_mismatch_never_renames() {
    let data = Arc::new(payload(2 * 1024 * 1024, 999));
    let server = start_server(
        Arc::clone(&data),
        "evil.iso",
        ServerCfg {
            ranged: true,
            serve_sha256_file: true,
            corrupt_at: Some(123_456),
            corrupt_always: true,
            ..Default::default()
        },
    );
    let dir = scratch_dir("mismatch");
    let result = download_file(
        &request(format!("{}/evil.iso", server.base), dir.clone(), 512 * 1024, 4),
        &DownloadControl::new(),
        &|_| {},
    );
    match result {
        Err(DownloadFailure::Error(msg)) => {
            assert!(msg.contains("CHECKSUM KHÔNG KHỚP"), "{msg}");
        }
        other => panic!("expected checksum error, got {other:?}"),
    }
    assert!(
        !dir.join("evil.iso").exists(),
        "unverified file must NEVER appear under the real name"
    );
    assert!(dir.join("evil.iso.part").exists(), ".part kept for inspection");
}

#[test]
fn disk_corruption_of_finished_chunk_refetched_on_resume() {
    let data = Arc::new(payload(6 * 1024 * 1024, 31337));
    let server = start_server(
        Arc::clone(&data),
        "arch.iso",
        ServerCfg {
            ranged: true,
            serve_sha256_file: true,
            throttle_ms_per_64k: 20,
            ..Default::default()
        },
    );
    let dir = scratch_dir("diskrot");
    let url = format!("{}/arch.iso", server.base);
    let control = DownloadControl::new();
    let control_cb = control.clone();
    let once = Arc::new(AtomicBool::new(false));
    let once_cb = Arc::clone(&once);
    let first = download_file(
        &request(url.clone(), dir.clone(), 512 * 1024, 4),
        &control,
        &move |progress| {
            if progress.received_bytes >= 3 * 1024 * 1024 && !once_cb.swap(true, Ordering::SeqCst)
            {
                control_cb.pause();
            }
        },
    );
    assert!(matches!(first, Err(DownloadFailure::Paused { .. })), "{first:?}");
    // Flip a bit inside an already-finished chunk on disk.
    let part = dir.join("arch.iso.part");
    let mut bytes = std::fs::read(&part).unwrap();
    bytes[1000] ^= 0x01;
    std::fs::write(&part, &bytes).unwrap();

    let outcome = download_file(
        &request(url, dir, 512 * 1024, 4),
        &DownloadControl::new(),
        &|_| {},
    )
    .expect("resume must detect and refetch the rotten chunk");
    assert_eq!(outcome.sha256, sha256_hex(&data));
    assert!(outcome.repaired_chunks >= 1);
    assert!(
        outcome.warnings.iter().any(|w| w.contains("hỏng trên đĩa")),
        "{:?}",
        outcome.warnings
    );
}

#[test]
fn cancel_keeps_partial_and_retry_completes() {
    let data = Arc::new(payload(4 * 1024 * 1024, 2024));
    let server = start_server(
        Arc::clone(&data),
        "retry.bin",
        ServerCfg {
            ranged: true,
            ..Default::default()
        },
    );
    let dir = scratch_dir("cancel");
    let url = format!("{}/retry.bin", server.base);
    let control = DownloadControl::new();
    control.cancel();
    // Cancel before start: probe still runs, transfer must not produce
    // a final file. (Control is checked by workers immediately.)
    let first = download_file(
        &request(url.clone(), dir.clone(), 512 * 1024, 4),
        &control,
        &|_| {},
    );
    assert!(
        matches!(
            first,
            Err(DownloadFailure::Cancelled { .. }) | Err(DownloadFailure::Paused { .. })
        ),
        "{first:?}"
    );
    assert!(!dir.join("retry.bin").exists());
    std::thread::sleep(Duration::from_millis(10));
    let outcome = download_file(
        &request(url, dir, 512 * 1024, 4),
        &DownloadControl::new(),
        &|_| {},
    )
    .expect("retry after cancel must complete");
    assert_eq!(outcome.sha256, sha256_hex(&data));
}
