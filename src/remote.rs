//! Remote-import handlers — ports of server.js downloader (L1857-1862),
//! import-url (L1863-1937), link/preview + link/import (L1938-2004) and
//! find-source (L2587-2642), plus their scraping helpers. Owned by the remote
//! agent.
//!
//! Uniform signature: `(state, query, req) -> Response`; handlers read the body
//! themselves via http::read_json_body with their own size caps.
//!
//! JS semantics notes:
//! * All string coercion goes through jsutil::js_to_string (`String(x)`), with
//!   js_string_value for the `String(null) === "null"` case.
//! * There is no regex crate here, so server.js's regexes are hand-matched
//!   (scan_meta_tags, has_direct_image_extension, parse_status_path, ...).
//! * reqwest is built without the multipart feature, so the SauceNAO
//!   multipart/form-data body is assembled by hand (build_multipart).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, Response};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use url::Url;

use crate::http::{json_error, read_json_body, send_json, AppError, JSON_BODY_LIMIT};
use crate::jsutil::{js_bool, js_slice, js_to_string};
use crate::models::{Item, MEDIA_EXT};
use crate::normalize::{make_item, normalize_meta, NormalizedMeta};
use crate::paths::{
    download_dir, from_stored_path, js_extname, relative_path_for, resolve_archive_root,
    safe_segment, unique_destination,
};
use crate::router::Query;
use crate::state::AppState;
use crate::store::{file_stamp, save_data};
use crate::wiki_core::ensure_wiki_for_item;

/* ------------------------------------------------------------------ */
/* downloaderBusy (server.js L1639)                                    */
/* ------------------------------------------------------------------ */

/// Process-wide download lock. AppState has no such field, so it lives here as
/// a private static; BusyGuard mirrors the `finally { downloaderBusy = false }`
/// block of server.js L1932-1934.
static DOWNLOADER_BUSY: AtomicBool = AtomicBool::new(false);

struct BusyGuard;

impl Drop for BusyGuard {
    fn drop(&mut self) {
        DOWNLOADER_BUSY.store(false, Ordering::SeqCst);
    }
}

/// crypto.randomBytes(n).toString('hex').
fn rand_hex(bytes: usize) -> String {
    let s = uuid::Uuid::new_v4().simple().to_string();
    s.chars().take(bytes * 2).collect()
}

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// crypto.createHash('sha256').update(buffer).digest('hex').
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(HEX_DIGITS[(byte >> 4) as usize] as char);
        out.push(HEX_DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/* ------------------------------------------------------------------ */
/* GET /api/downloader — server.js L1857-1862                          */
/* ------------------------------------------------------------------ */

/// GET /api/downloader — server.js L1857-1862.
pub async fn downloader(_state: &AppState, _query: &Query, _req: Request<Body>) -> Response<Body> {
    let (gallery_dl, yt_dlp) = tokio::join!(detect_downloader("gallery-dl"), detect_downloader("yt-dlp"));
    send_json(200, &json!({ "ok": true, "galleryDl": gallery_dl, "ytDlp": yt_dlp }))
}

/// detectDownloader from server.js L1663-1710: run `<name> --version`, capture
/// stdout into a temp log file; found:false when the spawn fails, exits
/// non-zero, or takes over 10 seconds.
async fn detect_downloader(name: &str) -> Value {
    let not_found = json!({ "found": false });
    let dir = download_dir();
    let log_path = dir.join(format!(".detect-{}.log", rand_hex(4)));
    let log_file = std::fs::create_dir_all(&dir).ok().and_then(|_| {
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&log_path)
            .ok()
    });
    let stdout = match log_file {
        Some(file) => Stdio::from(file),
        None => Stdio::null(),
    };
    let mut cmd = tokio::process::Command::new(name);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // windowsHide: true
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => {
            let _ = std::fs::remove_file(&log_path);
            return not_found;
        }
    };
    let status = match tokio::time::timeout(Duration::from_secs(10), child.wait()).await {
        Ok(Ok(status)) => status,
        _ => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let _ = std::fs::remove_file(&log_path);
            return not_found;
        }
    };
    let version = if status.success() {
        std::fs::read_to_string(&log_path)
            .ok()
            .and_then(|text| {
                text.split('\n')
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    let _ = std::fs::remove_file(&log_path);
    if !status.success() {
        return not_found;
    }
    if version.is_empty() {
        json!({ "found": true })
    } else {
        json!({ "found": true, "version": js_slice(&version, 120).to_string() })
    }
}

/* ------------------------------------------------------------------ */
/* POST /api/import-url — server.js L1863-1937                         */
/* ------------------------------------------------------------------ */

/// POST /api/import-url — server.js L1863-1937.
pub async fn import_url(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    if DOWNLOADER_BUSY.load(Ordering::SeqCst) {
        return json_error(409, "A download is already running — wait for it to finish");
    }
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    let tool = match body.get("tool").and_then(Value::as_str) {
        Some("yt-dlp") => "yt-dlp",
        Some("gallery-dl") => "gallery-dl",
        _ => return json_error(400, "Tool must be \"gallery-dl\" or \"yt-dlp\""),
    };
    let url_input = match body.get("url") {
        Some(value) if js_bool(value) => js_to_string(value),
        _ => String::new(),
    };
    let target = match Url::parse(url_input.trim()) {
        Ok(url) => url,
        Err(_) => return json_error(400, "That does not look like a URL"),
    };
    if target.scheme() != "http" && target.scheme() != "https" {
        return json_error(400, "Only http(s) links can be downloaded");
    }
    let detected = detect_downloader(tool).await;
    if !js_bool(detected.get("found").unwrap_or(&Value::Null)) {
        return json_error(
            400,
            &format!(
                "{} was not found on PATH. Install it (e.g. \"pip install {}\") to use URL downloads.",
                tool, tool
            ),
        );
    }
    DOWNLOADER_BUSY.store(true, Ordering::SeqCst);
    let _guard = BusyGuard;
    let work_dir = download_dir().join(format!("{}-{}", file_stamp(), rand_hex(3)));
    if let Err(error) = tokio::fs::create_dir_all(&work_dir).await {
        return AppError::Msg(error.to_string()).into();
    }
    let args: Vec<&str> = if tool == "yt-dlp" {
        vec!["--write-info-json", "--no-playlist", target.as_str()]
    } else {
        vec!["--write-metadata", target.as_str()]
    };
    let run = run_downloader(tool, &args, &work_dir, &work_dir.join("downloader.log")).await;
    let mut files: Vec<PathBuf> = Vec::new();
    if let Err(error) = scan_media_folder(&work_dir, true, 0, &mut files).await {
        return error.into();
    }
    if files.is_empty() {
        let _ = tokio::fs::remove_dir_all(&work_dir).await;
        if run.code != Some(0) {
            let tail = if run.tail.is_empty() { String::new() } else { format!(": {}", run.tail) };
            return json_error(502, &format!("{} failed{}", tool, tail));
        }
        return json_error(400, "The download finished but no media files were found");
    }
    let mut sidecars: HashMap<String, Value> = HashMap::new();
    collect_sidecars(&work_dir, &mut sidecars, 0).await;
    let target_href = target.as_str().to_string();
    enum FileOutcome {
        Duplicate,
        Imported(Item),
    }
    let mut imported: Vec<Item> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut duplicates = 0usize;
    {
        let mut db = state.db.write().await;
        let root = resolve_archive_root(&db.config);
        for file in &files {
            let file_name = file
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            let outcome: Result<FileOutcome, String> = async {
                let content = tokio::fs::read(file).await.map_err(|error| error.to_string())?;
                let hash = sha256_hex(&content);
                let duplicate = db.config.duplicateHandling == Value::String("skip".to_string())
                    && db.items.iter().any(|item| item.hash == hash);
                if duplicate {
                    return Ok(FileOutcome::Duplicate);
                }
                let filename = safe_segment(&file_name, "untitled");
                let stem = file_stem(&file_name);
                let side_raw = sidecars
                    .get(&file_name)
                    .or_else(|| sidecars.get(&format!("{}.info", stem)))
                    .or_else(|| sidecars.get(&stem))
                    .cloned()
                    .unwrap_or(Value::Object(Map::new()));
                let side = sidecar_to_meta(&side_raw);
                let title = if side.title.is_empty() { file_stem(&filename) } else { side.title.clone() };
                let meta_input = json!({
                    "title": title,
                    "fandom": side.fandom,
                    "artist": side.artist,
                    "tags": side.tags,
                    "date": side.date,
                    "contentRating": if side.content_rating.is_empty() { Value::Null } else { Value::String(side.content_rating.clone()) },
                });
                let normalized = normalize_meta(&meta_input, &mut db.config, &state.config_dirty);
                let meta = meta_from_normalized(&normalized);
                let relative = relative_path_for(&meta, &filename, &db.config);
                let full = unique_destination(&root, &relative)?;
                if let Some(parent) = full.parent() {
                    tokio::fs::create_dir_all(parent).await.map_err(|error| error.to_string())?;
                }
                let file_stat = tokio::fs::metadata(file).await.map_err(|error| error.to_string())?;
                tokio::fs::copy(file, &full).await.map_err(|error| error.to_string())?;
                let mut extra = Map::new();
                extra.insert("size".to_string(), Value::Number(file_stat.len().into()));
                extra.insert("hash".to_string(), Value::String(hash));
                extra.insert(
                    "sourceUrl".to_string(),
                    Value::String(if side.source_url.is_empty() {
                        target_href.clone()
                    } else {
                        side.source_url.clone()
                    }),
                );
                extra.insert("sourceAuthor".to_string(), Value::String(side.artist.clone()));
                let item = make_item(&meta, &filename, &full, &root, &extra, &mut db.config, &state.config_dirty);
                db.items.insert(0, item.clone());
                ensure_wiki_for_item(&mut db, &meta, &json!({}));
                Ok(FileOutcome::Imported(item))
            }
            .await;
            match outcome {
                Ok(FileOutcome::Duplicate) => duplicates += 1,
                Ok(FileOutcome::Imported(item)) => imported.push(item),
                Err(message) => errors.push(json!({ "file": file_name, "error": message })),
            }
        }
    }
    let _ = tokio::fs::remove_dir_all(&work_dir).await;
    if !imported.is_empty() {
        if let Err(message) = save_data(state).await {
            return AppError::Msg(message).into();
        }
    }
    crate::media::queue_thumbs(state, &imported);
    crate::media::queue_phashes(state, &imported);
    let warning = if run.code != Some(0) {
        let code = match run.code {
            Some(code) => code.to_string(),
            None => "null".to_string(),
        };
        format!("{} exited with code {}; imported what it managed to download", tool, code)
    } else {
        String::new()
    };
    send_json(200, &json!({
        "ok": true,
        "imported": imported.len(),
        "duplicates": duplicates,
        "errors": errors,
        "tool": tool,
        "warning": warning,
    }))
}

struct DownloaderRun {
    code: Option<i32>,
    tail: String,
}

/// runDownloader from server.js L1712-1762: spawn with cwd + stdio redirected
/// into the log file; 10-minute cap; tail = last 3 non-empty log lines joined
/// with " | " (max 400 chars).
async fn run_downloader(command: &str, args: &[&str], cwd: &Path, log_path: &Path) -> DownloaderRun {
    let (stdout, stderr) = match std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(log_path)
    {
        Ok(file) => match file.try_clone() {
            Ok(clone) => (Stdio::from(file), Stdio::from(clone)),
            Err(_) => (Stdio::from(file), Stdio::null()),
        },
        Err(_) => (Stdio::null(), Stdio::null()),
    };
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // windowsHide: true
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => {
            return DownloaderRun {
                code: Some(-1),
                tail: "Could not start the downloader".to_string(),
            };
        }
    };
    let code = match tokio::time::timeout(Duration::from_secs(600), child.wait()).await {
        Ok(Ok(status)) => status.code(),
        Ok(Err(_)) => Some(-1),
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return DownloaderRun {
                code: None,
                tail: "The download timed out after 10 minutes and was cancelled".to_string(),
            };
        }
    };
    let mut tail = String::new();
    if let Ok(text) = std::fs::read_to_string(log_path) {
        let lines: Vec<&str> = text
            .split('\n')
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let start = lines.len().saturating_sub(3);
        tail = js_slice(&lines[start..].join(" | "), 400).to_string();
    }
    DownloaderRun { code, tail }
}


