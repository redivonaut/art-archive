//! Pure wiki-domain helpers — ports of the wiki functions in server.js
//! (L572-700, L735-744, L785-808). Everything here works on the in-memory
//! `Db` and never touches the filesystem except clear_wiki_image.

use std::collections::HashSet;
use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::jsutil::{js_bool, js_slice, js_to_string};
use crate::models::{new_uuid, Item, WikiEntry, WikiLink, WIKI_TYPES};
use crate::paths::{js_extname, wiki_image_dir};
use crate::state::Db;

/// wikiKey from server.js L572-574: trim, lowercase, drop one leading @,
/// collapse whitespace runs to a single underscore.
pub fn wiki_key(value: &str) -> String {
    let lower = value.trim().to_lowercase();
    let without_at = lower.strip_prefix('@').unwrap_or(lower.as_str());
    let mut out = String::with_capacity(without_at.len());
    let mut in_ws = false;
    for c in without_at.chars() {
        if c.is_whitespace() {
            if !in_ws {
                out.push('_');
            }
            in_ws = true;
        } else {
            out.push(c);
            in_ws = false;
        }
    }
    out
}

/// findWiki from server.js L576-581: index of the entry whose name or alias
/// matches, or None.
pub fn find_wiki(wiki: &[WikiEntry], name: &str) -> Option<usize> {
    let key = wiki_key(name);
    if key.is_empty() {
        return None;
    }
    wiki.iter().position(|entry| {
        wiki_key(&entry.name) == key
            || entry
                .aliases
                .iter()
                .any(|alias| wiki_key(alias) == key)
    })
}

/// The set of wiki keys an entry answers to (name + aliases, empties dropped).
fn entry_names(entry: &WikiEntry) -> HashSet<String> {
    let mut names = HashSet::new();
    for value in std::iter::once(entry.name.as_str()).chain(entry.aliases.iter().map(|a| a.as_str())) {
        let key = wiki_key(value);
        if !key.is_empty() {
            names.insert(key);
        }
    }
    names
}

fn item_matches_names(item: &Item, names: &HashSet<String>) -> bool {
    std::iter::once(item.artist.as_str())
        .chain(std::iter::once(item.fandom.as_str()))
        .chain(item.tags.iter().map(|t| t.as_str()))
        .any(|value| {
            let key = wiki_key(value);
            !key.is_empty() && names.contains(&key)
        })
}

/// wikiItemCount from server.js L583-587.
pub fn wiki_item_count(db: &Db, entry: &WikiEntry) -> usize {
    let names = entry_names(entry);
    db.items
        .iter()
        .filter(|item| item_matches_names(item, &names))
        .count()
}

/// wikiWithCounts from server.js L589-591.
pub fn wiki_with_counts(db: &Db) -> Vec<Value> {
    db.wiki
        .iter()
        .map(|entry| {
            let mut value =
                serde_json::to_value(entry).unwrap_or_else(|_| Value::Object(Map::new()));
            if let Value::Object(map) = &mut value {
                map.insert(
                    "total".to_string(),
                    Value::Number(wiki_item_count(db, entry).into()),
                );
            }
            value
        })
        .collect()
}

/// wikiRelatedItems from server.js L668-672.
pub fn wiki_related_items(db: &Db, entry: &WikiEntry) -> Vec<Item> {
    let names = entry_names(entry);
    db.items
        .iter()
        .filter(|item| item_matches_names(item, &names))
        .cloned()
        .collect()
}

/// pickWikiArtwork from server.js L674-678: newest image by
/// `date || addedAt` (ISO strings collate identically to localeCompare).
pub fn pick_wiki_artwork(db: &Db, entry: &WikiEntry) -> Option<Item> {
    let mut candidates: Vec<Item> = wiki_related_items(db, entry)
        .into_iter()
        .filter(|item| item.kind == "image" && !item.path.is_empty())
        .collect();
    candidates.sort_by(|a, b| {
        let da = if a.date.is_empty() {
            a.addedAt.as_str()
        } else {
            a.date.as_str()
        };
        let dbb = if b.date.is_empty() {
            b.addedAt.as_str()
        } else {
            b.date.as_str()
        };
        dbb.cmp(da)
    });
    candidates.into_iter().next()
}

