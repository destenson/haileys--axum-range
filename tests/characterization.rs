//! Characterization ("golden master") tests.
//!
//! These tests pin down exactly what the crate puts on the wire today, so that
//! refactoring can be checked against it byte for byte. They are not a
//! statement that today's behavior is correct: some recorded responses are
//! known to violate RFC 9110 and are expected to change deliberately later.
//!
//! The server below mirrors how `examples/serve.rs` (and production) wires the
//! crate up: `Option<TypedHeader<Range>>` from axum-extra, a body from
//! `KnownSize::file` (or `KnownSize::file_blocks`), and the guessed content
//! type passed to `Ranged::new`.
//!
//! Each case sends a raw HTTP/1.1 request over TCP and records the status
//! line, headers and body exactly as received. The transcript is compared to
//! `tests/golden/characterization.txt`.
//!
//! To regenerate the golden file after an intentional behavior change:
//!
//! ```sh
//! UPDATE_GOLDEN=1 cargo test --test characterization
//! ```
//!
//! and review the diff before committing it.

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::Path as UrlPath;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use axum_extra::headers::Range;
use axum_extra::TypedHeader;
use axum_range::{KnownSize, Ranged};

const GOLDEN: &str = "tests/golden/characterization.txt";

/// 62 readable bytes, so recorded bodies are easy to eyeball.
const TEXT: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// 10,000 pseudo-random bytes (xorshift, fixed seed), standing in for a media file.
fn binary_fixture() -> Vec<u8> {
    let mut x: u32 = 0x9E37_79B9;
    (0..10_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 24) as u8
        })
        .collect()
}

struct Fixtures {
    dir: PathBuf,
}

impl Fixtures {
    fn create() -> Self {
        let dir = std::env::temp_dir().join(format!("axum-range-characterization-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("text.txt"), TEXT).unwrap();
        std::fs::write(dir.join("data.bin"), binary_fixture()).unwrap();
        std::fs::write(dir.join("empty.txt"), b"").unwrap();
        Fixtures { dir }
    }

    fn contents(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.dir.join(name)).unwrap()
    }
}

impl Drop for Fixtures {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn serve_file(
    dir: PathBuf,
    name: String,
    block_len: Option<u64>,
    range: Option<TypedHeader<Range>>,
) -> axum::response::Response {
    let path = dir.join(name);
    let body = match block_len {
        None => KnownSize::file(path).await,
        Some(len) => KnownSize::file_blocks(path, len).await,
    };
    match body {
        Ok(body) => {
            let content_type = body.content_type();
            Ranged::new(range.map(|TypedHeader(r)| r), body, content_type).into_response()
        }
        Err(e) => (StatusCode::NOT_FOUND, e.to_string()).into_response(),
    }
}

fn start_server(dir: PathBuf) -> SocketAddr {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let d1 = dir.clone();
            let d2 = dir.clone();
            let app = Router::new()
                .route(
                    "/file/{name}",
                    get(move |UrlPath(name): UrlPath<String>, range: Option<TypedHeader<Range>>| {
                        serve_file(d1.clone(), name, None, range)
                    }),
                )
                .route(
                    "/blocks/{len}/{name}",
                    get(move |UrlPath((len, name)): UrlPath<(u64, String)>, range: Option<TypedHeader<Range>>| {
                        serve_file(d2.clone(), name, Some(len), range)
                    }),
                );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    rx.recv().unwrap()
}

struct RawResponse {
    status_line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// Sends one request on a fresh connection and reads until the server closes
/// it. Returns `None` if nothing came back (for example the handler panicked).
fn send(addr: SocketAddr, path: &str, extra_headers: &[(&str, &str)]) -> Option<RawResponse> {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (k, v) in extra_headers {
        write!(req, "{k}: {v}\r\n").unwrap();
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).unwrap();

    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            // The server dropping the connection (as when a handler panics) is
            // a recordable outcome. Hanging is not: fail rather than record it.
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                panic!("request {path} {extra_headers:?} timed out after {} bytes", raw.len())
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted) => break,
            Err(e) => panic!("request {path} {extra_headers:?} failed: {e}"),
        }
    }
    if raw.is_empty() {
        return None;
    }

    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("no end of headers");
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let mut body = raw[split + 4..].to_vec();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap().to_string();
    let mut headers: Vec<(String, String)> = lines
        .map(|l| {
            let (k, v) = l.split_once(':').unwrap();
            (k.trim().to_ascii_lowercase(), v.trim().to_string())
        })
        .filter(|(k, _)| k != "date")
        .collect();
    headers.sort();

