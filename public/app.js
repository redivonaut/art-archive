/* Art Archive — tag-first dashboard frontend */

const state = {
  items: [], config: {}, stats: {}, collections: [], wiki: [], wikiSearch: '',
  view: 'all', tag: null, fandom: null, artist: null, character: null, collection: null,
  search: '', sort: 'newest', minRating: 0, contentRating: '',
  layout: localStorage.getItem('aa-layout') || 'grid',
  selectMode: false, selection: new Set(),
  acIndex: -1, acTag: null,
};

const VIEW_TITLES = { all: 'All media', favorites: 'Favorites', images: 'Images', videos: 'Videos', wiki: 'Wiki' };
const CATEGORY_LABELS = { artist: 'Artist', copyright: 'Series', character: 'Character', general: 'General' };

/* ------------------------------------------------------------------ */
/* Utilities                                                           */
/* ------------------------------------------------------------------ */

const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

function esc(value) {
  return String(value ?? '').replace(/[&<>"']/g, (c) => ({
    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
  })[c]);
}

function mediaUrl(storedPath) {
  return '/media/' + String(storedPath).split('/').map(encodeURIComponent).join('/');
}

function stars(n) {
  const value = Math.max(0, Math.min(5, Math.round(Number(n) || 0)));
  let out = '';
  for (let i = 1; i <= 5; i += 1) out += `<span class="${i <= value ? '' : 'off'}">★</span>`;
  return `<span class="stars">${out}</span>`;
}

function formatSize(bytes) {
  if (!bytes) return '—';
  const units = ['B', 'KB', 'MB', 'GB'];
  let value = bytes, unit = 0;
  while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit += 1; }
  return `${value.toFixed(value < 10 && unit > 0 ? 1 : 0)} ${units[unit]}`;
}

function formatDate(iso) {
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? '—' : d.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
}

async function api(url, options = {}) {
  const res = await fetch(url, options);
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || `Request failed (${res.status})`);
  return data;
}

function toast(message, type = '') {
  const el = document.createElement('div');
  el.className = `toast ${type}`;
  el.textContent = message;
  $('#toastRoot').appendChild(el);
  setTimeout(() => { el.style.opacity = '0'; el.style.transition = 'opacity .3s'; }, 3400);
  setTimeout(() => el.remove(), 3800);
}

/* ------------------------------------------------------------------ */
/* Modals                                                              */
/* ------------------------------------------------------------------ */

function modalHead(title) {
  return `<div class="modal-head"><h2>${esc(title)}</h2><button class="modal-close" data-close title="Close">×</button></div>`;
}

function showModal(html, size = '') {
  const root = $('#modalRoot');
  root.innerHTML = `<div class="modal-backdrop"><div class="modal ${size}">${html}</div></div>`;
  const backdrop = $('.modal-backdrop', root);
  backdrop.addEventListener('mousedown', (event) => { if (event.target === backdrop) closeModal(); });
  $$('[data-close]', root).forEach((button) => button.addEventListener('click', closeModal));
}

function closeModal() {
  $('#modalRoot').innerHTML = '';
  state.acTag = null;
  detailId = null;
  detailGo = null;
}

/* ------------------------------------------------------------------ */
/* Data & rendering                                                    */
/* ------------------------------------------------------------------ */

function queryParams() {
  const p = new URLSearchParams();
  if (state.search) p.set('q', state.search);
  if (state.tag) p.set('tag', state.tag);
  if (state.fandom) p.set('fandom', state.fandom);
  if (state.artist) p.set('artist', state.artist);
  if (state.character) p.set('character', state.character);
  if (state.collection) p.set('collection', state.collection);
  if (state.minRating) p.set('minRating', String(state.minRating));
  if (state.contentRating) p.set('contentRating', state.contentRating);
  if (state.view === 'favorites') p.set('fav', '1');
  if (state.view === 'images') p.set('kind', 'image');
  if (state.view === 'videos') p.set('kind', 'video');
  p.set('sort', state.sort);
  return p;
}

async function load() {
  try {
    const data = await api(`/api/state?${queryParams()}`);
    state.items = data.items;
    state.config = data.config;
    state.stats = data.stats;
    state.collections = data.collections;
    state.wiki = data.wiki || [];
    state.sqliteAvailable = data.sqliteAvailable !== false;
    render();
  } catch (error) {
    $('#content').innerHTML = `<div class="empty-state"><div class="empty-icon">⚠</div><h2>Could not load the archive</h2><p>${esc(error.message)}</p></div>`;
  }
}

function render() {
  renderNav();
  renderSidebarLists();
  renderChips();
  renderToolbar();
  renderBulkBar();
  renderContent();
  $('#clearSearch').classList.toggle('show', Boolean(state.search));
}

function renderNav() {
  const s = state.stats;
  $('#countAll').textContent = s.total || 0;
  $('#countFav').textContent = s.favorites || 0;
  $('#countVideos').textContent = s.videos || 0;
  $('#countImages').textContent = (s.total || 0) - (s.videos || 0);
  $('#countWiki').textContent = (state.wiki || []).length || 0;
  $$('.nav-item').forEach((b) => b.classList.toggle('active', b.dataset.view === state.view));
  $('#storageLine').textContent = `📁 ${state.config.archiveRoot || 'archive'}`;
}

const FILTER_CONFIG = [
  ['#collectionList', 'collections', 'collection', 'collection'],
  ['#fandomList', 'fandoms', 'fandom', 'copyright', 'copyright'],
  ['#characterList', 'characterTags', 'character', 'character', 'character'],
  ['#artistFilterList', 'artists', 'artist', 'artist', 'artist'],
  ['#tagList', 'generalTags', 'tag', 'general', 'general'],
];

function renderSidebarLists() {
  for (const [selector, statKey, filterKey, dotClass, wikiType] of FILTER_CONFIG) {
    const entries = state.stats[statKey] || [];
    const container = $(selector);
    if (!entries.length) { container.innerHTML = '<div class="filter-empty">Nothing here yet</div>'; continue; }
    container.innerHTML = entries.slice(0, 25).map((entry) => {
      const active = state[filterKey] === entry.name;
      return `<button class="filter-item ${active ? 'active' : ''}" data-filter-type="${filterKey}" data-filter-value="${esc(entry.name)}">
        <span class="filter-dot ${dotClass}"></span><span class="filter-name" title="${esc(entry.name)}">${esc(entry.name)}</span>
        ${wikiType ? `<span class="filter-wiki" data-wiki-name="${esc(entry.name)}" data-wiki-type="${wikiType}" title="Wiki page">📖</span>` : ''}
        <span class="filter-total">${entry.total}</span></button>`;
    }).join('');
  }
}

function renderChips() {
  const chips = [];
  if (state.collection) chips.push(['collection', `Collection: ${state.collections.find((c) => c.id === state.collection)?.name || '?'}`]);
  if (state.fandom) chips.push(['fandom', state.fandom]);
  if (state.character) chips.push(['character', state.character]);
  if (state.artist) chips.push(['artist', state.artist]);
  if (state.tag) chips.push(['tag', state.tag]);
  if (state.contentRating) chips.push(['contentRating', state.contentRating]);
  if (state.minRating) chips.push(['minRating', `${state.minRating}+ stars`]);
  if (state.search) chips.push(['search', `“${state.search}”`]);
  $('#activeFilters').innerHTML = chips.map(([type, value]) =>
    `<span class="chip">${esc(value)}<button data-clear="${type}" title="Remove filter">×</button></span>`).join('');
}

function renderToolbar() {
  $('#pageTitle').textContent = state.collection
    ? state.collections.find((c) => c.id === state.collection)?.name || 'Collection'
    : state.fandom || state.character || state.artist || state.tag || VIEW_TITLES[state.view];
  const count = state.view === 'wiki' ? (state.wiki || []).length : state.items.length;
  $('#resultCount').textContent = state.view === 'wiki'
    ? `${count} ${count === 1 ? 'page' : 'pages'}`
    : `${count} ${count === 1 ? 'item' : 'items'}`;
  $('#sortSelect').value = state.sort;
  $('#ratingFilter').value = String(state.minRating);
  $('#contentRatingFilter').value = state.contentRating;
  $$('.view-btn').forEach((b) => b.classList.toggle('active', b.dataset.layout === state.layout));
  $('#selectModeBtn').classList.toggle('btn-primary', state.selectMode);
  $('#selectModeBtn').textContent = state.selectMode ? `☑ ${state.selection.size} selected` : '☑ Select';
  $('#content').classList.toggle('select-mode-on', state.selectMode);
}

function renderBulkBar() {
  const bar = $('#bulkBar');
  bar.classList.toggle('show', state.selectMode && state.selection.size > 0);
  if (!state.selectMode || !state.selection.size) return;
  bar.innerHTML = `
    <strong>${state.selection.size} selected</strong>
    <input type="text" id="bulkTagInput" placeholder="tag1, tag2">
    <button class="btn btn-sm" id="bulkAddTags">＋ Tags</button>
    <button class="btn btn-sm" id="bulkRemoveTags">− Tags</button>
    <div class="bulk-sep"></div>
    <select class="select" id="bulkRating"><option value="">Content…</option>
      <option value="safe">Safe</option><option value="suggestive">Suggestive</option><option value="explicit">Explicit</option></select>
    <button class="btn btn-sm" id="bulkApplyRating">Apply</button>
    <select class="select" id="bulkCollection"><option value="">Collection…</option>
      ${state.collections.map((c) => `<option value="${esc(c.id)}">${esc(c.name)}</option>`).join('')}</select>
    <button class="btn btn-sm" id="bulkAddCollection">Add</button>
    <button class="btn btn-sm" id="bulkFavorite">♥ Favorite</button>
    <button class="btn btn-sm" id="bulkRename">✎ Rename</button>
    <button class="btn btn-sm btn-danger" id="bulkDelete">Delete</button>
    <button class="btn btn-sm" id="bulkClear">Clear</button>`;
  attachTagAutocomplete($('#bulkTagInput'));

  const ids = [...state.selection];
  const run = async (payload, message) => {
    try {
      const result = await api('/api/bulk', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ ids, ...payload }),
      });
      toast(message || `Updated ${result.changed} items`, 'success');
      state.selection.clear();
      await load();
    } catch (error) { toast(error.message, 'error'); }
  };
  $('#bulkAddTags').addEventListener('click', () => {
    const v = $('#bulkTagInput').value.trim(); if (!v) return;
    run({ action: 'addTags', value: v });
  });
  $('#bulkRemoveTags').addEventListener('click', () => {
    const v = $('#bulkTagInput').value.trim(); if (!v) return;
    run({ action: 'removeTags', value: v });
  });
  $('#bulkApplyRating').addEventListener('click', () => {
    const v = $('#bulkRating').value; if (!v) return;
    run({ action: 'setContentRating', value: v });
  });
  $('#bulkAddCollection').addEventListener('click', () => {
    const v = $('#bulkCollection').value; if (!v) return;
    run({ action: 'addToCollection', value: v });
  });
  $('#bulkFavorite').addEventListener('click', () => run({ action: 'setFavorite', value: true }));
  $('#bulkRename').addEventListener('click', openRenameModal);
  $('#bulkDelete').addEventListener('click', async () => {
    if (!confirm(`Delete ${state.selection.size} entries from the archive? Files on disk are kept.`)) return;
    for (const id of ids) {
      await api(`/api/items/${encodeURIComponent(id)}`, {
        method: 'DELETE', headers: { 'Content-Type': 'application/json' }, body: '{}',
      }).catch(() => {});
    }
    state.selection.clear();
    toast('Entries removed', 'success');
    await load();
  });
  $('#bulkClear').addEventListener('click', () => { state.selection.clear(); render(); });
}