fn is_http_url(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// `String(value || '')` for optional JSON values.
fn js_str_or_empty(value: Option<&Value>) -> String {
    match value {
        Some(v) if js_bool(v) => js_to_string(v),
        _ => String::new(),
    }
}

fn split_on_chars(s: &str, chars: &[char]) -> Vec<String> {
    s.split(chars).map(String::from).collect()
}

/// ensureWiki from server.js L593-619. `extra` may carry `aliases`, `links`
/// and `avatarUrl`; returns true when a new entry was created.
pub fn ensure_wiki(db: &mut Db, name: &str, r#type: &str, extra: &Value) -> bool {
    let canonical = js_slice(name.trim(), 120).to_string();
    let lower = canonical.to_lowercase();
    if canonical.is_empty() || lower == "unknown" || lower == "unsorted" {
        return false;
    }
    if find_wiki(&db.wiki, &canonical).is_some() {
        return false;
    }
    let now = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let mut entry = WikiEntry {
        id: new_uuid(),
        name: canonical,
        r#type: if WIKI_TYPES.contains(&r#type) {
            r#type.to_string()
        } else {
            "general".to_string()
        },
        aliases: Vec::new(),
        links: Vec::new(),
        implications: Vec::new(),
        notes: String::new(),
        auto: true,
        image: String::new(),
        imageSource: String::new(),
        avatarUrl: String::new(),
        createdAt: now.clone(),
        updatedAt: now,
        extra: Map::new(),
    };
    if let Some(Value::Array(list)) = extra.get("aliases") {
        for alias in list {
            let trimmed = js_to_string(alias).trim().to_string();
            let without_at = trimmed.strip_prefix('@').unwrap_or(trimmed.as_str());
            let value = js_slice(without_at, 80).to_string();
            if value.is_empty() {
                continue;
            }
            let value_key = wiki_key(&value);
            if value_key == wiki_key(&entry.name) {
                continue;
            }
            if !entry
                .aliases
                .iter()
                .any(|a| wiki_key(a) == value_key)
            {
                entry.aliases.push(value);
            }
        }
    }
    if let Some(Value::Array(list)) = extra.get("links") {
        for link in list {
            let url = js_slice(
                &js_to_string(link.get("url").unwrap_or(&Value::Null))
                    .trim()
                    .to_string(),
                500,
            )
            .to_string();
            if is_http_url(&url) {
                let label = js_slice(
                    &js_to_string(link.get("label").unwrap_or(&Value::Null))
                        .trim()
                        .to_string(),
                    80,
                )
                .to_string();
                entry.links.push(WikiLink { url, label });
            }
        }
    }
    if entry.r#type == "artist" {
        if let Some(avatar) = extra.get("avatarUrl") {
            if js_bool(avatar) {
                entry.avatarUrl = js_slice(&js_to_string(avatar), 500).to_string();
            }
        }
    }
    db.wiki.push(entry);
    true
}

/// ensureWikiForItem from server.js L621-644: creates wiki entries for the
/// artist, fandom and every tag; returns the affected entries.
pub fn ensure_wiki_for_item(db: &mut Db, meta: &Value, extra: &Value) -> Vec<WikiEntry> {
    let mut affected: Vec<WikiEntry> = Vec::new();

    let artist_value = meta.get("artist").cloned().unwrap_or(Value::Null);
    if js_bool(&artist_value) {
        let artist = js_to_string(&artist_value);
        let mut options = Map::new();
        let mut aliases = Vec::new();
        for key in ["sourceHandle", "sourceAuthor"] {
            if let Some(v) = extra.get(key) {
                if js_bool(v) {
                    aliases.push(v.clone());
                }
            }
        }
        options.insert("aliases".to_string(), Value::Array(aliases));
        if let Some(avatar) = extra.get("avatarUrl") {
            options.insert("avatarUrl".to_string(), avatar.clone());
        }
        let source_url = extra.get("sourceUrl").cloned().unwrap_or(Value::Null);
        let links = if js_bool(&source_url) {
            let handle = extra.get("sourceHandle").cloned().unwrap_or(Value::Null);
            let label = if js_bool(&handle) {
                format!("@{}", js_to_string(&handle))
            } else {
                "Source".to_string()
            };
            vec![serde_json::json!({ "url": source_url, "label": label })]
        } else {
            Vec::new()
        };
        options.insert("links".to_string(), Value::Array(links));
        ensure_wiki(db, &artist, "artist", &Value::Object(options));
        if let Some(idx) = find_wiki(&db.wiki, &artist) {
            affected.push(db.wiki[idx].clone());
        }
    }

    let fandom_value = meta.get("fandom").cloned().unwrap_or(Value::Null);
    if js_bool(&fandom_value) {
        let fandom = js_to_string(&fandom_value);
        ensure_wiki(db, &fandom, "copyright", &Value::Object(Map::new()));
        if let Some(idx) = find_wiki(&db.wiki, &fandom) {
            affected.push(db.wiki[idx].clone());
        }
    }

    if let Some(Value::Array(tags)) = meta.get("tags") {
        let artist_lower = js_str_or_empty(Some(&artist_value)).to_lowercase();
        let fandom_lower = js_str_or_empty(Some(&fandom_value)).to_lowercase();
        for tag in tags {
            if !js_bool(tag) {
                continue;
            }
            let tag_str = js_to_string(tag);
            let override_value = db.config.tagCategories.get(&tag_str).cloned();
            let mut r#type = None;
            if let Some(v) = &override_value {
                if js_bool(v) {
                    if let Some(s) = v.as_str() {
                        if WIKI_TYPES.contains(&s) {
                            r#type = Some(s.to_string());
                        }
                    }
                }
            }
            let r#type = r#type.unwrap_or_else(|| {
                let t = tag_str.to_lowercase();
                if t == artist_lower {
                    "artist".to_string()
                } else if t == fandom_lower {
                    "copyright".to_string()
                } else {
                    "general".to_string()
                }
            });
            ensure_wiki(db, &tag_str, &r#type, &Value::Object(Map::new()));
            if let Some(idx) = find_wiki(&db.wiki, &tag_str) {
                affected.push(db.wiki[idx].clone());
            }
        }
    }

    affected
}

