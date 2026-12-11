//! API route handlers — ports of handleApi's per-route branches (server.js
//! L1772-2600). Owned by the routes agent.
//!
//! Uniform signature: `(state, query, req) -> Response`, where `req` is the
//! full request; each handler reads the body itself via http::read_body /
//! http::read_json_body with its own size cap. `backup_download` is the one
//! exception: it takes the raw (still percent-encoded) suffix after
//! "/api/backups/" and decodes/basenames it internally.
//!
//! server.js line map:
//!   state            GET  /api/state            L1772
//!   import           POST /api/import           L1780
//!   import_folder    POST /api/import-folder    L1807
//!   browse           GET  /api/browse           L2005
//!   tags_category    PUT  /api/tags/category    L2033
//!   wiki_get         GET  /api/wiki             L2048
//!   wiki_post        POST /api/wiki             L2052
//!   collections      POST /api/collections      L2102
//!   collection_items POST /api/collection-items L2136
//!   bulk             POST /api/bulk             L2149
//!   favorite         POST /api/favorite         L2218
//!   reorganize       POST /api/reorganize       L2227
//!   rename           POST /api/rename           L2249
//!   config           PUT  /api/config           L2301
//!   backup           GET  /api/backup           L2331
//!   backups          GET  /api/backups          L2343
//!   backup_download  GET  /api/backups/<name>   L2358
//!   export           GET  /api/export           L2384
//!   import_metadata  POST /api/import-metadata  L2413
//!   reveal           POST /api/reveal           L2577

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::http::{items_to_csv, json_error, read_body, read_json_body, send_download, send_json, AppError, JSON_BODY_LIMIT, MAX_UPLOAD};
use crate::jsutil::{js_bool, js_slice, js_to_string};
use crate::media::{queue_phashes, queue_thumbs};
use crate::models::{mime_for_ext, new_uuid, CATEGORIES, Collection, CONTENT_RATINGS, Item, MEDIA_EXT, VIDEO_EXT, WIKI_TYPES, WikiEntry, WikiLink};
use crate::normalize::{js_number, make_item, normalize_date, normalize_meta, parse_tags};
use crate::paths::{backup_dir, data_file, from_stored_path, js_extname, relative_path_for, resolve_archive_root, safe_segment, tokens_for, to_stored_path, unique_destination, Tokens};
use crate::remote::{file_stem, meta_from_normalized, scan_media_folder, sha256_hex};
use crate::router::Query;
use crate::search::{filter_items, locale_cmp};
use crate::state::AppState;
use crate::stats::stats_from;
use crate::store::{backup_name_re, file_stamp, parse_backup_stamp_ms, save_config, save_data, sqlite_write_all, state_payload, write_json};
use crate::wiki_core::{apply_wiki_fields, basename, ensure_wiki_for_item, find_wiki, rename_wiki_references, wiki_item_count, wiki_key, wiki_related_items, wiki_with_counts};

/// GET /api/state — server.js L1772-1777.
pub async fn state(state: &AppState, query: &Query, _req: Request<Body>) -> Response<Body> {
    let db = state.db.read().await;
    let value = json!({
        "config": serde_json::to_value(&db.config).unwrap_or(Value::Object(Map::new())),
        "items": serde_json::to_value(filter_items(&db, query)).unwrap_or(Value::Array(Vec::new())),
        "stats": stats_from(&db),
        "collections": serde_json::to_value(&db.collections).unwrap_or(Value::Array(Vec::new())),
        "wiki": wiki_with_counts(&db),
        // `Boolean(DatabaseSync)`: rusqlite is bundled, so the API always exists.
        "sqliteAvailable": true,
    });
    send_json(200, &value)
}

/// POST /api/import — server.js L1780-1804 (browser upload).
pub async fn import(state: &AppState, query: &Query, req: Request<Body>) -> Response<Body> {
    // safeSegment(path.basename(q.get('filename') || 'untitled'), 'untitled') || 'untitled'
    let raw = query.get("filename").unwrap_or("");
    let raw = if raw.is_empty() { "untitled" } else { raw };
    let filename = safe_segment(basename(raw), "untitled");
    let filename = if filename.is_empty() { "untitled".to_string() } else { filename };
    let buffer = match read_body(req.into_body(), MAX_UPLOAD).await {
        Ok(buffer) => buffer,
        Err(error) => return error.into(),
    };
    if buffer.is_empty() {
        return json_error(400, "Empty file");
    }
    let hash = sha256_hex(&buffer);
    let duplicate = {
        let db = state.db.read().await;
        db.config.duplicateHandling == Value::String("skip".to_string())
            && db.items.iter().any(|item| item.hash == hash)
    };
    if duplicate {
        return send_json(200, &json!({ "ok": true, "duplicate": true, "filename": filename }));
    }
    // normalizeMeta input — query params with JS `||` / `=== '1'` semantics.
    let title = query.get("title").unwrap_or("");
    let meta_input = json!({
        "title": if title.is_empty() { json!(file_stem(&filename)) } else { json!(title) },
        "fandom": query.get("fandom").map_or(Value::Null, |v| json!(v)),
        "artist": query.get("artist").map_or(Value::Null, |v| json!(v)),
        "tags": match query.get("tags") {
            Some(tags) => json!(tags.split(',').collect::<Vec<&str>>()),
            None => json!([""]),
        },
        "rating": query.get("rating").map_or(Value::Null, |v| json!(v)),
        "favorite": query.get("favorite") == Some("1"),
        "note": query.get("note").map_or(Value::Null, |v| json!(v)),
        "contentRating": query.get("contentRating").map_or(Value::Null, |v| json!(v)),
    });
    let item = {
        let mut db = state.db.write().await;
        let meta = normalize_meta(&meta_input, &mut db.config, &state.config_dirty);
        let root = resolve_archive_root(&db.config);
        let meta_value = meta_from_normalized(&meta);
        let full = match unique_destination(&root, &relative_path_for(&meta_value, &filename, &db.config)) {
            Ok(full) => full,
            Err(message) => return AppError::Msg(message).into(),
        };
        if let Err(error) = tokio::fs::create_dir_all(full.parent().unwrap_or(Path::new("."))).await {
            return AppError::Msg(error.to_string()).into();
        }
        if let Err(error) = tokio::fs::write(&full, &buffer).await {
            return AppError::Msg(error.to_string()).into();
        }
        let mut extra = Map::new();
        extra.insert("size".to_string(), Value::Number(buffer.len().into()));
        extra.insert("hash".to_string(), Value::String(hash));
        let item = make_item(&meta_value, &filename, &full, &root, &extra, &mut db.config, &state.config_dirty);
        db.items.insert(0, item.clone());
        ensure_wiki_for_item(&mut db, &meta_value, &json!({}));
        item
    };
    if let Err(message) = save_data(state).await {
        return AppError::Msg(message).into();
    }
    queue_thumbs(state, std::slice::from_ref(&item));
    queue_phashes(state, std::slice::from_ref(&item));
    send_json(200, &json!({ "ok": true, "item": item, "duplicate": false }))
}