/// `path.join` normalizes its result (win32: backslash-separated, duplicate
/// separators collapsed, `.` segments dropped, `..` resolved lexically,
/// leading `\\` / UNC prefix kept). `PathBuf::join` preserves the input's
/// separator style, so scan output must be normalized to stay equal to the
/// Node server's `sourcePath` strings and error payloads.
fn normalize_win_path(raw: &str) -> String {
    let s = raw.replace('/', "\\");
    let unc = s.starts_with("\\\\");
    let leading = s.starts_with('\\');
    let mut out: Vec<String> = Vec::new();
    for seg in s.split('\\') {
        match seg {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|p| p != "..") {
                    out.pop();
                } else {
                    out.push("..".to_string());
                }
            }
            seg => out.push(seg.to_string()),
        }
    }
    let joined = out.join("\\");
    if unc {
        format!("\\\\{}", joined)
    } else if leading && !joined.is_empty() {
        format!("\\{}", joined)
    } else {
        joined
    }
}
/// scanMediaFolder from server.js L1040-1049 (depth cap 10; readdir errors
/// propagate).
pub(crate) async fn scan_media_folder(
    dir: &Path,
    recursive: bool,
    depth: usize,
    out: &mut Vec<PathBuf>,
) -> Result<(), AppError> {
    if depth > 10 {
        return Ok(());
    }
    let mut read_dir = match tokio::fs::read_dir(dir).await {
        Ok(read_dir) => read_dir,
        Err(error) => return Err(AppError::Msg(error.to_string())),
    };
    let mut entries = Vec::new();
    while let Some(entry) = read_dir.next_entry().await.transpose() {
        entries.push(entry.map_err(|error| AppError::Msg(error.to_string()))?);
    }
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        let full = PathBuf::from(normalize_win_path(&format!(
            "{}\\{}",
            dir.to_string_lossy(),
            name
        )));
        let is_dir = entry.file_type().await.map(|file_type| file_type.is_dir()).unwrap_or(false);
        if is_dir {
            if recursive {
                Box::pin(scan_media_folder(&full, recursive, depth + 1, out)).await?;
            }
        } else if MEDIA_EXT.contains(&js_extname(&name).to_lowercase().as_str()) {
            out.push(full);
        }
    }
    Ok(())
}

/// collectSidecars from server.js L1641-1661: recurse up to depth 6, parse
/// every *.json file, keep plain objects keyed by basename minus ".json".
async fn collect_sidecars(dir: &Path, out: &mut HashMap<String, Value>, depth: usize) {
    if depth > 6 {
        return;
    }
    let mut read_dir = match tokio::fs::read_dir(dir).await {
        Ok(read_dir) => read_dir,
        Err(_) => return,
    };
    let mut entries = Vec::new();
    while let Ok(Some(entry)) = read_dir.next_entry().await {
        entries.push(entry);
    }
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        let full = dir.join(&name);
        let file_type = entry.file_type().await;
        let is_dir = matches!(&file_type, Ok(file_type) if file_type.is_dir());
        let is_file = matches!(&file_type, Ok(file_type) if file_type.is_file());
        if is_dir {
            Box::pin(collect_sidecars(&full, out, depth + 1)).await;
        } else if is_file && js_extname(&name).to_lowercase() == ".json" {
            if let Ok(text) = tokio::fs::read_to_string(&full).await {
                if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) {
                    let key = name.strip_suffix(".json").map(str::to_string).unwrap_or(name);
                    out.insert(key, Value::Object(map));
                }
            }
        }
    }
}