/// renameWikiReferences from server.js L646-666. Returns true when
/// config.tagCategories changed (the caller then marks the config dirty).
pub fn rename_wiki_references(db: &mut Db, old_name: &str, new_name: &str) -> bool {
    let old_key = wiki_key(old_name);
    if old_key.is_empty() || old_key == wiki_key(new_name) {
        return false;
    }
    for item in &mut db.items {
        if wiki_key(&item.artist) == old_key {
            item.artist = new_name.to_string();
        }
        if wiki_key(&item.fandom) == old_key {
            item.fandom = new_name.to_string();
        }
        for tag in &mut item.tags {
            if wiki_key(tag) == old_key {
                *tag = new_name.to_string();
            }
        }
    }
    let mut dirty = false;
    let moved: Vec<(String, Value)> = db
        .config
        .tagCategories
        .iter()
        .filter(|(tag, _)| wiki_key(tag) == old_key)
        .map(|(tag, v)| (tag.clone(), v.clone()))
        .collect();
    for (tag, category) in moved {
        db.config.tagCategories.remove(&tag);
        db.config.tagCategories.insert(new_name.to_string(), category);
        dirty = true;
    }
    for entry in &mut db.wiki {
        for imp in &mut entry.implications {
            if wiki_key(imp) == old_key {
                *imp = new_name.to_string();
            }
        }
    }
    dirty
}

pub(crate) fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// /^[A-Za-z0-9_-]+\.[A-Za-z0-9]+$/ — exactly one dot, safe character classes.
fn is_wiki_image_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let mut dots = 0usize;
    let mut dot_at = usize::MAX;
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'.' {
            dots += 1;
            dot_at = i;
        }
    }
    if dots != 1 || dot_at == 0 || dot_at + 1 >= bytes.len() {
        return false;
    }
    bytes[..dot_at]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
        && bytes[dot_at + 1..].iter().all(|b| b.is_ascii_alphanumeric())
}

/// wikiImageFile from server.js L681-685.
pub fn wiki_image_file(entry: &WikiEntry) -> Option<PathBuf> {
    if entry.image.is_empty() {
        return None;
    }
    let name = basename(&entry.image);
    if is_wiki_image_name(name) {
        Some(wiki_image_dir().join(name))
    } else {
        None
    }
}

/// imageExtFrom from server.js L687-700.
pub fn image_ext_from(url: &str, mime: Option<&str>) -> &'static str {
    if let Some(mime) = mime {
        let by_mime = match mime {
            "image/jpeg" => ".jpg",
            "image/png" => ".png",
            "image/gif" => ".gif",
            "image/webp" => ".webp",
            "image/avif" => ".avif",
            "image/bmp" => ".bmp",
            _ => "",
        };
        if !by_mime.is_empty() {
            return by_mime;
        }
    }
    if let Ok(parsed) = url::Url::parse(url) {
        let ext = js_extname(parsed.path()).to_lowercase();
        match ext.as_str() {
            ".jpg" | ".jpeg" => return ".jpg",
            ".png" => return ".png",
            ".gif" => return ".gif",
            ".webp" => return ".webp",
            ".avif" => return ".avif",
            ".bmp" => return ".bmp",
            _ => {}
        }
    }
    ".jpg"
}

