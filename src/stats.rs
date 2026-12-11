//! statsFrom — port of server.js L999-1040.
//!
//! Builds the dashboard statistics object: totals, favorites, videos, content
//! rating buckets, fandom/artist/tag/character/collection breakdowns, plus the
//! tag-category and content-rating maps. Owned by the search/stats agent.

use std::collections::HashMap;

use serde_json::{json, Map, Value};

use crate::search::{category_context, locale_cmp, tag_category};
use crate::state::Db;

#[derive(Clone)]
struct TagAgg {
    name: String,
    total: usize,
    category: String,
}

/// Mirrors `statsFrom()` in server.js. Returns the JSON object consumed by
/// `GET /api/state` under the `stats` key.
pub fn stats_from(db: &Db) -> Value {
    let ctx = category_context(db);

    // count('fandom') / count('artist') — server.js L1001-1006.
    let count = |field: &str| -> Vec<Value> {
        let mut totals: HashMap<String, usize> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for item in &db.items {
            let raw = if field == "fandom" {
                item.fandom.as_str()
            } else {
                item.artist.as_str()
            };
            let name = if raw.is_empty() {
                "Untagged".to_string()
            } else {
                raw.to_string()
            };
            let entry = totals.entry(name.clone()).or_insert(0);
            if *entry == 0 {
                order.push(name);
            }
            *entry += 1;
        }
        let mut rows: Vec<(String, usize)> = order
            .into_iter()
            .map(|name| {
                let total = totals[&name];
                (name, total)
            })
            .collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| locale_cmp(&a.0, &b.0)));
        rows.into_iter()
            .map(|(name, total)| json!({ "name": name, "total": total }))
            .collect()
    };

    // tagMap — server.js L1007-1015.
    let mut tag_totals: HashMap<String, TagAgg> = HashMap::new();
    let mut tag_order: Vec<String> = Vec::new();
    for item in &db.items {
        for tag in &item.tags {
            let entry = tag_totals.entry(tag.clone()).or_insert_with(|| TagAgg {
                name: tag.clone(),
                total: 0,
                category: tag_category(db, &ctx, tag),
            });
            if entry.total == 0 {
                tag_order.push(tag.clone());
            }
            entry.total += 1;
        }
    }
    let mut tags: Vec<TagAgg> = tag_order
        .iter()
        .filter_map(|n| tag_totals.get(n).cloned())
        .collect();
    tags.sort_by(|a, b| b.total.cmp(&a.total).then_with(|| locale_cmp(&a.name, &b.name)));

    let tags_value: Vec<Value> = tags
        .iter()
        .map(|t| json!({ "name": t.name, "total": t.total, "category": t.category }))
        .collect();
    let by_category = |category: &str| -> Vec<Value> {
        tags.iter()
            .filter(|t| t.category == category)
            .map(|t| json!({ "name": t.name, "total": t.total, "category": t.category }))
            .collect()
    };

    // collectionTotals — server.js L1017-1019.
    let collection_totals: Vec<Value> = db
        .collections
        .iter()
        .map(|c| {
            let mut value = serde_json::to_value(c).unwrap_or_else(|_| Value::Object(Map::new()));
            let total = db
                .items
                .iter()
                .filter(|i| i.collectionIds.iter().any(|id| id == &c.id))
                .count();
            if let Value::Object(map) = &mut value {
                map.insert("total".to_string(), json!(total));
            }
            value
        })
        .collect();

    json!({
        "total": db.items.len(),
        "favorites": db.items.iter().filter(|i| i.favorite).count(),
        "videos": db.items.iter().filter(|i| i.kind == "video").count(),
        "contentRatings": {
            "safe": db.items.iter().filter(|i| i.contentRating == "safe").count(),
            "suggestive": db.items.iter().filter(|i| i.contentRating == "suggestive").count(),
            "explicit": db.items.iter().filter(|i| i.contentRating == "explicit").count(),
        },
        "fandoms": count("fandom"),
        "artists": count("artist"),
        "tags": tags_value,
        "artistTags": by_category("artist"),
        "copyrightTags": by_category("copyright"),
        "characterTags": by_category("character"),
        "generalTags": by_category("general"),
        "collections": collection_totals,
    })
}