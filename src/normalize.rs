//! Metadata normalization: normalizeDate, parseTags, normalizeMeta,
//! imageDimensions (pure byte parse) and makeItem — ports of server.js L400-566.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{Datelike, Local, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};
use serde_json::{Map, Value};

use crate::jsutil::{js_bool, js_slice, js_to_string};
use crate::models::{
    new_uuid, mime_for_ext, Config, Item, CONTENT_RATINGS, VIDEO_EXT,
};
use crate::paths::{safe_segment, to_stored_path};

const MONTHS: [(&str, u32); 12] = [
    ("jan", 0), ("feb", 1), ("mar", 2), ("apr", 3), ("may", 4), ("jun", 5),
    ("jul", 6), ("aug", 7), ("sep", 8), ("oct", 9), ("nov", 10), ("dec", 11),
];

fn month_index(name: &str) -> Option<u32> {
    MONTHS.iter().find(|(n, _)| *n == name).map(|(_, m)| *m)
}

/// JS `date.toISOString()` for a millisecond timestamp; None when JS Date would
/// be Invalid (outside ±8.64e15 ms).
fn iso_from_ms(ms: i64) -> Option<String> {
    if ms.abs() > 8_640_000_000_000_000 {
        return None;
    }
    let dt = Utc.timestamp_millis_opt(ms).single()?;
    let y = dt.year();
    let year_str = if y > 9999 {
        format!("+{:06}", y)
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("{:04}", y)
    };
    Some(format!(
        "{}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        year_str,
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        ms.rem_euclid(1000)
    ))
}

/// The slice of V8 `new Date(string)` parsing the archive actually sees:
/// RFC3339/ISO forms (UTC or local per spec). Legacy formats fall through.
fn parse_js_date(raw: &str) -> Option<String> {
    // Date-time with offset or Z.
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
        return iso_from_ms(dt.timestamp_millis());
    }
    // Date-only forms are UTC per the ES spec.
    if let Ok(d) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        let nd = d.and_hms_opt(0, 0, 0)?;
        let utc = Utc.from_utc_datetime(&nd);
        return iso_from_ms(utc.timestamp_millis());
    }
    // Date-time without offset is local time.
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(nd) = NaiveDateTime::parse_from_str(raw, fmt) {
            if let Some(local) = Local.from_local_datetime(&nd).single() {
                return iso_from_ms(local.timestamp_millis());
            }
        }
    }
    // 'YYYY-MM' and bare 'YYYY' are local midnight in V8.
    if let Ok(nd) = NaiveDate::parse_from_str(raw, "%Y-%m") {
        if let Some(d) = nd.with_day(1) {
            if let Some(ndt) = d.and_hms_opt(0, 0, 0) {
                if let Some(local) = Local.from_local_datetime(&ndt).single() {
                    return iso_from_ms(local.timestamp_millis());
                }
            }
        }
    }
    if raw.len() == 4 && raw.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(y) = raw.parse::<i32>() {
            if let Some(d) = NaiveDate::from_ymd_opt(y, 1, 1) {
                if let Some(ndt) = d.and_hms_opt(0, 0, 0) {
                    if let Some(local) = Local.from_local_datetime(&ndt).single() {
                        return iso_from_ms(local.timestamp_millis());
                    }
                }
            }
        }
    }
    None
}