function openRenameModal() {
  const ids = [...state.selection];
  if (!ids.length) { toast('Select items first', 'error'); return; }
  showModal(`
    ${modalHead(`Rename ${ids.length} item${ids.length === 1 ? '' : 's'}`)}
    <div class="modal-body">
      <div class="field"><label for="renameTemplate">Filename template</label>
        <input type="text" id="renameTemplate" value="{artist}_{title}.{ext}"></div>
      <div class="field-hint">Tokens: <code>{artist}</code> <code>{title}</code> <code>{fandom}</code>
        <code>{name}</code> <code>{filename}</code> <code>{ext}</code> <code>{tag}</code>
        <code>{tags}</code> <code>{rating}</code> <code>{contentRating}</code> <code>{year}</code>
        <code>{month}</code> <code>{day}</code> <code>{date}</code> <code>{id}</code>
        <code>{type}</code>. Files stay in their current folder; name clashes get -1, -2 suffixes.</div>
      <div class="rename-preview" id="renamePreview"><div class="field-hint">Run a preview first to see what would change.</div></div>
    </div>
    <div class="modal-foot"><button class="btn" data-close>Cancel</button>
      <button class="btn" id="renamePreviewBtn">👁 Preview</button>
      <button class="btn btn-primary" id="renameApplyBtn" disabled>Rename ${ids.length} item${ids.length === 1 ? '' : 's'}</button></div>`);

  const previewBox = $('#renamePreview');
  const applyBtn = $('#renameApplyBtn');
  const runPreview = async (dryRun) => {
    const button = $('#renamePreviewBtn'); button.disabled = true;
    previewBox.innerHTML = '<div class="loading" style="padding:26px">Checking…</div>';
    try {
      const result = await api('/api/rename', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ ids, template: $('#renameTemplate').value.trim(), dryRun }),
      });
      const rows = result.plans.map((p) => p.error
        ? `<div class="rename-row err">⚠ ${esc(p.from || p.id)} — <em>${esc(p.error)}</em></div>`
        : p.unchanged
          ? `<div class="rename-row unchanged">${esc(p.from)} <span>(unchanged)</span></div>`
          : `<div class="rename-row"><span class="old">${esc(p.from)}</span><span class="arrow">→</span><span class="new">${esc(p.to)}</span></div>`);
      const changed = result.plans.filter((p) => !p.error && !p.unchanged).length;
      previewBox.innerHTML = rows.join('') || '<div class="field-hint">Nothing to do.</div>';
      applyBtn.disabled = dryRun ? !changed : false;
    } catch (error) {
      previewBox.innerHTML = `<div class="filter-empty">${esc(error.message)}</div>`;
    } finally { button.disabled = false; }
  };
  $('#renamePreviewBtn').addEventListener('click', () => runPreview(true));
  $('#renameTemplate').addEventListener('input', () => { applyBtn.disabled = true; });
  applyBtn.addEventListener('click', async () => {
    const template = $('#renameTemplate').value.trim();
    if (!confirm(`Rename ${ids.length} file${ids.length === 1 ? '' : 's'} on disk to match "${template}"?`)) return;
    applyBtn.disabled = true;
    try {
      const result = await api('/api/rename', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ ids, template, dryRun: false }),
      });
      const failedNote = result.failed ? `, ${result.failed} failed` : '';
      toast(`Renamed ${result.renamed}, unchanged ${result.unchanged}${failedNote}`, result.failed ? 'error' : 'success');
      closeModal();
      state.selection.clear();
      await load();
    } catch (error) { toast(error.message, 'error'); applyBtn.disabled = false; }
  });
}

function renderContent() {
  const container = $('#content');
  if (state.view === 'wiki') { renderWikiIndex(container); return; }
  if (!state.items.length) {
    const filtered = Boolean(state.search || state.tag || state.fandom || state.artist || state.character ||
      state.collection || state.minRating || state.contentRating ||
      ['favorites', 'images', 'videos'].includes(state.view));
    if (filtered) {
      container.innerHTML = `<div class="empty-state"><div class="empty-icon">⌕</div><h2>No matches</h2>
        <p>Nothing in the archive matches those filters.</p><button class="btn" id="resetFilters">Clear filters</button></div>`;
      $('#resetFilters').addEventListener('click', resetFilters);
    } else {
      container.innerHTML = `<div class="empty-state"><div class="empty-icon">✦</div><h2>Your archive is empty</h2>
        <p>Add fan art from this PC or drop files in. Tags, series and artists are detected from your folders, and duplicates are skipped automatically.</p>
        <div style="display:flex;gap:9px"><button class="btn btn-primary" id="emptyUpload">＋ Add media</button>
        <button class="btn" id="emptyFolder">📁 Import a folder</button></div></div>`;
      $('#emptyUpload').addEventListener('click', openUploadModal);
      $('#emptyFolder').addEventListener('click', () => openFolderImportModal());
    }
    return;
  }
  container.innerHTML = state.layout === 'list' ? renderList() : renderGrid();
}

function tagChips(tags, limit = 3) {
  return (tags || []).slice(0, limit).map((tag) => {
    const category = state.stats.tags?.find((t) => t.name === tag)?.category || 'general';
    return `<span class="tag-chip ${category}" data-search-tag="${esc(tag)}">${esc(tag)}</span>`;
  }).join('');
}

function thumbHtml(item) {
  const url = mediaUrl(item.path);
  /* Cached thumbnail first. Images fall back to the original file when no
     thumbnail is ready (unsupported format, still generating); videos have
     no such fallback — an <img> can never show a video — so without ffmpeg
     (GET /thumb 404) the grid shows the placeholder icon. */
  const fallback = item.kind === 'video' ? '' : esc(url);
  return `<img loading="lazy" src="/thumb/${esc(item.id)}" data-fallback="${fallback}" alt="${esc(item.title || item.filename)}"
    onerror="if(this.dataset.fallback){var u=this.dataset.fallback;this.dataset.fallback='';this.src=u}else{this.style.display='none';this.parentElement.insertAdjacentHTML('beforeend','<div class=placeholder>▨</div>')}">`;
}

function renderGrid() {
  return `<div class="grid">${state.items.map((item) => `
    <article class="card" data-id="${esc(item.id)}">
      <div class="thumb">
        ${state.selectMode ? `<input type="checkbox" class="select-box" data-select="${esc(item.id)}" ${state.selection.has(item.id) ? 'checked' : ''}>` : ''}
        ${thumbHtml(item)}
        ${item.favorite ? '<span class="fav-badge">♥</span>' : ''}
        ${item.kind === 'video' ? '<span class="video-badge">▶ VIDEO</span>' : ''}
        <span class="rating-badge ${esc(item.contentRating || 'safe')}">${(item.contentRating || 'safe').slice(0, 3)}</span>
      </div>
      <div class="card-body">
        <div class="card-title" title="${esc(item.title || item.filename)}">${esc(item.title || item.filename)}</div>
        <div class="card-meta">${esc(item.fandom || 'Unsorted')} · ${esc(item.artist || 'Unknown')}</div>
        <div class="card-tags">${tagChips(item.tags)}</div>
        <div class="card-foot">${stars(item.rating)}
          <button class="quick-fav ${item.favorite ? 'on' : ''}" data-fav="${esc(item.id)}" title="Favorite">${item.favorite ? '♥' : '♡'}</button>
        </div>
      </div>
    </article>`).join('')}</div>`;
}

function renderList() {
  return `<div class="list">${state.items.map((item) => `
    <div class="list-row" data-id="${esc(item.id)}">
      <div class="list-thumb">${thumbHtml(item)}</div>
      <div class="list-main"><strong>${esc(item.title || item.filename)}</strong><small>${esc(item.filename)}</small></div>
      <div class="list-cell" title="${esc(item.fandom)}">${esc(item.fandom || '—')}</div>
      <div class="list-cell" title="${esc(item.artist)}">${esc(item.artist || '—')}</div>
      <div class="stars-cell">${stars(item.rating)}</div>
      <div class="list-cell"><span class="rating-badge" style="position:static;display:inline-block;background:none;border:0;color:${item.contentRating === 'explicit' ? '#ff97ab' : item.contentRating === 'suggestive' ? '#ffd77a' : '#7ee0b0'}">${(item.contentRating || 'safe').slice(0, 3)}</span> · ${formatSize(item.size)}</div>
      <button class="list-fav ${item.favorite ? 'on' : ''}" data-fav="${esc(item.id)}" title="Favorite">${item.favorite ? '♥' : '♡'}</button>
    </div>`).join('')}</div>`;
}

function resetFilters() {
  Object.assign(state, {
    search: '', tag: null, fandom: null, artist: null, character: null, collection: null,
    minRating: 0, contentRating: '', view: 'all',
  });
  $('#searchInput').value = '';
  load();
}

/* ------------------------------------------------------------------ */
/* Shared tag suggestions (series, characters, artists, general + wiki) */
/* ------------------------------------------------------------------ */

const TAG_PREFIX = { artist: 'artist', copyright: 'series', character: 'character', general: '' };
const PREFIX_CATEGORY = {
  artist: 'artist', artisttag: 'artist', series: 'copyright', copyright: 'copyright',
  fandom: 'copyright', copy: 'copyright', char: 'character', character: 'character',
  tag: 'general', tags: 'general', general: 'general',
};

function allSuggestions() {
  const map = new Map();
  for (const t of state.stats.tags || []) {
    map.set(t.name.toLowerCase(), { name: t.name, category: t.category, total: t.total || 0 });
  }
  for (const entry of state.wiki || []) {
    const category = entry.type || 'general';
    const key = entry.name.toLowerCase();
    const existing = map.get(key);
    if (existing) {
      existing.total = Math.max(existing.total, entry.total || 0);
      existing.wikiId = entry.id;
    } else {
      map.set(key, { name: entry.name, category, total: entry.total || 0, wikiId: entry.id });
    }
    for (const alias of entry.aliases || []) {
      const aliasKey = String(alias).toLowerCase();
      if (!aliasKey || aliasKey === key) continue;
      map.set(aliasKey, { name: entry.name, alias, category, total: entry.total || 0, wikiId: entry.id });
    }
  }
  return [...map.values()];
}

function suggestMatches(query, category) {
  const q = String(query || '').toLowerCase().replace(/^@/, '').trim();
  let pool = allSuggestions();
  if (category) pool = pool.filter((s) => s.category === category);
  if (!q) return pool.sort((a, b) => b.total - a.total || a.name.localeCompare(b.name)).slice(0, 10);
  return pool.filter((s) => s.name.toLowerCase().includes(q) || String(s.alias || '').toLowerCase().includes(q))
    .sort((a, b) => {
      const starts = (s) => s.name.toLowerCase().startsWith(q) ? 0 : 1;
      return starts(a) - starts(b) || b.total - a.total || a.name.localeCompare(b.name);
    }).slice(0, 10);
}

function optionList(category) {
  const seen = new Set();
  return allSuggestions().filter((s) => s.category === category)
    .sort((a, b) => b.total - a.total || a.name.localeCompare(b.name))
    .filter((s) => !seen.has(s.name) && seen.add(s.name)).slice(0, 80)
    .map((s) => `<option value="${esc(s.name)}">`).join('');
}

function tagToken(input) {
  const caret = input.selectionStart ?? input.value.length;
  const before = input.value.slice(0, caret);
  const parts = before.split(',');
  const last = parts[parts.length - 1];
  const raw = last.trim();
  const colon = raw.indexOf(':');
  return {
    start: caret - last.length,
    end: caret,
    parts: parts.length,
    key: colon > 0 ? raw.slice(0, colon).toLowerCase() : '',
    category: colon > 0 ? (PREFIX_CATEGORY[raw.slice(0, colon).toLowerCase()] || null) : null,
    query: colon > 0 ? raw.slice(colon + 1).trim() : raw,
  };
}

