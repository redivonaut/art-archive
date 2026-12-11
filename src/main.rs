//! Art Archive Dashboard — Rust rewrite of the zero-dependency Node server.
//!
//! Startup mirrors `server.js` L2796-2810: load persisted state, detect ffmpeg,
//! backfill image dimensions, print the banner, then serve on `$PORT`
//! (default 8787). Any startup failure prints `Failed to start: <err>` and
//! exits with code 1, matching the Node `.catch(...)`.

mod danbooru;
mod http;
mod jsutil;
mod media;
mod models;
mod normalize;
mod paths;
mod remote;
mod router;
mod routes_misc;
mod search;
mod serve;
mod state;
mod stats;
mod store;
mod wiki_core;
mod wiki_images;

use crate::state::AppState;

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("Failed to start: {}", e);
        std::process::exit(1);
    }
}

/// Node: `const PORT = Number(process.env.PORT || 8787);` (server.js L31).
/// An empty or unset `PORT` falls back to 8787; an unparseable value does too.
fn port() -> u16 {
    match std::env::var("PORT") {
        Ok(p) if !p.is_empty() => p.trim().parse::<u16>().unwrap_or(8787),
        _ => 8787,
    }
}

async fn run() -> Result<(), String> {
    // loadState().then(detectFfmpeg).then(backfillDimensions) — server.js L2796-2799.
    let db = store::load_state()?;
    let ffmpeg_available = media::detect_ffmpeg();
    let state = AppState::new(db, ffmpeg_available);
    store::backfill_dimensions(&state).await?;

    let port = port();

    // Banner values, read once under the lock (server.js L2801-2808).
    let (items_count, archive_root) = {
        let db = state.db.read().await;
        (db.items.len(), paths::resolve_archive_root(&db.config))
    };

    // Bind before announcing, like the Node listen callback (server.js L2800).
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
        .await
        .map_err(|e| e.to_string())?;

    println!();
    println!("  Art Archive Dashboard");
    println!("  Open:  http://localhost:{}", port);
    println!("  Files: {}", archive_root.display());
    println!("  Items: {}", items_count);
    println!(
        "  Video thumbs: {}",
        if ffmpeg_available {
            "ffmpeg detected — frames extracted on import"
        } else {
            "ffmpeg not found — videos keep the placeholder icon (install ffmpeg to enable them)"
        }
    );
    println!();

    let app = router::router(state);
    axum::serve(listener, app).await.map_err(|e| e.to_string())?;
    Ok(())
}