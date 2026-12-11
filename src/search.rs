//! filterItems + search helpers — ports of server.js L814-997.
//!
//! `tokenizeSearch`, `searchNames`, `tokenMatches`, `categoryContext` and the
//! `filterItems` query pipeline live here. Owned by the search/stats agent.
//!
//! `Query` (crate::router::Query) stands in for Node's URLSearchParams: ordered
//! key/value pairs, first-match `get`, form-encoding decoding.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::jsutil::{js_slice, js_to_string};
use crate::models::{Item, CATEGORIES, WIKI_TYPES};
use crate::router::Query;
use crate::state::Db;
use crate::wiki_core::{find_wiki, wiki_key};

/* ------------------------------------------------------------------ */
/* JS semantics helpers shared with stats.rs / danbooru.rs             */
/* ------------------------------------------------------------------ */

/// The ECMAScript `\s` character class: [\t\n\v\f\r \u00A0\u1680\u2000-\u200A
/// \u2028\u2029\u202F\u205F\u3000\uFEFF]. Note this differs from Rust's
/// `char::is_whitespace` (which includes U+0085 and excludes U+FEFF), so the
/// tokenizer, date/size trimming and Danbooru tag cleaning all use this.
pub fn js_is_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}' // \t \n \v \f \r
            | '\u{0020}' // space
            | '\u{00A0}' // NBSP
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// `String.prototype.trim()` — trims the same character set as `\s` above.
pub fn js_trim(s: &str) -> &str {
    let mut start = 0usize;
    let mut end = s.len();
    while start < s.len() {
        let c = s[start..].chars().next().unwrap_or('\0');
        if js_is_space(c) {
            start += c.len_utf8();
        } else {
            break;
        }
    }
    while end > start {
        let c = s[..end].chars().next_back().unwrap_or('\0');
        if js_is_space(c) {
            end -= c.len_utf8();
        } else {
            break;
        }
    }
    &s[start..end]
}

/// `Number(value)` for query-parameter shaped strings: trims `\s`, allows an
/// optional sign, decimal literals (`1.`, `.5`, `1e3`), NaN, Infinity and
/// radix-prefixed integers (`0x10` -> 16, matching `Number('0x10') === 16`).
/// `Number('')` is 0. Returns NaN for anything that is not a valid literal.
pub fn js_number(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    let (neg, body) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let sign = if neg { -1.0 } else { 1.0 };
    if body == "Infinity" {
        return sign * f64::INFINITY;
    }
    if body == "NaN" {
        return f64::NAN;
    }
    // Radix-prefixed integers: 0x/0X/0b/0B/0o/0O. Invalid digits -> NaN;
    // overflow saturates to +/-Infinity (same as the JS rounding rule).
    let mut prefix = body.chars();
    if prefix.next() == Some('0') {
        let radix = match prefix.next() {
            Some('x') | Some('X') => Some(16u32),
            Some('b') | Some('B') => Some(2),
            Some('o') | Some('O') => Some(8),
            _ => None,
        };
        if let Some(radix) = radix {
            let digits: String = prefix.collect();
            if digits.is_empty() || !digits.chars().all(|c| c.to_digit(radix).is_some()) {
                return f64::NAN;
            }
            let mut value = 0.0f64;
            for c in digits.chars() {
                value = value * f64::from(radix) + c.to_digit(radix).unwrap() as f64;
            }
            return sign * value;
        }
    }
    // Decimal literals: ([0-9]+(\.[0-9]*)?|\.[0-9]+)([eE][+-]?[0-9]+)?
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0;
    let mut int_part = String::new();
    while i < chars.len() && chars[i].is_ascii_digit() {
        int_part.push(chars[i]);
        i += 1;
    }
    let mut after_dot = false;
    let mut frac_part = String::new();
    if i < chars.len() && chars[i] == '.' {
        after_dot = true;
        i += 1;
        while i < chars.len() && chars[i].is_ascii_digit() {
            frac_part.push(chars[i]);
            i += 1;
        }
    }
    if int_part.is_empty() && (!after_dot || frac_part.is_empty()) {
        return f64::NAN; // '.' alone or no digits at all
    }
    let mut mantissa = 0.0f64;
    for c in int_part.chars() {
        mantissa = mantissa * 10.0 + c.to_digit(10).unwrap() as f64;
    }
    if after_dot && !frac_part.is_empty() {
        let mut frac = 0.0f64;
        let mut scale = 1.0f64;
        for c in frac_part.chars() {
            frac = frac * 10.0 + c.to_digit(10).unwrap() as f64;
            scale *= 10.0;
        }
        mantissa += frac / scale;
    }
    if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
        i += 1;
        let mut exp_neg = false;
        if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
            exp_neg = chars[i] == '-';
            i += 1;
        }
        let mut exp_digits = String::new();
        while i < chars.len() && chars[i].is_ascii_digit() {
            exp_digits.push(chars[i]);
            i += 1;
        }
        if exp_digits.is_empty() {
            return f64::NAN; // '1e' is invalid
        }
        let mut exp: i32 = 0;
        for c in exp_digits.chars() {
            // Clamp: anything past 1e10000/-10000 is Infinity/0 either way.
            if exp < 10_000 {
                exp = exp * 10 + c.to_digit(10).unwrap() as i32;
            }
        }
        if exp_neg {
            exp = -exp;
        }
        if mantissa == 0.0 {
            return sign * 0.0; // Number('0e999') === 0, Number('-0e999') === -0
        }
        return sign * mantissa * 10f64.powi(exp);
    }
    if i != chars.len() {
        return f64::NAN; // trailing garbage: '1abc', '1.5e', etc.
    }
    sign * mantissa
}