function attachTagAutocomplete(input, opts = {}) {
  const wrap = document.createElement('div');
  wrap.className = 'tag-suggest-wrap';
  input.parentNode.insertBefore(wrap, input);
  wrap.appendChild(input);
  const box = document.createElement('div');
  box.className = 'tag-suggest';
  box.hidden = true;
  wrap.appendChild(box);
  let matches = [];
  let active = -1;
  let suppress = false;

  const close = () => { box.hidden = true; active = -1; };
  const render = () => {
    if (!matches.length) { close(); return; }
    box.innerHTML = matches.map((s, i) => `
      <div class="tag-suggest-row ${i === active ? 'active' : ''}" data-si="${i}">
        <span class="ac-cat ${esc(s.category)}">${CATEGORY_LABELS[s.category] || s.category}</span>
        <span class="tag-suggest-name">${esc(s.name)}</span>
        ${s.alias ? `<span class="tag-suggest-alias">↳ ${esc(s.alias)}</span>` : ''}
        <span class="ac-count">${s.total}</span>
      </div>`).join('');
    box.hidden = false;
    $$('.tag-suggest-row', box).forEach((row) => row.addEventListener('mousedown', (event) => {
      event.preventDefault();
      pick(Number(row.dataset.si));
    }));
  };
  const update = () => {
    if (suppress) return;
    const token = tagToken(input);
    matches = suggestMatches(token.query, token.category || opts.category || null);
    active = -1;
    render();
  };
  const pick = (i) => {
    const suggestion = matches[i];
    if (!suggestion) return;
    const token = tagToken(input);
    const prefix = token.key ? `${token.key}:`
      : opts.prefix === false ? '' : (TAG_PREFIX[suggestion.category] ? `${TAG_PREFIX[suggestion.category]}:` : '');
    const lead = token.parts > 1 ? ' ' : '';
    const replacement = `${lead}${prefix}${suggestion.name}`;
    input.value = input.value.slice(0, token.start) + replacement + input.value.slice(token.end);
    const pos = token.start + replacement.length;
    input.setSelectionRange(pos, pos);
    suppress = true;
    close();
    input.focus();
    setTimeout(() => { suppress = false; }, 0);
  };

  input.addEventListener('input', update);
  input.addEventListener('focus', update);
  input.addEventListener('blur', () => setTimeout(close, 120));
  input.addEventListener('keydown', (event) => {
    if (box.hidden) return;
    if (event.key === 'ArrowDown') { event.preventDefault(); active = Math.min(matches.length - 1, active + 1); render(); }
    else if (event.key === 'ArrowUp') { event.preventDefault(); active = Math.max(0, active - 1); render(); }
    else if (event.key === 'Enter' || event.key === 'Tab') { if (active >= 0) { event.preventDefault(); pick(active); } }
    else if (event.key === 'Escape') close();
  });
  return input;
}

/* ------------------------------------------------------------------ */
/* Search autocomplete                                                 */
/* ------------------------------------------------------------------ */

function tokenInfo(value, caret) {
  const before = value.slice(0, caret);
  const last = before.split(/\s+/).pop() || '';
  const neg = last.startsWith('-');
  const raw = neg ? last.slice(1) : last;
  const colon = raw.indexOf(':');
  if (colon > 0) {
    const key = raw.slice(0, colon).toLowerCase();
    return { neg, key, query: raw.slice(colon + 1).toLowerCase(), token: last };
  }
  return { neg, key: 'text', query: raw.toLowerCase(), token: last };
}

function updateAutocomplete() {
  const input = $('#searchInput');
  const box = $('#autocomplete');
  const info = tokenInfo(input.value, input.selectionStart ?? input.value.length);
  state.acTag = null;
  state.acIndex = -1;
  if (!info.query || info.query.length < 1) { box.classList.remove('show'); box.innerHTML = ''; return; }

  let pool = allSuggestions();
  const keyMap = { artist: 'artist', artisttag: 'artist', series: 'copyright', copyright: 'copyright', fandom: 'copyright', character: 'character', char: 'character', general: 'general', tag: null, tags: null };
  if (Object.prototype.hasOwnProperty.call(keyMap, info.key) && keyMap[info.key]) {
    pool = pool.filter((t) => t.category === keyMap[info.key]);
  }
  const matches = pool.filter((t) => t.name.toLowerCase().includes(info.query)).slice(0, 12);
  if (!matches.length) { box.classList.remove('show'); box.innerHTML = ''; return; }
  box.dataset.token = info.token;
  box.dataset.neg = info.neg ? '1' : '';
  box.dataset.key = info.key;
  box.innerHTML = matches.map((t, i) => `
    <div class="ac-row" data-ac-index="${i}" data-value="${esc(t.name)}">
      <span class="ac-cat">${CATEGORY_LABELS[t.category] || t.category}</span>
      <span>${esc(t.name)}</span><span class="ac-count">${t.total}</span>
    </div>`).join('');
  box.classList.add('show');
  const rows = $$('.ac-row', box);
  rows.forEach((row) => row.addEventListener('mousedown', (event) => {
    event.preventDefault();
    applyAutocomplete(row.dataset.value);
  }));
}

function applyAutocomplete(value) {
  const input = $('#searchInput');
  const box = $('#autocomplete');
  const caret = input.selectionStart ?? input.value.length;
  const info = tokenInfo(input.value, caret);
  const before = input.value.slice(0, caret);
  const start = before.length - info.token.length;
  const prefix = info.neg ? '-' : '';
  let key = info.key;
  const canonical = { char: 'character', series: 'copyright', fandom: 'copyright', tag: 'general', tags: 'general', text: 'general' };
  key = canonical[key] || key;
  if (!['artist', 'copyright', 'character', 'general'].includes(key)) key = 'general';
  const quoted = /\s/.test(value) ? `"${value}"` : value;
  const newToken = `${prefix}${key}:${quoted}`;
  input.value = input.value.slice(0, start) + newToken + input.value.slice(caret);
  const pos = start + newToken.length;
  input.setSelectionRange(pos, pos);
  box.classList.remove('show');
  state.search = input.value;
  load();
}

/* ------------------------------------------------------------------ */
/* Detail modal                                                        */
/* ------------------------------------------------------------------ */

let detailId = null;
let detailGo = null;

/* Danbooru/Hydrus-style tag implications. Wiki pages can list "implications"
   — tags that should be suggested whenever this page's tag is present on an
   item. These are pure suggestions: we never auto-apply them, the user clicks.
   Matching is loose (case/underscore/@ insensitive), same as the server's
   wikiKey, so "Artist_Name", "artist name" and "@artist_name" all agree. */
function wikiKeyLoose(value) {
  return String(value ?? '').trim().toLowerCase().replace(/^@/, '').replace(/\s+/g, '_');
}

function wikiEntryForKey(key) {
  if (!key) return null;
  return (state.wiki || []).find((entry) => wikiKeyLoose(entry.name) === key ||
    (entry.aliases || []).some((alias) => wikiKeyLoose(alias) === key)) || null;
}

/* Returns [{ tag, via }] — tags implied by the item's current artist/fandom/
   tags that the item does not already carry. `via` names the source tag. */
function suggestTagsForItem(item) {
  const present = new Set([item.artist, item.fandom, ...(item.tags || [])]
    .map(wikiKeyLoose).filter(Boolean));
  const suggestions = [];
  const seen = new Set();
  const sources = [
    { value: item.artist, label: 'artist' },
    { value: item.fandom, label: 'series' },
    ...(item.tags || []).map((tag) => ({ value: tag, label: 'tag' })),
  ];
  for (const source of sources) {
    const key = wikiKeyLoose(source.value);
    // Sources already on the item are exactly the ones we expand; only empty
    // keys and already-present implications are filtered out (below).
    if (!key) continue;
    const entry = wikiEntryForKey(key);
    for (const imp of entry?.implications || []) {
      const impKey = wikiKeyLoose(imp);
      if (!impKey || present.has(impKey) || seen.has(impKey) || impKey === key) continue;
      seen.add(impKey);
      suggestions.push({ tag: String(imp).trim(), via: source.value });
    }
  }
  return suggestions;
}

