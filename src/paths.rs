//! Root resolution plus the safeSegment / tokensFor / relativePathFor /
//! uniqueDestination / toStoredPath / fromStoredPath ports from server.js.

use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use serde_json::Value;

use crate::jsutil::{js_slice, js_to_string};
use crate::models::{Config, VIDEO_EXT};

/// Project root: the directory holding the executable (start.bat places the
/// exe at the project root), falling back to the working directory.
/// Mirrors Node's `__dirname`.
pub fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                return dir.to_path_buf();
            }
        }
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    })
}

pub fn public_dir() -> PathBuf {
    root().join("public")
}
pub fn data_dir() -> PathBuf {
    root().join("data")
}
pub fn data_file() -> PathBuf {
    data_dir().join("archive.json")
}
pub fn db_file() -> PathBuf {
    data_dir().join("archive.db")
}
pub fn wiki_image_dir() -> PathBuf {
    data_dir().join("wiki-images")
}
pub fn backup_dir() -> PathBuf {
    data_dir().join("backups")
}
pub fn thumb_dir() -> PathBuf {
    data_dir().join("thumbs")
}
pub fn phash_dir() -> PathBuf {
    data_dir().join("phash")
}
pub fn download_dir() -> PathBuf {
    root().join("downloads")
}
pub fn config_file() -> PathBuf {
    root().join("config.json")
}

/// resolveArchiveRoot(): absolute archiveRoot wins, relative resolves under root.
pub fn resolve_archive_root(config: &Config) -> PathBuf {
    resolve_path(root(), &config.archiveRoot)
}

/// Lexical `path.resolve(base, target)`.
pub fn resolve_path(base: &Path, target: &str) -> PathBuf {
    let target_path = Path::new(target);
    let joined = if target_path.is_absolute() {
        target_path.to_path_buf()
    } else {
        base.join(target_path)
    };
    normalize_lexical(&joined)
}

/// Lexical normalization: drops '.' components and resolves '..' against parents.
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// JS `path.extname`: from the last '.' in the basename, '' when absent or leading.
pub fn js_extname(name: &str) -> String {
    match name.rfind('.') {
        Some(idx) if idx > 0 => name[idx..].to_string(),
        _ => String::new(),
    }
}

/// safeSegment from server.js.
pub fn safe_segment(input: &str, fallback: &str) -> String {
    let mut s = input.trim().to_string();
    s = s
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) <= 0x1F
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    // Collapse whitespace runs into single spaces.
    let mut collapsed = String::with_capacity(s.len());
    let mut in_space = false;
    for c in s.chars() {
        if c.is_whitespace() || c == '\u{feff}' {
            if !in_space {
                collapsed.push(' ');
                in_space = true;
            }
        } else {
            in_space = false;
            collapsed.push(c);
        }
    }
    s = collapsed.trim_end_matches('.').trim().to_string();
    if s == "." || s == ".." {
        s = String::new();
    }
    let reserved = {
        let lower = s.to_ascii_lowercase();
        if lower == "con" || lower == "prn" || lower == "aux" || lower == "nul" {
            true
        } else if lower.len() == 4 {
            let (prefix, digit) = lower.split_at(3);
            (prefix == "com" || prefix == "lpt") && matches!(digit.as_bytes()[0], b'1'..=b'9')
        } else {
            false
        }
    };
    if reserved {
        s = format!("_{}", s);
    }
    let sliced = js_slice(&s, 90);
    if sliced.is_empty() {
        fallback.to_string()
    } else {
        sliced.to_string()
    }
}

/// Template tokens for relativePathFor.
pub struct Tokens {
    pub filename: String,
    pub name: String,
    pub ext: String,
    pub fandom: String,
    pub artist: String,
    pub title: String,
    pub tag: String,
    pub tags: String,
    pub rating: String,
    pub content_rating: String,
    pub year: String,
    pub month: String,
    pub day: String,
    pub date: String,
    pub kind: String,
}

fn meta_str(meta: &Value, key: &str) -> String {
    js_to_string(meta.get(key).unwrap_or(&Value::Null))
}