/// Twitter format "Thu Jul 27 11:20:43 +0000 2023" -> canonical UTC ISO.
/// Matches /^[A-Za-z]{3}\s+([A-Za-z]{3})\s+(\d{1,2})\s+(\d{1,2}):(\d{2}):(\d{2})\s+([+-]\d{4})\s+(\d{4})$/
fn parse_twitter_date(raw: &str) -> Option<String> {
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    if tokens.len() != 6 {
        return None;
    }
    let is_alpha3 = |t: &str| t.len() == 3 && t.chars().all(|c| c.is_ascii_alphabetic());
    let is_digits = |t: &str, min: usize, max: usize| {
        !t.is_empty() && t.len() >= min && t.len() <= max && t.chars().all(|c| c.is_ascii_digit())
    };
    if !is_alpha3(tokens[0]) || !is_alpha3(tokens[1]) {
        return None;
    }
    let mon = month_index(&tokens[1].to_ascii_lowercase())?;
    if !is_digits(tokens[2], 1, 2) {
        return None;
    }
    let time_parts: Vec<&str> = tokens[3].split(':').collect();
    if time_parts.len() != 3
        || !is_digits(time_parts[0], 1, 2)
        || !is_digits(time_parts[1], 2, 2)
        || !is_digits(time_parts[2], 2, 2)
    {
        return None;
    }
    let off = tokens[4];
    if off.len() != 5 {
        return None;
    }
    let off_bytes = off.as_bytes();
    if (off_bytes[0] != b'+' && off_bytes[0] != b'-')
        || !off_bytes[1..].iter().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    if !is_digits(tokens[5], 4, 4) {
        return None;
    }
    let year: u32 = tokens[5].parse().ok()?;
    let day: u32 = tokens[2].parse().ok()?;
    let hour: u32 = time_parts[0].parse().ok()?;
    let iso = format!(
        "{}-{}-{}T{}:{}:{}{}{}:{}",
        year,
        format!("{:02}", mon + 1),
        format!("{:02}", day),
        format!("{:02}", hour),
        time_parts[1],
        time_parts[2],
        &off[0..1],
        &off[1..3],
        &off[3..5]
    );
    // server.js re-parses the constructed string through new Date().
    let dt = chrono::DateTime::parse_from_rfc3339(&iso).ok()?;
    iso_from_ms(dt.timestamp_millis())
}

/// normalizeDate from server.js L401-423.
pub fn normalize_date(input: &Value) -> String {
    if !js_bool(input) {
        return String::new();
    }
    if let Some(n) = input.as_f64() {
        let ms = if n < 1e11 { n * 1000.0 } else { n };
        return iso_from_ms(ms as i64).unwrap_or_default();
    }
    let raw = js_to_string(input);
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    if raw.len() >= 10 && raw.len() <= 13 && raw.chars().all(|c| c.is_ascii_digit()) {
        // /^\d{10,13}$/
        let n: f64 = raw.parse().unwrap_or(f64::NAN);
        let ms = if n < 1e11 { n * 1000.0 } else { n };
        return iso_from_ms(ms as i64).unwrap_or_default();
    }
    if raw.len() == 8 && raw.chars().all(|c| c.is_ascii_digit()) {
        // /^\d{8}$/ -> YYYY-MM-DD recursion
        let s = format!("{}-{}-{}", &raw[0..4], &raw[4..6], &raw[6..8]);
        return normalize_date(&Value::String(s));
    }
    if let Some(iso) = parse_js_date(raw) {
        return iso;
    }
    if let Some(iso) = parse_twitter_date(raw) {
        return iso;
    }
    String::new()
}

/// /^(artist|char|character|series|copyright|general|tag):(.+)$/i
fn split_tag_prefix(tag: &str) -> Option<(&'static str, &str)> {
    const PREFIXES: [(&str, &str); 7] = [
        ("artist", "artist"),
        ("char", "character"),
        ("character", "character"),
        ("series", "copyright"),
        ("copyright", "copyright"),
        ("general", "general"),
        ("tag", "general"),
    ];
    let lower = tag.to_ascii_lowercase();
    for (prefix, category) in PREFIXES {
        let head_len = prefix.len() + 1;
        if lower.len() >= head_len && lower[..head_len] == format!("{}:", prefix) {
            let rest = &tag[head_len..];
            if !rest.is_empty() {
                return Some((category, rest));
            }
        }
    }
    None
}