function openDetail(id) {
  const index = state.items.findIndex((item) => item.id === id);
  if (index === -1) return;
  const item = state.items[index];
  detailId = id;
  const url = mediaUrl(item.path);
  const media = item.kind === 'video'
    ? `<video src="${esc(url)}" controls playsinline></video>`
    : `<img src="${esc(url)}" alt="${esc(item.title)}" onerror="this.parentElement.innerHTML='<div class=placeholder>▨</div>'">`;
  const contentRating = item.contentRating || 'safe';

  showModal(`
    ${modalHead('Media details')}
    <div class="modal-body">
      <div class="detail-layout">
        <div>
          <div class="detail-media">${media}</div>
          <div class="detail-nav">
            <button id="detailPrev" ${index === 0 ? 'disabled' : ''}>← Previous</button>
            <button id="detailNext" ${index === state.items.length - 1 ? 'disabled' : ''}>Next →</button>
          </div>
        </div>
        <div>
          <div class="field"><label for="dTitle">Title</label><input type="text" id="dTitle" value="${esc(item.title)}"></div>
          <div class="field-row">
            <div class="field"><label for="dFandom">Series / copyright</label><input type="text" id="dFandom" value="${esc(item.fandom)}" placeholder="Unsorted" list="detailFandomOptions"></div>
            <div class="field"><label for="dArtist">Artist</label>
              <div class="artist-field"><input type="text" id="dArtist" value="${esc(item.artist)}" placeholder="Unknown" list="detailArtistOptions">
              <button class="wiki-inline" id="dWikiBtn" title="Open this artist's wiki page">📖</button></div></div>
          </div>
          <datalist id="detailFandomOptions">${optionList('copyright')}</datalist>
          <datalist id="detailArtistOptions">${optionList('artist')}</datalist>
          <div class="field"><label for="dTags">Tags <span style="text-transform:none;font-weight:400">(comma separated)</span></label>
            <input type="text" id="dTags" value="${esc((item.tags || []).join(', '))}" placeholder="character, ship, traditional"></div>
          <div class="card-tags" style="margin:-8px 0 14px">${tagChips(item.tags, 20)}</div>
          <div id="suggestBox"></div>
          <div class="field"><label>Content rating</label>
            <div class="detail-rating" id="dContentRating">
              ${['safe', 'suggestive', 'explicit'].map((r) => `<button type="button" data-r="${r}" class="${r === contentRating ? 'on' : ''}">${r}</button>`).join('')}
            </div><input type="hidden" id="dContentRatingValue" value="${contentRating}"></div>
          <div class="field"><label>Rating</label>
            <div class="rating-input" id="dRating">
              ${[1, 2, 3, 4, 5].map((n) => `<button type="button" data-star="${n}" class="${n <= item.rating ? 'on' : ''}">★</button>`).join('')}
            </div><input type="hidden" id="dRatingValue" value="${Math.round(item.rating || 0)}"></div>
          <label class="checkbox-row"><input type="checkbox" id="dFavorite" ${item.favorite ? 'checked' : ''}> ❤️ Favorite</label>
          <div class="field"><label for="dNote">Notes</label><textarea id="dNote" placeholder="Your thoughts about this piece…">${esc(item.note)}</textarea></div>

          <div class="detail-section-title">COLLECTIONS</div>
          <div class="card-tags" style="margin-bottom:10px">
            ${state.collections.length ? state.collections.map((c) => `
              <label class="checkbox-row" style="margin:0 12px 6px 0;color:var(--text)">
                <input type="checkbox" data-collection="${esc(c.id)}" ${(item.collectionIds || []).includes(c.id) ? 'checked' : ''}> ${esc(c.name)}
              </label>`).join('') : '<span style="color:var(--muted-2);font-size:12px">No collections yet — create one in the sidebar.</span>'}
          </div>

          ${item.sourceUrl ? `
          <div class="detail-section-title">SOURCE</div>
          <div class="info-line"><span>Link</span><a class="source-link" href="${esc(item.sourceUrl)}" target="_blank" rel="noopener noreferrer" title="${esc(item.sourceUrl)}">${esc(String(item.sourceUrl).replace(/^https?:\/\//, '').slice(0, 56))} ↗</a></div>
          ${item.sourceHandle ? `<div class="info-line"><span>Handle</span><span>@${esc(item.sourceHandle)}</span></div>` : ''}
          ${item.sourceAuthor ? `<div class="info-line"><span>Author</span><span>${esc(item.sourceAuthor)}</span></div>` : ''}
          ` : ''}
          <div class="detail-section-title">FILE INFO</div>
          <div class="info-line"><span>File</span><span>${esc(item.filename)}</span></div>
          <div class="info-line"><span>Size</span><span>${formatSize(item.size)}${item.width && item.height ? ` · ${item.width}×${item.height}` : ''}</span></div>
          <div class="info-line"><span>Added</span><span>${formatDate(item.addedAt)}</span></div>
          <div class="detail-section-title">LOCATION ON DISK</div>
          <div class="path-box">${esc(state.config.archiveRoot || 'archive')}\\${esc(item.path.split('/').join('\\'))}</div>
          <div style="display:flex;gap:8px;margin-top:10px">
            <button class="btn btn-sm" id="revealBtn">📂 Show in folder</button>
            ${item.kind === 'image' ? '<button class="btn btn-sm" id="findSourceBtn">🔎 Find source</button>' : ''}
            <label class="checkbox-row" style="margin:0"><input type="checkbox" id="deleteFile"> Delete file too</label>
          </div>
        </div>
      </div>
    </div>
    <div class="modal-foot">
      <button class="btn btn-danger" id="deleteBtn">Delete entry</button>
      <button class="btn btn-primary" id="saveBtn">Save changes</button>
    </div>`, 'wide');

  attachTagAutocomplete($('#dTags'));
  /* Suggestion box: recomputed live from the form fields, driven by wiki
     implication rules. Clicking a chip PATCHes just the tag list. */
  const renderSuggestBox = () => {
    const box = $('#suggestBox');
    if (!box) return;
    const draft = {
      artist: $('#dArtist').value, fandom: $('#dFandom').value,
      tags: $('#dTags').value.split(',').map((t) => t.trim()).filter(Boolean),
    };
    const suggestions = suggestTagsForItem(draft);
    box.innerHTML = suggestions.length ? `
      <div class="detail-section-title" style="margin-top:2px">SUGGESTED BY WIKI RULES</div>
      <div class="card-tags" style="margin:-8px 0 14px">${suggestions.map((s) => `
        <button type="button" class="tag-chip suggest" data-suggest-tag="${esc(s.tag)}" title="Suggested because of “${esc(s.via)}” — click to add">+ ${esc(s.tag)}</button>`).join('')}</div>` : '';
    $$('[data-suggest-tag]', box).forEach((chip) => chip.addEventListener('click', async () => {
      const tag = chip.dataset.suggestTag;
      const current = $('#dTags').value.split(',').map((t) => t.trim()).filter(Boolean);
      if (current.some((t) => t.toLowerCase() === tag.toLowerCase())) return;
      const next = [...current, tag];
      $('#dTags').value = next.join(', ');
      try {
        await api(`/api/items/${encodeURIComponent(id)}`, {
          method: 'PATCH', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ tags: next }),
        });
        const live = state.items.find((i) => i.id === id);
        if (live) live.tags = next;
        renderSuggestBox();
        toast(`Added “${tag}”`, 'success');
      } catch (error) { toast(error.message, 'error'); }
    }));
  };
  renderSuggestBox();
  ['dArtist', 'dFandom', 'dTags'].forEach((fieldId) => $(`#${fieldId}`).addEventListener('input', renderSuggestBox));
  $('#dWikiBtn').addEventListener('click', () => openWikiByName($('#dArtist').value.trim(), 'artist'));
  $$('#dRating button').forEach((b) => b.addEventListener('click', () => {
    const value = Number(b.dataset.star);
    $('#dRatingValue').value = String(value);
    $$('#dRating button').forEach((x) => x.classList.toggle('on', Number(x.dataset.star) <= value));
  }));
  $$('#dContentRating button').forEach((b) => b.addEventListener('click', () => {
    const value = b.dataset.r;
    $('#dContentRatingValue').value = value;
    $$('#dContentRating button').forEach((x) => x.classList.toggle('on', x.dataset.r === value));
  }));
  $$('[data-search-tag]', $('#modalRoot')).forEach((chip) => chip.addEventListener('click', () => {
    closeModal();
    state.search = `tag:"${chip.dataset.searchTag}"`;
    $('#searchInput').value = state.search;
    load();
  }));
  $$('[data-collection]', $('#modalRoot')).forEach((box) => box.addEventListener('change', async () => {
    try {
      await api('/api/collection-items', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ itemId: id, collectionId: box.dataset.collection, add: box.checked }),
      });
      await load();
    } catch (error) { toast(error.message, 'error'); }
  }));

  $('#saveBtn').addEventListener('click', async () => {
    const payload = {
      title: $('#dTitle').value, fandom: $('#dFandom').value, artist: $('#dArtist').value,
      tags: $('#dTags').value.split(','), rating: Number($('#dRatingValue').value),
      contentRating: $('#dContentRatingValue').value,
      favorite: $('#dFavorite').checked, note: $('#dNote').value,
    };
    try {
      const result = await api(`/api/items/${encodeURIComponent(id)}`, {
        method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(payload),
      });
      toast(result.moved ? 'Saved — file moved to its new folder' : 'Changes saved', 'success');
      await load();
      openDetail(id);
    } catch (error) { toast(error.message, 'error'); }
  });

  $('#deleteBtn').addEventListener('click', async () => {
    if (!confirm(`Delete “${item.title || item.filename}” from the archive?`)) return;
    try {
      await api(`/api/items/${encodeURIComponent(id)}`, {
        method: 'DELETE', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ deleteFile: $('#deleteFile').checked }),
      });
      closeModal();
      toast('Entry deleted', 'success');
      await load();
    } catch (error) { toast(error.message, 'error'); }
  });

  $('#revealBtn').addEventListener('click', async () => {
    try {
      await api('/api/reveal', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ id }) });
    } catch (error) { toast(error.message, 'error'); }
  });

  const findBtn = $('#findSourceBtn');
  if (findBtn) findBtn.addEventListener('click', () => openFindSourceModal(item));

  const go = (offset) => {
    const next = index + offset;
    if (next >= 0 && next < state.items.length) openDetail(state.items[next].id);
  };
  $('#detailPrev').addEventListener('click', () => go(-1));
  $('#detailNext').addEventListener('click', () => go(1));
  detailGo = go;
}

/* ------------------------------------------------------------------ */
/* Upload                                                              */
/* ------------------------------------------------------------------ */

function openUploadModal() {
  let files = [];
  const renderFiles = () => {
    $('#fileList').innerHTML = files.map((f, i) =>
      `<div class="file-line"><span>${esc(f.name)}</span><button class="modal-close" data-remove="${i}" style="width:auto;height:auto;border:0;background:none;padding:0 4px">×</button></div>`).join('');
    $$('[data-remove]', $('#fileList')).forEach((b) => b.addEventListener('click', () => { files.splice(Number(b.dataset.remove), 1); renderFiles(); }));
  };

  showModal(`
    ${modalHead('Add media')}
    <div class="modal-body">
      <div class="dropzone" id="dropzone">
        <div class="dropzone-icon">🖼️</div><strong>Drop images or videos here</strong>
        <span>or click to browse — multiple files at once</span>
      </div>
      <input type="file" id="uploadInput" multiple accept="image/*,video/*,.gif,.webp,.avif,.mkv" hidden>
      <div class="file-list" id="fileList"></div>
      <div class="progress" id="uploadProgress"><div class="progress-bar" id="uploadBar"></div></div>
      <div style="height:18px"></div>
      <div class="field-row">
        <div class="field"><label for="uFandom">Series / folder</label><input type="text" id="uFandom" placeholder="e.g. Sailor Moon" list="fandomOptions"></div>
        <div class="field"><label for="uArtist">Artist</label><input type="text" id="uArtist" placeholder="Optional" list="artistOptions"></div>
      </div>
      <datalist id="fandomOptions">${optionList('copyright')}</datalist>
      <datalist id="artistOptions">${optionList('artist')}</datalist>
      <div class="field"><label for="uTags">Tags <span style="text-transform:none;font-weight:400">(comma separated)</span></label>
        <input type="text" id="uTags" placeholder="character, ship, traditional"></div>
      <div class="field"><label for="uContentRating">Content rating</label><select id="uContentRating">
        <option value="safe">Safe</option><option value="suggestive">Suggestive</option><option value="explicit">Explicit</option></select></div>
      <div class="field-hint">Files are sorted into <code>${esc(state.config.archiveRoot || 'archive')}/&lt;series&gt;/&lt;artist&gt;/</code>. Exact duplicates are skipped.</div>
    </div>
    <div class="modal-foot"><button class="btn" data-close>Cancel</button><button class="btn btn-primary" id="doUpload">Add to archive</button></div>`, 'small');

  attachTagAutocomplete($('#uTags'));
  const input = $('#uploadInput');
  const addFiles = (newFiles) => {
    files = files.concat([...newFiles].filter((f) => !files.some((e) => e.name === f.name && e.size === f.size)));
    renderFiles();
  };
  $('#dropzone').addEventListener('click', () => input.click());
  input.addEventListener('change', () => { addFiles(input.files); input.value = ''; });
  ['dragenter', 'dragover'].forEach((e) => $('#dropzone').addEventListener(e, (ev) => { ev.preventDefault(); $('#dropzone').classList.add('drag'); }));
  ['dragleave', 'drop'].forEach((e) => $('#dropzone').addEventListener(e, (ev) => { ev.preventDefault(); $('#dropzone').classList.remove('drag'); }));
  $('#dropzone').addEventListener('drop', (e) => addFiles(e.dataTransfer.files));

  $('#doUpload').addEventListener('click', async () => {
    if (!files.length) return toast('Choose at least one file', 'error');
    const button = $('#doUpload');
    button.disabled = true; button.textContent = 'Adding…';
    $('#uploadProgress').classList.add('show');
    let ok = 0, duplicates = 0;
    const meta = { fandom: $('#uFandom').value, artist: $('#uArtist').value, tags: $('#uTags').value, contentRating: $('#uContentRating').value };
    for (let i = 0; i < files.length; i += 1) {
      const params = new URLSearchParams({ filename: files[i].name, ...meta });
      try {
        const result = await (await fetch(`/api/import?${params}`, { method: 'POST', body: await files[i].arrayBuffer() })).json();
        if (result.duplicate) duplicates += 1; else ok += 1;
      } catch { toast(`Failed: ${files[i].name}`, 'error'); }
      $('#uploadBar').style.width = `${((i + 1) / files.length) * 100}%`;
    }
    closeModal();
    toast(`Added ${ok} item${ok === 1 ? '' : 's'}${duplicates ? `, ${duplicates} duplicate${duplicates === 1 ? '' : 's'} skipped` : ''}`, 'success');
    await load();
  });
}

/* ------------------------------------------------------------------ */
/* Link import (Twitter/X or direct image URL)                         */
/* ------------------------------------------------------------------ */

