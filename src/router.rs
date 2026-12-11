//! Request router — a port of server.js's manual dispatch (L2773-2794).
//!
//! Node's `handleApi` is one big if/else over `pathname` + `method`, so this
//! mirrors it with a single axum `fallback` handler instead of per-route
//! extractors. After any `/api/*` request the pending `configDirty` write is
//! flushed (server.js L2780), exactly like the original.

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, Method, Request};
use axum::response::Response;
use axum::Router;

use crate::http::json_error;
use crate::state::AppState;

/// Query string parsed with Node's `URLSearchParams` semantics: keys and values
/// are percent-decoded, `+` decodes to a space, and `get()` returns the *first*
/// value for a key. Kept as an ordered `Vec` (not a `HashMap`) so the
/// first-value guarantee survives.
#[derive(Debug, Clone, Default)]
pub struct Query(Vec<(String, String)>);

impl Query {
    pub fn parse(query: Option<&str>) -> Self {
        let mut out = Vec::new();
        if let Some(q) = query {
            for pair in q.split('&') {
                if pair.is_empty() {
                    continue;
                }
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                out.push((percent_decode(k), percent_decode(v)));
            }
        }
        Query(out)
    }

    /// First value for `key`, mirroring `URLSearchParams.get()`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// `get(key) ?? ''`.
    pub fn get_str(&self, key: &str) -> String {
        self.get(key).map(str::to_string).unwrap_or_default()
    }

    /// `searchParams.has(key)`.
    pub fn has(&self, key: &str) -> bool {
        self.0.iter().any(|(k, _)| k == key)
    }

    /// All `(key, value)` pairs in order.
    pub fn pairs(&self) -> &[(String, String)] {
        &self.0
    }
}

/// Percent-decode with `+` -> space, mirroring `URLSearchParams` / form decoding.
/// A `%` not followed by two hex digits is left as a literal `%`.
pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => match hex_pair(&bytes[i + 1..i + 3]) {
                Some(b) => {
                    out.push(b);
                    i += 3;
                }
                None => {
                    out.push(b'%');
                    i += 1;
                }
            },
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_pair(bytes: &[u8]) -> Option<u8> {
    if bytes.len() != 2 {
        return None;
    }
    let hi = (bytes[0] as char).to_digit(16)?;
    let lo = (bytes[1] as char).to_digit(16)?;
    Some((hi * 16 + lo) as u8)
}

/// `/^\/thumb\/([^/]+)$/` — extract the thumbnail id, if the path matches.
fn parse_thumb_path(pathname: &str) -> Option<&str> {
    let rest = pathname.strip_prefix("/thumb/")?;
    if rest.is_empty() || rest.contains('/') {
        return None;
    }
    Some(rest)
}

/// `/^\/api\/wiki\/([^/]+)$/` — extract the wiki page id, if the path matches.
fn parse_wiki_id_path(pathname: &str) -> Option<&str> {
    let rest = pathname.strip_prefix("/api/wiki/")?;
    if rest.is_empty() || rest.contains('/') {
        return None;
    }
    Some(rest)
}

/// `/^\/api\/collections\/([^/]+)$/` — extract the collection id, if the path matches.
fn parse_collection_id_path(pathname: &str) -> Option<&str> {
    let rest = pathname.strip_prefix("/api/collections/")?;
    if rest.is_empty() || rest.contains('/') {
        return None;
    }
    Some(rest)
}

/// `/^\/api\/items\/([^/]+)$/` — extract the item id, if the path matches.
fn parse_item_id_path(pathname: &str) -> Option<&str> {
    let rest = pathname.strip_prefix("/api/items/")?;
    if rest.is_empty() || rest.contains('/') {
        return None;
    }
    Some(rest)
}

/// Build the application router. Mirrors server.js L2773-2794.
pub fn router(state: AppState) -> Router {
    Router::new()
        .fallback(handle_request)
        // Handlers enforce their own body caps (http.rs); make sure axum does
        // not impose its 2MB default on top.
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state(state)
}

/// WHATWG URL path normalization for special schemes, mirroring Node's
/// `new URL(req.url, base).pathname` (server.js L2775): backslashes act as
/// separators, and `.` / `..` segments are resolved. A trailing `.` or `..`
/// (or empty segment) keeps the trailing slash.
fn normalize_path(raw: &str) -> String {
    let slashified = raw.replace('\\', "/");
    let segs: Vec<&str> = slashified.split('/').collect();
    let n = segs.len();
    let mut out: Vec<&str> = Vec::new();
    let mut trailing_slash = false;
    for (i, seg) in segs.iter().enumerate() {
        let last = i + 1 == n;
        match *seg {
            "." => {
                if last {
                    trailing_slash = true;
                }
            }
            ".." => {
                if last {
                    trailing_slash = true;
                }
                out.pop();
            }
            "" => {
                if i == 0 {
                    // Leading slash is the join separator.
                } else if last {
                    trailing_slash = true;
                } else {
                    // Interior empty segments survive (URL keeps "//").
                    out.push(seg);
                }
            }
            _ => out.push(seg),
        }
    }
    let mut path = String::with_capacity(out.len() + 2);
    path.push('/');
    path.push_str(&out.join("/"));
    if trailing_slash && !path.ends_with('/') {
        path.push('/');
    }
    path
}

