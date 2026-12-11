//! HTTP plumbing: JSON/error responses, size-limited body reading, downloads
//! and CSV export — ports of server.js L258-308 plus csvCell/itemsToCsv
//! (L310-330).

use std::path::Path;

use axum::body::Body;
use axum::http::{Response, StatusCode};
use axum::response::IntoResponse;
use serde_json::{Map, Value};

use crate::jsutil::js_to_string;
use crate::models::{Item, CSV_COLUMNS};

/// readBody default limit (server.js L289).
pub const JSON_BODY_LIMIT: usize = 4 * 1024 * 1024;
/// MAX_UPLOAD (server.js L32).
pub const MAX_UPLOAD: usize = 200 * 1024 * 1024;

/// Error kinds the top-level dispatcher maps to status codes, mirroring the
/// coded errors thrown by server.js (TOO_LARGE -> 413, BAD_JSON -> 400,
/// anything else -> 500 with console.error).
#[derive(Debug)]
pub enum AppError {
    TooLarge,
    BadJson,
    Msg(String),
}

impl From<AppError> for Response<Body> {
    fn from(err: AppError) -> Self {
        err.into_response()
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response<Body> {
        match self {
            AppError::TooLarge => send_json(413, &serde_json::json!({ "error": "File too large" })),
            AppError::BadJson => send_json(400, &serde_json::json!({ "error": "Invalid JSON body" })),
            AppError::Msg(msg) => {
                eprintln!("{}", msg);
                let message = if msg.is_empty() { "Server error" } else { msg.as_str() };
                send_json(500, &serde_json::json!({ "error": message }))
            }
        }
    }
}

/// sendJson from server.js L279-287.
pub fn send_json(status: u16, value: &Value) -> Response<Body> {
    let body = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string());
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header("Content-Type", "application/json; charset=utf-8")
        .header("Content-Length", body.len())
        .header("Cache-Control", "no-store")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// Direct JSON error response for handlers that signal their own status.
pub fn json_error(status: u16, message: &str) -> Response<Body> {
    send_json(status, &serde_json::json!({ "error": message }))
}

/// sendDownload from server.js L258-267.
pub async fn send_download(path: &Path, download_name: &str) -> Result<Response<Body>, AppError> {
    let data = tokio::fs::read(path)
        .await
        .map_err(|e| AppError::Msg(e.to_string()))?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "application/octet-stream")
        .header(
            "Content-Disposition",
            format!("attachment; filename=\"{}\"", download_name),
        )
        .header("Content-Length", data.len())
        .header("Cache-Control", "no-store")
        .body(Body::from(data))
        .unwrap_or_else(|_| Response::new(Body::empty())))
}

/// readBody from server.js L289-301: accumulate the body, rejecting anything
/// larger than the limit (Node destroys the socket at that point). axum's
/// to_bytes enforces the same cap; any failure surfaces as TOO_LARGE, which
/// is the only realistic error here (the frontend never exceeds the caps).
pub async fn read_body(body: Body, limit: usize) -> Result<Vec<u8>, AppError> {
    match axum::body::to_bytes(body, limit).await {
        Ok(bytes) => Ok(bytes.to_vec()),
        Err(_) => Err(AppError::TooLarge),
    }
}

/// readJsonBody from server.js L303-308: empty body reads as {}, invalid
/// JSON is rejected.
pub async fn read_json_body(body: Body, limit: usize) -> Result<Value, AppError> {
    let raw = read_body(body, limit).await?;
    if raw.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let text = String::from_utf8_lossy(&raw);
    serde_json::from_str::<Value>(&text).map_err(|_| AppError::BadJson)
}

/// csvCell from server.js L312-315.
pub fn csv_cell(value: &Value) -> String {
    let s = match value {
        Value::Array(items) => items
            .iter()
            .map(|v| match v {
                Value::Null => String::new(),
                other => js_to_string(other),
            })
            .collect::<Vec<_>>()
            .join("; "),
        other => js_to_string(other),
    };
    if s.contains('"') || s.contains(',') || s.contains('\r') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

fn item_csv_value(item: &Item, column: &str) -> Value {
    match column {
        "id" => Value::String(item.id.clone()),
        "filename" => Value::String(item.filename.clone()),
        "path" => Value::String(item.path.clone()),
        "title" => Value::String(item.title.clone()),
        "fandom" => Value::String(item.fandom.clone()),
        "artist" => Value::String(item.artist.clone()),
        "tags" => Value::Array(item.tags.iter().map(|t| Value::String(t.clone())).collect()),
        "rating" => serde_json::Number::from_f64(item.rating)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        "favorite" => Value::Bool(item.favorite),
        "contentRating" => Value::String(item.contentRating.clone()),
        "date" => Value::String(item.date.clone()),
        "addedAt" => Value::String(item.addedAt.clone()),
        "size" => Value::Number(item.size.into()),
        "width" => Value::Number(item.width.into()),
        "height" => Value::Number(item.height.into()),
        "mime" => Value::String(item.mime.clone()),
        "kind" => Value::String(item.kind.clone()),
        "sourceUrl" => Value::String(item.sourceUrl.clone()),
        "sourceHandle" => Value::String(item.sourceHandle.clone()),
        "sourceAuthor" => Value::String(item.sourceAuthor.clone()),
        "sourceText" => Value::String(item.sourceText.clone()),
        "note" => Value::String(item.note.clone()),
        "collectionIds" => Value::Array(
            item.collectionIds
                .iter()
                .map(|c| Value::String(c.clone()))
                .collect(),
        ),
        _ => Value::Null,
    }
}

/// itemsToCsv from server.js: header row plus one row per item, CRLF separated.
pub fn items_to_csv(items: &[Item]) -> String {
    let mut lines = vec![CSV_COLUMNS.join(",")];
    for item in items {
        let row = CSV_COLUMNS
            .iter()
            .map(|col| csv_cell(&item_csv_value(item, col)))
            .collect::<Vec<_>>()
            .join(",");
        lines.push(row);
    }
    lines.join("\r\n")
}