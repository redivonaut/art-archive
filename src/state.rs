//! Shared application state; mirrors the module globals of server.js.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::RwLock;

use crate::models::{Collection, Config, Item, WikiEntry};

/// In-memory mirror of everything that is persisted.
#[derive(Debug, Default)]
pub struct Db {
    pub items: Vec<Item>,
    pub collections: Vec<Collection>,
    pub wiki: Vec<WikiEntry>,
    pub config: Config,
}

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<RwLock<Db>>,
    pub ffmpeg_available: bool,
    pub thumb_known_bad: Arc<Mutex<HashSet<String>>>,
    pub thumb_generating: Arc<Mutex<HashSet<String>>>,
    pub config_dirty: Arc<AtomicBool>,
}

impl AppState {
    pub fn new(db: Db, ffmpeg_available: bool) -> Self {
        Self {
            db: Arc::new(RwLock::new(db)),
            ffmpeg_available,
            thumb_known_bad: Arc::new(Mutex::new(HashSet::new())),
            thumb_generating: Arc::new(Mutex::new(HashSet::new())),
            config_dirty: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Mirror of the Node `configDirty` flag.
    pub fn mark_config_dirty(&self) {
        self.config_dirty.store(true, Ordering::Relaxed);
    }

    pub fn mark_config_clean(&self) {
        self.config_dirty.store(false, Ordering::Relaxed);
    }

    pub fn config_dirty(&self) -> bool {
        self.config_dirty.load(Ordering::Relaxed)
    }
}