pub fn tokens_for(meta: &Value, filename: &str, config: &Config) -> Tokens {
    let now = chrono::Local::now();
    let ext = {
        let e = js_extname(filename);
        let e = e.trim_start_matches('.').to_lowercase();
        if e.is_empty() {
            "bin".to_string()
        } else {
            e
        }
    };
    let base = {
        let e = js_extname(filename);
        if e.is_empty() {
            filename.to_string()
        } else {
            filename[..filename.len() - e.len()].to_string()
        }
    };
    let tags: Vec<String> = match meta.get("tags") {
        Some(Value::Array(list)) => list.iter().map(js_to_string).collect(),
        _ => Vec::new(),
    };
    let first_tag = match meta.get("tags") {
        Some(Value::Array(list)) => list.first().cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let rating_value = meta.get("rating").cloned().unwrap_or(Value::Null);
    let rating = if crate::jsutil::js_bool(&rating_value) {
        js_to_string(&rating_value)
    } else {
        "0".to_string()
    };
    let content_rating = {
        let cr = meta.get("contentRating");
        if cr.map(crate::jsutil::js_bool).unwrap_or(false) {
            js_to_string(cr.unwrap())
        } else if !config.defaultContentRating.is_empty() {
            config.defaultContentRating.clone()
        } else {
            "safe".to_string()
        }
    };
    Tokens {
        filename: safe_segment(filename, &format!("file.{ext}")),
        name: safe_segment(&base, "file"),
        ext: ext.clone(),
        fandom: safe_segment(&meta_str(meta, "fandom"), &config.defaultFandom),
        artist: safe_segment(&meta_str(meta, "artist"), &config.defaultArtist),
        title: safe_segment(&meta_str(meta, "title"), ""),
        tag: safe_segment(&js_to_string(&first_tag), ""),
        tags: safe_segment(&tags.join("-"), ""),
        rating,
        content_rating,
        year: now.format("%Y").to_string(),
        month: now.format("%m").to_string(),
        day: now.format("%d").to_string(),
        date: now.format("%Y-%m-%d").to_string(),
        kind: if VIDEO_EXT.contains(&format!(".{ext}").as_str()) {
            "Videos"
        } else {
            "Images"
        }
        .to_string(),
    }
}

fn token_string(tokens: &Tokens, key: &str) -> Option<String> {
    Some(match key {
        "filename" => tokens.filename.clone(),
        "name" => tokens.name.clone(),
        "ext" => tokens.ext.clone(),
        "fandom" => tokens.fandom.clone(),
        "artist" => tokens.artist.clone(),
        "title" => tokens.title.clone(),
        "tag" => tokens.tag.clone(),
        "tags" => tokens.tags.clone(),
        "rating" => tokens.rating.clone(),
        "contentRating" => tokens.content_rating.clone(),
        "year" => tokens.year.clone(),
        "month" => tokens.month.clone(),
        "day" => tokens.day.clone(),
        "date" => tokens.date.clone(),
        "type" => tokens.kind.clone(),
        _ => return None,
    })
}

/// relativePathFor from server.js.
pub fn relative_path_for(meta: &Value, filename: &str, config: &Config) -> String {
    let tokens = tokens_for(meta, filename, config);
    let template = if config.organizeTemplate.is_empty() {
        "{fandom}/{artist}/{filename}".to_string()
    } else {
        config.organizeTemplate.clone()
    };
    let mut rel = String::new();
    let chars: Vec<char> = template.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '{' {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != '}' {
                j += 1;
            }
            let mut replaced = false;
            if j < chars.len() && j > i + 1 {
                let key: String = chars[i + 1..j].iter().collect();
                if key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    if let Some(value) = token_string(&tokens, &key) {
                        rel.push_str(&value);
                        replaced = true;
                    }
                }
            }
            if replaced {
                i = j + 1;
            } else {
                rel.push('{');
                i += 1;
            }
        } else {
            rel.push(chars[i]);
            i += 1;
        }
    }
    let mut parts: Vec<String> = rel
        .split(|c| c == '/' || c == '\\')
        .map(|part| safe_segment(part, ""))
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        parts.push(tokens.fandom.clone());
        parts.push("file".to_string());
    }
    let last = parts.last().cloned().unwrap_or_default();
    if js_extname(&last).is_empty() {
        let last = if last.is_empty() { "file".to_string() } else { last };
        let idx = parts.len() - 1;
        parts[idx] = format!("{}.{}", last, tokens.ext);
    }
    parts.join("/")
}

/// uniqueDestination from server.js: appends "-1", "-2", ... until free.
pub fn unique_destination(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let desired = normalize_lexical(&root.join(relative));
    if !desired.exists() {
        return Ok(desired);
    }
    let ext = js_extname(relative);
    let base = if ext.is_empty() {
        relative.to_string()
    } else {
        relative[..relative.len() - ext.len()].to_string()
    };
    for i in 1..100000 {
        let candidate = normalize_lexical(&root.join(format!("{}-{}{}", base, i, ext)));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err("Could not find a free filename".to_string())
}

/// toStoredPath: relative to root with forward slashes.
pub fn to_stored_path(root: &Path, absolute: &Path) -> String {
    let rel = path_relative(root, absolute);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Simplified `path.relative` for absolute paths on the same drive.
fn path_relative(root: &Path, target: &Path) -> PathBuf {
    let root_n = normalize_lexical(root);
    let target_n = normalize_lexical(target);
    let root_parts: Vec<_> = root_n.components().collect();
    let target_parts: Vec<_> = target_n.components().collect();
    let mut common = 0;
    while common < root_parts.len() && common < target_parts.len() {
        let a = root_parts[common].as_os_str().to_string_lossy().to_lowercase();
        let b = target_parts[common].as_os_str().to_string_lossy().to_lowercase();
        if a != b {
            break;
        }
        common += 1;
    }
    let mut out = PathBuf::new();
    for _ in common..root_parts.len() {
        out.push("..");
    }
    for part in &target_parts[common..] {
        out.push(part.as_os_str());
    }
    out
}

/// fromStoredPath: resolve under root, refusing to escape it.
pub fn from_stored_path(root: &Path, stored: &str) -> Result<PathBuf, String> {
    // Collapse runs of '/' and '\' into the platform separator.
    let mut replaced = String::with_capacity(stored.len());
    let mut in_sep = false;
    for c in stored.chars() {
        if c == '/' || c == '\\' {
            if !in_sep {
                replaced.push(std::path::MAIN_SEPARATOR);
                in_sep = true;
            }
        } else {
            in_sep = false;
            replaced.push(c);
        }
    }
    let full = resolve_path(root, &replaced);
    let root_n = normalize_lexical(root);
    let mut root_with_sep = root_n.to_string_lossy().to_string();
    if !root_with_sep.ends_with(std::path::MAIN_SEPARATOR) {
        root_with_sep.push(std::path::MAIN_SEPARATOR);
    }
    let full_str = full.to_string_lossy().to_string();
    if !full_str.starts_with(&root_with_sep) && full != root_n {
        return Err("Path escapes archive root".to_string());
    }
    Ok(full)
}