/// parseTags from server.js L425-446. Only arrays are accepted; prefixed
/// entries like "artist:foo" also record the tag category in the config.
pub fn parse_tags(raw: &Value, config: &mut Config, dirty: &AtomicBool) -> Vec<String> {
    let entries: &[Value] = match raw {
        Value::Array(list) => list,
        _ => &[],
    };
    let mut out: Vec<String> = Vec::new();
    for entry in entries {
        // String(entry): null stringifies to "null" here (no ?? guard).
        let mut tag = match entry {
            Value::Null => "null".to_string(),
            other => js_to_string(other),
        };
        tag = tag.trim().to_string();
        if let Some((category, rest)) = split_tag_prefix(&tag) {
            if crate::models::CATEGORIES.contains(&category) {
                tag = rest.trim().to_string();
                if config.tagCategories.get(&tag).and_then(Value::as_str) != Some(category) {
                    config
                        .tagCategories
                        .insert(tag.clone(), Value::String(category.to_string()));
                    dirty.store(true, Ordering::Relaxed);
                }
            }
        }
        let seg = js_slice(&safe_segment(&tag, ""), 60).to_string();
        if !seg.is_empty() {
            out.push(seg);
        }
    }
    // [...new Set(out)].slice(0, 60)
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::new();
    for tag in out {
        if seen.insert(tag.clone()) {
            result.push(tag);
        }
    }
    result.truncate(60);
    result
}

/// JS `Number(value)`; NaN when unconvertible.
pub(crate) fn js_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Array(a) => match a.len() {
            0 => 0.0,
            1 => js_number(&a[0]),
            _ => f64::NAN,
        },
        Value::Object(_) => f64::NAN,
    }
}

pub struct NormalizedMeta {
    pub title: String,
    pub fandom: String,
    pub artist: String,
    pub tags: Vec<String>,
    pub rating: f64,
    pub favorite: bool,
    pub note: String,
    pub date: String,
    pub content_rating: String,
}

/// normalizeMeta from server.js L448-460.
pub fn normalize_meta(input: &Value, config: &mut Config, dirty: &AtomicBool) -> NormalizedMeta {
    let null = Value::Null;
    let title = js_to_string(input.get("title").unwrap_or(&null));
    let fandom = js_to_string(input.get("fandom").unwrap_or(&null));
    let artist = js_to_string(input.get("artist").unwrap_or(&null));
    let note = js_to_string(input.get("note").unwrap_or(&null));
    let rating_num = js_number(input.get("rating").unwrap_or(&null));
    // Number(x) || 0, then clamp to 0..5.
    let rating_num = if rating_num.is_nan() || rating_num == 0.0 {
        0.0
    } else {
        rating_num
    };
    let content_rating = match input.get("contentRating").and_then(Value::as_str) {
        Some(cr) if CONTENT_RATINGS.contains(&cr) => cr.to_string(),
        _ => {
            if !config.defaultContentRating.is_empty() {
                config.defaultContentRating.clone()
            } else {
                "safe".to_string()
            }
        }
    };
    NormalizedMeta {
        title: js_slice(title.trim(), 200).to_string(),
        fandom: js_slice(fandom.trim(), 120).to_string(),
        artist: js_slice(artist.trim(), 120).to_string(),
        tags: parse_tags(input.get("tags").unwrap_or(&null), config, dirty),
        rating: rating_num.min(5.0).max(0.0),
        favorite: js_bool(input.get("favorite").unwrap_or(&null)),
        note: js_slice(&note, 4000).to_string(),
        date: normalize_date(input.get("date").unwrap_or(&null)),
        content_rating,
    }
}

/// Best-effort image dimensions parsed straight from file headers
/// (PNG, GIF, BMP, WebP, JPEG, AVIF/HEIF). Only the first 64 KB is read.
/// Port of server.js imageDimensions.
pub fn image_dimensions(path: &Path) -> Option<(i64, i64)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut len = 0usize;
    loop {
        match file.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => {
                len += n;
                if len == buf.len() {
                    break;
                }
            }
            Err(_) => return None,
        }
    }
    dimensions_from_bytes(&buf[..len])
}