/// Fallback handler — the Rust analogue of the `http.createServer` callback in
/// server.js L2773-2794.
async fn handle_request(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response<Body> {
    let method = req.method().clone();
    let pathname = normalize_path(req.uri().path());
    let query = Query::parse(req.uri().query());
    let range = req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    // /api/* — dispatch, then flush any pending config write (L2778-2782).
    if pathname.starts_with("/api/") {
        let response = handle_api(&state, &pathname, &method, &query, req).await;
        if state.config_dirty() {
            let cfg = state.db.read().await.config.clone();
            if let Err(e) = crate::store::save_config(&cfg) {
                eprintln!("{}", e);
            }
            state.mark_config_clean();
        }
        return response;
    }

    // /danbooru/* — read-only Danbooru-compatible API (L2783).
    if pathname.starts_with("/danbooru/") {
        return crate::danbooru::handle_danbooru(&state, &pathname, &method, &query).await;
    }

    // /thumb/<id> — video thumbnails (L2784-2785).
    if let Some(id) = parse_thumb_path(&pathname) {
        return crate::serve::serve_thumb(&state, id, &method).await;
    }

    // /media/* — archive files with Range support (L2786).
    if pathname.starts_with("/media/") {
        return crate::serve::serve_media(&state, &pathname, range.as_deref(), &method).await;
    }

    // Everything else — static files from public/ (L2787).
    crate::serve::serve_static(&pathname, &method).await
}

/// Mirrors `handleApi()` in server.js: an ordered sequence of pathname+method
/// checks. Anything unmatched falls through to the 404 "Unknown endpoint" at
/// L2644 (there are no 405s in the API — a method mismatch just 404s).
async fn handle_api(
    state: &AppState,
    pathname: &str,
    method: &Method,
    query: &Query,
    req: Request<Body>,
) -> Response<Body> {
    if pathname == "/api/state" && *method == Method::GET {
        return crate::routes_misc::state(state, query, req).await;
    }
    if pathname == "/api/import" && *method == Method::POST {
        return crate::routes_misc::import(state, query, req).await;
    }
    if pathname == "/api/import-folder" && *method == Method::POST {
        return crate::routes_misc::import_folder(state, query, req).await;
    }
    if pathname == "/api/downloader" && *method == Method::GET {
        return crate::remote::downloader(state, query, req).await;
    }
    if pathname == "/api/import-url" && *method == Method::POST {
        return crate::remote::import_url(state, query, req).await;
    }
    if pathname == "/api/link/preview" && *method == Method::POST {
        return crate::remote::link_preview(state, query, req).await;
    }
    if pathname == "/api/link/import" && *method == Method::POST {
        return crate::remote::link_import(state, query, req).await;
    }
    if pathname == "/api/browse" && *method == Method::GET {
        return crate::routes_misc::browse(state, query, req).await;
    }
    if pathname == "/api/tags/category" && *method == Method::PUT {
        return crate::routes_misc::tags_category(state, query, req).await;
    }
    if pathname == "/api/wiki" && *method == Method::GET {
        return crate::routes_misc::wiki_get(state, query, req).await;
    }
    if pathname == "/api/wiki" && *method == Method::POST {
        return crate::routes_misc::wiki_post(state, query, req).await;
    }
    if let Some(id) = parse_wiki_id_path(&pathname) {
        // server.js L2070 decodeURIComponent; the lenient decoder here never throws.
        let decoded = percent_decode(id);
        return crate::routes_misc::wiki_item(state, &decoded, method, req).await;
    }
    if pathname == "/api/collections" && *method == Method::POST {
        return crate::routes_misc::collections(state, query, req).await;
    }
    if let Some(id) = parse_collection_id_path(&pathname) {
        // server.js L2115: the id is used raw (no decodeURIComponent).
        return crate::routes_misc::collection_item(state, id, method, req).await;
    }
    if pathname == "/api/collection-items" && *method == Method::POST {
        return crate::routes_misc::collection_items(state, query, req).await;
    }
    if pathname == "/api/bulk" && *method == Method::POST {
        return crate::routes_misc::bulk(state, query, req).await;
    }
    if let Some(id) = parse_item_id_path(&pathname) {
        // server.js L2178: the id is used raw (no decodeURIComponent).
        return crate::routes_misc::item_action(state, id, method, req).await;
    }
    if pathname == "/api/favorite" && *method == Method::POST {
        return crate::routes_misc::favorite(state, query, req).await;
    }
    if pathname == "/api/reorganize" && *method == Method::POST {
        return crate::routes_misc::reorganize(state, query, req).await;
    }
    if pathname == "/api/rename" && *method == Method::POST {
        return crate::routes_misc::rename(state, query, req).await;
    }
    if pathname == "/api/config" && *method == Method::PUT {
        return crate::routes_misc::config(state, query, req).await;
    }
    if pathname == "/api/backup" && *method == Method::GET {
        return crate::routes_misc::backup(state, query, req).await;
    }
    if pathname == "/api/backups" && *method == Method::GET {
        return crate::routes_misc::backups(state, query, req).await;
    }
    if pathname.starts_with("/api/backups/") && *method == Method::GET {
        let tail = &pathname["/api/backups/".len()..];
        return crate::routes_misc::backup_download(state, tail).await;
    }
    if pathname == "/api/duplicates" && *method == Method::GET {
        return crate::media::handle_duplicates(state).await;
    }
    if pathname == "/api/duplicates/scan" && *method == Method::POST {
        return crate::media::handle_duplicates_scan(state).await;
    }
    if pathname == "/api/export" && *method == Method::GET {
        return crate::routes_misc::export(state, query, req).await;
    }
    if pathname == "/api/import-metadata" && *method == Method::POST {
        return crate::routes_misc::import_metadata(state, query, req).await;
    }
    if pathname == "/api/reveal" && *method == Method::POST {
        return crate::routes_misc::reveal(state, query, req).await;
    }
    if pathname == "/api/find-source" && *method == Method::POST {
        return crate::remote::find_source(state, query, req).await;
    }

    // Fall-through — server.js L2644.
    json_error(404, "Unknown endpoint")
}