/// Approximation of `String.prototype.localeCompare` (ICU root collation):
/// primary comparison is case-insensitive; when all primary weights tie,
/// lowercase sorts before uppercase (tertiary); shorter prefix first.
/// Accents and script-specific collation are not modelled — ASCII and common
/// Latin input collates the same as the JS original. Byte order on the ISO
/// addedAt timestamps matches this ordering.
pub fn locale_cmp(a: &str, b: &str) -> Ordering {
    let ca: Vec<char> = a.chars().collect();
    let cb: Vec<char> = b.chars().collect();
    let n = ca.len().min(cb.len());
    for i in 0..n {
        let ord = fold_case(ca[i]).cmp(&fold_case(cb[i]));
        if ord != Ordering::Equal {
            return ord;
        }
    }
    for i in 0..n {
        if ca[i] != cb[i] {
            let rank = |c: char| if c.is_lowercase() { 0u8 } else { 1 };
            let ord = rank(ca[i]).cmp(&rank(cb[i]));
            if ord != Ordering::Equal {
                return ord;
            }
        }
    }
    ca.len().cmp(&cb.len())
}

fn fold_case(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

/* ------------------------------------------------------------------ */
/* Tag categorisation (server.js L814-840)                            */
/* ------------------------------------------------------------------ */

/// Result of `categoryContext()` — the lookup tables `tagCategory` consults.
pub struct CategoryContext {
    /// wikiKey(tag) -> configured category override (raw JSON value).
    lower_override: HashMap<String, Value>,
    artist_set: HashSet<String>,
    copyright_set: HashSet<String>,
}

/// `categoryContext()` from server.js L814-830.
pub fn category_context(db: &Db) -> CategoryContext {
    let mut lower_override = HashMap::new();
    for (tag, category) in db.config.tagCategories.iter() {
        lower_override.insert(wiki_key(tag), category.clone());
    }
    let mut artist_set = HashSet::new();
    let mut copyright_set = HashSet::new();
    for item in &db.items {
        if !item.artist.is_empty() {
            artist_set.insert(wiki_key(&item.artist));
        }
        if !item.fandom.is_empty() {
            copyright_set.insert(wiki_key(&item.fandom));
        }
    }
    for entry in &db.wiki {
        let mut names = vec![wiki_key(&entry.name)];
        names.extend(entry.aliases.iter().map(|alias| wiki_key(alias)));
        if entry.r#type == "artist" {
            artist_set.extend(names.iter().cloned());
        }
        if entry.r#type == "copyright" {
            copyright_set.extend(names);
        }
    }
    CategoryContext {
        lower_override,
        artist_set,
        copyright_set,
    }
}