function openLinkImportModal() {
  let preview = null;

  const renderPreview = () => {
    const box = $('#lPreview');
    if (!preview) { box.hidden = true; box.innerHTML = ''; return; }
    box.hidden = false;
    const label = String(preview.sourceUrl || '').replace(/^https?:\/\//, '').slice(0, 84);
    box.innerHTML = `
      <div class="link-summary">
        <div class="link-who">
          ${preview.handle ? `<span class="link-handle">@${esc(preview.handle)}</span>` : '<span class="link-handle">Direct link</span>'}
          ${preview.authorName && preview.authorName !== preview.handle ? `<span class="link-author">${esc(preview.authorName)}</span>` : ''}
          <span class="link-badge">${preview.platform === 'twitter' ? 'Twitter / X' : preview.platform === 'image' ? 'Image' : 'Web page'}</span>
        </div>
        ${preview.text ? `<p class="link-text">${esc(String(preview.text).replace(/\s+/g, ' ').slice(0, 240))}</p>` : ''}
        <a class="source-link" href="${esc(preview.sourceUrl)}" target="_blank" rel="noopener noreferrer">${esc(label)} ↗</a>
      </div>
      <div class="link-thumbs">
        ${preview.images.map((image, i) => `
          <label class="link-thumb">
            <input type="checkbox" data-img="${i}" checked>
            ${image.thumb ? `<img src="${esc(image.thumb)}" alt="" loading="lazy">` : `<span class="thumb-type">${image.kind === 'video' ? '▶' : '▨'}</span>`}
            <span class="thumb-kind">${image.kind === 'video' ? 'VIDEO' : 'IMAGE'}</span>
          </label>`).join('') || '<div class="field-hint">No media found — try a direct image URL instead.</div>'}
      </div>
      <div class="field-hint">Checked items are downloaded at full quality. Edit anything below before importing.</div>`;
  };

  showModal(`
    ${modalHead('Import from a link')}
    <div class="modal-body">
      <div class="field"><label for="lUrl">Post or image URL</label>
        <div class="browser-path"><input type="text" id="lUrl" placeholder="https://x.com/artist/status/123456789" autocomplete="off">
        <button class="btn btn-sm" id="lFetch">Fetch</button></div></div>
      <div class="link-preview" id="lPreview" hidden></div>
      <div class="field-row">
        <div class="field"><label for="lFandom">Series / copyright</label><input type="text" id="lFandom" placeholder="Optional" list="linkFandomOptions"></div>
        <div class="field"><label for="lArtist">Artist <span style="text-transform:none;font-weight:400">(handle prefilled)</span></label><input type="text" id="lArtist" placeholder="Optional" list="linkArtistOptions"></div>
      </div>
      <datalist id="linkFandomOptions">${optionList('copyright')}</datalist>
      <datalist id="linkArtistOptions">${optionList('artist')}</datalist>
      <div class="field"><label for="lTitle">Title</label><input type="text" id="lTitle" placeholder="Defaults to the post text"></div>
      <div class="field"><label for="lTags">Tags <span style="text-transform:none;font-weight:400">(character, series, general…)</span></label>
        <input type="text" id="lTags" placeholder="character:sailor_moon, traditional"></div>
      <div class="field-row">
        <div class="field"><label for="lContentRating">Content rating</label><select id="lContentRating">
          <option value="safe">Safe</option><option value="suggestive">Suggestive</option><option value="explicit">Explicit</option></select></div>
        <div class="field"><label for="lNote">Notes</label><input type="text" id="lNote" placeholder="Optional"></div>
      </div>
      <div class="field-hint">The source link and artist handle are saved with every imported item. Resolving a social post needs internet access; your archive stays local.</div>
    </div>
    <div class="modal-foot"><button class="btn" data-close>Cancel</button><button class="btn btn-primary" id="lImport">Import</button></div>`, 'small');

  attachTagAutocomplete($('#lTags'));
  $('#lFetch').addEventListener('click', async () => {
    const button = $('#lFetch');
    const url = $('#lUrl').value.trim();
    if (!url) return toast('Paste a link first', 'error');
    button.disabled = true; button.textContent = 'Fetching…';
    try {
      preview = await api('/api/link/preview', {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ url }),
      });
      renderPreview();
      if (!$('#lArtist').value && preview.handle) $('#lArtist').value = `@${preview.handle}`;
      if (!$('#lTitle').value && preview.text) $('#lTitle').value = String(preview.text).replace(/\s+/g, ' ').slice(0, 120);
      toast(`Found ${preview.images.length} item${preview.images.length === 1 ? '' : 's'}`, 'success');
    } catch (error) { toast(error.message, 'error'); }
    button.disabled = false; button.textContent = 'Fetch';
  });

  $('#lImport').addEventListener('click', async () => {
    const button = $('#lImport');
    const url = $('#lUrl').value.trim();
    if (!url) return toast('Paste a link first', 'error');
    if (preview && !$$('#lPreview input[data-img]:checked').length) return toast('Select at least one item', 'error');
    const chosen = preview ? $$('#lPreview input[data-img]:checked').map((box) => preview.images[Number(box.dataset.img)].url) : [];
    button.disabled = true; button.textContent = 'Importing…';
    try {
      const result = await api('/api/link/import', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          url, images: chosen,
          title: $('#lTitle').value, fandom: $('#lFandom').value, artist: $('#lArtist').value,
          tags: $('#lTags').value.split(','), contentRating: $('#lContentRating').value,
          note: $('#lNote').value,
        }),
      });
      closeModal();
      toast(`Imported ${result.imported} item${result.imported === 1 ? '' : 's'}${result.duplicates ? `, ${result.duplicates} duplicate${result.duplicates === 1 ? '' : 's'} skipped` : ''}`, 'success');
      await load();
    } catch (error) {
      toast(error.message, 'error'); button.disabled = false; button.textContent = 'Import';
    }
  });
}

/* ------------------------------------------------------------------ */
/* URL import via external downloader (gallery-dl / yt-dlp)           */
/* ------------------------------------------------------------------ */

async function openUrlImportModal() {
  let tools = { galleryDl: { found: false }, ytDlp: { found: false } };
  try { tools = await api('/api/downloader'); } catch { /* detection failed: show install hint */ }
  const galleryDl = tools.galleryDl || { found: false };
  const ytDlp = tools.ytDlp || { found: false };
  const anyFound = galleryDl.found || ytDlp.found;
  const toolLine = (name, info) => info.found
    ? `<div class="tool-status ok">✓ ${name} found${info.version ? ` (${esc(info.version)})` : ''}</div>`
    : `<div class="tool-status miss">✗ ${name} not found on PATH</div>`;

  showModal(`
    ${modalHead('Import from a URL')}
    <div class="modal-body">
      ${anyFound ? '' : '<div class="field-hint" style="margin-bottom:10px">URL downloads are handed to an external tool — nothing extra is bundled with the archive. Install one of them, then reopen this dialog:</div>'}
      ${toolLine('gallery-dl', galleryDl)}
      ${toolLine('yt-dlp', ytDlp)}
      ${anyFound ? `
      <div class="field" style="margin-top:14px"><label for="uUrl">Link to download</label>
        <input type="text" id="uUrl" placeholder="https://site.com/gallery/123" autocomplete="off"></div>
      <div class="field"><label for="uTool">Tool</label><select id="uTool">
        ${galleryDl.found ? '<option value="gallery-dl">gallery-dl — images, most sites</option>' : ''}
        ${ytDlp.found ? '<option value="yt-dlp">yt-dlp — video sites</option>' : ''}
      </select></div>
      <div class="field-hint">Metadata sidecars are merged in when the tool writes them. The download runs on this machine; the archive stays local.</div>` : `
      <div class="field-hint" style="margin-top:10px">gallery-dl: <code>pip install gallery-dl</code><br>yt-dlp: <code>pip install yt-dlp</code></div>`}
    </div>
    <div class="modal-foot"><button class="btn" data-close>Cancel</button>${anyFound ? '<button class="btn btn-primary" id="uGo">Download</button>' : ''}</div>`, 'small');

  if (!anyFound) return;
  $('#uGo').addEventListener('click', async () => {
    const button = $('#uGo');
    const url = $('#uUrl').value.trim();
    if (!url) return toast('Paste a link first', 'error');
    button.disabled = true; button.textContent = 'Downloading…';
    $('#uUrl').disabled = true; $('#uTool').disabled = true;
    try {
      const result = await api('/api/import-url', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ url, tool: $('#uTool').value }),
      });
      closeModal();
      const parts = [`Imported ${result.imported} file${result.imported === 1 ? '' : 's'}`];
      if (result.duplicates) parts.push(`${result.duplicates} duplicate${result.duplicates === 1 ? '' : 's'} skipped`);
      if (result.errors && result.errors.length) parts.push(`${result.errors.length} failed`);
      toast(parts.join(', '), result.imported ? 'success' : 'error');
      if (result.warning) toast(result.warning, 'error');
      await load();
    } catch (error) {
      toast(error.message, 'error');
      button.disabled = false; button.textContent = 'Download';
      $('#uUrl').disabled = false; $('#uTool').disabled = false;
    }
  });
}

/* ------------------------------------------------------------------ */
/* Folder import & browsers                                            */
/* ------------------------------------------------------------------ */

let folderPath = '';

function openFolderImportModal() {
  showModal(`
    ${modalHead('Import from folder')}
    <div class="modal-body">
      <div class="field"><label for="fPath">Folder on this PC</label>
        <div class="browser-path"><input type="text" id="fPath" value="${esc(folderPath)}" placeholder="C:\\Users\\You\\Pictures\\Fanart">
        <button class="btn btn-sm" id="browseBtn">Browse…</button></div></div>
      <label class="checkbox-row"><input type="checkbox" id="fRecursive" checked> Include subfolders</label>
      <label class="checkbox-row"><input type="checkbox" id="fMove"> Move files instead of copying <span style="color:var(--muted-2)">(deletes originals)</span></label>
      <div class="field-row" style="margin-top:16px">
        <div class="field"><label for="fFandom">Series override</label><input type="text" id="fFandom" placeholder="Uses folder name if blank"></div>
        <div class="field"><label for="fArtist">Artist override</label><input type="text" id="fArtist" placeholder="Optional"></div>
      </div>
      <div class="field"><label for="fTags">Tags to apply <span style="text-transform:none;font-weight:400">(comma separated)</span></label><input type="text" id="fTags"></div>
      <div class="field-hint">Subfolder names become the series. Already-imported files and exact duplicates are skipped.</div>
    </div>
    <div class="modal-foot"><button class="btn" data-close>Cancel</button><button class="btn btn-primary" id="doFolderImport">Import media</button></div>`, 'small');

  $('#browseBtn').addEventListener('click', () => openBrowserModal($('#fPath').value, (path) => {
    openFolderImportModal(); $('#fPath').value = path; folderPath = path;
  }));
  $('#doFolderImport').addEventListener('click', async () => {
    const button = $('#doFolderImport'); button.disabled = true; button.textContent = 'Scanning…';
    try {
      const result = await api('/api/import-folder', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          path: $('#fPath').value.trim(), recursive: $('#fRecursive').checked, move: $('#fMove').checked,
          fandom: $('#fFandom').value, artist: $('#fArtist').value, tags: $('#fTags').value.split(','),
        }),
      });
      folderPath = $('#fPath').value.trim();
      closeModal();
      toast(`Imported ${result.imported}, skipped ${result.skipped}, duplicates ${result.duplicates}`, 'success');
      await load();
    } catch (error) {
      toast(error.message, 'error'); button.disabled = false; button.textContent = 'Import media';
    }
  });
}

async function openBrowserModal(startPath = '', onSelect = null) {
  let current = startPath;
  showModal(`
    ${modalHead('Choose a folder')}
    <div class="modal-body">
      <div class="browser-path"><input type="text" id="bPath" value="${esc(current)}" placeholder="Leave blank to see drives">
      <button class="btn btn-sm" id="bGo">Go</button></div>
      <div class="browser-list" id="bList"><div class="loading">Loading…</div></div>
    </div>
    <div class="modal-foot"><button class="btn" data-close>Cancel</button><button class="btn btn-primary" id="bSelect">Use this folder</button></div>`, 'small');
  const list = async () => {
    try {
      const data = await api(`/api/browse?path=${encodeURIComponent(current)}`);
      current = data.current; $('#bPath').value = current;
      const rows = [];
      if (data.parent) rows.push(`<div class="browser-row" data-path="${esc(data.parent)}"><span class="ico">↰</span> .. (parent)</div>`);
      data.dirs.forEach((d) => rows.push(`<div class="browser-row" data-path="${esc(d.path)}"><span class="ico">📁</span> ${esc(d.name)}</div>`));
      data.files.forEach((f) => rows.push(`<div class="browser-row file"><span class="ico">▧</span> ${esc(f.name)}</div>`));
      $('#bList').innerHTML = rows.length ? rows.join('') : '<div class="filter-empty">No subfolders here</div>';
      $$('[data-path]', $('#bList')).forEach((row) => row.addEventListener('click', () => { current = row.dataset.path; list(); }));
    } catch (error) { $('#bList').innerHTML = `<div class="empty-state" style="padding:30px"><p>${esc(error.message)}</p></div>`; }
  };
  $('#bGo').addEventListener('click', () => { current = $('#bPath').value.trim(); list(); });
  $('#bPath').addEventListener('keydown', (e) => { if (e.key === 'Enter') { current = $('#bPath').value.trim(); list(); } });
  $('#bSelect').addEventListener('click', () => {
    const chosen = $('#bPath').value.trim();
    if (onSelect) onSelect(chosen);
    else { openSettingsModal(); $('#sRoot').value = chosen; }
  });
  list();
}

