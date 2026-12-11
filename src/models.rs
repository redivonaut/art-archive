//! Data models and shared constants. JSON shapes match server.js exactly;
//! unknown fields round-trip through the flattened `extra` maps because the
//! Node server spreads raw JSON records everywhere.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::jsutil::{js_bool, js_to_string};

pub const CSV_COLUMNS: [&str; 23] = [
    "id", "filename", "path", "title", "fandom", "artist", "tags", "rating",
    "favorite", "contentRating", "date", "addedAt", "size", "width", "height",
    "mime", "kind", "sourceUrl", "sourceHandle", "sourceAuthor", "sourceText",
    "note", "collectionIds",
];

pub const CATEGORIES: [&str; 4] = ["artist", "copyright", "character", "general"];
pub const WIKI_TYPES: [&str; 4] = ["artist", "copyright", "character", "general"];
pub const CONTENT_RATINGS: [&str; 3] = ["safe", "suggestive", "explicit"];

pub const IMAGE_EXT: [&str; 7] = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".avif"];
pub const VIDEO_EXT: [&str; 6] = [".mp4", ".webm", ".mkv", ".mov", ".avi", ".m4v"];
pub const MEDIA_EXT: [&str; 13] = [
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".avif",
    ".mp4", ".webm", ".mkv", ".mov", ".avi", ".m4v",
];
pub const THUMB_SUPPORTED_EXT: [&str; 7] = [".jpg", ".jpeg", ".png", ".gif", ".bmp", ".tif", ".tiff"];

/// The MIME map from server.js (keys are lowercase extensions with a dot).
pub fn mime_for_ext(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        ".html" => "text/html; charset=utf-8",
        ".css" => "text/css; charset=utf-8",
        ".js" => "text/javascript; charset=utf-8",
        ".json" => "application/json; charset=utf-8",
        ".svg" => "image/svg+xml",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".webp" => "image/webp",
        ".bmp" => "image/bmp",
        ".avif" => "image/avif",
        ".mp4" => "video/mp4",
        ".webm" => "video/webm",
        ".mkv" => "video/x-matroska",
        ".mov" => "video/quicktime",
        ".avi" => "video/x-msvideo",
        ".m4v" => "video/x-m4v",
        ".txt" => "text/plain; charset=utf-8",
        _ => return None,
    })
}