/// `tagCategory(tag, ctx)` from server.js L832-840.
pub fn tag_category(db: &Db, ctx: &CategoryContext, tag: &str) -> String {
    let key = wiki_key(tag);
    if let Some(value) = ctx.lower_override.get(&key) {
        if let Value::String(s) = value {
            if CATEGORIES.contains(&s.as_str()) {
                return s.clone();
            }
        }
    }
    if let Some(idx) = find_wiki(&db.wiki, tag) {
        let entry_type = db.wiki[idx].r#type.as_str();
        if WIKI_TYPES.contains(&entry_type) {
            return entry_type.to_string();
        }
    }
    if ctx.artist_set.contains(&key) {
        return "artist".to_string();
    }
    if ctx.copyright_set.contains(&key) {
        return "copyright".to_string();
    }
    "general".to_string()
}

/* ------------------------------------------------------------------ */
/* Search tokenizer + matching (server.js L842-958)                   */
/* ------------------------------------------------------------------ */

/// One parsed search token (element of `tokenizeSearch`'s result).
struct SearchToken {
    neg: bool,
    key: String,
    value: String,
}

/// `searchNames(value)` from server.js L842-846: the wiki entry's key plus
/// aliases when the value resolves to a wiki entry, otherwise the key itself
/// (empty result when the key is empty).
fn search_names(db: &Db, value: &str) -> Vec<String> {
    if let Some(idx) = find_wiki(&db.wiki, value) {
        let entry = &db.wiki[idx];
        let mut names = vec![wiki_key(&entry.name)];
        names.extend(entry.aliases.iter().map(|alias| wiki_key(alias)));
        names
    } else {
        let key = wiki_key(value);
        if key.is_empty() {
            Vec::new()
        } else {
            vec![key]
        }
    }
}

/// `tokenizeSearch(input)` from server.js L848-870. Supports `-` negation,
/// `"quoted values"`, and `key:value` tokens (colon only when not leading);
/// bare tokens become `text:` tokens. All keys/values are lowercased.
fn tokenize_search(input: &str) -> Vec<SearchToken> {
    let mut result = Vec::new();
    let text: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < text.len() {
        while i < text.len() && js_is_space(text[i]) {
            i += 1;
        }
        if i >= text.len() {
            break;
        }
        let mut neg = false;
        if text[i] == '-' {
            neg = true;
            i += 1;
        }
        let mut value = String::new();
        if i < text.len() && text[i] == '"' {
            i += 1;
            while i < text.len() && text[i] != '"' {
                value.push(text[i]);
                i += 1;
            }
            i += 1;
        } else {
            while i < text.len() && !js_is_space(text[i]) {
                value.push(text[i]);
                i += 1;
            }
        }
        // `value.indexOf(':')` with the `colon > 0` guard.
        match value.find(':') {
            Some(c) if c > 0 => result.push(SearchToken {
                neg,
                key: value[..c].to_lowercase(),
                value: value[c + 1..].to_lowercase(),
            }),
            _ => result.push(SearchToken {
                neg,
                key: "text".to_string(),
                value: value.to_lowercase(),
            }),
        }
    }
    result
}