/// POST /api/import-folder — server.js L1807-1856.
pub async fn import_folder(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    let source = js_to_string(body.get("path").unwrap_or(&Value::Null)).trim().to_string();
    if source.is_empty() {
        return json_error(400, "No folder path given");
    }
    let source_path = PathBuf::from(&source);
    match tokio::fs::metadata(&source_path).await {
        Ok(stat) if stat.is_dir() => {}
        _ => return json_error(400, "Folder not found"),
    }
    // `body.recursive !== false` — recursive unless explicitly false.
    let recursive = body.get("recursive").and_then(Value::as_bool) != Some(false);
    let mut files = Vec::new();
    if let Err(error) = scan_media_folder(&source_path, recursive, 0, &mut files).await {
        return error.into();
    }
    let root = {
        let db = state.db.read().await;
        resolve_archive_root(&db.config)
    };
    let meta_base = {
        let mut db = state.db.write().await;
        normalize_meta(&body, &mut db.config, &state.config_dirty)
    };
    let mut imported: Vec<Item> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut skipped = 0usize;
    let mut duplicates = 0usize;
    for file in &files {
        // Per-file try/catch in server.js: failures are collected, never thrown.
        let file_string = file.to_string_lossy().to_string();
        {
            let db = state.db.read().await;
            if db.items.iter().any(|item| item.sourcePath == file_string) {
                skipped += 1;
                continue;
            }
        }
        let content = match tokio::fs::read(file).await {
            Ok(content) => content,
            Err(error) => {
                errors.push(json!({ "file": file_string, "error": error.to_string() }));
                continue;
            }
        };
        let hash = sha256_hex(&content);
        let duplicate = {
            let db = state.db.read().await;
            db.config.duplicateHandling == Value::String("skip".to_string())
                && db.items.iter().any(|item| item.hash == hash)
        };
        if duplicate {
            duplicates += 1;
            continue;
        }
        // segments = path.relative(source, path.dirname(file)).split(path.sep).filter(Boolean)
        let segments: Vec<String> = file
            .parent()
            .and_then(|parent| parent.strip_prefix(&source_path).ok())
            .map(|rel| {
                rel.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        let series_from_folder = if segments.len() >= 2 {
            segments[0].clone()
        } else {
            basename(&source).to_string()
        };
        let artist_from_folder = if segments.len() >= 2 {
            segments[1].clone()
        } else {
            String::new()
        };
        let filename = safe_segment(basename(&file_string), "untitled");
        let filename = if filename.is_empty() {
            "untitled".to_string()
        } else {
            filename
        };
        let mut meta = meta_from_normalized(&meta_base);
        if let Some(map) = meta.as_object_mut() {
            if meta_base.title.is_empty() {
                map.insert("title".to_string(), json!(file_stem(&filename)));
            }
            if meta_base.fandom.is_empty() {
                map.insert("fandom".to_string(), json!(series_from_folder));
            }
            if meta_base.artist.is_empty() {
                map.insert("artist".to_string(), json!(artist_from_folder));
            }
        }
        let full = {
            let db = state.db.read().await;
            match unique_destination(&root, &relative_path_for(&meta, &filename, &db.config)) {
                Ok(full) => full,
                Err(message) => {
                    errors.push(json!({ "file": file_string, "error": message }));
                    continue;
                }
            }
        };
        if let Err(error) = tokio::fs::create_dir_all(full.parent().unwrap_or(Path::new("."))).await {
            errors.push(json!({ "file": file_string, "error": error.to_string() }));
            continue;
        }
        let file_stat = match tokio::fs::metadata(file).await {
            Ok(stat) => stat,
            Err(error) => {
                errors.push(json!({ "file": file_string, "error": error.to_string() }));
                continue;
            }
        };
        // move === true: rename, falling back to copy+unlink on failure.
        if body.get("move").and_then(Value::as_bool) == Some(true) {
            if tokio::fs::rename(file, &full).await.is_err() {
                if let Err(error) = async {
                    tokio::fs::copy(file, &full).await?;
                    let _ = tokio::fs::remove_file(file).await;
                    Ok::<(), std::io::Error>(())
                }
                .await
                {
                    errors.push(json!({ "file": file_string, "error": error.to_string() }));
                    continue;
                }
            }
        } else if let Err(error) = tokio::fs::copy(file, &full).await {
            errors.push(json!({ "file": file_string, "error": error.to_string() }));
            continue;
        }
        let item = {
            let mut db = state.db.write().await;
            let mut extra = Map::new();
            extra.insert("size".to_string(), Value::Number(file_stat.len().into()));
            extra.insert("sourcePath".to_string(), Value::String(file_string.clone()));
            extra.insert("hash".to_string(), Value::String(hash));
            let item = make_item(&meta, &filename, &full, &root, &extra, &mut db.config, &state.config_dirty);
            db.items.insert(0, item.clone());
            ensure_wiki_for_item(&mut db, &meta, &json!({}));
            item
        };
        imported.push(item);
    }
    if !imported.is_empty() {
        if let Err(message) = save_data(state).await {
            return AppError::Msg(message).into();
        }
    }
    queue_thumbs(state, &imported);
    queue_phashes(state, &imported);
    send_json(
        200,
        &json!({
            "ok": true,
            "imported": imported.len(),
            "skipped": skipped,
            "duplicates": duplicates,
            "errors": errors,
        }),
    )
}

/// GET /api/browse — server.js L2005-2032.
pub async fn browse(_state: &AppState, query: &Query, _req: Request<Body>) -> Response<Body> {
    let requested = query.get("path").unwrap_or("").trim().to_string();
    if requested.is_empty() {
        // Root picker: every existing drive letter, else the system drive.
        let mut letters: Vec<Value> = Vec::new();
        for letter in "ABCDEFGHIJKLMNOPQRSTUVWXYZ".chars() {
            let root_path = format!("{}:\\", letter);
            if Path::new(&root_path).exists() {
                letters.push(json!({ "name": root_path.clone(), "path": root_path }));
            }
        }
        if letters.is_empty() {
            let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
            let root_path = format!("{}\\", drive);
            letters.push(json!({ "name": root_path.clone(), "path": root_path }));
        }
        return send_json(
            200,
            &json!({ "current": "", "parent": Value::Null, "dirs": letters, "files": [] }),
        );
    }
    let requested_path = PathBuf::from(&requested);
    match tokio::fs::metadata(&requested_path).await {
        Ok(stat) if stat.is_dir() => {}
        _ => return json_error(400, "Folder not found"),
    }
    let mut read_dir = match tokio::fs::read_dir(&requested_path).await {
        Ok(read_dir) => read_dir,
        Err(error) => return AppError::Msg(error.to_string()).into(),
    };
    let mut dirs: Vec<(String, String)> = Vec::new();
    let mut files: Vec<(String, String)> = Vec::new();
    while let Ok(Some(entry)) = read_dir.next_entry().await {
        let name = entry.file_name().to_string_lossy().to_string();
        match entry.file_type().await {
            Ok(file_type) if file_type.is_dir() => {
                if !name.starts_with('.') {
                    dirs.push((name, entry.path().to_string_lossy().to_string()));
                }
            }
            Ok(file_type) if file_type.is_file() => {
                let ext = js_extname(&name).to_lowercase();
                if MEDIA_EXT.contains(&ext.as_str()) {
                    files.push((name, entry.path().to_string_lossy().to_string()));
                }
            }
            _ => {}
        }
    }
    // .sort((a, b) => a.name.localeCompare(b.name))
    dirs.sort_by(|a, b| locale_cmp(&a.0, &b.0));
    files.sort_by(|a, b| locale_cmp(&a.0, &b.0));
    let dirs: Vec<Value> = dirs
        .into_iter()
        .map(|(name, path)| json!({ "name": name, "path": path }))
        .collect();
    let files: Vec<Value> = files
        .into_iter()
        .map(|(name, path)| json!({ "name": name, "path": path }))
        .collect();
    // parent = path.dirname(requested) === requested ? null : path.dirname(requested)
    let parent = match requested_path.parent() {
        None => Value::Null,
        Some(p) if p == requested_path.as_path() => Value::Null,
        Some(p) => {
            let s = p.to_string_lossy().to_string();
            if s.is_empty() {
                json!(".")
            } else {
                json!(s)
            }
        }
    };
    send_json(200, &json!({ "current": requested, "parent": parent, "dirs": dirs, "files": files }))
}

/// PUT /api/tags/category — server.js L2033-2047.
pub async fn tags_category(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    let tag = js_to_string(body.get("tag").unwrap_or(&Value::Null)).trim().to_string();
    if tag.is_empty() {
        return json_error(400, "No tag given");
    }
    let category = js_to_string(body.get("category").unwrap_or(&Value::Null));
    if !CATEGORIES.contains(&category.as_str()) {
        return json_error(400, "Unknown category");
    }
    {
        let mut db = state.db.write().await;
        // config.tagCategories is always a Map in Rust (JS `|| {}` is a no-op here).
        db.config.tagCategories.insert(tag.clone(), json!(category.clone()));
        state.mark_config_dirty();
        if let Some(index) = find_wiki(&db.wiki, &tag) {
            db.wiki[index].r#type = category.clone();
        }
    }
    if let Err(message) = save_data(state).await {
        return AppError::Msg(message).into();
    }
    send_json(200, &json!({ "ok": true, "category": category }))
}

/// GET /api/wiki — server.js L2048-2051.
pub async fn wiki_get(state: &AppState, _query: &Query, _req: Request<Body>) -> Response<Body> {
    let db = state.db.read().await;
    send_json(200, &json!({ "wiki": wiki_with_counts(&db) }))
}

/// POST /api/wiki — server.js L2052-2067.
pub async fn wiki_post(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    // String(body.name || '').trim().slice(0, 120)
    let name_val = body.get("name").unwrap_or(&Value::Null);
    let name = if js_bool(name_val) { js_to_string(name_val) } else { String::new() };
    let name = js_slice(name.trim(), 120).to_string();
    if name.is_empty() {
        return json_error(400, "Wiki page needs a name");
    }
    {
        let db = state.db.read().await;
        if let Some(index) = find_wiki(&db.wiki, &name) {
            let existing = db.wiki[index].clone();
            return send_json(
                409,
                &json!({
                    "error": format!("\u{201c}{}\u{201d} already has a wiki page", existing.name),
                    "entry": existing,
                }),
            );
        }
    }
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let entry = {
        let mut db = state.db.write().await;
        let type_val = body.get("type").unwrap_or(&Value::Null);
        let mut entry = WikiEntry {
            id: new_uuid(),
            name: name.clone(),
            r#type: if WIKI_TYPES.contains(&js_to_string(type_val).as_str()) {
                js_to_string(type_val)
            } else {
                "general".to_string()
            },
            aliases: Vec::new(),
            links: Vec::new(),
            implications: Vec::new(),
            notes: String::new(),
            auto: false,
            image: String::new(),
            imageSource: String::new(),
            avatarUrl: String::new(),
            createdAt: now.clone(),
            updatedAt: now,
            extra: Map::new(),
        };
        apply_wiki_fields(&mut entry, &body);
        db.wiki.push(entry.clone());
        entry
    };
    if let Err(message) = save_data(state).await {
        return AppError::Msg(message).into();
    }
    // { ...entry, total: 0 }
    let mut entry_value = serde_json::to_value(&entry).unwrap_or(Value::Object(Map::new()));
    if let Some(map) = entry_value.as_object_mut() {
        map.insert("total".to_string(), json!(0));
    }
    send_json(200, &json!({ "ok": true, "entry": entry_value }))
}

/// POST /api/collections — server.js L2102-2113.
pub async fn collections(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    // String(body.name || '').trim()
    let name_val = body.get("name").unwrap_or(&Value::Null);
    let name = if js_bool(name_val) { js_to_string(name_val) } else { String::new() };
    let name = name.trim().to_string();
    if name.is_empty() {
        return json_error(400, "Collection needs a name");
    }
    // String(body.description || '').slice(0, 400)
    let desc_val = body.get("description").unwrap_or(&Value::Null);
    let desc_raw = if js_bool(desc_val) { js_to_string(desc_val) } else { String::new() };
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let collection = {
        let mut db = state.db.write().await;
        let mut extra = Map::new();
        extra.insert("name".to_string(), json!(js_slice(&name, 100)));
        extra.insert("description".to_string(), json!(js_slice(&desc_raw, 400)));
        extra.insert("createdAt".to_string(), json!(now));
        let collection = Collection { id: new_uuid(), extra };
        db.collections.push(collection.clone());
        collection
    };
    if let Err(message) = save_data(state).await {
        return AppError::Msg(message).into();
    }
    send_json(200, &json!({ "ok": true, "collection": collection }))
}

/// POST /api/collection-items — server.js L2136-2148.
pub async fn collection_items(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    // Strict === against string ids: non-string JSON values never match.
    let item_id = match body.get("itemId").and_then(Value::as_str) {
        Some(id) => id.to_string(),
        None => return json_error(404, "Item not found"),
    };
    let collection_id = match body.get("collectionId").and_then(Value::as_str) {
        Some(id) => id.to_string(),
        None => return json_error(404, "Collection not found"),
    };
    let mut db = state.db.write().await;
    let item_index = match db.items.iter().position(|i| i.id == item_id) {
        Some(index) => index,
        None => return json_error(404, "Item not found"),
    };
    if !db.collections.iter().any(|c| c.id == collection_id) {
        return json_error(404, "Collection not found");
    }
    // body.add === false removes; anything else adds when absent.
    let add = body.get("add").and_then(Value::as_bool);
    if add == Some(false) {
        db.items[item_index].collectionIds.retain(|id| id != &collection_id);
    } else if !db.items[item_index].collectionIds.contains(&collection_id) {
        db.items[item_index].collectionIds.push(collection_id.clone());
    }
    let collection_ids = db.items[item_index].collectionIds.clone();
    drop(db);
    if let Err(message) = save_data(state).await {
        return AppError::Msg(message).into();
    }
    send_json(200, &json!({ "ok": true, "collectionIds": collection_ids }))
}

/// POST /api/bulk — server.js L2149-2175.
pub async fn bulk(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    // new Set(Array.isArray(body.ids) ? body.ids : []) — non-string entries never match an item id.
    let ids: Vec<String> = body
        .get("ids")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).map(String::from).collect())
        .unwrap_or_default();
    let action = js_to_string(body.get("action").unwrap_or(&Value::Null));
    let value_val = body.get("value").unwrap_or(&Value::Null);
    let mut changed = 0usize;
    let mut db = state.db.write().await;
    for index in 0..db.items.len() {
        if !ids.iter().any(|id| *id == db.items[index].id) {
            continue;
        }
        changed += 1;
        match action.as_str() {
            "addTags" => {
                // parseTags(String(body.value || '').split(','))
                let raw = if js_bool(value_val) { js_to_string(value_val) } else { String::new() };
                let parts: Vec<String> = raw.split(',').map(String::from).collect();
                let extras = parse_tags(&json!(parts), &mut db.config, &state.config_dirty);
                // [...new Set([...(item.tags || []), ...extras])].slice(0, 60)
                for tag in extras.iter() {
                    if !db.items[index].tags.contains(tag) {
                        db.items[index].tags.push(tag.clone());
                    }
                }
                db.items[index].tags.truncate(60);
                ensure_wiki_for_item(&mut db, &json!({ "tags": extras }), &json!({}));
            }
            "removeTags" => {
                // String(body.value || '').split(',').map((t) => t.trim().toLowerCase())
                let raw = if js_bool(value_val) { js_to_string(value_val) } else { String::new() };
                let removing: Vec<String> = raw.split(',').map(|t| t.trim().to_lowercase()).collect();
                db.items[index].tags.retain(|t| !removing.iter().any(|r| *r == t.to_lowercase()));
            }
            "setContentRating" => {
                // CONTENT_RATINGS.has(body.value) — strict string membership.
                let value_str = value_val.as_str().unwrap_or("");
                if CONTENT_RATINGS.contains(&value_str) {
                    db.items[index].contentRating = value_str.to_string();
                }
            }
            "setFavorite" => {
                db.items[index].favorite = js_bool(value_val);
            }
            "setRating" => {
                // Math.min(5, Math.max(0, Number(body.value) || 0))
                let mut rating = js_number(value_val);
                if rating.is_nan() || rating == 0.0 {
                    rating = 0.0;
                }
                db.items[index].rating = rating.min(5.0).max(0.0);
            }
            "addToCollection" => {
                // collections.some((c) => c.id === body.value) — strict string comparison.
                if let Some(collection_id) = value_val.as_str() {
                    if db.collections.iter().any(|c| c.id == collection_id) {
                        if !db.items[index].collectionIds.iter().any(|id| id == collection_id) {
                            db.items[index].collectionIds.push(collection_id.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    drop(db);
    // if (changed) await saveData()
    if changed > 0 {
        if let Err(message) = save_data(state).await {
            return AppError::Msg(message).into();
        }
    }
    send_json(200, &json!({ "ok": true, "changed": changed }))
}

/// POST /api/favorite — server.js L2218-2226.
pub async fn favorite(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    // items.find((i) => i.id === body.id) — strict string comparison.
    let item_id = match body.get("id").and_then(Value::as_str) {
        Some(id) => id.to_string(),
        None => return json_error(404, "Item not found"),
    };
    let mut db = state.db.write().await;
    let index = match db.items.iter().position(|i| i.id == item_id) {
        Some(index) => index,
        None => return json_error(404, "Item not found"),
    };
    // body.value !== undefined ? Boolean(body.value) : !item.favorite
    db.items[index].favorite = match body.get("value") {
        Some(value) => js_bool(value),
        None => !db.items[index].favorite,
    };
    let item = db.items[index].clone();
    drop(db);
    if let Err(message) = save_data(state).await {
        return AppError::Msg(message).into();
    }
    send_json(200, &json!({ "ok": true, "item": item }))
}

/// POST /api/reorganize — server.js L2227-2248.
pub async fn reorganize(state: &AppState, _query: &Query, _req: Request<Body>) -> Response<Body> {
    let mut moved = 0usize;
    let mut errors: Vec<Value> = Vec::new();
    {
        let mut db = state.db.write().await;
        let root = resolve_archive_root(&db.config);
        for index in 0..db.items.len() {
            let item_value = serde_json::to_value(&db.items[index]).unwrap_or(Value::Object(Map::new()));
            let desired_rel = relative_path_for(&item_value, &db.items[index].filename, &db.config);
            if desired_rel == db.items[index].path {
                continue;
            }
            // fromStoredPath throws on invalid paths — caught per item in JS.
            let old_full = match from_stored_path(&root, &db.items[index].path) {
                Ok(full) => full,
                Err(message) => {
                    errors.push(json!({ "id": db.items[index].id, "error": message }));
                    continue;
                }
            };
            if !old_full.exists() {
                continue;
            }
            let new_full = match unique_destination(&root, &desired_rel) {
                Ok(full) => full,
                Err(message) => {
                    errors.push(json!({ "id": db.items[index].id, "error": message }));
                    continue;
                }
            };
            let outcome: Result<(), String> = (|| {
                if let Some(parent) = new_full.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::rename(&old_full, &new_full).map_err(|e| e.to_string())
            })();
            match outcome {
                Ok(()) => {
                    db.items[index].path = to_stored_path(&root, &new_full);
                    db.items[index].filename = new_full
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_default();
                    moved += 1;
                }
                Err(message) => {
                    errors.push(json!({ "id": db.items[index].id, "error": message }));
                }
            }
        }
    }
    if let Err(message) = save_data(state).await {
        return AppError::Msg(message).into();
    }
    send_json(200, &json!({ "ok": true, "moved": moved, "errors": errors }))
}

/// POST /api/rename — server.js L2249-2300.
pub async fn rename(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    // Array.isArray(body.ids) ? body.ids.slice(0, 5000) : [] — raw values kept;
    // non-string ids never match an item (strict ===) and plan as "Item not found".
    let ids: Vec<Value> = body
        .get("ids")
        .and_then(Value::as_array)
        .map(|list| list.iter().take(5000).cloned().collect())
        .unwrap_or_default();
    // String(body.template || '').trim()
    let template_val = body.get("template").unwrap_or(&Value::Null);
    let template_raw = if js_bool(template_val) { js_to_string(template_val) } else { String::new() };
    let template = template_raw.trim().to_string();
    let dry_run = body.get("dryRun").and_then(Value::as_bool) == Some(true);
    if ids.is_empty() {
        return json_error(400, "No items given");
    }
    if template.is_empty() {
        return json_error(400, "A filename template is required");
    }
    let root = {
        let db = state.db.read().await;
        resolve_archive_root(&db.config)
    };
    let mut plans: Vec<Value> = Vec::new();
    let mut claimed: HashSet<String> = HashSet::new();
    {
        let mut db = state.db.write().await;
        for id_value in &ids {
            let index = id_value
                .as_str()
                .and_then(|id| db.items.iter().position(|i| i.id == id));
            let index = match index {
                Some(index) => index,
                None => {
                    plans.push(json!({ "id": id_value, "from": "", "to": "", "error": "Item not found" }));
                    continue;
                }
            };
            // { ...tokensFor(item, item.filename), id: item.id }
            let item_value = serde_json::to_value(&db.items[index]).unwrap_or(Value::Object(Map::new()));
            let tokens = tokens_for(&item_value, &db.items[index].filename, &db.config);
            // template.replace(/\{([A-Za-z0-9_]+)\}/g, ...) — hand-rolled, no regex crate.
            let mut name = String::with_capacity(template.len());
            let mut search_from = 0usize;
            while let Some(rel) = template[search_from..].find('{') {
                let start = search_from + rel;
                name.push_str(&template[search_from..start]);
                let after = &template[start + 1..];
                let key_end = after
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(after.len());
                let key = &after[..key_end];
                if !key.is_empty() && after[key_end..].starts_with('}') {
                    let value = if key == "id" {
                        Some(db.items[index].id.clone())
                    } else {
                        token_value(&tokens, key)
                    };
                    match value {
                        Some(value) => name.push_str(&value),
                        // Unknown keys stay literal (the full `{key}` match).
                        None => {
                            name.push('{');
                            name.push_str(key);
                            name.push('}');
                        }
                    }
                    search_from = start + 1 + key_end + 1;
                } else {
                    name.push('{');
                    search_from = start + 1;
                }
            }
            name.push_str(&template[search_from..]);
            // safeSegment(name.split(/[\\/]/).pop() || '', '')
            let last = name.split(['/', '\\']).next_back().unwrap_or("").to_string();
            let mut name = safe_segment(&last, "");
            if name.is_empty() {
                name = db.items[index].filename.clone();
            }
            // if (!path.extname(name)) name += `.${tokens.ext}`
            if js_extname(&name).is_empty() {
                name.push('.');
                name.push_str(&tokens.ext);
            }
            if name == db.items[index].filename {
                plans.push(json!({ "id": db.items[index].id, "from": db.items[index].filename, "to": name, "unchanged": true }));
                continue;
            }
            let old_full = match from_stored_path(&root, &db.items[index].path) {
                Ok(full) => full,
                Err(_) => {
                    plans.push(json!({ "id": db.items[index].id, "from": db.items[index].filename, "to": name, "error": "Stored path is invalid" }));
                    continue;
                }
            };
            if !old_full.exists() {
                plans.push(json!({ "id": db.items[index].id, "from": db.items[index].filename, "to": name, "error": "File missing on disk" }));
                continue;
            }
            let dir = old_full.parent().map(Path::to_path_buf).unwrap_or_default();
            let ext = js_extname(&name);
            // name.slice(0, -ext.length); -0 would mean the empty string in JS.
            let base = if ext.is_empty() { String::new() } else { name[..name.len() - ext.len()].to_string() };
            let mut target = dir.join(&name);
            let mut suffix = 1usize;
            while (target.exists() || claimed.contains(&target.to_string_lossy().to_lowercase())) && suffix <= 100_000 {
                target = dir.join(format!("{}-{}{}", base, suffix, ext));
                suffix += 1;
            }
            let full = to_stored_path(&root, &target);
            let filename = target
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            plans.push(json!({ "id": db.items[index].id, "from": db.items[index].filename, "to": filename, "full": full }));
            if !dry_run {
                match std::fs::rename(&old_full, &target) {
                    Ok(()) => {
                        claimed.insert(target.to_string_lossy().to_lowercase());
                        db.items[index].path = full;
                        db.items[index].filename = filename;
                    }
                    Err(error) => {
                        if let Some(plan) = plans.last_mut() {
                            plan["error"] = json!(error.to_string());
                        }
                    }
                }
            } else {
                claimed.insert(target.to_string_lossy().to_lowercase());
            }
        }
    }
    if !dry_run {
        if let Err(message) = save_data(state).await {
            return AppError::Msg(message).into();
        }
    }
    let renamed = plans.iter().filter(|p| p.get("error").is_none() && p.get("unchanged").is_none()).count();
    let unchanged = plans.iter().filter(|p| p.get("unchanged").is_some()).count();
    let failed = plans.iter().filter(|p| p.get("error").is_some()).count();
    send_json(200, &json!({ "ok": true, "dryRun": dry_run, "renamed": renamed, "unchanged": unchanged, "failed": failed, "plans": plans }))
}

/// Template token lookup mirroring `Object.prototype.hasOwnProperty.call(tokens, key)`
/// for the keys `tokensFor` returns (server.js L345-359): JS names `contentRating`
/// and `type` map to the Rust fields `content_rating` and `kind`.
fn token_value(tokens: &Tokens, key: &str) -> Option<String> {
    let value = match key {
        "filename" => &tokens.filename,
        "name" => &tokens.name,
        "ext" => &tokens.ext,
        "fandom" => &tokens.fandom,
        "artist" => &tokens.artist,
        "title" => &tokens.title,
        "tag" => &tokens.tag,
        "tags" => &tokens.tags,
        "rating" => &tokens.rating,
        "contentRating" => &tokens.content_rating,
        "year" => &tokens.year,
        "month" => &tokens.month,
        "day" => &tokens.day,
        "date" => &tokens.date,
        "type" => &tokens.kind,
        _ => return None,
    };
    Some(value.clone())
}

/// PUT /api/config — server.js L2301-2329.
pub async fn config(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    let prev_backend = state.db.read().await.config.backend.clone();
    // config = { ...config, ...body } — known keys coerce (String()), unknown keys land in extra.
    // NB: apply_raw coerces before the `|| default` fallbacks below, so a falsy non-string
    // (e.g. archiveRoot: 0) keeps its string form ("0") where JS would fall back to the default.
    let mut config = {
        let db = state.db.read().await;
        let mut config = db.config.clone();
        if let Some(map) = body.as_object() {
            config.apply_raw(map);
        }
        config
    };
    // Post-merge normalization (server.js L2306-2311). sourceFolders is already
    // array-normalized by apply_raw; tagCategories likewise (JS would keep arrays —
    // typeof [] === 'object' — pathological input, diverges here).
    if config.archiveRoot.is_empty() {
        config.archiveRoot = "archive".to_string();
    }
    if config.organizeTemplate.is_empty() {
        config.organizeTemplate = "{fandom}/{artist}/{filename}".to_string();
    }
    if config.defaultFandom.is_empty() {
        config.defaultFandom = "Unsorted".to_string();
    }
    if config.defaultArtist.is_empty() {
        config.defaultArtist = "Unknown".to_string();
    }
    if !CONTENT_RATINGS.contains(&config.defaultContentRating.as_str()) {
        config.defaultContentRating = "safe".to_string();
    }
    if config.backend != "json" && config.backend != "sqlite" {
        config.backend = "json".to_string();
    }
    // `config.backend === 'sqlite' && !DatabaseSync` → 400: rusqlite is bundled, never fires.
    if config.backend != prev_backend {
        // Move all current data into the newly selected store so nothing is lost.
        if config.backend == "sqlite" {
            // openDatabase() — Rust opens the connection per operation.
            let db = state.db.read().await;
            if let Err(message) = sqlite_write_all(&db.items, &db.collections, &db.wiki) {
                return AppError::Msg(message).into();
            }
        } else {
            // Old sqlite handle closes per-op in Rust; writeJson(DATA_FILE, ...) directly.
            let db = state.db.read().await;
            let payload = state_payload(&db.items, &db.collections, &db.wiki);
            if write_json(&data_file(), &payload).is_err() {
                return AppError::Msg("failed to write data file".to_string()).into();
            }
        }
    }
    // await fsp.mkdir(resolveArchiveRoot(), { recursive: true }) — throws bubble up as 500.
    let root = resolve_archive_root(&config);
    if let Err(error) = std::fs::create_dir_all(&root) {
        return AppError::Msg(error.to_string()).into();
    }
    state.db.write().await.config = config.clone();
    // await saveConfig()
    if let Err(message) = save_config(&config) {
        return AppError::Msg(message).into();
    }
    send_json(200, &json!({ "ok": true, "config": serde_json::to_value(&config).unwrap_or(Value::Object(Map::new())) }))
}

/// GET /api/backup — server.js L2331-2341 (built from memory so downloads work on either backend).
pub async fn backup(state: &AppState, _query: &Query, _req: Request<Body>) -> Response<Body> {
    let payload = {
        let db = state.db.read().await;
        let value = json!({ "items": db.items, "collections": db.collections, "wiki": db.wiki });
        serde_json::to_string_pretty(&value).unwrap_or_default()
    };
    let name = format!("archive-backup-{}.json", file_stamp());
    // sendDownload headers, but from an in-memory payload.
    Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "application/octet-stream")
        .header("Content-Disposition", format!("attachment; filename=\"{}\"", name))
        .header("Content-Length", payload.len())
        .header("Cache-Control", "no-store")
        .body(Body::from(payload.into_bytes()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// GET /api/backups — server.js L2343-2356.
pub async fn backups(_state: &AppState, _query: &Query, _req: Request<Body>) -> Response<Body> {
    let dir = backup_dir();
    let mut names: Vec<String> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| backup_name_re(n))
            .collect(),
        Err(_) => Vec::new(), // no backups yet
    };
    // .sort().reverse()
    names.sort();
    names.reverse();
    let mut backups: Vec<Value> = Vec::new();
    for name in names {
        let stat = match std::fs::metadata(dir.join(&name)) {
            Ok(stat) => stat,
            Err(_) => continue, // skip unreadable entries
        };
        // parseBackupStamp(name) → Date | null → toISOString()
        let created_at = parse_backup_stamp_ms(&name).and_then(|ms| {
            chrono::DateTime::from_timestamp_millis(ms)
                .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        });
        backups.push(json!({
            "name": name,
            "size": stat.len(),
            "createdAt": created_at.map(|s| json!(s)).unwrap_or(Value::Null),
        }));
    }
    send_json(200, &json!({ "backups": backups }))
}

/// GET /api/backups/<name> — server.js L2358-2364.
pub async fn backup_download(_state: &AppState, tail: &str) -> Response<Body> {
    // path.basename(decodeURIComponent(tail)) — win32 path splits on both separators.
    // percent_decode is lenient (JS decodeURIComponent throws on malformed % → 500); accepted divergence.
    let decoded = crate::router::percent_decode(tail);
    let name = decoded.rsplit(['/', '\\']).next().unwrap_or("");
    if !backup_name_re(name) {
        return json_error(400, "Invalid backup name");
    }
    let full = backup_dir().join(name);
    if !full.exists() {
        return json_error(404, "Backup not found");
    }
    match send_download(&full, name).await {
        Ok(response) => response,
        Err(error) => error.into(),
    }
}

/// GET /api/export — server.js L2384-2408 (JSON snapshot or flat CSV).
pub async fn export(state: &AppState, query: &Query, _req: Request<Body>) -> Response<Body> {
    // (parsed.searchParams.get('format') || 'json').toLowerCase()
    let format = query.get("format").map(|f| f.to_lowercase()).unwrap_or_else(|| "json".to_string());
    let stamp = file_stamp();
    if format == "csv" {
        let csv = {
            let db = state.db.read().await;
            items_to_csv(&db.items)
        };
        return Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", "text/csv; charset=utf-8")
            .header("Content-Disposition", format!("attachment; filename=\"art-archive-items-{}.csv\"", stamp))
            .header("Content-Length", csv.len())
            .header("Cache-Control", "no-store")
            .body(Body::from(csv.into_bytes()))
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }
    let payload = {
        let db = state.db.read().await;
        let value = json!({
            "app": "art-archive",
            "version": 1,
            "exportedAt": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            "items": db.items,
            "collections": db.collections,
            "wiki": db.wiki,
        });
        serde_json::to_string_pretty(&value).unwrap_or_default()
    };
    Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "application/octet-stream")
        .header("Content-Disposition", format!("attachment; filename=\"art-archive-metadata-{}.json\"", stamp))
        .header("Content-Length", payload.len())
        .header("Cache-Control", "no-store")
        .body(Body::from(payload.into_bytes()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// POST /api/import-metadata — server.js L2413-2576.
pub async fn import_metadata(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    // readJsonBody(req, 64 * 1024 * 1024)
    let body = match read_json_body(req.into_body(), 64 * 1024 * 1024).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    let empty_items: Vec<Value> = Vec::new();
    // Array.isArray(body.items) ? body.items : (Array.isArray(body) ? body : [])
    let incoming_items: &[Value] = body
        .get("items")
        .and_then(Value::as_array)
        .map(|v| v.as_slice())
        .unwrap_or_else(|| body.as_array().map(|v| v.as_slice()).unwrap_or(&empty_items));
    let incoming_collections: &[Value] = body.get("collections").and_then(Value::as_array).map(|v| v.as_slice()).unwrap_or(&[]);
    let incoming_wiki: &[Value] = body.get("wiki").and_then(Value::as_array).map(|v| v.as_slice()).unwrap_or(&[]);
    if incoming_items.is_empty() && incoming_collections.is_empty() && incoming_wiki.is_empty() {
        return json_error(400, "No items, collections or wiki entries found in the file");
    }
    let root = {
        let db = state.db.read().await;
        resolve_archive_root(&db.config)
    };
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let mut items_added = 0usize;
    let mut items_updated = 0usize;
    let mut items_skipped = 0usize;
    let mut collections_added = 0usize;
    let mut collections_updated = 0usize;
    let mut wiki_added = 0usize;
    let mut wiki_updated = 0usize;
    let mut adopted: Vec<Item> = Vec::new();
    // String(x ?? '') for optional-chained field access; falsy values become ''.
    let js_str = |v: Option<&Value>| -> String {
        match v {
            Some(v) if js_bool(v) => js_to_string(v),
            _ => String::new(),
        }
    };
    let mut db = state.db.write().await;
    for incoming in incoming_collections {
        // String(incoming?.name || '').trim().slice(0, 100)
        let name_raw = js_str(incoming.get("name"));
        let name = js_slice(name_raw.trim(), 100);
        if name.is_empty() {
            continue;
        }
        let incoming_id = incoming.get("id");
        let existing = if js_bool(incoming_id.unwrap_or(&Value::Null)) {
            incoming_id.and_then(Value::as_str).and_then(|id| db.collections.iter().position(|c| c.id == id))
        } else {
            None
        };
        let desc_raw = js_str(incoming.get("description"));
        let description = js_slice(&desc_raw, 400);
        if let Some(pos) = existing {
            db.collections[pos].extra.insert("name".to_string(), json!(name));
            db.collections[pos].extra.insert("description".to_string(), json!(description));
            collections_updated += 1;
        } else {
            let id = {
                let s = js_str(incoming_id);
                if s.is_empty() { new_uuid() } else { s }
            };
            // createdAt: incoming.createdAt || now — raw value kept, like the JS object.
            let created_at = incoming.get("createdAt").filter(|v| js_bool(v)).cloned().unwrap_or_else(|| json!(now));
            let mut extra = Map::new();
            extra.insert("name".to_string(), json!(name));
            extra.insert("description".to_string(), json!(description));
            extra.insert("createdAt".to_string(), created_at);
            db.collections.push(Collection { id, extra });
            collections_added += 1;
        }
    }
    for incoming in incoming_wiki {
        // String(incoming?.name || '').trim().slice(0, 120)
        let name = js_slice(js_str(incoming.get("name")).trim(), 120).to_string();
        if name.is_empty() {
            continue;
        }
        let name_key = wiki_key(&name);
        let mut aliases: Vec<String> = Vec::new();
        for alias in incoming.get("aliases").and_then(Value::as_array).map(|v| v.as_slice()).unwrap_or(&[]) {
            // String(alias ?? '').trim().replace(/^@/, '').slice(0, 80)
            let value = js_to_string(alias);
            let value = value.trim();
            let value = value.strip_prefix('@').unwrap_or(value);
            let value = js_slice(value, 80);
            if !value.is_empty()
                && wiki_key(&value) != name_key
                && !aliases.iter().any(|a| wiki_key(a) == wiki_key(&value))
            {
                aliases.push(value.to_string());
            }
        }
        let mut links: Vec<WikiLink> = Vec::new();
        for link in incoming.get("links").and_then(Value::as_array).map(|v| v.as_slice()).unwrap_or(&[]) {
            // String(link?.url ?? '').trim().slice(0, 500); /^https?:\/\//i
            let url = js_to_string(link.get("url").unwrap_or(&Value::Null));
            let url = url.trim();
            let url = js_slice(url, 500);
            let lower = url.to_lowercase();
            if (lower.starts_with("https://") || lower.starts_with("http://"))
                && !links.iter().any(|l| l.url == url)
            {
                // String(link?.label ?? '').trim().slice(0, 80)
                let label_raw = js_to_string(link.get("label").unwrap_or(&Value::Null));
                let label = js_slice(label_raw.trim(), 80).to_string();
                links.push(WikiLink { url: url.to_string(), label });
            }
        }
        let mut implications: Vec<String> = Vec::new();
        for imp in incoming.get("implications").and_then(Value::as_array).map(|v| v.as_slice()).unwrap_or(&[]) {
            // String(imp ?? '').trim().slice(0, 80)
            let value = js_to_string(imp);
            let value = value.trim();
            let value = js_slice(value, 80);
            if !value.is_empty()
                && wiki_key(&value) != name_key
                && !implications.iter().any(|t| wiki_key(t) == wiki_key(&value))
            {
                implications.push(value.to_string());
            }
        }
        let notes = js_slice(&js_str(incoming.get("notes")), 4000).to_string();
        let existing = find_wiki(&db.wiki, &name);
        if let Some(pos) = existing {
            let mut changed = false;
            for alias in aliases {
                if !db.wiki[pos].aliases.iter().any(|a| wiki_key(a) == wiki_key(&alias)) {
                    db.wiki[pos].aliases.push(alias);
                    changed = true;
                }
            }
            for link in links {
                if !db.wiki[pos].links.iter().any(|l| l.url == link.url) {
                    db.wiki[pos].links.push(link);
                    changed = true;
                }
            }
            for imp in implications {
                if !db.wiki[pos].implications.iter().any(|t| wiki_key(t) == wiki_key(&imp)) {
                    db.wiki[pos].implications.push(imp);
                    changed = true;
                }
            }
            if !notes.is_empty() && notes != db.wiki[pos].notes {
                db.wiki[pos].notes = notes;
                changed = true;
            }
            if changed {
                db.wiki[pos].updatedAt = now.clone();
                wiki_updated += 1;
            }
        } else {
            let id = {
                let s = js_str(incoming.get("id"));
                if s.is_empty() { new_uuid() } else { s }
            };
            // WIKI_TYPES.has(incoming.type) ? incoming.type : 'general'
            let entry_type = incoming
                .get("type")
                .and_then(Value::as_str)
                .filter(|t| WIKI_TYPES.contains(t))
                .map(|t| t.to_string())
                .unwrap_or_else(|| "general".to_string());
            let created_at = {
                let cv = incoming.get("createdAt");
                if js_bool(cv.unwrap_or(&Value::Null)) { js_to_string(cv.unwrap()) } else { now.clone() }
            };
            db.wiki.push(WikiEntry {
                id,
                name,
                r#type: entry_type,
                aliases,
                links,
                implications: implications.into_iter().take(30).collect(),
                notes,
                auto: false,
                image: String::new(),
                imageSource: String::new(),
                avatarUrl: String::new(),
                createdAt: created_at,
                updatedAt: now.clone(),
                extra: Map::new(),
            });
            wiki_added += 1;
        }
    }
    for incoming in incoming_items {
        // if (!incoming || typeof incoming !== 'object') — JS arrays pass this check but
        // fail every field access there and end up skipped; same counter result here.
        if !incoming.is_object() {
            items_skipped += 1;
            continue;
        }
        // (incoming.id && find-by-id) || (incoming.path && find-by-path) || null
        let id_val = incoming.get("id");
        let mut existing = if js_bool(id_val.unwrap_or(&Value::Null)) {
            id_val.and_then(Value::as_str).and_then(|id| db.items.iter().position(|i| i.id == id))
        } else {
            None
        };
        if existing.is_none() {
            let path_val = incoming.get("path");
            if js_bool(path_val.unwrap_or(&Value::Null)) {
                if let Some(p) = path_val.and_then(Value::as_str) {
                    existing = db.items.iter().position(|i| i.path == p);
                }
            }
        }
        if let Some(pos) = existing {
            // const merged = { ...existing }; copy listed keys when defined.
            let mut merged = match serde_json::to_value(&db.items[pos]) {
                Ok(Value::Object(map)) => map,
                _ => Map::new(),
            };
            for key in ["title", "fandom", "artist", "rating", "favorite", "note",
                "date", "contentRating", "sourceUrl", "sourceHandle", "sourceAuthor", "sourceText"]
            {
                if let Some(v) = incoming.get(key) {
                    merged.insert(key.to_string(), v.clone());
                }
            }
            if let Some(tags) = incoming.get("tags") {
                merged.insert("tags".to_string(), tags.clone());
            }
            let before = serde_json::to_string(&db.items[pos]).unwrap_or_default();
            // Object.assign(existing, normalizeMeta(merged))
            let meta = normalize_meta(&Value::Object(merged), &mut db.config, &state.config_dirty);
            db.items[pos].title = meta.title;
            db.items[pos].fandom = meta.fandom;
            db.items[pos].artist = meta.artist;
            db.items[pos].tags = meta.tags;
            db.items[pos].rating = meta.rating;
            db.items[pos].favorite = meta.favorite;
            db.items[pos].note = meta.note;
            db.items[pos].date = meta.date;
            db.items[pos].contentRating = meta.content_rating;
            if let Some(cids) = incoming.get("collectionIds") {
                let list = cids.as_array().cloned().unwrap_or_default();
                db.items[pos].collectionIds = list
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|cid| db.collections.iter().any(|c| c.id == *cid))
                    .map(String::from)
                    .collect();
            }
            if serde_json::to_string(&db.items[pos]).unwrap_or_default() != before {
                items_updated += 1;
            }
            continue;
        }
        // Adopt a file that is already on disk but not tracked yet.
        let stored = js_str(incoming.get("path"));
        let stored = stored.trim().to_string();
        // try { full = stored ? fromStoredPath(root, stored) : '' } catch { full = '' }
        let full = if stored.is_empty() {
            None
        } else {
            from_stored_path(&root, &stored).ok()
        };
        // stat(full).catch(() => null); !stat || !stat.isFile() → skipped
        let stat = match &full {
            Some(full) => std::fs::metadata(full).ok().filter(|m| m.is_file()),
            None => None,
        };
        let stat = match stat {
            Some(stat) => stat,
            None => {
                items_skipped += 1;
                continue;
            }
        };
        let full = full.unwrap();
        let stored_rel = to_stored_path(&root, &full);
        if db.items.iter().any(|i| i.path == stored_rel) {
            items_skipped += 1;
            continue;
        }
        let ext = js_extname(&full.to_string_lossy()).to_lowercase();
        let is_video = VIDEO_EXT.contains(&ext.as_str());
        // dims: video → null; explicit positive width/height win; else parse the file.
        let dims: Option<(i64, i64)> = if is_video {
            None
        } else {
            let w = js_number(incoming.get("width").unwrap_or(&Value::Null));
            let h = js_number(incoming.get("height").unwrap_or(&Value::Null));
            if w > 0.0 && h > 0.0 {
                Some((w as i64, h as i64))
            } else {
                crate::normalize::image_dimensions(&full)
            }
        };
        let id = {
            let s = js_str(incoming.get("id"));
            if s.is_empty() { new_uuid() } else { s }
        };
        let base = full.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        // safeSegment(path.basename(full), 'untitled') || 'untitled'
        let filename = {
            let s = safe_segment(&base, "untitled");
            if s.is_empty() { "untitled".to_string() } else { s }
        };
        // MIME[ext] || (isVideo ? 'video/mp4' : 'image/jpeg')
        let mime = mime_for_ext(&ext).unwrap_or(if is_video { "video/mp4" } else { "image/jpeg" }).to_string();
        let added_at = {
            let av = incoming.get("addedAt");
            if js_bool(av.unwrap_or(&Value::Null)) { js_to_string(av.unwrap()) } else { now.clone() }
        };
        let collection_ids: Vec<String> = incoming
            .get("collectionIds")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .filter(|cid| db.collections.iter().any(|c| c.id == *cid))
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        // ...normalizeMeta(incoming), then date: normalizeDate(incoming.date) || now
        let meta = normalize_meta(incoming, &mut db.config, &state.config_dirty);
        let date = {
            let d = normalize_date(incoming.get("date").unwrap_or(&Value::Null));
            if d.is_empty() { now.clone() } else { d }
        };
        let record = Item {
            id,
            filename,
            path: stored_rel,
            title: meta.title,
            fandom: meta.fandom,
            artist: meta.artist,
            tags: meta.tags,
            rating: meta.rating,
            favorite: meta.favorite,
            contentRating: meta.content_rating,
            date,
            addedAt: added_at,
            size: stat.len() as i64,
            width: dims.map(|d| d.0).unwrap_or(0),
            height: dims.map(|d| d.1).unwrap_or(0),
            mime,
            kind: if is_video { "video" } else { "image" }.to_string(),
            hash: js_str(incoming.get("hash")),
            sourcePath: js_str(incoming.get("sourcePath")),
            sourceUrl: js_str(incoming.get("sourceUrl")),
            sourceHandle: js_str(incoming.get("sourceHandle")),
            sourceAuthor: js_str(incoming.get("sourceAuthor")),
            sourceText: js_str(incoming.get("sourceText")),
            note: meta.note,
            collectionIds: collection_ids,
            phash: None,
            extra: Map::new(),
        };
        db.items.insert(0, record.clone());
        adopted.push(record);
        items_added += 1;
    }
    drop(db);
    if items_added > 0 || items_updated > 0 || collections_added > 0 || collections_updated > 0 || wiki_added > 0 || wiki_updated > 0 {
        if let Err(message) = save_data(state).await {
            return AppError::Msg(message).into();
        }
    }
    if !adopted.is_empty() {
        queue_thumbs(state, &adopted);
        queue_phashes(state, &adopted);
    }
    send_json(200, &json!({
        "ok": true,
        "itemsAdded": items_added,
        "itemsUpdated": items_updated,
        "itemsSkipped": items_skipped,
        "collectionsAdded": collections_added,
        "collectionsUpdated": collections_updated,
        "wikiAdded": wiki_added,
        "wikiUpdated": wiki_updated,
    }))
}

/// POST /api/reveal — server.js L2577-2586.
pub async fn reveal(state: &AppState, _query: &Query, req: Request<Body>) -> Response<Body> {
    let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
        Ok(body) => body,
        Err(error) => return error.into(),
    };
    // items.find((i) => i.id === body.id) — strict; a missing/non-string id matches nothing.
    let lookup = {
        let db = state.db.read().await;
        let path = body
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| db.items.iter().find(|i| i.id == id))
            .map(|i| i.path.clone());
        match path {
            Some(path) => Some((path, resolve_archive_root(&db.config))),
            None => None,
        }
    };
    let (item_path, root) = match lookup {
        Some(pair) => pair,
        None => return json_error(404, "Item not found"),
    };
    // fromStoredPath throws on traversal — JS lets it bubble up as a 500.
    let full = match from_stored_path(&root, &item_path) {
        Ok(full) => full,
        Err(message) => return AppError::Msg(message).into(),
    };
    if !full.exists() {
        return json_error(404, "File missing");
    }
    // exec(`explorer /select,"${full.replace(/"/g, '\\"')}"`) — spawn failures ignored.
    let arg = format!("/select,\"{}\"", full.to_string_lossy().replace('"', "\\\""));
    let _ = std::process::Command::new("explorer").arg(arg).spawn();
    send_json(200, &json!({ "ok": true }))
}

/// GET/PUT/DELETE `/api/wiki/<id>` — server.js L2071-2097.
pub async fn wiki_item(state: &AppState, id: &str, method: &Method, req: Request<Body>) -> Response<Body> {
    let index = {
        let db = state.db.read().await;
        db.wiki.iter().position(|entry| entry.id == id)
    };
    let index = match index {
        Some(index) => index,
        None => return json_error(404, "Wiki page not found"),
    };
    match *method {
        Method::GET => {
            let db = state.db.read().await;
            let entry = &db.wiki[index];
            let total = wiki_item_count(&db, entry);
            let items = wiki_related_items(&db, entry);
            // { ...entry, total }
            let mut entry_value = serde_json::to_value(entry).unwrap_or(Value::Object(Map::new()));
            if let Some(map) = entry_value.as_object_mut() {
                map.insert("total".to_string(), json!(total));
            }
            send_json(200, &json!({
                "entry": entry_value,
                "items": serde_json::to_value(&items).unwrap_or(Value::Array(Vec::new())),
            }))
        }
        Method::PUT => {
            let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
                Ok(body) => body,
                Err(error) => return error.into(),
            };
            let mut db = state.db.write().await;
            // String(body.name ?? entry.name).trim().slice(0, 120) || entry.name
            let name_val = body.get("name").unwrap_or(&Value::Null);
            let base = if name_val.is_null() {
                db.wiki[index].name.clone()
            } else {
                js_to_string(name_val)
            };
            let mut name = js_slice(base.trim(), 120).to_string();
            if name.is_empty() {
                name = db.wiki[index].name.clone();
            }
            if let Some(collision_index) = find_wiki(&db.wiki, &name) {
                if db.wiki[collision_index].id != id {
                    let collision_name = db.wiki[collision_index].name.clone();
                    return send_json(409, &json!({ "error": format!("\u{201c}{}\u{201d} already has a wiki page", collision_name) }));
                }
            }
            let old_name = db.wiki[index].name.clone();
            if name != old_name {
                rename_wiki_references(&mut db, &old_name, &name);
            }
            db.wiki[index].name = name;
            let type_val = body.get("type").unwrap_or(&Value::Null);
            if WIKI_TYPES.contains(&js_to_string(type_val).as_str()) {
                db.wiki[index].r#type = js_to_string(type_val);
            }
            apply_wiki_fields(&mut db.wiki[index], &body);
            db.wiki[index].auto = false;
            db.wiki[index].updatedAt = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
            let total = wiki_item_count(&db, &db.wiki[index]);
            // { ...entry, total }
            let mut entry_value = serde_json::to_value(&db.wiki[index]).unwrap_or(Value::Object(Map::new()));
            if let Some(map) = entry_value.as_object_mut() {
                map.insert("total".to_string(), json!(total));
            }
            drop(db);
            if let Err(message) = save_data(state).await {
                return AppError::Msg(message).into();
            }
            send_json(200, &json!({ "ok": true, "entry": entry_value }))
        }
        Method::DELETE => {
            state.db.write().await.wiki.remove(index);
            if let Err(message) = save_data(state).await {
                return AppError::Msg(message).into();
            }
            send_json(200, &json!({ "ok": true }))
        }
        // server.js falls through to the 404 "Unknown endpoint".
        _ => json_error(404, "Unknown endpoint"),
    }
}

/// PATCH/DELETE `/api/collections/<id>` — server.js L2114-2134.
pub async fn collection_item(state: &AppState, id: &str, method: &Method, req: Request<Body>) -> Response<Body> {
    let index = {
        let db = state.db.read().await;
        db.collections.iter().position(|c| c.id == id)
    };
    let index = match index {
        Some(index) => index,
        None => return json_error(404, "Collection not found"),
    };
    match *method {
        Method::PATCH => {
            let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
                Ok(body) => body,
                Err(error) => return error.into(),
            };
            let mut db = state.db.write().await;
            // if (body.name !== undefined) String(body.name).trim().slice(0, 100) || old
            if let Some(name_val) = body.get("name") {
                let old = db.collections[index].extra.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                // String(null) === "null" in JS
                let raw = if name_val.is_null() { "null".to_string() } else { js_to_string(name_val) };
                let name = js_slice(raw.trim(), 100).to_string();
                let new_name = if name.is_empty() { old } else { name };
                db.collections[index].extra.insert("name".to_string(), json!(new_name));
            }
            // if (body.description !== undefined) String(body.description).slice(0, 400)
            if let Some(desc_val) = body.get("description") {
                let raw = if desc_val.is_null() { "null".to_string() } else { js_to_string(desc_val) };
                db.collections[index].extra.insert("description".to_string(), json!(js_slice(&raw, 400)));
            }
            let collection = db.collections[index].clone();
            drop(db);
            if let Err(message) = save_data(state).await {
                return AppError::Msg(message).into();
            }
            send_json(200, &json!({ "ok": true, "collection": collection }))
        }
        Method::DELETE => {
            let mut db = state.db.write().await;
            db.collections.remove(index);
            for item in db.items.iter_mut() {
                item.collectionIds.retain(|cid| cid != id);
            }
            drop(db);
            if let Err(message) = save_data(state).await {
                return AppError::Msg(message).into();
            }
            send_json(200, &json!({ "ok": true }))
        }
        // server.js falls through to the 404 "Unknown endpoint".
        _ => json_error(404, "Unknown endpoint"),
    }
}

/// PATCH/PUT/DELETE `/api/items/<id>` — server.js L2177-2216.
pub async fn item_action(state: &AppState, id: &str, method: &Method, req: Request<Body>) -> Response<Body> {
    let index = {
        let db = state.db.read().await;
        db.items.iter().position(|i| i.id == id)
    };
    let index = match index {
        Some(index) => index,
        None => return json_error(404, "Item not found"),
    };
    match *method {
        Method::PATCH | Method::PUT => {
            let body = match read_json_body(req.into_body(), JSON_BODY_LIMIT).await {
                Ok(body) => body,
                Err(error) => return error.into(),
            };
            let mut db = state.db.write().await;
            let previous_path = db.items[index].path.clone();
            // Object.assign(item, normalizeMeta({ ...item, ...body }))
            let mut merged = match serde_json::to_value(&db.items[index]) {
                Ok(Value::Object(map)) => map,
                _ => Map::new(),
            };
            if let Some(body_map) = body.as_object() {
                for (key, value) in body_map {
                    merged.insert(key.clone(), value.clone());
                }
            }
            let meta = normalize_meta(&Value::Object(merged), &mut db.config, &state.config_dirty);
            db.items[index].title = meta.title;
            db.items[index].fandom = meta.fandom;
            db.items[index].artist = meta.artist;
            db.items[index].tags = meta.tags;
            db.items[index].rating = meta.rating;
            db.items[index].favorite = meta.favorite;
            db.items[index].note = meta.note;
            db.items[index].date = meta.date;
            db.items[index].contentRating = meta.content_rating;
            // ensureWikiForItem(item)
            let item_value = serde_json::to_value(&db.items[index]).unwrap_or(Value::Object(Map::new()));
            ensure_wiki_for_item(&mut db, &item_value, &json!({}));
            // Move on disk when the desired relative path changed.
            let root = resolve_archive_root(&db.config);
            let desired_rel = relative_path_for(&item_value, &db.items[index].filename, &db.config);
            if desired_rel != db.items[index].path {
                let old_full = match from_stored_path(&root, &db.items[index].path) {
                    Ok(full) => full,
                    Err(message) => return AppError::Msg(message).into(),
                };
                let new_full = match unique_destination(&root, &desired_rel) {
                    Ok(full) => full,
                    Err(message) => return AppError::Msg(message).into(),
                };
                // fsp.mkdir(dirname, { recursive: true }) + fsp.rename — throws bubble up as 500.
                let outcome: Result<(), String> = (|| {
                    if let Some(parent) = new_full.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    std::fs::rename(&old_full, &new_full).map_err(|e| e.to_string())
                })();
                if let Err(message) = outcome {
                    return AppError::Msg(message).into();
                }
                db.items[index].path = to_stored_path(&root, &new_full);
                db.items[index].filename = new_full
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
            }
            let item = db.items[index].clone();
            let moved = item.path != previous_path;
            drop(db);
            if let Err(message) = save_data(state).await {
                return AppError::Msg(message).into();
            }
            send_json(200, &json!({ "ok": true, "item": item, "moved": moved }))
        }
        Method::DELETE => {
            // readJsonBody(req).catch(() => ({})) — a bad body counts as empty.
            let body = read_json_body(req.into_body(), JSON_BODY_LIMIT).await.unwrap_or(Value::Object(Map::new()));
            let mut db = state.db.write().await;
            // if (body.deleteFile === true) — strict; fromStoredPath errors bubble up as 500.
            if body.get("deleteFile").and_then(Value::as_bool) == Some(true) {
                let root = resolve_archive_root(&db.config);
                let full = match from_stored_path(&root, &db.items[index].path) {
                    Ok(full) => full,
                    Err(message) => return AppError::Msg(message).into(),
                };
                // unlink(...).catch(() => {}) — ignore missing files.
                let _ = std::fs::remove_file(&full);
            }
            // await fsp.unlink(thumbPathFor(item.id)).catch(() => {});
            let _ = std::fs::remove_file(crate::serve::thumb_path_for(id));
            // thumbKnownBad.delete(item.id)
            state.thumb_known_bad.lock().unwrap().remove(id);
            db.items.remove(index);
            drop(db);
            if let Err(message) = save_data(state).await {
                return AppError::Msg(message).into();
            }
            send_json(200, &json!({ "ok": true }))
        }
        _ => json_error(404, "Unknown endpoint"),
    }
}