/// sidecarToMeta from server.js L1600-1637 (str/firstOf helpers included).
struct SidecarMeta {
    title: String,
    artist: String,
    fandom: String,
    tags: Vec<Value>,
    date: Value,
    content_rating: String,
    source_url: String,
}

fn sidecar_str(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Array(_) => String::new(),
        Value::Object(map) => {
            for key in ["name", "username", "screen_name", "fullname"] {
                if let Some(inner) = map.get(key) {
                    if js_bool(inner) {
                        return js_to_string(inner).trim().to_string();
                    }
                }
            }
            String::new()
        }
        other => js_to_string(other).trim().to_string(),
    }
}

fn first_of(values: &[&Value]) -> Value {
    for value in values {
        if !value.is_null() && !js_to_string(value).trim().is_empty() {
            return (*value).clone();
        }
    }
    Value::String(String::new())
}

fn sidecar_to_meta(raw: &Value) -> SidecarMeta {
    let tags = match raw.get("tags") {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.keys().map(|key| Value::String(key.clone())).collect(),
        _ => Vec::new(),
    };
    let rating = {
        let raw_rating = raw.get("rating").unwrap_or(&Value::Null);
        let rating = if js_bool(raw_rating) { js_to_string(raw_rating) } else { String::new() };
        match rating.to_lowercase().as_str() {
            "e" => "explicit",
            "q" => "suggestive",
            "s" => "safe",
            "g" => "safe",
            "general" => "safe",
            "safe" => "safe",
            "suggestive" => "suggestive",
            "questionable" => "suggestive",
            "explicit" => "explicit",
            _ => "",
        }
        .to_string()
    };
    SidecarMeta {
        title: sidecar_str(&first_of(&[
            raw.get("title").unwrap_or(&Value::Null),
            raw.get("fulltitle").unwrap_or(&Value::Null),
            raw.get("full_title").unwrap_or(&Value::Null),
            raw.get("head").unwrap_or(&Value::Null),
        ])),
        artist: sidecar_str(&first_of(&[
            raw.get("artist").unwrap_or(&Value::Null),
            raw.get("author").unwrap_or(&Value::Null),
            raw.get("uploader").unwrap_or(&Value::Null),
            raw.get("creator").unwrap_or(&Value::Null),
        ])),
        fandom: sidecar_str(&first_of(&[
            raw.get("fandom").unwrap_or(&Value::Null),
            raw.get("copyright").unwrap_or(&Value::Null),
            raw.get("series").unwrap_or(&Value::Null),
            raw.get("circle").unwrap_or(&Value::Null),
            raw.get("playlist").unwrap_or(&Value::Null),
        ])),
        tags,
        date: first_of(&[
            raw.get("date").unwrap_or(&Value::Null),
            raw.get("created_at").unwrap_or(&Value::Null),
            raw.get("uploaded_at").unwrap_or(&Value::Null),
            raw.get("upload_date").unwrap_or(&Value::Null),
            raw.get("pubdate").unwrap_or(&Value::Null),
            raw.get("timestamp").unwrap_or(&Value::Null),
            raw.get("year").unwrap_or(&Value::Null),
        ]),
        content_rating: rating,
        source_url: sidecar_str(&first_of(&[
            raw.get("url").unwrap_or(&Value::Null),
            raw.get("webpage_url").unwrap_or(&Value::Null),
            raw.get("page_url").unwrap_or(&Value::Null),
            raw.get("source").unwrap_or(&Value::Null),
            raw.get("post_url").unwrap_or(&Value::Null),
            raw.get("archive_url").unwrap_or(&Value::Null),
        ])),
    }
}

/* ------------------------------------------------------------------ */
/* JS value helpers shared by the link resolver                        */
/* ------------------------------------------------------------------ */

/// `String(value)` — identical to js_to_string except for null, which becomes
/// "null" in JS.
fn js_string_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        other => js_to_string(other),
    }
}

/// `path.parse(name).name` — basename minus the extension.
pub(crate) fn file_stem(name: &str) -> String {
    let ext = js_extname(name);
    if ext.is_empty() {
        name.to_string()
    } else {
        name[..name.len() - ext.len()].to_string()
    }
}

/// Rebuild the normalized meta as a plain JSON object so it can feed
/// relativePathFor / makeItem / ensureWikiForItem (server.js passes the
/// normalizeMeta output object straight through).
pub(crate) fn meta_from_normalized(normalized: &NormalizedMeta) -> Value {
    json!({
        "title": normalized.title,
        "fandom": normalized.fandom,
        "artist": normalized.artist,
        "tags": normalized.tags,
        "rating": normalized.rating,
        "favorite": normalized.favorite,
        "note": normalized.note,
        "date": normalized.date,
        "contentRating": normalized.content_rating,
    })
}

/// app_error_message: the `.message` of a thrown error, for per-item error
/// lists (server.js pushes `error.message` into errors[]).
fn app_error_message(error: &AppError) -> String {
    match error {
        AppError::TooLarge => "File too large".to_string(),
        AppError::BadJson => "Invalid JSON body".to_string(),
        AppError::Msg(message) => message.clone(),
    }
}

/* ------------------------------------------------------------------ */
/* Remote fetching + link resolution (server.js L1060-1227)            */
/* ------------------------------------------------------------------ */

const REMOTE_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36 ArtArchive/1.0";
const REMOTE_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8";
const REMOTE_TIMEOUT_SECONDS: u64 = 25;
const MAX_REMOTE_BYTES: u64 = 120 * 1024 * 1024;

fn remote_client() -> Result<reqwest::Client, AppError> {
    reqwest::Client::builder()
        .user_agent(REMOTE_UA)
        .timeout(Duration::from_secs(REMOTE_TIMEOUT_SECONDS))
        .build()
        .map_err(|error| AppError::Msg(error.to_string()))
}

/// Node maps AbortSignal.timeout aborts to a TimeoutError whose message is
/// "The operation was aborted due to timeout"; everything else surfaces as
/// undici's "fetch failed".
fn remote_error(error: &reqwest::Error) -> AppError {
    if error.is_timeout() {
        AppError::Msg("The operation was aborted due to timeout".to_string())
    } else {
        AppError::Msg("fetch failed".to_string())
    }
}

/// fetchRemote(url) — text mode (server.js L1121-1131).
async fn fetch_remote_text(url: &str) -> Result<String, AppError> {
    let client = remote_client()?;
    let response = client
        .get(url)
        .header(reqwest::header::ACCEPT, REMOTE_ACCEPT)
        .send()
        .await
        .map_err(|error| remote_error(&error))?;
    if !response.status().is_success() {
        return Err(AppError::Msg(format!(
            "Remote site returned HTTP {}",
            response.status().as_u16()
        )));
    }
    response.text().await.map_err(|error| AppError::Msg(error.to_string()))
}

pub(crate) struct RemoteBuffer {
    pub(crate) buffer: Vec<u8>,
    pub(crate) mime: String,
}

/// fetchRemote(url, true) — buffer mode (server.js L1132-1137): declared
/// content-length pre-check, empty/oversize guards, lowercased mime without
/// parameters.
pub(crate) async fn fetch_remote_buffer(url: &str) -> Result<RemoteBuffer, AppError> {
    let client = remote_client()?;
    let response = client
        .get(url)
        .header(reqwest::header::ACCEPT, REMOTE_ACCEPT)
        .send()
        .await
        .map_err(|error| remote_error(&error))?;
    if !response.status().is_success() {
        return Err(AppError::Msg(format!(
            "Remote site returned HTTP {}",
            response.status().as_u16()
        )));
    }
    let declared: i64 = response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(0);
    if declared > MAX_REMOTE_BYTES as i64 {
        return Err(AppError::Msg("Remote file is too large".to_string()));
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let bytes = response.bytes().await.map_err(|error| AppError::Msg(error.to_string()))?;
    if bytes.is_empty() {
        return Err(AppError::Msg("Remote file is empty".to_string()));
    }
    if bytes.len() as u64 > MAX_REMOTE_BYTES {
        return Err(AppError::Msg("Remote file is too large".to_string()));
    }
    Ok(RemoteBuffer {
        buffer: bytes.to_vec(),
        mime,
    })
}

/// assertPublicUrl from server.js L1069-1081.
pub(crate) fn assert_public_url(raw: &Value) -> Result<Url, AppError> {
    let url = Url::parse(js_string_value(raw).trim())
        .map_err(|_| AppError::Msg("That does not look like a valid URL".to_string()))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(AppError::Msg("Only http and https links are supported".to_string()));
    }
    // WHATWG hostname() has no brackets; the url crate may include them.
    let host = url
        .host_str()
        .unwrap_or("")
        .to_lowercase()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    if is_private_host(&host) {
        return Err(AppError::Msg("Local and private addresses are not allowed".to_string()));
    }
    Ok(url)
}

