//! Media, thumbnails and duplicate detection — ports of server.js detectFfmpeg
//! (L1298), extractVideoThumb / spawnThumbBatch / queueThumbs / queuePhashes,
//! the dHash/phash fingerprinting helpers, and the duplicate-reporting routes
//! (GET /api/duplicates, POST /api/duplicates/scan). Owned by the media agent.
//!
//! serve.rs (already written) calls `extract_video_thumb` and `spawn_thumb_batch`;
//! main.rs calls `detect_ffmpeg`; router.rs calls the two duplicate handlers.
//!
//! Where server.js shells out to PowerShell (make-thumbs.ps1 / make-phash.ps1),
//! this port computes the same outputs natively with the `image` crate:
//! thumbnails are longest-side 400 composited onto white at JPEG quality 82,
//! fingerprints are 9x8 dHash gradients rendered as 16 lowercase hex digits.
//! ffmpeg stays a subprocess (video frame extraction).

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Response;
use axum::response::IntoResponse;
use serde_json::Value;
use tokio::process::Command as TokioCommand;

use crate::http::{json_error, send_json, AppError};
use crate::models::{Item, THUMB_SUPPORTED_EXT, VIDEO_EXT};
use crate::paths::{from_stored_path, js_extname, resolve_archive_root, thumb_dir};
use crate::state::{AppState, Db};
use crate::store::save_data;

/// NEAR_DUP_MAX_DISTANCE (server.js L1445): two images whose dHashes differ in
/// at most this many bits count as a near-duplicate pair.
const NEAR_DUP_MAX_DISTANCE: u32 = 8;
/// $MaxSize in make-thumbs.ps1: longest thumbnail side.
const THUMB_MAX_SIZE: u32 = 400;
/// JPEG quality parameter in make-thumbs.ps1.
const THUMB_JPEG_QUALITY: u8 = 82;
/// The CHUNK size used by queueThumbs / queuePhashes / scanAllPhashes.
const THUMB_CHUNK: usize = 12;
/// detectFfmpeg's five-second budget (server.js L1312).
const FFMPEG_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// CREATE_NO_WINDOW — mirrors Node's `windowsHide` on every spawned child.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/* ------------------------------------------------------------------ */
/* ffmpeg detection and video frame extraction                          */
/* ------------------------------------------------------------------ */

