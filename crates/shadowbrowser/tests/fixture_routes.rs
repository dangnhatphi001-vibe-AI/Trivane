//! Contract tests for scripts/dev-fixture-server.py.
//!
//! The QA scripts and manual engine checks rely on these routes/ids staying
//! stable, so pin them here. Std-only: spawns the Python fixture server on
//! an ephemeral port and talks raw HTTP to it. Skips (with a note) when
//! python3 is not available; the same contract is also covered by
//! `python3 scripts/dev-fixture-server.py --self-test`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct FixtureServer {
    child: Child,
    port: u16,
}

impl FixtureServer {
    fn start() -> Option<Self> {
        let script =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/dev-fixture-server.py");
        if !script.is_file() {
            eprintln!("[skip] fixture server not found at {}", script.display());
            return None;
        }
        let mut child = match Command::new("python3")
            .arg(&script)
            .args(["0", "--quiet"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[skip] cannot spawn python3 fixture server: {e}");
                return None;
            }
        };
        // First stdout line: "fixture server: http://127.0.0.1:<port>/light"
        let stdout = child.stdout.take().expect("piped stdout");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            eprintln!("[skip] fixture server printed nothing");
            let _ = child.kill();
            return None;
        }
        let port: u16 = line
            .rsplit(':')
            .next()
            .and_then(|rest| rest.split('/').next())
            .and_then(|p| p.trim().parse().ok())
            .expect("parse fixture port");
        let server = Self { child, port };
        // Wait until /health answers.
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok((200, _, body)) = server.request("GET", "/health", None) {
                if body.trim() == "ok" {
                    return Some(server);
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("fixture server did not become healthy on port {port}");
    }

    /// Returns (status, headers-as-text, body).
    fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> std::io::Result<(u16, String, String)> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let payload = body.unwrap_or("");
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\
             Content-Type: application/x-www-form-urlencoded\r\n\
             Content-Length: {}\r\n\r\n{payload}",
            payload.len()
        );
        stream.write_all(req.as_bytes())?;
        let mut raw = String::new();
        stream.read_to_string(&mut raw)?;
        let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_str(), ""));
        let status: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        Ok((status, head.to_string(), body.to_string()))
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn fixture_routes_keep_their_contract() {
    let Some(server) = FixtureServer::start() else {
        return;
    };

    let (status, _, body) = server.request("GET", "/light", None).unwrap();
    assert_eq!(status, 200);
    for id in ["id=\"go\"", "id=\"name\"", "id=\"btn\"", "id=\"out\""] {
        assert!(body.contains(id), "/light missing {id}");
    }
    assert!(body.contains("Light Fixture"));

    let (status, _, body) = server.request("GET", "/second", None).unwrap();
    assert_eq!(status, 200);
    assert!(body.contains("id=\"second-ok\""));

    let (status, _, body) = server.request("GET", "/heavy?nodes=5", None).unwrap();
    assert_eq!(status, 200);
    assert!(body.contains("id=\"cv\"") && body.contains("__heavyReady"));

    let (status, _, body) = server.request("GET", "/form", None).unwrap();
    assert_eq!(status, 200);
    assert!(body.contains("id=\"fixture-form\""));

    // POST echoes fields but never the password in clear text.
    let (status, _, body) = server
        .request(
            "POST",
            "/form",
            Some("name=PhiShadow&engine=servo&password=secret"),
        )
        .unwrap();
    assert_eq!(status, 200);
    assert!(body.contains("PhiShadow"), "form echo missing name: {body}");
    assert!(!body.contains("secret"), "password leaked in form echo");
    assert!(body.contains("***"));

    let (status, _, body) = server.request("GET", "/links", None).unwrap();
    assert_eq!(status, 200);
    assert!(body.contains("id=\"link-mailto\"") && body.contains("id=\"link-blank\""));

    let (status, headers, _) = server.request("GET", "/redirect", None).unwrap();
    assert_eq!(status, 302);
    assert!(headers.contains("Location: /second"), "headers: {headers}");

    let (status, headers, _) = server.request("GET", "/redirect-301", None).unwrap();
    assert_eq!(status, 301);
    assert!(headers.contains("Location: /light"));

    let (status, headers, _) = server.request("GET", "/redirect-chain?n=2", None).unwrap();
    assert_eq!(status, 302);
    assert!(headers.contains("Location: /redirect-chain?n=1"));

    let (status, _, _) = server.request("GET", "/missing", None).unwrap();
    assert_eq!(status, 404);

    let (status, _, body) = server.request("GET", "/status/418", None).unwrap();
    assert_eq!(status, 418);
    assert!(body.contains("418"));

    let (status, headers, body) = server.request("GET", "/api/json", None).unwrap();
    assert_eq!(status, 200);
    assert!(headers.to_lowercase().contains("application/json"));
    assert!(body.contains("\"ok\": true"));

    let (status, headers, _) = server.request("GET", "/cookie", None).unwrap();
    assert_eq!(status, 200);
    assert!(headers.contains("Set-Cookie: fixture=1"));

    let (status, _, body) = server.request("GET", "/unicode", None).unwrap();
    assert_eq!(status, 200);
    assert!(body.contains("Cái Đôi Vàm"));

    let (status, _, body) = server.request("GET", "/", None).unwrap();
    assert_eq!(status, 200);
    assert!(body.contains("/light") && body.contains("/heavy"));
}