pub fn dimensions_from_bytes(buf: &[u8]) -> Option<(i64, i64)> {
    if buf.len() < 24 {
        return None;
    }
    let ascii = |start: usize, end: usize| -> String {
        buf.get(start..end)
            .map(|s| {
                s.iter()
                    .map(|b| if b.is_ascii() { *b as char } else { '\u{fffd}' })
                    .collect()
            })
            .unwrap_or_default()
    };
    // PNG: signature then IHDR with big-endian width/height at offsets 16/20.
    if buf[0] == 0x89 && buf[1] == 0x50 && buf[2] == 0x4e && buf[3] == 0x47
        && buf[4] == 0x0d && buf[5] == 0x0a && buf[6] == 0x1a && buf[7] == 0x0a
    {
        return Some((
            u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]) as i64,
            u32::from_be_bytes([buf[20], buf[21], buf[22], buf[23]]) as i64,
        ));
    }
    // GIF: logical screen width/height, little-endian u16 at offsets 6/8.
    if ascii(0, 3) == "GIF" && (ascii(3, 6) == "87a" || ascii(3, 6) == "89a") {
        return Some((
            u16::from_le_bytes([buf[6], buf[7]]) as i64,
            u16::from_le_bytes([buf[8], buf[9]]) as i64,
        ));
    }
    // BMP: DIB header signed width/height at offsets 18/22.
    if ascii(0, 2) == "BM" && buf.len() >= 26 {
        let w = i32::from_le_bytes([buf[18], buf[19], buf[20], buf[21]]);
        let h = i32::from_le_bytes([buf[22], buf[23], buf[24], buf[25]]);
        return Some((w.unsigned_abs() as i64, h.unsigned_abs() as i64));
    }
    // WebP: RIFF container with VP8 (lossy), VP8L (lossless) or VP8X (extended).
    if ascii(0, 4) == "RIFF" && ascii(8, 12) == "WEBP" {
        let fourcc = ascii(12, 16);
        if fourcc == "VP8 " && buf.len() >= 30 && buf[23] == 0x9d && buf[24] == 0x01 && buf[25] == 0x2a
        {
            let w = u16::from_le_bytes([buf[26], buf[27]]) as i64 & 0x3fff;
            let h = u16::from_le_bytes([buf[28], buf[29]]) as i64 & 0x3fff;
            return Some((w, h));
        }
        if fourcc == "VP8L" && buf.len() >= 25 && buf[20] == 0x2f {
            // Bitwise ops in JS go through ToInt32, so replicate the i32 shift.
            let bits = i32::from_le_bytes([buf[21], buf[22], buf[23], buf[24]]);
            let w = ((bits & 0x3fff) as i64) + 1;
            let h = ((bits >> 14) & 0x3fff) as i64 + 1;
            return Some((w, h));
        }
        if fourcc == "VP8X" && buf.len() >= 27 {
            let w = 1 + buf[21] as i64 + (buf[22] as i64) * 256 + (buf[23] as i64) * 65536;
            let h = 1 + buf[24] as i64 + (buf[25] as i64) * 65536 + (buf[26] as i64) * 65536 * 256;
            return Some((w, h));
        }
        return None;
    }
    // JPEG: walk the marker segments to the first start-of-frame header.
    if buf[0] == 0xff && buf[1] == 0xd8 {
        let len = buf.len();
        let mut offset = 2usize;
        while offset + 9 < len {
            if buf[offset] != 0xff {
                offset += 1;
                continue;
            }
            let marker = buf[offset + 1];
            if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
                offset += 2;
                continue;
            }
            if marker == 0xd9 || marker == 0xda {
                break;
            }
            let length = u16::from_be_bytes([buf[offset + 2], buf[offset + 3]]) as usize;
            if length < 2 {
                break;
            }
            // SOF0-SOF3, SOF5-SOF7, SOF9-SOF11, SOF13-SOF15 carry the geometry;
            // DHT (0xc4), JPG (0xc8) and DAC (0xcc) do not.
            if (0xc0..=0xcf).contains(&marker) && marker != 0xc4 && marker != 0xc8 && marker != 0xcc
            {
                let height = u16::from_be_bytes([buf[offset + 5], buf[offset + 6]]) as i64;
                let width = u16::from_be_bytes([buf[offset + 7], buf[offset + 8]]) as i64;
                return Some((width, height));
            }
            offset += 2 + length;
        }
        return None;
    }
    // AVIF/HEIF: best-effort scan for an ispe (image spatial properties) box.
    if let Some(pos) = find_subslice(buf, b"ispe") {
        if pos > 0 && pos + 16 <= buf.len() {
            let w =
                u32::from_be_bytes([buf[pos + 8], buf[pos + 9], buf[pos + 10], buf[pos + 11]]) as i64;
            let h =
                u32::from_be_bytes([buf[pos + 12], buf[pos + 13], buf[pos + 14], buf[pos + 15]]) as i64;
            return Some((w, h));
        }
    }
    None
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn extra_str(extra: &Map<String, Value>, key: &str) -> String {
    match extra.get(key) {
        Some(v) if js_bool(v) => js_to_string(v),
        _ => String::new(),
    }
}

