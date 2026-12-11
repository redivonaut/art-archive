//! Persistence layer: JSON file + SQLite backends, atomic writes, rolling
//! backups and config load/save — ports of the store section of server.js
//! (L82-308) plus backfillDimensions (L199-214).

use std::fs;
use std::path::Path;

use chrono::{Datelike, Local, Timelike, TimeZone};
use rusqlite::{params, Connection};
use serde_json::{Map, Value};

use crate::models::{config_from_raw, new_uuid, Collection, Config, Item, WikiEntry};
use crate::paths::{
    backup_dir, config_file, data_dir, data_file, db_file, from_stored_path, phash_dir,
    resolve_archive_root, thumb_dir, wiki_image_dir,
};
use crate::state::{AppState, Db};

const BACKUP_KEEP: usize = 20;
const BACKUP_MIN_GAP_MS: i64 = 60 * 60 * 1000;

/// writeJson from server.js L82-90: atomic tmp+rename, 2-space pretty JSON.
pub fn write_json(path: &Path, value: &Value) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, text.as_bytes())?;
    fs::rename(&tmp, path)
}

/// readJsonFile from server.js L144-147: parsed value, or None on any failure.
pub fn read_json_file(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn record_to_item(value: Value) -> Item {
    let clone = value.clone();
    match serde_json::from_value::<Item>(value) {
        Ok(item) => item,
        Err(e) => {
            eprintln!("Malformed item record kept best-effort: {}", e);
            Item::from_lossy(clone)
        }
    }
}

fn record_to_collection(value: Value) -> Collection {
    let clone = value.clone();
    match serde_json::from_value::<Collection>(value) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Malformed collection record kept best-effort: {}", e);
            Collection::from_lossy(clone)
        }
    }
}

fn record_to_wiki(value: Value) -> WikiEntry {
    let clone = value.clone();
    match serde_json::from_value::<WikiEntry>(value) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("Malformed wiki record kept best-effort: {}", e);
            WikiEntry::from_lossy(clone)
        }
    }
}

/// adoptRawState from server.js: a bare array becomes items only; an object
/// contributes its items/collections/wiki arrays; anything else is empty.
pub fn adopt_raw_state(raw: &Value) -> (Vec<Item>, Vec<Collection>, Vec<WikiEntry>) {
    let null = Value::Null;
    let (raw_items, raw_collections, raw_wiki) = match raw {
        Value::Array(_) => (raw, &null, &null),
        Value::Object(_) => (
            raw.get("items").unwrap_or(&null),
            raw.get("collections").unwrap_or(&null),
            raw.get("wiki").unwrap_or(&null),
        ),
        _ => (&null, &null, &null),
    };
    let list = |v: &Value| -> Vec<Value> {
        match v {
            Value::Array(items) => items.clone(),
            _ => Vec::new(),
        }
    };
    (
        list(raw_items).into_iter().map(record_to_item).collect(),
        list(raw_collections).into_iter().map(record_to_collection).collect(),
        list(raw_wiki).into_iter().map(record_to_wiki).collect(),
    )
}

/// { items, collections, wiki } payload used for archive.json and backups.
pub fn state_payload(items: &[Item], collections: &[Collection], wiki: &[WikiEntry]) -> Value {
    let mut map = Map::new();
    map.insert(
        "items".to_string(),
        serde_json::to_value(items).unwrap_or(Value::Array(Vec::new())),
    );
    map.insert(
        "collections".to_string(),
        serde_json::to_value(collections).unwrap_or(Value::Array(Vec::new())),
    );
    map.insert(
        "wiki".to_string(),
        serde_json::to_value(wiki).unwrap_or(Value::Array(Vec::new())),
    );
    Value::Object(map)
}

/// openDatabase from server.js: open (creating) archive.db and make sure the
/// three tables exist.
pub fn open_database() -> Result<Connection, String> {
    let path = db_file();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let conn = Connection::open(&path).map_err(|e| e.to_string())?;
    for table in ["items", "collections", "wiki"] {
        conn.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS {} (id TEXT PRIMARY KEY, data TEXT NOT NULL);",
            table
        ))
        .map_err(|e| e.to_string())?;
    }
    Ok(conn)
}

