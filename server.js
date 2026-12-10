'use strict';

/**
 * Art Archive Dashboard — a local, tag-first media archive.
 * Zero dependencies. Run: node server.js  (or double-click start.bat)
 */

const http = require('http');
const fs = require('fs');
const fsp = fs.promises;
const path = require('path');
const crypto = require('crypto');
const { exec, spawn } = require('child_process');

const ROOT = __dirname;
const PUBLIC_DIR = path.join(ROOT, 'public');
const DATA_DIR = path.join(ROOT, 'data');
const DATA_FILE = path.join(DATA_DIR, 'archive.json');
const DB_FILE = path.join(DATA_DIR, 'archive.db');
const WIKI_IMAGE_DIR = path.join(DATA_DIR, 'wiki-images');
const BACKUP_DIR = path.join(DATA_DIR, 'backups');
const BACKUP_KEEP = 20;
const BACKUP_MIN_GAP_MS = 60 * 60 * 1000;
const BACKUP_NAME_RE = /^archive-\d{8}-\d{6}\.json$/;
const THUMB_DIR = path.join(DATA_DIR, 'thumbs');
const THUMB_SCRIPT = path.join(ROOT, 'scripts', 'make-thumbs.ps1');
const PHASH_DIR = path.join(DATA_DIR, 'phash');
const PHASH_SCRIPT = path.join(ROOT, 'scripts', 'make-phash.ps1');
const DOWNLOAD_DIR = path.join(DATA_DIR, 'downloads');
const CONFIG_FILE = path.join(ROOT, 'config.json');
const PORT = Number(process.env.PORT || 8787);
const MAX_UPLOAD = 200 * 1024 * 1024;

const DEFAULT_CONFIG = {
  archiveRoot: 'archive',
  organizeTemplate: '{fandom}/{artist}/{filename}',
  defaultFandom: 'Unsorted',
  defaultArtist: 'Unknown',
  sourceFolders: [],
  duplicateHandling: 'skip',
  backend: 'json',
  tagCategories: {},
  defaultContentRating: 'safe',
  saucenaoApiKey: '',
};

const MIME = {
  '.html': 'text/html; charset=utf-8', '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8', '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml', '.png': 'image/png', '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg', '.gif': 'image/gif', '.webp': 'image/webp',
  '.bmp': 'image/bmp', '.avif': 'image/avif', '.mp4': 'video/mp4',
  '.webm': 'video/webm', '.mkv': 'video/x-matroska', '.mov': 'video/quicktime',
  '.avi': 'video/x-msvideo', '.m4v': 'video/x-m4v',
  '.txt': 'text/plain; charset=utf-8',
};

const IMAGE_EXT = new Set(['.png', '.jpg', '.jpeg', '.gif', '.webp', '.bmp', '.avif']);
const VIDEO_EXT = new Set(['.mp4', '.webm', '.mkv', '.mov', '.avi', '.m4v']);
const MEDIA_EXT = new Set([...IMAGE_EXT, ...VIDEO_EXT]);
const CATEGORIES = new Set(['artist', 'copyright', 'character', 'general']);
const CONTENT_RATINGS = new Set(['safe', 'suggestive', 'explicit']);

let config = { ...DEFAULT_CONFIG };
let items = [];
let collections = [];
let wiki = [];
let configDirty = false;

/* Optional SQLite backend (node:sqlite, Node 22.5+). When unavailable the
   server silently stays on the JSON file. */
let DatabaseSync = null;
try { ({ DatabaseSync } = require('node:sqlite')); } catch { DatabaseSync = null; }
let db = null;

const WIKI_TYPES = new Set(['artist', 'copyright', 'character', 'general']);

/* ------------------------------------------------------------------ */
/* Persistence                                                         */
/* ------------------------------------------------------------------ */

async function writeJson(file, value) {
  const tmp = `${file}.tmp`;
  await fsp.writeFile(tmp, JSON.stringify(value, null, 2), 'utf8');
  await fsp.rename(tmp, file);
}

/* SQLite store: each record is stored as a JSON blob in a row keyed by id,
   so adding metadata fields later never requires a schema migration. All
   writes happen inside one transaction so the file is never half-written. */
function openDatabase() {
  if (!db) db = new DatabaseSync(DB_FILE);
  db.exec(`CREATE TABLE IF NOT EXISTS items (id TEXT PRIMARY KEY, data TEXT NOT NULL);
           CREATE TABLE IF NOT EXISTS collections (id TEXT PRIMARY KEY, data TEXT NOT NULL);
           CREATE TABLE IF NOT EXISTS wiki (id TEXT PRIMARY KEY, data TEXT NOT NULL);`);
  return db;
}

function sqliteReadAll() {
  openDatabase();
  items = db.prepare('SELECT data FROM items').all().map((row) => JSON.parse(row.data));
  collections = db.prepare('SELECT data FROM collections').all().map((row) => JSON.parse(row.data));
  wiki = db.prepare('SELECT data FROM wiki').all().map((row) => JSON.parse(row.data));
}

function sqliteWriteAll() {
  openDatabase();
  db.exec('BEGIN');
  try {
    db.exec('DELETE FROM items');
    db.exec('DELETE FROM collections');
    db.exec('DELETE FROM wiki');
    const insItem = db.prepare('INSERT INTO items (id, data) VALUES (?, ?)');
    const insCol = db.prepare('INSERT INTO collections (id, data) VALUES (?, ?)');
    const insWiki = db.prepare('INSERT INTO wiki (id, data) VALUES (?, ?)');
    for (const item of items) {
      if (!item.id) item.id = crypto.randomUUID();
      insItem.run(item.id, JSON.stringify(item));
    }
    for (const col of collections) {
      if (!col.id) col.id = crypto.randomUUID();
      insCol.run(col.id, JSON.stringify(col));
    }
    for (const page of wiki) {
      if (!page.id) page.id = crypto.randomUUID();
      insWiki.run(page.id, JSON.stringify(page));
    }
    db.exec('COMMIT');
  } catch (error) {
    try { db.exec('ROLLBACK'); } catch { /* nothing committed */ }
    throw error;
  }
}

function adoptRawState(raw) {
  if (Array.isArray(raw)) { items = raw; collections = []; wiki = []; }
  else if (raw && typeof raw === 'object') {
    items = Array.isArray(raw.items) ? raw.items : [];
    collections = Array.isArray(raw.collections) ? raw.collections : [];
    wiki = Array.isArray(raw.wiki) ? raw.wiki : [];
  } else { items = []; collections = []; wiki = []; }
}

async function readJsonFile(file) {
  try { return JSON.parse(await fsp.readFile(file, 'utf8')); }
  catch { return null; }
}

async function loadState() {
  await fsp.mkdir(DATA_DIR, { recursive: true });
  await fsp.mkdir(WIKI_IMAGE_DIR, { recursive: true });
  await fsp.mkdir(THUMB_DIR, { recursive: true });
  await fsp.mkdir(PHASH_DIR, { recursive: true });
  try {
    config = { ...DEFAULT_CONFIG, ...JSON.parse(await fsp.readFile(CONFIG_FILE, 'utf8')) };
  } catch {
    config = { ...DEFAULT_CONFIG };
    await writeJson(CONFIG_FILE, config);
  }
  const useSqlite = config.backend === 'sqlite' && DatabaseSync;
  if (useSqlite) {
    openDatabase();
    sqliteReadAll();
    if (!items.length && !collections.length && !wiki.length) {
      // Empty database: migrate the JSON file across on first run.
      const raw = await readJsonFile(DATA_FILE);
      if (raw) {
        adoptRawState(raw);
        sqliteWriteAll();
      }
    }
  } else {
    adoptRawState(await readJsonFile(DATA_FILE));
    if (!items.length && !collections.length && !wiki.length && DatabaseSync) {
      // No JSON data but a SQLite database exists: migrate back.
      openDatabase();
      sqliteReadAll();
      if (items.length || collections.length || wiki.length) {
        await writeJson(DATA_FILE, { items, collections, wiki });
      }
    }
  }
  await fsp.mkdir(resolveArchiveRoot(), { recursive: true });
}

const saveData = async () => {
  await rotateBackup();
  if (config.backend === 'sqlite' && DatabaseSync) sqliteWriteAll();
  else await writeJson(DATA_FILE, { items, collections, wiki });
  if (configDirty) { await saveConfig(); configDirty = false; }
};
const saveConfig = () => writeJson(CONFIG_FILE, config);

/**
 * Best-effort fill of width/height for image items archived before
 * dimension capture existed. Only reads file headers, so it stays cheap
 * even for large archives; items whose files are missing are skipped.
 */
async function backfillDimensions() {
  let changed = false;
  const root = resolveArchiveRoot();
  for (const item of items) {
    if (item.kind !== 'image' || (item.width > 0 && item.height > 0)) continue;
    const abs = fromStoredPath(root, item.path);
    if (!fs.existsSync(abs)) continue;
    const dims = imageDimensions(abs);
    if (dims && dims.width > 0 && dims.height > 0) {
      item.width = dims.width;
      item.height = dims.height;
      changed = true;
    }
  }
  if (changed) await saveData();
}

function fileStamp(date = new Date()) {
  const pad = (n) => String(n).padStart(2, '0');
  return `${date.getFullYear()}${pad(date.getMonth() + 1)}${pad(date.getDate())}-${pad(date.getHours())}${pad(date.getMinutes())}${pad(date.getSeconds())}`;
}

/** Parse a backup filename's timestamp stamp (local time). */
function parseBackupStamp(name) {
  const m = String(name).match(/^archive-(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})\.json$/);
  if (!m) return null;
  return new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]), Number(m[4]), Number(m[5]), Number(m[6]));
}

/**
 * Keep up to BACKUP_KEEP timestamped JSON snapshots of the archive data
 * (at most one new snapshot per hour, so bulk editing does not flood the
 * disk). Snapshots are taken *before* each save, so they always hold the
 * previous state. They are written from memory rather than copied from
 * disk, so backups work the same on either storage backend (and on a
 * fresh install with no archive.json yet). The age of the newest backup
 * is read from its filename stamp, not its mtime.
 * Failures here must never break a save.
 */
async function rotateBackup() {
  try {
    await fsp.mkdir(BACKUP_DIR, { recursive: true });
    const listBackups = async () => (await fsp.readdir(BACKUP_DIR))
      .filter((f) => BACKUP_NAME_RE.test(f))
      .sort();
    const existing = await listBackups();
    const latest = existing[existing.length - 1];
    if (latest) {
      const latestTime = parseBackupStamp(latest);
      if (latestTime && Date.now() - latestTime.getTime() < BACKUP_MIN_GAP_MS) return;
    }
    await writeJson(path.join(BACKUP_DIR, `archive-${fileStamp()}.json`), { items, collections, wiki });
    const all = await listBackups();
    for (const stale of all.slice(0, Math.max(0, all.length - BACKUP_KEEP))) {
      await fsp.unlink(path.join(BACKUP_DIR, stale)).catch(() => {});
    }
  } catch { /* backups are best-effort */ }
}

async function sendDownload(res, filePath, downloadName) {
  const data = await fsp.readFile(filePath);
  res.writeHead(200, {
    'Content-Type': 'application/octet-stream',
    'Content-Disposition': `attachment; filename="${downloadName}"`,
    'Content-Length': data.length,
    'Cache-Control': 'no-store',
  });
  res.end(data);
}

function resolveArchiveRoot() {
  return path.isAbsolute(config.archiveRoot)
    ? path.resolve(config.archiveRoot)
    : path.resolve(ROOT, config.archiveRoot);
}

/* ------------------------------------------------------------------ */
/* Helpers                                                             */
/* ------------------------------------------------------------------ */

function sendJson(res, status, payload) {
  const body = Buffer.from(JSON.stringify(payload));
  res.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': body.length,
    'Cache-Control': 'no-store',
  });
  res.end(body);
}

function readBody(req, limit = 4 * 1024 * 1024) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let size = 0;
    req.on('data', (chunk) => {
      size += chunk.length;
      if (size > limit) { reject(Object.assign(new Error('File too large'), { code: 'TOO_LARGE' })); req.destroy(); return; }
      chunks.push(chunk);
    });
    req.on('end', () => resolve(Buffer.concat(chunks)));
    req.on('error', reject);
  });
}

async function readJsonBody(req, limit = 4 * 1024 * 1024) {
  const raw = await readBody(req, limit);
  if (!raw.length) return {};
  try { return JSON.parse(raw.toString('utf8')); }
  catch { throw Object.assign(new Error('Invalid JSON body'), { code: 'BAD_JSON' }); }
}

/* ------------------------------------------------------------------ */
/* Metadata export helpers                                             */
/* ------------------------------------------------------------------ */

const CSV_COLUMNS = [
  'id', 'filename', 'path', 'title', 'fandom', 'artist', 'tags', 'rating',
  'favorite', 'contentRating', 'date', 'addedAt', 'size', 'width', 'height',
  'mime', 'kind', 'sourceUrl', 'sourceHandle', 'sourceAuthor', 'sourceText',
  'note', 'collectionIds',
];

