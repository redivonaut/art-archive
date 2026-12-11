//! Danbooru-compatible read-only API — port of handleDanbooru (server.js
//! L2739-2771) plus danbooruPost / danbooruTagString / danbooruPostId helpers
//! (L2662-2737). Owned by the search/stats agent.
//!
//! Endpoints:
//!   GET /danbooru/v1/posts.json?tags=&limit=&page=   paginated list
//!   GET /danbooru/v1/posts/<id>.json                 single post
//! Any other method on these paths -> 405 JSON with `Allow: GET`.

use std::collections::HashSet;

use axum::body::Body;
use axum::http::{Method, Response, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::http::{json_error, send_json};
use crate::models::Item;
use crate::paths::js_extname;
use crate::router::Query;
use crate::search::{
    category_context, js_is_space, js_number, js_trim, tag_category, CategoryContext,
};
use crate::state::{AppState, Db};
use crate::wiki_core::wiki_key;

/// DANBOORU_RATINGS from server.js L2684.
fn danbooru_rating(content_rating: &str) -> &'static str {
    match content_rating {
        "safe" => "s",
        "suggestive" => "q",
        "explicit" => "e",
        _ => "s",
    }
}

/// DANBOORU_TAG_ORDER from server.js L2685.
const DANBOORU_TAG_ORDER: [&str; 4] = ["artist", "copyright", "character", "general"];

/// `danbooruPostId(item)` from server.js L2688-2693: the first six bytes of
/// the item's SHA-256 digest read as a 48-bit integer. Returned as f64 to
/// mirror JS numbers; every value below 2^53 is exact.
fn danbooru_post_id(item: &Item) -> f64 {
    let digest = Sha256::digest(item.id.as_bytes());
    let mut value = 0.0f64;
    for byte in &digest[..6] {
        value = value * 256.0 + *byte as f64;
    }
    value
}

const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// `encodeURIComponent` — percent-encodes every byte outside the unreserved
/// set A-Z a-z 0-9 - _ . ! ~ * ' ( ).
fn encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*'
            | b'\'' | b'(' | b')' => out.push(*byte as char),
            _ => {
                out.push('%');
                out.push(HEX_DIGITS[(byte >> 4) as usize] as char);
                out.push(HEX_DIGITS[(byte & 0x0F) as usize] as char);
            }
        }
    }
    out
}

/// `danbooruTagString(item, ctx)` from server.js L2696-2714: categories
/// ordered artist -> copyright -> character -> general, deduped by wiki key,
/// trimmed, and whitespace runs collapsed to single underscores.
fn danbooru_tag_string(db: &Db, ctx: &CategoryContext, item: &Item) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut ordered: Vec<String> = Vec::new();
    let mut entries: Vec<(String, String)> = Vec::new();
    if !item.artist.is_empty() {
        entries.push((item.artist.clone(), "artist".to_string()));
    }
    if !item.fandom.is_empty() {
        entries.push((item.fandom.clone(), "copyright".to_string()));
    }
    for tag in &item.tags {
        entries.push((tag.clone(), tag_category(db, ctx, tag)));
    }
    for category in DANBOORU_TAG_ORDER {
        for (tag, cat) in &entries {
            if cat != category {
                continue;
            }
            let clean = js_trim(tag);
            let key = wiki_key(clean);
            if key.is_empty() || seen.contains(&key) {
                continue;
            }
            seen.insert(key);
            // clean.replace(/\s+/g, '_')
            let mut replaced = String::with_capacity(clean.len());
            let mut in_ws = false;
            for c in clean.chars() {
                if js_is_space(c) {
                    if !in_ws {
                        replaced.push('_');
                    }
                    in_ws = true;
                } else {
                    replaced.push(c);
                    in_ws = false;
                }
            }
            ordered.push(replaced);
        }
    }
    ordered.join(" ")
}