    if headers.iter().any(|(k, v)| k == "transfer-encoding" && v.contains("chunked")) {
        body = dechunk(&body);
    }
    Some(RawResponse { status_line, headers, body })
}

fn dechunk(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(eol) = data.windows(2).position(|w| w == b"\r\n") else { break };
        let size_str = String::from_utf8_lossy(&data[..eol]);
        let size = usize::from_str_radix(size_str.split(';').next().unwrap().trim(), 16).unwrap_or(0);
        data = &data[eol + 2..];
        if size == 0 || data.len() < size {
            out.extend_from_slice(&data[..size.min(data.len())]);
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[(size + 2).min(data.len())..];
    }
    out
}

/// Boundaries embed a timestamp; replace them so transcripts are stable.
fn normalize_boundary(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("RANGE_BOUNDARY-") {
        out.push_str(&rest[..i]);
        out.push_str("RANGE_BOUNDARY-<ts>");
        rest = &rest[i + "RANGE_BOUNDARY-".len()..];
        let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        rest = &rest[digits..];
    }
    out.push_str(rest);
    out
}

fn escape(bytes: &[u8]) -> String {
    let mut s = String::new();
    for &b in bytes {
        match b {
            b'\r' => s.push_str("\\r"),
            b'\n' => s.push_str("\\n"),
            b'"' => s.push_str("\\\""),
            b'\\' => s.push_str("\\\\"),
            0x20..=0x7e => s.push(b as char),
            _ => write!(s, "\\x{b:02x}").unwrap(),
        }
    }
    s
}

/// Parses `bytes a-b/len` into the exclusive range `a..b+1`.
fn parse_content_range(v: &str) -> Option<(usize, usize)> {
    let (a, b) = v.strip_prefix("bytes ")?.split('/').next()?.split_once('-')?;
    Some((a.parse().ok()?, b.parse::<usize>().ok()? + 1))
}

/// Describes a body relative to the file it was served from. When the
/// response has a `Content-Range`, the body is checked against exactly that
/// slice; otherwise the body is searched for in the file.
fn describe_body(body: &[u8], file: &[u8], multipart: bool, content_range: Option<&str>) -> String {
    let n = body.len();
    if n == 0 {
        return "0 bytes".into();
    }
    if multipart && n <= 4096 {
        return format!("{n} bytes multipart:\n  \"{}\"", normalize_boundary(&escape(body)));
    }
    let located = match content_range.and_then(parse_content_range) {
        Some((a, b)) if b <= file.len() && a <= b && &file[a..b] == body => format!(" = file[{a}..{b}] as Content-Range says"),
        Some(_) => " (DOES NOT MATCH Content-Range)".into(),
        None => (0..=file.len().saturating_sub(n))
            .find(|&start| file.len() >= n && &file[start..start + n] == body)
            .map(|start| format!(" = file[{start}..{}]", start + n))
            .unwrap_or_else(|| " (not a contiguous slice of the file)".into()),
    };
    if n <= 128 {
        format!("{n} bytes{located} \"{}\"", escape(body))
    } else {
        format!("{n} bytes{located}")
    }
}

struct Case {
    path: &'static str,
    file: &'static str,
    range: Option<&'static str>,
    extra: &'static [(&'static str, &'static str)],
}

const fn case(path: &'static str, file: &'static str, range: Option<&'static str>) -> Case {
    Case { path, file, range, extra: &[] }
}

