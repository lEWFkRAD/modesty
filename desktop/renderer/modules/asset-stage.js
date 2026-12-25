// The Stage: a piece of work opens full-size beside the chat and becomes the main event.
// Loaded after split-canvas.js and before app.js. It draws inside the Inspector pane
// (splitState.kind === 'asset') and reads the shared asset record (/api/assets).
(function initAssetStage(root) {
  'use strict';

  const AUTO_OPEN_KEY = 'modesty_stage_auto';
  // Groups worth putting on the stage by themselves when Modesty attaches a file.
  const AUTO_GROUPS = new Set(['page', 'picture', 'sound', 'video', 'model', 'document', 'diagram']);
  const TEXT_KINDS = new Set(['html', 'svg', 'mermaid', 'sdoc']);
  const INNER_CSP = '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; script-src \'unsafe-inline\'; style-src \'unsafe-inline\'; img-src data: blob:; font-src data:;">';

  // ── Pure helpers (also used by the tests) ────────────────────────────────

  function groupLabel(group) {
    return ({
      page: 'Page', picture: 'Picture', document: 'Document', sound: 'Sound', video: 'Video',
      model: '3D model', diagram: 'Diagram', data: 'Data', file: 'File',
    })[group] || 'File';
  }

  function kindToGroup(kind) {
    return ({
      html: 'page', svg: 'picture', image: 'picture', sdoc: 'document', document: 'document',
      pdf: 'document', audio: 'sound', video: 'video', model3d: 'model', mermaid: 'diagram', data: 'data',
    })[kind] || 'file';
  }

  /** "0:41" from milliseconds. */
  function formatElapsed(ms) {
    const total = Math.max(0, Math.round(Number(ms || 0) / 1000));
    const m = Math.floor(total / 60);
    const s = total % 60;
    return `${m}:${String(s).padStart(2, '0')}`;
  }

  /** The <title> a page or picture gives itself, or ''. */
  function titleFromMarkup(text) {
    const m = /<title[^>]*>([^<]+)<\/title>/i.exec(String(text || ''));
    return m ? m[1].replace(/\s+/g, ' ').trim().slice(0, 80) : '';
  }

  /** A full document for the stage frame: the piece plus a no-network policy. */
  function stageSrcdoc(text, isSvg) {
    const src = String(text || '').trim();
    if (/^<!doctype|^<html/i.test(src)) {
      if (/<head\b[^>]*>/i.test(src)) return src.replace(/<head\b[^>]*>/i, (m) => m + INNER_CSP);
      if (/<html\b[^>]*>/i.test(src)) return src.replace(/<html\b[^>]*>/i, (m) => `${m}<head>${INNER_CSP}</head>`);
      return INNER_CSP + src;
    }
    const center = isSvg
      ? 'html,body{height:100%;margin:0}body{display:flex;align-items:center;justify-content:center;padding:16px;box-sizing:border-box}svg{max-width:100%;max-height:100%;height:auto}'
      : 'body{margin:16px;font-family:system-ui,sans-serif;line-height:1.5}';
    return `<!doctype html><html><head><meta charset="utf-8">${INNER_CSP}<style>${center}</style></head><body>${src}</body></html>`;
  }

  /** True when a piece has script of its own, so it needs a frame where script may run. */
  function hasOwnScript(doc) {
    return /<script\b/i.test(String(doc || ''));
  }

  /** A safe file name for a download. */
  function downloadName(title, kind, filePath) {
    const fromPath = String(filePath || '').split(/[\\/]/).pop();
    if (fromPath) return fromPath;
    const ext = ({ html: 'html', svg: 'svg', mermaid: 'mmd', sdoc: 'sdoc' })[kind] || 'txt';
    const base = String(title || 'piece').replace(/[^\w.\- ]+/g, ' ').replace(/\s+/g, ' ').trim().slice(0, 60) || 'piece';
    return `${base}.${ext}`;
  }

  /**
   * Whether the stage may open by itself right now.
   * `view` is { autoSetting, splitChatOpen, split: { open, tab, kind }, dismissed }.
   */
  function mayAutoOpen(view) {
    if (!view || view.autoSetting === '0' || view.dismissed || view.splitChatOpen) return false;
    const s = view.split || {};
    if (!s.open) return true;
    if (s.tab !== 'screen') return false;
    // Never take the pane away from a diff, a task log or a subagent the user is watching.
    return s.kind === 'asset' || s.kind === 'empty' || s.kind === 'html';
  }

  /** The attached file's record among a chat's newest assets. */
  function matchAttached(assets, filePath) {
    const want = String(filePath || '');
    const base = want.split(/[\\/]/).pop();
    const list = Array.isArray(assets) ? assets : [];
    return list.find((a) => a?.current?.file_path === want)
      || list.find((a) => base && String(a?.current?.file_path || '').split(/[\\/]/).pop() === base)
      || null;
  }

  /** "41 seconds", "1 min 12 s", "2 hours". */
  function durationWords(seconds) {
    const s = Math.max(0, Math.round(Number(seconds) || 0));
    if (s < 60) return s === 1 ? '1 second' : `${s} seconds`;
    if (s < 3600) {
      const m = Math.floor(s / 60);
      const rest = s % 60;
      return rest ? `${m} min ${rest} s` : `${m} min`;
    }
    const h = Math.round(s / 360) / 10;
    return h === 1 ? '1 hour' : `${h} hours`;
  }

  /** One line under "How it was made": "41 seconds · 3 steps". */
  function craftSummary(craft) {
    if (!craft) return '';
    const bits = [];
    if (craft.seconds != null) bits.push(durationWords(craft.seconds));
    const n = (craft.steps || []).length;
    bits.push(n === 0 ? 'no tools used' : n === 1 ? '1 step' : `${n} steps`);
    return bits.join(' · ');
  }

  /** Kinds that can become the desktop wallpaper. */
  function canBeWallpaper(kind) {
    return kind === 'image' || kind === 'svg';
  }

  /** A size for turning a drawing into a wallpaper picture: 2560 wide, its own shape. */
  function wallpaperSize(width, height) {
    const w = Number(width) > 0 ? Number(width) : 16;
    const h = Number(height) > 0 ? Number(height) : 9;
    return { width: 2560, height: Math.max(1, Math.round((2560 * h) / w)) };
  }

  /** Versions to show in the strip, oldest first. Fills in numbers the record list lacks. */
  function stripVersions(asset, versions) {
    const count = Number(asset?.version_count || 0);
    if (count < 2) return [];
    const known = new Map((versions || []).map((v) => [v.version, v]));
    const out = [];
    for (let n = 1; n <= count; n++) out.push(known.get(n) || (asset.current?.version === n ? asset.current : { version: n }));
    return out;
  }

  const pure = { hasOwnScript, groupLabel, kindToGroup, formatElapsed, titleFromMarkup, stageSrcdoc, downloadName, mayAutoOpen, matchAttached, durationWords, craftSummary, stripVersions, canBeWallpaper, wallpaperSize };
  if (typeof module !== 'undefined' && module.exports) module.exports = pure;
  if (typeof window === 'undefined' || typeof document === 'undefined') return;

  // ── State ────────────────────────────────────────────────────────────────

  const st = {
    phase: 'idle',        // idle | building | loading | ready | missing
    turn: null,           // id of the turn being built (its start time)
    dismissed: false,     // the user closed the stage during this turn
    lang: 'html',
    lines: 0,
    asset: null,          // record from /api/assets, when there is one
    version: 0,
    versions: null,
    local: null,          // { kind, content, title } for a piece with no record
    text: null,           // loaded text content
    blobUrl: null,        // loaded binary content
    showSource: false,
    reveal: false,        // play the reveal on the next render
    madeMs: null,
    pendingAttach: null,
    timer: null,
    loadSeq: 0,
    compare: false,       // show the version before beside the chosen one
    cmp: null,            // content of the version before, when comparing
    craftOpen: false,     // the "how it was made" panel
  };
  const CRAFT_KEY = 'modesty_stage_craft';
  const STRIP_LIVE_MAX = 12;
  const THUMB_W = 1280;
  try { st.craftOpen = localStorage.getItem(CRAFT_KEY) === '1'; } catch {}
  const verCache = new Map();   // "asset:version" -> Promise<{ text } | { blobUrl } | { missing }>
  const crafts = new Map();     // "asset:version" -> craft | 'loading' | 'none'
  let stripEl = null;

  // app.js and split-canvas.js define these as page globals; they exist by the time any of this runs.
  /* global escHtml, escAttr, apiFetch, getSplitState, openSplitCanvas, closeSplitCanvas, renderSplitCanvas, renderMarkdown, showToast */
  const esc = (s) => escHtml(s);
  const escA = (s) => escAttr(s);
  const api = (path, opts) => apiFetch(path, opts);
  const splitView = () => getSplitState();

  function isShowing() {
    const s = splitView();
    return Boolean(s.open && s.tab === 'screen' && s.kind === 'asset');
  }

  function canAutoOpen() {
    let autoSetting = null;
    try { autoSetting = localStorage.getItem(AUTO_OPEN_KEY); } catch {}
    return mayAutoOpen({
      autoSetting,
      dismissed: st.dismissed,
      splitChatOpen: Boolean(window.StudioModules?.SplitChat?.isOpen?.()),
      split: splitView(),
    });
  }

  function currentKind() { return st.asset?.kind || st.local?.kind || st.lang || 'html'; }
  function currentTitle() {
    if (st.phase === 'building') return st.lang === 'svg' ? 'Drawing…' : 'Building…';
    return st.asset?.title || st.local?.title || 'Untitled';
  }

  function show() {
    openSplitCanvas({ tab: 'screen', kind: 'asset', title: currentTitle(), subtitle: groupLabel(kindToGroup(currentKind())) });
  }

  function clearContent() {
    st.blobUrl = null;
    st.text = null;
    st.cmp = null;
  }

  /** Forget every loaded version (the piece on the stage is changing). */
  function dropVersions() {
    for (const p of verCache.values()) p.then((d) => { if (d.blobUrl) { try { URL.revokeObjectURL(d.blobUrl); } catch {} } });
    verCache.clear();
    crafts.clear();
    stripEl = null;
  }

  /** The content of one version, fetched once. */
  function fetchVersion(a, version) {
    const key = `${a.id}:${version}`;
    if (verCache.has(key)) return verCache.get(key);
    const p = (async () => {
      try {
        const res = await api(`/api/assets/${encodeURIComponent(a.id)}/content?version=${version}`);
        if (!res.ok) return { missing: true };
        const mime = String(res.headers.get('content-type') || '');
        if (TEXT_KINDS.has(a.kind) || /^text\/|json/.test(mime)) return { text: await res.text() };
        return { blobUrl: URL.createObjectURL(await res.blob()) };
      } catch {
        verCache.delete(key);
        return { missing: true };
      }
    })();
    verCache.set(key, p);
    return p;
  }

  function stopTimer() {
    if (st.timer) clearInterval(st.timer);
    st.timer = null;
  }

  // ── Loading a version's content ──────────────────────────────────────────

  async function loadContent() {
    const seq = ++st.loadSeq;
    clearContent();
    if (st.local) {
      st.text = st.local.content;
      st.phase = 'ready';
      return;
    }
    const a = st.asset;
    if (!a) return;
    st.phase = 'loading';
    if (isShowing()) renderSplitCanvas();
    try {
      if (a.version_count > 1 && !st.versions) {
        const r = await api(`/api/assets/${encodeURIComponent(a.id)}`);
        if (r.ok) st.versions = (await r.json()).versions || null;
      }
      const wantCmp = st.compare && st.version > 1;
      const [d, before] = await Promise.all([fetchVersion(a, st.version), wantCmp ? fetchVersion(a, st.version - 1) : null]);
      if (seq !== st.loadSeq) return;
      if (d.missing) { st.phase = 'missing'; return; }
      st.text = d.text ?? null;
      st.blobUrl = d.blobUrl ?? null;
      st.cmp = before;
      if (seq === st.loadSeq) st.phase = 'ready';
    } catch {
      if (seq === st.loadSeq) st.phase = 'missing';
    }
  }

  // ── Drawing ──────────────────────────────────────────────────────────────

  function versionInfo() {
    if (!st.asset) return null;
    return (st.versions || []).find((v) => v.version === st.version)
      || (st.asset.current?.version === st.version ? st.asset.current : null);
  }

  function barHtml() {
    const building = st.phase === 'building';
    const a = st.asset;
    const count = a?.version_count || 0;
    const ver = !a ? '' : count > 1
      ? `<span class="stage-ver">
           <button type="button" class="stage-step" data-stage="prev" ${st.version <= 1 ? 'disabled' : ''} aria-label="Older version">‹</button>
           <span>v${st.version} of ${count}</span>
           <button type="button" class="stage-step" data-stage="next" ${st.version >= count ? 'disabled' : ''} aria-label="Newer version">›</button>
         </span>`
      : '<span class="stage-ver"><span>v1</span></span>';
    const made = building
      ? '<span class="stage-made" id="stage-clock">0:00</span>'
      : (st.madeMs != null ? `<span class="stage-made is-done">Made in ${formatElapsed(st.madeMs)}</span>` : '');
    const hasText = st.text != null && TEXT_KINDS.has(currentKind());
    const tools = building ? '' : `
      ${hasText ? `<button type="button" class="stage-btn ${st.showSource ? 'is-on' : ''}" data-stage="source" aria-pressed="${st.showSource}">Source</button>` : ''}
      <button type="button" class="stage-btn" data-stage="revise" title="Ask for a change to this piece">Revise</button>
      ${a ? `<button type="button" class="stage-btn ${a.pinned ? 'is-on' : ''}" data-stage="pin" aria-pressed="${Boolean(a.pinned)}" title="A pinned piece is kept when its chat is deleted">${a.pinned ? 'Pinned' : 'Pin'}</button>` : ''}
      <button type="button" class="stage-btn is-primary" data-stage="download">Download</button>`;
    return `
      <div class="stage-bar">
        <span class="stage-led ${building || st.phase === 'loading' ? 'is-busy' : ''}" aria-hidden="true"></span>
        <span class="stage-title" title="${escA(currentTitle())}">${esc(currentTitle())}</span>
        ${ver}${made}
        <span class="stage-sp"></span>
        ${tools}
        <button type="button" class="stage-btn stage-btn-icon" data-stage="inspector" title="Inspector tabs" aria-label="Show Inspector tabs">⋯</button>
        <button type="button" class="stage-btn stage-btn-icon" data-stage="close" title="Close (Ctrl+\\)" aria-label="Close the stage">×</button>
      </div>`;
  }

  function skeletonHtml() {
    return `
      <div class="stage-skel" role="status" aria-label="${st.lang === 'svg' ? 'Drawing the picture' : 'Building the page'}">
        <i class="stage-skel-title"></i>
        <div class="stage-skel-row"><i></i><i></i><i></i></div>
        <i class="stage-skel-main"></i>
        <div class="stage-scan"></div>
        <div class="stage-skel-count" id="stage-lines">${st.lines ? `${st.lines} lines` : ''}</div>
      </div>`;
  }

  function pieceHtml() {
    const kind = currentKind();
    const a = st.asset;
    if (st.phase === 'loading') return '<div class="stage-note">Loading…</div>';
    if (st.phase === 'missing') {
      const path = versionInfo()?.file_path;
      return `<div class="stage-note"><strong>No copy of this version was kept.</strong>${path ? `<span>${esc(path)}</span>` : ''}</div>`;
    }
    if (st.showSource && st.text != null) {
      return `<pre class="stage-source"><code>${esc(st.text)}</code></pre>`;
    }
    if (kind === 'html' || kind === 'svg') {
      const fid = 'stage_' + Date.now().toString(36);
      return `<iframe class="stage-frame" id="frame_${fid}" sandbox="allow-scripts" title="${escA(currentTitle())}" srcdoc="${escA(stageSrcdoc(st.text, kind === 'svg'))}"></iframe>`;
    }
    if (kind === 'image' && st.blobUrl) {
      return `<div class="stage-media"><img src="${escA(st.blobUrl)}" alt="${escA(currentTitle())}"></div>`;
    }
    if (kind === 'audio' && st.blobUrl) {
      return `<div class="stage-media stage-media-sound"><div class="stage-wave" aria-hidden="true">${'<i></i>'.repeat(28)}</div><audio controls src="${escA(st.blobUrl)}"></audio></div>`;
    }
    if (kind === 'video' && st.blobUrl) {
      return `<div class="stage-media"><video controls src="${escA(st.blobUrl)}"></video></div>`;
    }
    if (st.text != null) {
      const isMd = /\.(md|markdown)$/i.test(versionInfo()?.file_path || '');
      return isMd
        ? `<div class="stage-doc md">${renderMarkdown(st.text, false)}</div>`
        : `<pre class="stage-source"><code>${esc(st.text)}</code></pre>`;
    }
    const size = versionInfo()?.size_bytes;
    return `<div class="stage-note"><strong>${esc(groupLabel(a?.group || kindToGroup(kind)))}</strong>
      <span>${esc(downloadName(currentTitle(), kind, versionInfo()?.file_path))}${size ? ` · ${(size / 1024).toFixed(0)} KB` : ''}</span>
      <span>This kind has no preview here yet. Download it to open it.</span></div>`;
  }

  /** A plain view of one version's content, for the side-by-side. */
  function viewHtml(d, label) {
    const kind = currentKind();
    if (!d || d.missing) return '<div class="stage-note"><strong>No copy of this version was kept.</strong></div>';
    if ((kind === 'html' || kind === 'svg') && d.text != null) {
      return `<iframe class="stage-frame" sandbox="allow-scripts" title="${escA(label)}" srcdoc="${escA(stageSrcdoc(d.text, kind === 'svg'))}"></iframe>`;
    }
    if (kind === 'image' && d.blobUrl) return `<div class="stage-media"><img src="${escA(d.blobUrl)}" alt="${escA(label)}"></div>`;
    if (d.text != null) return `<pre class="stage-source"><code>${esc(d.text)}</code></pre>`;
    return '<div class="stage-note"><strong>This kind cannot be shown side by side.</strong></div>';
  }

  function comparing() {
    return Boolean(st.compare && st.asset && st.version > 1 && st.phase === 'ready' && st.cmp);
  }

  function floorHtml(reveal) {
    if (st.phase === 'building') return skeletonHtml();
    if (comparing()) {
      const title = currentTitle();
      return `<div class="stage-cmp">
        <figure><figcaption>v${st.version - 1}</figcaption><div class="stage-piece">${viewHtml(st.cmp, `${title}, version ${st.version - 1}`)}</div></figure>
        <figure><figcaption>v${st.version}</figcaption><div class="stage-piece">${viewHtml({ text: st.text, blobUrl: st.blobUrl }, `${title}, version ${st.version}`)}</div></figure>
      </div>`;
    }
    return `<div class="stage-piece ${reveal ? 'is-revealing' : ''}">${pieceHtml()}<div class="stage-wipe" aria-hidden="true"></div></div>`;
  }

  // ── Versions strip ───────────────────────────────────────────────────────

  function stripKey() {
    const a = st.asset;
    if (!a || a.version_count < 2 || st.phase === 'building') return '';
    return `${a.id}:${a.version_count}:${st.versions ? 'full' : 'bare'}`;
  }

  function whenWords(iso) {
    const d = new Date(iso);
    return Number.isNaN(d.getTime()) ? '' : d.toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });
  }

  function fitThumb(frame) {
    const box = frame.parentElement;
    if (!box || !box.clientWidth) return;
    const scale = box.clientWidth / THUMB_W;
    frame.style.transform = `scale(${scale})`;
    frame.style.height = `${Math.ceil(box.clientHeight / scale)}px`;
  }

  async function paintThumb(pic, a, version) {
    const d = await fetchVersion(a, version);
    if (!pic.isConnected || d.missing) return;
    if ((a.kind === 'html' || a.kind === 'svg') && d.text != null) {
      pic.innerHTML = `<iframe class="stage-vframe" sandbox="allow-scripts" tabindex="-1" aria-hidden="true" scrolling="no" srcdoc="${escA(stageSrcdoc(d.text, a.kind === 'svg'))}"></iframe>`;
      fitThumb(pic.firstElementChild);
    } else if (a.kind === 'image' && d.blobUrl) {
      const img = document.createElement('img');
      img.alt = '';
      img.src = d.blobUrl;
      pic.replaceChildren(img);
    }
  }

  function buildStrip(key) {
    const a = st.asset;
    const list = stripVersions(a, st.versions);
    const el = document.createElement('div');
    el.className = 'stage-strip';
    el.dataset.key = key;
    const liveFrom = list.length - STRIP_LIVE_MAX;
    el.innerHTML = `
      <span class="stage-strip-label">Versions</span>
      <div class="stage-strip-row" role="group" aria-label="Versions">
        ${list.map((v) => {
          const tip = [`Version ${v.version}`, v.note ? `“${v.note}”` : '', v.created_at ? whenWords(v.created_at) : ''].filter(Boolean).join(' · ');
          return `<button type="button" class="stage-vthumb" data-stage-ver="${v.version}" title="${escA(tip)}" aria-label="${escA(tip)}" aria-pressed="false">
            <span class="stage-vpic" data-ver-pic="${v.version}"></span><span class="stage-vnum">v${v.version}</span></button>`;
        }).join('')}
      </div>
      <span class="stage-sp"></span>
      <button type="button" class="stage-btn" data-stage="compare" aria-pressed="false" title="Show this version beside the one before it">Compare</button>
      <button type="button" class="stage-btn" data-stage="restore" title="Make this version the newest again">Restore this version</button>`;
    el.querySelectorAll('[data-ver-pic]').forEach((pic, i) => { if (i >= liveFrom) paintThumb(pic, a, Number(pic.dataset.verPic)); });
    return el;
  }

  function syncStrip() {
    if (!stripEl) return;
    const count = st.asset?.version_count || 0;
    stripEl.querySelectorAll('.stage-vthumb').forEach((b) => {
      const on = Number(b.dataset.stageVer) === st.version;
      b.classList.toggle('is-on', on);
      b.setAttribute('aria-pressed', String(on));
      if (on) b.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
    });
    const cmp = stripEl.querySelector('[data-stage="compare"]');
    if (cmp) {
      cmp.disabled = st.version <= 1;
      cmp.classList.toggle('is-on', st.compare && st.version > 1);
      cmp.setAttribute('aria-pressed', String(st.compare && st.version > 1));
    }
    const res = stripEl.querySelector('[data-stage="restore"]');
    if (res) res.hidden = st.version >= count;
  }

  // ── How it was made ──────────────────────────────────────────────────────

  function craftKey() { return st.asset ? `${st.asset.id}:${st.version}` : ''; }

  function ensureCraft() {
    const key = craftKey();
    if (!key || !st.craftOpen || crafts.has(key)) return;
    crafts.set(key, 'loading');
    const a = st.asset;
    api(`/api/assets/${encodeURIComponent(a.id)}/craft?version=${st.version}`)
      .then(async (r) => { crafts.set(key, r.ok ? ((await r.json()).craft || 'none') : 'none'); })
      .catch(() => { crafts.delete(key); })
      .finally(() => { if (craftKey() === key) rerender(); });
  }

  function craftHtml() {
    if (!st.craftOpen || !st.asset || st.phase === 'building') return '';
    const c = crafts.get(craftKey());
    let inner;
    if (!c || c === 'loading') {
      inner = '<p class="stage-craft-sum">Looking back…</p>';
    } else if (c === 'none') {
      inner = '<p class="stage-craft-sum">Nothing was kept about how this version was made.</p>';
    } else {
      const steps = (c.steps || []).map((s) => `<li>${esc(s.label)}${s.detail ? `<small>${esc(s.detail)}</small>` : ''}</li>`).join('');
      const link = (id, label, sub) => `<li><button type="button" class="stage-craft-link" data-stage-asset="${escA(id)}">${esc(label)}</button>${sub ? `<small>${esc(sub)}</small>` : ''}</li>`;
      const from = (c.built_from || []).map((b) => (b.asset_id
        ? link(b.asset_id, b.label, b.detail)
        : `<li>${esc(b.label)}${b.detail ? `<small>${esc(b.detail)}</small>` : ''}</li>`)).join('');
      const used = (c.used_in || []).map((u) => link(u.asset_id, u.title, groupLabel(kindToGroup(u.kind)))).join('');
      inner = `
        <p class="stage-craft-sum">${esc(craftSummary(c))}</p>
        ${c.request ? `<p class="stage-craft-ask">“${esc(c.request)}”</p>` : ''}
        ${steps ? `<ol class="stage-craft-list">${steps}</ol>` : ''}
        ${from ? `<h4>Built from</h4><ul class="stage-craft-list">${from}</ul>` : ''}
        ${used ? `<h4>Used in</h4><ul class="stage-craft-list">${used}</ul>` : ''}`;
    }
    return `<aside class="stage-craft" aria-label="How it was made"><h4>How it was made</h4>${inner}</aside>`;
  }

  function footHtml() {
    if (st.phase === 'building' || !st.asset) return '';
    const v = versionInfo();
    const bits = [];
    if (v?.note) bits.push(`“${esc(v.note)}”`);
    if (st.asset.session_title) bits.push(`from ${esc(st.asset.session_title)}`);
    if (v?.created_at) {
      const d = new Date(v.created_at);
      if (!Number.isNaN(d.getTime())) bits.push(esc(d.toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' })));
    }
    const wall = canBeWallpaper(st.asset.kind) && st.phase === 'ready' && typeof window.modestyDesktop?.setWallpaper === 'function'
      ? '<button type="button" class="stage-foot-btn" data-stage="wallpaper" title="Save this picture to Pictures/Modesty and make it the desktop background">Use as wallpaper</button>'
      : '';
    return `<div class="stage-foot"><span class="stage-foot-text">${bits.join(' · ')}</span>${wall}
      <button type="button" class="stage-foot-btn ${st.craftOpen ? 'is-on' : ''}" data-stage="craft" aria-expanded="${st.craftOpen}">How it was made</button></div>`;
  }

  function playReveal(stage) {
    st.reveal = false;
    const piece = stage.querySelector('.stage-piece');
    piece?.addEventListener('animationend', (e) => {
      if (e.animationName !== 'stageReveal') return;
      piece.classList.remove('is-revealing');
      piece.classList.add('is-glow');
      setTimeout(() => piece.classList.remove('is-glow'), 1400);
    });
  }

  // A frame filled from `srcdoc` takes on the app's own rules, which forbid inline
  // script, so a page with buttons or a chart would sit still. The desktop shell
  // can serve the same page from its own address with rules of its own. The still
  // page shows first; the live one replaces it when the shell has it.
  async function wakeFrames(root) {
    const stagePiece = window.modestyDesktop?.stagePiece;
    if (typeof stagePiece !== 'function' || !root) return;
    for (const frame of root.querySelectorAll('iframe.stage-frame[srcdoc]:not([data-live])')) {
      const doc = frame.getAttribute('srcdoc');
      if (!hasOwnScript(doc)) continue;
      frame.setAttribute('data-live', 'asked');
      try {
        const path = await stagePiece(doc);
        if (!frame.isConnected || typeof path !== 'string' || !path.startsWith('/__piece/')) continue;
        frame.removeAttribute('srcdoc');
        frame.src = new URL(path, window.location.href).href;
        frame.setAttribute('data-live', 'on');
      } catch (_) {
        frame.setAttribute('data-live', 'off'); // the still page stays
      }
    }
  }

  function renderInto(body) {
    if (!body) return;
    renderParts(body);
    wakeFrames(body);
  }

  function renderParts(body) {
    const building = st.phase === 'building';
    const reveal = st.reveal && st.phase === 'ready' && !comparing();
    const key = stripKey();
    ensureCraft();
    const cur = body.firstElementChild;
    // Same piece, same set of versions: change the parts in place, so the strip's
    // small live pages are not reloaded on every click.
    if (key && stripEl && stripEl.dataset.key === key && cur?.classList.contains('stage') && cur.contains(stripEl)) {
      cur.querySelector('.stage-bar').outerHTML = barHtml();
      cur.querySelector('.stage-floor').innerHTML = floorHtml(reveal);
      cur.querySelector('.stage-craft')?.remove();
      cur.querySelector('.stage-mid').insertAdjacentHTML('beforeend', craftHtml());
      cur.querySelector('.stage-foot')?.remove();
      cur.insertAdjacentHTML('beforeend', footHtml());
      syncStrip();
      if (reveal) playReveal(cur);
      return;
    }
    body.innerHTML = `
      <div class="stage ${building ? 'is-building' : ''}">
        ${barHtml()}
        <div class="stage-mid"><div class="stage-floor">${floorHtml(reveal)}</div>${craftHtml()}</div>
        <div class="stage-strip-slot"></div>
        ${footHtml()}
      </div>`;
    const slot = body.querySelector('.stage-strip-slot');
    if (key) {
      stripEl = buildStrip(key);
      slot.replaceWith(stripEl);
      syncStrip();
      stripEl.querySelectorAll('.stage-vframe').forEach(fitThumb);
    } else {
      slot.remove();
      stripEl = null;
    }
    if (reveal) playReveal(body);
    if (building) tickClock();
  }

  function tickClock() {
    const clock = document.getElementById('stage-clock');
    if (clock && st.turn != null) clock.textContent = formatElapsed(performance.now() - st.turn);
  }

  function rerender() {
    if (!isShowing()) return;
    const titleEl = document.getElementById('split-title');
    if (titleEl) titleEl.textContent = currentTitle();
    renderSplitCanvas();
  }

  // ── Entry points ─────────────────────────────────────────────────────────

  function resetTurn(turn) {
    if (st.turn === turn) return;
    st.turn = turn;
    st.dismissed = false;
    st.pendingAttach = null;
    if (st.phase === 'building') {
      // The last turn ended without finishing its piece.
      st.phase = 'idle';
      stopTimer();
    }
  }

  /** A page or picture is streaming in. Called repeatedly while it grows. */
  function building({ turn, lang, html }) {
    resetTurn(turn);
    const lines = String(html || '').split('\n').length;
    if (st.phase === 'building') {
      st.lines = lines;
      const el = document.getElementById('stage-lines');
      if (el) el.textContent = `${lines} lines`;
      return;
    }
    if (!canAutoOpen()) return;
    clearContent();
    dropVersions();
    Object.assign(st, { phase: 'building', lang: lang === 'svg' ? 'svg' : 'html', lines, asset: null, versions: null, local: null, showSource: false, madeMs: null });
    stopTimer();
    st.timer = setInterval(tickClock, 1000);
    show();
  }

  async function lookup(kind, content) {
    try {
      const r = await api('/api/assets/lookup', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ kind, content }),
      });
      if (!r.ok) return null;
      const d = await r.json();
      return d.found ? d : null;
    } catch { return null; }
  }

  async function newestForSession(session) {
    if (!session) return [];
    try {
      const r = await api(`/api/assets?session_id=${encodeURIComponent(session)}&limit=8`);
      return r.ok ? ((await r.json()).assets || []) : [];
    } catch { return []; }
  }

  /** Put a recorded asset on the stage. */
  async function openAsset(asset, opts = {}) {
    if (!asset) return;
    stopTimer();
    if (st.asset?.id !== asset.id) dropVersions();
    Object.assign(st, {
      asset, local: null, versions: null, showSource: false, compare: false,
      version: opts.version || asset.version_count || 1,
      reveal: Boolean(opts.reveal), madeMs: opts.madeMs ?? null,
    });
    st.phase = 'loading';
    show();
    await loadContent();
    rerender();
  }

  /** Put a piece on the stage from its text (a chip in the chat), then find its record. */
  async function openInline({ kind, content, title, reveal, madeMs }) {
    stopTimer();
    clearContent();
    dropVersions();
    const k = kind === 'svg' ? 'svg' : 'html';
    Object.assign(st, {
      asset: null, versions: null, showSource: false, version: 0, compare: false,
      local: { kind: k, content, title: title || titleFromMarkup(content) || (k === 'svg' ? 'Picture' : 'Page') },
      text: content, phase: 'ready', reveal: Boolean(reveal), madeMs: madeMs ?? null,
    });
    show();
    rerender();
    const seq = st.loadSeq;
    const found = await lookup(k, content);
    // Adopt the record unless the user has moved on to something else meanwhile.
    if (!found || seq !== st.loadSeq || st.local?.content !== content) return;
    Object.assign(st, { asset: found.asset, version: found.version, local: null });
    if (found.asset.version_count > 1) {
      try {
        const r = await api(`/api/assets/${encodeURIComponent(found.asset.id)}`);
        if (r.ok && st.asset?.id === found.asset.id) st.versions = (await r.json()).versions || null;
      } catch {}
    }
    rerender();
  }

  /** The turn finished. `fence` is the page or picture it wrote, if any. */
  async function turnDone({ turn, session, fence }) {
    resetTurn(turn);
    const wasBuilding = st.phase === 'building';
    stopTimer();
    const madeMs = turn != null ? performance.now() - turn : null;
    if (fence && fence.html && (wasBuilding || canAutoOpen())) {
      await openInline({ kind: fence.lang, content: fence.html, reveal: true, madeMs });
      return;
    }
    if (wasBuilding) {
      // The piece never completed (error or cancel): leave the pane tidy.
      st.phase = 'idle';
      if (isShowing()) closeSplitCanvas();
      return;
    }
    if (st.pendingAttach && canAutoOpen()) {
      const hit = matchAttached(await newestForSession(session), st.pendingAttach);
      st.pendingAttach = null;
      if (hit && AUTO_GROUPS.has(hit.group)) await openAsset(hit, { reveal: true, madeMs });
    }
  }

  /** Modesty attached a file. It goes on the stage when the turn ends. */
  function fileAttached({ turn, path }) {
    resetTurn(turn);
    st.pendingAttach = String(path || '') || null;
  }

  // ── Buttons ──────────────────────────────────────────────────────────────

  async function download() {
    const kind = currentKind();
    const name = downloadName(currentTitle(), kind, versionInfo()?.file_path);
    let url = st.blobUrl;
    let temp = null;
    if (!url && st.text != null) {
      temp = URL.createObjectURL(new Blob([st.text], { type: 'text/plain' }));
      url = temp;
    }
    if (!url && st.asset) {
      try {
        const r = await api(`/api/assets/${encodeURIComponent(st.asset.id)}/content?version=${st.version}&download=1`);
        if (r.ok) { temp = URL.createObjectURL(await r.blob()); url = temp; }
      } catch {}
    }
    if (!url) { showToast('Nothing to download for this version.', 'warn'); return; }
    const a = document.createElement('a');
    a.href = url;
    a.download = name;
    document.body.appendChild(a);
    a.click();
    a.remove();
    if (temp) setTimeout(() => URL.revokeObjectURL(temp), 4000);
  }

  async function togglePin() {
    const a = st.asset;
    if (!a) return;
    try {
      const r = await api(`/api/assets/${encodeURIComponent(a.id)}`, {
        method: 'PATCH',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ pinned: !a.pinned }),
      });
      if (!r.ok) throw new Error(String(r.status));
      const d = await r.json();
      if (st.asset?.id === a.id && d.asset) st.asset = d.asset;
      rerender();
    } catch {
      showToast('Could not change the pin.', 'warn');
    }
  }

  async function goVersion(next) {
    const a = st.asset;
    if (!a) return;
    next = Math.max(1, Math.min(a.version_count, Number(next) || 1));
    if (next === st.version) return;
    st.version = next;
    st.madeMs = null;
    await loadContent();
    rerender();
  }

  async function toggleCompare() {
    if (!st.asset || st.version <= 1) return;
    st.compare = !st.compare;
    st.showSource = false;
    await loadContent();
    rerender();
  }

  /** Make the version on the stage the newest again (as a new version). */
  async function restoreVersion() {
    const a = st.asset;
    const from = st.version;
    if (!a || from >= a.version_count) return;
    try {
      const r = await api(`/api/assets/${encodeURIComponent(a.id)}/restore`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ version: from }),
      });
      if (!r.ok) throw new Error(String(r.status));
      const d = await r.json();
      if (st.asset?.id !== a.id || !d.asset) return;
      Object.assign(st, { asset: d.asset, versions: null, version: d.asset.version_count, compare: false, madeMs: null });
      await loadContent();
      rerender();
      showToast(`Version ${from} is the newest again, as version ${d.asset.version_count}.`, 'ok');
    } catch {
      showToast('Could not restore that version.', 'warn');
    }
  }

  function blobToBase64(blob) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result || '').replace(/^data:[^,]*,/, ''));
      reader.onerror = () => reject(reader.error || new Error('read failed'));
      reader.readAsDataURL(blob);
    });
  }

  /** A drawing as a PNG, since desktops take pictures, not SVG text, as wallpaper. */
  function drawingToPng(svgText) {
    return new Promise((resolve, reject) => {
      const url = URL.createObjectURL(new Blob([svgText], { type: 'image/svg+xml' }));
      const img = new Image();
      img.onload = () => {
        try {
          const size = wallpaperSize(img.naturalWidth, img.naturalHeight);
          const canvas = document.createElement('canvas');
          canvas.width = size.width;
          canvas.height = size.height;
          canvas.getContext('2d').drawImage(img, 0, 0, size.width, size.height);
          canvas.toBlob((b) => (b ? resolve(b) : reject(new Error('no picture'))), 'image/png');
        } catch (e) { reject(e); } finally { URL.revokeObjectURL(url); }
      };
      img.onerror = () => { URL.revokeObjectURL(url); reject(new Error('could not draw')); };
      img.src = url;
    });
  }

  /** Save the picture on the stage to this computer and make it the desktop background. */
  async function useAsWallpaper() {
    const a = st.asset;
    const host = window.modestyDesktop;
    if (!a || !canBeWallpaper(a.kind) || typeof host?.setWallpaper !== 'function') return;
    try {
      let blob;
      if (a.kind === 'svg' && st.text != null) blob = await drawingToPng(st.text);
      else if (st.blobUrl) blob = await (await fetch(st.blobUrl)).blob();
      if (!blob) throw new Error('nothing loaded');
      const res = await host.setWallpaper(a.title, await blobToBase64(blob));
      if (res?.ok) showToast(`Wallpaper set. Saved as ${res.path}`, 'ok');
      else showToast(res?.saved ? `Saved as ${res.path}, but not set: ${res.error}` : (res?.error || 'Could not set the wallpaper.'), 'warn');
    } catch {
      showToast('Could not set the wallpaper.', 'warn');
    }
  }

  function toggleCraft() {
    st.craftOpen = !st.craftOpen;
    try { localStorage.setItem(CRAFT_KEY, st.craftOpen ? '1' : '0'); } catch {}
    rerender();
  }

  async function openById(id) {
    try {
      const r = await api(`/api/assets/${encodeURIComponent(id)}`);
      if (!r.ok) throw new Error(String(r.status));
      const d = await r.json();
      if (d.asset) await openAsset(d.asset, { reveal: true });
    } catch {
      showToast('That piece is no longer in the record.', 'warn');
    }
  }

  document.addEventListener('click', (ev) => {
    const btn = ev.target.closest?.('[data-stage],[data-stage-ver],[data-stage-asset]');
    if (!btn || !btn.closest('#split-inspector')) return;
    if (btn.dataset.stageVer) { goVersion(btn.dataset.stageVer); return; }
    if (btn.dataset.stageAsset) { openById(btn.dataset.stageAsset); return; }
    const act = btn.dataset.stage;
    if (act === 'close') closeSplitCanvas();
    else if (act === 'inspector') openSplitCanvas({ kind: 'empty', title: 'Inspector', subtitle: 'Diffs, previews, steps, and provenance' });
    else if (act === 'source') { st.showSource = !st.showSource; if (st.showSource) st.compare = false; rerender(); }
    else if (act === 'revise') { const box = document.getElementById('msg'); box?.focus(); }
    else if (act === 'pin') togglePin();
    else if (act === 'download') download();
    else if (act === 'prev') goVersion(st.version - 1);
    else if (act === 'next') goVersion(st.version + 1);
    else if (act === 'compare') toggleCompare();
    else if (act === 'restore') restoreVersion();
    else if (act === 'craft') toggleCraft();
    else if (act === 'wallpaper') useAsWallpaper();
  });

  // Closing the stage while a piece is building means "not now" for the rest of that turn.
  function onSplitClosed() {
    if (st.phase === 'building') {
      st.dismissed = true;
      st.phase = 'idle';
      stopTimer();
    }
  }

  window.StudioModules = window.StudioModules || {};
  window.StudioModules.AssetStage = Object.assign({}, pure, {
    renderInto, building, turnDone, fileAttached, openAsset, openInline, onSplitClosed, isShowing,
  });
})(typeof globalThis !== 'undefined' ? globalThis : this);