/// `danbooruPost(item, ctx)` from server.js L2716-2737.
fn danbooru_post(db: &Db, ctx: &CategoryContext, item: &Item) -> Value {
    // '/media/' + String(item.path || '').split('/').map(encodeURIComponent).join('/')
    let url = format!(
        "/media/{}",
        item.path
            .split('/')
            .map(encode_component)
            .collect::<Vec<_>>()
            .join("/")
    );
    // path.extname(filename).replace(/^\./, '').toLowerCase()
    let ext = js_extname(&item.filename)
        .trim_start_matches('.')
        .to_lowercase();
    json!({
        "id": danbooru_post_id(item),
        "tags": danbooru_tag_string(db, ctx, item),
        "created_at": item.addedAt,
        "rating": danbooru_rating(&item.contentRating),
        "score": 0,
        "source": item.sourceUrl,
        "is_favorited": item.favorite,
        "status": "active",
        "change_seq": 0,
        "file_url": url,
        "file": {
            "url": url,
            "width": item.width,
            "height": item.height,
            "ext": ext,
            "size": item.size,
        },
    })
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Mirrors `handleDanbooru` in server.js L2739-2771. `path` is the raw
/// (percent-encoded) request path; `query` is the parsed query string.
pub async fn handle_danbooru(
    state: &AppState,
    path: &str,
    method: &Method,
    query: &Query,
) -> Response<Body> {
    // /^\/danbooru\/v1\/posts\/([^/]+)\.json$/ — at least one char, no slashes.
    let single_id = path
        .strip_prefix("/danbooru/v1/posts/")
        .and_then(|rest| rest.strip_suffix(".json"))
        .filter(|id| !id.is_empty() && !id.contains('/'));
    let is_list = path == "/danbooru/v1/posts.json";
    if single_id.is_none() && !is_list {
        return json_error(404, "Unknown endpoint");
    }
    if *method != Method::GET {
        // res.setHeader('Allow', 'GET') + sendJson(405, ...) — send_json
        // cannot carry extra headers, so this response is built by hand with
        // the same headers send_json would set.
        let body = serde_json::to_string(&json!({ "error": "Method not allowed" }))
            .unwrap_or_default();
        return Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header("Content-Type", "application/json; charset=utf-8")
            .header("Content-Length", body.len())
            .header("Cache-Control", "no-store")
            .header("Allow", "GET")
            .body(Body::from(body))
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }

    let db = state.db.read().await;
    let ctx = category_context(&db);

    if let Some(raw_id) = single_id {
        // /^\d+$/ — ASCII digits only.
        if !is_ascii_digits(raw_id) {
            return json_error(400, "Invalid post id");
        }
        let id = js_number(raw_id);
        let item = db.items.iter().find(|candidate| danbooru_post_id(candidate) == id);
        let Some(item) = item else {
            return json_error(404, "Post not found");
        };
        return send_json(200, &danbooru_post(&db, &ctx, item));
    }

    // List endpoint.
    let limit_raw = query.get("limit");
    let page_raw = query.get("page");
    if let Some(limit) = limit_raw {
        if !is_ascii_digits(limit) || js_number(limit) < 1.0 {
            return json_error(400, "Invalid limit");
        }
    }
    if let Some(page) = page_raw {
        if !is_ascii_digits(page) || js_number(page) < 1.0 {
            return json_error(400, "Invalid page");
        }
    }
    let limit = limit_raw.map(js_number).unwrap_or(20.0).min(100.0);
    let page = page_raw.map(js_number).unwrap_or(1.0);

    // Reuse the app's filter pipeline: Danbooru tags -> search query.
    // Query::parse percent-decodes with `+` -> space, so encode first to
    // keep the tag string byte-exact through the round trip.
    let tags = query.get("tags").unwrap_or("");
    let params = Query::parse(Some(&format!("q={}", encode_component(tags))));
    let list = crate::search::filter_items(&db, &params);

    // .slice((page - 1) * limit, page * limit)
    let start = (((page - 1.0) * limit).max(0.0)) as usize;
    let end = ((page * limit).max(0.0)) as usize;
    let posts: Vec<Value> = list
        .iter()
        .skip(start)
        .take(end.saturating_sub(start))
        .map(|item| danbooru_post(&db, &ctx, item))
        .collect();
    send_json(200, &Value::Array(posts))
}