fn is_private_host(host: &str) -> bool {
    if host == "localhost" || host == "::1" {
        return true;
    }
    if host.ends_with(".localhost") || host.ends_with(".local") {
        return true;
    }
    if host.starts_with("127.")
        || host.starts_with("10.")
        || host.starts_with("192.168.")
        || host.starts_with("169.254.")
    {
        return true;
    }
    if let Some(rest) = host.strip_prefix("172.") {
        if let Some(dot) = rest.find('.') {
            let segment = &rest[..dot];
            let bytes = segment.as_bytes();
            let matches = bytes.len() == 2
                && match bytes[0] {
                    b'1' => matches!(bytes[1], b'6'..=b'9'),
                    b'2' => bytes[1].is_ascii_digit(),
                    b'3' => matches!(bytes[1], b'0' | b'1'),
                    _ => false,
                };
            if matches {
                return true;
            }
        }
    }
    false
}

/// Case-insensitive `haystack.find(needle)` starting at byte offset `start`
/// (needles used here are ASCII, so byte indices are always char boundaries).
fn find_ignore_ascii_case(haystack: &str, needle: &str, start: usize) -> Option<usize> {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    for pos in start..=(haystack.len() - needle.len()) {
        if haystack[pos..pos + needle.len()].eq_ignore_ascii_case(needle) {
            return Some(pos);
        }
    }
    None
}

/// `text.replaceAll(from, to)` with case-insensitive matching.
fn replace_ignore_ascii_case(text: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        match find_ignore_ascii_case(rest, from, 0) {
            Some(pos) => {
                out.push_str(&rest[..pos]);
                out.push_str(to);
                rest = &rest[pos + from.len()..];
            }
            None => {
                out.push_str(rest);
                break;
            }
        }
    }
    out
}

/// decodeEntities from server.js L1083-1088. server.js would throw a
/// RangeError on out-of-range/surrogate code points; dropping those entities
/// keeps imports alive instead (documented divergence).
fn decode_entities(text: &str) -> String {
    let mut s = replace_ignore_ascii_case(text, "&amp;", "&");
    s = replace_ignore_ascii_case(&s, "&quot;", "\"");
    s = replace_ignore_ascii_case(&s, "&#39;", "'");
    s = replace_ignore_ascii_case(&s, "&apos;", "'");
    s = replace_ignore_ascii_case(&s, "&lt;", "<");
    s = replace_ignore_ascii_case(&s, "&gt;", ">");
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' && i + 1 < bytes.len() && bytes[i + 1] == b'#' {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 2 && j < bytes.len() && bytes[j] == b';' {
                if let Ok(code) = s[i + 2..j].parse::<u32>() {
                    if let Some(ch) = char::from_u32(code) {
                        out.push(ch);
                    }
                }
                i = j + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// htmlMeta from server.js L1090-1099: for each key, prefer a `<meta>` whose
/// property/name attr comes before its content attr (regex A), else one where
/// content comes first (regex B). An empty captured value counts as a miss and
/// the next key is tried.
fn html_meta(html: &str, keys: &[&str]) -> String {
    for key in keys {
        if let Some(hit) = meta_match(html, key) {
            if !hit.is_empty() {
                return decode_entities(&hit).trim().to_string();
            }
        }
    }
    String::new()
}

#[derive(Clone, Copy, PartialEq)]
enum MetaAttrKind {
    Content,
    PropertyOrName,
}

/// `a || b` for the two htmlMeta regexes.
fn meta_match(html: &str, key: &str) -> Option<String> {
    if let Some(value) = scan_meta_tags(html, key, true) {
        return Some(value);
    }
    scan_meta_tags(html, key, false)
}

/// Walk `<meta>` tags in document order; for the first tag matching the
/// pattern, return the captured content value (possibly empty).
fn scan_meta_tags(html: &str, key: &str, attr_first: bool) -> Option<String> {
    let mut search = 0usize;
    while let Some(rel) = find_ignore_ascii_case(html, "<meta", search) {
        let tag_start = rel + "<meta".len();
        let Some(gt) = html[tag_start..].find('>') else { break };
        let tag_end = tag_start + gt;
        let tag = &html[tag_start..tag_end];
        search = tag_end + 1;
        let attrs = scan_meta_attrs(tag);
        if attr_first {
            // key attr first, then a content attr after it (regex A).
            for (i, (kind_i, value_i, _, end_i)) in attrs.iter().enumerate() {
                if *kind_i != MetaAttrKind::PropertyOrName || !value_i.eq_ignore_ascii_case(key) {
                    continue;
                }
                for (kind_j, value_j, start_j, _) in attrs.iter().skip(i + 1) {
                    if *kind_j == MetaAttrKind::Content && *start_j > *end_i {
                        return Some(value_j.clone());
                    }
                }
            }
        } else {
            // content attr first, then the key attr after it (regex B).
            for (i, (kind_i, value_i, _, end_i)) in attrs.iter().enumerate() {
                if *kind_i != MetaAttrKind::Content {
                    continue;
                }
                for (kind_j, value_j, start_j, _) in attrs.iter().skip(i + 1) {
                    if *kind_j == MetaAttrKind::PropertyOrName
                        && value_j.eq_ignore_ascii_case(key)
                        && *start_j > *end_i
                    {
                        return Some(value_i.clone());
                    }
                }
            }
        }
    }
    None
}

/// Collect `(kind, value, value_start, value_after_quote)` for every
/// `content=` / `property=` / `name=` attr inside one `<meta>` tag body.
fn scan_meta_attrs(tag: &str) -> Vec<(MetaAttrKind, String, usize, usize)> {
    let mut out = Vec::new();
    let bytes = tag.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let rest = &tag[pos..];
        let rest_lower = rest.to_ascii_lowercase();
        let mut best: Option<(usize, MetaAttrKind, usize)> = None;
        for (needle, kind) in [
            ("content=", MetaAttrKind::Content),
            ("property=", MetaAttrKind::PropertyOrName),
            ("name=", MetaAttrKind::PropertyOrName),
        ] {
            if let Some(offset) = rest_lower.find(needle) {
                if best.map_or(true, |(best_offset, _, _)| offset < best_offset) {
                    best = Some((offset, kind, needle.len()));
                }
            }
        }
        let Some((offset, kind, needle_len)) = best else { break };
        let value_start = pos + offset + needle_len;
        if value_start < bytes.len() && (bytes[value_start] == b'"' || bytes[value_start] == b'\'') {
            let mut j = value_start + 1;
            while j < bytes.len() && bytes[j] != b'"' && bytes[j] != b'\'' {
                j += 1;
            }
            if j < bytes.len() {
                out.push((kind, tag[value_start + 1..j].to_string(), value_start, j + 1));
                pos = j + 1;
                continue;
            }
        }
        // Malformed attr value: step one byte and keep scanning.
        pos += 1;
    }
    out
}