function csvCell(value) {
  const s = Array.isArray(value) ? value.join('; ') : String(value ?? '');
  return /[",\r\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}

function itemsToCsv() {
  const lines = [CSV_COLUMNS.join(',')];
  for (const item of items) lines.push(CSV_COLUMNS.map((col) => csvCell(item[col])).join(','));
  return lines.join('\r\n');
}

function safeSegment(input, fallback = '') {
  let s = String(input ?? '').trim();
  s = s.replace(/[<>:"/\\|?*\u0000-\u001F]/g, '_');
  s = s.replace(/\s+/g, ' ').replace(/\.+$/g, '').trim();
  if (s === '.' || s === '..') s = '';
  if (/^(con|prn|aux|nul|com[1-9]|lpt[1-9])$/i.test(s)) s = `_${s}`;
  return s.slice(0, 90) || fallback;
}

function tokensFor(meta, filename) {
  const d = new Date();
  const pad = (n) => String(n).padStart(2, '0');
  const ext = path.extname(filename).replace('.', '').toLowerCase() || 'bin';
  return {
    filename: safeSegment(filename, `file.${ext}`),
    name: safeSegment(path.parse(filename).name, 'file'),
    ext,
    fandom: safeSegment(meta.fandom, config.defaultFandom),
    artist: safeSegment(meta.artist, config.defaultArtist),
    title: safeSegment(meta.title, ''),
    tag: safeSegment(meta.tags && meta.tags[0], ''),
    tags: safeSegment((meta.tags || []).join('-'), ''),
    rating: String(meta.rating || 0),
    contentRating: meta.contentRating || config.defaultContentRating || 'safe',
    year: String(d.getFullYear()), month: pad(d.getMonth() + 1), day: pad(d.getDate()),
    date: `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`,
    type: VIDEO_EXT.has(`.${ext}`) ? 'Videos' : 'Images',
  };
}

function relativePathFor(meta, filename) {
  const tokens = tokensFor(meta, filename);
  const template = config.organizeTemplate || DEFAULT_CONFIG.organizeTemplate;
  const rel = template.replace(/\{([A-Za-z0-9_]+)\}/g, (match, key) =>
    Object.prototype.hasOwnProperty.call(tokens, key) ? String(tokens[key]) : match);
  const parts = rel.split(/[\\/]+/).map((part) => safeSegment(part)).filter(Boolean);
  if (!parts.length) parts.push(tokens.fandom, 'file');
  const last = parts[parts.length - 1];
  if (!path.extname(last)) parts[parts.length - 1] = `${last || 'file'}.${tokens.ext}`;
  // Stored archive paths always use forward slashes (see toStoredPath), so
  // join with '/' to keep comparisons against item.path correct on Windows.
  return parts.join('/');
}

function uniqueDestination(root, relative) {
  const desired = path.join(root, relative);
  if (!fs.existsSync(desired)) return desired;
  const ext = path.extname(relative);
  const base = ext ? relative.slice(0, -ext.length) : relative;
  for (let i = 1; i < 100000; i += 1) {
    const candidate = path.join(root, `${base}-${i}${ext}`);
    if (!fs.existsSync(candidate)) return candidate;
  }
  throw new Error('Could not find a free filename');
}

function toStoredPath(root, absolute) {
  return path.relative(root, absolute).split(path.sep).join('/');
}

function fromStoredPath(root, stored) {
  const full = path.resolve(root, String(stored).replace(/[\\/]+/g, path.sep));
  if (!full.startsWith(root + path.sep) && full !== root) throw new Error('Path escapes archive root');
  return full;
}

const MONTHS = { jan: 0, feb: 1, mar: 2, apr: 3, may: 4, jun: 5, jul: 6, aug: 7, sep: 8, oct: 9, nov: 10, dec: 11 };

/** Accept ISO strings, epoch numbers and Twitter's "Thu Jul 27 11:20:43 +0000 2023". */
function normalizeDate(input) {
  if (!input) return '';
  if (typeof input === 'number') {
    const d = new Date(input < 1e11 ? input * 1000 : input);
    return Number.isNaN(d.getTime()) ? '' : d.toISOString();
  }
  const raw = String(input).trim();
  if (!raw) return '';
  if (/^\d{10,13}$/.test(raw)) return normalizeDate(Number(raw));
  if (/^\d{8}$/.test(raw)) return normalizeDate(`${raw.slice(0, 4)}-${raw.slice(4, 6)}-${raw.slice(6, 8)}`);
  let date = new Date(raw);
  if (!Number.isNaN(date.getTime())) return date.toISOString();
  const match = raw.match(/^[A-Za-z]{3}\s+([A-Za-z]{3})\s+(\d{1,2})\s+(\d{1,2}):(\d{2}):(\d{2})\s+([+-]\d{4})\s+(\d{4})$/);
  if (match && MONTHS[match[1].toLowerCase()] !== undefined) {
    const [, mon, day, hour, minute, second, offset, year] = match;
    const pad = (n) => String(n).padStart(2, '0');
    const sign = offset[0];
    const iso = `${year}-${pad(MONTHS[mon.toLowerCase()] + 1)}-${pad(Number(day))}T${pad(Number(hour))}:${minute}:${second}${sign}${offset.slice(1, 3)}:${offset.slice(3)}`;
    date = new Date(iso);
    if (!Number.isNaN(date.getTime())) return date.toISOString();
  }
  return '';
}

function parseTags(raw) {
  const aliases = { char: 'character', series: 'copyright', tag: 'general' };
  const out = [];
  for (const entry of Array.isArray(raw) ? raw : []) {
    let tag = String(entry).trim();
    const match = tag.match(/^(artist|char|character|series|copyright|general|tag):(.+)$/i);
    if (match) {
      const category = aliases[match[1].toLowerCase()] || match[1].toLowerCase();
      if (CATEGORIES.has(category)) {
        tag = match[2].trim();
        config.tagCategories = config.tagCategories || {};
        if (config.tagCategories[tag] !== category) {
          config.tagCategories[tag] = category;
          configDirty = true;
        }
      }
    }
    tag = safeSegment(tag).slice(0, 60);
    if (tag) out.push(tag);
  }
  return [...new Set(out)].slice(0, 60);
}

function normalizeMeta(input = {}) {
  return {
    title: String(input.title ?? '').trim().slice(0, 200),
    fandom: String(input.fandom ?? '').trim().slice(0, 120),
    artist: String(input.artist ?? '').trim().slice(0, 120),
    tags: parseTags(input.tags),
    rating: Math.min(5, Math.max(0, Number(input.rating) || 0)),
    favorite: Boolean(input.favorite),
    note: String(input.note ?? '').slice(0, 4000),
    date: normalizeDate(input.date),
    contentRating: CONTENT_RATINGS.has(input.contentRating) ? input.contentRating : (config.defaultContentRating || 'safe'),
  };
}

/**
 * Best-effort image dimensions parsed straight from file headers
 * (PNG, GIF, BMP, WebP, JPEG, AVIF/HEIF). Pure JS so there is no image
 * library dependency; only the first 64 KB is read. Returns
 * { width, height } or null when the format is unknown or unreadable.
 */
function imageDimensions(filePath) {
  let buf;
  try {
    const fd = fs.openSync(filePath, 'r');
    try {
      const head = Buffer.alloc(64 * 1024);
      const read = fs.readSync(fd, head, 0, head.length, 0);
      buf = head.subarray(0, read);
    } finally { fs.closeSync(fd); }
  } catch { return null; }
  if (buf.length < 24) return null;
  const ascii = (start, end) => buf.subarray(start, end).toString('ascii');
  // PNG: signature then IHDR with big-endian width/height at offsets 16/20.
  if (buf[0] === 0x89 && buf[1] === 0x50 && buf[2] === 0x4e && buf[3] === 0x47 &&
      buf[4] === 0x0d && buf[5] === 0x0a && buf[6] === 0x1a && buf[7] === 0x0a) {
    return { width: buf.readUInt32BE(16), height: buf.readUInt32BE(20) };
  }
  // GIF: logical screen width/height, little-endian u16 at offsets 6/8.
  if (ascii(0, 3) === 'GIF' && (ascii(3, 6) === '87a' || ascii(3, 6) === '89a')) {
    return { width: buf.readUInt16LE(6), height: buf.readUInt16LE(8) };
  }
  // BMP: DIB header signed width/height at offsets 18/22 (height may be
  // negative for top-down bitmaps).
  if (ascii(0, 2) === 'BM' && buf.length >= 26) {
    return { width: Math.abs(buf.readInt32LE(18)), height: Math.abs(buf.readInt32LE(22)) };
  }
  // WebP: RIFF container with VP8 (lossy), VP8L (lossless) or VP8X (extended).
  if (ascii(0, 4) === 'RIFF' && ascii(8, 12) === 'WEBP') {
    const fourcc = ascii(12, 16);
    if (fourcc === 'VP8 ' && buf.length >= 30 &&
        buf[23] === 0x9d && buf[24] === 0x01 && buf[25] === 0x2a) {
      return { width: buf.readUInt16LE(26) & 0x3fff, height: buf.readUInt16LE(28) & 0x3fff };
    }
    if (fourcc === 'VP8L' && buf.length >= 25 && buf[20] === 0x2f) {
      const bits = buf.readUInt32LE(21);
      return { width: (bits & 0x3fff) + 1, height: ((bits >> 14) & 0x3fff) + 1 };
    }
    if (fourcc === 'VP8X' && buf.length >= 27) {
      return {
        width: 1 + buf[21] + (buf[22] << 8) + (buf[23] << 16),
        height: 1 + buf[24] + (buf[25] << 8) + (buf[26] << 16),
      };
    }
    return null;
  }
  // JPEG: walk the marker segments to the first start-of-frame header.
  if (buf[0] === 0xff && buf[1] === 0xd8) {
    let offset = 2;
    while (offset + 9 < buf.length) {
      if (buf[offset] !== 0xff) { offset += 1; continue; }
      const marker = buf[offset + 1];
      if (marker === 0xd8 || marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) {
        offset += 2; continue;
      }
      if (marker === 0xd9 || marker === 0xda) break;
      const length = buf.readUInt16BE(offset + 2);
      if (length < 2) break;
      // SOF0-SOF3, SOF5-SOF7, SOF9-SOF11, SOF13-SOF15 carry the geometry;
      // DHT (0xc4), JPG (0xc8) and DAC (0xcc) do not.
      if (marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc) {
        return { height: buf.readUInt16BE(offset + 5), width: buf.readUInt16BE(offset + 7) };
      }
      offset += 2 + length;
    }
    return null;
  }
  // AVIF/HEIF: best-effort scan for an ispe (image spatial properties) box.
  const ispe = buf.indexOf(Buffer.from('ispe'), 0);
  if (ispe > 0 && ispe + 16 <= buf.length) {
    return { width: buf.readUInt32BE(ispe + 8), height: buf.readUInt32BE(ispe + 12) };
  }
  return null;
}

function makeItem(meta, filename, absolute, root, extra = {}) {
  const ext = path.extname(filename).toLowerCase();
  const now = new Date().toISOString();
  const dims = VIDEO_EXT.has(ext) ? null : imageDimensions(absolute);
  return {
    id: crypto.randomUUID(),
    filename: path.basename(absolute),
    path: toStoredPath(root, absolute),
    mime: MIME[ext] || (VIDEO_EXT.has(ext) ? 'video/mp4' : 'image/jpeg'),
    kind: VIDEO_EXT.has(ext) ? 'video' : 'image',
    size: extra.size || 0,
    width: dims ? dims.width : 0,
    height: dims ? dims.height : 0,
    hash: extra.hash || '',
    sourcePath: extra.sourcePath || '',
    sourceUrl: extra.sourceUrl || '',
    sourceHandle: extra.sourceHandle || '',
    sourceAuthor: extra.sourceAuthor || '',
    sourceText: extra.sourceText || '',
    collectionIds: [],
    addedAt: now,
    ...normalizeMeta(meta),
    date: normalizeDate(extra.date) || normalizeDate(meta.date) || now,
  };
}

/* ------------------------------------------------------------------ */
/* Wiki entries                                                        */
/* ------------------------------------------------------------------ */

function wikiKey(value) {
  return String(value ?? '').trim().toLowerCase().replace(/^@/, '').replace(/\s+/g, '_');
}

function findWiki(name) {
  const key = wikiKey(name);
  if (!key) return null;
  return wiki.find((entry) => wikiKey(entry.name) === key ||
    (entry.aliases || []).some((alias) => wikiKey(alias) === key)) || null;
}

function wikiItemCount(entry) {
  const names = new Set([entry.name, ...(entry.aliases || [])].map(wikiKey).filter(Boolean));
  return items.filter((item) => [item.artist, item.fandom, ...(item.tags || [])]
    .some((value) => names.has(wikiKey(value)))).length;
}

function wikiWithCounts() {
  return wiki.map((entry) => ({ ...entry, total: wikiItemCount(entry) }));
}

function ensureWiki(name, type, extra = {}) {
  const canonical = String(name ?? '').trim().slice(0, 120);
  if (!canonical || ['unknown', 'unsorted'].includes(canonical.toLowerCase())) return false;
  if (findWiki(canonical)) return false;
  const entry = {
    id: crypto.randomUUID(),
    name: canonical,
    type: WIKI_TYPES.has(type) ? type : 'general',
    aliases: [], links: [], implications: [], notes: '', auto: true,
    image: '', imageSource: '', avatarUrl: '',
    createdAt: new Date().toISOString(), updatedAt: new Date().toISOString(),
  };
  for (const alias of extra.aliases || []) {
    const value = String(alias ?? '').trim().replace(/^@/, '').slice(0, 80);
    if (value && wikiKey(value) !== wikiKey(canonical) &&
        !(entry.aliases || []).some((a) => wikiKey(a) === wikiKey(value))) entry.aliases.push(value);
  }
  for (const link of extra.links || []) {
    const url = String(link?.url ?? '').trim().slice(0, 500);
    if (/^https?:\/\//i.test(url)) {
      entry.links.push({ url, label: String(link.label ?? '').trim().slice(0, 80) });
    }
  }
  if (entry.type === 'artist' && extra.avatarUrl) entry.avatarUrl = String(extra.avatarUrl).slice(0, 500);
  wiki.push(entry);
  return true;
}

function ensureWikiForItem(meta, extra = {}) {
  const affected = [];
  const touch = (name, type, options) => {
    if (!name) return;
    ensureWiki(name, type, options);
    const entry = findWiki(name);
    if (entry) affected.push(entry);
  };
  touch(meta.artist, 'artist', {
    aliases: [extra.sourceHandle, extra.sourceAuthor].filter(Boolean),
    avatarUrl: extra.avatarUrl,
    links: extra.sourceUrl ? [{ url: extra.sourceUrl, label: extra.sourceHandle ? `@${extra.sourceHandle}` : 'Source' }] : [],
  });
  touch(meta.fandom, 'copyright');
  for (const tag of meta.tags || []) {
    const override = (config.tagCategories || {})[tag];
    const type = override && WIKI_TYPES.has(override) ? override
      : tag.toLowerCase() === String(meta.artist || '').toLowerCase() ? 'artist'
      : tag.toLowerCase() === String(meta.fandom || '').toLowerCase() ? 'copyright'
      : 'general';
    touch(tag, type);
  }
  return affected;
}

function renameWikiReferences(oldName, newName) {
  const oldKey = wikiKey(oldName);
  if (!oldKey || oldKey === wikiKey(newName)) return;
  for (const item of items) {
    if (wikiKey(item.artist) === oldKey) item.artist = newName;
    if (wikiKey(item.fandom) === oldKey) item.fandom = newName;
    if (item.tags) item.tags = item.tags.map((tag) => wikiKey(tag) === oldKey ? newName : tag);
  }
  for (const [tag, category] of Object.entries(config.tagCategories || {})) {
    if (wikiKey(tag) === oldKey) {
      delete config.tagCategories[tag];
      config.tagCategories[newName] = category;
      configDirty = true;
    }
  }
  for (const entry of wiki) {
    if (entry.implications) {
      entry.implications = entry.implications.map((tag) => wikiKey(tag) === oldKey ? newName : tag);
    }
  }
}

function wikiRelatedItems(entry) {
  const names = new Set([entry.name, ...(entry.aliases || [])].map(wikiKey).filter(Boolean));
  return items.filter((item) => [item.artist, item.fandom, ...(item.tags || [])]
    .some((value) => names.has(wikiKey(value))));
}

function pickWikiArtwork(entry) {
  return wikiRelatedItems(entry)
    .filter((item) => item.kind === 'image' && item.path)
    .sort((a, b) => String(b.date || b.addedAt || '').localeCompare(String(a.date || a.addedAt || '')))[0] || null;
}

/* Wiki images are cached beside the metadata, independent of the archive root. */
function wikiImageFile(entry) {
  if (!entry || !entry.image) return null;
  const name = path.basename(entry.image);
  return /^[A-Za-z0-9_-]+\.[A-Za-z0-9]+$/.test(name) ? path.join(WIKI_IMAGE_DIR, name) : null;
}

function imageExtFrom(url, mime) {
  const byMime = {
    'image/jpeg': '.jpg', 'image/png': '.png', 'image/gif': '.gif',
    'image/webp': '.webp', 'image/avif': '.avif', 'image/bmp': '.bmp',
  };
  if (mime && byMime[mime]) return byMime[mime];
  try {
    const ext = path.extname(new URL(url).pathname).toLowerCase();
    if (['.jpg', '.jpeg', '.png', '.gif', '.webp', '.avif', '.bmp'].includes(ext)) {
      return ext === '.jpeg' ? '.jpg' : ext;
    }
  } catch { /* fall through */ }
  return '.jpg';
}

async function writeWikiImage(entry, buffer, url, mime, source) {
  if (!buffer || !buffer.length) throw new Error('The image is empty');
  const old = wikiImageFile(entry);
  const file = path.join(WIKI_IMAGE_DIR, `${entry.id}${imageExtFrom(url, mime)}`);
  await fsp.writeFile(file, buffer);
  entry.image = path.basename(file);
  entry.imageSource = source;
  entry.updatedAt = new Date().toISOString();
  if (old && old !== file) await fsp.unlink(old).catch(() => {});
  return entry;
}

async function wikiImageFromUrl(entry, rawUrl, source = 'url') {
  const url = assertPublicUrl(rawUrl);
  const remote = await fetchRemote(url, true);
  if (!String(remote.mime || '').startsWith('image/')) throw new Error('That link does not point to an image');
  return writeWikiImage(entry, remote.buffer, url.toString(), remote.mime, source);
}

async function wikiImageFromDataUrl(entry, dataUrl) {
  const match = String(dataUrl || '').match(/^data:(image\/[A-Za-z0-9.+-]+);base64,(.+)$/i);
  if (!match) throw new Error('Choose an image file');
  const buffer = Buffer.from(match[2], 'base64');
  return writeWikiImage(entry, buffer, '', match[1], 'manual');
}

async function wikiImageFromItem(entry, item) {
  if (!item || !item.path || item.kind !== 'image') throw new Error('No usable artwork found for this page');
  const buffer = await fsp.readFile(fromStoredPath(resolveArchiveRoot(), item.path));
  return writeWikiImage(entry, buffer, item.path, '', 'artwork');
}

/* Twitter serves small avatars with a size suffix; strip it for the original. */
function profileImageUrl(raw) {
  const value = String(raw || '');
  try {
    const url = new URL(value);
    if (url.hostname === 'pbs.twimg.com') {
      url.pathname = url.pathname.replace(/_(?:normal|bigger|mini|[0-9]+x[0-9]+)(?=\.[A-Za-z0-9]+$)/i, '');
    }
    return url.toString();
  } catch { return value; }
}

async function autoFillWikiImages(entries, extra = {}) {
  let filled = 0;
  for (const entry of entries || []) {
    if (entry.image) continue;
    let ok = false;
    if (entry.type === 'artist' && extra.avatarUrl) {
      ok = await wikiImageFromUrl(entry, profileImageUrl(extra.avatarUrl), 'avatar')
        .then(() => true).catch(() => false);
    }
    if (!ok) {
      const artwork = pickWikiArtwork(entry);
      if (artwork) ok = await wikiImageFromItem(entry, artwork).then(() => true).catch(() => false);
    }
    if (ok) filled += 1;
  }
  return filled;
}

async function refreshWikiAvatar(entry, avatarUrl = '') {
  let url = profileImageUrl(avatarUrl || entry.avatarUrl || '');
  if (!url) {
    for (const link of entry.links || []) {
      try {
        const parsed = assertPublicUrl(link.url);
        if (!parseTweetUrl(parsed)) continue;
        const info = await resolveLink(parsed);
        if (info.avatarUrl) {
          entry.avatarUrl = info.avatarUrl;
          url = profileImageUrl(info.avatarUrl);
          break;
        }
      } catch { /* try the next link */ }
    }
  }
  if (!url) throw new Error('No Twitter/X source link with an avatar was found for this artist');
  await wikiImageFromUrl(entry, url, 'avatar');
  return entry;
}

function clearWikiImage(entry) {
  const old = wikiImageFile(entry);
  if (old) fsp.unlink(old).catch(() => {});
  entry.image = '';
  entry.imageSource = '';
  return entry;
}

function applyWikiFields(entry, body) {
  const aliasInput = Array.isArray(body.aliases) ? body.aliases : String(body.aliases || '').split(/[\n,]/);
  entry.aliases = [...new Set(aliasInput.map((a) => String(a || '').trim().replace(/^@/, '').slice(0, 80))
    .filter(Boolean))].filter((a) => wikiKey(a) !== wikiKey(entry.name)).slice(0, 30);
  const impInput = Array.isArray(body.implications) ? body.implications : String(body.implications || '').split(/[\n,]/);
  entry.implications = [...new Set(impInput.map((t) => String(t || '').trim().slice(0, 80))
    .filter(Boolean))].filter((t) => wikiKey(t) !== wikiKey(entry.name)).slice(0, 30);
  const linkInput = Array.isArray(body.links) ? body.links : String(body.links || '').split('\n');
  entry.links = linkInput.map((line) => {
    if (line && typeof line === 'object') return { url: String(line.url || '').trim(), label: String(line.label || '').trim() };
    const [url, ...rest] = String(line || '').split('|');
    return { url: url.trim(), label: rest.join('|').trim() };
  }).filter((link) => /^https?:\/\//i.test(link.url)).slice(0, 20)
    .map((link) => ({ url: link.url.slice(0, 500), label: link.label.slice(0, 80) }));
  if (body.notes !== undefined) entry.notes = String(body.notes || '').slice(0, 8000);
}

/* ------------------------------------------------------------------ */
/* Tags & search                                                       */
/* ------------------------------------------------------------------ */

function categoryContext() {
  const override = config.tagCategories || {};
  const lowerOverride = {};
  for (const [tag, category] of Object.entries(override)) lowerOverride[wikiKey(tag)] = category;
  const artistSet = new Set();
  const copyrightSet = new Set();
  for (const item of items) {
    if (item.artist) artistSet.add(wikiKey(item.artist));
    if (item.fandom) copyrightSet.add(wikiKey(item.fandom));
  }
  for (const entry of wiki) {
    const names = [entry.name, ...(entry.aliases || [])].map(wikiKey);
    if (entry.type === 'artist') names.forEach((name) => artistSet.add(name));
    if (entry.type === 'copyright') names.forEach((name) => copyrightSet.add(name));
  }
  return { lowerOverride, artistSet, copyrightSet };
}

function tagCategory(tag, ctx) {
  const key = wikiKey(tag);
  if (ctx.lowerOverride[key] && CATEGORIES.has(ctx.lowerOverride[key])) return ctx.lowerOverride[key];
  const entry = findWiki(tag);
  if (entry && WIKI_TYPES.has(entry.type)) return entry.type;
  if (ctx.artistSet.has(key)) return 'artist';
  if (ctx.copyrightSet.has(key)) return 'copyright';
  return 'general';
}

function searchNames(value) {
  const entry = findWiki(value);
  return entry ? [wikiKey(entry.name), ...(entry.aliases || []).map(wikiKey)]
    : [wikiKey(value)].filter(Boolean);
}

function tokenizeSearch(input) {
  const result = [];
  let i = 0;
  const text = String(input || '');
  while (i < text.length) {
    while (i < text.length && /\s/.test(text[i])) i += 1;
    if (i >= text.length) break;
    let neg = false;
    if (text[i] === '-') { neg = true; i += 1; }
    let value = '';
    if (text[i] === '"') {
      i += 1;
      while (i < text.length && text[i] !== '"') value += text[i++];
      i += 1;
    } else {
      while (i < text.length && !/\s/.test(text[i])) value += text[i++];
    }
    const colon = value.indexOf(':');
    if (colon > 0) result.push({ neg, key: value.slice(0, colon).toLowerCase(), value: value.slice(colon + 1).toLowerCase() });
    else result.push({ neg, key: 'text', value: value.toLowerCase() });
  }
  return result;
}

/* Search-token predicates for date ranges and file sizes. Dates accept
   YYYY-MM-DD, YYYY/MM/DD or YYYYMMDD; sizes accept optional >, >=, <=, <
   or = operators with kb/mb/gb/tb suffixes (1024-based) or a plain byte
   count — a bare number means "at least that big". */
function normalizeSearchDate(value) {
  const m = String(value || '').trim().match(/^(\d{4})[-/.]?(\d{1,2})[-/.]?(\d{1,2})$/);
  if (!m) return null;
  const year = Number(m[1]);
  const month = Number(m[2]);
  const day = Number(m[3]);
  const date = new Date(Date.UTC(year, month - 1, day));
  if (date.getUTCFullYear() !== year || date.getUTCMonth() !== month - 1 || date.getUTCDate() !== day) return null;
  return `${String(year).padStart(4, '0')}-${String(month).padStart(2, '0')}-${String(day).padStart(2, '0')}`;
}

function parseSizePredicate(value) {
  const m = String(value || '').trim().match(/^(>=|<=|=|>|<)?\s*([0-9]+(?:\.[0-9]+)?)\s*(kb|mb|gb|tb)?$/i);
  if (!m) return null;
  const mult = { b: 1, kb: 1024, mb: 1024 ** 2, gb: 1024 ** 3, tb: 1024 ** 4 }[(m[3] || 'b').toLowerCase()];
  const bytes = Math.round(Number(m[2]) * mult);
  if (!Number.isFinite(bytes) || bytes < 0) return null;
  return { op: m[1] || '>=', bytes };
}

function tokenMatches(item, token, ctx) {
  const value = token.value;
  if (!value) return true;
  const names = searchNames(value);
  const tags = (item.tags || []).map(wikiKey);
  const hasTag = tags.some((tag) => names.includes(tag));
  const inCategory = (category) => tags.some((tag) => names.includes(tag) && tagCategory(tag, ctx) === category);
  const fieldMatches = (field) => names.includes(wikiKey(field));
  const ratingAlias = { s: 'safe', safe: 'safe', q: 'suggestive', suggestive: 'suggestive', e: 'explicit', explicit: 'explicit' };

  let match;
  switch (token.key) {
    case 'artist': case 'artisttag':
      match = fieldMatches(item.artist) || inCategory('artist'); break;
    case 'copyright': case 'series': case 'fandom': case 'copy':
      match = fieldMatches(item.fandom) || inCategory('copyright'); break;
    case 'character': case 'char':
      match = inCategory('character'); break;
    case 'general': case 'tag': case 'tags':
      match = hasTag; break;
    case 'rating': case 'contentrating':
      match = item.contentRating === ratingAlias[value]; break;
    case 'fav': case 'favorite':
      match = Boolean(item.favorite) === ['yes', 'true', '1'].includes(value); break;
    case 'collection': case 'pool': {
      const id = value;
      const name = collections.find((c) => c.id === id)?.name?.toLowerCase() || '';
      match = (item.collectionIds || []).includes(id) || Boolean(name && name === value); break;
    }
    case 'source': case 'src': case 'handle':
      match = String(item.sourceUrl || '').toLowerCase().includes(value) ||
        String(item.sourceHandle || '').toLowerCase().includes(value) ||
        String(item.sourceAuthor || '').toLowerCase().includes(value); break;
    case 'type':
      match = item.kind === value || String(item.mime || '').includes(value); break;
    case 'after': case 'since': {
      const day = normalizeSearchDate(value);
      match = Boolean(day) && String(item.addedAt || '').slice(0, 10) >= day; break;
    }
    case 'before': case 'until': {
      const day = normalizeSearchDate(value);
      match = Boolean(day) && String(item.addedAt || '').slice(0, 10) <= day; break;
    }
    case 'size': case 'filesize': case 'bytes': {
      const pred = parseSizePredicate(value);
      if (!pred) { match = false; break; }
      const size = item.size || 0;
      match = pred.op === '>' ? size > pred.bytes
        : pred.op === '>=' ? size >= pred.bytes
        : pred.op === '<' ? size < pred.bytes
        : pred.op === '<=' ? size <= pred.bytes
        : size === pred.bytes;
      break;
    }
    default: {
      const haystack = [item.title, item.fandom, item.artist, item.note, item.filename,
        item.sourceUrl, item.sourceHandle, item.sourceText, ...(item.tags || [])]
        .join(' ').toLowerCase();
      match = haystack.includes(value);
    }
  }
  return token.neg ? !match : match;
}

function filterItems(query) {
  const tokens = tokenizeSearch(query.get('q') || '');
  const tag = query.get('tag') || '';
  const fandom = query.get('fandom') || '';
  const artist = query.get('artist') || '';
  const character = query.get('character') || '';
  const collection = query.get('collection') || '';
  const fav = query.get('fav') === '1';
  const minRating = Number(query.get('minRating') || 0);
  const kind = query.get('kind') || '';
  const contentRating = query.get('contentRating') || '';
  const ctx = categoryContext();

  let result = items.filter((item) => {
    if (fav && !item.favorite) return false;
    if (tag && !(item.tags || []).some((t) => searchNames(tag).includes(wikiKey(t)))) return false;
    if (fandom && !searchNames(fandom).includes(wikiKey(item.fandom))) return false;
    if (artist && !searchNames(artist).includes(wikiKey(item.artist))) return false;
    if (character && !(item.tags || []).some((t) => tagCategory(t, ctx) === 'character' && searchNames(character).includes(wikiKey(t)))) return false;
    if (collection && !(item.collectionIds || []).includes(collection)) return false;
    if (minRating && (item.rating || 0) < minRating) return false;
    if (kind && item.kind !== kind) return false;
    if (contentRating && item.contentRating !== contentRating) return false;
    if (tokens.length && !tokens.every((token) => tokenMatches(item, token, ctx))) return false;
    return true;
  });

  const sort = query.get('sort') || 'newest';
  result.sort((a, b) => {
    if (sort === 'oldest') return a.addedAt.localeCompare(b.addedAt);
    if (sort === 'title') return (a.title || a.filename).localeCompare(b.title || b.filename);
    if (sort === 'rating') return (b.rating || 0) - (a.rating || 0);
    if (sort === 'fandom') return (a.fandom || '').localeCompare(b.fandom || '') || a.addedAt.localeCompare(b.addedAt);
    if (sort === 'size') return (b.size || 0) - (a.size || 0);
    return b.addedAt.localeCompare(a.addedAt);
  });
  return result;
}

function statsFrom() {
  const ctx = categoryContext();
  const count = (key) => {
    const map = new Map();
    for (const item of items) map.set(item[key] || 'Untagged', (map.get(item[key] || 'Untagged') || 0) + 1);
    return [...map.entries()].map(([name, total]) => ({ name, total }))
      .sort((a, b) => b.total - a.total || a.name.localeCompare(b.name));
  };
  const tagMap = new Map();
  for (const item of items) {
    for (const tag of item.tags || []) {
      const entry = tagMap.get(tag) || { name: tag, total: 0, category: tagCategory(tag, ctx) };
      entry.total += 1;
      tagMap.set(tag, entry);
    }
  }
  const tags = [...tagMap.values()].sort((a, b) => b.total - a.total || a.name.localeCompare(b.name));
  const byCategory = (category) => tags.filter((t) => t.category === category);
  const collectionTotals = collections.map((c) => ({
    ...c, total: items.filter((i) => (i.collectionIds || []).includes(c.id)).length,
  }));
  return {
    total: items.length,
    favorites: items.filter((i) => i.favorite).length,
    videos: items.filter((i) => i.kind === 'video').length,
    contentRatings: {
      safe: items.filter((i) => i.contentRating === 'safe').length,
      suggestive: items.filter((i) => i.contentRating === 'suggestive').length,
      explicit: items.filter((i) => i.contentRating === 'explicit').length,
    },
    fandoms: count('fandom'),
    artists: count('artist'),
    tags,
    artistTags: byCategory('artist'),
    copyrightTags: byCategory('copyright'),
    characterTags: byCategory('character'),
    generalTags: byCategory('general'),
    collections: collectionTotals,
  };
}

async function scanMediaFolder(dir, recursive, depth = 0, out = []) {
  if (depth > 10) return out;
  const entries = await fsp.readdir(dir, { withFileTypes: true });
  for (const entry of entries) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) { if (recursive) await scanMediaFolder(full, recursive, depth + 1, out); }
    else if (MEDIA_EXT.has(path.extname(entry.name).toLowerCase())) out.push(full);
  }
  return out;
}

function isDuplicate(buffer) {
  const hash = crypto.createHash('sha256').update(buffer).digest('hex');
  return { hash, duplicate: config.duplicateHandling === 'skip' && items.some((i) => i.hash === hash) };
}

/* ------------------------------------------------------------------ */
/* Remote links (Twitter/X and direct image URLs)                      */
/* ------------------------------------------------------------------ */

const REMOTE_UA = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36 ArtArchive/1.0';
const REMOTE_TIMEOUT_MS = 25000;
const MAX_REMOTE_BYTES = 120 * 1024 * 1024;
const EXT_BY_MIME = {
  'image/jpeg': '.jpg', 'image/png': '.png', 'image/gif': '.gif', 'image/webp': '.webp',
  'image/avif': '.avif', 'image/bmp': '.bmp', 'video/mp4': '.mp4', 'video/webm': '.webm',
  'video/quicktime': '.mov', 'video/x-matroska': '.mkv',
};

function assertPublicUrl(raw) {
  let url;
  try { url = new URL(String(raw).trim()); }
  catch { throw new Error('That does not look like a valid URL'); }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') throw new Error('Only http and https links are supported');
  const host = url.hostname.toLowerCase();
  if (host === 'localhost' || host === '::1' || host.endsWith('.localhost') || host.endsWith('.local') ||
      /^127\./.test(host) || /^10\./.test(host) || /^192\.168\./.test(host) ||
      /^169\.254\./.test(host) || /^172\.(1[6-9]|2\d|3[01])\./.test(host)) {
    throw new Error('Local and private addresses are not allowed');
  }
  return url;
}

function decodeEntities(text) {
  return String(text || '')
    .replace(/&amp;/gi, '&').replace(/&quot;/gi, '"').replace(/&#39;|&apos;/gi, "'")
    .replace(/&lt;/gi, '<').replace(/&gt;/gi, '>')
    .replace(/&#(\d+);/g, (_, n) => String.fromCodePoint(Number(n)));
}

function htmlMeta(html, keys) {
  for (const key of keys) {
    const escaped = key.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const a = html.match(new RegExp(`<meta[^>]+(?:property|name)=["']${escaped}["'][^>]+content=["']([^"']*)["']`, 'i'));
    const b = html.match(new RegExp(`<meta[^>]+content=["']([^"']*)["'][^>]+(?:property|name)=["']${escaped}["']`, 'i'));
    const hit = a || b;
    if (hit && hit[1]) return decodeEntities(hit[1]).trim();
  }
  return '';
}

function mediaUrlFor(image) {
  try {
    const u = new URL(image.url);
    if (u.hostname === 'pbs.twimg.com' && u.searchParams.has('name')) u.searchParams.set('name', 'orig');
    return u.toString();
  } catch { return String(image.url); }
}

function parseTweetUrl(url) {
  const host = url.hostname.toLowerCase().replace(/^www\./, '');
  const status = url.pathname.match(/^\/([^/]+)\/status(?:es)?\/(\d+)/i);
  if (status && /(^|\.)(twitter|x|fxtwitter|fixupx|vxtwitter|fixvx)\.com$/i.test(host)) {
    const handle = decodeURIComponent(status[1]).replace(/^@/, '');
    return { platform: 'twitter', handle, id: status[2], canonical: `https://x.com/${handle}/status/${status[2]}` };
  }
  const short = url.pathname.match(/^\/i\/(?:web|status)\/(\d+)/i);
  if (short) return { platform: 'twitter', handle: '', id: short[1], canonical: `https://x.com/i/web/status/${short[1]}` };
  return null;
}

async function fetchRemote(url, asBuffer = false) {
  const res = await fetch(url, {
    headers: {
      'User-Agent': REMOTE_UA,
      'Accept': 'text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8',
    },
    signal: AbortSignal.timeout(REMOTE_TIMEOUT_MS),
    redirect: 'follow',
  });
  if (!res.ok) throw new Error(`Remote site returned HTTP ${res.status}`);
  if (!asBuffer) return await res.text();
  const declared = Number(res.headers.get('content-length') || 0);
  if (declared > MAX_REMOTE_BYTES) throw new Error('Remote file is too large');
  const buffer = Buffer.from(await res.arrayBuffer());
  if (!buffer.length) throw new Error('Remote file is empty');
  if (buffer.length > MAX_REMOTE_BYTES) throw new Error('Remote file is too large');
  return { buffer, mime: (res.headers.get('content-type') || '').split(';')[0].trim().toLowerCase() };
}

async function scrapePage(url) {
  const html = await fetchRemote(url.toString());
  const image = htmlMeta(html, ['og:image', 'twitter:image', 'twitter:image:src']);
  const title = htmlMeta(html, ['og:title', 'twitter:title', 'title']);
  const creator = htmlMeta(html, ['twitter:creator', 'article:author']).replace(/^@/, '');
  const description = htmlMeta(html, ['og:description', 'twitter:description', 'description']);
  const images = [];
  if (image && !image.includes('/profile_images/')) images.push({ url: mediaUrlFor({ url: image }), kind: 'image', thumb: image });
  return {
    platform: 'web', sourceUrl: url.toString(), handle: creator, authorName: '',
    text: description || title || '', postedAt: '', images,
  };
}

async function resolveLink(raw) {
  const url = assertPublicUrl(raw);
  const tweet = parseTweetUrl(url);

  if (tweet) {
    const apiUrl = `https://api.fxtwitter.com/${encodeURIComponent(tweet.handle || 'i')}/status/${tweet.id}`;
    let payload = null;
    try {
      const json = JSON.parse(await fetchRemote(apiUrl));
      if (json.code === 200 && json.tweet) payload = json.tweet;
    } catch { /* fall back to reading the page itself */ }

    if (payload) {
      const media = payload.media || {};
      const images = [...(media.photos || []), ...(media.all || [])]
        .filter((m) => m && m.url && (m.type === 'photo' || m.type === 'gif'))
        .map((m) => ({
          url: mediaUrlFor(m), kind: 'image', thumb: m.url,
          width: m.width, height: m.height, alt: m.altText || '',
        }));
      const videos = (media.videos || []).filter((v) => v && v.url).map((v) => {
        const formats = v.formats || [];
        const best = formats.find((f) => f.container === 'mp4' && f.url) || formats[0];
        return {
          url: (best && best.url) || v.url, kind: 'video', thumb: v.thumbnail_url || '',
          width: v.width, height: v.height, alt: '',
        };
      });
      const seen = new Set();
      const all = [];
      for (const entry of [...images, ...videos]) {
        if (seen.has(entry.url)) continue;
        seen.add(entry.url);
        all.push(entry);
      }
      return {
        platform: 'twitter', sourceUrl: tweet.canonical,
        handle: payload.author?.screen_name || tweet.handle || '',
        authorName: payload.author?.name || '',
        text: String(payload.text || ''), postedAt: payload.created_at || '',
        images: all, resolver: 'fxtwitter',
      };
    }
    try {
      const scraped = await scrapePage(new URL(tweet.canonical));
      return { ...scraped, platform: 'twitter', sourceUrl: tweet.canonical, resolver: 'page' };
    } catch (error) {
      throw new Error(`Could not load that post. ${error.message}`);
    }
  }

  if (/\.(png|jpe?g|gif|webp|bmp|avif)(?:[?#]|$)/i.test(url.pathname + url.search)) {
    return {
      platform: 'image', sourceUrl: url.toString(), handle: '', authorName: '',
      text: '', postedAt: '', images: [{ url: url.toString(), kind: 'image' }], resolver: 'direct',
    };
  }
  const scraped = await scrapePage(url);
  return { ...scraped, resolver: 'page' };
}

function fileNameForRemote(image) {
  let name = image.kind === 'video' ? 'video' : 'image';
  try {
    const u = new URL(image.url);
    const last = decodeURIComponent(u.pathname.split('/').filter(Boolean).pop() || '');
    if (last) name = last;
    const format = u.searchParams.get('format');
    if (format && !path.extname(name)) name += `.${format.toLowerCase().replace(/[^a-z0-9]/gi, '')}`;
  } catch { /* keep fallback name */ }
  if (!path.extname(name)) name += EXT_BY_MIME[image.mime || ''] || (image.kind === 'video' ? '.mp4' : '.jpg');
  if (name.length > 80) name = name.slice(-80);
  return safeSegment(name, image.kind === 'video' ? 'video.mp4' : 'image.jpg');
}

/* ------------------------------------------------------------------ */
/* Static files & media                                                */
/* ------------------------------------------------------------------ */

function serveStatic(req, res, pathname) {
  const rel = pathname === '/' ? 'index.html' : pathname.replace(/^\/+/, '');
  let full;
  try { full = path.resolve(PUBLIC_DIR, decodeURIComponent(rel)); }
  catch { return sendJson(res, 400, { error: 'Bad path' }); }
  if (!full.startsWith(PUBLIC_DIR + path.sep) && full !== PUBLIC_DIR) return sendJson(res, 403, { error: 'Forbidden' });
  fs.stat(full, (err, stat) => {
    if (err || !stat.isFile()) return sendJson(res, 404, { error: 'Not found' });
    res.writeHead(200, {
      'Content-Type': MIME[path.extname(full).toLowerCase()] || 'application/octet-stream',
      'Content-Length': stat.size, 'Cache-Control': 'no-cache',
    });
    if (req.method === 'HEAD') return res.end();
    fs.createReadStream(full).pipe(res);
  });
}

function serveMedia(req, res, pathname) {
  let rel;
  try { rel = decodeURIComponent(pathname.slice('/media/'.length)); }
  catch { return sendJson(res, 400, { error: 'Bad path' }); }
  let full;
  try { full = fromStoredPath(resolveArchiveRoot(), rel); }
  catch { return sendJson(res, 403, { error: 'Forbidden' }); }
  fs.stat(full, (err, stat) => {
    if (err || !stat.isFile()) return sendJson(res, 404, { error: 'Not found' });
    const type = MIME[path.extname(full).toLowerCase()] || 'application/octet-stream';
    const range = req.headers.range;
    if (range && /^bytes=\d*-\d*$/.test(range)) {
      const [rawStart, rawEnd] = range.replace('bytes=', '').split('-');
      let start = rawStart ? parseInt(rawStart, 10) : 0;
      let end = rawEnd ? parseInt(rawEnd, 10) : stat.size - 1;
      if (start > end || start >= stat.size) { res.writeHead(416, { 'Content-Range': `bytes */${stat.size}` }); return res.end(); }
      end = Math.min(end, stat.size - 1);
      res.writeHead(206, {
        'Content-Type': type, 'Content-Length': end - start + 1,
        'Content-Range': `bytes ${start}-${end}/${stat.size}`, 'Accept-Ranges': 'bytes', 'Cache-Control': 'no-cache',
      });
      if (req.method === 'HEAD') return res.end();
      return fs.createReadStream(full, { start, end }).pipe(res);
    }
    res.writeHead(200, { 'Content-Type': type, 'Content-Length': stat.size, 'Accept-Ranges': 'bytes', 'Cache-Control': 'no-cache' });
    if (req.method === 'HEAD') return res.end();
    fs.createReadStream(full).pipe(res);
  });
}

/* ------------------------------------------------------------------ */
/* Thumbnails                                                          */
/* ------------------------------------------------------------------ */

/* Formats GDI+ can decode (PowerShell helper scripts/make-thumbs.ps1).
   WebP/AVIF and anything else get no thumbnail; the UI falls back to the
   original file. Videos get thumbnails from ffmpeg instead (below) when
   that optional binary is available. */
const THUMB_SUPPORTED_EXT = new Set(['.jpg', '.jpeg', '.png', '.gif', '.bmp', '.tif', '.tiff']);
const thumbKnownBad = new Set();
const thumbGenerating = new Set();

/* ffmpeg is an optional external binary (never an npm dependency). It is
   probed once at startup; without it videos keep the placeholder icon and
   nothing else changes. Detection uses stdio 'ignore' (no pipes) like
   detectDownloader, so it works in locked-down shells. */
let ffmpegAvailable = false;

function detectFfmpeg() {
  return new Promise((resolve) => {
    let done = false;
    let timer = null;
    const settle = (result) => {
      if (done) return;
      done = true;
      if (timer) clearTimeout(timer);
      resolve(result);
    };
    let child;
    try {
      child = spawn('ffmpeg', ['-version'], { stdio: 'ignore', windowsHide: true });
    } catch { return settle(false); }
    timer = setTimeout(() => { try { child.kill(); } catch { /* ignore */ } settle(false); }, 5000);
    child.on('error', () => settle(false));
    child.on('close', (code) => settle(code === 0));
  });
}

/* Run ffmpeg to write a single frame to dst; resolve true only on a clean
   exit. stderr is ignored — a failed frame just means no thumbnail. */
function runFfmpegFrame(args) {
  return new Promise((resolve) => {
    let child;
    try {
      child = spawn('ffmpeg', ['-hide_banner', '-loglevel', 'error', ...args],
        { stdio: 'ignore', windowsHide: true });
    } catch { return resolve(false); }
    child.on('error', () => resolve(false));
    child.on('close', (code) => resolve(code === 0));
  });
}

/* Extract one frame ~1s into a video. Clips shorter than the seek target
   produce no frame, so retry from 0; a missing output file counts as
   failure. Never throws — callers get a boolean. */
async function extractVideoThumb(src, dst) {
  const frameArgs = ['-frames:v', '1', '-q:v', '2', '-y', dst];
  for (const seek of ['1', '0']) {
    if (await runFfmpegFrame(['-ss', seek, '-i', src, ...frameArgs])
      && fs.existsSync(dst)) return true;
  }
  await fsp.unlink(dst).catch(() => {}); // drop any partial output
  return false;
}

/* True when a thumbnail can be generated for this item right now. */
function thumbSupported(item) {
  const ext = path.extname(item.filename).toLowerCase();
  if (item.kind === 'video') return ffmpegAvailable && VIDEO_EXT.has(ext);
  return item.kind === 'image' && THUMB_SUPPORTED_EXT.has(ext);
}

function thumbPathFor(id) {
  return path.join(THUMB_DIR, `${id}.jpg`);
}

function spawnThumbBatch(pairs) {
  return new Promise((resolve) => {
    if (!pairs.length || !fs.existsSync(THUMB_SCRIPT)) return resolve();
    let child;
    try {
      child = spawn('powershell.exe', [
        '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', THUMB_SCRIPT,
        ...pairs.flatMap((pair) => [pair.src, pair.dst]),
      ], { stdio: 'ignore', windowsHide: true });
    } catch { return resolve(); }
    child.on('error', () => resolve());
    child.on('close', () => resolve());
  });
}

/* Generate thumbnails for freshly imported items in the background so
   imports stay fast. Until a thumbnail exists, GET /thumb/<id> answers 404
   and the UI falls back to the original file. Videos are decoded one at a
   time (ffmpeg is CPU-heavy); one bad file never stops the loop. */
function queueThumbs(newItems) {
  const pending = newItems.filter((item) => thumbSupported(item)
    && !fs.existsSync(thumbPathFor(item.id)));
  if (!pending.length) return;
  const CHUNK = 12;
  (async () => {
    const root = resolveArchiveRoot();
    const images = pending.filter((item) => item.kind === 'image');
    for (let i = 0; i < images.length; i += CHUNK) {
      const chunk = images.slice(i, i + CHUNK);
      await spawnThumbBatch(chunk.map((item) => ({
        src: fromStoredPath(root, item.path),
        dst: thumbPathFor(item.id),
      })));
    }
    for (const item of pending) {
      if (item.kind !== 'video') continue;
      try {
        await extractVideoThumb(fromStoredPath(root, item.path), thumbPathFor(item.id));
      } catch { /* per-file failure: leave it without a thumbnail */ }
    }
  })().catch(() => {});
}

async function serveThumb(req, res, id) {
  const item = items.find((i) => i.id === id);
  if (!item || (item.kind !== 'image' && item.kind !== 'video')) {
    return sendJson(res, 404, { error: 'Not found' });
  }
  const thumb = thumbPathFor(id);
  if (!fs.existsSync(thumb)) {
    /* No ffmpeg means no video thumbnail — answer 404 without spawning
       anything (and without logging, so requests stay quiet). */
    if (!thumbSupported(item) || thumbKnownBad.has(id)) {
      return sendJson(res, 404, { error: 'No thumbnail' });
    }
    if (!thumbGenerating.has(id)) {
      let src;
      try { src = fromStoredPath(resolveArchiveRoot(), item.path); }
      catch { return sendJson(res, 404, { error: 'Not found' }); }
      thumbGenerating.add(id);
      try {
        if (item.kind === 'video') await extractVideoThumb(src, thumb);
        else await spawnThumbBatch([{ src, dst: thumb }]);
      } finally { thumbGenerating.delete(id); }
    }
    if (!fs.existsSync(thumb)) {
      thumbKnownBad.add(id);
      return sendJson(res, 404, { error: 'No thumbnail' });
    }
  }
  const stat = await fsp.stat(thumb).catch(() => null);
  if (!stat || !stat.isFile()) return sendJson(res, 404, { error: 'Not found' });
  res.writeHead(200, {
    'Content-Type': 'image/jpeg', 'Content-Length': stat.size,
    'Cache-Control': 'no-cache',
  });
  if (req.method === 'HEAD') return res.end();
  fs.createReadStream(thumb).pipe(res);
}

/* ------------------------------------------------------------------ */
/* Perceptual near-duplicates (dHash fingerprints)                     */
/* ------------------------------------------------------------------ */

/* Exact SHA-256 hashes (item.hash) only catch byte-identical files. To also
   find re-encodes, resizes and small crops we compute a 64-bit dHash per
   image with scripts/make-phash.ps1 (same zero-dependency .NET path as the
   thumbnail script) and compare hashes by Hamming distance. Images within
   NEAR_DUP_MAX_DISTANCE bits are reported as a "near duplicate" group. */
const NEAR_DUP_MAX_DISTANCE = 8;
const PHASH_RE = /^[0-9a-f]{16}$/;
let phashBusy = false;

function phashPathFor(id) {
  return path.join(PHASH_DIR, `${id}.hash`);
}

function spawnPhashBatch(pairs) {
  return new Promise((resolve) => {
    if (!pairs.length || !fs.existsSync(PHASH_SCRIPT)) return resolve();
    let child;
    try {
      child = spawn('powershell.exe', [
        '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', PHASH_SCRIPT,
        ...pairs.flatMap((pair) => [pair.src, pair.dst]),
      ], { stdio: 'ignore', windowsHide: true });
    } catch { return resolve(); }
    child.on('error', () => resolve());
    child.on('close', () => resolve());
  });
}

function phashSupported(item) {
  return item.kind === 'image' && !item.phash
    && THUMB_SUPPORTED_EXT.has(path.extname(item.filename).toLowerCase());
}

/* Fingerprint freshly imported items in the background, same pattern as
   queueThumbs: the import response stays fast and results appear shortly. */
function queuePhashes(newItems) {
  const pending = newItems.filter(phashSupported);
  if (!pending.length) return;
  const CHUNK = 12;
  (async () => {
    const root = resolveArchiveRoot();
    let changed = false;
    for (let i = 0; i < pending.length; i += CHUNK) {
      const chunk = pending.slice(i, i + CHUNK);
      const jobs = [];
      for (const item of chunk) {
        try { jobs.push({ item, src: fromStoredPath(root, item.path) }); }
        catch { /* unreadable path — skip */ }
      }
      if (jobs.length) {
        await spawnPhashBatch(jobs.map((job) => ({ src: job.src, dst: phashPathFor(job.item.id) })));
      }
      for (const job of jobs) {
        const file = phashPathFor(job.item.id);
        const hex = (await fsp.readFile(file, 'utf8').catch(() => '')).trim().toLowerCase();
        try { await fsp.unlink(file); } catch { /* already gone */ }
        if (PHASH_RE.test(hex) && !job.item.phash) {
          job.item.phash = hex;
          changed = true;
        }
      }
    }
    if (changed) await saveData();
  })().catch(() => {});
}

/* Hamming distance between two 64-bit dHashes, via a byte popcount table. */
const PHASH_POPCOUNT = new Uint8Array(256);
for (let i = 1; i < 256; i += 1) PHASH_POPCOUNT[i] = (i & 1) + PHASH_POPCOUNT[i >> 1];

function phashBytes(hex) {
  const bytes = new Uint8Array(8);
  for (let i = 0; i < 8; i += 1) bytes[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return bytes;
}

function phashDistance(a, b) {
  let dist = 0;
  for (let i = 0; i < 8; i += 1) dist += PHASH_POPCOUNT[a[i] ^ b[i]];
  return dist;
}

function briefItem(item) {
  return {
    id: item.id, filename: item.filename, path: item.path, title: item.title,
    kind: item.kind, size: item.size, width: item.width || 0, height: item.height || 0,
    addedAt: item.addedAt,
  };
}

/* Which copy should be kept: biggest file first, then highest resolution,
   then the oldest copy (the original in a re-encode pair). */
function suggestKeep(list) {
  if (list.length === 1) return { id: list[0].id, reason: 'only copy' };
  const sorted = [...list].sort((a, b) => ((b.size || 0) - (a.size || 0))
    || ((b.width || 0) * (b.height || 0)) - ((a.width || 0) * (a.height || 0))
    || String(a.addedAt || '').localeCompare(String(b.addedAt || '')));
  const best = sorted[0];
  const runner = sorted[1];
  let reason = 'oldest copy';
  if ((best.size || 0) > (runner.size || 0)) reason = 'largest file';
  else if ((best.width || 0) * (best.height || 0) > (runner.width || 0) * (runner.height || 0)) reason = 'highest resolution';
  return { id: best.id, reason };
}

function findDuplicateGroups() {
  const byHash = new Map();
  const hashed = [];
  for (const item of items) {
    if (item.hash) {
      if (!byHash.has(item.hash)) byHash.set(item.hash, []);
      byHash.get(item.hash).push(item);
    }
    if (item.phash && PHASH_RE.test(item.phash)) hashed.push(item);
  }

  const exact = [];
  for (const list of byHash.values()) {
    if (list.length < 2) continue;
    const keep = suggestKeep(list);
    exact.push({ items: list.map(briefItem), keepId: keep.id, keepReason: keep.reason });
  }

  /* Union-find over pairwise near matches. Byte-identical pairs are skipped
     here — they already appear in the exact-duplicate groups. */
  const bytesList = hashed.map((item) => phashBytes(item.phash));
  const parent = hashed.map((_, i) => i);
  const findRoot = (i) => {
    while (parent[i] !== i) { parent[i] = parent[parent[i]]; i = parent[i]; }
    return i;
  };
  for (let i = 0; i < hashed.length; i += 1) {
    for (let j = i + 1; j < hashed.length; j += 1) {
      if (hashed[i].hash && hashed[i].hash === hashed[j].hash) continue;
      if (phashDistance(bytesList[i], bytesList[j]) <= NEAR_DUP_MAX_DISTANCE) {
        const ra = findRoot(i); const rb = findRoot(j);
        if (ra !== rb) parent[rb] = ra;
      }
    }
  }
  const components = new Map();
  for (let i = 0; i < hashed.length; i += 1) {
    const root = findRoot(i);
    if (!components.has(root)) components.set(root, []);
    components.get(root).push(hashed[i]);
  }
  const near = [];
  for (const list of components.values()) {
    if (list.length < 2) continue;
    const keep = suggestKeep(list);
    near.push({ items: list.map(briefItem), keepId: keep.id, keepReason: keep.reason });
  }

  const missing = items.filter(phashSupported).length;
  return { exact, near, missing };
}

/* Backfill fingerprints for everything not covered yet (e.g. items imported
   before this feature existed). Runs synchronously for the caller; the UI
   shows progress, and a second scan request gets a 409 while one is running. */
async function scanAllPhashes() {
  const pending = items.filter(phashSupported);
  const root = resolveArchiveRoot();
  const CHUNK = 12;
  let scanned = 0;
  let failed = 0;
  for (let i = 0; i < pending.length; i += CHUNK) {
    const chunk = pending.slice(i, i + CHUNK);
    const jobs = [];
    for (const item of chunk) {
      try { jobs.push({ item, src: fromStoredPath(root, item.path) }); }
      catch { failed += 1; }
    }
    if (jobs.length) {
      await spawnPhashBatch(jobs.map((job) => ({ src: job.src, dst: phashPathFor(job.item.id) })));
    }
    for (const job of jobs) {
      const file = phashPathFor(job.item.id);
      const hex = (await fsp.readFile(file, 'utf8').catch(() => '')).trim().toLowerCase();
      try { await fsp.unlink(file); } catch { /* already gone */ }
      if (PHASH_RE.test(hex)) { job.item.phash = hex; scanned += 1; }
      else failed += 1;
    }
  }
  if (scanned) await saveData();
  return { scanned, failed };
}

/* ------------------------------------------------------------------ */
/* External downloader bridge (optional tools)                        */
/* ------------------------------------------------------------------ */

/* URL downloads are handed to an external tool — gallery-dl for image
   galleries, yt-dlp for video sites — and whatever lands in the temp
   folder is ingested through the normal import pipeline. Both tools are
   optional; the app itself stays dependency-free. Detection and runs
   avoid stdout pipes entirely (a log file plus exit codes), so they also
   work in locked-down shells where pipes are refused. */

let downloaderBusy = false;

function detectDownloader(name) {
  return new Promise((resolve) => {
    let logPath = null;
    let fd = null;
    try {
      logPath = path.join(DOWNLOAD_DIR, `.detect-${crypto.randomBytes(4).toString('hex')}.log`);
      fs.mkdirSync(DOWNLOAD_DIR, { recursive: true });
      fd = fs.openSync(logPath, 'w');
    } catch { logPath = null; fd = null; }
    let done = false;
    let timer = null;
    const settle = (result) => {
      if (done) return;
      done = true;
      if (timer) clearTimeout(timer);
      if (fd !== null) { try { fs.closeSync(fd); } catch { /* ignore */ } }
      if (logPath) { try { fs.unlinkSync(logPath); } catch { /* ignore */ } }
      resolve(result);
    };
    let child;
    try {
      child = spawn(name, ['--version'], { stdio: ['ignore', fd ?? 'ignore', 'ignore'], windowsHide: true });
    } catch { return settle({ found: false }); }
    timer = setTimeout(() => { try { child.kill(); } catch { /* ignore */ } settle({ found: false }); }, 10000);
    child.on('error', () => settle({ found: false }));
    child.on('close', (code) => {
      if (code !== 0) return settle({ found: false });
      let version = '';
      if (logPath) {
        try {
          const text = fs.readFileSync(logPath, 'utf8');
          version = text.split('\n').map((line) => line.trim()).filter(Boolean)[0] || '';
        } catch { /* ignore */ }
      }
      settle(version ? { found: true, version: version.slice(0, 120) } : { found: true });
    });
  });
}

/* Run an external downloader with its output going to a log file; no
   stdout pipes are involved. Resolves with the exit code and the last
   lines of the log (the tail doubles as an error message). */
function runDownloader(command, args, cwd, logPath) {
  return new Promise((resolve) => {
    let fd = null;
    try { fd = fs.openSync(logPath, 'w'); } catch { fd = null; }
    let child;
    try {
      child = spawn(command, args, { cwd, stdio: ['ignore', fd ?? 'ignore', fd ?? 'ignore'], windowsHide: true });
    } catch (error) {
      if (fd !== null) { try { fs.closeSync(fd); } catch { /* ignore */ } }
      return resolve({ code: -1, tail: error.message });
    }
    let timedOut = false;
    const timer = setTimeout(() => { timedOut = true; try { child.kill(); } catch { /* ignore */ } }, 10 * 60 * 1000);
    child.on('error', () => {
      clearTimeout(timer);
      if (fd !== null) { try { fs.closeSync(fd); } catch { /* ignore */ } }
      resolve({ code: -1, tail: 'Could not start the downloader' });
    });
    child.on('close', (code) => {
      clearTimeout(timer);
      if (fd !== null) { try { fs.closeSync(fd); } catch { /* ignore */ } }
      let tail = '';
      if (!timedOut) {
        try {
          const lines = fs.readFileSync(logPath, 'utf8').split('\n').map((line) => line.trim()).filter(Boolean);
          tail = lines.slice(-3).join(' | ').slice(0, 400);
        } catch { /* ignore */ }
      }
      if (timedOut) tail = 'The download timed out after 10 minutes and was cancelled';
      resolve({ code: timedOut ? null : code, tail });
    });
  });
}

/* Recursively collect *.json sidecars a downloader wrote, keyed by the
   name they describe: foo.png.json -> "foo.png", foo.info.json -> "foo.info". */
async function collectSidecars(dir, out = new Map(), depth = 0) {
  if (depth > 6) return out;
  const entries = await fsp.readdir(dir, { withFileTypes: true }).catch(() => []);
  for (const entry of entries) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) await collectSidecars(full, out, depth + 1);
    else if (entry.isFile() && path.extname(entry.name).toLowerCase() === '.json') {
      try {
        const parsed = JSON.parse(await fsp.readFile(full, 'utf8'));
        if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
          out.set(path.basename(entry.name, '.json'), parsed);
        }
      } catch { /* malformed sidecar: skip it */ }
    }
  }
  return out;
}

/* Map the many sidecar shapes (gallery-dl extractors, yt-dlp info.json)
   onto archive metadata. Best effort — unknown fields are ignored. */
function sidecarToMeta(raw) {
  const str = (value) => {
    if (value == null) return '';
    if (typeof value === 'object') return String(value.name || value.username || value.screen_name || value.fullname || '').trim();
    return String(value).trim();
  };
  const firstOf = (...values) => values.find((value) => value != null && String(value).trim() !== '') ?? '';
  let tags = raw.tags;
  if (tags && !Array.isArray(tags) && typeof tags === 'object') tags = Object.keys(tags);
  const ratings = {
    e: 'explicit', q: 'suggestive', s: 'safe', g: 'safe',
    general: 'safe', safe: 'safe', suggestive: 'suggestive',
    questionable: 'suggestive', explicit: 'explicit',
  };
  return {
    title: str(firstOf(raw.title, raw.fulltitle, raw.full_title, raw.head)),
    artist: str(firstOf(raw.artist, raw.author, raw.uploader, raw.creator)),
    fandom: str(firstOf(raw.fandom, raw.copyright, raw.series, raw.circle, raw.playlist)),
    tags: Array.isArray(tags) ? tags : [],
    date: firstOf(raw.date, raw.created_at, raw.uploaded_at, raw.upload_date, raw.pubdate, raw.timestamp, raw.year),
    contentRating: ratings[String(raw.rating || '').toLowerCase()] || '',
    sourceUrl: str(firstOf(raw.url, raw.webpage_url, raw.page_url, raw.source, raw.post_url, raw.archive_url)),
  };
}

/* ------------------------------------------------------------------ */
/* API                                                                 */
/* ------------------------------------------------------------------ */

async function handleApi(req, res, parsed) {
  const pathname = parsed.pathname;
  const method = req.method;

  if (pathname === '/api/state' && method === 'GET') {
    return sendJson(res, 200, {
      config, items: filterItems(parsed.searchParams), stats: statsFrom(), collections,
      wiki: wikiWithCounts(), sqliteAvailable: Boolean(DatabaseSync),
    });
  }

  /* Browser upload */
  if (pathname === '/api/import' && method === 'POST') {
    const q = parsed.searchParams;
    const filename = safeSegment(path.basename(q.get('filename') || 'untitled'), 'untitled') || 'untitled';
    const buffer = await readBody(req, MAX_UPLOAD);
    if (!buffer.length) return sendJson(res, 400, { error: 'Empty file' });
    const dup = isDuplicate(buffer);
    if (dup.duplicate) return sendJson(res, 200, { ok: true, duplicate: true, filename });
    const meta = normalizeMeta({
      title: q.get('title') || path.parse(filename).name,
      fandom: q.get('fandom'), artist: q.get('artist'), tags: (q.get('tags') || '').split(','),
      rating: q.get('rating'), favorite: q.get('favorite') === '1', note: q.get('note'),
      contentRating: q.get('contentRating'),
    });
    const root = resolveArchiveRoot();
    const full = uniqueDestination(root, relativePathFor(meta, filename));
    await fsp.mkdir(path.dirname(full), { recursive: true });
    await fsp.writeFile(full, buffer);
    const item = makeItem(meta, filename, full, root, { size: buffer.length, hash: dup.hash });
    items.unshift(item);
    ensureWikiForItem(meta);
    await saveData();
    queueThumbs([item]);
    queuePhashes([item]);
    return sendJson(res, 200, { ok: true, item, duplicate: false });
  }

  /* Folder import */
  if (pathname === '/api/import-folder' && method === 'POST') {
    const body = await readJsonBody(req);
    const source = String(body.path || '').trim();
    if (!source) return sendJson(res, 400, { error: 'No folder path given' });
    const stat = await fsp.stat(source).catch(() => null);
    if (!stat || !stat.isDirectory()) return sendJson(res, 400, { error: 'Folder not found' });
    const files = await scanMediaFolder(source, body.recursive !== false);
    const root = resolveArchiveRoot();
    const metaBase = normalizeMeta(body);
    const imported = [];
    const errors = [];
    let skipped = 0;
    let duplicates = 0;
    for (const file of files) {
      if (items.some((i) => i.sourcePath === file)) { skipped += 1; continue; }
      try {
        const content = await fsp.readFile(file);
        const dup = isDuplicate(content);
        if (dup.duplicate) { duplicates += 1; continue; }
        const segments = path.relative(source, path.dirname(file)).split(path.sep).filter(Boolean);
        const seriesFromFolder = segments.length >= 2 ? segments[0] : path.basename(source);
        const artistFromFolder = segments.length >= 2 ? segments[1] : '';
        const filename = safeSegment(path.basename(file), 'untitled') || 'untitled';
        const meta = {
          ...metaBase,
          title: metaBase.title || path.parse(filename).name,
          fandom: metaBase.fandom || seriesFromFolder,
          artist: metaBase.artist || artistFromFolder,
        };
        const full = uniqueDestination(root, relativePathFor(meta, filename));
        await fsp.mkdir(path.dirname(full), { recursive: true });
        const fileStat = await fsp.stat(file);
        if (body.move === true) {
          await fsp.rename(file, full).catch(async () => { await fsp.copyFile(file, full); await fsp.unlink(file); });
        } else await fsp.copyFile(file, full);
        const item = makeItem(meta, filename, full, root, {
          size: fileStat.size, sourcePath: file, hash: dup.hash,
        });
        items.unshift(item);
        ensureWikiForItem(meta);
        imported.push(item);
      } catch (error) { errors.push({ file, error: error.message }); }
    }
    if (imported.length) await saveData();
    queueThumbs(imported);
    queuePhashes(imported);
    return sendJson(res, 200, { ok: true, imported: imported.length, skipped, duplicates, errors });
  }

  /* What downloader tools are available on this machine? */
  if (pathname === '/api/downloader' && method === 'GET') {
    const [galleryDl, ytDlp] = await Promise.all([detectDownloader('gallery-dl'), detectDownloader('yt-dlp')]);
    return sendJson(res, 200, { ok: true, galleryDl, ytDlp });
  }

  /* Download a URL with an external tool, then ingest what it fetched. */
  if (pathname === '/api/import-url' && method === 'POST') {
    if (downloaderBusy) return sendJson(res, 409, { error: 'A download is already running — wait for it to finish' });
    const body = await readJsonBody(req);
    const tool = body.tool === 'yt-dlp' || body.tool === 'gallery-dl' ? body.tool : null;
    if (!tool) return sendJson(res, 400, { error: 'Tool must be "gallery-dl" or "yt-dlp"' });
    let target;
    try { target = new URL(String(body.url || '').trim()); }
    catch { return sendJson(res, 400, { error: 'That does not look like a URL' }); }
    if (!/^https?:$/.test(target.protocol)) return sendJson(res, 400, { error: 'Only http(s) links can be downloaded' });
    const detected = await detectDownloader(tool);
    if (!detected.found) {
      return sendJson(res, 400, { error: `${tool} was not found on PATH. Install it (e.g. "pip install ${tool}") to use URL downloads.` });
    }
    downloaderBusy = true;
    const workDir = path.join(DOWNLOAD_DIR, `${fileStamp()}-${crypto.randomBytes(3).toString('hex')}`);
    try {
      await fsp.mkdir(workDir, { recursive: true });
      const args = tool === 'yt-dlp'
        ? ['--write-info-json', '--no-playlist', target.href]
        : ['--write-metadata', target.href];
      const run = await runDownloader(tool, args, workDir, path.join(workDir, 'downloader.log'));
      const files = await scanMediaFolder(workDir, true);
      if (!files.length) {
        await fsp.rm(workDir, { recursive: true, force: true }).catch(() => {});
        if (run.code !== 0) return sendJson(res, 502, { error: `${tool} failed${run.tail ? `: ${run.tail}` : ''}` });
        return sendJson(res, 400, { error: 'The download finished but no media files were found' });
      }
      const sidecars = await collectSidecars(workDir);
      const root = resolveArchiveRoot();
      const imported = [];
      const errors = [];
      let duplicates = 0;
      for (const file of files) {
        try {
          const content = await fsp.readFile(file);
          const dup = isDuplicate(content);
          if (dup.duplicate) { duplicates += 1; continue; }
          const filename = safeSegment(path.basename(file), 'untitled') || 'untitled';
          const stem = path.parse(file).name;
          const side = sidecarToMeta(sidecars.get(path.basename(file)) || sidecars.get(`${stem}.info`) || sidecars.get(stem) || {});
          const meta = normalizeMeta({
            title: side.title || path.parse(filename).name,
            fandom: side.fandom,
            artist: side.artist,
            tags: side.tags,
            date: side.date,
            contentRating: side.contentRating || undefined,
          });
          const full = uniqueDestination(root, relativePathFor(meta, filename));
          await fsp.mkdir(path.dirname(full), { recursive: true });
          const fileStat = await fsp.stat(file);
          await fsp.copyFile(file, full);
          const item = makeItem(meta, filename, full, root, {
            size: fileStat.size, hash: dup.hash,
            sourceUrl: side.sourceUrl || target.href, sourceAuthor: side.artist,
          });
          items.unshift(item);
          ensureWikiForItem(meta);
          imported.push(item);
        } catch (error) { errors.push({ file: path.basename(file), error: error.message }); }
      }
      await fsp.rm(workDir, { recursive: true, force: true }).catch(() => {});
      if (imported.length) await saveData();
      queueThumbs(imported);
      queuePhashes(imported);
      const warning = run.code !== 0
        ? `${tool} exited with code ${run.code}; imported what it managed to download`
        : '';
      return sendJson(res, 200, { ok: true, imported: imported.length, duplicates, errors, tool, warning });
    } finally {
      downloaderBusy = false;
    }
  }

  /* Resolve a link without importing it (for the preview step) */
  if (pathname === '/api/link/preview' && method === 'POST') {
    const body = await readJsonBody(req);
    const info = await resolveLink(body.url);
    return sendJson(res, 200, { ok: true, ...info });
  }

  /* Import images/videos from a link, keeping the source URL and artist handle */
  if (pathname === '/api/link/import' && method === 'POST') {
    const body = await readJsonBody(req);
    const info = await resolveLink(body.url);
    const selected = Array.isArray(body.images) ? new Set(body.images.map(String)) : null;
    const chosen = selected
      ? info.images.filter((image) => selected.has(image.url))
      : info.images.slice();
    if (!chosen.length) return sendJson(res, 400, { error: 'No images or videos were found in that link' });

    const metaBase = normalizeMeta({
      title: body.title || String(info.text || '').replace(/\s+/g, ' ').slice(0, 120),
      fandom: body.fandom || config.defaultFandom,
      artist: body.artist || (info.handle ? `@${info.handle}` : ''),
      tags: Array.isArray(body.tags) ? body.tags : String(body.tags || '').split(','),
      rating: body.rating, favorite: body.favorite, note: body.note,
      contentRating: body.contentRating,
    });

    const root = resolveArchiveRoot();
    const imported = [];
    const errors = [];
    let duplicates = 0;
    for (let i = 0; i < chosen.length; i += 1) {
      const image = chosen[i];
      try {
        assertPublicUrl(image.url);
        const remote = await fetchRemote(image.url, true);
        const dup = isDuplicate(remote.buffer);
        if (dup.duplicate) { duplicates += 1; continue; }
        const filename = fileNameForRemote({ ...image, mime: remote.mime });
        const baseTitle = metaBase.title || path.parse(filename).name;
        const meta = {
          ...metaBase,
          title: chosen.length > 1 ? `${baseTitle} (${i + 1}/${chosen.length})` : baseTitle,
        };
        const full = uniqueDestination(root, relativePathFor(meta, filename));
        await fsp.mkdir(path.dirname(full), { recursive: true });
        await fsp.writeFile(full, remote.buffer);
        const item = makeItem(meta, filename, full, root, {
          size: remote.buffer.length, hash: dup.hash,
          sourceUrl: info.sourceUrl, sourceHandle: info.handle,
          sourceAuthor: info.authorName, sourceText: String(info.text || '').slice(0, 2000),
        });
        items.unshift(item);
        ensureWikiForItem(meta, {
          sourceUrl: info.sourceUrl, sourceHandle: info.handle, sourceAuthor: info.authorName,
        });
        imported.push(item);
      } catch (error) { errors.push({ url: image.url, error: error.message }); }
    }
    if (imported.length) await saveData();
    queueThumbs(imported);
    queuePhashes(imported);
    return sendJson(res, 200, {
      ok: true, imported: imported.length, duplicates, errors,
      items: imported, sourceUrl: info.sourceUrl, handle: info.handle,
    });
  }

  /* Local folder browser */
  if (pathname === '/api/browse' && method === 'GET') {
    const requested = (parsed.searchParams.get('path') || '').trim();
    if (!requested) {
      const letters = [];
      for (const letter of 'ABCDEFGHIJKLMNOPQRSTUVWXYZ') {
        const rootPath = `${letter}:\\`;
        if (fs.existsSync(rootPath)) letters.push({ name: rootPath, path: rootPath });
      }
      const drive = process.env.SystemDrive || 'C:';
      return sendJson(res, 200, {
        current: '', parent: null,
        dirs: letters.length ? letters : [{ name: `${drive}\\`, path: `${drive}\\` }], files: [],
      });
    }
    const stat = await fsp.stat(requested).catch(() => null);
    if (!stat || !stat.isDirectory()) return sendJson(res, 400, { error: 'Folder not found' });
    const entries = await fsp.readdir(requested, { withFileTypes: true });
    const dirs = entries.filter((e) => e.isDirectory() && !e.name.startsWith('.'))
      .map((e) => ({ name: e.name, path: path.join(requested, e.name) }))
      .sort((a, b) => a.name.localeCompare(b.name));
    const files = entries.filter((e) => e.isFile() && MEDIA_EXT.has(path.extname(e.name).toLowerCase()))
      .map((e) => ({ name: e.name, path: path.join(requested, e.name) }))
      .sort((a, b) => a.name.localeCompare(b.name));
    const parent = path.dirname(requested) === requested ? null : path.dirname(requested);
    return sendJson(res, 200, { current: requested, parent, dirs, files });
  }

  /* Tag categories */
  if (pathname === '/api/tags/category' && method === 'PUT') {
    const body = await readJsonBody(req);
    const tag = String(body.tag || '').trim();
    if (!tag) return sendJson(res, 400, { error: 'No tag given' });
    if (!CATEGORIES.has(body.category)) return sendJson(res, 400, { error: 'Unknown category' });
    config.tagCategories = config.tagCategories || {};
    config.tagCategories[tag] = body.category;
    configDirty = true;
    const wikiEntry = findWiki(tag);
    if (wikiEntry) wikiEntry.type = body.category;
    await saveData();
    return sendJson(res, 200, { ok: true, category: body.category });
  }

  /* Wiki pages (artist / series / character / general tag entries) */
  if (pathname === '/api/wiki' && method === 'GET') {
    return sendJson(res, 200, { wiki: wikiWithCounts() });
  }

  if (pathname === '/api/wiki' && method === 'POST') {
    const body = await readJsonBody(req);
    const name = String(body.name || '').trim().slice(0, 120);
    if (!name) return sendJson(res, 400, { error: 'Wiki page needs a name' });
    const existing = findWiki(name);
    if (existing) return sendJson(res, 409, { error: `“${existing.name}” already has a wiki page`, entry: existing });
    const entry = {
      id: crypto.randomUUID(), name,
      type: WIKI_TYPES.has(body.type) ? body.type : 'general',
      aliases: [], links: [], implications: [], notes: '', auto: false,
      image: '', imageSource: '', avatarUrl: '',
      createdAt: new Date().toISOString(), updatedAt: new Date().toISOString(),
    };
    applyWikiFields(entry, body);
    wiki.push(entry);
    await saveData();
    return sendJson(res, 200, { ok: true, entry: { ...entry, total: 0 } });
  }

  const wikiMatch = pathname.match(/^\/api\/wiki\/([^/]+)$/);
  if (wikiMatch) {
    const id = decodeURIComponent(wikiMatch[1]);
    const index = wiki.findIndex((entry) => entry.id === id);
    if (index === -1) return sendJson(res, 404, { error: 'Wiki page not found' });
    const entry = wiki[index];
    if (method === 'GET') {
      return sendJson(res, 200, { entry: { ...entry, total: wikiItemCount(entry) }, items: wikiRelatedItems(entry) });
    }
    if (method === 'PUT') {
      const body = await readJsonBody(req);
      const name = String(body.name ?? entry.name).trim().slice(0, 120) || entry.name;
      const collision = findWiki(name);
      if (collision && collision.id !== id) return sendJson(res, 409, { error: `“${collision.name}” already has a wiki page` });
      if (name !== entry.name) renameWikiReferences(entry.name, name);
      entry.name = name;
      if (WIKI_TYPES.has(body.type)) entry.type = body.type;
      applyWikiFields(entry, body);
      entry.auto = false;
      entry.updatedAt = new Date().toISOString();
      await saveData();
      return sendJson(res, 200, { ok: true, entry: { ...entry, total: wikiItemCount(entry) } });
    }
    if (method === 'DELETE') {
      wiki.splice(index, 1);
      await saveData();
      return sendJson(res, 200, { ok: true });
    }
  }

  /* Collections / pools */
  if (pathname === '/api/collections' && method === 'POST') {
    const body = await readJsonBody(req);
    const name = String(body.name || '').trim();
    if (!name) return sendJson(res, 400, { error: 'Collection needs a name' });
    const collection = {
      id: crypto.randomUUID(), name: name.slice(0, 100),
      description: String(body.description || '').slice(0, 400),
      createdAt: new Date().toISOString(),
    };
    collections.push(collection);
    await saveData();
    return sendJson(res, 200, { ok: true, collection });
  }

  const collectionMatch = pathname.match(/^\/api\/collections\/([^/]+)$/);
  if (collectionMatch) {
    const id = collectionMatch[1];
    const index = collections.findIndex((c) => c.id === id);
    if (index === -1) return sendJson(res, 404, { error: 'Collection not found' });
    if (method === 'PATCH') {
      const body = await readJsonBody(req);
      if (body.name !== undefined) collections[index].name = String(body.name).trim().slice(0, 100) || collections[index].name;
      if (body.description !== undefined) collections[index].description = String(body.description).slice(0, 400);
      await saveData();
      return sendJson(res, 200, { ok: true, collection: collections[index] });
    }
    if (method === 'DELETE') {
      collections.splice(index, 1);
      for (const item of items) item.collectionIds = (item.collectionIds || []).filter((cid) => cid !== id);
      await saveData();
      return sendJson(res, 200, { ok: true });
    }
  }

  if (pathname === '/api/collection-items' && method === 'POST') {
    const body = await readJsonBody(req);
    const item = items.find((i) => i.id === body.itemId);
    if (!item) return sendJson(res, 404, { error: 'Item not found' });
    if (!collections.some((c) => c.id === body.collectionId)) return sendJson(res, 404, { error: 'Collection not found' });
    item.collectionIds = item.collectionIds || [];
    if (body.add === false) item.collectionIds = item.collectionIds.filter((id) => id !== body.collectionId);
    else if (!item.collectionIds.includes(body.collectionId)) item.collectionIds.push(body.collectionId);
    await saveData();
    return sendJson(res, 200, { ok: true, collectionIds: item.collectionIds });
  }

  /* Bulk operations */
  if (pathname === '/api/bulk' && method === 'POST') {
    const body = await readJsonBody(req);
    const ids = new Set(Array.isArray(body.ids) ? body.ids : []);
    let changed = 0;
    for (const item of items) {
      if (!ids.has(item.id)) continue;
      changed += 1;
      if (body.action === 'addTags') {
        const extras = parseTags(String(body.value || '').split(','));
        item.tags = [...new Set([...(item.tags || []), ...extras])].slice(0, 60);
        ensureWikiForItem({ tags: extras });
      } else if (body.action === 'removeTags') {
        const removing = new Set(String(body.value || '').split(',').map((t) => t.trim().toLowerCase()));
        item.tags = (item.tags || []).filter((t) => !removing.has(t.toLowerCase()));
      } else if (body.action === 'setContentRating' && CONTENT_RATINGS.has(body.value)) {
        item.contentRating = body.value;
      } else if (body.action === 'setFavorite') {
        item.favorite = Boolean(body.value);
      } else if (body.action === 'setRating') {
        item.rating = Math.min(5, Math.max(0, Number(body.value) || 0));
      } else if (body.action === 'addToCollection' && collections.some((c) => c.id === body.value)) {
        item.collectionIds = [...new Set([...(item.collectionIds || []), body.value])];
      }
    }
    if (changed) await saveData();
    return sendJson(res, 200, { ok: true, changed });
  }

  /* Single item */
  const itemMatch = pathname.match(/^\/api\/items\/([^/]+)$/);
  if (itemMatch) {
    const id = itemMatch[1];
    const index = items.findIndex((i) => i.id === id);
    if (index === -1) return sendJson(res, 404, { error: 'Item not found' });
    if (method === 'PATCH' || method === 'PUT') {
      const body = await readJsonBody(req);
      const item = items[index];
      const previousPath = item.path;
      Object.assign(item, normalizeMeta({ ...item, ...body }));
      ensureWikiForItem(item);
      const root = resolveArchiveRoot();
      const desiredRel = relativePathFor(item, item.filename);
      if (desiredRel !== item.path) {
        const oldFull = fromStoredPath(root, item.path);
        const newFull = uniqueDestination(root, desiredRel);
        await fsp.mkdir(path.dirname(newFull), { recursive: true });
        await fsp.rename(oldFull, newFull);
        item.path = toStoredPath(root, newFull);
        item.filename = path.basename(newFull);
      }
      items[index] = item;
      await saveData();
      return sendJson(res, 200, { ok: true, item, moved: item.path !== previousPath });
    }
    if (method === 'DELETE') {
      const body = await readJsonBody(req).catch(() => ({}));
      const item = items[index];
      if (body.deleteFile === true) {
        const full = fromStoredPath(resolveArchiveRoot(), item.path);
        await fsp.unlink(full).catch(() => {});
      }
      await fsp.unlink(thumbPathFor(item.id)).catch(() => {});
      thumbKnownBad.delete(item.id);
      items.splice(index, 1);
      await saveData();
      return sendJson(res, 200, { ok: true });
    }
  }

  if (pathname === '/api/favorite' && method === 'POST') {
    const body = await readJsonBody(req);
    const item = items.find((i) => i.id === body.id);
    if (!item) return sendJson(res, 404, { error: 'Item not found' });
    item.favorite = body.value !== undefined ? Boolean(body.value) : !item.favorite;
    await saveData();
    return sendJson(res, 200, { ok: true, item });
  }

  if (pathname === '/api/reorganize' && method === 'POST') {
    const root = resolveArchiveRoot();
    let moved = 0;
    const errors = [];
    for (const item of items) {
      try {
        const desiredRel = relativePathFor(item, item.filename);
        if (desiredRel === item.path) continue;
        const oldFull = fromStoredPath(root, item.path);
        if (!fs.existsSync(oldFull)) continue;
        const newFull = uniqueDestination(root, desiredRel);
        await fsp.mkdir(path.dirname(newFull), { recursive: true });
        await fsp.rename(oldFull, newFull);
        item.path = toStoredPath(root, newFull);
        item.filename = path.basename(newFull);
        moved += 1;
      } catch (error) { errors.push({ id: item.id, error: error.message }); }
    }
    await saveData();
    return sendJson(res, 200, { ok: true, moved, errors });
  }

  if (pathname === '/api/rename' && method === 'POST') {
    const body = await readJsonBody(req);
    const ids = Array.isArray(body.ids) ? body.ids.slice(0, 5000) : [];
    const template = String(body.template || '').trim();
    const dryRun = body.dryRun === true;
    if (!ids.length) return sendJson(res, 400, { error: 'No items given' });
    if (!template) return sendJson(res, 400, { error: 'A filename template is required' });
    const root = resolveArchiveRoot();
    const plans = [];
    const claimed = new Set();
    for (const id of ids) {
      const item = items.find((i) => i.id === id);
      if (!item) { plans.push({ id, from: '', to: '', error: 'Item not found' }); continue; }
      const tokens = { ...tokensFor(item, item.filename), id: item.id };
      let name = template.replace(/\{([A-Za-z0-9_]+)\}/g, (match, key) =>
        (Object.prototype.hasOwnProperty.call(tokens, key) ? String(tokens[key]) : match));
      name = safeSegment(name.split(/[\\/]/).pop() || '', '');
      if (!name) name = item.filename;
      if (!path.extname(name)) name += `.${tokens.ext}`;
      if (name === item.filename) { plans.push({ id, from: item.filename, to: name, unchanged: true }); continue; }
      let oldFull;
      try { oldFull = fromStoredPath(root, item.path); } catch (error) {
        plans.push({ id, from: item.filename, to: name, error: 'Stored path is invalid' }); continue;
      }
      if (!fs.existsSync(oldFull)) { plans.push({ id, from: item.filename, to: name, error: 'File missing on disk' }); continue; }
      const dir = path.dirname(oldFull);
      const ext = path.extname(name);
      const base = name.slice(0, -ext.length);
      let target = path.join(dir, name);
      for (let i = 1; (fs.existsSync(target) || claimed.has(target.toLowerCase())) && i <= 100000; i += 1) {
        target = path.join(dir, `${base}-${i}${ext}`);
      }
      const plan = { id, from: item.filename, to: path.basename(target), full: toStoredPath(root, target) };
      plans.push(plan);
      if (!dryRun) {
        try {
          await fsp.rename(oldFull, target);
          claimed.add(target.toLowerCase());
          item.path = toStoredPath(root, target);
          item.filename = path.basename(target);
        } catch (error) { plan.error = error.message; }
      } else {
        claimed.add(target.toLowerCase());
      }
    }
    if (!dryRun) await saveData();
    const renamed = plans.filter((p) => !p.error && !p.unchanged).length;
    const unchanged = plans.filter((p) => p.unchanged).length;
    const failed = plans.filter((p) => p.error).length;
    return sendJson(res, 200, { ok: true, dryRun, renamed, unchanged, failed, plans });
  }

  if (pathname === '/api/config' && method === 'PUT') {
    const body = await readJsonBody(req);
    const prevBackend = config.backend;
    config = { ...config, ...body };
    config.archiveRoot = String(config.archiveRoot || 'archive');
    config.organizeTemplate = String(config.organizeTemplate || DEFAULT_CONFIG.organizeTemplate);
    config.defaultFandom = String(config.defaultFandom || 'Unsorted');
    config.defaultArtist = String(config.defaultArtist || 'Unknown');
    config.tagCategories = config.tagCategories && typeof config.tagCategories === 'object' ? config.tagCategories : {};
    if (!Array.isArray(config.sourceFolders)) config.sourceFolders = [];
    if (!CONTENT_RATINGS.has(config.defaultContentRating)) config.defaultContentRating = 'safe';
    if (config.backend !== 'json' && config.backend !== 'sqlite') config.backend = 'json';
    if (config.backend === 'sqlite' && !DatabaseSync) {
      return sendJson(res, 400, { error: 'SQLite backend needs Node.js 22.5 or newer' });
    }
    if (config.backend !== prevBackend) {
      // Move all current data into the newly selected store so nothing is lost.
      if (config.backend === 'sqlite') {
        openDatabase();
        sqliteWriteAll();
      } else {
        if (db) { try { db.close(); } catch { /* ignore */ } db = null; }
        await writeJson(DATA_FILE, { items, collections, wiki });
      }
    }
    await fsp.mkdir(resolveArchiveRoot(), { recursive: true });
    await saveConfig();
    return sendJson(res, 200, { ok: true, config });
  }

  if (pathname === '/api/backup' && method === 'GET') {
    // Built from memory so downloads work on either storage backend.
    const payload = JSON.stringify({ items, collections, wiki }, null, 2);
    res.writeHead(200, {
      'Content-Type': 'application/octet-stream',
      'Content-Disposition': `attachment; filename="archive-backup-${fileStamp()}.json"`,
      'Content-Length': Buffer.byteLength(payload),
      'Cache-Control': 'no-store',
    });
    return res.end(payload);
  }

  if (pathname === '/api/backups' && method === 'GET') {
    let names = [];
    try { names = (await fsp.readdir(BACKUP_DIR)).filter((f) => BACKUP_NAME_RE.test(f)).sort().reverse(); }
    catch { /* no backups yet */ }
    const backups = [];
    for (const name of names) {
      try {
        const stat = await fsp.stat(path.join(BACKUP_DIR, name));
        const when = parseBackupStamp(name);
        backups.push({ name, size: stat.size, createdAt: when ? when.toISOString() : null });
      } catch { /* skip unreadable entries */ }
    }
    return sendJson(res, 200, { backups });
  }

  if (pathname.startsWith('/api/backups/') && method === 'GET') {
    const name = path.basename(decodeURIComponent(pathname.slice('/api/backups/'.length)));
    if (!BACKUP_NAME_RE.test(name)) return sendJson(res, 400, { error: 'Invalid backup name' });
    const full = path.join(BACKUP_DIR, name);
    if (!fs.existsSync(full)) return sendJson(res, 404, { error: 'Backup not found' });
    return sendDownload(res, full, name);
  }

  /* Duplicate report: byte-identical groups (SHA-256) and visually near
     identical groups (dHash within NEAR_DUP_MAX_DISTANCE bits). */
  if (pathname === '/api/duplicates' && method === 'GET') {
    return sendJson(res, 200, findDuplicateGroups());
  }

  if (pathname === '/api/duplicates/scan' && method === 'POST') {
    if (phashBusy) return sendJson(res, 409, { error: 'A fingerprint scan is already running' });
    phashBusy = true;
    try {
      const result = await scanAllPhashes();
      return sendJson(res, 200, { ok: true, ...result, missing: items.filter(phashSupported).length });
    } finally {
      phashBusy = false;
    }
  }

  /* Metadata export — JSON snapshot or flat CSV for spreadsheets */
  if (pathname === '/api/export' && method === 'GET') {
    const format = (parsed.searchParams.get('format') || 'json').toLowerCase();
    const stamp = fileStamp();
    if (format === 'csv') {
      const csv = itemsToCsv();
      res.writeHead(200, {
        'Content-Type': 'text/csv; charset=utf-8',
        'Content-Disposition': `attachment; filename="art-archive-items-${stamp}.csv"`,
        'Content-Length': Buffer.byteLength(csv),
        'Cache-Control': 'no-store',
      });
      return res.end(csv);
    }
    const payload = JSON.stringify({
      app: 'art-archive', version: 1, exportedAt: new Date().toISOString(),
      items, collections, wiki,
    }, null, 2);
    res.writeHead(200, {
      'Content-Type': 'application/octet-stream',
      'Content-Disposition': `attachment; filename="art-archive-metadata-${stamp}.json"`,
      'Content-Length': Buffer.byteLength(payload),
      'Cache-Control': 'no-store',
    });
    return res.end(payload);
  }

  /* Metadata import — merges an exported JSON file into the archive.
     Files on disk are never touched; matching ids get their metadata
     refreshed, unknown ids are adopted when their file still exists. */
  if (pathname === '/api/import-metadata' && method === 'POST') {
    const body = await readJsonBody(req, 64 * 1024 * 1024);
    const incomingItems = Array.isArray(body.items) ? body.items : (Array.isArray(body) ? body : []);
    const incomingCollections = Array.isArray(body.collections) ? body.collections : [];
    const incomingWiki = Array.isArray(body.wiki) ? body.wiki : [];
    if (!incomingItems.length && !incomingCollections.length && !incomingWiki.length) {
      return sendJson(res, 400, { error: 'No items, collections or wiki entries found in the file' });
    }
    const root = resolveArchiveRoot();
    const now = new Date().toISOString();
    let itemsAdded = 0; let itemsUpdated = 0; let itemsSkipped = 0;
    let collectionsAdded = 0; let collectionsUpdated = 0;
    let wikiAdded = 0; let wikiUpdated = 0;
    const adopted = [];

    for (const incoming of incomingCollections) {
      const name = String(incoming?.name || '').trim().slice(0, 100);
      if (!name) continue;
      const existing = incoming.id ? collections.find((c) => c.id === incoming.id) : null;
      if (existing) {
        existing.name = name;
        existing.description = String(incoming.description || '').slice(0, 400);
        collectionsUpdated += 1;
      } else {
        collections.push({
          id: String(incoming.id || '') || crypto.randomUUID(),
          name,
          description: String(incoming.description || '').slice(0, 400),
          createdAt: incoming.createdAt || now,
        });
        collectionsAdded += 1;
      }
    }

    for (const incoming of incomingWiki) {
      const name = String(incoming?.name || '').trim().slice(0, 120);
      if (!name) continue;
      const aliases = [];
      for (const alias of Array.isArray(incoming.aliases) ? incoming.aliases : []) {
        const value = String(alias ?? '').trim().replace(/^@/, '').slice(0, 80);
        if (value && wikiKey(value) !== wikiKey(name) &&
            !aliases.some((a) => wikiKey(a) === wikiKey(value))) aliases.push(value);
      }
      const links = [];
      for (const link of Array.isArray(incoming.links) ? incoming.links : []) {
        const url = String(link?.url ?? '').trim().slice(0, 500);
        if (/^https?:\/\//i.test(url) && !links.some((l) => l.url === url)) {
          links.push({ url, label: String(link?.label ?? '').trim().slice(0, 80) });
        }
      }
      const implications = [];
      for (const imp of Array.isArray(incoming.implications) ? incoming.implications : []) {
        const value = String(imp ?? '').trim().slice(0, 80);
        if (value && wikiKey(value) !== wikiKey(name) &&
            !implications.some((t) => wikiKey(t) === wikiKey(value))) implications.push(value);
      }
      const existing = findWiki(name);
      if (existing) {
        let changed = false;
        for (const alias of aliases) {
          existing.aliases = existing.aliases || [];
          if (!existing.aliases.some((a) => wikiKey(a) === wikiKey(alias))) {
            existing.aliases.push(alias); changed = true;
          }
        }
        for (const link of links) {
          existing.links = existing.links || [];
          if (!existing.links.some((l) => l.url === link.url)) {
            existing.links.push(link); changed = true;
          }
        }
        for (const imp of implications) {
          existing.implications = existing.implications || [];
          if (!existing.implications.some((t) => wikiKey(t) === wikiKey(imp))) {
            existing.implications.push(imp); changed = true;
          }
        }
        const notes = String(incoming.notes || '').slice(0, 4000);
        if (notes && notes !== existing.notes) { existing.notes = notes; changed = true; }
        if (changed) { existing.updatedAt = now; wikiUpdated += 1; }
      } else {
        wiki.push({
          id: String(incoming.id || '') || crypto.randomUUID(),
          name,
          type: WIKI_TYPES.has(incoming.type) ? incoming.type : 'general',
          aliases, links,
          implications: implications.slice(0, 30),
          notes: String(incoming.notes || '').slice(0, 4000),
          auto: false, image: '', imageSource: '', avatarUrl: '',
          createdAt: incoming.createdAt || now, updatedAt: now,
        });
        wikiAdded += 1;
      }
    }

    for (const incoming of incomingItems) {
      if (!incoming || typeof incoming !== 'object') { itemsSkipped += 1; continue; }
      const existing = (incoming.id && items.find((i) => i.id === incoming.id)) ||
        (incoming.path && items.find((i) => i.path === incoming.path)) || null;
      if (existing) {
        const merged = { ...existing };
        for (const key of ['title', 'fandom', 'artist', 'rating', 'favorite', 'note',
          'date', 'contentRating', 'sourceUrl', 'sourceHandle', 'sourceAuthor', 'sourceText']) {
          if (incoming[key] !== undefined) merged[key] = incoming[key];
        }
        if (incoming.tags !== undefined) merged.tags = incoming.tags;
        const before = JSON.stringify(existing);
        Object.assign(existing, normalizeMeta(merged));
        if (incoming.collectionIds !== undefined) {
          existing.collectionIds = (Array.isArray(incoming.collectionIds) ? incoming.collectionIds : [])
            .filter((cid) => collections.some((c) => c.id === cid));
        }
        if (JSON.stringify(existing) !== before) itemsUpdated += 1;
        continue;
      }
      // Adopt a file that is already on disk but not tracked yet.
      const stored = String(incoming.path || '').trim();
      let full = '';
      try { full = stored ? fromStoredPath(root, stored) : ''; } catch { full = ''; }
      const stat = full ? await fsp.stat(full).catch(() => null) : null;
      if (!stat || !stat.isFile()) { itemsSkipped += 1; continue; }
      if (items.some((i) => i.path === toStoredPath(root, full))) { itemsSkipped += 1; continue; }
      const ext = path.extname(full).toLowerCase();
      const isVideo = VIDEO_EXT.has(ext);
      const dims = isVideo ? null
        : ((Number(incoming.width) > 0 && Number(incoming.height) > 0)
            ? { width: Number(incoming.width), height: Number(incoming.height) }
            : imageDimensions(full));
      const record = {
        id: String(incoming.id || '') || crypto.randomUUID(),
        filename: safeSegment(path.basename(full), 'untitled') || 'untitled',
        path: toStoredPath(root, full),
        mime: MIME[ext] || (isVideo ? 'video/mp4' : 'image/jpeg'),
        kind: isVideo ? 'video' : 'image',
        size: stat.size,
        width: dims ? dims.width : 0,
        height: dims ? dims.height : 0,
        hash: String(incoming.hash || ''),
        sourcePath: String(incoming.sourcePath || ''),
        sourceUrl: String(incoming.sourceUrl || ''),
        sourceHandle: String(incoming.sourceHandle || ''),
        sourceAuthor: String(incoming.sourceAuthor || ''),
        sourceText: String(incoming.sourceText || ''),
        collectionIds: (Array.isArray(incoming.collectionIds) ? incoming.collectionIds : [])
          .filter((cid) => collections.some((c) => c.id === cid)),
        addedAt: incoming.addedAt || now,
        ...normalizeMeta(incoming),
        date: normalizeDate(incoming.date) || now,
      };
      items.unshift(record);
      adopted.push(record);
      itemsAdded += 1;
    }

    if (itemsAdded || itemsUpdated || collectionsAdded || collectionsUpdated || wikiAdded || wikiUpdated) {
      await saveData();
    }
    if (adopted.length) { queueThumbs(adopted); queuePhashes(adopted); }
    return sendJson(res, 200, {
      ok: true, itemsAdded, itemsUpdated, itemsSkipped,
      collectionsAdded, collectionsUpdated, wikiAdded, wikiUpdated,
    });
  }

  if (pathname === '/api/reveal' && method === 'POST') {
    const body = await readJsonBody(req);
    const item = items.find((i) => i.id === body.id);
    if (!item) return sendJson(res, 404, { error: 'Item not found' });
    const full = fromStoredPath(resolveArchiveRoot(), item.path);
    if (!fs.existsSync(full)) return sendJson(res, 404, { error: 'File missing' });
    exec(`explorer /select,"${full.replace(/"/g, '\\"')}"`);
    return sendJson(res, 200, { ok: true });
  }

  if (pathname === '/api/find-source' && method === 'POST') {
    const body = await readJsonBody(req);
    const item = items.find((i) => i.id === body.id);
    if (!item) return sendJson(res, 404, { error: 'Item not found' });
    if (item.kind !== 'image') return sendJson(res, 400, { error: 'Only images can be reverse-searched.' });
    const useUrl = body.useUrl === true && item.sourceUrl;
    let fileBuf = null;
    if (!useUrl) {
      const full = fromStoredPath(resolveArchiveRoot(), item.path);
      if (!fs.existsSync(full)) return sendJson(res, 404, { error: 'File missing' });
      fileBuf = await fsp.readFile(full);
    }
    const form = new FormData();
    if (useUrl) form.append('url', item.sourceUrl);
    else form.append('file', new Blob([fileBuf], { type: item.mime || 'image/jpeg' }), item.filename);
    form.append('output_type', '2');
    form.append('numres', '6');
    if (config.saucenaoApiKey) form.append('api_key', config.saucenaoApiKey);
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 30000);
    let json;
    try {
      const upstream = await fetch('https://saucenao.com/search.php', { method: 'POST', body: form, signal: controller.signal });
      const text = await upstream.text();
      try { json = JSON.parse(text); }
      catch {
        throw new Error(upstream.ok ? 'SauceNAO returned an unexpected response.' : `SauceNAO request failed (HTTP ${upstream.status}).`);
      }
    } catch (error) {
      if (error.name === 'AbortError') throw new Error('SauceNAO did not respond within 30 seconds.');
      throw error;
    } finally {
      clearTimeout(timer);
    }
    const results = (json.results || []).map((r) => {
      const d = r.data || {};
      return {
        similarity: r.header?.similarity ?? null,
        thumbnail: r.header?.thumbnail || '',
        index: r.header?.index_name || '',
        title: d.title || d.jp_name || '',
        artist: d.artist || d.member_name || d.creator || d.twitter || '',
        source: d.source || '',
        character: d.character || '',
        extUrl: d.ext_url || d.member_url || '',
      };
    });
    if (!results.length && json.header?.message) return sendJson(res, 502, { error: json.header.message });
    return sendJson(res, 200, {
      ok: true,
      resultsFound: json.header?.results_found ?? results.length,
      shortRemaining: json.header?.short_remaining ?? null,
      longRemaining: json.header?.long_remaining ?? null,
      results,
    });
  }

  return sendJson(res, 404, { error: 'Unknown endpoint' });
}

/* ------------------------------------------------------------------ */
/* Danbooru-compatible read-only API                                    */
/* ------------------------------------------------------------------ */

/* Endpoints (read-only — any other method on these paths -> 405 JSON):
 *
 *   GET /danbooru/v1/posts.json?tags=...&limit=...&page=...
 *     Paginated post list, newest first (the dashboard's default sort).
 *     `tags` is a space-separated Danbooru-style query fed into the
 *     app's normal search pipeline (filterItems), so each token matches
 *     case-insensitively against item title/tags/artist/fandom/filename
 *     text and `-token` negates — slightly looser than Danbooru's
 *     exact tag-set matching. `limit` defaults to 20 and is capped at
 *     100; `page` is 1-based (a page past the end -> []). Unknown query
 *     params are ignored; invalid limit/page -> 400 JSON.
 *
 *   GET /danbooru/v1/posts/:id.json
 *     One post. `:id` is the public numeric id (see danbooruPostId).
 *     Non-numeric -> 400, unknown -> 404. All errors use {"error": ...}
 *     and no stack traces ever leak.
 *
 * Post JSON follows the Danbooru v1 shape: id, tags (space-separated),
 * created_at (item.addedAt), rating (safe/suggestive/explicit -> s/q/e),
 * score (always 0 — the archive has no community scoring), file
 * {url,width,height,ext,size} plus a top-level file_url. file.url points
 * at the app's own /media/<path> route and is relative, so clients
 * resolve it against this server's origin. source comes from sourceUrl,
 * is_favorited from the favorite flag, status is always "active", and
 * change_seq is always 0 (the archive stores no revisions). The tag
 * string carries no category info (as in Danbooru), so tags are ordered
 * artist -> copyright -> character -> general. Items use UUIDs
 * internally; Danbooru requires numeric ids, so the public id is a
 * stable 48-bit SHA-256 hash of the item UUID (collisions are
 * astronomically unlikely; lookups take the first match). Videos appear
 * as posts too, with their real ext/size.
 */

const DANBOORU_RATINGS = { safe: 's', suggestive: 'q', explicit: 'e' };
const DANBOORU_TAG_ORDER = ['artist', 'copyright', 'character', 'general'];

/** Stable numeric public id for an item (see section note above). */
function danbooruPostId(item) {
  const digest = crypto.createHash('sha256').update(String(item.id)).digest();
  let value = 0;
  for (let i = 0; i < 6; i += 1) value = value * 256 + digest[i];
  return value;
}

/** Space-separated Danbooru tag string: categories ordered, deduped, spaces -> underscores. */
function danbooruTagString(item, ctx) {
  const seen = new Set();
  const ordered = [];
  const entries = [];
  if (item.artist) entries.push([item.artist, 'artist']);
  if (item.fandom) entries.push([item.fandom, 'copyright']);
  for (const tag of item.tags || []) entries.push([tag, tagCategory(tag, ctx)]);
  for (const category of DANBOORU_TAG_ORDER) {
    for (const [tag, cat] of entries) {
      if (cat !== category) continue;
      const clean = String(tag || '').trim();
      const key = wikiKey(clean);
      if (!key || seen.has(key)) continue;
      seen.add(key);
      ordered.push(clean.replace(/\s+/g, '_'));
    }
  }
  return ordered.join(' ');
}

function danbooruPost(item, ctx) {
  const url = '/media/' + String(item.path || '').split('/').map(encodeURIComponent).join('/');
  return {
    id: danbooruPostId(item),
    tags: danbooruTagString(item, ctx),
    created_at: item.addedAt,
    rating: DANBOORU_RATINGS[item.contentRating] || 's',
    score: 0,
    source: item.sourceUrl || '',
    is_favorited: Boolean(item.favorite),
    status: 'active',
    change_seq: 0,
    file_url: url,
    file: {
      url,
      width: item.width || 0,
      height: item.height || 0,
      ext: path.extname(String(item.filename || '')).replace(/^\./, '').toLowerCase(),
      size: item.size || 0,
    },
  };
}

function handleDanbooru(req, res, parsed) {
  const singleMatch = parsed.pathname.match(/^\/danbooru\/v1\/posts\/([^/]+)\.json$/);
  const isList = parsed.pathname === '/danbooru/v1/posts.json';
  if (!isList && !singleMatch) return sendJson(res, 404, { error: 'Unknown endpoint' });
  if (req.method !== 'GET') {
    res.setHeader('Allow', 'GET');
    return sendJson(res, 405, { error: 'Method not allowed' });
  }
  const ctx = categoryContext();
  if (singleMatch) {
    const rawId = singleMatch[1];
    if (!/^\d+$/.test(rawId)) return sendJson(res, 400, { error: 'Invalid post id' });
    const id = Number(rawId);
    const item = items.find((candidate) => danbooruPostId(candidate) === id);
    if (!item) return sendJson(res, 404, { error: 'Post not found' });
    return sendJson(res, 200, danbooruPost(item, ctx));
  }
  const limitRaw = parsed.searchParams.get('limit');
  const pageRaw = parsed.searchParams.get('page');
  if (limitRaw !== null && (!/^\d+$/.test(limitRaw) || Number(limitRaw) < 1)) {
    return sendJson(res, 400, { error: 'Invalid limit' });
  }
  if (pageRaw !== null && (!/^\d+$/.test(pageRaw) || Number(pageRaw) < 1)) {
    return sendJson(res, 400, { error: 'Invalid page' });
  }
  const limit = limitRaw === null ? 20 : Math.min(100, Number(limitRaw));
  const page = pageRaw === null ? 1 : Number(pageRaw);
  // Reuse the app's filter pipeline: Danbooru tags -> search query.
  const params = new URLSearchParams();
  params.set('q', parsed.searchParams.get('tags') || '');
  const list = filterItems(params).slice((page - 1) * limit, page * limit);
  return sendJson(res, 200, list.map((item) => danbooruPost(item, ctx)));
}

const server = http.createServer(async (req, res) => {
  let parsed;
  try { parsed = new URL(req.url, `http://localhost:${PORT}`); }
  catch { return sendJson(res, 400, { error: 'Bad URL' }); }
  try {
    if (parsed.pathname.startsWith('/api/')) {
      const result = await handleApi(req, res, parsed);
      if (configDirty) { await saveConfig(); configDirty = false; }
      return result;
    }
    if (parsed.pathname.startsWith('/danbooru/')) return handleDanbooru(req, res, parsed);
    const thumbMatch = parsed.pathname.match(/^\/thumb\/([^/]+)$/);
    if (thumbMatch) return serveThumb(req, res, thumbMatch[1]);
    if (parsed.pathname.startsWith('/media/')) return serveMedia(req, res, parsed.pathname);
    return serveStatic(req, res, parsed.pathname);
  } catch (error) {
    const status = error.code === 'TOO_LARGE' ? 413 : error.code === 'BAD_JSON' ? 400 : 500;
    if (status === 500) console.error(error);
    if (!res.headersSent) return sendJson(res, status, { error: error.message || 'Server error' });
    res.end();
  }
});

loadState()
  .then(detectFfmpeg)
  .then((found) => { ffmpegAvailable = found; })
  .then(backfillDimensions)
  .then(() => server.listen(PORT, () => {
    console.log(`\n  Art Archive Dashboard`);
    console.log(`  Open:  http://localhost:${PORT}`);
    console.log(`  Files: ${resolveArchiveRoot()}`);
    console.log(`  Items: ${items.length}`);
    console.log(`  Video thumbs: ${ffmpegAvailable
      ? 'ffmpeg detected — frames extracted on import'
      : 'ffmpeg not found — videos keep the placeholder icon (install ffmpeg to enable them)'}`);
    console.log();
  }))
  .catch((error) => { console.error('Failed to start:', error); process.exit(1); });