/* ------------------------------------------------------------------ */
/* Wiki pages                                                          */
/* ------------------------------------------------------------------ */

const WIKI_LABELS = { artist: 'Artists', copyright: 'Series / Copyright', character: 'Characters', general: 'General tags' };

function wikiSearchToken(type, name) {
  const slug = String(name || '').trim().replace(/\s+/g, '_');
  if (type === 'artist') return `artist:${slug}`;
  if (type === 'copyright') return `series:${slug}`;
  if (type === 'character') return `char:${slug}`;
  return `tag:${slug}`;
}

function renderWikiIndex(container) {
  const q = state.wikiSearch.trim().toLowerCase();
  const entries = (state.wiki || []).filter((entry) => !q ||
    entry.name.toLowerCase().includes(q) ||
    (entry.aliases || []).some((a) => String(a).toLowerCase().includes(q)) ||
    String(entry.notes || '').toLowerCase().includes(q));
  const groups = { artist: [], copyright: [], character: [], general: [] };
  entries.forEach((entry) => (groups[entry.type] || groups.general).push(entry));
  for (const list of Object.values(groups)) list.sort((a, b) => b.total - a.total || a.name.localeCompare(b.name));

  container.innerHTML = `
    <div class="wiki-index">
      <div class="wiki-toolbar">
        <input type="search" id="wikiSearch" class="wiki-search" placeholder="Search wiki pages, aliases, notes…" value="${esc(state.wikiSearch)}">
        <button class="btn btn-primary" id="wikiCreate">＋ New page</button>
      </div>
      ${entries.length ? Object.entries(groups).map(([type, list]) => list.length ? `
        <section class="wiki-group">
          <h2 class="wiki-group-title"><span class="filter-dot ${type}"></span> ${WIKI_LABELS[type]} <small>${list.length}</small></h2>
          <div class="wiki-cards">
            ${list.map((entry) => `
              <button class="wiki-card" data-wiki-open="${esc(entry.id)}">
                <span class="wiki-card-name">${esc(entry.name)}</span>
                <span class="wiki-card-meta">${entry.total} item${entry.total === 1 ? '' : 's'}${entry.aliases?.length ? ` · ${entry.aliases.length} alias${entry.aliases.length === 1 ? '' : 'es'}` : ''}${entry.auto ? ' · stub' : ''}</span>
                ${entry.aliases?.length ? `<span class="wiki-card-alias">also: ${esc(entry.aliases.slice(0, 3).join(', '))}</span>` : ''}
              </button>`).join('')}
          </div>
        </section>` : '').join('') : `<div class="empty-state"><div class="empty-icon">📖</div><h2>No wiki pages yet</h2>
          <p>Wiki pages are created automatically when you add an artist, series or tag — or make one yourself.</p>
          <button class="btn btn-primary" id="wikiCreateEmpty">＋ New page</button></div>`}
    </div>`;

  const search = $('#wikiSearch');
  search.addEventListener('input', () => {
    state.wikiSearch = search.value;
    renderWikiIndex(container);
    const next = $('#wikiSearch');
    next.focus();
    next.setSelectionRange(next.value.length, next.value.length);
  });
  $('#wikiCreate')?.addEventListener('click', () => openWiki());
  $('#wikiCreateEmpty')?.addEventListener('click', () => openWiki());
  $$('[data-wiki-open]', container).forEach((button) => button.addEventListener('click', () => openWiki(button.dataset.wikiOpen)));
}

function openWikiByName(name, type = 'general') {
  if (!name) return toast('Enter a name first', 'error');
  const needle = name.toLowerCase().replace(/^@/, '');
  const hit = (state.wiki || []).find((entry) => entry.name.toLowerCase() === needle ||
    (entry.aliases || []).some((alias) => String(alias).toLowerCase().replace(/^@/, '') === needle));
  if (hit) return openWiki(hit.id);
  return openWiki(null, { name, type, aliases: name.startsWith('@') ? [name.slice(1)] : [] });
}

async function openWiki(id = null, draft = null) {
  let entry;
  let related = [];
  if (id) {
    try {
      const data = await api(`/api/wiki/${encodeURIComponent(id)}`);
      entry = data.entry;
      related = data.items || [];
    } catch (error) { toast(error.message, 'error'); return; }
  } else {
    entry = draft || { name: '', type: 'general', aliases: [], links: [], notes: '' };
  }
  const isNew = !id;

  showModal(`
    ${modalHead(isNew ? 'New wiki page' : 'Wiki page')}
    <div class="modal-body">
      ${entry.auto ? '<div class="wiki-stub-note">✦ Auto-created stub — add details to finish it.</div>' : ''}
      <div class="field-row">
        <div class="field"><label for="wName">Canonical name</label><input type="text" id="wName" value="${esc(entry.name)}" placeholder="Name used in tags"></div>
        <div class="field"><label for="wType">Type</label><select id="wType">
          ${Object.entries(WIKI_LABELS).map(([value, label]) => `<option value="${value}" ${entry.type === value ? 'selected' : ''}>${label}</option>`).join('')}
        </select></div>
      </div>
      <div class="field"><label for="wAliases">Other names / handles <span style="text-transform:none;font-weight:400">(comma separated)</span></label>
        <input type="text" id="wAliases" value="${esc((entry.aliases || []).join(', '))}" placeholder="@handle, alternate name"></div>
      <div class="field"><label for="wImplications">Tag implications <span style="text-transform:none;font-weight:400">(comma separated)</span></label>
        <input type="text" id="wImplications" value="${esc((entry.implications || []).join(', '))}" placeholder="series name, related tag">
        <div class="field-hint">When an item carries this tag, suggest these tags — never applied automatically.</div></div>
      <div class="field"><label for="wLinks">Links <span style="text-transform:none;font-weight:400">(one per line: URL | label)</span></label>
        <textarea id="wLinks" rows="2" placeholder="https://x.com/artist | Twitter/X">${esc((entry.links || []).map((link) => `${link.url}${link.label ? ` | ${link.label}` : ''}`).join('\n'))}</textarea></div>
      <div class="field"><label for="wNotes">Notes</label>
        <textarea id="wNotes" rows="5" placeholder="Bio, group, style, things to remember…">${esc(entry.notes || '')}</textarea></div>
      ${!isNew ? `
      <div class="detail-section-title">ARTWORK (${related.length})</div>
      ${related.length ? `<div class="wiki-gallery">${related.slice(0, 24).map((item) => `
        <button class="wiki-gallery-item" data-wiki-item="${esc(item.id)}" title="${esc(item.title || item.filename)}">${thumbHtml(item)}</button>`).join('')}</div>` : '<div class="filter-empty">No artwork yet.</div>'}
      <button class="btn btn-sm" id="wViewArt" style="margin-top:8px">▦ View all artwork</button>` : ''}
    </div>
    <div class="modal-foot">
      ${!isNew ? '<button class="btn btn-danger" id="wDelete">Delete page</button>' : ''}
      <button class="btn" data-close>Cancel</button>
      <button class="btn btn-primary" id="wSave">${isNew ? 'Create' : 'Save'}</button>
    </div>`, 'small');

  $$('[data-wiki-item]', $('#modalRoot')).forEach((button) => button.addEventListener('click', async () => {
    const itemId = button.dataset.wikiItem;
    if (!state.items.some((item) => item.id === itemId)) {
      state.search = ''; $('#searchInput').value = '';
      await load();
    }
    closeModal();
    openDetail(itemId);
  }));

  if (!isNew) {
    $('#wViewArt').addEventListener('click', async () => {
      state.search = wikiSearchToken(entry.type, entry.name);
      state.view = 'all';
      $('#searchInput').value = state.search;
      closeModal();
      await load();
    });
    $('#wDelete').addEventListener('click', async () => {
      if (!confirm(`Delete the wiki page for “${entry.name}”? Artwork stays in the archive.`)) return;
      try {
        await api(`/api/wiki/${encodeURIComponent(id)}`, { method: 'DELETE' });
        closeModal();
        toast('Wiki page deleted', 'success');
        await load();
      } catch (error) { toast(error.message, 'error'); }
    });
  }

  $('#wSave').addEventListener('click', async () => {
    const payload = {
      name: $('#wName').value.trim(), type: $('#wType').value,
      aliases: $('#wAliases').value.split(','), links: $('#wLinks').value,
      implications: $('#wImplications').value.split(','),
      notes: $('#wNotes').value,
    };
    if (!payload.name) return toast('Enter a name', 'error');
    try {
      const result = await api(isNew ? '/api/wiki' : `/api/wiki/${encodeURIComponent(id)}`, {
        method: isNew ? 'POST' : 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      });
      closeModal();
      toast(isNew ? 'Wiki page created' : 'Wiki page saved', 'success');
      await load();
      openWiki(result.entry.id);
    } catch (error) { toast(error.message, 'error'); }
  });
}

/* ------------------------------------------------------------------ */
/* Collections & tag manager                                           */
/* ------------------------------------------------------------------ */

function openCollectionManager() {
  const renderRows = () => {
    $('#collectionRows').innerHTML = (state.collections || []).map((c) => `
      <div class="collection-card" data-cid="${esc(c.id)}">
        <span style="color:var(--gold)">◆</span>
        <input type="text" value="${esc(c.name)}" data-col-name="${esc(c.id)}">
        <button class="btn btn-sm" data-col-save="${esc(c.id)}">Rename</button>
        <button class="btn btn-sm btn-danger" data-col-del="${esc(c.id)}">Delete</button>
      </div>`).join('') || '<div class="filter-empty">No collections yet.</div>';
    $$('[data-col-save]').forEach((b) => b.addEventListener('click', async () => {
      const input = $(`[data-col-name="${b.dataset.colSave}"]`);
      await api(`/api/collections/${b.dataset.colSave}`, {
        method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ name: input.value }),
      });
      await load(); openCollectionManager(); toast('Collection renamed', 'success');
    }));
    $$('[data-col-del]').forEach((b) => b.addEventListener('click', async () => {
      if (!confirm('Delete this collection? Items stay in the archive.')) return;
      await api(`/api/collections/${b.dataset.colDel}`, { method: 'DELETE' });
      if (state.collection === b.dataset.colDel) state.collection = null;
      await load(); openCollectionManager(); toast('Collection deleted', 'success');
    }));
  };
  showModal(`
    ${modalHead('Collections / pools')}
    <div class="modal-body">
      <div class="field"><label for="newCollection">New collection</label>
        <div class="browser-path"><input type="text" id="newCollection" placeholder="e.g. Favorite artists">
        <button class="btn btn-sm" id="createCollection">Create</button></div></div>
      <div id="collectionRows"></div>
    </div>
    <div class="modal-foot"><button class="btn" data-close>Done</button></div>`, 'small');
  renderRows();
  $('#createCollection').addEventListener('click', async () => {
    const name = $('#newCollection').value.trim();
    if (!name) return toast('Enter a name', 'error');
    await api('/api/collections', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ name }) });
    $('#newCollection').value = '';
    await load(); openCollectionManager(); toast('Collection created', 'success');
  });
}

