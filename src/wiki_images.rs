//! Wiki image helpers — ports of the server.js wiki-avatar pipeline (the
//! L687-808 region: writing uploaded images, resolving an image from a URL or
//! an existing item, auto-filling missing avatars, refreshing a single avatar).
//!
//! Owned by the routes/wiki agent together with routes_misc.rs, so signatures
//! here may be adjusted as that agent sees fit.
//!
//! Every function below is dead code by design: autoFillWikiImages (L746) and
//! refreshWikiAvatar (L764) have zero call sites in server.js, and the rest
//! are only called from those two.

use std::path::Path;

use serde_json::json;

use crate::http::AppError;
use crate::models::{Item, WikiEntry};
use crate::paths::{from_stored_path, resolve_archive_root, wiki_image_dir};
use crate::remote::{assert_public_url, fetch_remote_buffer, parse_tweet_url, resolve_link};
use crate::state::Db;
use crate::wiki_core::{image_ext_from, pick_wiki_artwork, profile_image_url, wiki_image_file};

/// writeWikiImage from server.js L702-712: persist `buffer` as the entry's
/// image file (named `<entry.id><ext>`, ext from url/mime), update the entry
/// fields, and remove the previous image file when it differs from the new
/// one. JS returns the entry; Rust mutates it in place instead.
#[allow(dead_code)]
// Mirrors the server.js wiki-image pipeline; server.js has no callers either (L746/L764 verified).
pub(crate) async fn write_wiki_image(
    entry: &mut WikiEntry,
    buffer: &[u8],
    url: &str,
    mime: Option<&str>,
    source: &str,
) -> Result<(), String> {
    if buffer.is_empty() {
        return Err("The image is empty".to_string());
    }
    let old = wiki_image_file(entry);
    let file = wiki_image_dir().join(format!("{}{}", entry.id, image_ext_from(url, mime)));
    tokio::fs::write(&file, buffer)
        .await
        .map_err(|error| error.to_string())?;
    entry.image = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    entry.imageSource = source.to_string();
    entry.updatedAt = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    if let Some(old) = old {
        if old != file {
            // fsp.unlink(old).catch(() => {}) — removal failures are ignored.
            let _ = tokio::fs::remove_file(old).await;
        }
    }
    Ok(())
}

/// wikiImageFromUrl from server.js L714-722: fetch `raw_url` as a buffer and
/// store it as the entry's image. JS defaults `source` to 'url'; callers here
/// must pass it explicitly.
#[allow(dead_code)]
// Mirrors the server.js wiki-image pipeline; server.js has no callers either (L746/L764 verified).
pub(crate) async fn wiki_image_from_url(
    entry: &mut WikiEntry,
    raw_url: &str,
    source: &str,
) -> Result<(), String> {
    let url = assert_public_url(&json!(raw_url)).map_err(app_error_message)?;
    let remote = fetch_remote_buffer(url.as_str()).await.map_err(app_error_message)?;
    // String(remote.mime || '').startsWith('image/')
    if !remote.mime.starts_with("image/") {
        return Err("That link does not point to an image".to_string());
    }
    write_wiki_image(entry, &remote.buffer, url.as_str(), Some(remote.mime.as_str()), source).await
}

/// wikiImageFromItem from server.js L728-732: copy an existing archive item's
/// bytes into the wiki-image cache. `archive_root` is
/// `resolveArchiveRoot()` in JS, passed in because Rust resolves it from
/// `Config` at the call site (see media.rs).
#[allow(dead_code)]
// Mirrors the server.js wiki-image pipeline; server.js has no callers either (L746/L764 verified).
pub(crate) async fn wiki_image_from_item(
    entry: &mut WikiEntry,
    item: &Item,
    archive_root: &Path,
) -> Result<(), String> {
    // if (!item || !item.path || item.kind !== 'image') throw
    if item.path.is_empty() || item.kind != "image" {
        return Err("No usable artwork found for this page".to_string());
    }
    let source_path = from_stored_path(archive_root, &item.path)?;
    let buffer = tokio::fs::read(&source_path)
        .await
        .map_err(|error| error.to_string())?;
    // server.js passes mime '' here; the byMime lookup inside imageExtFrom
    // treats '' the same as Rust's None, so it falls through to the URL ext.
    write_wiki_image(entry, &buffer, &item.path, None, "artwork").await
}