/// `normalizeSearchDate(value)` from server.js L876-885. Accepts
/// YYYY-MM-DD, YYYY/MM/DD, YYYY.MM.DD or the compact YYYYMMDD form. Mirrors
/// the regex's greedy-then-backtrack parse (first structural match wins,
/// e.g. '2024-12' parses as month=1 day=2) and the Date.UTC validation:
/// years 0-99 can never match back (JS maps them to 1900+), month must be
/// 1-12 and day within the leap-aware month length, otherwise the Date
/// rolls over and the function returns null.
fn normalize_search_date(value: &str) -> Option<String> {
    let trimmed = js_trim(value);
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() < 4 || !chars[..4].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut year = 0u32;
    for c in &chars[..4] {
        year = year * 10 + c.to_digit(10).unwrap();
    }
    let mut i = 4;
    if i < chars.len() && matches!(chars[i], '-' | '/' | '.') {
        i += 1;
    }
    let tail = &chars[i..];
    // (\d{1,2}) greedy, then optional separator, then (\d{1,2}) greedy, then
    // end of string — backtracking order: 2-digit month first, then 1-digit.
    for m_len in [2usize, 1] {
        if tail.len() < m_len || !tail[..m_len].iter().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let mut month = 0u32;
        for c in &tail[..m_len] {
            month = month * 10 + c.to_digit(10).unwrap();
        }
        let mut j = m_len;
        if j < tail.len() && matches!(tail[j], '-' | '/' | '.') {
            j += 1;
        }
        for d_len in [2usize, 1] {
            if j + d_len > tail.len()
                || !tail[j..j + d_len].iter().all(|c| c.is_ascii_digit())
                || j + d_len != tail.len()
            {
                continue;
            }
            let mut day = 0u32;
            for c in &tail[j..j + d_len] {
                day = day * 10 + c.to_digit(10).unwrap();
            }
            return validate_search_date(year, month, day);
        }
    }
    None
}