/// mediaUrlFor from server.js L1101-1107.
fn media_url_for(url: &str) -> String {
    match Url::parse(url) {
        Ok(mut parsed) => {
            if parsed.host_str() == Some("pbs.twimg.com") {
                let has_name = parsed.query_pairs().any(|(key, _)| key == "name");
                if has_name {
                    let mut rebuilt: Vec<(String, String)> = Vec::new();
                    let mut replaced = false;
                    for (key, value) in parsed.query_pairs() {
                        if key == "name" {
                            if !replaced {
                                rebuilt.push((key.into_owned(), "orig".to_string()));
                                replaced = true;
                            }
                        } else {
                            rebuilt.push((key.into_owned(), value.into_owned()));
                        }
                    }
                    parsed.query_pairs_mut().clear();
                    for (key, value) in rebuilt {
                        parsed.query_pairs_mut().append_pair(&key, &value);
                    }
                }
            }
            parsed.to_string()
        }
        Err(_) => url.to_string(),
    }
}

/// parseTweetUrl from server.js L1109-1119.
pub(crate) struct TweetRef {
    handle: String,
    id: String,
    canonical: String,
}

pub(crate) fn parse_tweet_url(url: &Url) -> Option<TweetRef> {
    let lowered = url.host_str().unwrap_or("").to_lowercase();
    let host = lowered.strip_prefix("www.").unwrap_or(&lowered);
    let bases = [
        "twitter.com",
        "x.com",
        "fxtwitter.com",
        "fixupx.com",
        "vxtwitter.com",
        "fixvx.com",
    ];
    let host_ok = bases
        .iter()
        .any(|base| host == *base || host.ends_with(&format!(".{}", base)));
    let pathname = url.path();
    if let Some((segment, id)) = parse_status_path(pathname) {
        if host_ok {
            let decoded = decode_uri_component(&segment);
            let handle = decoded.strip_prefix('@').map(str::to_string).unwrap_or(decoded);
            let canonical = format!("https://x.com/{}/status/{}", handle, id);
            return Some(TweetRef {
                handle,
                id,
                canonical,
            });
        }
    }
    if let Some(id) = parse_short_path(pathname) {
        let canonical = format!("https://x.com/i/web/status/{}", id);
        return Some(TweetRef {
            handle: String::new(),
            id,
            canonical,
        });
    }
    None
}

/// `/^\/([^/]+)\/status(?:es)?\/(\d+)/i`
fn parse_status_path(pathname: &str) -> Option<(String, String)> {
    let rest = pathname.strip_prefix('/')?;
    let (segment, after_segment) = rest.split_once('/')?;
    if segment.is_empty() {
        return None;
    }
    let (word, after_word) = match after_segment.split_once('/') {
        Some(pair) => pair,
        None => return None,
    };
    if !word.eq_ignore_ascii_case("status") && !word.eq_ignore_ascii_case("statuses") {
        return None;
    }
    let id: String = after_word.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if id.is_empty() {
        return None;
    }
    Some((segment.to_string(), id))
}

/// `/^\/i\/(?:web|status)\/(\d+)/i` — note: no host restriction in server.js.
fn parse_short_path(pathname: &str) -> Option<String> {
    let rest = pathname.strip_prefix('/')?;
    let (segment, after_segment) = rest.split_once('/')?;
    if !segment.eq_ignore_ascii_case("i") {
        return None;
    }
    let (word, after_word) = match after_segment.split_once('/') {
        Some(pair) => pair,
        None => return None,
    };
    if !word.eq_ignore_ascii_case("web") && !word.eq_ignore_ascii_case("status") {
        return None;
    }
    let id: String = after_word.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if id.is_empty() {
        return None;
    }
    Some(id)
}

/// decodeURIComponent (percent-decoding only; malformed sequences are kept
/// literally instead of throwing, and invalid UTF-8 is replaced).
fn decode_uri_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(byte) = hex_byte(bytes[i + 1], bytes[i + 2]) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_byte(high: u8, low: u8) -> Option<u8> {
    let high = (high as char).to_digit(16)?;
    let low = (low as char).to_digit(16)?;
    Some((high * 16 + low) as u8)
}

/// encodeURIComponent (the unreserved set only).
fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{:02X}", byte)),
        }
    }
    out
}

pub(crate) struct LinkInfo {
    platform: Value,
    source_url: Value,
    handle: Value,
    author_name: Value,
    text: String,
    posted_at: Value,
    images: Vec<Value>,
    resolver: Value,
}

/// resolveLink from server.js L1154-1213.
pub(crate) async fn resolve_link(raw: &Value) -> Result<LinkInfo, AppError> {
    let url = assert_public_url(raw)?;
    if let Some(tweet) = parse_tweet_url(&url) {
        let handle_part = if tweet.handle.is_empty() { "i".to_string() } else { tweet.handle.clone() };
        let api_url = format!(
            "https://api.fxtwitter.com/{}/status/{}",
            encode_uri_component(&handle_part),
            tweet.id
        );
        let mut payload: Option<Value> = None;
        if let Ok(text) = fetch_remote_text(&api_url).await {
            if let Ok(json) = serde_json::from_str::<Value>(&text) {
                let code_ok = json.get("code").and_then(Value::as_i64) == Some(200);
                let tweet_field = json.get("tweet");
                if code_ok && tweet_field.map(js_bool).unwrap_or(false) {
                    payload = tweet_field.cloned();
                }
            }
        }
        if let Some(payload) = payload {
            return Ok(fxtwitter_link_info(&payload, &tweet));
        }
        let scraped = match scrape_page(Url::parse(&tweet.canonical).ok()).await {
            Ok(scraped) => scraped,
            Err(error) => {
                return Err(AppError::Msg(format!(
                    "Could not load that post. {}",
                    app_error_message(&error)
                )));
            }
        };
        return Ok(LinkInfo {
            platform: Value::String("twitter".to_string()),
            source_url: Value::String(tweet.canonical.clone()),
            handle: scraped.handle,
            author_name: scraped.author_name,
            text: scraped.text,
            posted_at: scraped.posted_at,
            images: scraped.images,
            resolver: Value::String("page".to_string()),
        });
    }
    if has_direct_image_extension(&url) {
        let url_string = url.to_string();
        let mut image = Map::new();
        image.insert("url".to_string(), Value::String(url_string.clone()));
        image.insert("kind".to_string(), Value::String("image".to_string()));
        return Ok(LinkInfo {
            platform: Value::String("image".to_string()),
            source_url: Value::String(url_string.clone()),
            handle: Value::String(String::new()),
            author_name: Value::String(String::new()),
            text: String::new(),
            posted_at: Value::String(String::new()),
            images: vec![Value::Object(image)],
            resolver: Value::String("direct".to_string()),
        });
    }
    scrape_page(Some(url)).await
}

async fn scrape_page(url: Option<Url>) -> Result<LinkInfo, AppError> {
    async {
        let url = match url {
            Some(url) => url,
            None => return Err(AppError::Msg("Invalid URL".to_string())),
        };
        let html = fetch_remote_text(url.as_str()).await?;
        let image = html_meta(&html, &["og:image", "twitter:image", "twitter:image:src"]);
        let title = html_meta(&html, &["og:title", "twitter:title", "title"]);
        let creator = {
            let creator = html_meta(&html, &["twitter:creator", "article:author"]);
            creator.strip_prefix('@').map(str::to_string).unwrap_or(creator)
        };
        let description = html_meta(&html, &["og:description", "twitter:description", "description"]);
        let mut images: Vec<Value> = Vec::new();
        if !image.is_empty() && !image.contains("/profile_images/") {
            let mut entry = Map::new();
            entry.insert("url".to_string(), Value::String(media_url_for(&image)));
            entry.insert("kind".to_string(), Value::String("image".to_string()));
            entry.insert("thumb".to_string(), Value::String(image));
            images.push(Value::Object(entry));
        }
        Ok(LinkInfo {
            platform: Value::String("web".to_string()),
            source_url: Value::String(url.to_string()),
            handle: Value::String(creator),
            author_name: Value::String(String::new()),
            text: if !description.is_empty() {
                description
            } else if !title.is_empty() {
                title
            } else {
                String::new()
            },
            posted_at: Value::String(String::new()),
            images,
            resolver: Value::String("page".to_string()),
        })
    }
    .await
}