/// sqliteReadAll from server.js.
pub fn sqlite_read_all() -> Result<(Vec<Item>, Vec<Collection>, Vec<WikiEntry>), String> {
    let conn = open_database()?;
    let mut items = Vec::new();
    let mut collections = Vec::new();
    let mut wiki = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT data FROM items").map_err(|e| e.to_string())?;
        let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let text: String = row.get(0).map_err(|e| e.to_string())?;
            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                items.push(record_to_item(value));
            }
        }
    }
    {
        let mut stmt = conn
            .prepare("SELECT data FROM collections")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let text: String = row.get(0).map_err(|e| e.to_string())?;
            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                collections.push(record_to_collection(value));
            }
        }
    }
    {
        let mut stmt = conn.prepare("SELECT data FROM wiki").map_err(|e| e.to_string())?;
        let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let text: String = row.get(0).map_err(|e| e.to_string())?;
            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                wiki.push(record_to_wiki(value));
            }
        }
    }
    Ok((items, collections, wiki))
}

fn insert_record(tx: &Connection, table: &str, value: &mut Value) -> Result<(), String> {
    let id = match value.as_object_mut() {
        Some(map) => match map.get("id").and_then(Value::as_str) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => {
                let new_id = new_uuid();
                map.insert("id".to_string(), Value::String(new_id.clone()));
                new_id
            }
        },
        None => return Err("record is not an object".to_string()),
    };
    let data = serde_json::to_string(value).map_err(|e| e.to_string())?;
    tx.execute(
        &format!("INSERT INTO {} (id, data) VALUES (?1, ?2)", table),
        params![id, data],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// sqliteWriteAll from server.js: one transaction replacing all rows,
/// assigning a fresh UUID to records that lack an id.
pub fn sqlite_write_all(
    items: &[Item],
    collections: &[Collection],
    wiki: &[WikiEntry],
) -> Result<(), String> {
    let mut conn = open_database()?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    for table in ["items", "collections", "wiki"] {
        tx.execute(&format!("DELETE FROM {}", table), [])
            .map_err(|e| e.to_string())?;
    }
    for item in items {
        let mut value = serde_json::to_value(item).map_err(|e| e.to_string())?;
        insert_record(&tx, "items", &mut value)?;
    }
    for collection in collections {
        let mut value = serde_json::to_value(collection).map_err(|e| e.to_string())?;
        insert_record(&tx, "collections", &mut value)?;
    }
    for entry in wiki {
        let mut value = serde_json::to_value(entry).map_err(|e| e.to_string())?;
        insert_record(&tx, "wiki", &mut value)?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

/// loadState from server.js L149-184.
pub fn load_state() -> Result<Db, String> {
    for dir in [data_dir(), wiki_image_dir(), thumb_dir(), phash_dir()] {
        let _ = fs::create_dir_all(&dir);
    }
    let config = match read_json_file(&config_file()) {
        Some(raw) => config_from_raw(&raw),
        None => {
            let config = Config::default();
            let value = serde_json::to_value(&config).unwrap_or(Value::Null);
            let _ = write_json(&config_file(), &value);
            config
        }
    };
    let mut db = Db {
        config,
        ..Default::default()
    };
    if db.config.backend == "sqlite" {
        let (items, collections, wiki) = sqlite_read_all()?;
        db.items = items;
        db.collections = collections;
        db.wiki = wiki;
        if db.items.is_empty() && db.collections.is_empty() && db.wiki.is_empty() {
            // Empty database: migrate the JSON file across on first run.
            if let Some(raw) = read_json_file(&data_file()) {
                let (items, collections, wiki) = adopt_raw_state(&raw);
                db.items = items;
                db.collections = collections;
                db.wiki = wiki;
                sqlite_write_all(&db.items, &db.collections, &db.wiki)?;
            }
        }
    } else {
        let (items, collections, wiki) = match read_json_file(&data_file()) {
            Some(raw) => adopt_raw_state(&raw),
            None => (Vec::new(), Vec::new(), Vec::new()),
        };
        db.items = items;
        db.collections = collections;
        db.wiki = wiki;
        if db.items.is_empty() && db.collections.is_empty() && db.wiki.is_empty() {
            // No JSON data but a SQLite database exists: migrate back.
            let (items, collections, wiki) = sqlite_read_all()?;
            db.items = items;
            db.collections = collections;
            db.wiki = wiki;
            if !db.items.is_empty() || !db.collections.is_empty() || !db.wiki.is_empty() {
                let payload = state_payload(&db.items, &db.collections, &db.wiki);
                let _ = write_json(&data_file(), &payload);
            }
        }
    }
    let root = resolve_archive_root(&db.config);
    let _ = fs::create_dir_all(&root);
    Ok(db)
}

/// saveData from server.js L186-191: rotate a backup, write the active
/// backend, then flush pending config changes.
pub async fn save_data(state: &AppState) -> Result<(), String> {
    let (items, collections, wiki, backend) = {
        let db = state.db.read().await;
        (
            db.items.clone(),
            db.collections.clone(),
            db.wiki.clone(),
            db.config.backend.clone(),
        )
    };
    rotate_backup(&items, &collections, &wiki);
    if backend == "sqlite" {
        sqlite_write_all(&items, &collections, &wiki)?;
    } else {
        let payload = state_payload(&items, &collections, &wiki);
        write_json(&data_file(), &payload).map_err(|e| e.to_string())?;
    }
    if state.config_dirty() {
        let config = { state.db.read().await.config.clone() };
        save_config(&config)?;
        state.mark_config_clean();
    }
    Ok(())
}

/// saveConfig from server.js L192.
pub fn save_config(config: &Config) -> Result<(), String> {
    let value = serde_json::to_value(config).map_err(|e| e.to_string())?;
    write_json(&config_file(), &value).map_err(|e| e.to_string())?;
    Ok(())
}

/// backfillDimensions from server.js L199-214: header-only width/height
/// repair for image items archived before dimensions were captured.
pub async fn backfill_dimensions(state: &AppState) -> Result<(), String> {
    let changed = {
        let mut db = state.db.write().await;
        let root = resolve_archive_root(&db.config);
        let mut changed = false;
        for item in db.items.iter_mut() {
            if item.kind != "image" || (item.width > 0 && item.height > 0) {
                continue;
            }
            let abs = match from_stored_path(&root, &item.path) {
                Ok(p) => p,
                Err(_) => continue,
            };
            if !abs.exists() {
                continue;
            }
            if let Some((w, h)) = crate::normalize::image_dimensions(&abs) {
                if w > 0 && h > 0 {
                    item.width = w;
                    item.height = h;
                    changed = true;
                }
            }
        }
        changed
    };
    if changed {
        save_data(state).await?;
    }
    Ok(())
}

/// fileStamp from server.js L216-219 (local time, YYYYMMDD-HHMMSS).
pub fn file_stamp() -> String {
    let now = chrono::Local::now();
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        now.year(),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

/// /^archive-\d{8}-\d{6}\.json$/
pub fn backup_name_re(name: &str) -> bool {
    let b = name.as_bytes();
    if b.len() != 28 || !b.starts_with(b"archive-") || b[16] != b'-' || &b[23..] != b".json" {
        return false;
    }
    b[8..16].iter().all(|c| c.is_ascii_digit()) && b[17..23].iter().all(|c| c.is_ascii_digit())
}

/// parseBackupStamp from server.js L222-226: local-time epoch ms of a backup
/// filename stamp, or None when the name does not match.
pub fn parse_backup_stamp_ms(name: &str) -> Option<i64> {
    if !backup_name_re(name) {
        return None;
    }
    let y: i32 = name[8..12].parse().ok()?;
    let m: u32 = name[12..14].parse().ok()?;
    let d: u32 = name[14..16].parse().ok()?;
    let h: u32 = name[17..19].parse().ok()?;
    let mi: u32 = name[19..21].parse().ok()?;
    let s: u32 = name[21..23].parse().ok()?;
    // Stamps come from fileStamp(), so out-of-range components do not occur
    // in practice; JS would roll them over or produce an Invalid Date (whose
    // NaN comparisons skip the gap check), which matches returning None here.
    let nd = chrono::NaiveDate::from_ymd_opt(y, m, d)?.and_hms_opt(h, mi, s)?;
    let local = Local.from_local_datetime(&nd).single()?;
    Some(local.timestamp_millis())
}

/// rotateBackup from server.js L238-256: rolling timestamped snapshots with
/// an hourly minimum gap, capped at BACKUP_KEEP. Best-effort: failures never
/// break a save.
pub fn rotate_backup(items: &[Item], collections: &[Collection], wiki: &[WikiEntry]) {
    let dir = backup_dir();
    let _ = fs::create_dir_all(&dir);
    let list_backups = || -> Vec<String> {
        let mut names: Vec<String> = match fs::read_dir(&dir) {
            Ok(rd) => rd
                .filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect(),
            Err(_) => Vec::new(),
        };
        names.retain(|n| backup_name_re(n));
        names.sort();
        names
    };
    let existing = list_backups();
    if let Some(latest) = existing.last() {
        if let Some(ms) = parse_backup_stamp_ms(latest) {
            let now = chrono::Local::now().timestamp_millis();
            if now - ms < BACKUP_MIN_GAP_MS {
                return;
            }
        }
    }
    let stamp = file_stamp();
    let payload = state_payload(items, collections, wiki);
    let _ = write_json(&dir.join(format!("archive-{}.json", stamp)), &payload);
    let all = list_backups();
    let drop_count = all.len().saturating_sub(BACKUP_KEEP);
    for stale in all.iter().take(drop_count) {
        let _ = fs::remove_file(dir.join(stale));
    }
}