fn cases() -> Vec<Case> {
    let mut v = Vec::new();

    // Plain files on text.txt (62 bytes, last byte index 61).
    let text_ranges: &[Option<&'static str>] = &[
        None,
        Some("bytes=0-"),
        Some("bytes=0-0"),
        Some("bytes=0-9"),
        Some("bytes=10-19"),
        Some("bytes=0-61"),
        Some("bytes=0-1000"),
        Some("bytes=30-99"),
        Some("bytes=61-"),
        Some("bytes=61-61"),
        Some("bytes=62-"),
        Some("bytes=62-70"),
        Some("bytes=100-200"),
        Some("bytes=5-4"),
        Some("bytes=-1"),
        Some("bytes=-10"),
        Some("bytes=-62"),
        Some("bytes=-100"),
        Some("bytes=-0"),
        Some("bytes=0-4,10-14"),
        Some("bytes=0-0,-1"),
        Some("bytes=0-1,4-5,8-9"),
        Some("bytes=10-19,0-9"),
        Some("bytes=0-9,5-14"),
        Some("bytes=0-4,5-9"),
        Some("bytes=0-4,100-200"),
        Some("bytes=100-200,300-400"),
        Some("bytes=0-4,-1/*"),
        Some("bytes= 0-9"),
        Some("bytes=0-9 , 20-29"),
        Some("bytes="),
        Some("bytes=abc"),
        Some("items=0-9"),
        Some("BYTES=0-9"),
    ];
    for &r in text_ranges {
        v.push(case("/file/text.txt", "text.txt", r));
    }
    v.push(Case {
        path: "/file/text.txt",
        file: "text.txt",
        range: Some("bytes=0-9"),
        extra: &[("If-Range", "\"some-etag\"")],
    });

    // A larger binary file, with the access pattern a browser media player uses:
    // open-ended first request, tail fetch for an index at the end, mid-file seeks.
    for r in [
        None,
        Some("bytes=0-"),
        Some("bytes=0-1"),
        Some("bytes=9000-"),
        Some("bytes=5000-"),
        Some("bytes=9999-"),
        Some("bytes=-500"),
        Some("bytes=0-65535"),
        Some("bytes=100-199,9000-9099"),
    ] {
        v.push(case("/file/data.bin", "data.bin", r));
    }

    // Block-limited bodies (KnownSize::file_blocks).
    for r in [
        None,
        Some("bytes=0-"),
        Some("bytes=10-"),
        Some("bytes=50-"),
        Some("bytes=0-61"),
        Some("bytes=0-30"),
        Some("bytes=0-9"),
        Some("bytes=-5"),
        Some("bytes=-30"),
        Some("bytes=0-4,10-14"),
        Some("bytes=0-4,10-40"),
    ] {
        v.push(case("/blocks/16/text.txt", "text.txt", r));
    }
    for r in [None, Some("bytes=0-"), Some("bytes=5000-"), Some("bytes=9000-"), Some("bytes=-500")] {
        v.push(case("/blocks/4096/data.bin", "data.bin", r));
    }

    // Empty file.
    for r in [None, Some("bytes=0-")] {
        v.push(case("/file/empty.txt", "empty.txt", r));
    }

    v
}

fn transcript() -> String {
    let fixtures = Fixtures::create();
    let addr = start_server(fixtures.dir.clone());
    // Keep the expected panics from cases that hit todo!() out of the output.
    std::panic::set_hook(Box::new(|_| {}));

    let mut out = String::new();
    for c in cases() {
        let mut headers: Vec<(&str, &str)> = c.extra.to_vec();
        if let Some(r) = c.range {
            headers.insert(0, ("Range", r));
        }
        write!(out, "### GET {}", c.path).unwrap();
        for (k, v) in &headers {
            write!(out, "  [{k}: {v}]").unwrap();
        }
        out.push('\n');

        match send(addr, c.path, &headers) {
            None => out.push_str("NO RESPONSE (connection closed without a response; handler panicked)\n"),
            Some(resp) => {
                writeln!(out, "{}", resp.status_line).unwrap();
                let mut multipart = false;
                for (k, v) in &resp.headers {
                    if k == "content-type" && v.starts_with("multipart/") {
                        multipart = true;
                    }
                    writeln!(out, "{k}: {}", normalize_boundary(v)).unwrap();
                }
                let file = fixtures.contents(c.file);
                let content_range = resp.headers.iter().find(|(k, _)| k == "content-range").map(|(_, v)| v.as_str());
                writeln!(out, "body: {}", describe_body(&resp.body, &file, multipart, content_range)).unwrap();
            }
        }
        out.push('\n');
    }
    let _ = std::panic::take_hook();
    out
}

#[test]
fn wire_behavior_matches_golden_transcript() {
    let actual = transcript();
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join(GOLDEN);

    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(golden.parent().unwrap()).unwrap();
        std::fs::write(&golden, &actual).unwrap();
        return;
    }

    let expected = std::fs::read_to_string(&golden)
        .unwrap_or_else(|_| panic!("{GOLDEN} is missing; run with UPDATE_GOLDEN=1 to create it"));
    if expected != actual {
        let actual_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/characterization.actual.txt");
        let _ = std::fs::write(&actual_path, &actual);
        let mut diff = String::new();
        for (i, (e, a)) in expected.lines().zip(actual.lines()).enumerate() {
            if e != a {
                writeln!(diff, "line {}:\n  expected: {e}\n  actual:   {a}", i + 1).unwrap();
                if diff.lines().count() > 30 {
                    break;
                }
            }
        }
        panic!(
            "wire behavior changed.\nFull output written to {}\n{diff}\n(expected {} lines, got {})",
            actual_path.display(),
            expected.lines().count(),
            actual.lines().count()
        );
    }
}