pub fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Ratings serialize as integers when whole (JSON.stringify(4) -> 4, not 4.0).
fn serialize_rating<S>(value: &f64, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9.0e15 {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}

/// One archive item. Field set mirrors makeItem + normalizeMeta in server.js.
#[allow(non_snake_case)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub filename: String,
    pub path: String,
    pub title: String,
    pub fandom: String,
    pub artist: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, serialize_with = "serialize_rating")]
    pub rating: f64,
    #[serde(default)]
    pub favorite: bool,
    pub contentRating: String,
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub addedAt: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub width: i64,
    #[serde(default)]
    pub height: i64,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub sourcePath: String,
    #[serde(default)]
    pub sourceUrl: String,
    #[serde(default)]
    pub sourceHandle: String,
    #[serde(default)]
    pub sourceAuthor: String,
    #[serde(default)]
    pub sourceText: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub collectionIds: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phash: Option<String>,
    /// Unknown fields are preserved verbatim (Node spreads raw records).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Item {
    /// Best-effort conversion of a raw JSON record; never fails. Known fields
    /// are coerced, everything else stays in `extra`.
    pub fn from_lossy(value: Value) -> Item {
        let mut map = match value {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let id = map
            .remove("id")
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(new_uuid);
        Item {
            id,
            filename: take_string(&mut map, "filename"),
            path: take_string(&mut map, "path"),
            title: take_string(&mut map, "title"),
            fandom: take_string(&mut map, "fandom"),
            artist: take_string(&mut map, "artist"),
            tags: take_string_vec(&mut map, "tags"),
            rating: take_f64(&mut map, "rating"),
            favorite: take_bool(&mut map, "favorite"),
            contentRating: take_string(&mut map, "contentRating"),
            date: take_string(&mut map, "date"),
            addedAt: take_string(&mut map, "addedAt"),
            size: take_i64(&mut map, "size"),
            width: take_i64(&mut map, "width"),
            height: take_i64(&mut map, "height"),
            mime: take_string(&mut map, "mime"),
            kind: take_string(&mut map, "kind"),
            hash: take_string(&mut map, "hash"),
            sourcePath: take_string(&mut map, "sourcePath"),
            sourceUrl: take_string(&mut map, "sourceUrl"),
            sourceHandle: take_string(&mut map, "sourceHandle"),
            sourceAuthor: take_string(&mut map, "sourceAuthor"),
            sourceText: take_string(&mut map, "sourceText"),
            note: take_string(&mut map, "note"),
            collectionIds: take_string_vec(&mut map, "collectionIds"),
            phash: map.remove("phash").and_then(|v| v.as_str().map(String::from)),
            extra: map,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Collection {
    pub id: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Collection {
    pub fn from_lossy(value: Value) -> Collection {
        let mut map = match value {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let id = map
            .remove("id")
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(new_uuid);
        Collection { id, extra: map }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WikiLink {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub label: String,
}

#[allow(non_snake_case)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WikiEntry {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub r#type: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub links: Vec<WikiLink>,
    #[serde(default)]
    pub implications: Vec<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub auto: bool,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub imageSource: String,
    #[serde(default)]
    pub avatarUrl: String,
    #[serde(default)]
    pub createdAt: String,
    #[serde(default)]
    pub updatedAt: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl WikiEntry {
    pub fn from_lossy(value: Value) -> WikiEntry {
        let mut map = match value {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let id = map
            .remove("id")
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(new_uuid);
        let links = match map.remove("links") {
            Some(Value::Array(list)) => list
                .iter()
                .filter_map(|v| {
                    let obj = v.as_object()?;
                    Some(WikiLink {
                        url: obj.get("url").map(js_to_string).unwrap_or_default(),
                        label: obj.get("label").map(js_to_string).unwrap_or_default(),
                    })
                })
                .collect(),
            _ => Vec::new(),
        };
        WikiEntry {
            id,
            name: take_string(&mut map, "name"),
            r#type: take_string(&mut map, "type"),
            aliases: take_string_vec(&mut map, "aliases"),
            links,
            implications: take_string_vec(&mut map, "implications"),
            notes: take_string(&mut map, "notes"),
            auto: take_bool(&mut map, "auto"),
            image: take_string(&mut map, "image"),
            imageSource: take_string(&mut map, "imageSource"),
            avatarUrl: take_string(&mut map, "avatarUrl"),
            createdAt: take_string(&mut map, "createdAt"),
            updatedAt: take_string(&mut map, "updatedAt"),
            extra: map,
        }
    }
}

/// Runtime config. Defaults match DEFAULT_CONFIG in server.js; unknown keys
/// from config.json round-trip through `extra`.
#[allow(non_snake_case)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    pub archiveRoot: String,
    pub organizeTemplate: String,
    pub defaultFandom: String,
    pub defaultArtist: String,
    #[serde(default)]
    pub sourceFolders: Vec<Value>,
    #[serde(default = "default_duplicate_handling")]
    pub duplicateHandling: Value,
    #[serde(default = "default_backend")]
    pub backend: String,
    #[serde(default)]
    pub tagCategories: Map<String, Value>,
    #[serde(default = "default_content_rating")]
    pub defaultContentRating: String,
    #[serde(default)]
    pub saucenaoApiKey: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_duplicate_handling() -> Value {
    Value::String("skip".to_string())
}

fn default_backend() -> String {
    "json".to_string()
}

fn default_content_rating() -> String {
    "safe".to_string()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            archiveRoot: "archive".to_string(),
            organizeTemplate: "{fandom}/{artist}/{filename}".to_string(),
            defaultFandom: "Unsorted".to_string(),
            defaultArtist: "Unknown".to_string(),
            sourceFolders: Vec::new(),
            duplicateHandling: Value::String("skip".to_string()),
            backend: "json".to_string(),
            tagCategories: Map::new(),
            defaultContentRating: "safe".to_string(),
            saucenaoApiKey: String::new(),
            extra: Map::new(),
        }
    }
}

fn coerce_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => js_to_string(other),
    }
}

/// `{ ...DEFAULT_CONFIG, ...parsed }` — known keys override the defaults,
/// unknown keys are kept verbatim. Non-object JSON spreads nothing meaningful;
/// arrays spread index keys like the JS object spread does.
pub fn config_from_raw(parsed: &Value) -> Config {
    let mut config = Config::default();
    match parsed {
        Value::Object(map) => config.apply_raw(map),
        Value::Array(list) => {
            for (i, v) in list.iter().enumerate() {
                config.extra.insert(i.to_string(), v.clone());
            }
        }
        _ => {}
    }
    config
}

impl Config {
    pub fn apply_raw(&mut self, map: &Map<String, Value>) {
        for (key, value) in map {
            match key.as_str() {
                "archiveRoot" => self.archiveRoot = coerce_string(value),
                "organizeTemplate" => self.organizeTemplate = coerce_string(value),
                "defaultFandom" => self.defaultFandom = coerce_string(value),
                "defaultArtist" => self.defaultArtist = coerce_string(value),
                "sourceFolders" => {
                    self.sourceFolders = value.as_array().cloned().unwrap_or_default();
                }
                "duplicateHandling" => self.duplicateHandling = value.clone(),
                "backend" => self.backend = coerce_string(value),
                "tagCategories" => {
                    self.tagCategories = value.as_object().cloned().unwrap_or_default();
                }
                "defaultContentRating" => self.defaultContentRating = coerce_string(value),
                "saucenaoApiKey" => self.saucenaoApiKey = coerce_string(value),
                _ => {
                    self.extra.insert(key.clone(), value.clone());
                }
            }
        }
    }
}

fn take_string(map: &mut Map<String, Value>, key: &str) -> String {
    match map.remove(key) {
        Some(v) => js_to_string(&v),
        None => String::new(),
    }
}

fn take_string_vec(map: &mut Map<String, Value>, key: &str) -> Vec<String> {
    match map.remove(key) {
        Some(Value::Array(list)) => list.iter().map(js_to_string).collect(),
        _ => Vec::new(),
    }
}

fn take_bool(map: &mut Map<String, Value>, key: &str) -> bool {
    match map.remove(key) {
        Some(v) => js_bool(&v),
        None => false,
    }
}

fn take_f64(map: &mut Map<String, Value>, key: &str) -> f64 {
    match map.remove(key) {
        Some(v) => v.as_f64().unwrap_or(0.0),
        None => 0.0,
    }
}

fn take_i64(map: &mut Map<String, Value>, key: &str) -> i64 {
    match map.remove(key) {
        Some(v) => v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).unwrap_or(0),
        None => 0,
    }
}