/// autoFillWikiImages from server.js L746-762: for every entry without an
/// image, try the artist avatar first (`extra.avatarUrl`, truthy check), then
/// fall back to `pickWikiArtwork`; failures are swallowed per entry. Returns
/// the number of entries filled. JS mutates the caller-owned entry objects;
/// Rust takes the live `Db` so `pick_wiki_artwork` and `Config` are reachable
/// and the mutations persist on the next save.
#[allow(dead_code)]
// Mirrors the server.js wiki-image pipeline; server.js has no callers either (L746/L764 verified).
pub(crate) async fn auto_fill_wiki_images(
    db: &mut Db,
    avatar_url: Option<&str>,
) -> Result<usize, String> {
    let archive_root = resolve_archive_root(&db.config);
    let mut filled = 0;
    for index in 0..db.wiki.len() {
        if !db.wiki[index].image.is_empty() {
            continue;
        }
        let mut ok = false;
        // entry.type === 'artist' && extra.avatarUrl (empty string is falsy).
        if db.wiki[index].r#type == "artist" {
            if let Some(avatar) = avatar_url.filter(|avatar| !avatar.is_empty()) {
                let url = profile_image_url(avatar);
                ok = wiki_image_from_url(&mut db.wiki[index], &url, "avatar")
                    .await
                    .is_ok();
            }
        }
        if !ok {
            let artwork = pick_wiki_artwork(db, &db.wiki[index]);
            if let Some(item) = artwork {
                ok = wiki_image_from_item(&mut db.wiki[index], &item, &archive_root)
                    .await
                    .is_ok();
            }
        }
        if ok {
            filled += 1;
        }
    }
    Ok(filled)
}

/// refreshWikiAvatar from server.js L764-783: re-download the artist avatar,
/// falling back to the first tweet link that yields one. JS defaults the
/// `avatarUrl` parameter to ''; pass "" to use `entry.avatarUrl` instead.
#[allow(dead_code)]
// Mirrors the server.js wiki-image pipeline; server.js has no callers either (L746/L764 verified).
pub(crate) async fn refresh_wiki_avatar(entry: &mut WikiEntry, avatar_url: &str) -> Result<(), String> {
    // profileImageUrl(avatarUrl || entry.avatarUrl || '')
    let seed = if !avatar_url.is_empty() {
        avatar_url
    } else {
        entry.avatarUrl.as_str()
    };
    let url = profile_image_url(seed);
    if url.is_empty() {
        for link in &entry.links {
            let parsed = match assert_public_url(&json!(link.url)) {
                Ok(parsed) => parsed,
                Err(_) => continue,
            };
            if parse_tweet_url(&parsed).is_none() {
                continue;
            }
            // server.js checks `if (info.avatarUrl)` here, but resolveLink
            // never sets avatarUrl in any branch (server.js L1154-1213) and
            // remote.rs's LinkInfo has no avatar field at all, so the branch
            // is unreachable in both codebases. Mirror the call for structure
            // and discard the result; errors are swallowed like JS's catch.
            let _ = resolve_link(&json!(parsed.as_str())).await;
        }
    }
    if url.is_empty() {
        return Err(
            "No Twitter/X source link with an avatar was found for this artist".to_string()
        );
    }
    wiki_image_from_url(entry, &url, "avatar").await
}

/// app_error_message (remote.rs): the thrown message of an AppError, as a
/// plain String for the pipeline's String error channel.
fn app_error_message(error: AppError) -> String {
    match error {
        AppError::TooLarge => "File too large".to_string(),
        AppError::BadJson => "Invalid JSON body".to_string(),
        AppError::Msg(message) => message,
    }
}
