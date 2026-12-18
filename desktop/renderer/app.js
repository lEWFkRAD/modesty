const $ = (s) => (window.ModestyUtils ? window.ModestyUtils.$(s) : document.querySelector(s));
const $$ = (s) => (window.ModestyUtils ? window.ModestyUtils.$$(s) : Array.from(document.querySelectorAll(s)));

let API = 'http://127.0.0.1:8790';
let HOME_DIR = '';
let CLIENT_ORIGIN = '';
let API_TOKEN = '';
let CSRF_TOKEN = '';
let currentSession = null;
let currentSessionTitle = '';
let lastModelsData = null;
let cachedSessions = [];
let lastTurnSteps = [];
let busy = false;
let activeAbort = null;
let frameSeq = 0;
let sessionEpoch = 0;

// Per-session active streams so switching sessions or opening a new chat never
// aborts an in-flight turn. Map<sessionKey, streamEntry>
const activeSessionStreams = new Map();
const backendActiveSessions = new Set();
let pendingStreamSeq = 0;

function getSessionStream(sessionId) {
  if (!sessionId) return null;
  return activeSessionStreams.get(sessionId) || null;
}

function isSessionRunning(sessionId) {
  if (!sessionId) return false;
  return (
    activeSessionStreams.has(sessionId) ||
    backendActiveSessions.has(sessionId) ||
    Boolean(window.StudioModules?.SplitChat?.isSessionRunning?.(sessionId))
  );
}

function syncCurrentSessionStreamUi() {
  const entry = getSessionStream(currentSession);
  activeAbort = entry ? entry.abort : null;
  if (entry && Array.isArray(entry.steps)) {
    lastTurnSteps = entry.steps;
  }
  const backendRunning = Boolean(currentSession && backendActiveSessions.has(currentSession));
  setStreamingUi(Boolean(entry || backendRunning));
}

function stopSessionStream(sessionId, cancelBackend = true) {
  const entry = getSessionStream(sessionId);
  const wasBackendRunning = Boolean(sessionId && backendActiveSessions.has(sessionId));
  if (cancelBackend && sessionId) {
    apiFetch(`/api/sessions/${encodeURIComponent(sessionId)}/cancel`, { method: 'POST' }).catch(() => {});
  }
  if (entry) {
    entry.abort.abort();
    return true;
  }
  if (sessionId === currentSession && activeAbort) {
    activeAbort.abort();
    return true;
  }
  if (wasBackendRunning && sessionId) {
    backendActiveSessions.delete(sessionId);
    if (sessionId === currentSession) {
      syncCurrentSessionStreamUi();
    }
    refreshSessions();
    return true;
  }
  return false;
}

const MAX_HTML_PREVIEW_BYTES = 5 * 1024 * 1024;
const MAX_SSE_BUFFER_CHARS = 8 * 1024 * 1024;

function reportRendererError(source, errOrMsg, detail) {
  const msg = errOrMsg instanceof Error ? errOrMsg.message : String(errOrMsg || 'unknown error');
  const stack = errOrMsg instanceof Error ? (errOrMsg.stack || '') : String(detail || '');
  try {
    console.error(`[modesty-renderer:${source}] ${msg}`, stack || '');
  } catch {}
  try {
    window.modestyDesktop?.logError?.(source, msg, stack);
  } catch {}
}

window.addEventListener('error', (event) => {
  reportRendererError(
    'window.error',
    event.error || event.message || 'Uncaught renderer error',
    event.filename ? `${event.filename}:${event.lineno}:${event.colno}` : ''
  );
});

window.addEventListener('unhandledrejection', (event) => {
  reportRendererError('unhandledrejection', event.reason || 'Unhandled promise rejection');
});

function copyToClipboard(text, onOk) {
  if (!navigator.clipboard?.writeText) {
    showToast('Clipboard unavailable in this context.', 'warn');
    return;
  }
  navigator.clipboard.writeText(String(text ?? '')).then(
    () => { if (typeof onOk === 'function') onOk(); },
    () => { showToast('Could not copy to clipboard.', 'warn'); }
  );
}

function unescapeBasicEntities(str) {
  return String(str || '')
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/&amp;/g, '&');
}

function parseSseDataPayload(frame) {
  const dataLines = [];
  for (const line of frame.split('\n')) {
    if (!line || line.startsWith(':')) continue;
    if (line === 'data' || line.startsWith('data:')) {
      let val = line.length > 5 ? line.slice(5) : '';
      if (val.startsWith(' ')) val = val.slice(1);
      dataLines.push(val);
    }
  }
  return dataLines.length ? dataLines.join('\n') : null;
}

const VALID_THEMES = ['rack', 'nocturne', 'nocturne-paper', 'instrument', 'daylight', 'oled', 'm01-pill', 'rose', 'sage', 'classic-light'];

const VIEW_TITLES = {
  chat: 'Chat',
  memory: 'Memory',
  gateways: 'Channels',
  approvals: 'Approvals',
  rsi: 'Telemetry',
  audit: 'Activity Log',
  plugins: 'Connectors & Keys',
  settings: 'Settings',
  appearance: 'Appearance',
};

function isAsciiHeaderValue(val) {
  return typeof val === 'string' && val.length > 0 && /^[\x20-\x7e]+$/.test(val);
}

function buildCreateSessionInit() {
  if (!CLIENT_ORIGIN) return { method: 'POST' };
  return {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ origin: CLIENT_ORIGIN }),
  };
}

function buildHeaders(extra) {
  const headers = Object.assign({}, extra || {});
  if (API_TOKEN && !headers.Authorization) {
    headers.Authorization = `Bearer ${API_TOKEN}`;
  }
  if (CSRF_TOKEN && !headers['X-CSRF-Token']) {
    headers['X-CSRF-Token'] = CSRF_TOKEN;
  }
  if (isAsciiHeaderValue(CLIENT_ORIGIN) && !headers['X-Modesty-Client']) {
    headers['X-Modesty-Client'] = CLIENT_ORIGIN;
  }
  const activeScope = window.StudioModules?.ScopeFrame?.getActive?.();
  if (activeScope?.name && !headers['X-Basalt-Scope']) {
    headers['X-Basalt-Scope'] = activeScope.name;
  }
  return headers;
}

function apiFetch(path, opts) {
  const url = /^https?:\/\//i.test(path) ? path : `${API}${path}`;
  const initOpts = Object.assign({}, opts || {});
  initOpts.headers = buildHeaders(initOpts.headers);
  return fetch(url, initOpts);
}

const SSE_CLIENT_STALL_MS = 45000;

function readChunkWithStallWatchdog(reader, stallMs = SSE_CLIENT_STALL_MS) {
  let timer = null;
  return new Promise((resolve, reject) => {
    timer = setTimeout(() => {
      timer = null;
      const err = new Error(`Stream stalled for ${Math.round(stallMs / 1000)}s without keepalive`);
      err.name = 'StreamStallError';
      try { reader.cancel().catch(() => {}); } catch {}
      reject(err);
    }, stallMs);
    reader.read().then(
      (res) => {
        if (timer) { clearTimeout(timer); timer = null; }
        resolve(res);
      },
      (err) => {
        if (timer) { clearTimeout(timer); timer = null; }
        reject(err);
      }
    );
  });
}

async function apiStreamFetch(path, opts = {}) {
  const canUseDesktopStream =
    typeof window !== 'undefined' &&
    typeof window.modestyDesktop?.openStream === 'function' &&
    typeof path === 'string' &&
    path.startsWith('/api/');
  if (!canUseDesktopStream) {
    return apiFetch(path, opts);
  }

  const signal = opts.signal;
  if (signal?.aborted) {
    const abortErr = new Error('The operation was aborted.');
    abortErr.name = 'AbortError';
    throw abortErr;
  }

  const headers = buildHeaders(opts.headers);
  let controllerRef = null;
  let closed = false;
  let streamHandle = null;
  const queued = [];

  const body = new ReadableStream({
    start(controller) {
      controllerRef = controller;
      while (queued.length > 0) {
        controller.enqueue(queued.shift());
      }
    },
    cancel() {
      closed = true;
      streamHandle?.abort?.();
    },
  });

  const onAbort = () => {
    if (closed) return;
    closed = true;
    streamHandle?.abort?.();
    try {
      const abortErr = new Error('The operation was aborted.');
      abortErr.name = 'AbortError';
      controllerRef?.error(abortErr);
    } catch {}
  };
  signal?.addEventListener('abort', onAbort, { once: true });

  try {
    streamHandle = await window.modestyDesktop.openStream(
      {
        path,
        method: opts.method || 'POST',
        headers,
        body: opts.body != null ? String(opts.body) : null,
      },
      {
        onChunk(chunk) {
          if (closed) return;
          const bytes = chunk instanceof Uint8Array ? chunk : new Uint8Array(chunk);
          if (controllerRef) {
            try { controllerRef.enqueue(bytes); } catch {}
          } else {
            queued.push(bytes);
          }
        },
        onEnd() {
          signal?.removeEventListener('abort', onAbort);
          if (closed) return;
          closed = true;
          try { controllerRef?.close(); } catch {}
        },
        onError(message) {
          signal?.removeEventListener('abort', onAbort);
          if (closed) return;
          closed = true;
          try { controllerRef?.error(new Error(message || 'Stream error')); } catch {}
        },
      }
    );
  } catch (err) {
    signal?.removeEventListener('abort', onAbort);
    throw err;
  }

  if (signal?.aborted) {
    onAbort();
    const abortErr = new Error('The operation was aborted.');
    abortErr.name = 'AbortError';
    throw abortErr;
  }

  return {
    ok: streamHandle.ok,
    status: streamHandle.status,
    body,
    async text() {
      const reader = body.getReader();
      const dec = new TextDecoder();
      let out = '';
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        out += dec.decode(value, { stream: true });
      }
      out += dec.decode();
      return out;
    },
  };
}

/* ── Studio Event Bus & Ephemeral Calm Toasts ───────────────────────────── */

const studioListeners = new Map();
function studioOn(event, fn) {
  if (!studioListeners.has(event)) studioListeners.set(event, new Set());
  studioListeners.get(event).add(fn);
}
function studioEmit(event, payload) {
  const set = studioListeners.get(event);
  if (!set) return;
  for (const fn of set) {
    try {
      fn(payload);
    } catch (err) {
      reportRendererError(`studioEmit:${event}`, err);
    }
  }
}

function showToast(message, kind = 'info') {
  const stack = $('#studio-toast-stack');
  if (!stack || !message) return;
  const el = document.createElement('div');
  el.className = `studio-toast ${kind}`;
  el.textContent = message;
  stack.appendChild(el);
  requestAnimationFrame(() => el.classList.add('visible'));
  setTimeout(() => {
    el.classList.remove('visible');
    setTimeout(() => el.remove(), 220);
  }, 3600);
}

/* ── Adaptive Split-Canvas Inspector (see modules/split-canvas.js) ──────── */

const escHtml = (s) => (window.ModestyUtils ? window.ModestyUtils.escHtml(s) : String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])));

function escAttr(s) {
  return escHtml(s);
}

function createStreamMarkdownPainter(bub, onAfterPaint) {
  let committed = [];
  let rawMd = '';
  let lastPaint = 0;
  let raf = null;
  let timer = null;
  let finalized = false;

  const ensureContainers = () => {
    let stableWrap = bub.querySelector(':scope > .md-stable');
    let tailWrap = bub.querySelector(':scope > .md-tail');
    if (!stableWrap) {
      bub.innerHTML = '';
      stableWrap = document.createElement('div');
      stableWrap.className = 'md-stable';
      tailWrap = document.createElement('div');
      tailWrap.className = 'md-tail';
      bub.appendChild(stableWrap);
      bub.appendChild(tailWrap);
    }
    return { stableWrap, tailWrap };
  };
  const cancel = () => {
    if (raf) { cancelAnimationFrame(raf); raf = null; }
    if (timer) { clearTimeout(timer); timer = null; }
  };
  const paint = (streaming) => {
    if (!bub || !rawMd) return;
    bub.classList.remove('hidden');
    if (!streaming) finalized = true;
    const { stableWrap, tailWrap } = ensureContainers();
    const { stable, tail } = splitStableMarkdownBlocks(rawMd);
    let d = 0;
    while (d < committed.length && d < stable.length && committed[d] === stable[d]) d++;
    while (stableWrap.children.length > d) stableWrap.removeChild(stableWrap.lastElementChild);
    committed.length = d;
    for (let i = d; i < stable.length; i++) {
      const blockEl = document.createElement('div');
      blockEl.className = 'md-block';
      blockEl.innerHTML = renderMarkdown(stable[i], false);
      stableWrap.appendChild(blockEl);
      committed.push(stable[i]);
    }
    tailWrap.innerHTML = tail.trim() ? renderMarkdown(tail, streaming) : '';
    if (typeof onAfterPaint === 'function') onAfterPaint();
  };
  const schedule = () => {
    if (finalized || raf || timer) return;
    raf = requestAnimationFrame((ts) => {
      raf = null;
      if (finalized) return;
      if (ts - lastPaint < 40) {
        timer = setTimeout(() => { timer = null; schedule(); }, 36);
        return;
      }
      lastPaint = ts;
      paint(true);
    });
  };
  return {
    append(text) { rawMd += text; schedule(); },
    getText() { return rawMd; },
    isFinalized() { return finalized; },
    flush() { cancel(); if (rawMd) paint(false); },
    cancel,
  };
}

async function readSseEvents(reader, onEvent) {
  const dec = new TextDecoder();
  let buf = '';
  const dispatch = (frame) => {
    const rawPayload = parseSseDataPayload(frame);
    if (!rawPayload) return;
    let ev;
    try { ev = JSON.parse(rawPayload); } catch { return; }
    onEvent(ev);
  };
  while (true) {
    const { done, value } = await readChunkWithStallWatchdog(reader);
    if (done) {
      buf += dec.decode().replace(/\r\n/g, '\n');
      break;
    }
    buf += dec.decode(value, { stream: true }).replace(/\r\n/g, '\n');
    let start = 0;
    let idx;
    while ((idx = buf.indexOf('\n\n', start)) !== -1) {
      dispatch(buf.slice(start, idx));
      start = idx + 2;
    }
    if (start > 0) buf = buf.slice(start);
  }
  if (buf.trim()) {
    for (const tailFrame of buf.split('\n\n')) {
      if (tailFrame.trim()) dispatch(tailFrame);
    }
  }
}

function buildApprovalCardDom(ap, onDecide) {
  const card = document.createElement('div');
  card.className = 'approval-card';
  const riskSlug = String(ap.risk || 'Medium').toLowerCase().replace(/[^a-z0-9_-]/g, '') || 'medium';
  card.innerHTML = `
    <div class="approval-head">
      <span class="approval-kind">${escHtml(ap.request?.kind || 'Effect')}</span>
      <span class="risk-badge ${escAttr(riskSlug)}">${escHtml(ap.risk || 'Medium')}</span>
    </div>
    <div class="approval-summary">${escHtml(ap.summary || 'Action requires confirmation')}</div>
    <div class="approval-actions">
      <button type="button" class="btn-primary btn-xs" data-ap="approve">Approve</button>
      <button type="button" class="btn-ghost btn-xs" data-ap="deny">Deny</button>
    </div>
  `;
  card.querySelector('[data-ap="approve"]').onclick = () => onDecide(true, card);
  card.querySelector('[data-ap="deny"]').onclick = () => onDecide(false, card);
  return card;
}

function resolveAssetSrc(raw) {
  const s = String(raw || '').trim();
  if (!s) return '';
  if (/^(?:javascript|vbscript|data):/i.test(s)) {
    if (/^data:image\/(?:png|jpeg|jpg|gif|webp|avif);base64,[a-zA-Z0-9+/=\s]+$/i.test(s)) {
      return s;
    }
    return '';
  }
  if (/^(https?:|file:\/\/)/i.test(s)) return s;
  if (/^\/api\//i.test(s)) return `${API}${s}`;
  if (s.startsWith('~/') && HOME_DIR) return 'file://' + encodeURI(HOME_DIR + s.slice(1));
  if (s.startsWith('/')) return 'file://' + encodeURI(s);
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(s)) return '';
  return s;
}

/**
 * Split streaming markdown into completed, immutable top-level blocks and a live tail.
 * Never splits inside an open fenced code block, table, list, or blockquote continuation.
 */