/// makeItem from server.js L542-566.
pub fn make_item(
    meta: &Value,
    filename: &str,
    absolute: &Path,
    root: &Path,
    extra: &Map<String, Value>,
    config: &mut Config,
    dirty: &AtomicBool,
) -> Item {
    let ext = js_extname_lower(filename);
    let is_video = VIDEO_EXT.contains(&ext.as_str());
    let now = iso_from_ms(chrono::Local::now().timestamp_millis()).unwrap_or_default();
    let dims = if is_video {
        None
    } else {
        image_dimensions(absolute)
    };
    let size = match extra.get("size") {
        Some(v) if js_bool(v) => v
            .as_i64()
            .or_else(|| v.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        _ => 0,
    };
    let mut item = Item {
        id: new_uuid(),
        filename: absolute
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        path: to_stored_path(root, absolute),
        mime: mime_for_ext(&ext).map(String::from).unwrap_or_else(|| {
            if is_video {
                "video/mp4"
            } else {
                "image/jpeg"
            }
            .to_string()
        }),
        kind: if is_video { "video" } else { "image" }.to_string(),
        size,
        width: dims.map(|d| d.0).unwrap_or(0),
        height: dims.map(|d| d.1).unwrap_or(0),
        hash: extra_str(extra, "hash"),
        sourcePath: extra_str(extra, "sourcePath"),
        sourceUrl: extra_str(extra, "sourceUrl"),
        sourceHandle: extra_str(extra, "sourceHandle"),
        sourceAuthor: extra_str(extra, "sourceAuthor"),
        sourceText: extra_str(extra, "sourceText"),
        collectionIds: Vec::new(),
        addedAt: now.clone(),
        title: String::new(),
        fandom: String::new(),
        artist: String::new(),
        tags: Vec::new(),
        rating: 0.0,
        favorite: false,
        contentRating: String::new(),
        date: String::new(),
        note: String::new(),
        phash: None,
        extra: Map::new(),
    };
    let normalized = normalize_meta(meta, config, dirty);
    item.title = normalized.title;
    item.fandom = normalized.fandom;
    item.artist = normalized.artist;
    item.tags = normalized.tags;
    item.rating = normalized.rating;
    item.favorite = normalized.favorite;
    item.note = normalized.note;
    item.contentRating = normalized.content_rating;
    // date: normalizeDate(extra.date) || normalizeDate(meta.date) || now
    let d1 = normalize_date(extra.get("date").unwrap_or(&Value::Null));
    let d2 = normalize_date(meta.get("date").unwrap_or(&Value::Null));
    item.date = if !d1.is_empty() {
        d1
    } else if !d2.is_empty() {
        d2
    } else {
        now
    };
    item
}

fn js_extname_lower(filename: &str) -> String {
    crate::paths::js_extname(filename).to_lowercase()
}