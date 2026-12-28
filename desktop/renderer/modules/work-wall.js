/* Work wall: everything Modesty has made, from every chat, shown as the pieces themselves.
 * Reads the asset record (/api/assets). A tile opens its piece on the stage beside the chat
 * that made it. */
(function initWorkWall(root) {
  'use strict';

  const FILTERS = [
    ['all', 'All'], ['page', 'Pages'], ['picture', 'Pictures'], ['document', 'Documents'],
    ['sound', 'Sound'], ['video', 'Video'], ['model', '3D'], ['diagram', 'Diagrams'], ['pinned', '★ Pinned'],
  ];
  const PAGE_SIZE = 60;
  const FRAME_W = 1280;
  const MAX_THUMB_BYTES = 24 * 1024 * 1024;
  const TEXT_CACHE_MAX = 48;
  const DAY = 86400000;

  // ── Pure helpers (also used by the tests) ────────────────────────────────

  function groupLabel(group) {
    return ({
      page: 'Page', picture: 'Picture', document: 'Document', sound: 'Sound', video: 'Video',
      model: '3D model', diagram: 'Diagram', data: 'Data', file: 'File',
    })[group] || 'File';
  }

  function startOfDay(d) {
    return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  }

  /** "today", "yesterday", "Tue", "Dec 3" or "Dec 3, 2025". */
  function relDay(iso, now = new Date()) {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return '';
    const days = Math.round((startOfDay(now) - startOfDay(d)) / DAY);
    if (days <= 0) return 'today';
    if (days === 1) return 'yesterday';
    if (days < 7) return d.toLocaleDateString([], { weekday: 'short' });
    const sameYear = d.getFullYear() === now.getFullYear();
    return d.toLocaleDateString([], sameYear ? { month: 'short', day: 'numeric' } : { month: 'short', day: 'numeric', year: 'numeric' });
  }

  /** Heading for the stretch of time a piece belongs to. */
  function sectionLabel(iso, now = new Date()) {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return 'Earlier';
    const days = Math.round((startOfDay(now) - startOfDay(d)) / DAY);
    if (days < 7) return 'This week';
    if (d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth()) return 'Earlier this month';
    const sameYear = d.getFullYear() === now.getFullYear();
    return d.toLocaleDateString([], sameYear ? { month: 'long' } : { month: 'long', year: 'numeric' });
  }

  /** Newest-first assets split into runs that share a heading. */
  function groupSections(assets, now = new Date()) {
    const out = [];
    for (const a of assets || []) {
      const label = sectionLabel(a.updated_at, now);
      const last = out[out.length - 1];
      if (last && last.label === label) last.items.push(a);
      else out.push({ label, items: [a] });
    }
    return out;
  }

  /** "Page · v3 · today" */
  function tileMeta(asset, now = new Date()) {
    const bits = [groupLabel(asset?.group)];
    if ((asset?.version_count || 1) > 1) bits.push(`v${asset.version_count}`);
    const when = relDay(asset?.updated_at, now);
    if (when) bits.push(when);
    return bits.join(' · ');
  }

  /** Tile size: the newest piece is large, documents stand tall. */
  function tileSpan(asset, index, featured) {
    if (featured && index === 0) return 'hero';
    if (asset?.group === 'document') return 'tall';
    return '';
  }

  /** How a tile shows its piece. */
  function thumbMode(asset) {
    const kind = asset?.kind;
    const mime = String(asset?.current?.mime || '');
    const size = Number(asset?.current?.size_bytes || 0);
    if (kind === 'html') return 'frame';
    if (kind === 'svg') return 'svg';
    if (kind === 'image') return size <= MAX_THUMB_BYTES ? 'image' : 'glyph';
    if (kind === 'audio') return 'wave';
    if ((kind === 'document' || kind === 'sdoc' || kind === 'data' || kind === 'file') && /^text\/|json/.test(mime) && size <= 2 * 1024 * 1024) return 'paper';
    return 'glyph';
  }

  /** Bar heights (18–100) that stay the same for the same piece. */
  function waveBars(seed, count = 28) {
    let h = 2166136261;
    const s = String(seed || 'modesty');
    for (let i = 0; i < s.length; i++) { h ^= s.charCodeAt(i); h = Math.imul(h, 16777619); }
    const out = [];
    for (let i = 0; i < count; i++) {
      h ^= h << 13; h ^= h >>> 17; h ^= h << 5;
      const envelope = 0.45 + 0.55 * Math.sin((Math.PI * (i + 0.5)) / count);
      out.push(Math.round(18 + ((h >>> 0) % 83) * envelope));
    }
    return out;
  }

  /** Query string for one page of the wall. */
  function listQuery(filter, search, offset = 0, limit = PAGE_SIZE) {
    const p = new URLSearchParams();
    if (filter === 'pinned') p.set('pinned', 'true');
    else if (filter && filter !== 'all') p.set('group', filter);
    const q = String(search || '').trim();
    if (q) p.set('q', q);
    p.set('limit', String(limit));
    if (offset) p.set('offset', String(offset));
    return p.toString();
  }

  /** The first lines of a text document, cleaned up for a tiny paper preview. */
  function paperExcerpt(text) {
    return String(text || '')
      .replace(/^---[\s\S]*?---\s*/, '')
      .split('\n')
      .map((l) => l.replace(/^#{1,6}\s+/, '').replace(/[*_`>]/g, '').trimEnd())
      .filter((l, i, arr) => l || (i > 0 && arr[i - 1]))
      .slice(0, 40)
      .join('\n')
      .slice(0, 1400);
  }

  const pure = { groupLabel, relDay, sectionLabel, groupSections, tileMeta, tileSpan, thumbMode, waveBars, listQuery, paperExcerpt, FILTERS };
  if (typeof module !== 'undefined' && module.exports) module.exports = pure;
  if (typeof window === 'undefined' || typeof document === 'undefined') return;

  // ── State ────────────────────────────────────────────────────────────────

  /* global escHtml, escAttr, apiFetch, switchView, selectSession, showToast */
  const esc = (s) => escHtml(s);
  const escA = (s) => escAttr(s);

  const st = {
    filter: 'all',
    search: '',
    assets: [],
    total: 0,
    phase: 'idle',       // idle | loading | ready | error
    loadSeq: 0,
    mounted: false,
    searchTimer: null,
  };
  const textCache = new Map();   // asset id + version -> text
  const blobUrls = new Map();    // asset id + version -> object URL
  const queue = [];
  let running = 0;
  let observer = null;
  let resizer = null;

  const view = () => document.getElementById('view-work');
  const isActive = () => document.body.dataset.activeView === 'work';
  const keyOf = (a) => `${a.id}:${a.version_count}`;
  const byId = (id) => st.assets.find((a) => a.id === id);

  // ── Thumbnails ───────────────────────────────────────────────────────────

  const GLYPHS = {
    model: '<svg viewBox="0 0 64 64" aria-hidden="true"><path d="M32 8 54 20v24L32 56 10 44V20z M10 20l22 12 22-12 M32 32v24 M32 8v24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/></svg>',
    diagram: '<svg viewBox="0 0 64 64" aria-hidden="true"><rect x="8" y="10" width="18" height="12" rx="3" fill="none" stroke="currentColor" stroke-width="1.6"/><rect x="38" y="26" width="18" height="12" rx="3" fill="none" stroke="currentColor" stroke-width="1.6"/><rect x="8" y="42" width="18" height="12" rx="3" fill="none" stroke="currentColor" stroke-width="1.6"/><path d="M26 16h8v16h4 M26 48h8V32" fill="none" stroke="currentColor" stroke-width="1.6"/></svg>',
    video: '<svg viewBox="0 0 64 64" aria-hidden="true"><rect x="8" y="14" width="48" height="36" rx="5" fill="none" stroke="currentColor" stroke-width="1.6"/><path d="M27 24v16l14-8z" fill="currentColor"/></svg>',
    document: '<svg viewBox="0 0 64 64" aria-hidden="true"><path d="M18 8h20l10 10v38H18z M38 8v10h10 M24 28h18 M24 36h18 M24 44h12" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/></svg>',
    file: '<svg viewBox="0 0 64 64" aria-hidden="true"><path d="M18 8h20l10 10v38H18z M38 8v10h10" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/></svg>',
  };

  function extOf(asset) {
    const m = /\.([a-z0-9]{1,5})$/i.exec(asset?.current?.file_path || '');
    return m ? m[1].toUpperCase() : '';
  }

  function glyphHtml(asset) {
    const g = GLYPHS[asset.group] || GLYPHS.file;
    const ext = extOf(asset);
    return `<div class="wall-glyph wall-glyph-${escA(asset.group)}">${g}${ext ? `<span>${esc(ext)}</span>` : ''}</div>`;
  }

  function waveHtml(asset) {
    const bars = waveBars(asset.current?.content_hash || asset.id).map((h) => `<i style="height:${h}%"></i>`).join('');
    return `<div class="wall-wave" aria-hidden="true">${bars}</div>`;
  }

  /** What a tile shows before (or instead of) its real content. */
  function placeholderHtml(asset) {
    const mode = thumbMode(asset);
    if (mode === 'wave') return waveHtml(asset);
    if (mode === 'glyph') return glyphHtml(asset);
    return '<div class="wall-wait" aria-hidden="true"></div>';
  }

  function rememberText(key, text) {
    textCache.set(key, text);
    while (textCache.size > TEXT_CACHE_MAX) textCache.delete(textCache.keys().next().value);
  }

  function fitFrames(scope) {
    (scope || view())?.querySelectorAll('.wall-frame').forEach((f) => {
      const box = f.parentElement;
      if (!box || !box.clientWidth) return;
      const scale = box.clientWidth / FRAME_W;
      f.style.transform = `scale(${scale})`;
      f.style.height = `${Math.ceil(box.clientHeight / scale)}px`;
    });
  }

  function paint(tile, asset, data) {
    const thumb = tile.querySelector('.wall-thumb');
    if (!thumb) return;
    const mode = thumbMode(asset);
    if (mode === 'frame') {
      const stage = window.StudioModules?.AssetStage;
      const doc = stage?.stageSrcdoc ? stage.stageSrcdoc(data, false) : '';
      thumb.innerHTML = `<iframe class="wall-frame" sandbox="allow-scripts" tabindex="-1" aria-hidden="true" scrolling="no" srcdoc="${escA(doc)}"></iframe>`;
      fitFrames(tile);
    } else if (mode === 'svg' || mode === 'image') {
      const img = document.createElement('img');
      img.className = `wall-img ${mode === 'svg' ? 'is-contain' : ''}`;
      img.alt = '';
      img.decoding = 'async';
      img.onerror = () => { thumb.innerHTML = glyphHtml(asset); };
      img.src = data;
      thumb.replaceChildren(img);
    } else if (mode === 'paper') {
      const paper = document.createElement('div');
      paper.className = 'wall-paper';
      paper.textContent = paperExcerpt(data);
      thumb.replaceChildren(paper);
    }
    tile.dataset.thumb = 'ready';
  }

  async function fetchThumb(asset) {
    const key = keyOf(asset);
    const mode = thumbMode(asset);
    if (mode === 'frame' || mode === 'paper') {
      if (textCache.has(key)) return textCache.get(key);
    } else if (blobUrls.has(key)) {
      return blobUrls.get(key);
    }
    const res = await apiFetch(`/api/assets/${encodeURIComponent(asset.id)}/content?version=${asset.version_count}`);
    if (!res.ok) throw new Error(String(res.status));
    if (mode === 'frame' || mode === 'paper') {
      const text = await res.text();
      rememberText(key, text);
      return text;
    }
    let blob = await res.blob();
    if (mode === 'svg') blob = new Blob([blob], { type: 'image/svg+xml' });
    const url = URL.createObjectURL(blob);
    blobUrls.set(key, url);
    return url;
  }

  function pump() {
    while (running < 3 && queue.length) {
      const tile = queue.shift();
      const asset = byId(tile.dataset.asset);
      if (!asset || !tile.isConnected || tile.dataset.thumb !== 'queued') continue;
      running++;
      tile.dataset.thumb = 'loading';
      const seq = st.loadSeq;
      fetchThumb(asset)
        .then((data) => { if (seq === st.loadSeq && tile.isConnected && tile.dataset.near === '1') paint(tile, asset, data); else if (tile.isConnected) tile.dataset.thumb = ''; })
        .catch(() => {
          if (!tile.isConnected) return;
          const thumb = tile.querySelector('.wall-thumb');
          if (thumb) thumb.innerHTML = glyphHtml(asset);
          tile.dataset.thumb = 'failed';
        })
        .finally(() => { running--; pump(); });
    }
  }

  function onSeen(entries) {
    for (const e of entries) {
      const tile = e.target;
      const asset = byId(tile.dataset.asset);
      if (!asset) continue;
      const mode = thumbMode(asset);
      if (mode === 'wave' || mode === 'glyph') continue;
      if (e.isIntersecting) {
        tile.dataset.near = '1';
        if (!tile.dataset.thumb) { tile.dataset.thumb = 'queued'; queue.push(tile); }
      } else {
        tile.dataset.near = '';
        // A live page costs memory and CPU; let go of it once it is well out of sight.
        if (mode === 'frame' && tile.dataset.thumb === 'ready') {
          const thumb = tile.querySelector('.wall-thumb');
          if (thumb) thumb.innerHTML = placeholderHtml(asset);
          tile.dataset.thumb = '';
        }
      }
    }
    pump();
  }

  function watchTiles() {
    const scroller = view()?.querySelector('.wall-scroll');
    if (!scroller) return;
    observer?.disconnect();
    observer = new IntersectionObserver(onSeen, { root: scroller, rootMargin: '500px 0px' });
    scroller.querySelectorAll('.wall-tile').forEach((t) => observer.observe(t));
    if (!resizer && typeof ResizeObserver !== 'undefined') {
      resizer = new ResizeObserver(() => fitFrames());
      resizer.observe(scroller);
    }
  }

  function dropThumbs() {
    observer?.disconnect();
    observer = null;
    queue.length = 0;
    for (const url of blobUrls.values()) { try { URL.revokeObjectURL(url); } catch {} }
    blobUrls.clear();
  }

  // ── Drawing ──────────────────────────────────────────────────────────────

  function tileHtml(asset, index, featured, now) {
    const span = tileSpan(asset, index, featured);
    const meta = tileMeta(asset, now);
    return `
      <article class="wall-tile ${span ? `is-${span}` : ''} wall-kind-${escA(asset.group)} ${asset.pinned ? 'is-pinned' : ''}" data-asset="${escA(asset.id)}">
        <button type="button" class="wall-open" data-wall-open="${escA(asset.id)}" aria-label="${escA(`${asset.title}, ${meta}`)}">
          <span class="wall-thumb">${placeholderHtml(asset)}</span>
          <span class="wall-cap">
            <span class="wall-name">${esc(asset.title)}</span>
            <span class="wall-meta">${esc(meta)}</span>
          </span>
        </button>
        <button type="button" class="wall-pin" data-wall-pin="${escA(asset.id)}" aria-pressed="${Boolean(asset.pinned)}"
          title="${asset.pinned ? 'Pinned: kept when its chat is deleted' : 'Pin: keep this when its chat is deleted'}"
          aria-label="${asset.pinned ? 'Unpin' : 'Pin'} ${escA(asset.title)}">★</button>
      </article>`;
  }

  function emptyHtml() {
    if (st.search.trim()) return `<div class="wall-empty"><strong>Nothing called “${esc(st.search.trim())}”.</strong><span>Try another word, or clear the search.</span></div>`;
    if (st.filter === 'pinned') return '<div class="wall-empty"><strong>Nothing pinned yet.</strong><span>Press ★ on a piece to keep it, even if its chat is deleted.</span></div>';
    if (st.filter !== 'all') return '<div class="wall-empty"><strong>None of these yet.</strong><span>Ask Modesty for one and it will hang here.</span></div>';
    return '<div class="wall-empty"><strong>The wall is bare.</strong><span>Ask Modesty for a page, a picture or a document. Each piece it makes hangs here.</span></div>';
  }

  function bodyHtml() {
    if (st.phase === 'error') {
      return '<div class="wall-empty"><strong>Could not load the wall.</strong><span>The gateway did not answer.</span><button type="button" class="stage-btn" data-wall-retry>Try again</button></div>';
    }
    if (st.phase === 'loading' && !st.assets.length) {
      return `<div class="wall-grid" aria-hidden="true">${['is-hero', '', '', 'is-tall', '', '', '', ''].map((c) => `<div class="wall-tile wall-ghost ${c}"></div>`).join('')}</div>`;
    }
    if (!st.assets.length) return emptyHtml();
    const now = new Date();
    const featured = st.filter === 'all' && !st.search.trim();
    const sections = groupSections(st.assets, now);
    const html = sections.map((sec, si) => `
      <section class="wall-section">
        <h3 class="wall-when">${esc(sec.label)}</h3>
        <div class="wall-grid">${sec.items.map((a, i) => tileHtml(a, i, featured && si === 0, now)).join('')}</div>
      </section>`).join('');
    const more = st.assets.length < st.total
      ? `<div class="wall-more"><button type="button" class="stage-btn" data-wall-more>Show more (${st.total - st.assets.length})</button></div>`
      : '';
    return html + more;
  }

  function countText() {
    if (st.phase !== 'ready') return '';
    return st.total === 1 ? '1 piece' : `${st.total} pieces`;
  }

  function mount() {
    const v = view();
    if (!v || st.mounted) return;
    v.innerHTML = `
      <div class="wall" id="work-wall">
        <header class="wall-head">
          <h2 class="wall-title">Pieces</h2>
          <div class="wall-chips" role="group" aria-label="Show">
            ${FILTERS.map(([k, label]) => `<button type="button" class="wall-chip" data-wall-filter="${k}" aria-pressed="false">${esc(label)}</button>`).join('')}
          </div>
          <span class="wall-sp"></span>
          <span class="wall-count" id="wall-count" aria-live="polite"></span>
          <input type="search" class="wall-search" id="wall-search" placeholder="Search by name" aria-label="Search work by name" autocomplete="off">
          <button type="button" class="stage-btn" data-wall-back title="Back to chat (Esc)">Back to chat</button>
        </header>
        <div class="wall-scroll" id="wall-scroll"></div>
      </div>`;
    st.mounted = true;

    v.addEventListener('click', (ev) => {
      const t = ev.target.closest?.('[data-wall-filter],[data-wall-open],[data-wall-pin],[data-wall-more],[data-wall-retry],[data-wall-back]');
      if (!t) return;
      if (t.dataset.wallFilter) { st.filter = t.dataset.wallFilter; load(); }
      else if (t.dataset.wallOpen) openPiece(byId(t.dataset.wallOpen));
      else if (t.dataset.wallPin) togglePin(byId(t.dataset.wallPin));
      else if (t.hasAttribute('data-wall-more')) load({ append: true });
      else if (t.hasAttribute('data-wall-retry')) load();
      else if (t.hasAttribute('data-wall-back')) switchView('chat');
    });
    v.querySelector('#wall-search').addEventListener('input', (ev) => {
      st.search = ev.target.value;
      clearTimeout(st.searchTimer);
      st.searchTimer = setTimeout(() => load(), 220);
    });
    v.addEventListener('keydown', (ev) => {
      if (ev.key !== 'Escape' || ev.defaultPrevented) return;
      const box = v.querySelector('#wall-search');
      if (document.activeElement === box && box.value) { box.value = ''; st.search = ''; load(); }
      else switchView('chat');
      ev.preventDefault();
    });
  }

  function render() {
    const v = view();
    if (!v || !st.mounted) return;
    v.querySelectorAll('[data-wall-filter]').forEach((b) => {
      const on = b.dataset.wallFilter === st.filter;
      b.classList.toggle('is-on', on);
      b.setAttribute('aria-pressed', String(on));
    });
    const count = v.querySelector('#wall-count');
    if (count) count.textContent = countText();
    const scroller = v.querySelector('#wall-scroll');
    scroller.innerHTML = bodyHtml();
    watchTiles();
  }

  // ── Loading and actions ──────────────────────────────────────────────────

  async function load({ append = false } = {}) {
    mount();
    const seq = ++st.loadSeq;
    const scroller = view()?.querySelector('#wall-scroll');
    const keepScroll = append && scroller ? scroller.scrollTop : 0;
    if (!append) { st.assets = []; st.total = 0; }
    st.phase = 'loading';
    if (!append) render();
    try {
      const res = await apiFetch(`/api/assets?${listQuery(st.filter, st.search, append ? st.assets.length : 0)}`);
      if (seq !== st.loadSeq) return;
      if (!res.ok) throw new Error(String(res.status));
      const d = await res.json();
      if (seq !== st.loadSeq) return;
      const fresh = Array.isArray(d.assets) ? d.assets : [];
      const have = new Set(st.assets.map((a) => a.id));
      st.assets = append ? st.assets.concat(fresh.filter((a) => !have.has(a.id))) : fresh;
      st.total = Math.max(Number(d.total) || 0, st.assets.length);
      st.phase = 'ready';
    } catch {
      if (seq !== st.loadSeq) return;
      st.phase = append ? 'ready' : 'error';
      if (append) showToast('Could not load more.', 'warn');
    }
    render();
    if (append && scroller) scroller.scrollTop = keepScroll;
  }

  /** Open a piece on the stage, beside the chat that made it when that chat still exists. */
  async function openPiece(asset) {
    if (!asset) return;
    const stage = window.StudioModules?.AssetStage;
    try {
      /* global currentSession */
      if (asset.session_id && asset.session_id !== currentSession) await selectSession(asset.session_id, asset.session_title || undefined);
      else switchView('chat');
    } catch {
      switchView('chat');
    }
    if (stage?.openAsset) await stage.openAsset(asset, { reveal: true });
  }

  async function togglePin(asset) {
    if (!asset) return;
    try {
      const res = await apiFetch(`/api/assets/${encodeURIComponent(asset.id)}`, {
        method: 'PATCH',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ pinned: !asset.pinned }),
      });
      if (!res.ok) throw new Error(String(res.status));
      const d = await res.json();
      asset.pinned = Boolean(d.asset ? d.asset.pinned : !asset.pinned);
      if (st.filter === 'pinned' && !asset.pinned) { load(); return; }
      const tile = view()?.querySelector(`.wall-tile[data-asset="${CSS.escape(asset.id)}"]`);
      const btn = tile?.querySelector('.wall-pin');
      tile?.classList.toggle('is-pinned', asset.pinned);
      if (btn) {
        btn.setAttribute('aria-pressed', String(asset.pinned));
        btn.setAttribute('aria-label', `${asset.pinned ? 'Unpin' : 'Pin'} ${asset.title}`);
        btn.title = asset.pinned ? 'Pinned: kept when its chat is deleted' : 'Pin: keep this when its chat is deleted';
      }
    } catch {
      showToast('Could not change the pin.', 'warn');
    }
  }

  function onViewChange(name) {
    document.getElementById('artifacts-toggle-btn')?.classList.toggle('active', name === 'work');
    if (name === 'work') {
      load();
    } else if (st.mounted && st.assets.length) {
      // Leaving the wall: stop its live pages and free its pictures.
      st.loadSeq++;
      dropThumbs();
      const scroller = view()?.querySelector('#wall-scroll');
      if (scroller) scroller.innerHTML = '';
      st.assets = [];
      st.phase = 'idle';
    }
  }

  function toggle() {
    switchView(isActive() ? 'chat' : 'work');
  }

  window.StudioModules = window.StudioModules || {};
  window.StudioModules.WorkWall = Object.assign({}, pure, { toggle, onViewChange, reload: () => load() });
})(typeof globalThis !== 'undefined' ? globalThis : this);