fn validate_search_date(year: u32, month: u32, day: u32) -> Option<String> {
    // JS Date.UTC(year, month - 1, day): years 0-99 map to 1900+year so the
    // getUTC* round-trip can never match; rollover (Feb 30, etc.) fails too.
    if year < 100 || month < 1 || month > 12 || day < 1 {
        return None;
    }
    let days_in_month = [
        31,
        if is_leap_year(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if day > days_in_month[(month - 1) as usize] {
        return None;
    }
    Some(format!("{:04}-{:02}-{:02}", year, month, day))
}

fn is_leap_year(year: u32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// Result of `parseSizePredicate` — comparison operator plus byte count.
struct SizePredicate {
    op: &'static str,
    bytes: f64,
}

/// `parseSizePredicate(value)` from server.js L887-894. Grammar:
/// (>=|<=|=|>|<)? \s* [0-9]+(\.[0-9]+)? \s* (kb|mb|gb|tb)? $ (case
/// insensitive). Multipliers are 1024-based; the byte count goes through
/// Math.round.
fn parse_size_predicate(value: &str) -> Option<SizePredicate> {
    let trimmed = js_trim(value);
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0;
    let mut op: Option<&'static str> = None;
    if chars.len() - i >= 2 && chars[i] == '>' && chars[i + 1] == '=' {
        op = Some(">=");
        i += 2;
    } else if chars.len() - i >= 2 && chars[i] == '<' && chars[i + 1] == '=' {
        op = Some("<=");
        i += 2;
    } else if i < chars.len() && chars[i] == '=' {
        op = Some("=");
        i += 1;
    } else if i < chars.len() && chars[i] == '>' {
        op = Some(">");
        i += 1;
    } else if i < chars.len() && chars[i] == '<' {
        op = Some("<");
        i += 1;
    }
    while i < chars.len() && js_is_space(chars[i]) {
        i += 1;
    }
    let num_start = i;
    let mut int_digits = 0;
    while i < chars.len() && chars[i].is_ascii_digit() {
        i += 1;
        int_digits += 1;
    }
    if int_digits == 0 {
        return None;
    }
    if i < chars.len() && chars[i] == '.' {
        i += 1;
        let mut frac = 0;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
            frac += 1;
        }
        if frac == 0 {
            return None; // '10.' is rejected by the regex
        }
    }
    let num_text: String = chars[num_start..i].iter().collect();
    let (int_text, frac_text) = match num_text.find('.') {
        Some(dot) => (num_text[..dot].to_string(), num_text[dot + 1..].to_string()),
        None => (num_text.clone(), String::new()),
    };
    let mut num = 0.0f64;
    for c in int_text.chars() {
        num = num * 10.0 + c.to_digit(10).unwrap() as f64;
    }
    if !frac_text.is_empty() {
        let mut frac = 0.0f64;
        let mut scale = 10.0f64;
        for c in frac_text.chars() {
            frac = frac * 10.0 + c.to_digit(10).unwrap() as f64;
            scale *= 10.0;
        }
        num += frac / scale;
    }
    while i < chars.len() && js_is_space(chars[i]) {
        i += 1;
    }
    let mut mult = 1.0f64;
    if i < chars.len() {
        if chars.len() - i != 2 {
            return None;
        }
        let suffix: String = chars[i..].iter().collect();
        mult = match suffix.to_ascii_lowercase().as_str() {
            "kb" => 1024.0,
            "mb" => 1024.0 * 1024.0,
            "gb" => 1024.0 * 1024.0 * 1024.0,
            "tb" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
            _ => return None,
        };
    }
    let bytes = js_round(num * mult);
    if !bytes.is_finite() || bytes < 0.0 {
        return None;
    }
    Some(SizePredicate {
        op: op.unwrap_or(">="),
        bytes,
    })
}

/// `Math.round` for the non-negative values produced here: floor(x + 0.5).
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// `tokenMatches(item, token, ctx)` from server.js L896-958.
fn token_matches(db: &Db, ctx: &CategoryContext, item: &Item, token: &SearchToken) -> bool {
    let value = token.value.as_str();
    // Empty token values always match — before negation is applied.
    if value.is_empty() {
        return true;
    }
    let names = search_names(db, value);
    let tags: Vec<String> = item.tags.iter().map(|t| wiki_key(t)).collect();
    let has_tag = tags.iter().any(|t| names.contains(t));
    let in_category = |category: &str| {
        tags.iter()
            .any(|t| names.contains(t) && tag_category(db, ctx, t) == category)
    };
    let field_matches = |field: &str| names.contains(&wiki_key(field));

    let matched = match token.key.as_str() {
        "artist" | "artisttag" => field_matches(&item.artist) || in_category("artist"),
        "copyright" | "series" | "fandom" | "copy" => {
            field_matches(&item.fandom) || in_category("copyright")
        }
        "character" | "char" => in_category("character"),
        "general" | "tag" | "tags" => has_tag,
        "rating" | "contentrating" => {
            let alias = match value {
                "s" | "safe" => "safe",
                "q" | "suggestive" => "suggestive",
                "e" | "explicit" => "explicit",
                _ => "",
            };
            // Unknown values map to undefined in JS, which never equals a
            // string contentRating — modelled by the empty arm never matching.
            !alias.is_empty() && item.contentRating == alias
        }
        "fav" | "favorite" => {
            let expected = value == "yes" || value == "true" || value == "1";
            item.favorite == expected
        }
        "collection" | "pool" => {
            // `value` is already lowercased by the tokenizer, matching how
            // the JS original compares against the lowercased collection name.
            let name = db
                .collections
                .iter()
                .find(|c| c.id == value)
                .and_then(|c| c.extra.get("name"))
                .map(|v| js_to_string(v).to_lowercase())
                .unwrap_or_default();
            let has_id = item.collectionIds.iter().any(|c| c == value);
            has_id || (!name.is_empty() && name == value)
        }
        "source" | "src" | "handle" => {
            item.sourceUrl.to_lowercase().contains(value)
                || item.sourceHandle.to_lowercase().contains(value)
                || item.sourceAuthor.to_lowercase().contains(value)
        }
        "type" => item.kind == value || item.mime.contains(value),
        "after" | "since" => match normalize_search_date(value) {
            Some(day) => js_slice(&item.addedAt, 10) >= day.as_str(),
            None => false,
        },
        "before" | "until" => match normalize_search_date(value) {
            Some(day) => js_slice(&item.addedAt, 10) <= day.as_str(),
            None => false,
        },
        "size" | "filesize" | "bytes" => match parse_size_predicate(value) {
            None => false,
            Some(pred) => {
                let size = item.size as f64;
                match pred.op {
                    ">" => size > pred.bytes,
                    ">=" => size >= pred.bytes,
                    "<" => size < pred.bytes,
                    "<=" => size <= pred.bytes,
                    _ => size == pred.bytes,
                }
            }
        },
        _ => {
            let mut parts: Vec<String> = vec![
                item.title.clone(),
                item.fandom.clone(),
                item.artist.clone(),
                item.note.clone(),
                item.filename.clone(),
                item.sourceUrl.clone(),
                item.sourceHandle.clone(),
                item.sourceText.clone(),
            ];
            parts.extend(item.tags.iter().cloned());
            let haystack = parts.join(" ").to_lowercase();
            haystack.contains(value)
        }
    };
    if token.neg {
        !matched
    } else {
        matched
    }
}

/* ------------------------------------------------------------------ */
/* filterItems (server.js L960-997)                                   */
/* ------------------------------------------------------------------ */

/// Mirrors `filterItems(searchParams)` in server.js L960-997: applies q/tag/
/// fandom/artist/character/collection/fav/minRating/kind/contentRating filters
/// and the sort ordering, returning the filtered (and sorted) item list.
pub fn filter_items(db: &Db, query: &Query) -> Vec<Item> {
    let tokens = tokenize_search(&query.get_str("q"));
    let tag = query.get_str("tag");
    let fandom = query.get_str("fandom");
    let artist = query.get_str("artist");
    let character = query.get_str("character");
    let collection = query.get_str("collection");
    let fav = query.get("fav") == Some("1");
    // `Number(query.get('minRating') || 0)` — empty/missing parses as 0.
    let min_rating = js_number(query.get("minRating").unwrap_or("0"));
    let kind = query.get_str("kind");
    let content_rating = query.get_str("contentRating");
    let ctx = category_context(db);

    let mut result: Vec<Item> = db
        .items
        .iter()
        .filter(|item| {
            if fav && !item.favorite {
                return false;
            }
            if !tag.is_empty() {
                let names = search_names(db, &tag);
                if !item.tags.iter().any(|t| names.contains(&wiki_key(t))) {
                    return false;
                }
            }
            if !fandom.is_empty() {
                let names = search_names(db, &fandom);
                if !names.contains(&wiki_key(&item.fandom)) {
                    return false;
                }
            }
            if !artist.is_empty() {
                let names = search_names(db, &artist);
                if !names.contains(&wiki_key(&item.artist)) {
                    return false;
                }
            }
            if !character.is_empty() {
                let names = search_names(db, &character);
                if !item.tags.iter().any(|t| {
                    tag_category(db, &ctx, t) == "character" && names.contains(&wiki_key(t))
                }) {
                    return false;
                }
            }
            if !collection.is_empty() && !item.collectionIds.iter().any(|c| c == &collection) {
                return false;
            }
            // `if (minRating && (item.rating || 0) < minRating)` — minRating
            // is truthy for any non-zero, non-NaN number (Infinity included);
            // NaN behaves like 0 (skip the check).
            if !min_rating.is_nan() && min_rating != 0.0 {
                let rating = if item.rating.is_nan() { 0.0 } else { item.rating };
                if rating < min_rating {
                    return false;
                }
            }
            if !kind.is_empty() && item.kind != kind {
                return false;
            }
            if !content_rating.is_empty() && item.contentRating != content_rating {
                return false;
            }
            if !tokens.is_empty()
                && !tokens.iter().all(|token| token_matches(db, &ctx, item, token))
            {
                return false;
            }
            true
        })
        .cloned()
        .collect();

    // Stable sort, mirroring Array.prototype.sort.
    let sort = query.get_str("sort");
    result.sort_by(|a, b| match sort.as_str() {
        "oldest" => locale_cmp(&a.addedAt, &b.addedAt),
        "title" => {
            let ta = if a.title.is_empty() {
                a.filename.as_str()
            } else {
                a.title.as_str()
            };
            let tb = if b.title.is_empty() {
                b.filename.as_str()
            } else {
                b.title.as_str()
            };
            locale_cmp(ta, tb)
        }
        "rating" => {
            let ra = if a.rating.is_nan() { 0.0 } else { a.rating };
            let rb = if b.rating.is_nan() { 0.0 } else { b.rating };
            let diff = rb - ra;
            if diff > 0.0 {
                Ordering::Greater
            } else if diff < 0.0 {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        }
        "fandom" => {
            let ord = locale_cmp(&a.fandom, &b.fandom);
            if ord != Ordering::Equal {
                ord
            } else {
                locale_cmp(&a.addedAt, &b.addedAt)
            }
        }
        "size" => b.size.cmp(&a.size),
        // Default: newest first.
        _ => locale_cmp(&b.addedAt, &a.addedAt),
    });
    result
}