/// fxtwitter payload branch of resolveLink (server.js L1166-1196).
fn fxtwitter_link_info(payload: &Value, tweet: &TweetRef) -> LinkInfo {
    let media = payload.get("media").filter(|value| js_bool(value)).cloned().unwrap_or(Value::Object(Map::new()));
    let mut entries: Vec<Value> = Vec::new();
    for source in ["photos", "all"] {
        let list = match media.get(source) {
            Some(value) if js_bool(value) => value,
            _ => continue,
        };
        let items = match list.as_array() {
            Some(items) => items,
            None => continue,
        };
        for item in items {
            if !js_bool(item) {
                continue;
            }
            let item_url = item.get("url");
            if !item_url.map(js_bool).unwrap_or(false) {
                continue;
            }
            let item_type = item.get("type").and_then(Value::as_str);
            if item_type != Some("photo") && item_type != Some("gif") {
                continue;
            }
            let mut entry = Map::new();
            entry.insert(
                "url".to_string(),
                Value::String(media_url_for(&js_string_value(item_url.unwrap()))),
            );
            entry.insert("kind".to_string(), Value::String("image".to_string()));
            entry.insert("thumb".to_string(), item_url.cloned().unwrap());
            if let Some(width) = item.get("width") {
                entry.insert("width".to_string(), width.clone());
            }
            if let Some(height) = item.get("height") {
                entry.insert("height".to_string(), height.clone());
            }
            let alt = item
                .get("altText")
                .filter(|value| js_bool(value))
                .cloned()
                .unwrap_or(Value::String(String::new()));
            entry.insert("alt".to_string(), alt);
            entries.push(Value::Object(entry));
        }
    }
    let videos = match media.get("videos") {
        Some(value) if js_bool(value) => value,
        _ => &Value::Null,
    };
    if let Some(items) = videos.as_array() {
        for item in items {
            if !js_bool(item) {
                continue;
            }
            let item_url = match item.get("url") {
                Some(value) if js_bool(value) => value,
                _ => continue,
            };
            let formats = match item.get("formats") {
                Some(value) if js_bool(value) => value,
                _ => &Value::Null,
            };
            let best = formats.as_array().and_then(|formats| {
                formats
                    .iter()
                    .find(|format| {
                        format.get("container").and_then(Value::as_str) == Some("mp4")
                            && format.get("url").map(js_bool).unwrap_or(false)
                    })
                    .or_else(|| formats.first())
            });
            let url = best
                .and_then(|format| format.get("url"))
                .filter(|value| js_bool(value))
                .cloned()
                .or_else(|| Some(item_url.clone()))
                .unwrap_or(Value::Null);
            let thumb = item
                .get("thumbnail_url")
                .filter(|value| js_bool(value))
                .cloned()
                .unwrap_or(Value::String(String::new()));
            let mut entry = Map::new();
            entry.insert("url".to_string(), url);
            entry.insert("kind".to_string(), Value::String("video".to_string()));
            entry.insert("thumb".to_string(), thumb);
            if let Some(width) = item.get("width") {
                entry.insert("width".to_string(), width.clone());
            }
            if let Some(height) = item.get("height") {
                entry.insert("height".to_string(), height.clone());
            }
            entry.insert("alt".to_string(), Value::String(String::new()));
            entries.push(Value::Object(entry));
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut all: Vec<Value> = Vec::new();
    for entry in entries {
        let key = js_to_string(entry.get("url").unwrap_or(&Value::Null));
        if seen.insert(key) {
            all.push(entry);
        }
    }
    let handle = payload
        .get("author")
        .and_then(|author| author.get("screen_name"))
        .filter(|value| js_bool(value))
        .cloned()
        .unwrap_or_else(|| {
            if !tweet.handle.is_empty() {
                Value::String(tweet.handle.clone())
            } else {
                Value::String(String::new())
            }
        });
    let author_name = payload
        .get("author")
        .and_then(|author| author.get("name"))
        .filter(|value| js_bool(value))
        .cloned()
        .unwrap_or(Value::String(String::new()));
    let text = js_to_string(
        payload
            .get("text")
            .filter(|value| js_bool(value))
            .unwrap_or(&Value::Null),
    );
    let posted_at = payload
        .get("created_at")
        .filter(|value| js_bool(value))
        .cloned()
        .unwrap_or(Value::String(String::new()));
    LinkInfo {
        platform: Value::String("twitter".to_string()),
        source_url: Value::String(tweet.canonical.clone()),
        handle,
        author_name,
        text,
        posted_at,
        images: all,
        resolver: Value::String("fxtwitter".to_string()),
    }
}

/// `/\.(png|jpe?g|gif|webp|bmp|avif)(?:[?#]|$)/i` against pathname + search
/// (server.js L1205).
fn has_direct_image_extension(url: &Url) -> bool {
    let mut combined = url.path().to_string();
    let whole = url.as_str();
    if let Some(query_start) = whole.find('?') {
        let tail = &whole[query_start..];
        let search = match tail.find('#') {
            Some(hash) => &tail[..hash],
            None => tail,
        };
        combined.push_str(search);
    }
    let lower = combined.to_ascii_lowercase();
    for extension in ["png", "jpg", "jpeg", "gif", "webp", "bmp", "avif"] {
        let needle = format!(".{}", extension);
        let mut start = 0usize;
        while let Some(offset) = lower[start..].find(&needle) {
            let index = start + offset;
            let after = index + needle.len();
            if after >= lower.len() || matches!(lower.as_bytes()[after], b'?' | b'#') {
                return true;
            }
            start = index + 1;
        }
    }
    false
}

const EXT_BY_MIME: [(&str, &str); 10] = [
    ("image/jpeg", ".jpg"),
    ("image/png", ".png"),
    ("image/gif", ".gif"),
    ("image/webp", ".webp"),
    ("image/avif", ".avif"),
    ("image/bmp", ".bmp"),
    ("video/mp4", ".mp4"),
    ("video/webm", ".webm"),
    ("video/quicktime", ".mov"),
    ("video/x-matroska", ".mkv"),
];

/// fileNameForRemote from server.js L1215-1227.
fn file_name_for_remote(image: &Value) -> String {
    let is_video = image.get("kind").and_then(Value::as_str) == Some("video");
    let mut name = if is_video { "video" } else { "image" }.to_string();
    if let Ok(parsed) = Url::parse(&js_string_value(image.get("url").unwrap_or(&Value::Null))) {
        let last = parsed
            .path()
            .rsplit('/')
            .filter(|segment| !segment.is_empty())
            .next()
            .unwrap_or("");
        let last = decode_uri_component(last);
        if !last.is_empty() {
            name = last;
        }
        let format = parsed
            .query_pairs()
            .find(|(key, _)| key == "format")
            .map(|(_, value)| value.into_owned());
        if let Some(format) = format {
            if !format.is_empty() && js_extname(&name).is_empty() {
                let cleaned: String = format
                    .to_lowercase()
                    .chars()
                    .filter(|ch| ch.is_ascii_alphanumeric())
                    .collect();
                name.push('.');
                name.push_str(&cleaned);
            }
        }
    }
    if js_extname(&name).is_empty() {
        let mime = match image.get("mime") {
            Some(value) if js_bool(value) => js_to_string(value),
            _ => String::new(),
        };
        let extension = EXT_BY_MIME
            .iter()
            .find(|(candidate, _)| *candidate == mime)
            .map(|(_, ext)| *ext)
            .unwrap_or(if is_video { ".mp4" } else { ".jpg" });
        name.push_str(extension);
    }
    if utf16_len(&name) > 80 {
        name = js_tail_slice(&name, 80).to_string();
    }
    safe_segment(&name, if is_video { "video.mp4" } else { "image.jpg" })
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(|ch| if ch as u32 > 0xFFFF { 2 } else { 1 }).sum()
}

/// `s.slice(-n)` in UTF-16 code units without splitting a surrogate pair
/// (same convention as jsutil::js_slice, which only cuts from the front).
fn js_tail_slice(s: &str, n: usize) -> &str {
    let total: usize = s.chars().map(|ch| if ch as u32 > 0xFFFF { 2 } else { 1 }).sum();
    if total <= n {
        return s;
    }
    let mut units_before = 0usize;
    for (idx, ch) in s.char_indices() {
        if total - units_before <= n {
            return &s[idx..];
        }
        units_before += if ch as u32 > 0xFFFF { 2 } else { 1 };
    }
    s
}

/// `.replace(/\s+/g, ' ')`
fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            in_space = false;
            out.push(ch);
        }
    }
    out
}

