//! Small helpers reproducing the JavaScript value semantics the server relies on.

use serde_json::Value;

/// `String(value ?? '')` for JSON values.
pub fn js_to_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_string(n),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(js_to_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// Number rendered the way `String(n)` would render it.
pub fn js_number_string(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    if let Some(f) = n.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15 {
            return format!("{}", f as i64);
        }
        return format!("{}", f);
    }
    n.to_string()
}

/// JavaScript truthiness for JSON values.
pub fn js_bool(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map_or(true, |f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `str.slice(0, n)` counting UTF-16 code units; never splits a surrogate pair.
pub fn js_slice(s: &str, n: usize) -> &str {
    let mut units = 0usize;
    for (idx, ch) in s.char_indices() {
        let width = if ch as u32 > 0xFFFF { 2 } else { 1 };
        if units + width > n {
            return &s[..idx];
        }
        units += width;
    }
    s
}