/// Mirrors `detectFfmpeg()` — true when an ffmpeg binary is runnable.
///
/// The probe runs with every stdio handle ignored (no pipes, so it also works
/// in locked-down shells) and a five-second budget, exactly like the Node
/// version. It never panics: a missing binary, a hung probe or a failed wait
/// all answer false, since this runs at startup before anything else.
pub fn detect_ffmpeg() -> bool {
    let mut child = match spawn_ffmpeg_probe() {
        Ok(child) => child,
        Err(_) => return false,
    };
    let deadline = Instant::now() + FFMPEG_PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn spawn_ffmpeg_probe() -> std::io::Result<std::process::Child> {
    let mut cmd = std::process::Command::new("ffmpeg");
    cmd.arg("-version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
}

/// runFfmpegFrame from server.js L1320-1330: runs ffmpeg with stderr ignored
/// and reports success only on a clean exit.
async fn run_ffmpeg_frame(args: &[&OsStr]) -> bool {
    let mut cmd = TokioCommand::new("ffmpeg");
    cmd.arg("-hide_banner").arg("-loglevel").arg("error").args(args);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    match cmd.spawn() {
        Ok(mut child) => matches!(child.wait().await, Ok(status) if status.success()),
        Err(_) => false,
    }
}

/// Mirrors `extractVideoThumb` — extracts a single frame ~1s into a video into
/// `dst`. Clips shorter than the seek target produce no frame, so retry from 0;
/// a missing output file counts as failure. Never panics — the caller treats a
/// missing thumb as "no thumbnail".
pub async fn extract_video_thumb(src: &Path, dst: &Path) {
    for seek in ["1", "0"] {
        let args: &[&OsStr] = &[
            OsStr::new("-ss"),
            OsStr::new(seek),
            OsStr::new("-i"),
            src.as_os_str(),
            OsStr::new("-frames:v"),
            OsStr::new("1"),
            OsStr::new("-q:v"),
            OsStr::new("2"),
            OsStr::new("-y"),
            dst.as_os_str(),
        ];
        if run_ffmpeg_frame(args).await && tokio::fs::try_exists(dst).await.unwrap_or(false) {
            return;
        }
    }
    // Drop any partial output, like the Node version.
    let _ = tokio::fs::remove_file(dst).await;
}

/* ------------------------------------------------------------------ */
/* Thumbnails                                                           */
/* ------------------------------------------------------------------ */

/// True when a thumbnail can be generated for this item right now
/// (thumbSupported, server.js L1346-1350).
fn thumb_supported(item: &Item, ffmpeg_available: bool) -> bool {
    let ext = js_extname(&item.filename).to_lowercase();
    if item.kind == "video" {
        return ffmpeg_available && VIDEO_EXT.contains(&ext.as_str());
    }
    item.kind == "image" && THUMB_SUPPORTED_EXT.contains(&ext.as_str())
}

fn thumb_path_for(id: &str) -> PathBuf {
    thumb_dir().join(format!("{}.jpg", id))
}

/// Mirrors `spawnThumbBatch` — generates thumbnails for a batch of (src, dst)
/// jobs concurrently. The Node version shells out to make-thumbs.ps1; this one
/// runs the same algorithm natively. Called by serve.rs; a failing job simply
/// leaves its destination missing (the caller checks for the file).
pub async fn spawn_thumb_batch(jobs: &[(PathBuf, PathBuf)]) {
    if jobs.is_empty() {
        return;
    }
    let mut set = tokio::task::JoinSet::new();
    for (src, dst) in jobs {
        let src = src.clone();
        let dst = dst.clone();
        set.spawn_blocking(move || write_image_thumb(&src, &dst));
    }
    while let Some(result) = set.join_next().await {
        // A failing job is skipped silently, like the PowerShell script does.
        let _ = result;
    }
}

/// writeThumb from scripts/make-thumbs.ps1: longest side <= 400, bicubic-ish
/// resize composited onto a white background, JPEG quality 82. Broken or
/// unsupported files are skipped silently.
fn write_image_thumb(src: &Path, dst: &Path) {
    let img = match image::open(src) {
        Ok(img) => img,
        Err(_) => return,
    };
    let width = img.width();
    let height = img.height();
    let longest = width.max(height);
    if longest == 0 {
        return;
    }
    let scale = (THUMB_MAX_SIZE as f64 / longest as f64).min(1.0);
    // .NET's [Math]::Round is banker's rounding; round_ties_even matches it.
    let tw = ((width as f64 * scale).round_ties_even() as u32).max(1);
    let th = ((height as f64 * scale).round_ties_even() as u32).max(1);
    let rgba = img.to_rgba8();
    let resized = image::imageops::resize(&rgba, tw, th, image::imageops::FilterType::CatmullRom);
    // GDI+ clears the canvas to white first, so transparency composites over white.
    let mut canvas = image::RgbaImage::from_pixel(tw, th, image::Rgba([255, 255, 255, 255]));
    image::imageops::overlay(&mut canvas, &resized, 0, 0);
    let rgb = image::DynamicImage::ImageRgba8(canvas).to_rgb8();
    if let Some(parent) = dst.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(file) = std::fs::File::create(dst) {
        use image::ImageEncoder;
        let encoder =
            image::codecs::jpeg::JpegEncoder::new_with_quality(file, THUMB_JPEG_QUALITY);
        let _ = encoder.write_image(rgb.as_raw(), tw, th, image::ExtendedColorType::Rgb8);
    }
}

/// queueThumbs from server.js L1375-1397: thumbnails for freshly imported items
/// are generated in the background so imports stay fast. Images run in chunks of
/// 12; videos are decoded one at a time (ffmpeg is CPU-heavy). A bad file never
/// stops the loop — except a stored path that escapes the archive root, which
/// aborts the whole routine like the throw escaping Node's IIFE.
pub fn queue_thumbs(state: &AppState, items: &[Item]) {
    let ffmpeg_available = state.ffmpeg_available;
    let pending: Vec<Item> = items
        .iter()
        .filter(|item| thumb_supported(item, ffmpeg_available) && !thumb_path_for(&item.id).exists())
        .cloned()
        .collect();
    if pending.is_empty() {
        return;
    }
    let state = state.clone();
    let runtime = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => {
            // Called outside the runtime: nothing to spawn on, so skip quietly.
            return;
        }
    };
    runtime.spawn(async move {
        let root = {
            let db = state.db.read().await;
            resolve_archive_root(&db.config)
        };
        let images: Vec<&Item> = pending.iter().filter(|item| item.kind == "image").collect();
        for chunk in images.chunks(THUMB_CHUNK) {
            let mut jobs: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(chunk.len());
            for item in chunk {
                match from_stored_path(&root, &item.path) {
                    Ok(src) => jobs.push((src, thumb_path_for(&item.id))),
                    // A path that escapes the archive root kills the whole
                    // background routine, mirroring the Node throw.
                    Err(_) => return,
                }
            }
            spawn_thumb_batch(&jobs).await;
        }
        // Videos are decoded one at a time; one bad file never stops the loop.
        for item in &pending {
            if item.kind != "video" {
                continue;
            }
            if let Ok(src) = from_stored_path(&root, &item.path) {
                extract_video_thumb(&src, &thumb_path_for(&item.id)).await;
            }
        }
    });
}

/* ------------------------------------------------------------------ */
/* Perceptual near-duplicates (dHash fingerprints)                     */
/* ------------------------------------------------------------------ */

/// PHASH_RE = /^[0-9a-f]{16}$/ (server.js L1446), hand-rolled without regex.
fn phash_hex_valid(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// phashBytes + the hex parse in server.js: a valid 16-digit dHash as 64 bits.
fn phash_value(hex: &str) -> Option<u64> {
    if !phash_hex_valid(hex) {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

/// phashDistance from server.js L1516-1520: Hamming distance between two
/// 64-bit dHashes (its byte-popcount table is equivalent to u64 XOR popcount).
fn phash_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// New-DHash from scripts/make-phash.ps1: squash to 9x8, compare every pixel
/// with its right neighbour (8 rows x 8 comparisons = 64 gradient bits, MSB
/// first), render as 16 lowercase hex digits. The 9x8 GDI+ bitmap starts out
/// transparent black, so alpha composites over black before the luma compare.
/// Unreadable/unsupported files answer None, like the script skipping them.
fn compute_phash(src: &Path) -> Option<String> {
    let img = image::open(src).ok()?;
    let rgba = img.to_rgba8();
    let small = image::imageops::resize(&rgba, 9, 8, image::imageops::FilterType::CatmullRom);
    let luma = |x: u32, y: u32| -> f64 {
        let p = small.get_pixel(x, y);
        let a = f64::from(p[3]) / 255.0;
        a * (f64::from(p[0]) * 299.0 + f64::from(p[1]) * 587.0 + f64::from(p[2]) * 114.0) / 1000.0
    };
    let mut bits = String::with_capacity(64);
    for y in 0..8u32 {
        for x in 0..8u32 {
            bits.push(if luma(x, y) > luma(x + 1, y) { '1' } else { '0' });
        }
    }
    let value = u64::from_str_radix(&bits, 2).ok()?;
    Some(format!("{:016x}", value))
}

/// Runs compute_phash for every job concurrently (spawn_blocking) and returns
/// results aligned with `jobs` — the native stand-in for spawnPhashBatch's
/// parallel PowerShell batch plus per-file result collection.
async fn compute_phash_batch(jobs: &[(Item, PathBuf)]) -> Vec<Option<String>> {
    let mut set = tokio::task::JoinSet::new();
    for (index, job) in jobs.iter().enumerate() {
        let src = job.1.clone();
        set.spawn_blocking(move || (index, compute_phash(&src)));
    }
    let mut results: Vec<Option<String>> = vec![None; jobs.len()];
    while let Some(joined) = set.join_next().await {
        if let Ok((index, hash)) = joined {
            if index < results.len() {
                results[index] = hash;
            }
        }
    }
    results
}

/// phashSupported from server.js L1468-1471.
fn phash_supported(item: &Item) -> bool {
    let ext = js_extname(&item.filename).to_lowercase();
    item.kind == "image"
        && item.phash.as_deref().unwrap_or("").is_empty()
        && THUMB_SUPPORTED_EXT.contains(&ext.as_str())
}

/// queuePhashes from server.js L1475-1504: fingerprint freshly imported items
/// in the background, same pattern as queueThumbs. The import response stays
/// fast and results appear shortly; only still-unfingerprinted items are filled
/// in, and the database is saved once at the end if anything changed.
pub fn queue_phashes(state: &AppState, items: &[Item]) {
    let pending: Vec<Item> = items.iter().filter(|item| phash_supported(item)).cloned().collect();
    if pending.is_empty() {
        return;
    }
    let state = state.clone();
    let runtime = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => {
            // Called outside the runtime: nothing to spawn on, so skip quietly.
            return;
        }
    };
    runtime.spawn(async move {
        let root = {
            let db = state.db.read().await;
            resolve_archive_root(&db.config)
        };
        let mut changed = false;
        for chunk in pending.chunks(THUMB_CHUNK) {
            let mut jobs: Vec<(Item, PathBuf)> = Vec::new();
            for item in chunk {
                // Unreadable paths are skipped silently.
                if let Ok(src) = from_stored_path(&root, &item.path) {
                    jobs.push((item.clone(), src));
                }
            }
            if jobs.is_empty() {
                continue;
            }
            let hashes = compute_phash_batch(&jobs).await;
            let mut db = state.db.write().await;
            for ((item, _src), hash) in jobs.iter().zip(hashes.into_iter()) {
                let Some(hex) = hash else { continue };
                if !phash_hex_valid(&hex) {
                    continue;
                }
                if let Some(target) = db.items.iter_mut().find(|i| i.id == item.id) {
                    // Only fill in items that are still unfingerprinted, like
                    // the Node `!job.item.phash` guard.
                    if target.phash.as_deref().unwrap_or("").is_empty() {
                        target.phash = Some(hex);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            // saveData() failures inside the Node IIFE are swallowed by the
            // trailing .catch — log them and keep going.
            if let Err(err) = save_data(&state).await {
                eprintln!("{}", err);
            }
        }
    });
}

/* ------------------------------------------------------------------ */
/* Duplicate report                                                     */
/* ------------------------------------------------------------------ */

fn brief_item(item: &Item) -> Value {
    serde_json::json!({
        "id": item.id,
        "filename": item.filename,
        "path": item.path,
        "title": item.title,
        "kind": item.kind,
        "size": item.size,
        "width": item.width,
        "height": item.height,
        "addedAt": item.addedAt,
    })
}

/// suggestKeep from server.js L1532-1543: biggest file first, then highest
/// resolution, then the oldest copy (the original in a re-encode pair).
fn suggest_keep(list: &[&Item]) -> (String, String) {
    if list.len() == 1 {
        return (list[0].id.clone(), "only copy".to_string());
    }
    let area = |item: &Item| (item.width as i128) * (item.height as i128);
    // Stable sort like Array.prototype.sort: size desc, area desc, addedAt asc.
    let mut sorted: Vec<&Item> = list.to_vec();
    sorted.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| area(b).cmp(&area(a)))
            .then_with(|| a.addedAt.cmp(&b.addedAt))
    });
    let best = sorted[0];
    let runner = sorted[1];
    let reason = if best.size > runner.size {
        "largest file"
    } else if area(best) > area(runner) {
        "highest resolution"
    } else {
        "oldest copy"
    };
    (best.id.clone(), reason.to_string())
}

fn find_root(parent: &mut Vec<usize>, mut i: usize) -> usize {
    // Path halving, exactly like the Node findRoot.
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Mirrors `findDuplicateGroups()` (server.js L1545-1595) — groups items by
/// exact SHA-256 (`exact`) and dHash similarity (`near`), plus the count of
/// images still missing a fingerprint (`missing`). Group and item order follow
/// the Node version's insertion-ordered Maps.
pub fn find_duplicate_groups(db: &Db) -> Value {
    // byHash mirrors the insertion-ordered Map: groups come out in first-seen
    // hash order.
    let mut hash_order: Vec<String> = Vec::new();
    let mut by_hash: HashMap<String, Vec<usize>> = HashMap::new();
    // hashed: (item index, dHash bits) for items with a valid fingerprint.
    let mut hashed: Vec<(usize, u64)> = Vec::new();
    for (idx, item) in db.items.iter().enumerate() {
        if !item.hash.is_empty() {
            if !by_hash.contains_key(&item.hash) {
                hash_order.push(item.hash.clone());
            }
            by_hash.entry(item.hash.clone()).or_default().push(idx);
        }
        if let Some(hex) = item.phash.as_deref() {
            if let Some(bits) = phash_value(hex) {
                hashed.push((idx, bits));
            }
        }
    }

    let exact: Vec<Value> = hash_order
        .iter()
        .filter_map(|hash| by_hash.get(hash))
        .filter(|list| list.len() >= 2)
        .map(|list| {
            let members: Vec<&Item> = list.iter().map(|&idx| &db.items[idx]).collect();
            let (keep_id, keep_reason) = suggest_keep(&members);
            serde_json::json!({
                "items": members.iter().map(|&item| brief_item(item)).collect::<Vec<_>>(),
                "keepId": keep_id,
                "keepReason": keep_reason,
            })
        })
        .collect();

    // Union-find over pairwise near matches. Byte-identical pairs are skipped
    // here — they already appear in the exact-duplicate groups.
    let n = hashed.len();
    let mut parent: Vec<usize> = (0..n).collect();
    for i in 0..n {
        for j in (i + 1)..n {
            let item_i = &db.items[hashed[i].0];
            let item_j = &db.items[hashed[j].0];
            if !item_i.hash.is_empty() && item_i.hash == item_j.hash {
                continue;
            }
            if phash_distance(hashed[i].1, hashed[j].1) <= NEAR_DUP_MAX_DISTANCE {
                let ra = find_root(&mut parent, i);
                let rb = find_root(&mut parent, j);
                if ra != rb {
                    parent[rb] = ra;
                }
            }
        }
    }
    // components, keyed by root and iterated in first-seen root order.
    let mut comp_order: Vec<usize> = Vec::new();
    let mut components: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..n {
        let root = find_root(&mut parent, i);
        if !components.contains_key(&root) {
            comp_order.push(root);
        }
        components.entry(root).or_default().push(i);
    }
    let near: Vec<Value> = comp_order
        .iter()
        .filter_map(|root| components.get(root))
        .filter(|members| members.len() >= 2)
        .map(|members| {
            let members_items: Vec<&Item> =
                members.iter().map(|&m| &db.items[hashed[m].0]).collect();
            let (keep_id, keep_reason) = suggest_keep(&members_items);
            serde_json::json!({
                "items": members_items.iter().map(|&item| brief_item(item)).collect::<Vec<_>>(),
                "keepId": keep_id,
                "keepReason": keep_reason,
            })
        })
        .collect();

    let missing = db.items.iter().filter(|item| phash_supported(item)).count();
    serde_json::json!({ "exact": exact, "near": near, "missing": missing })
}

/// scanAllPhashes from server.js L1600-1626: backfills fingerprints for
/// everything not covered yet (e.g. items imported before this feature). Runs
/// to completion for the caller; returns (scanned, failed). A save failure
/// surfaces as Err, like the Node throw the route lets through to the 500.
async fn scan_all_phashes(state: &AppState) -> Result<(i64, i64), AppError> {
    let pending: Vec<Item> = {
        let db = state.db.read().await;
        db.items.iter().filter(|item| phash_supported(item)).cloned().collect()
    };
    let root = {
        let db = state.db.read().await;
        resolve_archive_root(&db.config)
    };
    let mut scanned: i64 = 0;
    let mut failed: i64 = 0;
    for chunk in pending.chunks(THUMB_CHUNK) {
        let mut jobs: Vec<(Item, PathBuf)> = Vec::new();
        for item in chunk {
            match from_stored_path(&root, &item.path) {
                Ok(src) => jobs.push((item.clone(), src)),
                Err(_) => failed += 1,
            }
        }
        if jobs.is_empty() {
            continue;
        }
        let hashes = compute_phash_batch(&jobs).await;
        let mut db = state.db.write().await;
        for ((item, _src), hash) in jobs.iter().zip(hashes.into_iter()) {
            match hash {
                // Unconditional set, like the Node backfill (`job.item.phash = hex`).
                Some(hex) if phash_hex_valid(&hex) => {
                    if let Some(target) = db.items.iter_mut().find(|i| i.id == item.id) {
                        target.phash = Some(hex);
                    }
                    scanned += 1;
                }
                _ => failed += 1,
            }
        }
    }
    if scanned > 0 {
        save_data(state).await.map_err(AppError::Msg)?;
    }
    Ok((scanned, failed))
}

/* ------------------------------------------------------------------ */
/* HTTP handlers                                                        */
/* ------------------------------------------------------------------ */

/// GET /api/duplicates — server.js L2368-2370.
pub async fn handle_duplicates(state: &AppState) -> Response<Body> {
    let payload = {
        let db = state.db.read().await;
        find_duplicate_groups(&db)
    };
    send_json(200, &payload)
}

/// POST /api/duplicates/scan — server.js L2372-2381. `phashBusy` is a module
/// global in Node; a static AtomicBool is the same one-slot guard, and a second
/// request while one is running gets a 409.
pub async fn handle_duplicates_scan(state: &AppState) -> Response<Body> {
    static PHASH_BUSY: AtomicBool = AtomicBool::new(false);
    if PHASH_BUSY.swap(true, Ordering::SeqCst) {
        return json_error(409, "A fingerprint scan is already running");
    }
    let result = scan_all_phashes(state).await;
    PHASH_BUSY.store(false, Ordering::SeqCst);
    match result {
        Ok((scanned, failed)) => {
            let missing = {
                let db = state.db.read().await;
                db.items.iter().filter(|item| phash_supported(item)).count()
            };
            send_json(
                200,
                &serde_json::json!({
                    "ok": true,
                    "scanned": scanned,
                    "failed": failed,
                    "missing": missing,
                }),
            )
        }
        Err(err) => err.into_response(),
    }
}