/// Removes `_normal`, `_bigger`, `_mini` or `_<w>x<h>` sitting immediately
/// before a final `[A-Za-z0-9]+` extension (server.js L740's lookahead).
fn strip_avatar_variant(path: &str) -> String {
    let bytes = path.as_bytes();
    let Some(dot) = bytes.iter().rposition(|b| *b == b'.') else {
        return path.to_string();
    };
    let ext = &path[dot + 1..];
    if ext.is_empty() || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return path.to_string();
    }
    let stem = &path[..dot];
    let stem_lower = stem.to_lowercase();
    for keyword in ["_normal", "_bigger", "_mini"] {
        if stem_lower.ends_with(keyword) {
            let cut = stem.len() - keyword.len();
            return format!("{}{}", &stem[..cut], &path[dot..]);
        }
    }
    if let Some(us) = stem.rfind('_') {
        let tail = &stem[us + 1..];
        if let Some(x) = tail.find('x') {
            let (a, b) = (&tail[..x], &tail[x + 1..]);
            if !a.is_empty()
                && a.bytes().all(|c| c.is_ascii_digit())
                && !b.is_empty()
                && b.bytes().all(|c| c.is_ascii_digit())
            {
                return format!("{}{}", &stem[..us], &path[dot..]);
            }
        }
    }
    path.to_string()
}

/// profileImageUrl from server.js L735-744.
pub fn profile_image_url(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut parsed) => {
            if parsed.host_str() == Some("pbs.twimg.com") {
                let new_path = strip_avatar_variant(parsed.path());
                let _ = parsed.set_path(&new_path);
            }
            parsed.to_string()
        }
        Err(_) => raw.to_string(),
    }
}

/// clearWikiImage from server.js L785-791.
pub fn clear_wiki_image(entry: &mut WikiEntry) {
    if let Some(old) = wiki_image_file(entry) {
        let _ = std::fs::remove_file(old);
    }
    entry.image = String::new();
    entry.imageSource = String::new();
}

/// applyWikiFields from server.js L793-808.
pub fn apply_wiki_fields(entry: &mut WikiEntry, body: &Value) {
    // aliases: array or newline/comma-separated string; @ stripped, deduped.
    let alias_input: Vec<Value> = match body.get("aliases") {
        Some(Value::Array(list)) => list.clone(),
        other => split_on_chars(&js_str_or_empty(other), &['\n', ','])
            .into_iter()
            .map(Value::String)
            .collect(),
    };
    let mut seen = HashSet::new();
    let mut aliases: Vec<String> = Vec::new();
    for a in &alias_input {
        let trimmed = js_str_or_empty(Some(a)).trim().to_string();
        let without_at = trimmed.strip_prefix('@').unwrap_or(trimmed.as_str());
        let value = js_slice(without_at, 80).to_string();
        if value.is_empty() {
            continue;
        }
        if seen.insert(value.clone()) {
            aliases.push(value);
        }
    }
    let name_key = wiki_key(&entry.name);
    aliases.retain(|a| wiki_key(a) != name_key);
    aliases.truncate(30);
    entry.aliases = aliases;

    // implications: same shape, no @ stripping.
    let imp_input: Vec<Value> = match body.get("implications") {
        Some(Value::Array(list)) => list.clone(),
        other => split_on_chars(&js_str_or_empty(other), &['\n', ','])
            .into_iter()
            .map(Value::String)
            .collect(),
    };
    let mut seen_imp = HashSet::new();
    let mut implications: Vec<String> = Vec::new();
    for t in &imp_input {
        let value = js_slice(&js_str_or_empty(Some(t)).trim().to_string(), 80).to_string();
        if value.is_empty() {
            continue;
        }
        if seen_imp.insert(value.clone()) {
            implications.push(value);
        }
    }
    implications.retain(|t| wiki_key(t) != name_key);
    implications.truncate(30);
    entry.implications = implications;

    // links: array of objects or newline-separated "url|label" lines.
    let link_input: Vec<Value> = match body.get("links") {
        Some(Value::Array(list)) => list.clone(),
        other => split_on_chars(&js_str_or_empty(other), &['\n'])
            .into_iter()
            .map(Value::String)
            .collect(),
    };
    let mut links: Vec<WikiLink> = Vec::new();
    for line in &link_input {
        let parsed = match line {
            Value::Object(_) | Value::Array(_) => WikiLink {
                url: js_str_or_empty(line.get("url")).trim().to_string(),
                label: js_str_or_empty(line.get("label")).trim().to_string(),
            },
            _ => {
                let raw = js_str_or_empty(Some(line));
                let parts: Vec<&str> = raw.split('|').collect();
                WikiLink {
                    url: parts[0].trim().to_string(),
                    label: parts[1..].join("|").trim().to_string(),
                }
            }
        };
        if is_http_url(&parsed.url) {
            links.push(parsed);
        }
    }
    links.truncate(20);
    entry.links = links
        .into_iter()
        .map(|l| WikiLink {
            url: js_slice(&l.url, 500).to_string(),
            label: js_slice(&l.label, 80).to_string(),
        })
        .collect();

    if let Some(notes) = body.get("notes") {
        entry.notes = js_slice(&js_str_or_empty(Some(notes)), 8000).to_string();
    }
}