function openTagManager() {
  showModal(`
    ${modalHead('Tag categories')}
    <div class="modal-body">
      <div class="field-hint" style="margin-bottom:12px">Tags are colored by category here and in search. Artist and series tags are detected automatically; set characters and general tags manually.</div>
      <div id="tagRows">
        ${(state.stats.tags || []).map((t) => `
          <div class="tag-manager-row">
            <span>${esc(t.name)} <small style="color:var(--muted-2)">(${t.total})</small></span>
            <select data-tag-cat="${esc(t.name)}">
              ${['artist', 'copyright', 'character', 'general'].map((c) => `<option value="${c}" ${t.category === c ? 'selected' : ''}>${CATEGORY_LABELS[c]}</option>`).join('')}
            </select>
            <button class="btn btn-sm" data-tag-save="${esc(t.name)}">Save</button>
          </div>`).join('') || '<div class="filter-empty">No tags yet.</div>'}
      </div>
    </div>
    <div class="modal-foot"><button class="btn" data-close>Done</button></div>`, 'small');
  $$('[data-tag-save]').forEach((b) => b.addEventListener('click', async () => {
    const tag = b.dataset.tagSave;
    const category = $(`[data-tag-cat="${tag}"]`).value;
    await api('/api/tags/category', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ tag, category }) });
    await load(); openTagManager(); toast(`“${tag}” set to ${category}`, 'success');
  }));
}

function openSearchHelp() {
  showModal(`
    ${modalHead('Search syntax')}
    <div class="modal-body">
      <div class="syntax-grid">
        <code>char:name</code><span>Character tags (category-set in Tag Manager)</span>
        <code>artist:name</code><span>Artist name or artist tag</span>
        <code>series:name</code><span>Series / copyright (also <code>copy:</code>, <code>fandom:</code>)</span>
        <code>tag:name</code><span>Any tag (also <code>general:</code>)</span>
        <code>rating:s / q / e</code><span>Safe / suggestive / explicit</span>
        <code>fav:yes</code><span>Favorites only</span>
        <code>collection:id</code><span>Items in a collection</span>
        <code>source:x.com</code><span>Source link, handle or author</span>
        <code>after:2024-01-15</code><span>Added on or after a date (also <code>since:</code>)</span>
        <code>before:2024-06-01</code><span>Added on or before a date (also <code>until:</code>)</span>
        <code>size:&gt;5mb</code><span>File size with <code>&gt;</code>, <code>&gt;=</code>, <code>&lt;</code>, <code>&lt;=</code> (kb/mb/gb)</span>
        <code>-word</code><span>Exclude a tag or term</span>
        <code>"two words"</code><span>Search an exact phrase</span>
      </div>
      <div class="field-hint" style="margin-top:16px">Combine freely, e.g. <code>series:sailor_moon char:sailor_moon -rating:e</code> or <code>after:2024-01-01 size:&lt;10mb</code>. Plain words search titles, notes, filenames and tags.</div>
      <div class="detail-section-title" style="margin-top:20px">KEYBOARD</div>
      <div class="syntax-grid">
        <code>/</code><span>Jump to the search box</span>
        <code>← / →</code><span>Previous / next item (detail view)</span>
        <code>F</code><span>Toggle favorite (detail view)</span>
        <code>E</code><span>Show the file in its folder (detail view)</span>
        <code>Del</code><span>Delete the entry (detail view)</span>
        <code>Esc</code><span>Close any dialog</span>
      </div>
    </div>
    <div class="modal-foot"><button class="btn btn-primary" data-close>Got it</button></div>`, 'small');
}

/* ------------------------------------------------------------------ */
/* Duplicates report                                                   */
/* ------------------------------------------------------------------ */

async function openDuplicatesModal() {
  showModal(`
    ${modalHead('Duplicates')}
    <div class="modal-body" id="dupBody"><div class="filter-empty">Checking…</div></div>
    <div class="modal-foot">
      <button class="btn" id="dupScanBtn" style="display:none">Fingerprint missing images</button>
      <button class="btn btn-primary" data-close>Close</button>
    </div>`, 'wide');
  let data;
  try { data = await api('/api/duplicates'); }
  catch (e) {
    $('#dupBody').innerHTML = `<div class="filter-empty">Could not load the duplicate report: ${esc(e.message)}</div>`;
    return;
  }
  renderDupGroups(data);
  $('#dupScanBtn').addEventListener('click', async () => {
    const btn = $('#dupScanBtn');
    btn.disabled = true; btn.textContent = 'Fingerprinting…';
    try {
      const r = await api('/api/duplicates/scan', { method: 'POST' });
      data = await api('/api/duplicates');
      renderDupGroups(data);
      toast(`Fingerprinted ${r.scanned} image${r.scanned === 1 ? '' : 's'}`, 'success');
    } catch (e) { toast(e.message, 'error'); }
    finally { btn.disabled = false; btn.textContent = 'Fingerprint missing images'; }
  });
}

function renderDupGroups(data) {
  const scanBtn = $('#dupScanBtn');
  if (scanBtn) scanBtn.style.display = data.missing ? '' : 'none';
  const rows = (group) => group.items.map((it) => `
    <div class="dup-row${it.id === group.keepId ? ' keep' : ''}">
      <div class="dup-thumb">${thumbHtml(it)}</div>
      <div class="dup-meta">
        <button class="dup-name" data-dup-open="${esc(it.id)}" title="Open details">${esc(it.title || it.filename)}</button>
        <div class="dup-sub">${esc(it.filename)} · ${formatSize(it.size)}${it.width ? ` · ${it.width}×${it.height}` : ''}</div>
      </div>
      ${it.id === group.keepId ? `<span class="dup-keep">keep · ${esc(group.keepReason)}</span>` : ''}
    </div>`).join('');
  const section = (title, hint, list) => (list.length
    ? `<div class="dup-group"><div class="dup-group-head">${title}<span class="dup-count">${list.length}</span></div><div class="dup-group-hint">${hint}</div>${list.map(rows).join('')}</div>`
    : '');
  const html = section('Identical files', 'Byte-for-byte copies (same SHA-256 hash).', data.exact)
    + section('Near duplicates', 'Visually near-identical images — re-encodes, resizes or small crops.', data.near);
  $('#dupBody').innerHTML = html
    || `<div class="dup-empty">No duplicates found${data.missing ? ` — ${data.missing} image${data.missing === 1 ? '' : 's'} still need fingerprinting; use “Fingerprint missing images”.` : '.'}</div>`;
  $$('#dupBody [data-dup-open]').forEach((el) => el.addEventListener('click', () => {
    const id = el.dataset.dupOpen;
    if (!state.items.some((i) => i.id === id)) {
      toast('That item is hidden by the current filter', 'error');
      return;
    }
    openDetail(id);
  }));
}

/* ------------------------------------------------------------------ */
/* SauceNAO find-source                                                */
/* ------------------------------------------------------------------ */

function openFindSourceModal(item) {
  showModal(`
    ${modalHead('Send to SauceNAO?')}
    <div class="modal-body">
      <p style="margin:0 0 10px;line-height:1.5;color:var(--text)">
        Art Archive will ask <strong>saucenao.com</strong> — a third-party reverse-image service —
        where “${esc(item.title || item.filename)}” came from.</p>
      <div class="info-line"><span>File</span><span>${esc(item.filename)}</span></div>
      <div class="info-line"><span>Size</span><span>${formatSize(item.size)}${item.width && item.height ? ` · ${item.width}×${item.height}` : ''}</span></div>
      ${item.sourceUrl ? `
      <label class="checkbox-row" style="margin-top:12px">
        <input type="checkbox" id="srcUseUrl"> Search by original link instead (no upload)
      </label>
      <div class="field-hint" style="margin:-4px 0 0 24px">${esc(item.sourceUrl)}</div>` : ''}
      <div class="field-hint">The file leaves this machine and is handled under SauceNAO's terms.</div>
    </div>
    <div class="modal-foot">
      <button class="btn" data-close>Cancel</button>
      <button class="btn btn-primary" id="srcGo">🔎 Search SauceNAO</button>
    </div>`, 'small');

  $('#srcGo').addEventListener('click', async () => {
    const useUrl = !!$('#srcUseUrl')?.checked;
    const btn = $('#srcGo');
    btn.disabled = true;
    btn.textContent = 'Searching…';
    try {
      const data = await api('/api/find-source', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ id: item.id, useUrl }),
      });
      closeModal();
      openSourceResultsModal(item, data);
    } catch (error) {
      btn.disabled = false;
      btn.textContent = '🔎 Search SauceNAO';
      toast(error.message, 'error');
    }
  });
}

function openSourceResultsModal(item, data) {
  const rows = data.results.map((r) => `
    <div class="src-row">
      <div class="src-thumb">${r.thumbnail
        ? `<img src="${esc(r.thumbnail)}" alt="" loading="lazy" onerror="this.style.display='none'">`
        : '<div class="placeholder">▨</div>'}</div>
      <div class="src-meta">
        <div class="src-line1">
          <span class="src-sim">${r.similarity != null ? `${Number(r.similarity).toFixed(1)}%` : '—'}</span>
          <strong class="src-title">${esc(r.title || 'Untitled')}</strong>
        </div>
        <div class="src-sub">
          ${r.artist ? `by ${esc(r.artist)} · ` : ''}${r.source ? `${esc(r.source)} · ` : ''}${r.index ? `${esc(r.index)}` : ''}
        </div>
        ${r.extUrl ? `<a class="src-link" href="${esc(r.extUrl)}" target="_blank" rel="noopener noreferrer">Open source ↗</a>` : ''}
      </div>
    </div>`).join('');
  showModal(`
    ${modalHead(`SauceNAO results — ${esc(item.filename)}`)}
    <div class="modal-body">
      <div class="field-hint" style="margin-bottom:10px">
        ${data.resultsFound} match${data.resultsFound === 1 ? '' : 'es'} found${data.shortRemaining != null ? ` · ${data.shortRemaining} short API search${data.shortRemaining === 1 ? '' : 'es'} left today` : ''}.
        Click a result to open the original post.
      </div>
      ${rows || '<div class="src-empty">No matches found on SauceNAO.</div>'}
    </div>
    <div class="modal-foot"><button class="btn" data-close>Close</button></div>`, 'wide');
}

/* ------------------------------------------------------------------ */
/* Settings                                                            */
/* ------------------------------------------------------------------ */

