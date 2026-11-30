//! Serves a directory of media files through `axum-range`, plus a tiny HTML
//! player page, for testing real browser playback. Used by `browser-test/`.
//!
//! ```sh
//! cargo run --example media_server -- <dir> [port]
//! ```
//!
//! Routes:
//! - `GET /media/{name}` serves `<dir>/{name}` with `KnownSize::file`, the same
//!   wiring as `examples/serve.rs`.
//! - `GET /blocks/{len}/{name}` serves it with `KnownSize::file_blocks(len)`.
//! - `GET /player?src=<url>` returns a page with a single `<video>` element.
//!
//! Every media request is logged to stdout as one line of JSON with the
//! request's `Range` header and the response status and headers, so a test
//! can check the exchange from the server's side too.

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Path, Query, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use axum_extra::headers::Range;
use axum_extra::TypedHeader;
use axum_range::{KnownSize, Ranged};
use serde::Deserialize;

#[derive(Clone)]
struct AppState {
    dir: Arc<PathBuf>,
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("usage: media_server <dir> [port]"));
    let port: u16 = args.next().map(|p| p.parse().expect("port")).unwrap_or(3000);

    let state = AppState { dir: Arc::new(dir) };
    let app = Router::new()
        .route("/player", get(player))
        .route("/media/{name}", get(media))
        .route("/blocks/{len}/{name}", get(media_blocks))
        .layer(middleware::from_fn(log_exchange))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    println!("{{\"listening\":\"{}\"}}", listener.local_addr().unwrap());
    axum::serve(listener, app).await.unwrap();
}

async fn media(
    State(state): State<AppState>,
    Path(name): Path<String>,
    range: Option<TypedHeader<Range>>,
) -> Response {
    match resolve(&state, &name) {
        Some(path) => serve(path, None, range).await,
        None => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn media_blocks(
    State(state): State<AppState>,
    Path((len, name)): Path<(u64, String)>,
    range: Option<TypedHeader<Range>>,
) -> Response {
    match resolve(&state, &name) {
        Some(path) => serve(path, Some(len), range).await,
        None => StatusCode::BAD_REQUEST.into_response(),
    }
}

/// Only plain file names inside the served directory are allowed: no
/// separators, no `..`, and no absolute paths (which `PathBuf::join` would
/// otherwise let replace the directory).
fn resolve(state: &AppState, name: &str) -> Option<PathBuf> {
    let mut parts = std::path::Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(std::path::Component::Normal(n)), None) => Some(state.dir.join(n)),
        _ => None,
    }
}

async fn serve(path: PathBuf, block_len: Option<u64>, range: Option<TypedHeader<Range>>) -> Response {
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

#[derive(Deserialize)]
struct PlayerQuery {
    src: String,
}

async fn player(Query(q): Query<PlayerQuery>) -> Html<String> {
    let src = q.src.replace('"', "&quot;").replace('<', "&lt;");
    Html(format!(
        "<!doctype html><meta charset=utf-8><title>player</title>\
         <video id=v src=\"{src}\" muted playsinline preload=metadata width=640></video>"
    ))
}

async fn log_exchange(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let range = header(req.headers(), "range");
    let resp = next.run(req).await;
    if path.starts_with("/media/") || path.starts_with("/blocks/") {
        let h = resp.headers();
        println!(
            "{{\"path\":{},\"range\":{},\"status\":{},\"content_range\":{},\"content_length\":{},\"content_type\":{}}}",
            json(Some(path)),
            json(range),
            resp.status().as_u16(),
            json(header(h, "content-range")),
            json(header(h, "content-length")),
            json(header(h, "content-type")),
        );
    }
    resp
}

fn header(h: &axum::http::HeaderMap, name: &str) -> Option<String> {
    h.get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
}

fn json(v: Option<String>) -> String {
    match v {
        None => "null".into(),
        Some(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")),
    }
}