function splitStableMarkdownBlocks(raw) {
  const text = String(raw || '').replace(/\r\n/g, '\n');
  const lines = text.split('\n');
  const blocks = [];
  let inFence = false;
  let buf = [];

  const isContinuationLine = (ln) => {
    const t = ln.trim();
    if (!t) return false;
    return (
      /^(?:[-*•](?:\s+|$)|\d+[.)]?(?:\s+|$))/.test(t) ||
      t.startsWith('|') ||
      /^>\s?/.test(t) ||
      /^\s{2,}/.test(ln)
    );
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const trimmed = line.trim();
    if (/^```/.test(trimmed)) {
      if (!inFence) {
        if (buf.length && buf.some((l) => l.trim())) {
          blocks.push(buf.join('\n'));
          buf = [];
        }
        inFence = true;
        buf.push(line);
      } else {
        buf.push(line);
        inFence = false;
        blocks.push(buf.join('\n'));
        buf = [];
      }
      continue;
    }

    if (inFence) {
      buf.push(line);
      continue;
    }

    if (trimmed === '') {
      // Look ahead to see if a non-blank line follows to confirm this block is complete
      let nextIdx = i + 1;
      while (nextIdx < lines.length && lines[nextIdx].trim() === '') nextIdx++;
      if (nextIdx < lines.length && buf.some((l) => l.trim()) && !isContinuationLine(lines[nextIdx])) {
        blocks.push(buf.join('\n'));
        buf = [];
        continue;
      }
    }
    buf.push(line);
  }

  return {
    stable: blocks,
    tail: buf.join('\n').replace(/^\n+/, ''),
  };
}

/* ── Sandboxed HTML/SVG Preview & Markdown Renderer ─────────────────────── */

// Block markdown & sandboxed HTML/SVG preview helpers live in modules/markdown-blocks.js.

const INLINE_HTML_TAGS = new Set([
  'b', 'strong', 'em', 'i', 'u', 's', 'del', 'mark', 'small',
  'sub', 'sup', 'code', 'span', 'kbd', 'abbr', 'q'
]);

const SAFE_INLINE_CLASSES = new Set([
  'badge', 'pill', 'tag', 'muted', 'dim', 'accent', 'ok', 'warn', 'err'
]);

function allowInlineHtml(s) {
  // Strip SOH (\u0001) bytes before sentinel substitution so caller-owned NUL sentinels (e.g. \u0000CODE0\u0000) survive.
  const slots = [];
  const withSlots = String(s ?? '').replace(/\u0001/g, '').replace(
    /<\/?([a-zA-Z][a-zA-Z0-9]*)(?:\s[^>]*)?>/g,
    (match, tag) => {
      const t = tag.toLowerCase();
      if (!INLINE_HTML_TAGS.has(t)) return match;
      // Strip any attributes except safe text style / allowlisted badge classes on span/mark.
      const isClose = match.startsWith('</');
      let safe = isClose ? `</${t}>` : `<${t}>`;
      if (!isClose && (t === 'span' || t === 'mark')) {
        const styleMatch = match.match(/style="([^"]*)"/i);
        const clsMatch = match.match(/class="([^"]*)"/i);
        const safeStyle = styleMatch ? safeStyleAttr(styleMatch[1]) : '';
        const safeCls = clsMatch
          ? clsMatch[1]
              .split(/\s+/)
              .map((c) => c.trim())
              .filter((c) => SAFE_INLINE_CLASSES.has(c))
              .join(' ')
          : '';
        const attrs = [];
        if (safeStyle) attrs.push(`style="${safeStyle}"`);
        if (safeCls) attrs.push(`class="${safeCls}"`);
        safe = attrs.length ? `<${t} ${attrs.join(' ')}>` : `<${t}>`;
      }
      slots.push(safe);
      return `\u0001HTML${slots.length - 1}\u0001`;
    }
  );
  const escaped = escHtml(withSlots);
  return escaped.replace(/\u0001HTML(\d+)\u0001/g, (_m, i) => slots[Number(i)]);
}

function safeStyleAttr(style) {
  // Only allow safe inline text styling; block layout/overlay spoofing, url(), expression(), @import, javascript:.
  return String(style)
    .split(';')
    .map((decl) => decl.trim())
    .filter((decl) => /^(color|font-weight|font-style|text-decoration|opacity)\s*:/i.test(decl))
    .filter((decl) => !/(?:url\s*\(|expression\s*\(|@import|javascript:|behavior\s*:)/i.test(decl))
    .map((decl) => decl.replace(/[^a-zA-Z0-9\s:;#%.,()_-]/g, ''))
    .filter(Boolean)
    .join('; ')
    .slice(0, 200);
}

function inlineMd(s) {
  const codeSlots = [];
  const codeRawSlots = [];
  const cleanInput = String(s ?? '').replace(/\u0000/g, '');
  const withCodeSlots = cleanInput.replace(/`([^`\n]+)`/g, (_m, inner) => {
    const idx = codeSlots.length;
    codeRawSlots.push(inner);
    codeSlots.push(`<code>${escHtml(inner)}</code>`);
    return `\u0000CODE${idx}\u0000`;
  });
  const restoreRawCode = (str) =>
    String(str ?? '').replace(/\u0000CODE(\d+)\u0000/g, (_m, i) => codeRawSlots[Number(i)] ?? '');
  let e = allowInlineHtml(withCodeSlots);

  e = e.replace(/!\[([^\]]*)\]\(([^)]+)\)/g, (_m, alt, rawSrc) => {
    const cleanSrc = unescapeBasicEntities(restoreRawCode(rawSrc));
    const cleanAlt = unescapeBasicEntities(restoreRawCode(alt));
    const src = resolveAssetSrc(cleanSrc);
    return `<img class="inline-img inline-img-sm" src="${escAttr(src)}" alt="${escAttr(cleanAlt)}" data-fullsrc="${escAttr(src)}" data-caption="${escAttr(cleanAlt)}" loading="lazy" />`;
  });

  e = e.replace(/\[([^\]]+)\]\(([^)]+)\)/g, (_m, label, rawUrl) => {
    const cleanUrl = unescapeBasicEntities(restoreRawCode(rawUrl));
    const isLocalHtml = /\.(html?|svg)$/i.test(cleanUrl) && !/^https?:\/\//i.test(cleanUrl);
    const previewBtn = isLocalHtml
      ? ` <button class="inline-preview-btn" data-preview-html="${escAttr(cleanUrl)}">Preview</button>`
      : '';
    return `<a class="md-link" href="#" data-open-path="${escAttr(cleanUrl)}">${label}</a>${previewBtn}`;
  });

  e = e.replace(/\*\*\*([^\s*](?:[^*]*[^\s*])?)\*\*\*/g, '<strong><em>$1</em></strong>');
  e = e.replace(/\*\*([^\s*](?:[^*]*[^\s*])?)\*\*/g, '<strong>$1</strong>');
  e = e.replace(/(^|[\s([{"']|&quot;|&#39;)_([^\s_](?:[^_]*[^\s_])?)_(?=[\s)\]}.,!?;:'"]|&quot;|&#39;|$)/g, '$1<em>$2</em>');
  e = e.replace(/(^|[\s([{"']|&quot;|&#39;)\*([^\s*](?:[^*]*[^\s*])?)\*(?=[\s)\]}.,!?;:'"]|&quot;|&#39;|$)/g, '$1<em>$2</em>');
  e = e.replace(/~~([^~]+)~~/g, '<del>$1</del>');

  return e.replace(/\u0000CODE(\d+)\u0000/g, (_m, i) => codeSlots[Number(i)] ?? '');
}

/* ── Global Event Delegation (Iframe Resize, Lightbox, Copy, Shortcuts) ─── */

window.addEventListener('message', (ev) => {
  const d = ev.data;
  if (!d || !d.__modestyFrameId || !d.height) return;
  const iframe = document.getElementById('frame_' + d.__modestyFrameId);
  if (!iframe || ev.source !== iframe.contentWindow || iframe.dataset.expanded === '1') return;
  const targetH = Math.max(64, Math.min(4000, Math.ceil(Number(d.height))));
  if (Math.abs(iframe.offsetHeight - targetH) > 2) {
    iframe.style.height = targetH + 'px';
    if (iframe.closest('#chat')) scrollChat(false);
  }
});

function openLightbox(src, caption) {
  const safeSrc = resolveAssetSrc(src);
  if (!safeSrc) return;
  let lb = document.getElementById('modesty-lightbox');
  const closeLightbox = () => {
    lb.classList.remove('open');
    window.StudioModules?.ModalManager?.close?.(lb);
  };
  if (!lb) {
    lb = document.createElement('div');
    lb.id = 'modesty-lightbox';
    lb.className = 'lightbox';
    lb.setAttribute('role', 'dialog');
    lb.setAttribute('aria-modal', 'true');
    lb.setAttribute('aria-label', 'Image preview');
    lb.innerHTML = `<div class="lightbox-inner"><img id="lb-img" alt="" /><div class="lightbox-bar"><span id="lb-cap"></span><div class="lightbox-btns"><button id="lb-open" class="btn-ghost">Open External</button><button id="lb-close" class="btn-ghost">Close</button></div></div></div>`;
    lb.addEventListener('click', (e) => {
      if (e.target === lb || e.target.id === 'lb-close') {
        lb.classList.remove('open');
        window.StudioModules?.ModalManager?.close?.(lb);
      }
    });
    document.body.appendChild(lb);
  }
  lb.querySelector('#lb-img').src = safeSrc;
  lb.querySelector('#lb-cap').textContent = caption || safeSrc;
  lb.querySelector('#lb-open').onclick = () => {
    if (window.modestyDesktop?.openPath) {
      window.modestyDesktop.openPath(safeSrc);
    } else if (/^https?:\/\//i.test(safeSrc)) {
      window.open(safeSrc, '_blank', 'noopener,noreferrer');
    }
  };
  lb.classList.add('open');
  window.StudioModules?.ModalManager?.open?.(lb, closeLightbox, { initialFocus: '#lb-close' });
}

document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') {
    if (e.defaultPrevented) return;
    const effPop = document.getElementById('composer-effort-popover');
    if (effPop && !effPop.classList.contains('hidden')) {
      effPop.classList.add('hidden');
      document.getElementById('composer-effort-pill')?.setAttribute('aria-expanded', 'false');
      return;
    }
    if (window.StudioModules?.SubagentsPanel?.isOpen?.()) {
      window.StudioModules.SubagentsPanel.close();
      return;
    }
    if (window.StudioModules?.JobsPanel?.isOpen?.()) {
      window.StudioModules.JobsPanel.close();
      return;
    }
    if (window.StudioModules?.PeersPanel?.isOpen?.()) {
      window.StudioModules.PeersPanel.close();
      return;
    }
    if (window.StudioModules?.SitesPanel?.isOpen?.()) {
      window.StudioModules.SitesPanel.close();
      return;
    }
    for (const mid of ['nocturne-model-modal', 'nocturne-slash-modal', 'nocturne-artifact-modal']) {
      const m = document.getElementById(mid);
      if (m && !m.classList.contains('hidden')) {
        m._cancelPendingSearch?.();
        m.classList.add('hidden');
        return;
      }
    }
    if (window.StudioModules?.Omnibox?.isOpen?.()) {
      window.StudioModules.Omnibox.close();
      return;
    }
    if (window.StudioModules?.HarnessErgonomics?.isTasksPopoverOpen?.()) {
      window.StudioModules.HarnessErgonomics.closeTasksPopover();
      return;
    }
    const scopePop = document.getElementById('scope-popover');
    const auditPop = document.getElementById('audit-seal-popover');
    if ((scopePop && !scopePop.classList.contains('hidden')) || (auditPop && !auditPop.classList.contains('hidden'))) {
      window.StudioModules?.ScopeFrame?.closeAllPopovers?.();
      scopePop?.classList.add('hidden');
      auditPop?.classList.add('hidden');
      return;
    }
    const splitCtx = document.getElementById('split-pane-ctx-menu');
    if (splitCtx && !splitCtx.classList.contains('hidden')) {
      splitCtx.classList.add('hidden');
      return;
    }
    const slashTray = document.getElementById('slash-autocomplete-tray');
    if (slashTray && !slashTray.classList.contains('hidden')) {
      slashTray.classList.add('hidden');
      return;
    }
    // Check ModalManager & any open modal, dialog, lens, or popover before aborting a stream
    if (window.StudioModules?.ModalManager?.closeTop?.()) {
      return;
    }
    const openOverlay = document.querySelector(
      '.nocturne-modal-backdrop:not(.hidden), .modal-backdrop:not(.hidden), .studio-popover:not(.hidden), [role="dialog"].open, [role="dialog"]:not(.hidden):not(#modesty-lightbox)'
    );
    if (openOverlay) {
      openOverlay.classList.add('hidden');
      openOverlay.classList.remove('open');
      return;
    }
    const lb = document.getElementById('modesty-lightbox');
    if (lb?.classList.contains('open')) {
      lb.classList.remove('open');
    } else if (busy) {
      stopSessionStream(currentSession, true);
    } else if (window.StudioModules?.SplitChat?.isStreaming?.()) {
      window.StudioModules.SplitChat.abort();
    }
    return;
  }
  if ((e.ctrlKey || e.metaKey) && !e.shiftKey) {
    const k = e.key.toLowerCase();
    if (k === 'n') {
      e.preventDefault();
      createNewChat();
    } else if (k === 'k') {
      e.preventDefault();
      if (window.StudioModules?.Omnibox) {
        window.StudioModules.Omnibox.toggle();
      } else {
        $('#sidebar')?.classList.remove('collapsed');
        $('#session-search')?.focus();
      }
    } else if (k === 'b') {
      e.preventDefault();
      toggleSidebar();
    } else if (k === 't') {
      e.preventDefault();
      cycleThinkingEffort();
    } else if (k === 'g') {
      e.preventDefault();
      window.StudioModules?.ScopeFrame?.toggleScopeMenu?.();
    } else if (e.key === '\\') {
      e.preventDefault();
      toggleSplitCanvas();
    }
  }
});

document.addEventListener('click', async (ev) => {
  const copyBtn = ev.target.closest('.copy-btn');
  if (copyBtn) {
    const el = document.getElementById(copyBtn.dataset.copy);
    if (el) {
      copyToClipboard(el.textContent || '', () => {
        copyBtn.textContent = 'Copied';
        setTimeout(() => { copyBtn.textContent = 'Copy'; }, 1200);
      });
    }
    return;
  }

  const tabBtn = ev.target.closest('.html-tab');
  if (tabBtn) {
    const id = tabBtn.dataset.target;
    const mode = tabBtn.dataset.mode;
    const card = tabBtn.closest('.html-card');
    card.querySelectorAll('.html-tab').forEach((b) => b.classList.toggle('active', b === tabBtn));
    card.querySelector(`#prev_${id}`)?.classList.toggle('hidden', mode !== 'preview');
    card.querySelector(`#srcwrap_${id}`)?.classList.toggle('hidden', mode !== 'source');
    return;
  }

  const splitHtmlBtn = ev.target.closest('[data-split-html]');
  if (splitHtmlBtn) {
    const id = splitHtmlBtn.dataset.splitHtml;
    const codeEl = document.getElementById('src_' + id);
    if (codeEl) {
      openSplitCanvas({
        tab: 'screen',
        title: 'HTML Preview',
        subtitle: 'Interactive artifact in Inspector',
        kind: 'html',
        html: codeEl.textContent || '',
      });
    }
    return;
  }

  const img = ev.target.closest('.inline-img');
  if (img) {
    openLightbox(img.dataset.fullsrc || img.src, img.dataset.caption || img.alt);
    return;
  }

  const diffBtn = ev.target.closest('[data-inspect-diff]');
  if (diffBtn) {
    const codeEl = document.getElementById(diffBtn.dataset.inspectDiff);
    if (codeEl) {
      openSplitCanvas({
        tab: 'screen',
        title: 'Unified Diff',
        subtitle: 'Inspecting patch in Inspector',
        kind: 'diff',
        diff: codeEl.textContent || '',
      });
    }
    return;
  }

  const prevBtn = ev.target.closest('[data-preview-html]');
  if (prevBtn && window.modestyDesktop?.readHtmlFile) {
    const res = await window.modestyDesktop.readHtmlFile(prevBtn.dataset.previewHtml);
    if (res?.ok) {
      openSplitCanvas({
        tab: 'screen',
        title: res.path.split('/').pop() || 'HTML Preview',
        subtitle: res.path,
        kind: 'html',
        html: res.content,
      });
      addMessage('assistant', `**Inline Preview:** \`${res.path}\`\n\n\`\`\`html\n${res.content}\n\`\`\``);
    } else {
      addMessage('assistant', `> **Preview failed:** ${res?.error || 'Could not read file'}`);
    }
    return;
  }

  const link = ev.target.closest('[data-open-path]');
  if (link) {
    ev.preventDefault();
    const target = link.dataset.openPath || '';
    if (window.modestyDesktop?.openPath) {
      window.modestyDesktop.openPath(target);
    } else if (/^https?:\/\//i.test(target)) {
      window.open(target, '_blank', 'noopener,noreferrer');
    }
  }
});

/* ── App State & Initialization ─────────────────────────────────────────── */

let pendingCount = 0;
let autoApproveEnabled = false;
let liveTirEnabled = true;
let defaultSystemPrompt = '';
let activeModel = 'qwen4-35b-a3b';
let activeThinkingLevel = 'high';
let availableModels = [];
let lastUserPrompt = '';
const EFFORT_ORDER = ['off', 'low', 'medium', 'high', 'max'];
const EFFORT_LABELS = { off: 'Off', low: 'Low', medium: 'Med', high: 'High', max: 'Max' };
let promptHistory = [];
let promptHistoryIdx = -1;
try {
  const savedHist = JSON.parse(sessionStorage.getItem('modesty_prompt_history') || '[]');
  if (Array.isArray(savedHist)) promptHistory = savedHist.slice(-40);
} catch {}

function recordPromptHistory(text) {
  const clean = String(text || '').trim();
  if (!clean) return;
  lastUserPrompt = clean;
  if (promptHistory[promptHistory.length - 1] !== clean) {
    promptHistory.push(clean);
    if (promptHistory.length > 40) promptHistory = promptHistory.slice(-40);
    try { sessionStorage.setItem('modesty_prompt_history', JSON.stringify(promptHistory)); } catch {}
  }
  promptHistoryIdx = -1;
}

function syncEffortPillUi() {
  const lbl = $('#composer-effort-label');
  if (lbl) lbl.textContent = EFFORT_LABELS[activeThinkingLevel] || activeThinkingLevel;
  $$('#composer-effort-popover [data-effort-pick]').forEach((btn) => {
    btn.classList.toggle('active', btn.dataset.effortPick === activeThinkingLevel);
  });
}

function cycleThinkingEffort() {
  const idx = EFFORT_ORDER.indexOf(activeThinkingLevel);
  const next = EFFORT_ORDER[(idx + 1) % EFFORT_ORDER.length];
  selectModelOrThinking(null, next);
}

function syncComposerScopeChip(scope) {
  const chip = $('#composer-scope-chip');
  const ta = $('#msg');
  const sc = scope || window.StudioModules?.ScopeFrame?.getActive?.();
  if (!sc) return;
  const isVaulted = Boolean(sc.no_rsi_export);
  const isNonDefault = sc.name && sc.name !== 'code' && sc.name !== 'default';
  if (chip) {
    if (isVaulted || isNonDefault) {
      chip.classList.remove('hidden');
      chip.classList.toggle('vaulted', isVaulted);
      chip.textContent = isVaulted ? `🔒 ${sc.label || sc.name} · Private` : `${sc.label || sc.name}`;
    } else {
      chip.classList.add('hidden');
    }
  }
  if (ta) {
    ta.placeholder = isVaulted
      ? `Ask Modesty in ${sc.label || sc.name} (Private · No RSI export)…`
      : 'Ask Modesty anything… (drop or paste files & images)';
  }
}

function syncEmptyChatLayout() {
  const pane = $('#chat-pane');
  const chat = $('#chat');
  if (!pane || !chat) return;
  const hasMessages = Boolean(chat.querySelector('.msg-row'));
  pane.classList.toggle('is-empty', !hasMessages);
}

function toggleSidebar() {
  const sidebar = $('#sidebar');
  if (!sidebar) return;
  const collapsed = sidebar.classList.toggle('collapsed');
  $('#sidebar-toggle')?.setAttribute('aria-pressed', collapsed ? 'true' : 'false');
  localStorage.setItem('modesty_sidebar_collapsed', collapsed ? '1' : '0');
}

// MOD-556: per-theme type scale (Classic Light x1.18, mirroring mobile MOD-548).
// Applied inside applyReadingPrefs on top of the user's stored base size; the
// stored preference itself is never rewritten by a theme.
const THEME_TYPE_SCALE = { 'classic-light': 1.18 };
let activeThemeTypeScale = 1;

function applyTheme(name) {
  const normalized = name === 'm01-pill' ? 'nocturne' : name;
  const t = VALID_THEMES.includes(normalized) ? normalized : 'rack';
  activeThemeTypeScale = THEME_TYPE_SCALE[t] || 1;
  document.documentElement.dataset.theme = t;
  document.body.dataset.theme = t;
  try {
    applyReadingPrefs(localStorage.getItem('modesty_font_size') || '15px', localStorage.getItem('modesty_col_width') || '820px', localStorage.getItem('modesty_live_tir') !== '0', localStorage.getItem('modesty_default_trace') !== '0');
  } catch {}
  $$('[data-pick-theme]').forEach((el) => el.classList.toggle('active', el.dataset.pickTheme === t));
  studioEmit('theme:changed', t);
}

function applyReadingPrefs(fontSize, colWidth, liveTir, defaultTrace) {
  const pxNum = Math.min(22, Math.max(12, (parseFloat(fontSize) || 15) * activeThemeTypeScale));
  const pxStr = `${Number(pxNum.toFixed(1))}px`;
  const uiPxStr = `${Number(Math.max(11, pxNum - 1).toFixed(1))}px`;
  document.documentElement.style.setProperty('--chat-font-size', pxStr);
  document.documentElement.style.setProperty('--ui-font-size', uiPxStr);
  document.body.style.setProperty('--chat-font-size', pxStr);
  document.body.style.setProperty('--ui-font-size', uiPxStr);
  document.documentElement.style.setProperty('--chat-max-width', colWidth || '820px');
  liveTirEnabled = liveTir !== false;
  if ($('#show-thinking')) $('#show-thinking').checked = Boolean(defaultTrace);
}

function renderAutoExecBtn() {
  const btn = $('#auto-exec-btn');
  const lbl = $('#auto-exec-label');
  if (!btn || !lbl) return;
  btn.classList.toggle('on', autoApproveEnabled);
  btn.setAttribute('aria-pressed', autoApproveEnabled ? 'true' : 'false');
  lbl.textContent = autoApproveEnabled ? 'Auto' : 'Confirm';
}

async function setAutoApprove(enabled) {
  try {
    const r = await apiFetch('/api/policy/auto-approve', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ enabled }),
    });
    if (!r.ok) return;
    const d = await r.json();
    autoApproveEnabled = Boolean(d.auto_approve);
    renderAutoExecBtn();
    const setAuto = $('#set-auto-approve');
    if (setAuto) setAuto.checked = autoApproveEnabled;
  } catch {}
}

function setStreamingUi(isStreaming) {
  busy = isStreaming;
  if (!isStreaming) {
    document.body.dataset.workMode = 'idle';
  } else if (!document.body.dataset.workMode || document.body.dataset.workMode === 'idle') {
    document.body.dataset.workMode = 'thinking';
  }
  const sendBtn = $('#send');
  if (sendBtn) {
    sendBtn.classList.toggle('streaming', isStreaming);
    sendBtn.title = isStreaming ? 'Stop generating (Esc)' : 'Send (Enter)';
  }
  $('#send-ico')?.classList.toggle('hidden', isStreaming);
  $('#stop-ico')?.classList.toggle('hidden', !isStreaming);
  updateSysState();
}

function updateSysState() {
  const mode = pendingCount > 0 ? 'alert' : busy ? 'busy' : 'normal';
  document.body.dataset.sysState = mode;
  const cond = $('#condition-pill');
  if (!cond) return;
  if (mode === 'alert') cond.textContent = `Approval (${pendingCount})`;
  else if (mode === 'busy') cond.textContent = 'Thinking…';
  else cond.textContent = 'Ready';
}

async function createNewChat() {
  sessionEpoch++;
  const myEpoch = sessionEpoch;
  try {
    const r = await apiFetch('/api/sessions', buildCreateSessionInit());
    if (myEpoch !== sessionEpoch) return;
    if (r.ok) {
      const d = await r.json();
      currentSession = d.id;
    } else {
      currentSession = null;
    }
  } catch {
    if (myEpoch !== sessionEpoch) return;
    currentSession = null;
  }
  currentSessionTitle = 'New chat';
  syncCurrentSessionStreamUi();
  resetChatView();
  switchView('chat');
  $('#header-title').textContent = currentSessionTitle;
  studioEmit('session:changed', currentSession);
  await refreshSessions();
  $('#msg')?.focus();
}

function resetChatView() {
  const empty = $('#empty-state');
  const chat = $('#chat');
  chat.innerHTML = '';
  lastUserPrompt = '';
  renderedSessionSig = '';
  if (empty) {
    empty.classList.remove('hidden');
    chat.appendChild(empty);
  }
  syncEmptyChatLayout();
}

const SETTINGS_SUBVIEWS = new Set(['settings', 'appearance', 'memory', 'rsi', 'gateways', 'plugins', 'audit', 'approvals']);

function switchView(name) {
  const inSettingsHub = SETTINGS_SUBVIEWS.has(name);
  document.body.dataset.activeView = name;
  $$('.nav-item').forEach((b) => {
    const v = b.dataset.view;
    b.classList.toggle('active', v === name || (inSettingsHub && v === 'settings'));
  });
  $$('.subnav-tab').forEach((t) => t.classList.toggle('active', t.dataset.subview === name));
  const subnav = $('#settings-subnav');
  if (subnav) subnav.classList.toggle('hidden', !inSettingsHub);
  $$('.view').forEach((v) => v.classList.toggle('active', v.id === `view-${name}`));
  if (name === 'chat') {
    $('#header-title').textContent = currentSession ? (currentSessionTitle || 'Chat') : 'Chat';
  } else {
    $('#header-title').textContent = VIEW_TITLES[name] || 'Modesty';
  }
  if (name === 'memory') loadMemory();
  if (name === 'gateways') loadGateways();
  if (name === 'approvals') loadApprovals();
  if (name === 'rsi') loadRsi();
  if (name === 'audit') loadAudit();
  if (name === 'plugins') loadPluginsAndVault();
  if (name === 'settings' || name === 'appearance') loadSettings();
}

/* ── Status & Sessions ──────────────────────────────────────────────────── */

let lastModelOptionsSig = '';

function renderModelAndThinking() {
  const sel = $('#composer-model-select');
  if (sel) {
    const list = availableModels.length
      ? availableModels
      : [{ id: activeModel, loaded: true }];
    const hasActive = list.some((m) => m.id === activeModel);
    const items = hasActive ? list : [{ id: activeModel, loaded: false }, ...list];
    const sig = items.map((m) => `${m.id}:${m.loaded ? 1 : 0}:${m.provider || ''}`).join('|');
    if (sig !== lastModelOptionsSig) {
      lastModelOptionsSig = sig;
      sel.innerHTML = '';
      const groups = { local: [], nous: [], openrouter: [], gemini: [], other: [] };
      for (const m of items) {
        const p = (m.provider || (m.id.startsWith('nous/') ? 'nous' : m.id.startsWith('openrouter/') ? 'openrouter' : m.id.startsWith('gemini/') ? 'gemini' : 'local')).toLowerCase();
        (groups[p] || groups.other).push(m);
      }
      const labels = [
        ['local', 'Local GPU'],
        ['nous', 'Nous Portal'],
        ['openrouter', 'OpenRouter'],
        ['gemini', 'Google Gemini'],
        ['other', 'Other'],
      ];
      const multiGroup = labels.filter(([k]) => groups[k].length > 0).length > 1;
      for (const [k, lbl] of labels) {
        if (!groups[k].length) continue;
        const container = multiGroup ? document.createElement('optgroup') : sel;
        if (multiGroup) container.label = lbl;
        for (const m of groups[k]) {
          const opt = document.createElement('option');
          opt.value = m.id;
          const shortName = m.id.includes('/') ? m.id.split('/').slice(-1)[0] : m.id;
          opt.textContent = m.loaded ? `${shortName} ●` : shortName;
          container.appendChild(opt);
        }
        if (multiGroup) sel.appendChild(container);
      }
    }
    if (document.activeElement !== sel || sel.value !== activeModel) {
      sel.value = activeModel;
    }
  }
  $$('#composer-think-seg .think-opt').forEach((btn) => {
    btn.classList.toggle('active', btn.dataset.think === activeThinkingLevel);
  });
  syncEffortPillUi();
  if ($('#model-label')) $('#model-label').textContent = activeModel;
  if ($('#set-model') && document.activeElement !== $('#set-model')) {
    $('#set-model').value = activeModel;
  }
  if ($('#set-thinking-level')) {
    $('#set-thinking-level').value = activeThinkingLevel;
  }
}

let loadModelsInFlight = false;
window.loadModels = loadModels;
window.apiFetch = apiFetch;
window.loadPluginsAndVault = loadPluginsAndVault;
async function loadModels(force = false) {
  if (!force && document.hidden) return true;
  if (loadModelsInFlight) return true;
  loadModelsInFlight = true;
  try {
    const r = await apiFetch('/api/models');
    if (!r.ok) return false;
    const d = await r.json();
    lastModelsData = d;
    if (d.active_model) activeModel = d.active_model;
    if (d.thinking_level) activeThinkingLevel = d.thinking_level;
    if (Array.isArray(d.models)) availableModels = d.models;
    renderModelAndThinking();
    studioEmit('models:updated', d);
    return true;
  } catch {
    return false;
  } finally {
    loadModelsInFlight = false;
  }
}

async function selectModelOrThinking(model, thinkingLevel) {
  const payload = {};
  if (model) {
    activeModel = model;
    payload.model = model;
  }
  if (thinkingLevel) {
    activeThinkingLevel = thinkingLevel;
    payload.thinking_level = thinkingLevel;
  }
  renderModelAndThinking();
  studioEmit('model:changed', { active_model: activeModel, thinking_level: activeThinkingLevel });
  try {
    const r = await apiFetch('/api/model', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
    if (r.ok) {
      const d = await r.json();
      if (d.active_model) activeModel = d.active_model;
      if (d.thinking_level) activeThinkingLevel = d.thinking_level;
      renderModelAndThinking();
      studioEmit('model:changed', { active_model: activeModel, thinking_level: activeThinkingLevel });
    }
  } catch {}
}

let activeCtxTokens = 262144;
let activeKvTokens = 0;
let activeKvHitPct = null;
let kvPulseTimer = null;

function formatCompactTokens(n) {
  const v = Math.max(0, Math.round(Number(n || 0)));
  if (v === 0) return '0%';
  if (v >= 10240) return `${Math.round(v / 1024)}K`;
  if (v >= 1024) return `${(v / 1024).toFixed(1)}K`;
  return `${v}`;
}

function updateKvMeter(opts = {}) {
  if (typeof opts.ctx === 'number' && opts.ctx > 0) activeCtxTokens = opts.ctx;
  if (typeof opts.tokens === 'number') activeKvTokens = Math.max(0, Math.round(opts.tokens));
  if (typeof opts.delta === 'number') activeKvTokens = Math.max(0, Math.round(activeKvTokens + opts.delta));
  if (typeof opts.hitPct === 'number' && !Number.isNaN(opts.hitPct)) activeKvHitPct = opts.hitPct;

  const fill = $('#kv-fill');
  const lbl = $('#kv-label');
  const row = $('#kv-meter-row');
  if (!fill) return;

  const rawPct = activeCtxTokens > 0 ? (activeKvTokens / activeCtxTokens) * 100 : 0;
  const clamped = Math.min(100, Math.max(0, rawPct));
  fill.style.width = `${clamped.toFixed(2)}%`;
  fill.classList.toggle('warn', clamped >= 75 && clamped < 90);
  fill.classList.toggle('hot', clamped >= 90);

  if (opts.pulse) {
    fill.classList.add('pulse');
    clearTimeout(kvPulseTimer);
    kvPulseTimer = setTimeout(() => fill.classList.remove('pulse'), 1400);
  }

  if (lbl) {
    lbl.textContent = activeKvTokens > 0 ? formatCompactTokens(activeKvTokens) : '0%';
  }
  if (row) {
    const ctxK = Math.round(activeCtxTokens / 1024);
    const hitStr = activeKvHitPct != null ? ` · ${Math.round(activeKvHitPct)}% cache hit` : '';
    row.title = `KV Cache: ${activeKvTokens.toLocaleString()} / ${ctxK}K ctx (${clamped.toFixed(1)}%)${hitStr}`;
  }
}

let pollStatusInFlight = false;
async function pollStatus(force = false) {
  if (!force && document.hidden) return true;
  if (pollStatusInFlight) return true;
  pollStatusInFlight = true;
  try {
    const r = await apiFetch('/api/status');
    if (!r.ok) throw new Error(`HTTP ${r.status}`);
    const d = await r.json();
    const b = d.basalt || {};
    if (d.active_model) activeModel = d.active_model;
    else if (b.model) activeModel = b.model;
    if (d.thinking_level) activeThinkingLevel = d.thinking_level;
    $('#conn-dot')?.classList.toggle('online', Boolean(b.reachable));
    $('#gpu-conn-dot')?.classList.toggle('online', Boolean(b.reachable));
    renderModelAndThinking();
    $('#temp-label').textContent = b.temp_c ? `${Math.round(b.temp_c)}°C` : '—°C';
    $('#ctx-label').textContent = b.ctx ? `${Math.round(b.ctx / 1024)}K` : '—';
    if (b.ctx) updateKvMeter({ ctx: Number(b.ctx) });
    $('#plugins-chip').textContent = `${d.plugins || 0} MCP`;

    const used = Number(b.vram_used_mib || 0);
    const total = Number(b.vram_total_mib || 0);
    const pct = total > 0 ? Math.min(100, (used / total) * 100) : 0;
    $('#vram-label').textContent = total > 0
      ? `${(used / 1024).toFixed(1)} / ${(total / 1024).toFixed(1)} GiB`
      : (b.reachable ? (b.telemetry === false ? 'Remote · no telemetry' : 'Online') : 'Offline');
    $('#vram-fill').style.width = `${pct.toFixed(1)}%`;

    pendingCount = d.pending_approvals || 0;
    autoApproveEnabled = Boolean(d.auto_approve);
    renderAutoExecBtn();
    const badge = $('#approval-count');
    if (badge) {
      badge.textContent = pendingCount;
      badge.classList.toggle('hidden', pendingCount === 0);
    }
    const sideAlert = $('#sidebar-approvals-alert');
    const sideCount = $('#sidebar-approval-count');
    if (sideAlert && sideCount) {
      sideCount.textContent = pendingCount;
      sideAlert.classList.toggle('hidden', pendingCount === 0);
    }
    const nextActive = Array.isArray(d.active_sessions) ? d.active_sessions : [];
    const nextSet = new Set(nextActive);
    const finishedSessions = [];
    for (const prevSid of backendActiveSessions) {
      if (!nextSet.has(prevSid)) finishedSessions.push(prevSid);
    }
    let activeChanged = finishedSessions.length > 0 || nextSet.size !== backendActiveSessions.size;
    if (activeChanged) {
      backendActiveSessions.clear();
      for (const sid of nextSet) backendActiveSessions.add(sid);
      syncCurrentSessionStreamUi();
      window.StudioModules?.SplitChat?.onBackendActiveSessionsChanged?.(nextActive, finishedSessions);
      const shouldReconcileCurrent = Boolean(
        currentSession &&
        finishedSessions.includes(currentSession) &&
        !getSessionStream(currentSession)
      );
      refreshSessions().then((ok) => {
        if (ok && shouldReconcileCurrent) {
          syncOpenSessionFromPoll();
        }
      });
    }
    updateSysState();
    return true;
  } catch {
    $('#conn-dot')?.classList.remove('online');
    $('#gpu-conn-dot')?.classList.remove('online');
    $('#vram-label').textContent = 'Offline';
    return false;
  } finally {
    pollStatusInFlight = false;
  }
}

function sessionDayBucket(isoTs) {
  if (!isoTs) return 'Older';
  const d = new Date(isoTs);
  if (Number.isNaN(d.getTime())) return 'Older';
  const now = new Date();
  const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const startOfItem = new Date(d.getFullYear(), d.getMonth(), d.getDate());
  const diffDays = Math.round((startOfToday.getTime() - startOfItem.getTime()) / 86400000);
  if (diffDays <= 0) return 'Today';
  if (diffDays === 1) return 'Yesterday';
  if (diffDays <= 7) return 'Previous 7 Days';
  if (diffDays <= 30) return 'Previous 30 Days';
  try {
    return d.toLocaleDateString(undefined, { month: 'long', year: 'numeric' });
  } catch {
    return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}`;
  }
}

let lastSessionsSig = '';
let renderedSessionSig = '';

function syncRenderedSessionSig() {
  const s = cachedSessions.find((x) => x.id === currentSession);
  renderedSessionSig = s ? `${s.message_count}:${s.updated_at}` : '';
}

// MOD-39: refresh the open conversation when another device changed it.
// Never touches the composer (#msg lives outside #chat) and never runs
// while a local stream is busy, so nothing in progress gets clobbered.
async function syncOpenSessionFromPoll() {
  if (!currentSession || busy) return;
  const q = ($('#session-search')?.value || '').trim();
  const s = cachedSessions.find((x) => x.id === currentSession);
  if (!s) {
    // A filtered list can legitimately omit the open session; only treat
    // a miss as a remote delete when no search query is active.
    if (q) return;
    // Deleted on another device: close the open chat, same as the local delete path.
    sessionEpoch++;
    if (busy && activeAbort) activeAbort.abort();
    currentSession = null;
    currentSessionTitle = '';
    resetChatView();
    $('#header-title').textContent = 'Chat';
    studioEmit('session:changed', null);
    return;
  }
  const sig = `${s.message_count}:${s.updated_at}`;
  if (sig === renderedSessionSig) return;
  if (!$('#view-chat')?.classList.contains('active')) return;
  const sc = $('#chat-scroll');
  const wasPinned = chatPinnedToBottom;
  const prevTop = sc ? sc.scrollTop : 0;
  await selectSession(currentSession);
  if (sc && !wasPinned) {
    chatPinnedToBottom = false;
    sc.scrollTop = prevTop;
    updateScrollLatestPill();
  }
}
async function refreshSessions(force = false) {
  try {
    const q = ($('#session-search')?.value || '').trim();
    const url = q ? `/api/sessions?q=${encodeURIComponent(q)}` : '/api/sessions';
    const r = await apiFetch(url);
    if (!r.ok) return false;
    const list = await r.json().catch(() => null);
    if (!Array.isArray(list)) return false;
    cachedSessions = list;
    const el = $('#sessions');
    if (!el) return true;
    if (!force && el.querySelector('.session-rename-input')) {
      window.StudioModules?.SplitChat?.refreshSessions?.();
      return true;
    }
    const todayKey = new Date().toDateString();
    const sig = `${todayKey}|${q}|${currentSession || ''}|` + cachedSessions.map((s) => `${s.id}:${s.title || ''}:${s.origin || ''}:${s.message_count || 0}:${isSessionRunning(s.id) ? 1 : 0}:${sessionDayBucket(s.updated_at)}`).join(';');
    if (!force && sig === lastSessionsSig && el.children.length > 0) {
      window.StudioModules?.SplitChat?.refreshSessions?.();
      return true;
    }
    lastSessionsSig = sig;
    const prevScrollTop = el.scrollTop;
    const frag = document.createDocumentFragment();
    let lastBucket = '';
    for (const s of cachedSessions) {
      const bucket = sessionDayBucket(s.updated_at);
      if (bucket !== lastBucket) {
        lastBucket = bucket;
        const div = document.createElement('div');
        div.className = 'session-day-divider';
        div.textContent = bucket;
        frag.appendChild(div);
      }
      const cnt = s.message_count || 0;
      const rawTitle = (s.title || '').trim();
      const label = (!rawTitle || rawTitle === 'New session') ? 'New chat' : rawTitle;
      if (s.id === currentSession && label && label !== 'New chat' && label !== currentSessionTitle) {
        currentSessionTitle = label;
        if ($('#view-chat')?.classList.contains('active')) {
          $('#header-title').textContent = currentSessionTitle;
        }
      }
      const origin = typeof s.origin === 'string' ? s.origin.trim() : '';
      const running = isSessionRunning(s.id);
      const item = document.createElement('div');
      item.dataset.sessionId = s.id;
      item.className = 'session-item'
        + (s.id === currentSession ? ' active' : '')
        + (running ? ' running' : '')
        + (cnt === 0 ? ' empty-sess' : '')
        + (origin ? ' has-origin' : '');

      if (running) {
        const dot = document.createElement('span');
        dot.className = 'session-running-dot';
        dot.title = 'Session running';
        dot.setAttribute('aria-label', 'Running');
        item.appendChild(dot);
      }

      const metaWrap = document.createElement('div');
      metaWrap.className = 'session-meta';

      const titleSpan = document.createElement('span');
      titleSpan.className = 'session-title';
      titleSpan.textContent = label;
      titleSpan.title = label;
      metaWrap.appendChild(titleSpan);

      if (origin) {
        const originSpan = document.createElement('span');
        originSpan.className = 'session-origin';
        originSpan.textContent = origin;
        originSpan.title = origin;
        metaWrap.appendChild(originSpan);
      }

      const actions = document.createElement('div');
      actions.className = 'session-actions';

      const splitBtn = document.createElement('button');
      splitBtn.className = 'sess-act-btn';
      splitBtn.title = 'Open side-by-side (or drag onto chat)';
      splitBtn.textContent = '▥';
      splitBtn.onclick = (ev) => {
        ev.stopPropagation();
        window.StudioModules?.SplitChat?.open?.(s.id, label);
      };

      const renBtn = document.createElement('button');
      renBtn.className = 'sess-act-btn';
      renBtn.title = 'Rename thread';
      renBtn.textContent = '✎';
      renBtn.onclick = (ev) => {
        ev.stopPropagation();
        if (item.querySelector('.session-rename-input')) return;
        const inp = document.createElement('input');
        inp.type = 'text';
        inp.className = 'session-rename-input';
        inp.value = label;
        titleSpan.replaceWith(inp);
        inp.focus();
        inp.select();
        let committed = false;
        const finish = async (save) => {
          if (committed) return;
          committed = true;
          const next = inp.value.trim();
          if (save && next && next !== label) {
            try {
              const r = await apiFetch(`/api/sessions/${encodeURIComponent(s.id)}`, {
                method: 'PATCH',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ title: next }),
              });
              if (!r.ok) {
                showToast(`Rename failed (HTTP ${r.status}).`, 'warn');
              } else if (s.id === currentSession) {
                currentSessionTitle = next;
                if ($('#view-chat')?.classList.contains('active')) {
                  $('#header-title').textContent = next;
                }
              }
            } catch (err) {
              showToast(`Rename failed: ${err.message}`, 'warn');
            }
          }
          refreshSessions(true);
        };
        inp.onclick = (e) => e.stopPropagation();
        inp.onkeydown = (e) => {
          if (e.key === 'Enter') { e.preventDefault(); finish(true); }
          else if (e.key === 'Escape') { e.preventDefault(); finish(false); }
        };
        inp.onblur = () => finish(true);
      };

      const delBtn = document.createElement('button');
      delBtn.className = 'sess-act-btn del';
      delBtn.title = 'Delete thread';
      delBtn.textContent = '×';
      delBtn.onclick = async (ev) => {
        ev.stopPropagation();
        try {
          const r = await apiFetch(`/api/sessions/${encodeURIComponent(s.id)}`, { method: 'DELETE' });
          if (!r.ok) {
            showToast(`Delete failed (HTTP ${r.status}).`, 'warn');
            return;
          }
        } catch (err) {
          showToast(`Delete failed: ${err.message}`, 'warn');
          return;
        }
        window.StudioModules?.SplitChat?.onSessionDeleted?.(s.id);
        const deletedStream = getSessionStream(s.id);
        if (deletedStream) {
          activeSessionStreams.delete(s.id);
          deletedStream.abort.abort();
        }
        if (s.id === currentSession) {
          sessionEpoch++;
          currentSession = null;
          currentSessionTitle = '';
          syncCurrentSessionStreamUi();
          resetChatView();
          $('#header-title').textContent = 'Chat';
          studioEmit('session:changed', null);
        }
        refreshSessions(true);
      };

      actions.appendChild(splitBtn);
      actions.appendChild(renBtn);
      actions.appendChild(delBtn);
      item.appendChild(metaWrap);
      item.appendChild(actions);
      item.onclick = () => {
        if (window.StudioModules?.SplitChat?.routeSessionClick?.(s.id, label)) return;
        selectSession(s.id, label);
      };
      window.StudioModules?.SplitChat?.attachDragToSessionItem?.(item, s.id, label);
      frag.appendChild(item);
    }
    el.innerHTML = '';
    el.appendChild(frag);
    el.scrollTop = prevScrollTop;
    window.StudioModules?.SplitChat?.refreshSessions?.();
    return true;
  } catch {
    return false;
  }
}

function extractMessageTextAndImages(m) {
  let text = '';
  const images = [];
  const rawContent = m?.content;
  if (typeof rawContent === 'string') {
    text = rawContent;
  } else if (Array.isArray(rawContent)) {
    const textParts = [];
    for (const part of rawContent) {
      if (typeof part === 'string') {
        textParts.push(part);
      } else if (part && typeof part === 'object') {
        if (part.type === 'text' && typeof part.text === 'string') {
          textParts.push(part.text);
        } else if (part.type === 'image_url') {
          const url = typeof part.image_url === 'string'
            ? part.image_url
            : part.image_url?.url;
          if (url) images.push(url);
        } else if (part.type === 'image' && (part.url || part.data)) {
          images.push(part.url || part.data);
        }
      }
    }
    text = textParts.join('\n');
  } else if (rawContent != null) {
    text = String(rawContent);
  }
  if (Array.isArray(m?.images)) {
    for (const img of m.images) {
      const url = typeof img === 'string' ? img : (img?.url || img?.image_url?.url);
      if (url && !images.includes(url)) images.push(url);
    }
  }
  return { text, images };
}

async function selectSession(id, label) {
  const switching = id !== currentSession;
  if (switching) {
    sessionEpoch++;
  } else if (getSessionStream(id)) {
    switchView('chat');
    syncCurrentSessionStreamUi();
    scrollChat(true);
    return;
  }
  const myEpoch = sessionEpoch;
  const hadLiveStreamBeforeFetch = Boolean(getSessionStream(id));
  currentSession = id;
  if (label) currentSessionTitle = label;
  syncCurrentSessionStreamUi();
  switchView('chat');
  if (label) $('#header-title').textContent = label;
  let foundInList = false;
  $$('#sessions .session-item').forEach((item) => {
    const isAct = item.dataset.sessionId === id;
    if (isAct) foundInList = true;
    item.classList.toggle('active', isAct);
  });
  if (!foundInList) {
    await refreshSessions();
  } else {
    lastSessionsSig = '';
    window.StudioModules?.SplitChat?.refreshSessions?.();
  }
  const fetchSessionMessages = async () => {
    try {
      const r = await apiFetch(`/api/sessions/${encodeURIComponent(id)}/messages`);
      if (r.ok) {
        const parsed = await r.json().catch(() => []);
        if (Array.isArray(parsed)) return parsed;
      }
    } catch {}
    return [];
  };
  let msgs = await fetchSessionMessages();
  if (currentSession !== id || myEpoch !== sessionEpoch) return;
  let liveStream = getSessionStream(id);
  if (hadLiveStreamBeforeFetch && !liveStream) {
    // The background turn completed while /messages was in flight; re-fetch
    // once so the newly persisted assistant reply is guaranteed to appear.
    msgs = await fetchSessionMessages();
    if (currentSession !== id || myEpoch !== sessionEpoch) return;
    liveStream = getSessionStream(id);
  }
  const empty = $('#empty-state');
  const chat = $('#chat');
  chat.innerHTML = '';
  if (empty) {
    empty.classList.add('hidden');
    chat.appendChild(empty);
  }
  let rendered = 0;
  let estChars = 0;
  const assistantRows = [];
  for (const m of msgs) {
    if (m.role === 'system' || m.role === 'tool') continue;
    const { text: rawText, images: imgs } = extractMessageTextAndImages(m);
    const body = rawText.trim();
    const reasoning = (m.reasoning_content || '').trim();
    if (m.role === 'assistant' && !body && !reasoning && imgs.length === 0) continue;
    estChars += body.length + reasoning.length;
    const atts = imgs.map((url, idx) => ({
      kind: 'image',
      name: `image-${idx + 1}`,
      dataUrl: resolveAssetSrc(url),
    }));
    const row = addMessage(m.role === 'user' ? 'user' : 'assistant', rawText, false, atts, { deferLayout: true });
    if (m.role === 'user' && body) {
      lastUserPrompt = body;
    }
    if (m.role === 'assistant') {
      if (Array.isArray(m.tir_hops) && m.tir_hops.length > 0) {
        const act = ensureTirBar(row);
        for (const hop of m.tir_hops) {
          renderTirHopChip(act, hop);
        }
      }
      if (reasoning) {
        const panel = createReasoningPanel(false);
        panel.setComplete(reasoning, 0, null);
        row.insertBefore(panel.el, row.querySelector('.bubble'));
      }
      assistantRows.push(row);
    }
    rendered++;
  }
  liveStream = getSessionStream(id);
  if (liveStream) {
    if (empty) empty.classList.add('hidden');
    if (liveStream.userRow && rendered <= (liveStream.baseRenderedCount ?? -1)) {
      chat.appendChild(liveStream.userRow);
      rendered++;
    }
    if (liveStream.userText) {
      lastUserPrompt = liveStream.userText;
    }
    if (liveStream.row) {
      chat.appendChild(liveStream.row);
      rendered++;
    }
    if (Array.isArray(liveStream.extraNodes)) {
      for (const node of liveStream.extraNodes) {
        if (node && !node.dataset?.dismissed) {
          chat.appendChild(node);
        }
      }
    }
    liveStream.flushRender?.();
    syncEmptyChatLayout();
    updateKvMeter({ tokens: Math.round(estChars / 4) });
    scrollChat(true);
    requestAnimationFrame(() => scrollChat(true));
    syncCurrentSessionStreamUi();
  } else if (rendered === 0) {
    resetChatView();
    updateKvMeter({ tokens: 0 });
  } else {
    syncEmptyChatLayout();
    updateKvMeter({ tokens: Math.round(estChars / 4) });
    const lastAssist = assistantRows[assistantRows.length - 1];
    if (lastAssist && lastUserPrompt) {
      let foot = lastAssist.querySelector('.msg-footer');
      if (!foot) {
        foot = document.createElement('div');
        foot.className = 'msg-footer';
        lastAssist.appendChild(foot);
      }
      attachRetryButton(foot, lastUserPrompt);
    }
    scrollChat(true);
    requestAnimationFrame(() => scrollChat(true));
  }
  const curSess = cachedSessions.find((x) => x.id === id);
  renderedSessionSig = curSess ? `${curSess.message_count}:${curSess.updated_at}` : '';
  studioEmit('session:changed', id);

  // Restore Undo Turn checkpoint buttons across session reloads
  if (assistantRows.length > 0) {
    try {
      const cpRes = await apiFetch(`/api/checkpoints/${encodeURIComponent(id)}`);
      if (cpRes.ok && currentSession === id) {
        const cpData = await cpRes.json().catch(() => ({}));
        const cps = Array.isArray(cpData) ? cpData : (Array.isArray(cpData.checkpoints) ? cpData.checkpoints : []);
        if (cps.length > 0) {
          const count = Math.min(cps.length, assistantRows.length);
          const cpSlice = cps.slice(cps.length - count);
          const rowSlice = assistantRows.slice(assistantRows.length - count);
          for (let i = 0; i < count; i++) {
            const row = rowSlice[i];
            let foot = row.querySelector('.msg-footer');
            if (!foot) {
              foot = document.createElement('div');
              foot.className = 'msg-footer';
              row.appendChild(foot);
            }
            window.StudioModules?.HarnessErgonomics?.attachUndoCheckpointButton?.(foot, cpSlice[i], id);
          }
        }
      }
    } catch {}
  }
}

/* ── Chat UI Components (ReasoningPanel, TIR Pills, Approvals) ──────────── */

let chatPinnedToBottom = true;
let lastChatScrollTop = 0;
let lastProgrammaticScrollTop = -1;
let programmaticScrollUntil = 0;

function unpinChatScroll() {
  chatPinnedToBottom = false;
  programmaticScrollUntil = 0;
  lastProgrammaticScrollTop = -1;
}

function updateScrollLatestPill() {
  const sc = $('#chat-scroll');
  const pill = $('#scroll-latest-btn');
  if (!sc || !pill) return;
  const distFromBottom = sc.scrollHeight - sc.scrollTop - sc.clientHeight;
  const now = performance.now();
  const isProgrammatic =
    now < programmaticScrollUntil &&
    lastProgrammaticScrollTop >= 0 &&
    Math.abs(sc.scrollTop - lastProgrammaticScrollTop) <= 4;
  if (distFromBottom <= 36) {
    chatPinnedToBottom = true;
  } else if (!isProgrammatic && sc.scrollTop < lastChatScrollTop - 2) {
    chatPinnedToBottom = false;
  }
  lastChatScrollTop = sc.scrollTop;
  pill.classList.toggle('hidden', chatPinnedToBottom || distFromBottom <= 48);
}

function scrollChat(force = false) {
  const sc = $('#chat-scroll');
  if (!sc) return;
  if (force || chatPinnedToBottom) {
    chatPinnedToBottom = true;
    sc.scrollTop = sc.scrollHeight;
    lastChatScrollTop = sc.scrollTop;
    lastProgrammaticScrollTop = sc.scrollTop;
    programmaticScrollUntil = performance.now() + 80;
    $('#scroll-latest-btn')?.classList.add('hidden');
  } else {
    updateScrollLatestPill();
  }
}

/* ── Hairline, Ink Prism & Attachments (see modules/chat-widgets.js) ────── */

function attachRetryButton(foot, promptText) {
  if (!foot || !promptText || foot.querySelector('.retry-btn')) return;
  const retryBtn = document.createElement('button');
  retryBtn.type = 'button';
  retryBtn.className = 'fb-btn retry-btn';
  retryBtn.title = 'Regenerate response';
  retryBtn.textContent = '↻ Retry';
  retryBtn.onclick = () => {
    if (busy) return;
    const ta = $('#msg');
    if (!ta) return;
    ta.value = promptText;
    ta.dispatchEvent(new Event('input', { bubbles: true }));
    send();
  };
  foot.appendChild(retryBtn);
}

function addMessage(role, content, animate = false, attachments = [], opts = {}) {
  const detached = Boolean(opts.detached);
  if (!detached) {
    const empty = $('#empty-state');
    if (empty) empty.classList.add('hidden');
  }
  const chat = $('#chat');
  const row = document.createElement('div');
  row.className = `msg-row ${role}` + (animate ? ' entering' : '');
  const bubble = document.createElement('div');
  bubble.className = 'bubble' + (role === 'assistant' ? ' md' : '');
  if (attachments && attachments.length) {
    const attBox = document.createElement('div');
    attBox.className = 'msg-attachments';
    for (const a of attachments) {
      if (a.kind === 'image' && a.dataUrl) {
        const img = document.createElement('img');
        img.className = 'msg-att-img';
        img.src = a.dataUrl;
        img.alt = a.name || 'image';
        img.onclick = () => openLightbox?.(a.dataUrl, a.name || 'image');
        attBox.appendChild(img);
      } else {
        const chip = document.createElement('span');
        chip.className = 'msg-att-chip';
        chip.textContent = `📎 ${a.name || 'file'}${a.sizeLabel ? ` · ${a.sizeLabel}` : ''}`;
        attBox.appendChild(chip);
      }
    }
    bubble.appendChild(attBox);
  }
  if (role === 'assistant') {
    if (!content && !(attachments && attachments.length)) {
      bubble.classList.add('hidden');
    } else if (content) {
      bubble.innerHTML = renderMarkdown(content, false);
    }
  } else if (content) {
    const txt = document.createElement('div');
    txt.textContent = content;
    bubble.appendChild(txt);
  }
  row.appendChild(bubble);

  if (role === 'user' && content && content.trim()) {
    const actions = document.createElement('div');
    actions.className = 'user-actions';
    const copyBtn = document.createElement('button');
    copyBtn.type = 'button';
    copyBtn.className = 'fb-btn';
    copyBtn.textContent = 'Copy';
    copyBtn.title = 'Copy prompt';
    copyBtn.onclick = () => {
      copyToClipboard(content, () => {
        copyBtn.textContent = 'Copied';
        setTimeout(() => { copyBtn.textContent = 'Copy'; }, 1200);
      });
    };
    const editBtn = document.createElement('button');
    editBtn.type = 'button';
    editBtn.className = 'fb-btn';
    editBtn.textContent = 'Edit';
    editBtn.title = 'Load into composer to edit & re-run';
    editBtn.onclick = () => {
      const ta = $('#msg');
      if (!ta) return;
      ta.value = content;
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      ta.focus();
      ta.setSelectionRange(ta.value.length, ta.value.length);
    };
    actions.appendChild(copyBtn);
    actions.appendChild(editBtn);
    row.appendChild(actions);
  }

  if (!detached) {
    chat.appendChild(row);
    if (!opts.deferLayout) {
      syncEmptyChatLayout();
      scrollChat(animate || role === 'user');
    }
  }
  if (animate) {
    setTimeout(() => row.classList.remove('entering'), 620);
  }
  return row;
}

// ReasoningPanel, TIR bar & file-attach bar live in modules/chat-widgets.js.

async function consumeSseStream(res, onToolExecuted, streamCtx = null) {
  const streamEpoch = streamCtx?.streamEpoch ?? sessionEpoch;
  const streamEntry = streamCtx?.streamEntry || null;
  let streamSessionId = streamEntry?.sessionId ?? streamCtx?.streamSessionId ?? currentSession;
  const getStreamSessionId = () => streamEntry?.sessionId || streamSessionId || null;
  const isCancelledStream = () => Boolean(streamEntry?.abort?.signal?.aborted);
  const isVisibleSession = () => {
    if (isCancelledStream()) return false;
    const sid = getStreamSessionId();
    if (sid) return currentSession === sid;
    return streamEpoch === sessionEpoch;
  };
  const stepList = streamEntry?.steps || lastTurnSteps;

  if (!res || !res.ok) {
    let detail = res ? `HTTP ${res.status}` : 'No response from backend';
    try {
      const txt = await res.text();
      if (txt) {
        try {
          const parsed = JSON.parse(txt);
          detail = parsed.error || parsed.message || detail;
        } catch {
          detail = txt.trim().slice(0, 300) || detail;
        }
      }
    } catch {}
    if (isVisibleSession()) {
      addMessage('assistant', `> **Request failed:** ${detail}`);
    } else if (!isCancelledStream()) {
      showToast(`Background session failed: ${detail}`, 'warn');
    }
    return { sawDone: false, sawError: true };
  }
  if (!res.body) {
    if (isVisibleSession()) {
      addMessage('assistant', '> **Stream error:** Backend returned an empty response body.');
    }
    return { sawDone: false, sawError: true };
  }

  const row = addMessage('assistant', '', false, [], { detached: !isVisibleSession() });
  const showThinking = Boolean($('#show-thinking')?.checked);
  const reasoning = createReasoningPanel(showThinking);
  row.insertBefore(reasoning.el, row.querySelector('.bubble'));
  if (streamEntry) {
    streamEntry.row = row;
  }

  let rawMarkdown = '';
  let rawReasoning = '';
  let hopCount = 0;
  let hopMs = 0;
  let subagentCount = 0;
  let turnCheckpoint = null;
  let turnFooter = null;
  let collapsedOnContent = false;
  let sawDone = false;
  let sawError = false;
  const startedAt = performance.now();

  const latestReasoningWhisper = () => {
    if (!rawReasoning) return '';
    const lines = rawReasoning.split('\n');
    for (let i = lines.length - 1; i >= 0; i--) {
      const s = lines[i].trim();
      if (s) return s.length > 56 ? '…' + s.slice(-56) : s;
    }
    return '';
  };

  const elapsedTimer = setInterval(() => {
    const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
    const hopStr = hopCount > 0 ? ` · ${hopCount} TIR (${hopMs.toFixed(0)}ms)` : '';
    if (!rawMarkdown) {
      reasoning.setLabel(`Thinking · ${sec}s${hopStr}`, latestReasoningWhisper());
    }
  }, 150);

  let lastPaintTs = 0;
  let lastRenderedLen = 0;
  let finalizedMarkdown = false;
  let committedBlockTexts = [];
  let inkRaf = null;
  let inkTimer = null;
  const STREAM_FRAME_MS = 33; // ~30Hz calm incremental paint cadence

  const ensureStreamContainers = (bub) => {
    let stableWrap = bub.querySelector(':scope > .md-stable');
    let tailWrap = bub.querySelector(':scope > .md-tail');
    if (!stableWrap) {
      bub.innerHTML = '';
      stableWrap = document.createElement('div');
      stableWrap.className = 'md-stable';
      tailWrap = document.createElement('div');
      tailWrap.className = 'md-tail';
      bub.appendChild(stableWrap);
      bub.appendChild(tailWrap);
    }
    return { stableWrap, tailWrap };
  };

  const paintMarkdownFrame = (isStreaming, cooling = false) => {
    if (!rawMarkdown) return;
    if (!isStreaming) finalizedMarkdown = true;
    const bub = row.querySelector('.bubble');
    bub.classList.remove('hidden');

    // Standalone raw HTML / raw inline SVG documents need full-doc handling on final paint
    if (!isStreaming && !rawMarkdown.includes('```') &&
        (/^\s*(?:<!doctype\s+html|<html[\s>])/i.test(rawMarkdown) || /<svg[\s\S]*?<\/svg>/i.test(rawMarkdown))) {
      bub.innerHTML = renderMarkdown(rawMarkdown, false);
      decorateInkTip(bub, cooling);
      if (isVisibleSession()) scrollChat();
      return;
    }

    const { stableWrap, tailWrap } = ensureStreamContainers(bub);
    const { stable, tail } = splitStableMarkdownBlocks(rawMarkdown);

    // Reconcile committed blocks monotonically from the first divergent index so a
    // mid-stream block merge (e.g. partial list marker) can never duplicate or drop content.
    let divergeIdx = 0;
    while (
      divergeIdx < committedBlockTexts.length &&
      divergeIdx < stable.length &&
      committedBlockTexts[divergeIdx] === stable[divergeIdx]
    ) {
      divergeIdx++;
    }
    while (stableWrap.children.length > divergeIdx) {
      stableWrap.removeChild(stableWrap.lastElementChild);
    }
    committedBlockTexts.length = divergeIdx;
    for (let idx = divergeIdx; idx < stable.length; idx++) {
      const blockEl = document.createElement('div');
      blockEl.className = 'md-block';
      blockEl.dataset.mdIdx = String(idx);
      blockEl.innerHTML = renderMarkdown(stable[idx], false);
      stableWrap.appendChild(blockEl);
      committedBlockTexts.push(stable[idx]);
    }

    if (tail.trim()) {
      tailWrap.innerHTML = renderMarkdown(tail, isStreaming);
      decorateInkTip(tailWrap, cooling);
    } else {
      tailWrap.innerHTML = '';
      if (cooling && stableWrap.lastElementChild) {
        decorateInkTip(stableWrap.lastElementChild, true);
      }
    }
    if (isVisibleSession()) scrollChat();
  };

  const runPaintTick = (ts) => {
    inkRaf = null;
    if (rawMarkdown.length === lastRenderedLen) return;
    const elapsed = ts - lastPaintTs;
    if (elapsed < STREAM_FRAME_MS) {
      if (!inkTimer) {
        inkTimer = setTimeout(() => {
          inkTimer = null;
          scheduleMarkdownRender();
        }, Math.max(8, STREAM_FRAME_MS - elapsed));
      }
      return;
    }
    lastPaintTs = ts;
    lastRenderedLen = rawMarkdown.length;
    paintMarkdownFrame(true, false);
  };

  const scheduleMarkdownRender = () => {
    if (!inkRaf && !inkTimer) {
      inkRaf = requestAnimationFrame(runPaintTick);
    }
  };

  const flushMarkdown = (streaming) => {
    if (inkRaf) { cancelAnimationFrame(inkRaf); inkRaf = null; }
    if (inkTimer) { clearTimeout(inkTimer); inkTimer = null; }
    if (!rawMarkdown) return;
    lastRenderedLen = rawMarkdown.length;
    paintMarkdownFrame(streaming, !streaming);
  };
  if (streamEntry) {
    streamEntry.flushRender = () => {
      if (rawMarkdown) flushMarkdown(true);
    };
  }

  const reader = res.body.getReader();
  const dec = new TextDecoder();
  let buf = '';
  let pendingCr = false;
  let firstChunk = true;
  let bwToolHtmlActive = false;
  let bwInlineHtmlActive = false;
  let bwLastInlinePush = 0;

  const extractStreamingHtmlFence = (md) => {
    const openRe = /```(html?|svg)[ \t]*\n/gi;
    let m;
    let last = null;
    while ((m = openRe.exec(md)) !== null) {
      last = { lang: (m[1] || 'html').toLowerCase(), start: m.index + m[0].length };
    }
    if (!last) return null;
    const rest = md.slice(last.start);
    const closeIdx = rest.indexOf('\n```');
    const html = closeIdx === -1 ? rest : rest.slice(0, closeIdx);
    if (html.trim().length < 32) return null;
    return { lang: last.lang, html, closed: closeIdx !== -1 };
  };

  const dispatchSseFrame = async (frame) => {
    if (isCancelledStream()) return;
    const payload = parseSseDataPayload(frame);
    if (payload === null) return;
    let ev;
    try { ev = JSON.parse(payload); } catch { return; }
    const kind = ev.event || ev.type;
    const activeSid = getStreamSessionId();

    if (kind === 'reasoning_delta') {
      if (isVisibleSession()) document.body.dataset.workMode = 'thinking';
      const chunk = ev.text || '';
      if (chunk) {
        rawReasoning += chunk;
        reasoning.append(chunk);
      }
    } else if (kind === 'content_delta') {
      const chunk = ev.text || '';
      if (chunk) {
        if (!collapsedOnContent) {
          collapsedOnContent = true;
          const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
          reasoning.setComplete(null, hopCount, sec);
        }
        rawMarkdown += chunk;
        if (isVisibleSession()) {
          const inCodeFence = ((rawMarkdown.match(/```/g) || []).length % 2) === 1;
          document.body.dataset.workMode = inCodeFence ? 'coding' : 'writing';
        }
        scheduleMarkdownRender();
        if (!bwToolHtmlActive && isVisibleSession()) {
          const nowMs = performance.now();
          if (nowMs - bwLastInlinePush >= 260) {
            const fence = extractStreamingHtmlFence(rawMarkdown);
            if (fence) {
              bwLastInlinePush = nowMs;
              bwInlineHtmlActive = true;
              window.StudioModules?.BuildWatchPanel?.pushLiveHtml?.({
                session: activeSid || currentSession,
                path: fence.lang === 'svg' ? 'chat-preview.svg' : 'chat-preview.html',
                html: fence.html,
                bytes: fence.html.length,
                tool: 'chat',
                streaming: !fence.closed,
                keepAfterDone: true,
              });
            }
          }
        }
      }
    } else if (kind === 'tool_call_progress') {
      if (isVisibleSession()) document.body.dataset.workMode = 'coding';
      const kb = (Number(ev.bytes || 0) / 1024).toFixed(1);
      reasoning.setLabel(`Drafting ${ev.tool || 'tool'} (${kb} KB)…`);
      if (typeof ev.preview_html === 'string' && ev.preview_html.length >= 48 && isVisibleSession()) {
        bwToolHtmlActive = true;
        window.StudioModules?.BuildWatchPanel?.pushLiveHtml?.({
          session: activeSid || currentSession,
          path: ev.preview_path || 'live-preview.html',
          html: ev.preview_html,
          bytes: Number(ev.bytes || ev.preview_html.length),
          tool: ev.tool || 'write_file',
          streaming: true,
          keepAfterDone: false,
        });
      }
    } else if (kind === 'tir_hop') {
      if (isVisibleSession()) document.body.dataset.workMode = 'coding';
      hopCount += 1;
      const ms = Number(ev.latency_ms || 0);
      hopMs += ms;
      stepList.push({
        index: stepList.length + 1,
        kind: 'TIR hop',
        tool: ev.tool || 'tir',
        ms,
        ok: ev.ok !== false,
        summary: ev.summary || '',
      });
      if (liveTirEnabled) {
        const act = ensureTirBar(row);
        renderTirHopChip(act, ev);
      }
    } else if (kind === 'kv_rollback') {
      const reclaimed = Number(ev.tokens_reclaimed || ev.tokens || ev.tokens_saved || 0);
      if (isVisibleSession()) {
        updateKvMeter({ delta: -reclaimed, pulse: true });
      }
      if (liveTirEnabled) {
        const act = ensureTirBar(row);
        act._stats.rollbacks += 1;
        const chip = document.createElement('span');
        chip.className = 'tir-chip warn';
        chip.textContent = `↩ KV rollback -${reclaimed} tok`;
        act.querySelector('.tir-chips-tray').appendChild(chip);
        act._refreshSummary();
      }
    } else if (kind === 'kv_fold') {
      const saved = Number(ev.tokens_saved || ev.tokens || 0);
      if (isVisibleSession()) updateKvMeter({ delta: -saved, pulse: true });
      if (liveTirEnabled) {
        const act = ensureTirBar(row);
        act._stats.folds += 1;
        const chip = document.createElement('span');
        chip.className = 'tir-chip ok';
        chip.textContent = `⤓ KV fold -${saved} tok`;
        act.querySelector('.tir-chips-tray').appendChild(chip);
        act._refreshSummary();
      }
    } else if (kind === 'file_attached') {
      const bar = ensureFileAttachBar(row);
      const filePath = String(ev.path || '');
      const chip = document.createElement('a');
      chip.className = 'tir-chip ok';
      chip.href = `${API}/api/file?path=${encodeURIComponent(filePath)}`;
      chip.target = '_blank';
      chip.rel = 'noopener';
      chip.textContent = '📎 ' + (ev.label || ev.name || 'file');
      chip.title = filePath;
      bar.appendChild(chip);
      // Seamlessly flow attached HTML / SVG files directly into the chat page (size-capped)
      if (/\.(html?|svg)$/i.test(filePath)) {
        const ext = /\.svg$/i.test(filePath) ? 'svg' : 'html';
        apiFetch(`/api/file?path=${encodeURIComponent(filePath)}`)
          .then((r) => {
            if (!r.ok) return '';
            const cl = Number(r.headers.get('content-length') || 0);
            if (cl > MAX_HTML_PREVIEW_BYTES) return '';
            return r.text();
          })
          .then((htmlTxt) => {
            if (isCancelledStream() || !htmlTxt || !htmlTxt.trim()) return;
            if (new Blob([htmlTxt]).size > MAX_HTML_PREVIEW_BYTES) return;
            const slot = document.createElement('div');
            slot.className = 'inline-attached-artifact';
            slot.innerHTML = renderHtmlCard(ext, htmlTxt, false);
            const foot = row.querySelector('.msg-footer');
            if (foot) row.insertBefore(slot, foot);
            else row.appendChild(slot);
            if (isVisibleSession()) scrollChat();
          })
          .catch(() => {});
      }
    } else if (kind === 'tool_executed' && ev.outcome) {
      if (onToolExecuted) {
        onToolExecuted(ev.tool, ev.outcome);
      } else if (liveTirEnabled) {
        const act = ensureTirBar(row);
        act._stats.tools += 1;
        const chip = document.createElement('span');
        chip.className = 'tir-chip ' + (ev.outcome.ok ? 'ok' : 'err');
        chip.title = (ev.outcome.output || '').slice(0, 400);
        chip.textContent = `${ev.outcome.ok ? '✓' : '✗'} ${ev.tool}`;
        act.querySelector('.tir-chips-tray').appendChild(chip);
        act._refreshSummary();
      }
      if (/^(write_file|edit_file|create_file|patch|write|edit|apply_verified_diff|apply_patch)$/i.test(String(ev.tool || ''))) {
        if (bwToolHtmlActive) {
          bwToolHtmlActive = false;
          window.StudioModules?.BuildWatchPanel?.clearLiveHtml?.(activeSid || currentSession, { keepAfterDone: false });
        }
        window.StudioModules?.BuildWatchPanel?.pollNow?.();
        setTimeout(() => window.StudioModules?.BuildWatchPanel?.pollNow?.(), 800);
      }
    } else if (kind === 'tool_call_pending' && ev.approval) {
      reasoning.setLabel(`Waiting for approval (${ev.approval.request?.kind || 'effect'})`);
      const targetBox = isVisibleSession() ? $('#chat') : (streamEntry?.extraHost || null);
      if (targetBox) {
        const apCard = makeApprovalCard(ev.approval, targetBox, activeSid);
        if (apCard && streamEntry?.extraNodes) {
          streamEntry.extraNodes.push(apCard);
        }
      }
      pollStatus(true);
    } else if (kind === 'todo_updated') {
      if (isVisibleSession()) {
        window.StudioModules?.HarnessErgonomics?.handleTodoUpdated?.(ev);
      }
    } else if (kind === 'ask_user') {
      reasoning.setLabel('Waiting for your clarification…');
      const targetBox = isVisibleSession() ? $('#chat') : (streamEntry?.extraHost || null);
      if (targetBox) {
        const askCard = window.StudioModules?.HarnessErgonomics?.handleAskUser?.(ev, targetBox);
        if (askCard && streamEntry?.extraNodes) {
          streamEntry.extraNodes.push(askCard);
        }
      }
    } else if (kind === 'subagent_start') {
      subagentCount += 1;
      stepList.push({
        index: stepList.length + 1,
        id: ev.id || null,
        kind: 'Subagent',
        tool: ev.role || ev.agent || ev.specialist || ev.name || 'specialist',
        ok: true,
        summary: ev.prompt_preview || ev.task || ev.goal || ev.summary || 'running…',
      });
      window.StudioModules?.SubagentsPanel?.handleSubagentStart?.(
        { ...ev, parent_session_id: ev.parent_session_id || activeSid || currentSession },
        row
      );
    } else if (kind === 'subagent_progress') {
      if (subagentCount === 0) subagentCount = 1;
      window.StudioModules?.SubagentsPanel?.handleSubagentProgress?.(
        { ...ev, parent_session_id: ev.parent_session_id || activeSid || currentSession },
        row
      );
    } else if (kind === 'subagent_done') {
      if (subagentCount === 0) subagentCount = 1;
      const stepEntry = stepList.find((s) => s.kind === 'Subagent' && ev.id && s.id === ev.id);
      if (stepEntry) {
        const st = String(ev.status || '').toLowerCase();
        stepEntry.ok = st === 'done' || st === 'ok' || st === 'completed' || st === 'stopped';
        stepEntry.summary = ev.summary || `${st} (${ev.tir_hops || 0} hops)`;
      }
      window.StudioModules?.SubagentsPanel?.handleSubagentDone?.(
        { ...ev, parent_session_id: ev.parent_session_id || activeSid || currentSession },
        row
      );
    } else if (kind === 'checkpoint_created') {
      turnCheckpoint = ev;
      if (turnFooter) {
        window.StudioModules?.HarnessErgonomics?.attachUndoCheckpointButton?.(turnFooter, turnCheckpoint, activeSid || currentSession);
      }
    } else if (kind === 'error') {
      sawError = true;
      rawMarkdown += `\n\n> **Error:** ${ev.message || 'unknown'}`;
      flushMarkdown(false);
    } else if (kind === 'done' && ev.trace) {
      sawDone = true;
      const resolvedSid = ev.trace.session_id || activeSid;
      if (ev.trace.session_id) {
        streamSessionId = ev.trace.session_id;
        if (streamEntry) {
          const prevKey = streamEntry.key;
          streamEntry.sessionId = ev.trace.session_id;
          if (prevKey && prevKey !== ev.trace.session_id && activeSessionStreams.get(prevKey) === streamEntry) {
            activeSessionStreams.delete(prevKey);
            streamEntry.key = ev.trace.session_id;
            activeSessionStreams.set(ev.trace.session_id, streamEntry);
          }
        }
        if (streamEpoch === sessionEpoch && !currentSession) {
          currentSession = ev.trace.session_id;
        }
      }
      const visibleAtDone = isVisibleSession();
      const totalSec = ((performance.now() - startedAt) / 1000).toFixed(1);
      if (!rawReasoning.trim() && hopCount === 0 && subagentCount === 0) {
        reasoning.el.remove();
      } else {
        reasoning.setComplete(null, hopCount, totalSec);
      }
      if (rawMarkdown) {
        flushMarkdown(false);
        if (!bwToolHtmlActive && visibleAtDone) {
          const fence = extractStreamingHtmlFence(rawMarkdown);
          if (fence) {
            window.StudioModules?.BuildWatchPanel?.pushLiveHtml?.({
              session: resolvedSid || currentSession,
              path: fence.lang === 'svg' ? 'chat-preview.svg' : 'chat-preview.html',
              html: fence.html,
              bytes: fence.html.length,
              tool: 'chat',
              streaming: false,
              keepAfterDone: true,
            });
          }
        }
      }
      if (bwToolHtmlActive) {
        bwToolHtmlActive = false;
        window.StudioModules?.BuildWatchPanel?.clearLiveHtml?.(resolvedSid || currentSession, { keepAfterDone: false });
        window.StudioModules?.BuildWatchPanel?.pollNow?.();
      } else if (bwInlineHtmlActive) {
        bwInlineHtmlActive = false;
      }
      if (visibleAtDone) {
        triggerHairlineDone();
        const trPrompt = Number(ev.trace.prompt_tokens || 0);
        const trComp = Number(ev.trace.completion_tokens || 0);
        const trCtx = Number(ev.trace.context_tokens || 0) || (trPrompt + trComp);
        const trCached = Number(ev.trace.cached_prompt_tokens || 0);
        if (trCtx > 0) {
          updateKvMeter({
            tokens: trCtx,
            hitPct: trPrompt > 0 ? (trCached / trPrompt) * 100 : undefined,
          });
        }
      }
      const foot = document.createElement('div');
      foot.className = 'msg-footer';
      turnFooter = foot;
      const tokS = Number(ev.trace.decode_tok_s || 0).toFixed(0);
      const meta = document.createElement('span');
      meta.className = 'meta-txt';
      const stepCount = ev.trace.tir_hops?.length || 0;
      meta.textContent = `${stepCount} step${stepCount === 1 ? '' : 's'} · ${tokS} tok/s · ${totalSec}s`;
      foot.appendChild(meta);

      if (rawMarkdown.trim()) {
        const copyAns = document.createElement('button');
        copyAns.className = 'fb-btn';
        copyAns.title = 'Copy response';
        copyAns.textContent = 'Copy';
        copyAns.onclick = () => {
          copyToClipboard(rawMarkdown, () => {
            copyAns.textContent = 'Copied';
            setTimeout(() => { copyAns.textContent = 'Copy'; }, 1200);
          });
        };
        foot.appendChild(copyAns);
      }

      const retryPrompt = streamEntry?.userText || (visibleAtDone ? lastUserPrompt : '');
      if (retryPrompt) {
        attachRetryButton(foot, retryPrompt);
      }

      const rsiLocked = Boolean(window.StudioModules?.ScopeFrame?.isRsiExportLocked?.());
      const lockReason = window.StudioModules?.ScopeFrame?.getLockReason?.()
        || 'RSI feedback is disabled in vaulted scopes.';
      const up = document.createElement('button');
      up.className = 'fb-btn' + (rsiLocked ? ' btn-locked' : '');
      up.title = rsiLocked ? lockReason : 'Good response';
      up.textContent = rsiLocked ? '🔒 👍' : '👍';
      const down = document.createElement('button');
      down.className = 'fb-btn' + (rsiLocked ? ' btn-locked' : '');
      down.title = rsiLocked ? lockReason : 'Needs improvement';
      down.textContent = rsiLocked ? '🔒 👎' : '👎';
      const fbSessionId = resolvedSid || currentSession;
      const sendFb = async (fb, btn) => {
        if (window.StudioModules?.ScopeFrame?.isRsiExportLocked?.()) {
          showToast(window.StudioModules.ScopeFrame.getLockReason() || lockReason, 'info');
          return;
        }
        try {
          const r = await apiFetch('/api/rsi/feedback', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ session_id: fbSessionId, feedback: fb }),
          });
          if (!r.ok) {
            showToast(`Feedback failed (HTTP ${r.status}).`, 'warn');
            return;
          }
          btn.style.borderColor = fb === 'good' ? 'var(--green)' : 'var(--red)';
          loadRsi();
        } catch (err) {
          showToast(`Feedback failed: ${err.message}`, 'warn');
        }
      };
      up.onclick = () => sendFb('good', up);
      down.onclick = () => sendFb('bad', down);
      foot.appendChild(up);
      foot.appendChild(down);

      const cp = turnCheckpoint || ev.trace.checkpoint || null;
      if (cp) {
        window.StudioModules?.HarnessErgonomics?.attachUndoCheckpointButton?.(foot, cp, fbSessionId);
      }

      row.appendChild(foot);

      studioEmit('turn:completed', ev.trace);
      if (visibleAtDone && splitState.open && (splitState.tab === 'steps' || splitState.tab === 'inside')) {
        renderSplitCanvas();
      }
      await Promise.all([refreshSessions(), loadRsi(), pollStatus(true)]);
      // Pick up async model-generated thread title right after turn completion
      setTimeout(() => { refreshSessions(); }, 1500);
      if (isVisibleSession()) {
        syncRenderedSessionSig();
      }
    }
  };

  const appendAndDrainSse = async (rawChunk, isEof) => {
    let textChunk = rawChunk || '';
    if (firstChunk && textChunk.length > 0) {
      firstChunk = false;
      if (textChunk.charCodeAt(0) === 0xfeff) textChunk = textChunk.slice(1);
    }
    if (pendingCr) {
      textChunk = '\r' + textChunk;
      pendingCr = false;
    }
    if (!isEof && textChunk.endsWith('\r')) {
      pendingCr = true;
      textChunk = textChunk.slice(0, -1);
    }
    buf += textChunk.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
    if (buf.length > MAX_SSE_BUFFER_CHARS) {
      throw new Error('SSE buffer exceeded maximum size limit');
    }
    let start = 0;
    let idx;
    while ((idx = buf.indexOf('\n\n', start)) !== -1) {
      const frame = buf.slice(start, idx);
      start = idx + 2;
      await dispatchSseFrame(frame);
      if (isCancelledStream()) break;
    }
    if (start > 0) buf = buf.slice(start);
    if (isEof && buf.trim() && !isCancelledStream()) {
      for (const tailFrame of buf.split('\n\n')) {
        if (tailFrame.trim()) {
          await dispatchSseFrame(tailFrame);
          if (isCancelledStream()) break;
        }
      }
      buf = '';
    }
  };

  try {
    while (true) {
      const { done, value } = await readChunkWithStallWatchdog(reader);
      if (done) {
        const tailText = dec.decode(new Uint8Array(0), { stream: false });
        await appendAndDrainSse(tailText, true);
        break;
      }
      const chunkText = dec.decode(value, { stream: true });
      await appendAndDrainSse(chunkText, false);
      if (isCancelledStream()) {
        try { await reader.cancel(); } catch {}
        break;
      }
    }
  } finally {
    clearInterval(elapsedTimer);
    if (inkRaf) { cancelAnimationFrame(inkRaf); inkRaf = null; }
    if (inkTimer) { clearTimeout(inkTimer); inkTimer = null; }
    if (!isCancelledStream()) {
      if (rawMarkdown && (!finalizedMarkdown || lastRenderedLen < rawMarkdown.length)) {
        flushMarkdown(false);
      }
      const totalSec = ((performance.now() - startedAt) / 1000).toFixed(1);
      if (!rawReasoning.trim() && hopCount === 0 && subagentCount === 0 && reasoning.el.parentNode) {
        reasoning.el.remove();
      } else if (reasoning.el.classList.contains('thinking')) {
        reasoning.setComplete(null, hopCount, totalSec);
      }
    }
  }
  return { sawDone, sawError };
}

function makeApprovalCard(ap, container, ownerSessionId = null) {
  const card = document.createElement('div');
  card.className = 'approval-card';
  const h = document.createElement('h4');
  h.textContent = `Approval required · ${(ap.risk || 'medium').toUpperCase()} · ${ap.request?.kind || 'effect'}`;
  const pre = document.createElement('pre');
  pre.textContent = ap.summary || JSON.stringify(ap.request, null, 2);
  const actions = document.createElement('div');
  actions.className = 'approval-actions';

  const ok = document.createElement('button');
  ok.className = 'btn-approve';
  ok.textContent = 'Approve';
  const okAuto = document.createElement('button');
  okAuto.className = 'btn-primary';
  okAuto.textContent = 'Approve & Auto';
  const no = document.createElement('button');
  no.className = 'btn-deny';
  no.textContent = 'Deny';

  const decide = async (approve, enableAuto = false) => {
    const streamSessionId = ap.session_id || ownerSessionId || currentSession;
    if (getSessionStream(streamSessionId)) {
      showToast('Wait for the active stream in this session to finish or stop it before approving.', 'info');
      return;
    }
    ok.disabled = true;
    okAuto.disabled = true;
    no.disabled = true;
    if (enableAuto) await setAutoApprove(true);
    actions.textContent = approve ? 'Executing & continuing…' : 'Denied — notifying model…';
    const streamEpoch = sessionEpoch;
    const myAbort = new AbortController();
    const streamKey = streamSessionId || `__pending_${++pendingStreamSeq}`;
    const streamEntry = {
      key: streamKey,
      sessionId: streamSessionId,
      abort: myAbort,
      row: null,
      userRow: null,
      userText: '',
      baseRenderedCount: null,
      extraNodes: [],
      extraHost: document.createElement('div'),
      steps: [],
      flushRender: null,
    };
    activeSessionStreams.set(streamKey, streamEntry);
    syncCurrentSessionStreamUi();
    refreshSessions();
    let decided = false;
    let streamResult = null;
    let streamFailed = false;
    try {
      const r = await apiStreamFetch(`/api/approvals/${encodeURIComponent(ap.id)}/decide-stream`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ approve }),
        signal: myAbort.signal,
      });
      if (r.ok) decided = true;
      streamResult = await consumeSseStream(
        r,
        (tool, outcome) => {
          decided = true;
          const preview = (outcome.output || outcome.status || '').trim();
          const clipped = preview.length > 220 ? preview.slice(0, 220) + '…' : preview;
          actions.textContent = (approve ? `✓ Approved (${tool}: ${outcome.status})` : `✗ Denied (${tool})`)
            + (clipped ? ` — ${clipped}` : '');
        },
        { streamEpoch, streamSessionId, streamEntry }
      );
    } catch (err) {
      streamFailed = true;
      if (err.name !== 'AbortError') {
        actions.textContent = `⚠ Error continuing turn: ${err.message}`;
      }
    } finally {
      if (activeSessionStreams.get(streamEntry.key) === streamEntry) {
        activeSessionStreams.delete(streamEntry.key);
      }
      if (streamEntry.sessionId && activeSessionStreams.get(streamEntry.sessionId) === streamEntry) {
        activeSessionStreams.delete(streamEntry.sessionId);
      }
      await pollStatus(true);
      syncCurrentSessionStreamUi();
      if (decided) {
        card.dataset.dismissed = '1';
      }
      if (decided && container && container.id === 'approvals-list') {
        card.remove();
        await loadApprovals();
      } else if (decided && $('#view-approvals')?.classList.contains('active')) {
        await loadApprovals();
      }
      await refreshSessions();
      const isStillVisible = streamEntry.sessionId
        ? currentSession === streamEntry.sessionId
        : streamEpoch === sessionEpoch;
      if (isStillVisible && (!streamResult?.sawDone || streamFailed) && currentSession) {
        await syncOpenSessionFromPoll();
      }
    }
  };
  ok.onclick = () => decide(true, false);
  okAuto.onclick = () => decide(true, true);
  no.onclick = () => decide(false, false);
  actions.appendChild(ok);
  actions.appendChild(okAuto);
  actions.appendChild(no);
  card.appendChild(h);
  card.appendChild(pre);
  card.appendChild(actions);
  container.appendChild(card);
  if (container === $('#chat')) {
    scrollChat();
  }
  return card;
}

async function send() {
  if (busy) {
    stopSessionStream(currentSession, true);
    return;
  }
  const input = $('#msg');
  const text = input.value.trim();
  const atts = pendingAttachments.slice();
  if (!text && atts.length === 0) return;
  if (text) recordPromptHistory(text);
  input.value = '';
  input.style.height = 'auto';
  pendingAttachments = [];
  renderAttachTray();

  if (text.startsWith('/preview ')) {
    const target = text.slice(9).trim();
    addMessage('user', text);
    if (/\.(png|jpe?g|webp|gif)$/i.test(target)) {
      openSplitCanvas({
        tab: 'screen',
        title: target.split('/').pop() || 'Image Preview',
        subtitle: target,
        kind: 'image',
        image: target,
      });
      addMessage('assistant', `![${target.split('/').pop()}](${target})`);
    } else if (window.modestyDesktop?.readHtmlFile) {
      const res = await window.modestyDesktop.readHtmlFile(target);
      if (res?.ok) {
        addMessage('assistant', `**${res.path.split('/').pop() || 'HTML Preview'}**\n\n\`\`\`html\n${res.content}\n\`\`\``);
      } else {
        addMessage('assistant', `> **Preview failed:** ${res?.error || 'Could not load file'}`);
      }
    }
    input.focus();
    return;
  }

  const sendStartEpoch = sessionEpoch;
  let streamSessionId = currentSession;
  if (!streamSessionId) {
    try {
      const r = await apiFetch('/api/sessions', buildCreateSessionInit());
      if (r.ok) {
        const d = await r.json().catch(() => null);
        if (d?.id) {
          streamSessionId = d.id;
          if (sendStartEpoch === sessionEpoch && !currentSession) {
            currentSession = d.id;
            currentSessionTitle = 'New chat';
            studioEmit('session:changed', currentSession);
          }
        }
      }
    } catch {}
  }

  const streamEpoch = sendStartEpoch;
  const stillOnTarget = streamSessionId ? currentSession === streamSessionId : streamEpoch === sessionEpoch;
  const baseRenderedCount = stillOnTarget ? $$('#chat .msg-row').length : 0;
  const userRow = addMessage('user', text, true, atts, { detached: !stillOnTarget });
  if (text && stillOnTarget) lastUserPrompt = text;

  const myAbort = new AbortController();
  const streamKey = streamSessionId || `__pending_${++pendingStreamSeq}`;
  const streamEntry = {
    key: streamKey,
    sessionId: streamSessionId,
    abort: myAbort,
    row: null,
    userRow,
    userText: text,
    baseRenderedCount,
    extraNodes: [],
    extraHost: document.createElement('div'),
    steps: [],
    flushRender: null,
  };
  lastTurnSteps = streamEntry.steps;
  activeSessionStreams.set(streamKey, streamEntry);
  syncCurrentSessionStreamUi();
  triggerHairlineSweep();
  refreshSessions();

  const payloadImages = atts.filter((a) => a.kind === 'image').map((a) => a.dataUrl);
  const payloadFiles = atts
    .filter((a) => a.kind === 'file')
    .map((a) => ({ name: a.name, mime: a.mime, data: a.dataUrl }));

  let streamResult = null;
  let streamFailed = false;
  try {
    const chatPayload = {
      session_id: streamSessionId,
      message: text,
      model: activeModel,
      thinking_level: activeThinkingLevel,
      scope: window.StudioModules?.ScopeFrame?.getActive?.()?.name || 'code',
      images: payloadImages,
      files: payloadFiles,
    };
    if (!streamSessionId && CLIENT_ORIGIN) {
      chatPayload.origin = CLIENT_ORIGIN;
    }
    const res = await apiStreamFetch('/api/chat', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(chatPayload),
      signal: myAbort.signal,
    });
    streamResult = await consumeSseStream(res, null, { streamEpoch, streamSessionId, streamEntry });
  } catch (err) {
    streamFailed = true;
    const isStillVisible = streamEntry.sessionId
      ? currentSession === streamEntry.sessionId
      : streamEpoch === sessionEpoch;
    if (err.name !== 'AbortError') {
      if (isStillVisible) {
        addMessage('assistant', `> **Connection error:** ${err.message}`);
      } else {
        showToast(`Background session connection error: ${err.message}`, 'warn');
      }
    }
  } finally {
    if (activeSessionStreams.get(streamEntry.key) === streamEntry) {
      activeSessionStreams.delete(streamEntry.key);
    }
    if (streamEntry.sessionId && activeSessionStreams.get(streamEntry.sessionId) === streamEntry) {
      activeSessionStreams.delete(streamEntry.sessionId);
    }
    const isStillVisible = streamEntry.sessionId
      ? currentSession === streamEntry.sessionId
      : streamEpoch === sessionEpoch;
    if (isStillVisible || activeAbort === myAbort) {
      syncCurrentSessionStreamUi();
    }
    if (!streamResult?.sawDone || streamFailed) {
      await pollStatus(true);
    }
    await refreshSessions();
    if (isStillVisible) {
      if (!streamFailed && streamResult?.sawDone) {
        // Only stamp the rendered signature when the stream cleanly delivered its
        // terminal `done` event. If the stream dropped, stalled, or hit EOF early,
        // immediately reconcile the open session so any server-persisted reply
        // shows up instead of being masked by a matching signature.
        syncRenderedSessionSig();
      } else if (currentSession) {
        await syncOpenSessionFromPoll();
      }
      input.focus();
    }
  }
}

/* ── Memory View (see modules/settings-views.js) ────────────────────────── */

/* ── Boot ───────────────────────────────────────────────────────────────── */

async function init() {
  let desktopCfg = null;
  if (window.modestyDesktop?.getConfig) {
    try {
      desktopCfg = await window.modestyDesktop.getConfig();
    } catch {
      desktopCfg = null;
    }
    if (desktopCfg?.apiBase) API = String(desktopCfg.apiBase).replace(/\/+$/, '');
    if (desktopCfg?.homeDir) HOME_DIR = desktopCfg.homeDir;
    if (desktopCfg?.clientOrigin) CLIENT_ORIGIN = String(desktopCfg.clientOrigin).trim();
    if (desktopCfg?.apiToken) API_TOKEN = desktopCfg.apiToken;
    if (desktopCfg?.csrfToken) CSRF_TOKEN = desktopCfg.csrfToken;
  }
  const csrfMeta = document.querySelector('meta[name="csrf-token"]');
  if (csrfMeta?.content && !CSRF_TOKEN) CSRF_TOKEN = csrfMeta.content;

  // Split-Canvas controls
  $('#split-toggle-btn')?.addEventListener('click', toggleSplitCanvas);
  $('#split-close-btn')?.addEventListener('click', closeSplitCanvas);
  $('#split-tabs-close-btn')?.addEventListener('click', closeSplitCanvas);
  $$('#split-tabs .split-tab').forEach((btn) => {
    btn.addEventListener('click', () => setSplitTab(btn.dataset.splitTab));
  });

  // Wire Sovereign Studio host & initialize all 6 zero-build modules
  const studioHost = {
    getApi: () => API,
    getApiToken: () => API_TOKEN,
    sendCurrentMessage: () => send(),
    getClientOrigin: () => CLIENT_ORIGIN,
    getHeaders: buildHeaders,
    apiFetch,
    api: async (path, opts) => {
      const r = await apiFetch(path, opts);
      if (!r.ok) throw new Error("Gateway API request failed (" + r.status + "): " + path);
      return r.json();
    },
    getSessionId: () => currentSession,
    setSessionId: (id) => { currentSession = id; },
    getActiveScope: () => window.StudioModules?.ScopeFrame?.getActive?.() || { name: 'code', label: 'Code', no_rsi_export: false },
    getModel: () => activeModel,
    getThinkingLevel: () => activeThinkingLevel,
    cycleThinkingEffort,
    getLastModelsData: () => lastModelsData,
    loadPluginsAndVault,
    escHtml,
    escAttr,
    renderMarkdown,
    switchView,
    selectSession,
    createNewChat,
    getSessions: () => cachedSessions,
    refreshSessions,
    pollStatus: () => pollStatus(true),
    isBackendSessionActive: (id) => Boolean(id && backendActiveSessions.has(id)),
    loadRsi,
    loadAudit,
    openSplitCanvas,
    closeSplitCanvas,
    toggleSplitCanvas,
    setSplitTab,
    getSplitState,
    updateTerminalOutput,
    isSplitOpen: () => splitState.open,
    addMessage,
    scrollChat,
    showToast,
    apiStreamFetch,
    readChunkWithStallWatchdog,
    buildSandboxedSrcdoc,
    copyToClipboard,
    splitStableMarkdownBlocks,
    createStreamMarkdownPainter,
    readSseEvents,
    buildApprovalCardDom,
    on: studioOn,
    emit: studioEmit,
  };
  window.StudioHost = studioHost;

  window.StudioModules?.ScopeFrame?.init?.(studioHost);
  window.StudioModules?.Omnibox?.init?.(studioHost);
  window.StudioModules?.HarnessErgonomics?.init?.(studioHost);
  window.StudioModules?.SubagentsPanel?.init?.(studioHost);
  window.StudioModules?.BuildWatchPanel?.init?.(studioHost);
  initSplitInspectorResizer();
  window.StudioModules?.JobsPanel?.init?.(studioHost);
  window.StudioModules?.PeersPanel?.init?.(studioHost);
  window.StudioModules?.SitesPanel?.init?.(studioHost);
  window.StudioModules?.SplitChat?.init?.(studioHost);
  window.StudioModules?.UpdatesPanel?.init?.(studioHost);
  window.StudioModules?.VoiceSight?.init?.(studioHost);

  $$('.nav-item').forEach((b) => { b.onclick = () => switchView(b.dataset.view); });
  $$('.subnav-tab').forEach((b) => { b.onclick = () => switchView(b.dataset.subview); });

  $('#new-session').onclick = createNewChat;
  $('#top-new-chat').onclick = createNewChat;
  $('#sidebar-toggle').onclick = toggleSidebar;
  if (localStorage.getItem('modesty_sidebar_collapsed') === '1') {
    $('#sidebar')?.classList.add('collapsed');
    $('#sidebar-toggle')?.setAttribute('aria-pressed', 'true');
  }
  const chatScrollEl = $('#chat-scroll');
  const chatColEl = $('#chat');
  chatScrollEl?.addEventListener('scroll', updateScrollLatestPill, { passive: true });
  chatScrollEl?.addEventListener('wheel', (e) => {
    if (e.deltaY < 0) {
      unpinChatScroll();
      const dist = chatScrollEl.scrollHeight - chatScrollEl.scrollTop - chatScrollEl.clientHeight;
      if (dist > 48) {
        $('#scroll-latest-btn')?.classList.remove('hidden');
      }
    }
  }, { passive: true });
  chatScrollEl?.addEventListener('pointerdown', (e) => {
    if (e.offsetX >= chatScrollEl.clientWidth - 18) {
      unpinChatScroll();
    }
  }, { passive: true });
  document.addEventListener('keydown', (e) => {
    const tag = (e.target?.tagName || '').toLowerCase();
    if (tag === 'input' || tag === 'textarea' || tag === 'select' || e.target?.isContentEditable) return;
    if (e.key === 'PageUp' || e.key === 'ArrowUp' || e.key === 'Home') {
      unpinChatScroll();
    }
  });
  if (typeof ResizeObserver !== 'undefined' && chatColEl) {
    new ResizeObserver(() => {
      if (chatPinnedToBottom) scrollChat(false);
    }).observe(chatColEl);
  }
  $('#scroll-latest-btn')?.addEventListener('click', () => scrollChat(true));

  const ta = $('#msg');
  $('#composer-card')?.addEventListener('mousedown', (e) => {
    if (e.target === ta) return;
    if (e.target.closest('button, a, input, select, textarea, label, [role="button"], .composer-popover')) return;
    e.preventDefault();
    ta?.focus();
  });
  ta.addEventListener('input', () => {
    ta.style.height = 'auto';
    ta.style.height = Math.min(ta.scrollHeight, 180) + 'px';
    triggerHairlineRipple(ta);
  });
  ta.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      send();
      return;
    }
    const slashOpen = !$('#slash-autocomplete-tray')?.classList.contains('hidden');
    if (!slashOpen && e.key === 'ArrowUp' && (ta.value === '' || (promptHistoryIdx !== -1 && ta.selectionStart === 0))) {
      if (promptHistory.length > 0) {
        e.preventDefault();
        promptHistoryIdx = promptHistoryIdx === -1 ? promptHistory.length - 1 : Math.max(0, promptHistoryIdx - 1);
        ta.value = promptHistory[promptHistoryIdx];
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        ta.setSelectionRange(ta.value.length, ta.value.length);
      }
    } else if (!slashOpen && e.key === 'ArrowDown' && promptHistoryIdx !== -1) {
      e.preventDefault();
      if (promptHistoryIdx < promptHistory.length - 1) {
        promptHistoryIdx += 1;
        ta.value = promptHistory[promptHistoryIdx];
      } else {
        promptHistoryIdx = -1;
        ta.value = '';
      }
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      ta.setSelectionRange(ta.value.length, ta.value.length);
    }
  });
  $('#send').onclick = send;
  $('#attach-btn')?.addEventListener('click', () => $('#file-picker')?.click());
  $('#file-picker')?.addEventListener('change', (e) => {
    if (e.target.files?.length) ingestDroppedOrPickedFiles(e.target.files);
    e.target.value = '';
  });
  ta.addEventListener('paste', (e) => {
    const files = e.clipboardData?.files;
    if (files && files.length) {
      e.preventDefault();
      ingestDroppedOrPickedFiles(files);
    }
  });
  let dropDepth = 0;
  let dropVeilEl = null;
  const ensureDropVeil = () => {
    if (!dropVeilEl) {
      dropVeilEl = document.createElement('div');
      dropVeilEl.className = 'drop-veil hidden';
      dropVeilEl.innerHTML = '<span>✦ Drop images or files to attach</span>';
      document.body.appendChild(dropVeilEl);
    }
    return dropVeilEl;
  };
  const hasActiveModalForDrop = () => Boolean(
    window.StudioModules?.ModalManager?.hasOpenModal?.()
    || document.querySelector('.nocturne-modal-backdrop:not(.hidden)')
  );
  // A drag that starts inside the page (e.g. an <img>, which Chromium reports as
  // carrying 'Files') is not an external file drop and must not offer to attach.
  let internalDrag = false;
  window.addEventListener('dragstart', () => { internalDrag = true; }, true);
  window.addEventListener('dragend', () => { internalDrag = false; }, true);
  window.addEventListener('dragenter', (e) => {
    if (hasActiveModalForDrop() || internalDrag) return;
    if (Array.from(e.dataTransfer?.types || []).includes('Files')) {
      dropDepth++;
      ensureDropVeil().classList.remove('hidden');
    }
  });
  window.addEventListener('dragleave', () => {
    if (hasActiveModalForDrop()) {
      dropDepth = 0;
      if (dropVeilEl) dropVeilEl.classList.add('hidden');
      return;
    }
    dropDepth = Math.max(0, dropDepth - 1);
    if (dropDepth === 0 && dropVeilEl) dropVeilEl.classList.add('hidden');
  });
  window.addEventListener('dragover', (e) => { e.preventDefault(); });
  window.addEventListener('drop', (e) => {
    if (hasActiveModalForDrop()) {
      dropDepth = 0;
      if (dropVeilEl) dropVeilEl.classList.add('hidden');
      return;
    }
    e.preventDefault();
    dropDepth = 0;
    if (dropVeilEl) dropVeilEl.classList.add('hidden');
    if (internalDrag) return;
    if (e.dataTransfer?.files?.length) ingestDroppedOrPickedFiles(e.dataTransfer.files);
  });
  $('#auto-exec-btn').onclick = () => setAutoApprove(!autoApproveEnabled);

  $('#composer-model-select')?.addEventListener('change', (e) => {
    selectModelOrThinking(e.target.value, null);
  });
  $$('#composer-think-seg .think-opt').forEach((btn) => {
    btn.onclick = () => selectModelOrThinking(null, btn.dataset.think);
  });

  // Compact single-click Effort popover / Shift+click cycler
  const effPill = $('#composer-effort-pill');
  const effPop = $('#composer-effort-popover');
  effPill?.addEventListener('click', (e) => {
    e.stopPropagation();
    if (e.shiftKey) {
      cycleThinkingEffort();
      return;
    }
    const opening = effPop?.classList.toggle('hidden') === false;
    effPill.setAttribute('aria-expanded', opening ? 'true' : 'false');
  });
  $$('#composer-effort-popover [data-effort-pick]').forEach((btn) => {
    btn.onclick = (e) => {
      e.stopPropagation();
      selectModelOrThinking(null, btn.dataset.effortPick);
      effPop?.classList.add('hidden');
      effPill?.setAttribute('aria-expanded', 'false');
    };
  });
  document.addEventListener('click', (e) => {
    if (effPop && !effPop.classList.contains('hidden') && !e.target.closest('#composer-effort-wrap')) {
      effPop.classList.add('hidden');
      effPill?.setAttribute('aria-expanded', 'false');
    }
  });
  $('#composer-scope-chip')?.addEventListener('click', () => {
    window.StudioModules?.ScopeFrame?.toggleScopeMenu?.();
  });
  studioOn('scope:changed', (sc) => syncComposerScopeChip(sc));
  syncComposerScopeChip();
  syncEffortPillUi();
  syncEmptyChatLayout();

  // Theme selection (dots + settings cards — Fireside default, GlassOS & all themes supported)
  const savedTheme = localStorage.getItem('modesty_theme') || 'rack';
  applyTheme(savedTheme);
  $$('[data-pick-theme]').forEach((el) => {
    el.onclick = () => {
      const t = el.dataset.pickTheme;
      applyTheme(t);
      localStorage.setItem('modesty_theme', t);
    };
  });

  // Electron GlassOS Desktop Window Translucency toggle (reuse awaited desktopCfg)
  const glassCheckbox = $('#set-glass-window');
  const glassRelaunchBtn = $('#relaunch-glass-btn');
  const glassRow = $('#glass-window-row');
  const cfgUiScale = Number(desktopCfg?.uiScale) || 1;
  if (window.modestyDesktop?.getConfig && desktopCfg) {
    if (desktopCfg.glassWindow) document.body.classList.add('glass-window');
    if (glassCheckbox) glassCheckbox.checked = Boolean(desktopCfg.glassWindowSaved ?? desktopCfg.glassWindow);
    if (glassRelaunchBtn) {
      glassRelaunchBtn.classList.toggle('hidden', Boolean(desktopCfg.glassWindowSaved) === Boolean(desktopCfg.glassWindow));
    }
    if (glassCheckbox) {
      glassCheckbox.onchange = async () => {
        try {
          const res = await window.modestyDesktop.setGlassWindow(glassCheckbox.checked);
          if (glassRelaunchBtn) glassRelaunchBtn.classList.toggle('hidden', !res?.needsRelaunch);
          showToast(
            res?.needsRelaunch
              ? 'Saved — click Relaunch to apply desktop translucency.'
              : 'Desktop translucency preference updated.',
            'info'
          );
        } catch (err) {
          showToast(`Could not save window preference: ${err.message}`, 'warn');
        }
      };
    }
    if (glassRelaunchBtn) {
      glassRelaunchBtn.onclick = () => window.modestyDesktop?.relaunch?.();
    }
  } else if (glassRow) {
    glassRow.classList.add('hidden');
  }

  // Reading preferences
  const fontSelect = $('#set-font-size');
  const colWidthSelect = $('#set-col-width');
  const liveTirCheck = $('#set-live-tir');
  const defTraceCheck = $('#set-default-trace');
  const uiScaleSelect = $('#set-ui-scale');

  const syncSelectOption = (sel, val, label) => {
    if (!sel) return;
    const strVal = String(val);
    let existing = Array.from(sel.options).find((o) => o.value === strVal);
    if (!existing) {
      let custom = sel.querySelector('option[data-custom-scale="1"]');
      if (!custom) {
        custom = document.createElement('option');
        custom.dataset.customScale = '1';
        sel.appendChild(custom);
      }
      custom.value = strVal;
      custom.textContent = label;
      existing = custom;
    }
    sel.value = existing.value;
  };

  let scaleHudTimer = null;
  const showScaleHud = (scale, fontPx) => {
    let pill = $('#scale-hud-pill');
    if (!pill) {
      pill = document.createElement('div');
      pill.id = 'scale-hud-pill';
      pill.className = 'scale-hud-pill';
      pill.setAttribute('role', 'status');
      pill.setAttribute('aria-live', 'polite');
      document.body.appendChild(pill);
    }
    pill.textContent = `UI ${Math.round(scale * 100)}% · Text ${Number(fontPx.toFixed(1))}px`;
    pill.classList.add('show');
    if (scaleHudTimer) clearTimeout(scaleHudTimer);
    scaleHudTimer = setTimeout(() => {
      pill.classList.remove('show');
    }, 1150);
  };

  let activeFontPx = Math.min(22, Math.max(12, parseFloat(localStorage.getItem('modesty_font_size')) || 15));
  let activeUiScale = Math.min(1.6, Math.max(0.8, Number(cfgUiScale) || Number(localStorage.getItem('modesty_ui_scale')) || 1));
  const savedWidth = localStorage.getItem('modesty_col_width') || '820px';
  const savedLiveTir = localStorage.getItem('modesty_live_tir') !== '0';
  const savedDefTrace = localStorage.getItem('modesty_default_trace') !== '0';

  const commitFontPx = (nextPx, showHud = false) => {
    activeFontPx = Math.min(22, Math.max(12, Math.round(nextPx * 2) / 2));
    const pxStr = `${activeFontPx}px`;
    localStorage.setItem('modesty_font_size', pxStr);
    applyReadingPrefs(pxStr, colWidthSelect?.value || savedWidth, liveTirCheck ? liveTirCheck.checked : savedLiveTir, defTraceCheck ? defTraceCheck.checked : savedDefTrace);
    syncSelectOption(fontSelect, pxStr, `Custom (${pxStr})`);
    if (showHud) showScaleHud(activeUiScale, activeFontPx);
  };

  const commitUiScale = async (nextScale, showHud = false) => {
    activeUiScale = Math.min(1.6, Math.max(0.8, Math.round(nextScale * 20) / 20));
    localStorage.setItem('modesty_ui_scale', String(activeUiScale));
    syncSelectOption(uiScaleSelect, String(activeUiScale), `Custom (${Math.round(activeUiScale * 100)}%)`);
    if (showHud) showScaleHud(activeUiScale, activeFontPx);
    if (window.modestyDesktop?.setUiScale) {
      try {
        await window.modestyDesktop.setUiScale(activeUiScale);
      } catch (err) {
        showToast(`Could not save interface scale: ${err.message}`, 'warn');
      }
    } else {
      document.documentElement.style.zoom = String(activeUiScale);
    }
  };

  applyReadingPrefs(`${activeFontPx}px`, savedWidth, savedLiveTir, savedDefTrace);
  syncSelectOption(fontSelect, `${activeFontPx}px`, `Custom (${activeFontPx}px)`);
  if (colWidthSelect) colWidthSelect.value = savedWidth;
  if (liveTirCheck) liveTirCheck.checked = savedLiveTir;
  if (defTraceCheck) defTraceCheck.checked = savedDefTrace;

  const onFontSelectChange = () => {
    const val = parseFloat(fontSelect.value);
    if (Number.isFinite(val)) commitFontPx(val, true);
  };
  if (fontSelect) {
    fontSelect.oninput = onFontSelectChange;
    fontSelect.onchange = onFontSelectChange;
  }
  if (colWidthSelect) {
    colWidthSelect.onchange = () => {
      localStorage.setItem('modesty_col_width', colWidthSelect.value);
      applyReadingPrefs(`${activeFontPx}px`, colWidthSelect.value, liveTirCheck?.checked, defTraceCheck?.checked);
    };
  }

  // Interface scale (Electron zoom factor, with CSS zoom fallback in browser)
  if (uiScaleSelect) {
    syncSelectOption(uiScaleSelect, String(activeUiScale), `Custom (${Math.round(activeUiScale * 100)}%)`);
    const onScaleSelectChange = () => {
      const scale = Number(uiScaleSelect.value) || 1;
      commitUiScale(scale, true);
    };
    uiScaleSelect.oninput = onScaleSelectChange;
    uiScaleSelect.onchange = onScaleSelectChange;
  }

  // Shift + Scroll (when not over horizontally scrollable code/tables) or Ctrl/Cmd + Scroll:
  // smoothly live-scale UI without double-scaling font size quadratically.
  const hasHorizontalScrollAncestor = (el) => {
    let cur = el instanceof Element ? el : null;
    while (cur && cur !== document.body) {
      if (cur.scrollWidth > cur.clientWidth + 2) {
        const ox = getComputedStyle(cur).overflowX;
        if (ox === 'auto' || ox === 'scroll') return true;
      }
      cur = cur.parentElement;
    }
    return false;
  };
  let lastWheelScaleAt = 0;
  window.addEventListener('wheel', (e) => {
    const isShiftZoom = e.shiftKey && !e.ctrlKey && !e.metaKey && !e.altKey;
    const isCtrlZoom = (e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey;
    if (!isShiftZoom && !isCtrlZoom) return;
    if (isShiftZoom && hasHorizontalScrollAncestor(e.target)) return;
    const rawDelta = e.deltaY !== 0 ? e.deltaY : e.deltaX;
    if (!rawDelta || Math.abs(rawDelta) < 2) return;
    e.preventDefault();
    const now = performance.now();
    if (now - lastWheelScaleAt < 65) return;
    lastWheelScaleAt = now;
    const dir = rawDelta < 0 ? 1 : -1;
    commitUiScale(activeUiScale + dir * 0.05, true);
  }, { passive: false });

  // Ctrl/Cmd + 0 resets both UI scale (100%) and text size (15px)
  window.addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && e.key === '0') {
      e.preventDefault();
      commitFontPx(15, false);
      commitUiScale(1, true);
    }
  });

  // Workspace Chrome preferences (minimal resting canvas by default; toggleable in Settings)
  const CHROME_PREF_KEYS = [
    ['chrome-theme-dots', 'chromeThemeDots', false],
    ['chrome-topbar-tools', 'chromeTopbarTools', false],
    ['chrome-topbar-status', 'chromeTopbarStatus', false],
    ['chrome-composer-extra', 'chromeComposerExtra', false],
  ];
  let savedChrome = {};
  try { savedChrome = JSON.parse(localStorage.getItem('modesty_chrome_prefs') || '{}') || {}; } catch {}
  const applyChromePrefs = () => {
    CHROME_PREF_KEYS.forEach(([id, dataKey, defaultOn]) => {
      const on = id in savedChrome ? Boolean(savedChrome[id]) : Boolean(defaultOn);
      document.body.dataset[dataKey] = on ? '1' : '0';
      const el = document.getElementById(id);
      if (el) el.checked = on;
    });
  };
  applyChromePrefs();
  CHROME_PREF_KEYS.forEach(([id]) => {
    const el = document.getElementById(id);
    if (!el) return;
    el.onchange = () => {
      savedChrome[id] = el.checked;
      localStorage.setItem('modesty_chrome_prefs', JSON.stringify(savedChrome));
      applyChromePrefs();
    };
  });
  $('#set-live-tir').onchange = () => {
    localStorage.setItem('modesty_live_tir', $('#set-live-tir').checked ? '1' : '0');
    liveTirEnabled = $('#set-live-tir').checked;
  };
  $('#set-default-trace').onchange = () => {
    localStorage.setItem('modesty_default_trace', $('#set-default-trace').checked ? '1' : '0');
    $('#show-thinking').checked = $('#set-default-trace').checked;
  };
  $('#show-thinking')?.addEventListener('change', () => {
    const on = $('#show-thinking').checked;
    localStorage.setItem('modesty_default_trace', on ? '1' : '0');
    if ($('#set-default-trace')) $('#set-default-trace').checked = on;
  });

  let searchTimer = null;
  $('#session-search').addEventListener('input', () => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => refreshSessions(), 160);
  });

  $('#refresh-memory').onclick = loadMemory;
  $('#save-memory').onclick = saveMemory;
  $('#refresh-approvals').onclick = loadApprovals;
  $('#refresh-rsi').onclick = loadRsi;
  $('#btn-launch-desktop-hologram')?.addEventListener('click', () => {
    window.modestyDesktop?.launchDesktopHologram?.();
  });
  $('#refresh-audit').onclick = loadAudit;
  $('#refresh-plugins').onclick = loadPluginsAndVault;
  $('#refresh-settings').onclick = loadSettings;
  const pairBtn = $('#pairing-show');
  let pairingQrBlobUrl = null;
  if (pairBtn) {
    pairBtn.onclick = async () => {
      const area = $('#pairing-area');
      const caption = $('#pairing-caption');
      const img = $('#pairing-qr');
      const opening = area.classList.contains('hidden');
      area.classList.toggle('hidden');
      pairBtn.textContent = opening ? 'Hide QR' : 'Show QR';
      if (!opening) {
        if (pairingQrBlobUrl) {
          URL.revokeObjectURL(pairingQrBlobUrl);
          pairingQrBlobUrl = null;
          img.removeAttribute('src');
        }
        return;
      }
      caption.textContent = 'Loading...';
      try {
        const [svgRes, metaRes] = await Promise.all([
          apiFetch(`/api/pairing.svg?t=${Date.now()}`),
          apiFetch('/api/pairing'),
        ]);
        if (svgRes.ok) {
          const blob = await svgRes.blob();
          if (pairingQrBlobUrl) URL.revokeObjectURL(pairingQrBlobUrl);
          pairingQrBlobUrl = URL.createObjectURL(blob);
          img.src = pairingQrBlobUrl;
        } else {
          img.removeAttribute('src');
        }
        const data = metaRes.ok ? await metaRes.json().catch(() => null) : null;
        caption.textContent = data && data.ok
          ? `${data.name} - ${data.url} - open Modesty on the phone, tap Pair this iPhone, and scan.`
          : 'Pairing is not configured on this gateway yet (no pairing_url in the data dir).';
      } catch {
        caption.textContent = 'Could not reach the gateway.';
      }
    };
  }
  $('#rsi-export-btn').onclick = exportRsi;
  $('#sec-save').onclick = saveSecretHandle;

  $('#set-save-model').onclick = saveModelSettings;
  $('#set-reset-prompt').onclick = () => {
    if (defaultSystemPrompt) $('#set-system-prompt').value = defaultSystemPrompt;
  };
  $('#set-save-policy').onclick = savePolicySettings;
  $('#set-open-data').onclick = () => window.modestyDesktop?.openPath?.('~/.modesty');
  $('#set-open-repo').onclick = () => window.modestyDesktop?.openPath?.('~/modesty');

  $('#tg-save').onclick = () => saveTelegram(true);
  $('#tg-stop').onclick = () => saveTelegram(false);
  $('#dc-save').onclick = () => saveDiscord(true);
  $('#dc-stop').onclick = () => saveDiscord(false);
  $('#sms-save').onclick = saveSms;

  await Promise.all([pollStatus(true), loadModels(true), refreshSessions(), loadGateways(), loadRsi()]);

  // Truncated exponential backoff with jitter when offline/failing; pause while hidden.
  let statusFailCount = 0;
  let modelsFailCount = 0;
  let sessionsFailCount = 0;
  let statusPollTimer = null;
  let modelsPollTimer = null;
  let sessionsPollTimer = null;

  const backoffDelay = (baseMs, maxMs, fails) => {
    if (fails <= 0) return baseMs;
    const exp = Math.min(maxMs, baseMs * Math.pow(2, Math.min(fails, 6)));
    return Math.round(exp * (0.5 + Math.random() * 0.5));
  };

  const scheduleStatusPoll = () => {
    clearTimeout(statusPollTimer);
    if (document.hidden) return;
    statusPollTimer = setTimeout(async () => {
      if (document.hidden) return;
      const ok = await pollStatus(false);
      statusFailCount = ok ? 0 : statusFailCount + 1;
      scheduleStatusPoll();
    }, backoffDelay(3000, 60000, statusFailCount));
  };

  const scheduleModelsPoll = () => {
    clearTimeout(modelsPollTimer);
    if (document.hidden) return;
    modelsPollTimer = setTimeout(async () => {
      if (document.hidden) return;
      const ok = await loadModels(false);
      modelsFailCount = ok ? 0 : modelsFailCount + 1;
      scheduleModelsPoll();
    }, backoffDelay(15000, 120000, modelsFailCount));
  };

  const scheduleSessionsPoll = () => {
    clearTimeout(sessionsPollTimer);
    if (document.hidden) return;
    sessionsPollTimer = setTimeout(async () => {
      if (document.hidden) return;
      const ok = await refreshSessions();
      if (ok) {
        sessionsFailCount = 0;
        await syncOpenSessionFromPoll();
      } else {
        sessionsFailCount += 1;
      }
      scheduleSessionsPoll();
    }, backoffDelay(12000, 120000, sessionsFailCount));
  };

  scheduleStatusPoll();
  scheduleModelsPoll();
  scheduleSessionsPoll();

  document.addEventListener('visibilitychange', () => {
    if (document.hidden) {
      clearTimeout(statusPollTimer);
      clearTimeout(modelsPollTimer);
      clearTimeout(sessionsPollTimer);
      return;
    }
    statusFailCount = 0;
    modelsFailCount = 0;
    sessionsFailCount = 0;
    pollStatus(true).then((ok) => {
      statusFailCount = ok ? 0 : 1;
      scheduleStatusPoll();
    });
    refreshSessions().then(async (ok) => {
      if (ok) {
        sessionsFailCount = 0;
        await syncOpenSessionFromPoll();
      } else {
        sessionsFailCount = 1;
      }
      scheduleSessionsPoll();
    });
    scheduleModelsPoll();
  });
}

window.__modestyReady = init();
