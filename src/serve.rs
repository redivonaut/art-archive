//! Static files, media streaming and thumbnail delivery — ports of
//! serveStatic (server.js L1233-1248), serveMedia (L1250-1278) and
//! serveThumb (L1399-1434).

use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Method, Response, StatusCode};
use tokio::io::{AsyncSeekExt, SeekFrom};
use tokio_stream::StreamExt;
use tokio_util::io::ReaderStream;

use crate::http::json_error;
use crate::models::{mime_for_ext, Item, VIDEO_EXT, THUMB_SUPPORTED_EXT};
use crate::paths::{
    from_stored_path, js_extname, normalize_lexical, public_dir, resolve_archive_root, thumb_dir,
};
use crate::state::AppState;
use crate::media;

/// decodeURIComponent: rejects malformed percent-escapes and invalid UTF-8
/// the same way Node's URIError does.
fn decode_uri_component(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = char::from(bytes[i + 1]).to_digit(16)?;
            let lo = char::from(bytes[i + 2]).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn content_type_for(path: &std::path::Path) -> &'static str {
    let ext = js_extname(&path.to_string_lossy()).to_lowercase();
    mime_for_ext(&ext).unwrap_or("application/octet-stream")
}

/// serveStatic from server.js L1233-1248.
pub async fn serve_static(pathname: &str, method: &Method) -> Response<Body> {
    let rel = if pathname == "/" {
        "index.html".to_string()
    } else {
        pathname.trim_start_matches('/').to_string()
    };
    let decoded = match decode_uri_component(&rel) {
        Some(d) => d,
        None => return json_error(400, "Bad path"),
    };
    let public = public_dir();
    // path.resolve(PUBLIC_DIR, rel): absolute rel wins, ".." collapses.
    let full = normalize_lexical(&public.join(decoded));
    let prefix = format!("{}\\", public.to_string_lossy());
    let full_str = full.to_string_lossy().to_string();
    if !full_str.starts_with(&prefix) && full != public {
        return json_error(403, "Forbidden");
    }
    let meta = match tokio::fs::metadata(&full).await {
        Ok(m) if m.is_file() => m,
        _ => return json_error(404, "Not found"),
    };
    let content_type = content_type_for(&full);
    let body = if method == &Method::HEAD {
        Body::empty()
    } else {
        match tokio::fs::File::open(&full).await {
            Ok(file) => Body::from_stream(ReaderStream::new(file)),
            Err(e) => {
                eprintln!("{}", e);
                return json_error(500, "Server error");
            }
        }
    };
    Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", content_type)
        .header("Content-Length", meta.len())
        .header("Cache-Control", "no-cache")
        .body(body)
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// Matches /^bytes=\d*-\d*$/ and returns the two (possibly empty) parts.
fn parse_simple_range(value: &str) -> Option<(&str, &str)> {
    let rest = value.strip_prefix("bytes=")?;
    let dash = rest.find('-')?;
    let (start, end) = rest.split_at(dash);
    if !start.bytes().all(|b| b.is_ascii_digit()) || !end.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((start, end))
}

fn parse_range_part(raw: &str) -> i64 {
    if raw.is_empty() {
        return 0;
    }
    raw.parse::<u64>()
        .ok()
        .and_then(|v| i64::try_from(v).ok())
        .unwrap_or(i64::MAX)
}

/// serveMedia from server.js L1250-1278, including single-range support.
pub async fn serve_media(
    state: &AppState,
    pathname: &str,
    range: Option<&str>,
    method: &Method,
) -> Response<Body> {
    let rest = pathname.strip_prefix("/media/").unwrap_or("");
    let rel = match decode_uri_component(rest) {
        Some(r) => r,
        None => return json_error(400, "Bad path"),
    };
    let root = {
        let db = state.db.read().await;
        resolve_archive_root(&db.config)
    };
    let full = match from_stored_path(&root, &rel) {
        Ok(p) => p,
        Err(_) => return json_error(403, "Forbidden"),
    };
    let meta = match tokio::fs::metadata(&full).await {
        Ok(m) if m.is_file() => m,
        _ => return json_error(404, "Not found"),
    };
    let size = meta.len();
    let content_type = content_type_for(&full);

    // Range handling (server.js L1260-1273).
    if let Some(range_value) = range {
        if let Some((raw_start, raw_end)) = parse_simple_range(range_value) {
            let start = parse_range_part(raw_start);
            let end = if raw_end.is_empty() {
                size as i64 - 1
            } else {
                parse_range_part(raw_end)
            };
            if start > end || start >= size as i64 {
                return Response::builder()
                    .status(StatusCode::from_u16(416).unwrap())
                    .header("Content-Range", format!("bytes */{}", size))
                    .body(Body::empty())
                    .unwrap_or_else(|_| Response::new(Body::empty()));
            }
            let end = end.min(size as i64 - 1);
            let len = (end - start + 1) as u64;
            let body = if method == &Method::HEAD {
                Body::empty()
            } else {
                match tokio::fs::File::open(&full).await {
                    Ok(mut file) => match file.seek(SeekFrom::Start(start as u64)).await {
                        Ok(_) => Body::from_stream(ReaderStream::new(file).take(len as usize)),
                        Err(e) => {
                            eprintln!("{}", e);
                            return json_error(500, "Server error");
                        }
                    },
                    Err(e) => {
                        eprintln!("{}", e);
                        return json_error(500, "Server error");
                    }
                }
            };
            return Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header("Content-Type", content_type)
                .header("Content-Length", len)
                .header(
                    "Content-Range",
                    format!("bytes {}-{}/{}", start, end, size),
                )
                .header("Accept-Ranges", "bytes")
                .header("Cache-Control", "no-cache")
                .body(body)
                .unwrap_or_else(|_| Response::new(Body::empty()));
        }
    }

    let body = if method == &Method::HEAD {
        Body::empty()
    } else {
        match tokio::fs::File::open(&full).await {
            Ok(file) => Body::from_stream(ReaderStream::new(file)),
            Err(e) => {
                eprintln!("{}", e);
                return json_error(500, "Server error");
            }
        }
    };
    Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", content_type)
        .header("Content-Length", size)
        .header("Accept-Ranges", "bytes")
        .header("Cache-Control", "no-cache")
        .body(body)
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// thumbPathFor from server.js L1352-1354.
pub fn thumb_path_for(id: &str) -> PathBuf {
    thumb_dir().join(format!("{}.jpg", id))
}

/// thumbSupported from server.js L1346-1350.
pub fn thumb_supported(item: &Item, ffmpeg_available: bool) -> bool {
    let ext = js_extname(&item.filename).to_lowercase();
    if item.kind == "video" {
        return ffmpeg_available && VIDEO_EXT.contains(&ext.as_str());
    }
    item.kind == "image" && THUMB_SUPPORTED_EXT.contains(&ext.as_str())
}

/// serveThumb from server.js L1399-1434. Generation is awaited inside the
/// request, exactly like Node (the UI retries until the file appears).
pub async fn serve_thumb(state: &AppState, id: &str, method: &Method) -> Response<Body> {
    let item = {
        let db = state.db.read().await;
        db.items.iter().find(|i| i.id == id).cloned()
    };
    let item = match item {
        Some(i) if i.kind == "image" || i.kind == "video" => i,
        _ => return json_error(404, "Not found"),
    };
    let thumb = thumb_path_for(id);
    if !thumb.exists() {
        // No ffmpeg means no video thumbnail — answer 404 quietly.
        let known_bad = state.thumb_known_bad.lock().unwrap().contains(id);
        if !thumb_supported(&item, state.ffmpeg_available) || known_bad {
            return json_error(404, "No thumbnail");
        }
        if !state.thumb_generating.lock().unwrap().contains(id) {
            let root = {
                let db = state.db.read().await;
                resolve_archive_root(&db.config)
            };
            let src = match from_stored_path(&root, &item.path) {
                Ok(p) => p,
                Err(_) => return json_error(404, "Not found"),
            };
            state.thumb_generating.lock().unwrap().insert(id.to_string());
            if item.kind == "video" {
                media::extract_video_thumb(&src, &thumb).await;
            } else {
                media::spawn_thumb_batch(&[(src, thumb.clone())]).await;
            }
            state.thumb_generating.lock().unwrap().remove(id);
        }
        if !thumb.exists() {
            state
                .thumb_known_bad
                .lock()
                .unwrap()
                .insert(id.to_string());
            return json_error(404, "No thumbnail");
        }
    }
    let meta = match tokio::fs::metadata(&thumb).await {
        Ok(m) if m.is_file() => m,
        _ => return json_error(404, "Not found"),
    };
    let body = if method == &Method::HEAD {
        Body::empty()
    } else {
        match tokio::fs::File::open(&thumb).await {
            Ok(file) => Body::from_stream(ReaderStream::new(file)),
            Err(e) => {
                eprintln!("{}", e);
                return json_error(500, "Server error");
            }
        }
    };
    Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "image/jpeg")
        .header("Content-Length", meta.len())
        .header("Cache-Control", "no-cache")
        .body(body)
        .unwrap_or_else(|_| Response::new(Body::empty()))
}