/* ------------------------------------------------------------------ */
/* POST /api/link/preview — server.js L1938-1942                       */
/* ------------------------------------------------------------------ */

/// POST /api/link/preview — server.js L1938-1942.
pub async fn link_preview(_state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    match resolve_link(body.get("url").unwrap_or(&Value::Null)).await {
        Ok(info) => {
            let mut value = Map::new();
            value.insert("ok".to_string(), Value::Bool(true));
            value.insert("platform".to_string(), info.platform);
            value.insert("sourceUrl".to_string(), info.source_url);
            value.insert("handle".to_string(), info.handle);
            value.insert("authorName".to_string(), info.author_name);
            value.insert("text".to_string(), Value::String(info.text));
            value.insert("postedAt".to_string(), info.posted_at);
            value.insert("images".to_string(), Value::Array(info.images));
            value.insert("resolver".to_string(), info.resolver);
            send_json(200, &Value::Object(value))
        }
        Err(error) => error.into(),
    }
}

/* ------------------------------------------------------------------ */
/* POST /api/link/import — server.js L1945-2002                        */
/* ------------------------------------------------------------------ */

/// POST /api/link/import — server.js L1945-2002.
pub async fn link_import(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    let info = match resolve_link(body.get("url").unwrap_or(&Value::Null)).await {
        Ok(info) => info,
        Err(error) => return error.into(),
    };
    let selected: Option<HashSet<String>> = body.get("images").and_then(Value::as_array).map(|images| {
        images.iter().map(js_string_value).collect()
    });
    let chosen: Vec<&Value> = match &selected {
        Some(selected) => info
            .images
            .iter()
            .filter(|image| match image.get("url") {
                Some(Value::String(url)) => selected.contains(url),
                _ => false,
            })
            .collect(),
        None => info.images.iter().collect(),
    };
    if chosen.is_empty() {
        return json_error(400, "No images or videos were found in that link");
    }
    let title_input = match body.get("title") {
        Some(value) if js_bool(value) => value.clone(),
        _ => {
            let collapsed = collapse_whitespace(&info.text);
            Value::String(js_slice(&collapsed, 120).to_string())
        }
    };
    let fandom_input = match body.get("fandom") {
        Some(value) if js_bool(value) => value.clone(),
        _ => Value::String(state_default_fandom(state)),
    };
    let artist_input = match body.get("artist") {
        Some(value) if js_bool(value) => value.clone(),
        _ => {
            if js_bool(&info.handle) {
                Value::String(format!("@{}", js_to_string(&info.handle)))
            } else {
                Value::String(String::new())
            }
        }
    };
    let tags_input = match body.get("tags") {
        Some(Value::Array(_)) => body.get("tags").cloned().unwrap_or(Value::Null),
        Some(value) if js_bool(value) => {
            let text = js_to_string(value);
            Value::Array(text.split(',').map(|part| Value::String(part.to_string())).collect())
        }
        _ => Value::Array(vec![Value::String(String::new())]),
    };
    let meta_input = json!({
        "title": title_input,
        "fandom": fandom_input,
        "artist": artist_input,
        "tags": tags_input,
        "rating": body.get("rating").cloned().unwrap_or(Value::Null),
        "favorite": body.get("favorite").cloned().unwrap_or(Value::Null),
        "note": body.get("note").cloned().unwrap_or(Value::Null),
        "contentRating": body.get("contentRating").cloned().unwrap_or(Value::Null),
    });
    enum ImageOutcome {
        Duplicate,
        Imported(Item),
    }
    let mut imported: Vec<Item> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut duplicates = 0usize;
    {
        let mut db = state.db.write().await;
        let meta_base = normalize_meta(&meta_input, &mut db.config, &state.config_dirty);
        let root = resolve_archive_root(&db.config);
        for (index, image) in chosen.iter().enumerate() {
            let image: &Value = *image;
            let url_value = image.get("url").cloned().unwrap_or(Value::Null);
            let outcome: Result<ImageOutcome, String> = async {
                assert_public_url(&url_value).map_err(|error| app_error_message(&error))?;
                let remote = fetch_remote_buffer(&js_string_value(&url_value))
                    .await
                    .map_err(|error| app_error_message(&error))?;
                let hash = sha256_hex(&remote.buffer);
                let duplicate = db.config.duplicateHandling == Value::String("skip".to_string())
                    && db.items.iter().any(|item| item.hash == hash);
                if duplicate {
                    return Ok(ImageOutcome::Duplicate);
                }
                let mut image_for_name = image.clone();
                if let Some(map) = image_for_name.as_object_mut() {
                    map.insert("mime".to_string(), Value::String(remote.mime.clone()));
                }
                let filename = file_name_for_remote(&image_for_name);
                let base_title = if !meta_base.title.is_empty() {
                    meta_base.title.clone()
                } else {
                    file_stem(&filename)
                };
                let mut meta = meta_from_normalized(&meta_base);
                if let Some(map) = meta.as_object_mut() {
                    let title = if chosen.len() > 1 {
                        format!("{} ({}/{})", base_title, index + 1, chosen.len())
                    } else {
                        base_title.clone()
                    };
                    map.insert("title".to_string(), Value::String(title));
                }
                let relative = relative_path_for(&meta, &filename, &db.config);
                let full = unique_destination(&root, &relative)?;
                if let Some(parent) = full.parent() {
                    tokio::fs::create_dir_all(parent).await.map_err(|error| error.to_string())?;
                }
                tokio::fs::write(&full, &remote.buffer)
                    .await
                    .map_err(|error| error.to_string())?;
                let mut extra = Map::new();
                extra.insert("size".to_string(), Value::Number(remote.buffer.len().into()));
                extra.insert("hash".to_string(), Value::String(hash));
                extra.insert("sourceUrl".to_string(), info.source_url.clone());
                extra.insert("sourceHandle".to_string(), info.handle.clone());
                extra.insert("sourceAuthor".to_string(), info.author_name.clone());
                extra.insert("sourceText".to_string(), Value::String(js_slice(&info.text, 2000).to_string()));
                let item = make_item(&meta, &filename, &full, &root, &extra, &mut db.config, &state.config_dirty);
                db.items.insert(0, item.clone());
                let mut wiki_extra = Map::new();
                wiki_extra.insert("sourceUrl".to_string(), info.source_url.clone());
                wiki_extra.insert("sourceHandle".to_string(), info.handle.clone());
                wiki_extra.insert("sourceAuthor".to_string(), info.author_name.clone());
                ensure_wiki_for_item(&mut db, &meta, &Value::Object(wiki_extra));
                Ok(ImageOutcome::Imported(item))
            }
            .await;
            match outcome {
                Ok(ImageOutcome::Duplicate) => duplicates += 1,
                Ok(ImageOutcome::Imported(item)) => imported.push(item),
                Err(message) => errors.push(json!({ "url": url_value, "error": message })),
            }
        }
    }
    if !imported.is_empty() {
        if let Err(message) = save_data(state).await {
            return AppError::Msg(message).into();
        }
    }
    crate::media::queue_thumbs(state, &imported);
    crate::media::queue_phashes(state, &imported);
    send_json(200, &json!({
        "ok": true,
        "imported": imported.len(),
        "duplicates": duplicates,
        "errors": errors,
        "items": imported,
        "sourceUrl": info.source_url,
        "handle": info.handle,
    }))
}