function openSettingsModal() {
  const c = state.config;
  const sqliteOk = state.sqliteAvailable !== false;
  showModal(`
    ${modalHead('Settings')}
    <div class="modal-body">
      <div class="field"><label for="sRoot">Archive folder</label>
        <div class="browser-path"><input type="text" id="sRoot" value="${esc(c.archiveRoot || 'archive')}" placeholder="archive">
        <button class="btn btn-sm" id="sBrowse">Browse…</button></div>
        <div class="field-hint">Relative paths are next to the app. Absolute paths can point to another drive.</div></div>
      <div class="field"><label for="sTemplate">Folder layout</label><input type="text" id="sTemplate" value="${esc(c.organizeTemplate || '')}">
        <div class="field-hint">Tokens: <code>{fandom}</code> <code>{artist}</code> <code>{title}</code> <code>{tag}</code> <code>{name}</code> <code>{ext}</code> <code>{filename}</code> <code>{year}</code> <code>{date}</code> <code>{type}</code> <code>{contentRating}</code></div></div>
      <div class="field-row">
        <div class="field"><label for="sFandom">Default series</label><input type="text" id="sFandom" value="${esc(c.defaultFandom || '')}"></div>
        <div class="field"><label for="sArtist">Default artist</label><input type="text" id="sArtist" value="${esc(c.defaultArtist || '')}"></div>
      </div>
      <div class="field-row">
        <div class="field"><label for="sRatingDefault">Default content rating</label><select id="sRatingDefault">
          ${['safe', 'suggestive', 'explicit'].map((r) => `<option value="${r}" ${c.defaultContentRating === r ? 'selected' : ''}>${r}</option>`).join('')}</select></div>
        <div class="field"><label for="sDuplicates">Duplicate handling</label><select id="sDuplicates">
          <option value="skip" ${c.duplicateHandling !== 'rename' ? 'selected' : ''}>Skip exact duplicates</option>
          <option value="rename" ${c.duplicateHandling === 'rename' ? 'selected' : ''}>Keep both (rename)</option></select></div>
      </div>
      <div class="field"><label for="sBackend">Storage backend</label>
        <select id="sBackend">
          <option value="json" ${c.backend !== 'sqlite' ? 'selected' : ''}>JSON file — data/archive.json</option>
          <option value="sqlite" ${c.backend === 'sqlite' ? 'selected' : ''}${sqliteOk ? '' : ' disabled'}>SQLite database — data/archive.db${sqliteOk ? '' : ' (needs Node 22.5+)'}</option>
        </select>
        <div class="field-hint">Switching copies all current data to the new store. Automatic backups stay JSON either way.</div></div>
      <div class="field"><label for="sSources">Source folders <span style="text-transform:none;font-weight:400">(one per line, reference only)</span></label>
        <textarea id="sSources">${esc((c.sourceFolders || []).join('\n'))}</textarea></div>
      <div class="field"><label for="sSauceKey">SauceNAO API key <span style="text-transform:none;font-weight:400">(optional)</span></label>
        <input type="password" id="sSauceKey" value="${esc(c.saucenaoApiKey || '')}" autocomplete="off" placeholder="leave empty for anonymous search">
        <div class="field-hint">Used by “Find source” in the details panel. Free key from saucenao.com/user.php?page=search-api; without it requests are anonymous and rate-limited.</div></div>
      <div style="display:flex;gap:8px;flex-wrap:wrap;border-top:1px solid var(--border);padding-top:16px;margin-top:8px">
        <button class="btn" id="tagManagerBtn">🏷 Tag categories</button>
        <button class="btn" id="collectionManagerBtn">◆ Collections</button>
        <button class="btn" id="reorganizeBtn">↻ Reorganize files</button>
        <a class="btn" href="/api/backup" download>⬇ Download backup</a>
        <a class="btn" href="/api/export?format=json" download>⬇ Export JSON</a>
        <a class="btn" href="/api/export?format=csv" download>⬇ Export CSV</a>
        <button class="btn" id="importMetaBtn">⬆ Import metadata</button>
        <input type="file" id="importMetaFile" accept=".json,application/json" style="display:none">
      </div>
      <div class="field-hint" id="backupLine" style="margin-top:8px"></div>
    </div>
    <div class="modal-foot"><button class="btn" data-close>Cancel</button><button class="btn btn-primary" id="saveSettings">Save settings</button></div>`, 'small');

  $('#sBrowse').addEventListener('click', () => openBrowserModal($('#sRoot').value));
  $('#tagManagerBtn').addEventListener('click', openTagManager);
  $('#collectionManagerBtn').addEventListener('click', openCollectionManager);
  api('/api/backups').then(({ backups }) => {
    const line = $('#backupLine');
    if (!line) return;
    line.textContent = backups.length
      ? `${backups.length} automatic backup${backups.length === 1 ? '' : 's'} kept in data/backups (at most one per hour).`
      : 'Automatic backups are written to data/backups on saves — at most one per hour, newest kept.';
  }).catch(() => {});
  $('#saveSettings').addEventListener('click', async () => {
    try {
      const result = await api('/api/config', {
        method: 'PUT', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          archiveRoot: $('#sRoot').value.trim(), organizeTemplate: $('#sTemplate').value.trim(),
          defaultFandom: $('#sFandom').value.trim(), defaultArtist: $('#sArtist').value.trim(),
          defaultContentRating: $('#sRatingDefault').value, duplicateHandling: $('#sDuplicates').value,
          backend: $('#sBackend').value,
          sourceFolders: $('#sSources').value.split('\n').map((s) => s.trim()).filter(Boolean),
          saucenaoApiKey: $('#sSauceKey').value.trim(),
        }),
      });
      state.config = result.config; closeModal(); toast('Settings saved', 'success'); await load();
    } catch (error) { toast(error.message, 'error'); }
  });
  $('#reorganizeBtn').addEventListener('click', async () => {
    if (!confirm('Move all archived files to match the current folder layout?')) return;
    try {
      const result = await api('/api/reorganize', { method: 'POST' });
      toast(`Moved ${result.moved} files`, 'success'); await load();
    } catch (error) { toast(error.message, 'error'); }
  });
  $('#importMetaBtn').addEventListener('click', () => $('#importMetaFile').click());
  $('#importMetaFile').addEventListener('change', async () => {
    const file = $('#importMetaFile').files[0];
    if (!file) return;
    if (!confirm('Merge metadata from this file? Matching items get their metadata refreshed, untracked files are adopted, and nothing on disk is moved or deleted.')) {
      $('#importMetaFile').value = '';
      return;
    }
    try {
      const result = await api('/api/import-metadata', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: await file.text(),
      });
      toast(`Imported: ${result.itemsAdded} added, ${result.itemsUpdated} updated, ${result.itemsSkipped} skipped`, 'success');
      closeModal();
      await load();
    } catch (error) { toast(error.message, 'error'); }
    finally { $('#importMetaFile').value = ''; }
  });
}

/* ------------------------------------------------------------------ */
/* Events                                                              */
/* ------------------------------------------------------------------ */

$$('.nav-item').forEach((b) => b.addEventListener('click', () => {
  Object.assign(state, { view: b.dataset.view, tag: null, fandom: null, artist: null, character: null, collection: null });
  load();
}));

for (const [selector, key] of [
  ['#collectionList', 'collection'], ['#fandomList', 'fandom'], ['#characterList', 'character'],
  ['#artistFilterList', 'artist'], ['#tagList', 'tag'],
]) {
  $(selector).addEventListener('click', (event) => {
    const wikiButton = event.target.closest('[data-wiki-name]');
    if (wikiButton) {
      openWikiByName(wikiButton.dataset.wikiName, wikiButton.dataset.wikiType);
      return;
    }
    const button = event.target.closest('[data-filter-value]');
    if (!button) return;
    const value = button.dataset.filterValue;
    for (const other of ['collection', 'fandom', 'character', 'artist', 'tag']) {
      if (other !== key) state[other] = null;
    }
    state[key] = state[key] === value && key !== 'collection' ? null : value;
    load();
  });
}

$('#activeFilters').addEventListener('click', (event) => {
  const button = event.target.closest('[data-clear]');
  if (!button) return;
  const type = button.dataset.clear;
  if (type === 'search') { state.search = ''; $('#searchInput').value = ''; }
  else if (type === 'minRating') { state.minRating = 0; $('#ratingFilter').value = '0'; }
  else state[type] = null;
  load();
});

let searchTimer;
$('#searchInput').addEventListener('input', (event) => {
  clearTimeout(searchTimer);
  state.search = event.target.value;
  searchTimer = setTimeout(load, 250);
  updateAutocomplete();
});
$('#searchInput').addEventListener('keyup', (event) => {
  if (['ArrowDown', 'ArrowUp', 'Enter', 'Escape'].includes(event.key)) {
    const box = $('#autocomplete');
    const rows = $$('.ac-row', box);
    if (!box.classList.contains('show') || !rows.length) return;
    if (event.key === 'Escape') { box.classList.remove('show'); return; }
    event.preventDefault();
    if (event.key === 'ArrowDown') state.acIndex = (state.acIndex + 1) % rows.length;
    else if (event.key === 'ArrowUp') state.acIndex = (state.acIndex - 1 + rows.length) % rows.length;
    else if (event.key === 'Enter') return applyAutocomplete(rows[Math.max(0, state.acIndex)].dataset.value);
    rows.forEach((r, i) => r.classList.toggle('focus', i === state.acIndex));
  } else updateAutocomplete();
});
$('#searchInput').addEventListener('blur', () => setTimeout(() => $('#autocomplete').classList.remove('show'), 150));
$('#clearSearch').addEventListener('click', () => { state.search = ''; $('#searchInput').value = ''; load(); });

$('#sortSelect').addEventListener('change', (e) => { state.sort = e.target.value; load(); });
$('#ratingFilter').addEventListener('change', (e) => { state.minRating = Number(e.target.value); load(); });
$('#contentRatingFilter').addEventListener('change', (e) => { state.contentRating = e.target.value; load(); });
$$('.view-btn').forEach((b) => b.addEventListener('click', () => {
  state.layout = b.dataset.layout;
  localStorage.setItem('aa-layout', state.layout);
  renderToolbar(); renderContent();
}));
$('#selectModeBtn').addEventListener('click', () => {
  state.selectMode = !state.selectMode;
  if (!state.selectMode) state.selection.clear();
  renderToolbar(); renderBulkBar(); renderContent();
});
$('#searchHelp').addEventListener('click', openSearchHelp);
$('#openDuplicates').addEventListener('click', openDuplicatesModal);
$('#addCollection').addEventListener('click', openCollectionManager);
$('#manageTags').addEventListener('click', openTagManager);

$('#content').addEventListener('change', (event) => {
  const box = event.target.closest('[data-select]');
  if (!box) return;
  if (box.checked) state.selection.add(box.dataset.select);
  else state.selection.delete(box.dataset.select);
  renderToolbar(); renderBulkBar();
});

$('#content').addEventListener('click', (event) => {
  const fav = event.target.closest('[data-fav]');
  if (fav) {
    event.stopPropagation();
    api('/api/favorite', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ id: fav.dataset.fav }) })
      .then(load).catch((e) => toast(e.message, 'error'));
    return;
  }
  const tag = event.target.closest('[data-search-tag]');
  if (tag) {
    event.stopPropagation();
    state.search = `tag:"${tag.dataset.searchTag}"`;
    $('#searchInput').value = state.search;
    load();
    return;
  }
  if (event.target.closest('[data-select]')) return;
  const card = event.target.closest('[data-id]');
  if (card && !state.selectMode) openDetail(card.dataset.id);
});

$('#uploadBtn').addEventListener('click', openUploadModal);
$('#folderImportBtn').addEventListener('click', () => openFolderImportModal());
$('#linkImportBtn').addEventListener('click', openLinkImportModal);
$('#urlImportBtn').addEventListener('click', openUrlImportModal);
$('#openSettings').addEventListener('click', openSettingsModal);
$('#mobileMenu').addEventListener('click', () => $('#sidebar').classList.toggle('open'));
async function toggleDetailFavorite() {
  const box = $('#dFavorite');
  if (!box || !detailId) return;
  const next = !box.checked;
  box.checked = next;
  try {
    await api('/api/favorite', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ id: detailId, value: next }) });
    const item = state.items.find((i) => i.id === detailId);
    if (item) item.favorite = next;
    if (state.stats) state.stats.favorites = Math.max(0, (state.stats.favorites || 0) + (next ? 1 : -1));
    renderNav(); renderToolbar(); renderContent();
    toast(next ? 'Added to favorites' : 'Removed from favorites', 'success');
  } catch (error) {
    box.checked = !next;
    toast(error.message, 'error');
  }
}

async function revealDetailItem() {
  if (!detailId) return;
  try {
    await api('/api/reveal', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ id: detailId }) });
  } catch (error) { toast(error.message, 'error'); }
}

document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape') { closeModal(); return; }
  const target = event.target;
  const typing = target instanceof HTMLElement
    && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.tagName === 'SELECT' || target.isContentEditable);
  if (typing || event.ctrlKey || event.metaKey || event.altKey) return;
  if (event.key === '/') {
    event.preventDefault();
    const input = $('#searchInput');
    input.focus();
    input.select();
    return;
  }
  if (!detailGo || !detailId) return;
  if (event.key === 'ArrowLeft') { event.preventDefault(); detailGo(-1); return; }
  if (event.key === 'ArrowRight') { event.preventDefault(); detailGo(1); return; }
  const key = event.key.toLowerCase();
  if (key === 'f') { toggleDetailFavorite(); return; }
  if (key === 'e') { revealDetailItem(); return; }
  if (event.key === 'Delete') {
    event.preventDefault();
    const deleteBtn = $('#deleteBtn');
    if (deleteBtn) deleteBtn.click();
  }
});

load();