/// config.defaultFandom without holding the db lock past this point (the
/// handler needs `&mut db.config` for normalize_meta right after).
fn state_default_fandom(state: &AppState) -> String {
    state
        .db
        .try_read()
        .map(|db| db.config.defaultFandom.clone())
        .unwrap_or_default()
}

/* ------------------------------------------------------------------ */
/* POST /api/find-source — server.js L2587-2642                        */
/* ------------------------------------------------------------------ */

/// POST /api/find-source — SauceNAO reverse search, server.js L2587-2642.
pub async fn find_source(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    let found: Option<Item> = match body.get("id") {
        Some(Value::String(id)) => {
            let db = state.db.read().await;
            db.items.iter().find(|item| item.id == *id).cloned()
        }
        _ => None,
    };
    let item = match found {
        Some(item) => item,
        None => return json_error(404, "Item not found"),
    };
    if item.kind != "image" {
        return json_error(400, "Only images can be reverse-searched.");
    }
    let use_url = matches!(body.get("useUrl"), Some(Value::Bool(true))) && !item.sourceUrl.is_empty();
    let (api_key, root) = {
        let db = state.db.read().await;
        (db.config.saucenaoApiKey.clone(), resolve_archive_root(&db.config))
    };
    let file_bytes: Option<Vec<u8>> = if use_url {
        None
    } else {
        let full = match from_stored_path(&root, &item.path) {
            Ok(full) => full,
            Err(error) => return AppError::Msg(error).into(),
        };
        if !full.exists() {
            return json_error(404, "File missing");
        }
        match tokio::fs::read(&full).await {
            Ok(bytes) => Some(bytes),
            Err(error) => return AppError::Msg(error.to_string()).into(),
        }
    };
    let boundary = format!("----ArtArchive{}", rand_hex(8));
    let mut parts: Vec<MultipartPart> = Vec::new();
    if use_url {
        parts.push(MultipartPart::Text {
            name: "url".to_string(),
            value: item.sourceUrl.clone(),
        });
    } else {
        parts.push(MultipartPart::File {
            name: "file".to_string(),
            filename: item.filename.clone(),
            mime: if item.mime.is_empty() {
                "image/jpeg".to_string()
            } else {
                item.mime.clone()
            },
            bytes: file_bytes.unwrap_or_default(),
        });
    }
    parts.push(MultipartPart::Text {
        name: "output_type".to_string(),
        value: "2".to_string(),
    });
    parts.push(MultipartPart::Text {
        name: "numres".to_string(),
        value: "6".to_string(),
    });
    if !api_key.is_empty() {
        parts.push(MultipartPart::Text {
            name: "api_key".to_string(),
            value: api_key,
        });
    }
    let payload = build_multipart(&boundary, &parts);
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
    {
        Ok(client) => client,
        Err(error) => return AppError::Msg(error.to_string()).into(),
    };
    let response = match client
        .post("https://saucenao.com/search.php")
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={}", boundary),
        )
        .body(payload)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return saucenao_error(&error).into(),
    };
    let upstream_ok = response.status().is_success();
    let upstream_status = response.status().as_u16();
    let text = match response.text().await {
        Ok(text) => text,
        Err(error) => return saucenao_error(&error).into(),
    };
    let upstream: Value = match serde_json::from_str(&text) {
        Ok(json) => json,
        Err(_) => {
            return AppError::Msg(if upstream_ok {
                "SauceNAO returned an unexpected response.".to_string()
            } else {
                format!("SauceNAO request failed (HTTP {}).", upstream_status)
            })
            .into();
        }
    };
    let results_list: &[Value] = match upstream.get("results") {
        Some(Value::Array(items)) => items,
        Some(value) if js_bool(value) => {
            return AppError::Msg("upstream.results.map is not a function".to_string()).into();
        }
        _ => &[],
    };
    let results: Vec<Value> = results_list
        .iter()
        .map(|result| {
            let empty = Value::Object(Map::new());
            let data = match result.get("data") {
                Some(value) if js_bool(value) => value,
                _ => &empty,
            };
            let header = result.get("header").filter(|value| value.is_object());
            let similarity = header
                .and_then(|header| header.get("similarity"))
                .filter(|value| !value.is_null())
                .cloned()
                .unwrap_or(Value::Null);
            let header_field = |key: &str| -> Value {
                header
                    .and_then(|header| header.get(key))
                    .filter(|value| js_bool(value))
                    .cloned()
                    .unwrap_or(Value::String(String::new()))
            };
            let data_field = |keys: &[&str]| -> Value {
                for key in keys {
                    if let Some(value) = data.get(key) {
                        if js_bool(value) {
                            return value.clone();
                        }
                    }
                }
                Value::String(String::new())
            };
            let mut entry = Map::new();
            entry.insert("similarity".to_string(), similarity);
            entry.insert("thumbnail".to_string(), header_field("thumbnail"));
            entry.insert("index".to_string(), header_field("index_name"));
            entry.insert("title".to_string(), data_field(&["title", "jp_name"]));
            entry.insert("artist".to_string(), data_field(&["artist", "member_name", "creator", "twitter"]));
            entry.insert("source".to_string(), data_field(&["source"]));
            entry.insert("character".to_string(), data_field(&["character"]));
            entry.insert("extUrl".to_string(), data_field(&["ext_url", "member_url"]));
            Value::Object(entry)
        })
        .collect();
    if results.is_empty() {
        if let Some(message) = upstream
            .get("header")
            .and_then(|header| header.get("message"))
            .filter(|value| js_bool(value))
        {
            return send_json(502, &json!({ "error": message.clone() }));
        }
    }
    let header = upstream.get("header").filter(|value| value.is_object());
    let nullish = |value: Option<&Value>, fallback: Value| match value {
        None | Some(Value::Null) => fallback,
        Some(value) => value.clone(),
    };
    let results_found = nullish(
        header.and_then(|header| header.get("results_found")),
        Value::Number(results.len().into()),
    );
    let short_remaining = nullish(
        header.and_then(|header| header.get("short_remaining")),
        Value::Null,
    );
    let long_remaining = nullish(
        header.and_then(|header| header.get("long_remaining")),
        Value::Null,
    );
    send_json(200, &json!({
        "ok": true,
        "resultsFound": results_found,
        "shortRemaining": short_remaining,
        "longRemaining": long_remaining,
        "results": results,
    }))
}

/// Node maps AbortController timeouts to "SauceNAO did not respond within 30
/// seconds."; other fetch failures surface as undici's "fetch failed".
fn saucenao_error(error: &reqwest::Error) -> AppError {
    if error.is_timeout() {
        AppError::Msg("SauceNAO did not respond within 30 seconds.".to_string())
    } else {
        AppError::Msg("fetch failed".to_string())
    }
}

enum MultipartPart {
    Text { name: String, value: String },
    File { name: String, filename: String, mime: String, bytes: Vec<u8> },
}

/// Hand-rolled multipart/form-data: reqwest is built without the multipart
/// feature, and undici's FormData writes text fields without a Content-Type
/// header while file parts carry one (from the Blob type) — this mirrors that
/// layout exactly.
fn build_multipart(boundary: &str, parts: &[MultipartPart]) -> Vec<u8> {
    let mut body: Vec<u8> = Vec::new();
    for part in parts {
        body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        match part {
            MultipartPart::Text { name, value } => {
                body.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{}\"\r\n\r\n", name).as_bytes(),
                );
                body.extend_from_slice(value.as_bytes());
                body.extend_from_slice(b"\r\n");
            }
            MultipartPart::File {
                name,
                filename,
                mime,
                bytes,
            } => {
                body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\n",
                        name, filename
                    )
                    .as_bytes(),
                );
                body.extend_from_slice(format!("Content-Type: {}\r\n\r\n", mime).as_bytes());
                body.extend_from_slice(bytes);
                body.extend_from_slice(b"\r\n");
            }
        }
    }
    body.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());
    body
}