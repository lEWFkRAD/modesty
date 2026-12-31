const $ = (s) => (window.ModestyUtils ? window.ModestyUtils.$(s) : document.querySelector(s));
const $$ = (s) => (window.ModestyUtils ? window.ModestyUtils.$$(s) : Array.from(document.querySelectorAll(s)));

let API = 'http://127.0.0.1:8790';
let LOCAL_API_DEFAULT = 'http://127.0.0.1:8790';
let PRO_HOSTED_ACTIVE = false;
let PRO_DISPLAY_NAME = '';
let HOME_DIR = '';
let CLIENT_ORIGIN = '';
let API_TOKEN = '';
let CSRF_TOKEN = '';
let currentSession = null;
// The persistent Main chat: pinned first in the list, and what the app opens to.
let mainSessionId = null;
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
const endedTurns = window.ModestyTurnLiveness.createEndedTurns();
const lastStoppedBySession = new Map();
let pendingStreamSeq = 0;

function createTurnLiveBar(onStop, onCheck) {
  const bar = document.createElement('div');
  bar.className = 'turn-live-bar';
  bar.dataset.phase = 'connecting';
  bar.dataset.tone = 'accent';
  bar.setAttribute('role', 'status');
  bar.setAttribute('aria-live', 'polite');

  const led = document.createElement('span');
  led.className = 'turn-live-led';
  led.setAttribute('aria-hidden', 'true');

  const textEl = document.createElement('span');
  textEl.className = 'turn-live-text';
  textEl.textContent = 'Waiting for model · 0.0s';

  const metaEl = document.createElement('span');
  metaEl.className = 'turn-live-meta hidden';

  const actionsEl = document.createElement('div');
  actionsEl.className = 'turn-live-actions';

  const stopBtn = document.createElement('button');
  stopBtn.type = 'button';
  stopBtn.className = 'turn-live-btn turn-live-stop hidden';
  stopBtn.textContent = 'Stop';
  stopBtn.onclick = () => { if (typeof onStop === 'function') onStop(); };

  const checkBtn = document.createElement('button');
  checkBtn.type = 'button';
  checkBtn.className = 'turn-live-btn turn-live-check hidden';
  checkBtn.textContent = 'Check status';
  checkBtn.onclick = () => { if (typeof onCheck === 'function') onCheck(); };

  actionsEl.appendChild(stopBtn);
  actionsEl.appendChild(checkBtn);
  bar.appendChild(led);
  bar.appendChild(textEl);
  bar.appendChild(metaEl);
  bar.appendChild(actionsEl);
  return bar;
}

// Status text is refreshed on every streamed token. Writing the same value again
// still replaces the text node and repaints it, so write only real changes.
function setTextIfChanged(el, text) {
  if (el && el.textContent !== text) el.textContent = text;
}
function setDataIfChanged(el, key, value) {
  if (el && el.dataset[key] !== value) el.dataset[key] = value;
}

function renderTurnLiveBar(bar, view) {
  if (!bar || !view) return;
  const om = window.ModestyOutputMode;
  const fmt = om?.formatLivePhase
    ? om.formatLivePhase(view, om.getOutputMode?.())
    : { text: view.pillText || 'Working', meta: '', showStop: false, showCheck: false };
  setDataIfChanged(bar, 'phase', view.phase || 'connecting');
  setDataIfChanged(bar, 'tone', view.ledTone || 'accent');
  const textEl = bar.querySelector('.turn-live-text');
  const metaEl = bar.querySelector('.turn-live-meta');
  const stopBtn = bar.querySelector('.turn-live-stop');
  const checkBtn = bar.querySelector('.turn-live-check');
  setTextIfChanged(textEl, fmt.text || '');
  if (metaEl) {
    setTextIfChanged(metaEl, fmt.meta || '');
    metaEl.classList.toggle('hidden', !fmt.meta);
  }
  if (stopBtn) stopBtn.classList.toggle('hidden', !fmt.showStop);
  if (checkBtn) checkBtn.classList.toggle('hidden', !fmt.showCheck);
}

function recordStoppedSession(sessionId, view) {
  if (!sessionId || !view || view.phase !== 'stopped') return;
  lastStoppedBySession.set(sessionId, {
    stopReason: view.stopReason || 'error',
    stopDetail: view.stopDetail || '',
    view,
  });
}

function clearStoppedSession(sessionId) {
  if (sessionId) lastStoppedBySession.delete(sessionId);
}

function formatFooterElement(foot, mode) {
  if (!foot) return;
  const om = window.ModestyOutputMode;
  const resolvedMode = mode || om?.getOutputMode?.() || 'standard';
  if (foot._footerStats && om?.formatTurnFooter) {
    const fmt = om.formatTurnFooter(foot._footerStats, resolvedMode);
    const meta = foot.querySelector('.meta-txt');
    if (meta) meta.textContent = fmt.metaText;
    foot.querySelectorAll('.fb-btn[data-fb]').forEach((b) => {
      b.classList.toggle('hidden', !fmt.showFeedback);
    });
    foot.querySelectorAll('.undo-turn-btn').forEach((b) => {
      b.classList.toggle('hidden', !fmt.showUndo);
    });
  } else if (om?.formatTurnFooter) {
    const fmt = om.formatTurnFooter({ stepCount: 0, elapsedSec: '0.0' }, resolvedMode);
    foot.querySelectorAll('.undo-turn-btn').forEach((b) => {
      b.classList.toggle('hidden', !fmt.showUndo);
    });
  }
}

function initStreamEntryTurnUi(streamEntry, detached) {
  if (!streamEntry) return;
  if (!streamEntry.liveness && window.ModestyTurnLiveness?.createTurnLiveness) {
    streamEntry.liveness = window.ModestyTurnLiveness.createTurnLiveness();
  }
  if (!streamEntry.row) {
    streamEntry.row = addMessage('assistant', '', !detached, [], { detached: Boolean(detached) });
  }
  if (!streamEntry.liveBar) {
    const onStop = () => stopSessionStream(streamEntry.sessionId || streamEntry.key, true);
    const onCheck = async () => {
      await pollStatus(true);
      await syncOpenSessionFromPoll();
    };
    const bar = createTurnLiveBar(onStop, onCheck);
    streamEntry.row.insertBefore(bar, streamEntry.row.querySelector('.bubble'));
    streamEntry.liveBar = bar;
  }
  if (streamEntry.liveness && streamEntry.liveBar) {
    renderTurnLiveBar(streamEntry.liveBar, streamEntry.liveness.getView());
  }
}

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
  if (currentSession && !entry && !backendRunning) window.StudioModules?.AddedMessages?.forget(currentSession);
  setStreamingUi(Boolean(entry || backendRunning));
}

function noteTurnEnded(sessionId) {
  endedTurns.ended(sessionId);
  backendActiveSessions.delete(sessionId);
}

function stopSessionStream(sessionId, cancelBackend = true) {
  const entry = getSessionStream(sessionId);
  const wasBackendRunning = Boolean(sessionId && backendActiveSessions.has(sessionId));
  if (cancelBackend && sessionId) {
    apiFetch(`/api/sessions/${encodeURIComponent(sessionId)}/cancel`, { method: 'POST' }).catch(() => {});
    noteTurnEnded(sessionId);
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
  // The web view hides the message and location of an error thrown by a script
  // that did not come from a page file. Say so, so the log line points somewhere.
  const where = event.filename
    ? `${event.filename}:${event.lineno}:${event.colno}`
    : '(no source given: a script injected by the desktop shell, or one from another origin)';
  reportRendererError('window.error', event.error || event.message || 'Uncaught renderer error', where);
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
  abilities: 'Abilities',
  chat: 'Chat',
  people: 'People',
  work: 'Pieces',
  firm: 'Firm',
  memory: 'Memory',
  gateways: 'Channels',
  approvals: 'Permissions',
  rsi: 'Usage',
  audit: 'Activity Log',
  plugins: 'Connectors & Keys',
  settings: 'General',
  appearance: 'Appearance',
  devices: 'Devices',
  about: 'Updates & About',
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

// SSE transport, studio event bus & toasts live in modules/sse-transport.js

/* ── Adaptive Split-Canvas Inspector (see modules/split-canvas.js) ──────── */

const escHtml = (s) => (window.ModestyUtils ? window.ModestyUtils.escHtml(s) : String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])));

function escAttr(s) {
  return escHtml(s);
}

function safeSliceEnd(str, targetLen) {
  if (targetLen >= str.length) return str.length;
  let end = targetLen;
  // Never split a UTF-16 surrogate pair (emoji, etc.)
  const code = str.charCodeAt(end - 1);
  if (code >= 0xd800 && code <= 0xdbff && end < str.length) end += 1;
  return end;
}

function hopParagraphSeparator(prev, next, inCodeFence = false) {
  if (inCodeFence || !prev || !prev.trim() || !next || !next.trim()) return '';
  const prevEndsTwoNl = /\n[ \t]*\n[ \t]*$/.test(prev);
  const nextStartsTwoNl = /^[ \t]*\n[ \t]*\n/.test(next);
  if (prevEndsTwoNl || nextStartsTwoNl) return '';
  const prevEndsOneNl = /\n[ \t]*$/.test(prev);
  const nextStartsOneNl = /^[ \t]*\n/.test(next);
  return (prevEndsOneNl || nextStartsOneNl) ? '\n' : '\n\n';
}

function createStreamMarkdownPainter(bub, onAfterPaint) {
  let committed = [];
  let frozenCount = 0;
  let frozenOffset = 0;
  let rawMd = '';
  let displayedLen = 0;
  let lastTs = 0;
  let raf = null;
  let finalized = false;
  let needsHopBreak = false;
  let fenceCount = 0;
  let fenceScanPos = 0;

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
  };
  const paint = (text, streaming) => {
    if (!bub || !text) return;
    bub.classList.remove('hidden');
    if (!streaming) finalized = true;
    const { stableWrap, tailWrap } = ensureContainers();
    const slice = frozenOffset > 0 ? text.slice(frozenOffset) : text;
    const { stable, blockNextStarts, tail } = splitStableMarkdownBlocksWithOffsets(slice);
    const totalStable = frozenCount + stable.length;
    let d = frozenCount;
    while (d < committed.length && d < totalStable && committed[d] === stable[d - frozenCount]) d++;
    while (stableWrap.children.length > d) stableWrap.removeChild(stableWrap.lastElementChild);
    committed.length = d;
    for (let i = d; i < totalStable; i++) {
      const blk = stable[i - frozenCount];
      const blockEl = document.createElement('div');
      blockEl.className = 'md-block';
      blockEl.innerHTML = renderMarkdown(blk, false);
      stableWrap.appendChild(blockEl);
      committed.push(blk);
    }
    if (stable.length >= 2) {
      const newlyFrozen = stable.length - 1;
      frozenOffset += blockNextStarts[newlyFrozen - 1];
      frozenCount += newlyFrozen;
    }
    tailWrap.innerHTML = tail.trim() ? renderMarkdown(tail, streaming) : '';
    if (typeof onAfterPaint === 'function') onAfterPaint();
  };
  const step = (ts) => {
    raf = null;
    if (finalized) return;
    const dt = lastTs ? Math.min(48, Math.max(4, ts - lastTs)) : 16;
    lastTs = ts;
    const backlog = rawMd.length - displayedLen;
    if (backlog <= 0) return;
    const stride = Math.max(Math.ceil(dt * 0.16), Math.ceil(backlog * Math.min(1, dt / 60)));
    displayedLen = safeSliceEnd(rawMd, Math.min(rawMd.length, displayedLen + stride));
    paint(rawMd.slice(0, displayedLen), true);
    if (displayedLen < rawMd.length) {
      raf = requestAnimationFrame(step);
    }
  };
  const schedule = () => {
    if (finalized || raf) return;
    lastTs = 0;
    raf = requestAnimationFrame(step);
  };
  return {
    markHopBoundary() {
      if (rawMd.trim()) needsHopBreak = true;
    },
    append(text) {
      let norm = String(text || '').replace(/\r\n/g, '\n');
      if (!norm) return;
      if (needsHopBreak) {
        if (!norm.trim()) return;
        const sep = hopParagraphSeparator(rawMd, norm, (fenceCount % 2) === 1);
        if (sep) {
          norm = sep + norm.replace(/^[ \t]+/, '');
        }
        needsHopBreak = false;
      }
      rawMd += norm;
      let fIdx = rawMd.indexOf('```', fenceScanPos);
      while (fIdx !== -1) {
        fenceCount++;
        fenceScanPos = fIdx + 3;
        fIdx = rawMd.indexOf('```', fenceScanPos);
      }
      fenceScanPos = Math.max(fenceScanPos, rawMd.length - 2);
      schedule();
    },
    getText() { return rawMd; },
    isFinalized() { return finalized; },
    flush() { cancel(); displayedLen = rawMd.length; if (rawMd) paint(rawMd, false); },
    cancel,
  };
}

// readSseEvents & buildApprovalCardDom live in modules/sse-transport.js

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
  const { stable, tail } = splitStableMarkdownBlocksWithOffsets(raw);
  return { stable, tail };
}

function splitStableMarkdownBlocksWithOffsets(raw) {
  const text = String(raw || '').replace(/\r\n/g, '\n');
  const lines = text.split('\n');
  const blocks = [];
  const blockNextStarts = [];
  let inFence = false;
  let buf = [];
  let pos = 0;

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
    const lineEnd = pos + line.length + (i + 1 < lines.length ? 1 : 0);
    const trimmed = line.trim();
    if (/^```/.test(trimmed)) {
      if (!inFence) {
        if (buf.length && buf.some((l) => l.trim())) {
          blocks.push(buf.join('\n'));
          blockNextStarts.push(pos);
          buf = [];
        }
        inFence = true;
        buf.push(line);
      } else {
        buf.push(line);
        inFence = false;
        blocks.push(buf.join('\n'));
        blockNextStarts.push(lineEnd);
        buf = [];
      }
      pos = lineEnd;
      continue;
    }

    if (inFence) {
      buf.push(line);
      pos = lineEnd;
      continue;
    }

    if (trimmed === '') {
      // Look ahead to see if a non-blank line follows to confirm this block is complete
      let nextIdx = i + 1;
      while (nextIdx < lines.length && lines[nextIdx].trim() === '') nextIdx++;
      if (nextIdx < lines.length && buf.some((l) => l.trim()) && !isContinuationLine(lines[nextIdx])) {
        blocks.push(buf.join('\n'));
        blockNextStarts.push(lineEnd);
        buf = [];
        pos = lineEnd;
        continue;
      }
    }
    buf.push(line);
    pos = lineEnd;
  }

  return {
    stable: blocks,
    blockNextStarts,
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
    if (window.StudioModules?.OnboardingGuide?.isOpen?.()) {
      window.StudioModules.OnboardingGuide.close();
      return;
    }
    if (window.StudioModules?.SetupWizard?.isOpen?.()) {
      window.StudioModules.SetupWizard.close({ rememberDismiss: true });
      return;
    }
    if (window.StudioModules?.WelcomeExperience?.isOpen?.()) {
      window.StudioModules.WelcomeExperience.close({ markCompleted: true });
      return;
    }
    for (const mid of ['nocturne-model-modal', 'nocturne-slash-modal']) {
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
    // Most dialogs sit in a hidden backdrop and are not marked as hidden themselves. Counting
    // those as open took every Esc, so that it never stopped the work.
    const openOverlay = $$(
      '.nocturne-modal-backdrop:not(.hidden), .modal-backdrop:not(.hidden), .studio-popover:not(.hidden), [role="dialog"].open, [role="dialog"]:not(.hidden):not(#modesty-lightbox)'
    ).find((el) => el.getClientRects().length > 0 && getComputedStyle(el).visibility !== 'hidden');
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

  const stageOpenBtn = ev.target.closest('[data-stage-open]');
  if (stageOpenBtn) {
    const codeEl = document.getElementById('src_' + stageOpenBtn.dataset.stageOpen);
    if (codeEl) {
      window.StudioModules?.AssetStage?.openInline?.({
        kind: stageOpenBtn.dataset.stageKind || 'html',
        content: codeEl.textContent || '',
      });
    }
    return;
  }

  const stageSourceBtn = ev.target.closest('[data-stage-source]');
  if (stageSourceBtn) {
    const wrap = document.getElementById('srcwrap_' + stageSourceBtn.dataset.stageSource);
    if (wrap) {
      const nowHidden = wrap.classList.toggle('hidden');
      stageSourceBtn.setAttribute('aria-expanded', nowHidden ? 'false' : 'true');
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
  // A custom theme keeps its own light or dark base on <body>, and at start-up it is already on when this runs.
  // Theme Studio brings back the look named on <html> when the custom theme goes off.
  if (!document.body.hasAttribute('data-custom-theme')) document.body.dataset.theme = t;
  try { applyButtonStyle(localStorage.getItem('modesty_button_style')); } catch {}
  try {
    applyReadingPrefs(localStorage.getItem('modesty_font_size') || '15px', localStorage.getItem('modesty_col_width') || '820px', localStorage.getItem('modesty_live_tir') !== '0', localStorage.getItem('modesty_default_trace') !== '0');
  } catch {}
  $$('[data-pick-theme]').forEach((el) => el.classList.toggle('active', el.dataset.pickTheme === t));
  studioEmit('theme:changed', t);
}

// The loud buttons (Send, Approve, Save) are one flat colour unless Gloss is chosen: Settings -> Appearance -> Button style.
function applyButtonStyle(style) {
  document.body.dataset.buttonStyle = style === 'gloss' ? 'gloss' : 'flat';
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
    showAutoApprove(autoApproveEnabled);
  } catch {}
}

function setStreamingUi(isStreaming) {
  busy = isStreaming;
  window.ThemeBgEngine?.setStreaming?.(isStreaming);
  const activeEntry = getSessionStream(currentSession);
  const lvView = activeEntry?.liveness?.getView?.();
  if (!isStreaming) {
    document.body.dataset.workMode = 'idle';
  } else if (lvView) {
    if (lvView.phase === 'writing') document.body.dataset.workMode = 'writing';
    else if (lvView.phase === 'drafting_tool' || lvView.phase === 'running_tool') document.body.dataset.workMode = 'coding';
    else document.body.dataset.workMode = 'thinking';
  } else if (!document.body.dataset.workMode || document.body.dataset.workMode === 'idle') {
    document.body.dataset.workMode = 'thinking';
  }
  syncSendButton();
  updateSysState();
}

function composerIsEmpty() {
  return !($('#msg')?.value || '').trim() && pendingAttachments.length === 0;
}

/* While a turn runs, the button stops it only when there is nothing to send. */
function syncSendButton() {
  const stops = busy && composerIsEmpty();
  const sendBtn = $('#send');
  if (sendBtn) {
    sendBtn.classList.toggle('streaming', stops);
    sendBtn.title = stops ? 'Stop (Esc)' : busy ? 'Send without stopping the work (Enter)' : 'Send (Enter)';
    sendBtn.setAttribute('aria-label', stops ? 'Stop' : 'Send message');
  }
  $('#send-ico')?.classList.toggle('hidden', stops);
  $('#stop-ico')?.classList.toggle('hidden', !stops);
}

function updateSysState() {
  const activeEntry = getSessionStream(currentSession);
  const lvView = activeEntry?.liveness?.getView?.() || null;
  const backendRunning = Boolean(currentSession && backendActiveSessions.has(currentSession));
  const mode = pendingCount > 0 ? 'alert' : (busy || activeEntry || backendRunning) ? 'busy' : 'normal';
  setDataIfChanged(document.body, 'sysState', mode);
  const cond = $('#condition-pill');
  if (!cond) return;
  let text = 'Ready';
  let live = '0';
  let phase = 'ready';
  if (pendingCount > 0) {
    text = `Approval (${pendingCount})`;
    live = '1';
    phase = 'waiting_user';
  } else if (lvView && !lvView.isTerminal) {
    text = lvView.pillText || 'Thinking';
    live = '1';
    phase = lvView.phase || 'connecting';
  } else if (backendRunning) {
    text = 'Working…';
    live = '1';
    phase = 'thinking';
  }
  setTextIfChanged(cond, text);
  setDataIfChanged(cond, 'live', live);
  setDataIfChanged(cond, 'phase', phase);
}

// Asks the gateway for the Main chat (made on first use) and opens it when no chat is open yet.
// An older gateway has no such route: the app then starts on an empty chat as before.
async function openMainChat() {
  try {
    const r = await apiFetch('/api/sessions/main', { method: 'POST' });
    const d = await r.json().catch(() => null);
    // Main lives on another computer, and that one does not answer.
    if (r.status === 502 && d?.error) showToast(d.error, 'warn');
    if (!r.ok || !d?.id) return false;
    mainSessionId = d.id;
    if (currentSession) {
      await refreshSessions(true);
      return true;
    }
    // Whoever has gone to another page in the meantime stays there. Main then opens behind it.
    const view = document.body.dataset.activeView;
    const opening = selectSession(d.id, 'Main');
    if (view && view !== 'chat') switchView(view);
    await opening;
    return true;
  } catch {
    return false;
  }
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
  transcript?.close();
  transcript = null;
  chat.innerHTML = '';
  lastUserPrompt = '';
  renderedSessionSig = '';
  if (empty) {
    empty.classList.remove('hidden');
    chat.appendChild(empty);
  }
  syncEmptyChatLayout();
}

const SETTINGS_SUBVIEWS = new Set(['settings', 'abilities', 'appearance', 'memory', 'rsi', 'gateways', 'plugins', 'audit', 'approvals', 'devices', 'about']);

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
  if (inSettingsHub) $('.subnav-tab.active')?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
  $$('.view').forEach((v) => v.classList.toggle('active', v.id === `view-${name}`));
  if (name === 'chat') {
    $('#header-title').textContent = currentSession ? (currentSessionTitle || 'Chat') : 'Chat';
  } else {
    $('#header-title').textContent = VIEW_TITLES[name] || 'Modesty';
  }
  window.StudioModules?.WorkWall?.onViewChange?.(name);
  window.StudioModules?.FirmView?.onViewChange?.(name);
  if (name === 'memory') loadMemory();
  if (name === 'abilities') {
    const abilities = window.StudioModules?.Abilities;
    abilities?.mount($('#set-abilities'), { apiFetch, style: 'settings' });
    abilities?.load(apiFetch);
  }
  if (name === 'gateways') loadGateways();
  if (name === 'approvals') { loadApprovals(); loadSettings(); }
  if (name === 'rsi') { loadRsi(); loadNousUsage(); }
  if (name === 'audit') loadAudit();
  if (name === 'plugins') loadPluginsAndVault();
  if (name === 'settings' || name === 'appearance' || name === 'about') loadSettings();
}

/* ── Status & Sessions ──────────────────────────────────────────────────── */

// Model selector deck & KV meter live in modules/model-deck.js
window.apiFetch = apiFetch;
window.loadPluginsAndVault = loadPluginsAndVault;

let pollStatusInFlight = false;
const lastStatusUi = {
  reachable: null,
  temp: null,
  ctx: null,
  plugins: null,
  vramLabel: null,
  vramWidth: null,
  pendingCount: null,
  autoApprove: null,
  model: null,
  thinking: null,
};
async function pollStatus(force = false) {
  if (!force && document.hidden) return true;
  if (pollStatusInFlight) return true;
  pollStatusInFlight = true;
  try {
    const r = await apiFetch('/api/status');
    if (PRO_HOSTED_ACTIVE && (r.status === 401 || r.status === 403)) {
      window.StudioModules?.SetupWizard?.openProDeactivated?.(
        'Your Modesty Pro gateway rejected your credentials (key revoked or subscription paused). Switch to Free local Modesty or enter a new activation key.'
      );
      throw new Error(`HTTP ${r.status}`);
    }
    if (!r.ok) throw new Error(`HTTP ${r.status}`);
    const d = await r.json();
    const b = d.basalt || {};
    if (d.active_model) activeModel = d.active_model;
    else if (b.model) activeModel = b.model;
    if (d.thinking_level) activeThinkingLevel = d.thinking_level;

    const reachable = Boolean(b.reachable);
    if (lastStatusUi.reachable !== reachable) {
      lastStatusUi.reachable = reachable;
      $('#conn-dot')?.classList.toggle('online', reachable);
      $('#gpu-conn-dot')?.classList.toggle('online', reachable);
    }
    if (lastStatusUi.model !== activeModel || lastStatusUi.thinking !== activeThinkingLevel) {
      lastStatusUi.model = activeModel;
      lastStatusUi.thinking = activeThinkingLevel;
      renderModelAndThinking();
    }
    const tempText = b.temp_c ? `${Math.round(b.temp_c)}°C` : '—°C';
    if (lastStatusUi.temp !== tempText) {
      lastStatusUi.temp = tempText;
      $('#temp-label').textContent = tempText;
    }
    const ctxText = b.ctx ? `${Math.round(b.ctx / 1024)}K` : '—';
    if (lastStatusUi.ctx !== ctxText) {
      lastStatusUi.ctx = ctxText;
      $('#ctx-label').textContent = ctxText;
      if (b.ctx) updateKvMeter({ ctx: Number(b.ctx) });
    }
    const pluginsText = `${d.plugins || 0} MCP`;
    if (lastStatusUi.plugins !== pluginsText) {
      lastStatusUi.plugins = pluginsText;
      $('#plugins-chip').textContent = pluginsText;
    }

    const used = Number(b.vram_used_mib || 0);
    const total = Number(b.vram_total_mib || 0);
    const pct = total > 0 ? Math.min(100, (used / total) * 100) : 0;
    const vramLabel = PRO_HOSTED_ACTIVE
      ? (reachable ? `Pro Hosted · ${PRO_DISPLAY_NAME || 'Online'}` : 'Pro Hosted · Reconnecting')
      : (total > 0
        ? `${(used / 1024).toFixed(1)} / ${(total / 1024).toFixed(1)} GiB`
        : (reachable ? (b.telemetry === false ? 'Remote · no telemetry' : 'Online') : 'Offline'));
    if (lastStatusUi.vramLabel !== vramLabel) {
      lastStatusUi.vramLabel = vramLabel;
      $('#vram-label').textContent = vramLabel;
    }
    const vramWidth = `${pct.toFixed(1)}%`;
    if (lastStatusUi.vramWidth !== vramWidth) {
      lastStatusUi.vramWidth = vramWidth;
      $('#vram-fill').style.width = vramWidth;
    }

    const nextPending = d.pending_approvals || 0;
    const nextAuto = Boolean(d.auto_approve);
    pendingCount = nextPending;
    autoApproveEnabled = nextAuto;
    if (lastStatusUi.autoApprove !== nextAuto) {
      lastStatusUi.autoApprove = nextAuto;
      renderAutoExecBtn();
    }
    if (lastStatusUi.pendingCount !== nextPending) {
      lastStatusUi.pendingCount = nextPending;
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
    }
    const nextSet = endedTurns.stillRunning(Array.isArray(d.active_sessions) ? d.active_sessions : []);
    const finishedSessions = [];
    for (const prevSid of backendActiveSessions) {
      if (!nextSet.has(prevSid)) finishedSessions.push(prevSid);
    }
    let activeChanged = finishedSessions.length > 0 || nextSet.size !== backendActiveSessions.size;
    if (activeChanged) {
      backendActiveSessions.clear();
      for (const sid of nextSet) backendActiveSessions.add(sid);
      syncCurrentSessionStreamUi();
      window.StudioModules?.SplitChat?.onBackendActiveSessionsChanged?.([...nextSet], finishedSessions);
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
    if (lastStatusUi.reachable !== false) {
      lastStatusUi.reachable = false;
      $('#conn-dot')?.classList.remove('online');
      $('#gpu-conn-dot')?.classList.remove('online');
    }
    if (lastStatusUi.vramLabel !== 'Offline') {
      lastStatusUi.vramLabel = 'Offline';
      $('#vram-label').textContent = 'Offline';
    }
    return false;
  } finally {
    pollStatusInFlight = false;
  }
}

const sessionMonthFmt = typeof Intl !== 'undefined'
  ? new Intl.DateTimeFormat(undefined, { month: 'long', year: 'numeric' })
  : null;
let sessionBucketDayKey = '';
let sessionBucketTodayMs = 0;
const sessionBucketCache = new Map();

function ensureSessionBucketDay() {
  const now = new Date();
  const key = `${now.getFullYear()}-${now.getMonth()}-${now.getDate()}`;
  if (key !== sessionBucketDayKey) {
    sessionBucketDayKey = key;
    sessionBucketTodayMs = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    sessionBucketCache.clear();
  }
}

function sessionDayBucket(isoTs) {
  if (!isoTs) return 'Older';
  ensureSessionBucketDay();
  const cached = sessionBucketCache.get(isoTs);
  if (cached !== undefined) return cached;
  const ms = Date.parse(isoTs);
  if (Number.isNaN(ms)) return 'Older';
  const d = new Date(ms);
  const startOfItem = new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const diffDays = Math.round((sessionBucketTodayMs - startOfItem) / 86400000);
  let bucket;
  if (diffDays <= 0) bucket = 'Today';
  else if (diffDays === 1) bucket = 'Yesterday';
  else if (diffDays <= 7) bucket = 'Previous 7 Days';
  else if (diffDays <= 30) bucket = 'Previous 30 Days';
  else if (sessionMonthFmt) {
    try {
      bucket = sessionMonthFmt.format(d);
    } catch {
      bucket = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}`;
    }
  } else {
    bucket = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}`;
  }
  if (sessionBucketCache.size > 1024) sessionBucketCache.clear();
  sessionBucketCache.set(isoTs, bucket);
  return bucket;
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
  // On a slow link the poll comes round again while the chat still loads.
  if (loadingSession === currentSession) return;
  if (!$('#view-chat')?.classList.contains('active')) return;
  await selectSession(currentSession, undefined, true);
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
    const sig = `${todayKey}|${q}|${currentSession || ''}|` + cachedSessions.map((s) => `${s.id}:${s.title || ''}:${s.origin || ''}:${s.message_count || 0}:${s.main ? 'M' : ''}:${isSessionRunning(s.id) ? 1 : 0}:${sessionDayBucket(s.updated_at)}`).join(';');
    if (!force && sig === lastSessionsSig && el.children.length > 0) {
      window.StudioModules?.SplitChat?.refreshSessions?.();
      return true;
    }
    lastSessionsSig = sig;
    const prevScrollTop = el.scrollTop;
    const frag = document.createDocumentFragment();
    let lastBucket = '';
    for (const s of cachedSessions) {
      const isMain = s.main === true;
      if (isMain) mainSessionId = s.id;
      const bucket = isMain ? 'Pinned' : sessionDayBucket(s.updated_at);
      if (bucket !== lastBucket) {
        lastBucket = bucket;
        const div = document.createElement('div');
        div.className = 'session-day-divider';
        div.textContent = bucket;
        frag.appendChild(div);
      }
      const cnt = s.message_count || 0;
      const rawTitle = (s.title || '').trim();
      const label = isMain ? 'Main' : (!rawTitle || rawTitle === 'New session') ? 'New chat' : rawTitle;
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
        + (origin || isMain ? ' has-origin' : '')
        + (isMain ? ' session-main' : '');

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

      if (isMain) {
        // The day dividers are hidden in the compact list, so Main says itself that it is pinned.
        const pinSpan = document.createElement('span');
        pinSpan.className = 'session-origin session-pin';
        pinSpan.textContent = 'Pinned';
        pinSpan.title = 'The one long chat. Other chats are side threads.';
        metaWrap.appendChild(pinSpan);
      }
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
        clearStoppedSession(s.id);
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
      // Main keeps its name and cannot be deleted by a stray click: it is the long memory.
      if (!isMain) {
        actions.appendChild(renBtn);
        actions.appendChild(delBtn);
      }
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

// The stored messages of the open chat (see modules/transcript.js).
let transcript = null;
let loadingSession = null;

function openTranscript(sid) {
  const tx = window.ModestyTranscript.open({
    sid,
    column: $('#chat'),
    scroller: $('#chat-scroll'),
    apiFetch,
    drawRow: (m) => drawStoredMessage(tx, m),
    isPinned: () => chatPinnedToBottom,
    onOlder: () => paintUndoButtons(tx),
  });
  return tx;
}

function drawStoredMessage(tx, m) {
  const { text, images } = extractMessageTextAndImages(m);
  const body = text.trim();
  const reasoning = (m.reasoning_content || '').trim();
  const isUser = m.role === 'user';
  if (m.role === 'assistant' && !body && !reasoning && images.length === 0) return null;
  const atts = images.map((url, idx) => {
    const name = `image-${idx + 1}`;
    const image = (src) => ({ kind: 'image', name, dataUrl: resolveAssetSrc(src) });
    if (!window.ModestyTranscript.isPicturePath(url)) return image(url);
    return { node: tx.picture(url, name, (src) => buildMessageAttachment(image(src))) };
  });
  const row = addMessage(isUser ? 'user' : 'assistant', text, false, atts, { deferLayout: true, detached: true });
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
  }
  return { el: row, chars: body.length + reasoning.length, prompt: isUser ? body : '' };
}

/* Checkpoints match answers from the newest back, so older answers get theirs as they load. */
function paintUndoButtons(tx) {
  const cps = tx.checkpoints || [];
  const rows = tx.assistantRows();
  if (tx.stoppedRow?.isConnected) rows.push(tx.stoppedRow);
  const turnOf = (cp) => cp?.turn ?? cp?.turn_id ?? cp?.turn_index ?? cp?.id;
  rows.reverse().forEach((row, i) => {
    const cp = cps[cps.length - 1 - i];
    let foot = row.querySelector('.msg-footer');
    if (cp ? foot?._undoTurn === turnOf(cp) : foot?._undoTurn === undefined) return;
    foot?.querySelector('.undo-turn-btn')?.remove();
    if (!cp) {
      delete foot._undoTurn;
      return;
    }
    if (!foot) {
      foot = document.createElement('div');
      foot.className = 'msg-footer';
      row.appendChild(foot);
    }
    window.StudioModules?.HarnessErgonomics?.attachUndoCheckpointButton?.(foot, cp, tx.sid);
    foot._undoTurn = turnOf(cp);
    formatFooterElement(foot);
  });
}

async function selectSession(id, label, fromPoll = false) {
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
  // The open chat only asks for what is new. A chat that is opened starts with its last page.
  const known = !switching && transcript?.sid === id ? transcript : null;
  const tx = known || openTranscript(id);
  const shown = switching ? 0 : $$('#chat > .msg-row').length;
  const isStale = () => currentSession !== id || myEpoch !== sessionEpoch || (known && transcript !== known);
  // What the list said before the request, so that a change during it is asked for again.
  const curSess = cachedSessions.find((x) => x.id === id);
  const stampRendered = () => {
    renderedSessionSig = curSess ? `${curSess.message_count}:${curSess.updated_at}` : '';
  };
  loadingSession = id;
  let page = await tx.fetchNew(shown);
  if (hadLiveStreamBeforeFetch && !getSessionStream(id) && !isStale()) {
    // The background turn completed while /messages was in flight; re-fetch
    // once so the newly persisted assistant reply is guaranteed to appear.
    page = (await tx.fetchNew(shown)) || page;
  }
  if (loadingSession === id) loadingSession = null;
  if (isStale()) return;
  let liveStream = getSessionStream(id);
  if (!page && !switching) {
    // Keep what is on screen. The next poll asks again.
    renderedSessionSig = '';
    return;
  }
  const follow = !fromPoll || chatPinnedToBottom;
  const place = follow ? null : tx.place();
  const empty = $('#empty-state');
  const chat = $('#chat');
  if (!known) {
    transcript?.close();
    transcript = tx;
    chat.innerHTML = '';
    if (empty) {
      empty.classList.add('hidden');
      chat.appendChild(empty);
    }
  }
  const changed = page ? tx.apply(page) : false;
  if (known && !changed) {
    stampRendered();
    studioEmit('session:changed', id);
    if (follow) scrollChat(true);
    return;
  }
  if (known) {
    // These belong to the last answer, which may be a new one now.
    for (const el of tx.elements()) {
      el.querySelectorAll('.retry-btn, .turn-live-bar').forEach((old) => old.remove());
      const foot = el.querySelector('.msg-footer');
      if (foot && !foot.childElementCount) foot.remove();
    }
  }
  lastUserPrompt = tx.lastPrompt();
  const assistantRows = tx.assistantRows();
  const rendered = tx.size();
  const settle = () => {
    if (!follow) {
      tx.restore(place);
      updateScrollLatestPill();
      return;
    }
    scrollChat(true);
    requestAnimationFrame(() => scrollChat(true));
  };
  liveStream = getSessionStream(id);
  if (liveStream) {
    if (empty) empty.classList.add('hidden');
    if (liveStream.userRow && tx.total() <= liveStream.baseMessageCount) {
      // The gateway has not stored this message yet.
      chat.appendChild(liveStream.userRow);
    }
    if (liveStream.userText) {
      lastUserPrompt = liveStream.userText;
    }
    if (liveStream.row) {
      chat.appendChild(liveStream.row);
    }
    if (Array.isArray(liveStream.extraNodes)) {
      for (const node of liveStream.extraNodes) {
        if (node && !node.dataset?.dismissed) {
          chat.appendChild(node);
        }
      }
    }
    for (const unread of window.StudioModules?.AddedMessages?.rows(id) || []) chat.appendChild(unread);
    liveStream.flushRender?.();
    syncEmptyChatLayout();
    updateKvMeter({ tokens: Math.round(tx.chars() / 4) });
    settle();
    syncCurrentSessionStreamUi();
  } else if (rendered === 0 && !lastStoppedBySession.has(id)) {
    resetChatView();
    updateKvMeter({ tokens: 0 });
  } else {
    if (lastStoppedBySession.has(id)) {
      const stopped = lastStoppedBySession.get(id);
      let targetRow = assistantRows[assistantRows.length - 1] || null;
      if (!targetRow) {
        targetRow = addMessage('assistant', '', false, [], { deferLayout: true });
        assistantRows.push(targetRow);
        tx.stoppedRow = targetRow;
      }
      if (empty) empty.classList.add('hidden');
      const existingBar = targetRow.querySelector('.turn-live-bar');
      if (existingBar) existingBar.remove();
      const stoppedBar = createTurnLiveBar(null, () => {
        pollStatus(true);
        syncOpenSessionFromPoll();
      });
      renderTurnLiveBar(stoppedBar, stopped.view);
      targetRow.insertBefore(stoppedBar, targetRow.querySelector('.bubble'));
    }
    syncEmptyChatLayout();
    updateKvMeter({ tokens: Math.round(tx.chars() / 4) });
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
    settle();
  }
  tx.checkTop();
  stampRendered();
  if (!page) {
    // Nothing arrived, so the next poll asks again.
    renderedSessionSig = '';
    showToast('Could not load this chat. Trying again soon.', 'warn');
  }
  studioEmit('session:changed', id);

  // Restore Undo Turn checkpoint buttons across session reloads
  if (assistantRows.length > 0) {
    try {
      const cpRes = await apiFetch(`/api/checkpoints/${encodeURIComponent(id)}`);
      if (cpRes.ok && transcript === tx) {
        const cpData = await cpRes.json().catch(() => ({}));
        tx.checkpoints = Array.isArray(cpData) ? cpData : (Array.isArray(cpData.checkpoints) ? cpData.checkpoints : []);
        tx.hold(() => paintUndoButtons(tx));
      }
    } catch {}
  }
}

/* ── Chat UI Components (ReasoningPanel, TIR Pills, Approvals) ──────────── */

let chatPinnedToBottom = true;
let lastChatScrollTop = 0;
let lastProgrammaticScrollTop = -1;
let programmaticScrollUntil = 0;
let scrollPillRaf = 0;
let scrollChatRaf = 0;
let pendingScrollForce = false;

function unpinChatScroll() {
  chatPinnedToBottom = false;
  programmaticScrollUntil = 0;
  lastProgrammaticScrollTop = -1;
}

let cachedChatScrollEl = null;
let cachedScrollLatestPill = null;
function getChatScrollEl() {
  if (!cachedChatScrollEl || !cachedChatScrollEl.isConnected) cachedChatScrollEl = $('#chat-scroll');
  return cachedChatScrollEl;
}
function getScrollLatestPill() {
  if (!cachedScrollLatestPill || !cachedScrollLatestPill.isConnected) cachedScrollLatestPill = $('#scroll-latest-btn');
  return cachedScrollLatestPill;
}

function updateScrollLatestPill() {
  const sc = getChatScrollEl();
  const pill = getScrollLatestPill();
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
  const shouldHide = chatPinnedToBottom || distFromBottom <= 48;
  if (pill.classList.contains('hidden') !== shouldHide) {
    pill.classList.toggle('hidden', shouldHide);
  }
}

function scheduleScrollLatestPill() {
  if (scrollPillRaf) return;
  scrollPillRaf = requestAnimationFrame(() => {
    scrollPillRaf = 0;
    updateScrollLatestPill();
  });
}

function applyScrollChat(force, smooth = false) {
  const sc = getChatScrollEl();
  if (!sc) return;
  if (force || chatPinnedToBottom) {
    chatPinnedToBottom = true;
    const targetTop = Math.max(0, sc.scrollHeight - sc.clientHeight);
    if (smooth && Math.abs(targetTop - sc.scrollTop) > 12 && typeof sc.scrollTo === 'function') {
      sc.scrollTo({ top: targetTop, behavior: 'smooth' });
      programmaticScrollUntil = performance.now() + 420;
    } else if (sc.scrollTop !== targetTop) {
      sc.scrollTop = targetTop;
      programmaticScrollUntil = performance.now() + 80;
    }
    lastChatScrollTop = targetTop;
    lastProgrammaticScrollTop = targetTop;
    const pill = getScrollLatestPill();
    if (pill && !pill.classList.contains('hidden')) pill.classList.add('hidden');
  } else {
    updateScrollLatestPill();
  }
}

function scrollChat(force = false, smooth = false) {
  if (smooth) {
    if (scrollChatRaf) { cancelAnimationFrame(scrollChatRaf); scrollChatRaf = 0; }
    pendingScrollForce = false;
    applyScrollChat(force, true);
    return;
  }
  if (force) pendingScrollForce = true;
  if (scrollChatRaf) return;
  scrollChatRaf = requestAnimationFrame(() => {
    const f = pendingScrollForce;
    scrollChatRaf = 0;
    pendingScrollForce = false;
    applyScrollChat(f, false);
  });
}

/* ── Hairline, Ink Prism & Attachments (see modules/chat-widgets.js) ────── */

function attachRetryButton(foot, promptText) {
  if (!foot || !promptText || foot.querySelector('.retry-btn')) return;
  const retryBtn = document.createElement('button');
  retryBtn.type = 'button';
  retryBtn.className = 'fb-btn retry-btn';
  retryBtn.title = 'Regenerate response';
  retryBtn.innerHTML = '<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true"><path d="M13 8a5 5 0 1 1-1.35-3.4M13 2.5v2.7h-2.7" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg><span>Retry</span>';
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

function buildMessageAttachment(a) {
  if (a.kind === 'image' && a.dataUrl) {
    const img = document.createElement('img');
    img.className = 'msg-att-img';
    img.src = a.dataUrl;
    img.alt = a.name || 'image';
    img.onclick = () => openLightbox?.(a.dataUrl, a.name || 'image');
    return img;
  }
  const chip = document.createElement('span');
  chip.className = 'msg-att-chip';
  chip.textContent = `📎 ${a.name || 'file'}${a.sizeLabel ? ` · ${a.sizeLabel}` : ''}`;
  return chip;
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
      attBox.appendChild(a.node || buildMessageAttachment(a));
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
    if (streamEntry) {
      initStreamEntryTurnUi(streamEntry, !isVisibleSession());
      const view = streamEntry.liveness?.onError?.(detail);
      if (view && streamEntry.liveBar) renderTurnLiveBar(streamEntry.liveBar, view);
      recordStoppedSession(getStreamSessionId(), view);
    } else if (isVisibleSession()) {
      const errRow = addMessage('assistant', '', false);
      const errBar = createTurnLiveBar(null, () => { pollStatus(true); syncOpenSessionFromPoll(); });
      errRow.insertBefore(errBar, errRow.querySelector('.bubble'));
      const lv = window.ModestyTurnLiveness?.createTurnLiveness?.();
      if (lv) renderTurnLiveBar(errBar, lv.onError(detail));
    }
    if (!isVisibleSession() && !isCancelledStream()) {
      showToast(`Background session failed: ${detail}`, 'warn');
    }
    return { sawDone: false, sawError: true };
  }
  if (!res.body) {
    const detail = 'Backend returned an empty response body.';
    if (streamEntry) {
      initStreamEntryTurnUi(streamEntry, !isVisibleSession());
      const view = streamEntry.liveness?.onError?.(detail);
      if (view && streamEntry.liveBar) renderTurnLiveBar(streamEntry.liveBar, view);
      recordStoppedSession(getStreamSessionId(), view);
    } else if (isVisibleSession()) {
      const errRow = addMessage('assistant', '', false);
      const errBar = createTurnLiveBar(null, () => { pollStatus(true); syncOpenSessionFromPoll(); });
      errRow.insertBefore(errBar, errRow.querySelector('.bubble'));
      const lv = window.ModestyTurnLiveness?.createTurnLiveness?.();
      if (lv) renderTurnLiveBar(errBar, lv.onError(detail));
    }
    return { sawDone: false, sawError: true };
  }

  if (streamEntry) {
    initStreamEntryTurnUi(streamEntry, !isVisibleSession());
  }
  // The part of the answer being written. A message read on the way starts a new part below it.
  let row = streamEntry?.row || addMessage('assistant', '', isVisibleSession(), [], { detached: !isVisibleSession() });
  const liveness = streamEntry?.liveness || window.ModestyTurnLiveness?.createTurnLiveness?.() || null;
  let liveBar = streamEntry?.liveBar || row.querySelector('.turn-live-bar');
  if (!liveBar) {
    liveBar = createTurnLiveBar(
      () => stopSessionStream(getStreamSessionId() || streamEntry?.key, true),
      async () => { await pollStatus(true); await syncOpenSessionFromPoll(); }
    );
    row.insertBefore(liveBar, row.querySelector('.bubble'));
  }
  if (streamEntry) {
    streamEntry.row = row;
    streamEntry.liveness = liveness;
    streamEntry.liveBar = liveBar;
  }

  const outMode = window.ModestyOutputMode?.getOutputMode?.() || 'standard';
  const showThinking = outMode === 'technical' ? true : Boolean($('#show-thinking')?.checked);
  let reasoning = createReasoningPanel(showThinking);
  row.insertBefore(reasoning.el, liveBar || row.querySelector('.bubble'));

  let rawMarkdown = '';
  let rawReasoning = '';
  let hopCount = 0;
  let hopMs = 0;
  let subagentCount = 0;
  let turnCheckpoint = null;
  let turnFooter = null;
  let collapsedOnContent = false;
  // Seconds until the answer started. The finished turn keeps this, not the whole turn time.
  let thoughtSec = null;
  let sawDone = false;
  let sawError = false;
  const startedAt = performance.now();
  let partStartedAt = startedAt;
  let partFirstStep = stepList.length;
  const partSec = () => ((performance.now() - partStartedAt) / 1000).toFixed(1);
  // A subagent can end in a later part than it started in. Its chip stays where it is.
  const subagentRows = new Map();
  const subagentRow = (ev) => {
    if (ev.id && !subagentRows.has(ev.id)) subagentRows.set(ev.id, row);
    return subagentRows.get(ev.id) || row;
  };

  const latestReasoningWhisper = () => {
    if (!rawReasoning) return '';
    let end = rawReasoning.length;
    while (end > 0) {
      const nl = rawReasoning.lastIndexOf('\n', end - 1);
      const s = rawReasoning.slice(nl + 1, end).trim();
      if (s) return s.length > 56 ? '…' + s.slice(-56) : s;
      if (nl < 0) break;
      end = nl;
    }
    return '';
  };

  const syncLiveUi = (view) => {
    if (!view) return;
    if (liveBar) renderTurnLiveBar(liveBar, view);
    if (isVisibleSession()) {
      studioEmit('turn:live', view);
      if (view.phase === 'writing') {
        // content_delta switches between writing and coding at each code fence.
        if (document.body.dataset.workMode !== 'coding') setDataIfChanged(document.body, 'workMode', 'writing');
      } else if (view.phase === 'drafting_tool' || view.phase === 'running_tool') setDataIfChanged(document.body, 'workMode', 'coding');
      else if (view.isTerminal) setDataIfChanged(document.body, 'workMode', 'idle');
      else setDataIfChanged(document.body, 'workMode', 'thinking');
      updateSysState();
    }
  };

  if (liveness) {
    syncLiveUi(liveness.getView());
  }

  const tickMs = window.ModestyTurnLiveness?.RENDER_TICK_MS || 250;
  const renderTimer = setInterval(() => {
    if (isCancelledStream()) return;
    if (liveness) {
      syncLiveUi(liveness.tick());
    }
    const sec = partSec();
    const hopStr = hopCount > 0 ? ` · ${hopCount} TIR (${hopMs.toFixed(0)}ms)` : '';
    if (!rawMarkdown) {
      reasoning.setLabel(`Thinking · ${sec}s${hopStr}`, latestReasoningWhisper());
    }
  }, tickMs);

  let lastPaintTs = 0;
  let displayedLen = 0;
  let finalizedMarkdown = false;
  let committedBlockTexts = [];
  let frozenBlockCount = 0;
  let frozenCharOffset = 0;
  let fenceCount = 0;
  let fenceScanPos = 0;
  let hasHtmlOrSvgFence = false;
  let needsHopBreak = false;
  let inkRaf = null;
  let cachedBub = null;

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

  const paintMarkdownFrame = (sourceMd, isStreaming, cooling = false) => {
    if (!sourceMd) return;
    if (!isStreaming) finalizedMarkdown = true;
    const bub = cachedBub || (cachedBub = row.querySelector('.bubble'));
    if (!bub) return;
    if (bub.classList.contains('hidden')) bub.classList.remove('hidden');

    // Standalone raw HTML / raw inline SVG documents need full-doc handling on final paint
    if (!isStreaming && !sourceMd.includes('```') &&
        (/^\s*(?:<!doctype\s+html|<html[\s>])/i.test(sourceMd) || /<svg[\s\S]*?<\/svg>/i.test(sourceMd))) {
      bub.innerHTML = renderMarkdown(sourceMd, false);
      decorateInkTip(bub, cooling);
      if (isVisibleSession()) scrollChat();
      return;
    }

    const { stableWrap, tailWrap } = ensureStreamContainers(bub);
    const scanSlice = frozenCharOffset > 0 ? sourceMd.slice(frozenCharOffset) : sourceMd;
    const { stable, blockNextStarts, tail } = splitStableMarkdownBlocksWithOffsets(scanSlice);
    const totalStable = frozenBlockCount + stable.length;

    // Reconcile committed blocks monotonically from the first divergent index so a
    // mid-stream block merge (e.g. partial list marker) can never duplicate or drop content.
    let divergeIdx = frozenBlockCount;
    while (
      divergeIdx < committedBlockTexts.length &&
      divergeIdx < totalStable &&
      committedBlockTexts[divergeIdx] === stable[divergeIdx - frozenBlockCount]
    ) {
      divergeIdx++;
    }
    while (stableWrap.children.length > divergeIdx) {
      stableWrap.removeChild(stableWrap.lastElementChild);
    }
    committedBlockTexts.length = divergeIdx;
    for (let idx = divergeIdx; idx < totalStable; idx++) {
      const blkText = stable[idx - frozenBlockCount];
      const blockEl = document.createElement('div');
      blockEl.className = 'md-block';
      blockEl.dataset.mdIdx = String(idx);
      blockEl.innerHTML = renderMarkdown(blkText, false);
      stableWrap.appendChild(blockEl);
      committedBlockTexts.push(blkText);
    }
    if (stable.length >= 2) {
      const newlyFrozen = stable.length - 1;
      frozenCharOffset += blockNextStarts[newlyFrozen - 1];
      frozenBlockCount += newlyFrozen;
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
    if (finalizedMarkdown) return;
    if (!isVisibleSession()) {
      // Skip DOM churn while streaming in a background session; re-attach calls flushRender()
      displayedLen = rawMarkdown.length;
      lastPaintTs = 0;
      return;
    }
    const backlog = rawMarkdown.length - displayedLen;
    if (backlog <= 0) {
      lastPaintTs = 0;
      return;
    }
    const dt = lastPaintTs ? Math.min(48, Math.max(4, ts - lastPaintTs)) : 16;
    lastPaintTs = ts;
    // Smooth display-synced reveal: steady gentle flow for trickles, proportional catch-up for bursts
    const stride = Math.max(Math.ceil(dt * 0.16), Math.ceil(backlog * Math.min(1, dt / 60)));
    displayedLen = safeSliceEnd(rawMarkdown, Math.min(rawMarkdown.length, displayedLen + stride));
    paintMarkdownFrame(rawMarkdown.slice(0, displayedLen), true, false);
    if (displayedLen < rawMarkdown.length) {
      inkRaf = requestAnimationFrame(runPaintTick);
    } else {
      lastPaintTs = 0;
    }
  };

  const scheduleMarkdownRender = () => {
    if (finalizedMarkdown || inkRaf) return;
    inkRaf = requestAnimationFrame(runPaintTick);
  };

  const flushMarkdown = (streaming) => {
    if (inkRaf) { cancelAnimationFrame(inkRaf); inkRaf = null; }
    lastPaintTs = 0;
    if (!rawMarkdown) return;
    displayedLen = rawMarkdown.length;
    paintMarkdownFrame(rawMarkdown, streaming, !streaming);
  };
  if (streamEntry) {
    streamEntry.flushRender = () => {
      if (rawMarkdown) flushMarkdown(true);
      if (liveness && liveBar) renderTurnLiveBar(liveBar, liveness.getView());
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

  // A page or picture written in an earlier part of the answer.
  let finishedPage = null;

  /* Paint the text of this part for the last time. Gives the page or picture it holds, if any. */
  const finishPart = (sid, visible) => {
    if (!rawMarkdown) return null;
    flushMarkdown(false);
    const page = extractStreamingHtmlFence(rawMarkdown);
    if (page && visible && !bwToolHtmlActive) {
      window.StudioModules?.BuildWatchPanel?.pushLiveHtml?.({
        session: sid,
        path: page.lang === 'svg' ? 'chat-preview.svg' : 'chat-preview.html',
        html: page.html,
        bytes: page.html.length,
        tool: 'chat',
        streaming: false,
        keepAfterDone: true,
      });
    }
    return page;
  };

  /* The turn has read a message of the user. What it says from here on stands below it. */
  const continueBelow = (text) => {
    const sid = getStreamSessionId();
    const visible = isVisibleSession();
    const added = window.StudioModules?.AddedMessages;
    const userRow = added?.read(sid, text) || addMessage('user', text, false, [], { detached: true });
    if (visible) lastUserPrompt = text;
    if (streamEntry) streamEntry.userText = text;

    const thought = rawReasoning.trim() || hopCount > 0;
    if (thought || rawMarkdown.trim() || stepList.length > partFirstStep) {
      if (thought) reasoning.setComplete(null, hopCount, thoughtSec ?? partSec());
      else reasoning.el.remove();
      finishedPage = finishPart(sid, visible) || finishedPage;
      row = addMessage('assistant', '', false, [], { detached: true });
      const bubble = row.querySelector('.bubble');
      reasoning = createReasoningPanel(showThinking);
      row.insertBefore(reasoning.el, bubble);
      if (liveBar) row.insertBefore(liveBar, bubble);
      if (streamEntry) streamEntry.row = row;
      rawMarkdown = '';
      rawReasoning = '';
      hopCount = 0;
      hopMs = 0;
      collapsedOnContent = false;
      thoughtSec = null;
      partStartedAt = performance.now();
      partFirstStep = stepList.length;
      displayedLen = 0;
      lastPaintTs = 0;
      finalizedMarkdown = false;
      committedBlockTexts = [];
      frozenBlockCount = 0;
      frozenCharOffset = 0;
      fenceCount = 0;
      fenceScanPos = 0;
      hasHtmlOrSvgFence = false;
      needsHopBreak = false;
      cachedBub = null;
    }
    if (!visible) return;
    const chat = $('#chat');
    const next = added?.rows(sid)[0] || null;
    chat.insertBefore(userRow, next);
    chat.insertBefore(row, next);
    scrollChat();
  };

  const dispatchSseFrame = async (frame) => {
    if (isCancelledStream()) return;
    const payload = parseSseDataPayload(frame);
    if (typeof isSseKeepaliveFrame === 'function' && isSseKeepaliveFrame(frame, payload)) {
      if (liveness) {
        syncLiveUi(liveness.onKeepalive());
      }
      return;
    }
    if (payload === null) return;
    let ev;
    try { ev = JSON.parse(payload); } catch { return; }
    const kind = ev.event || ev.type;
    const activeSid = getStreamSessionId();

    if (liveness) {
      syncLiveUi(liveness.onEvent(ev));
    }

    if (kind === 'reasoning_delta') {
      window.ThemeBgEngine?.pulseEnergy?.(0.18);
      if (rawMarkdown.trim()) needsHopBreak = true;
      if (isVisibleSession() && document.body.dataset.workMode !== 'thinking') {
        document.body.dataset.workMode = 'thinking';
      }
      const chunk = ev.text || '';
      if (chunk) {
        rawReasoning += chunk;
        reasoning.append(chunk);
      }
    } else if (kind === 'content_delta') {
      window.ThemeBgEngine?.pulseEnergy?.(0.24);
      const chunk = ev.text || '';
      if (chunk) {
        if (!collapsedOnContent) {
          collapsedOnContent = true;
          const sec = partSec();
          thoughtSec = sec;
          reasoning.setComplete(null, hopCount, sec);
        }
        let normChunk = chunk.includes('\r') ? chunk.replace(/\r\n/g, '\n') : chunk;
        if (needsHopBreak) {
          if (!normChunk.trim()) return;
          const sep = hopParagraphSeparator(rawMarkdown, normChunk, (fenceCount % 2) === 1);
          if (sep) {
            normChunk = sep + normChunk.replace(/^[ \t]+/, '');
          }
          needsHopBreak = false;
        }
        const prevLen = rawMarkdown.length;
        rawMarkdown += normChunk;
        let fIdx = rawMarkdown.indexOf('```', fenceScanPos);
        while (fIdx !== -1) {
          fenceCount++;
          fenceScanPos = fIdx + 3;
          fIdx = rawMarkdown.indexOf('```', fenceScanPos);
        }
        fenceScanPos = Math.max(fenceScanPos, rawMarkdown.length - 2);
        if (!hasHtmlOrSvgFence) {
          const probe = rawMarkdown.slice(Math.max(0, prevLen - 12));
          if (/```(?:html?|svg)/i.test(probe)) hasHtmlOrSvgFence = true;
        }
        if (isVisibleSession()) {
          const nextMode = (fenceCount % 2) === 1 ? 'coding' : 'writing';
          if (document.body.dataset.workMode !== nextMode) {
            document.body.dataset.workMode = nextMode;
          }
        }
        scheduleMarkdownRender();
        if (hasHtmlOrSvgFence && !bwToolHtmlActive && isVisibleSession()) {
          const nowMs = performance.now();
          if (nowMs - bwLastInlinePush >= 260) {
            const fence = extractStreamingHtmlFence(rawMarkdown);
            if (fence) {
              bwLastInlinePush = nowMs;
              bwInlineHtmlActive = true;
              if (!fence.closed) {
                window.StudioModules?.AssetStage?.building?.({ turn: startedAt, lang: fence.lang, html: fence.html });
              }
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
    } else if (kind === 'user_message') {
      continueBelow(ev.text || '');
    } else if (kind === 'tool_call_progress') {
      if (rawMarkdown.trim()) needsHopBreak = true;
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
    } else if (kind === 'tool_call_heartbeat') {
      window.ThemeBgEngine?.pulseEnergy?.(0.12);
    } else if (kind === 'tir_hop') {
      if (rawMarkdown.trim()) needsHopBreak = true;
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
        chip.className = 'tir-chip warn tir-chip-kv';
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
        chip.className = 'tir-chip ok tir-chip-kv';
        chip.textContent = `⤓ KV fold -${saved} tok`;
        act.querySelector('.tir-chips-tray').appendChild(chip);
        act._refreshSummary();
      }
    } else if (kind === 'file_attached') {
      const bar = ensureFileAttachBar(row);
      const filePath = String(ev.path || '');
      if (isVisibleSession()) {
        window.StudioModules?.AssetStage?.fileAttached?.({ turn: startedAt, path: filePath });
      }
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
      if (rawMarkdown.trim()) needsHopBreak = true;
      if (onToolExecuted) {
        onToolExecuted(ev.tool, ev.outcome);
      } else if (liveTirEnabled) {
        const act = ensureTirBar(row);
        act._stats.tools += 1;
        act._recordPlainTool?.(ev.tool);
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
      if (rawMarkdown.trim()) needsHopBreak = true;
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
      if (rawMarkdown.trim()) needsHopBreak = true;
      reasoning.setLabel('Waiting for your clarification…');
      const targetBox = isVisibleSession() ? $('#chat') : (streamEntry?.extraHost || null);
      if (targetBox) {
        const askCard = window.StudioModules?.HarnessErgonomics?.handleAskUser?.(ev, targetBox);
        if (askCard && streamEntry?.extraNodes) {
          streamEntry.extraNodes.push(askCard);
        }
      }
    } else if (kind === 'subagent_start') {
      if (rawMarkdown.trim()) needsHopBreak = true;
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
        subagentRow(ev)
      );
    } else if (kind === 'subagent_progress') {
      if (subagentCount === 0) subagentCount = 1;
      window.StudioModules?.SubagentsPanel?.handleSubagentProgress?.(
        { ...ev, parent_session_id: ev.parent_session_id || activeSid || currentSession },
        subagentRow(ev)
      );
    } else if (kind === 'subagent_done') {
      if (rawMarkdown.trim()) needsHopBreak = true;
      if (subagentCount === 0) subagentCount = 1;
      const stepEntry = stepList.find((s) => s.kind === 'Subagent' && ev.id && s.id === ev.id);
      if (stepEntry) {
        const st = String(ev.status || '').toLowerCase();
        stepEntry.ok = st === 'done' || st === 'ok' || st === 'completed' || st === 'stopped';
        stepEntry.summary = ev.summary || `${st} (${ev.tir_hops || 0} hops)`;
      }
      window.StudioModules?.SubagentsPanel?.handleSubagentDone?.(
        { ...ev, parent_session_id: ev.parent_session_id || activeSid || currentSession },
        subagentRow(ev)
      );
    } else if (kind === 'checkpoint_created') {
      turnCheckpoint = ev;
      if (turnFooter) {
        window.StudioModules?.HarnessErgonomics?.attachUndoCheckpointButton?.(turnFooter, turnCheckpoint, activeSid || currentSession);
      }
    } else if (kind === 'error') {
      sawError = true;
      if (liveness) {
        recordStoppedSession(activeSid, liveness.getView());
      }
      rawMarkdown += `\n\n> **Error:** ${ev.message || 'unknown'}`;
      flushMarkdown(false);
    } else if (kind === 'done') {
      sawDone = true;
      const trace = ev.trace || {};
      const resolvedSid = trace.session_id || activeSid;
      clearStoppedSession(resolvedSid);
      noteTurnEnded(resolvedSid);
      if (trace.session_id) {
        streamSessionId = trace.session_id;
        if (streamEntry) {
          const prevKey = streamEntry.key;
          streamEntry.sessionId = trace.session_id;
          if (prevKey && prevKey !== trace.session_id && activeSessionStreams.get(prevKey) === streamEntry) {
            activeSessionStreams.delete(prevKey);
            streamEntry.key = trace.session_id;
            activeSessionStreams.set(trace.session_id, streamEntry);
          }
        }
        if (streamEpoch === sessionEpoch && !currentSession) {
          currentSession = trace.session_id;
        }
      }
      const visibleAtDone = isVisibleSession();
      const totalSec = ((performance.now() - startedAt) / 1000).toFixed(1);
      if (!rawReasoning.trim() && hopCount === 0 && subagentCount === 0) {
        reasoning.el.remove();
      } else {
        reasoning.setComplete(null, hopCount, thoughtSec ?? partSec());
      }
      const lastPage = finishPart(resolvedSid || currentSession, visibleAtDone);
      if (visibleAtDone) {
        // The finished page or picture, or a file attached this turn, goes on the stage.
        const doneFence = lastPage || finishedPage;
        window.StudioModules?.AssetStage?.turnDone?.({
          turn: startedAt,
          session: resolvedSid || currentSession,
          fence: doneFence && doneFence.closed ? doneFence : null,
        });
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
        const trPrompt = Number(trace.prompt_tokens || 0);
        const trComp = Number(trace.completion_tokens || 0);
        const trCtx = Number(trace.context_tokens || 0) || (trPrompt + trComp);
        const trCached = Number(trace.cached_prompt_tokens || 0);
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
      const tokS = Number(trace.decode_tok_s || 0);
      const trPromptForKv = Number(trace.prompt_tokens || 0);
      const trCachedForKv = Number(trace.cached_prompt_tokens || 0);
      const kvHitPct = trPromptForKv > 0 ? (trCachedForKv / trPromptForKv) * 100 : null;
      const stepCount = Number(trace.tir_hops?.length || 0) + Number(trace.client_tool_calls || 0);
      foot._footerStats = { stepCount, tokPerSec: tokS, elapsedSec: totalSec, kvHitPct };
      const om = window.ModestyOutputMode;
      const fmtFoot = om?.formatTurnFooter
        ? om.formatTurnFooter(foot._footerStats, om.getOutputMode?.())
        : { metaText: `${stepCount} step${stepCount === 1 ? '' : 's'} · ${tokS.toFixed(0)} tok/s · ${totalSec}s`, showFeedback: true, showUndo: true };
      const meta = document.createElement('span');
      meta.className = 'meta-txt';
      meta.textContent = fmtFoot.metaText;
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
      const THUMB_UP_SVG = '<svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true"><path d="M5.5 7.2V13.5M5.5 7.2L8.4 2.8a1.1 1.1 0 0 1 2 .75L9.8 6.5h3.1a1.3 1.3 0 0 1 1.28 1.54l-.75 4.2a1.4 1.4 0 0 1-1.38 1.26H3.3A1.3 1.3 0 0 1 2 12.2V8.5a1.3 1.3 0 0 1 1.3-1.3h2.2z" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/></svg>';
      const THUMB_DOWN_SVG = '<svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true"><path d="M10.5 8.8V2.5M10.5 8.8L7.6 13.2a1.1 1.1 0 0 1-2-.75l.6-2.95H3.1a1.3 1.3 0 0 1-1.28-1.54l.75-4.2A1.4 1.4 0 0 1 3.95 2.5h8.75A1.3 1.3 0 0 1 14 3.8v3.7a1.3 1.3 0 0 1-1.3 1.3h-2.2z" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/></svg>';
      const LOCK_SVG = '<svg viewBox="0 0 16 16" width="11" height="11" aria-hidden="true"><rect x="3.5" y="7.5" width="9" height="6.2" rx="1.4" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M5.5 7.5V5.5a2.5 2.5 0 0 1 5 0v2" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/></svg>';
      const up = document.createElement('button');
      up.type = 'button';
      up.className = 'fb-btn' + (rsiLocked ? ' btn-locked' : ' fb-icon-btn') + (fmtFoot.showFeedback ? '' : ' hidden');
      up.dataset.fb = 'good';
      up.title = rsiLocked ? lockReason : 'Good response';
      up.setAttribute('aria-label', rsiLocked ? lockReason : 'Good response');
      up.innerHTML = rsiLocked ? LOCK_SVG + THUMB_UP_SVG : THUMB_UP_SVG;
      const down = document.createElement('button');
      down.type = 'button';
      down.className = 'fb-btn' + (rsiLocked ? ' btn-locked' : ' fb-icon-btn') + (fmtFoot.showFeedback ? '' : ' hidden');
      down.dataset.fb = 'bad';
      down.title = rsiLocked ? lockReason : 'Needs improvement';
      down.setAttribute('aria-label', rsiLocked ? lockReason : 'Needs improvement');
      down.innerHTML = rsiLocked ? LOCK_SVG + THUMB_DOWN_SVG : THUMB_DOWN_SVG;
      const fbSessionId = resolvedSid || currentSession;
      const sendFb = async (fb, btn, otherBtn) => {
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
          btn.classList.add(fb === 'good' ? 'fb-active-good' : 'fb-active-bad');
          otherBtn.classList.remove('fb-active-good', 'fb-active-bad');
          loadRsi();
        } catch (err) {
          showToast(`Feedback failed: ${err.message}`, 'warn');
        }
      };
      up.onclick = () => sendFb('good', up, down);
      down.onclick = () => sendFb('bad', down, up);
      foot.appendChild(up);
      foot.appendChild(down);

      const cp = turnCheckpoint || trace.checkpoint || null;
      if (cp) {
        const undoBtn = window.StudioModules?.HarnessErgonomics?.attachUndoCheckpointButton?.(foot, cp, fbSessionId);
        if (undoBtn && !fmtFoot.showUndo) {
          undoBtn.classList.add('hidden');
        }
      }

      row.appendChild(foot);
      if (liveBar) {
        liveBar.classList.add('hidden');
        liveBar.remove();
      }

      if (ev.trace) {
        studioEmit('turn:completed', ev.trace);
      }
      if (visibleAtDone && splitState.open && (splitState.tab === 'steps' || splitState.tab === 'inside')) {
        renderSplitCanvas();
      }
      const doneJobs = [refreshSessions(), pollStatus(true)];
      if (document.body.dataset.activeView === 'rsi') doneJobs.push(loadRsi());
      await Promise.all(doneJobs);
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
    clearInterval(renderTimer);
    if (inkRaf) { cancelAnimationFrame(inkRaf); inkRaf = null; }
    if (isCancelledStream()) {
      if (liveness) {
        const view = liveness.onAbort();
        if (liveBar) renderTurnLiveBar(liveBar, view);
        recordStoppedSession(getStreamSessionId(), view);
      }
    } else {
      if (rawMarkdown && (!finalizedMarkdown || displayedLen < rawMarkdown.length)) {
        flushMarkdown(false);
      }
      const totalSec = ((performance.now() - startedAt) / 1000).toFixed(1);
      if (!rawReasoning.trim() && hopCount === 0 && subagentCount === 0 && reasoning.el.parentNode) {
        reasoning.el.remove();
      } else if (reasoning.el.classList.contains('thinking')) {
        reasoning.setComplete(null, hopCount, totalSec);
      }
      if (!sawDone && !sawError && liveness) {
        const view = liveness.onEofWithoutDone();
        if (liveBar) renderTurnLiveBar(liveBar, view);
        recordStoppedSession(getStreamSessionId(), view);
      }
    }
  }
  return { sawDone, sawError };
}

function makeApprovalCard(ap, container, ownerSessionId = null) {
  const card = document.createElement('div');
  card.className = 'approval-card';
  dropOlderQuestion(container, card, ap);
  const h = document.createElement('h4');
  const bodySlot = document.createElement('div');
  bodySlot.className = 'approval-body';
  const rawDetailsText = ap.summary || JSON.stringify(ap.request, null, 2);

  const renderApprovalBody = (mode) => {
    if (ap.delete) {
      h.textContent = ap.delete.title;
      bodySlot.replaceChildren(...deleteCardBody(ap).childNodes);
      return;
    }
    const om = window.ModestyOutputMode;
    const fmt = om?.formatApprovalPrompt
      ? om.formatApprovalPrompt(ap, mode || om.getOutputMode?.())
      : {
          heading: `Approval required · ${(ap.risk || 'medium').toUpperCase()} · ${ap.request?.kind || 'effect'}`,
          summary: rawDetailsText,
          showRawDetailsCollapsed: false,
        };
    h.textContent = fmt.heading;
    bodySlot.innerHTML = '';
    if (fmt.showRawDetailsCollapsed) {
      const p = document.createElement('p');
      p.className = 'approval-plain-summary';
      p.textContent = fmt.summary;
      bodySlot.appendChild(p);
      const det = document.createElement('details');
      det.className = 'approval-raw-details';
      const sum = document.createElement('summary');
      sum.textContent = 'Show details';
      const pre = document.createElement('pre');
      pre.textContent = rawDetailsText;
      det.appendChild(sum);
      det.appendChild(pre);
      bodySlot.appendChild(det);
    } else {
      const pre = document.createElement('pre');
      pre.textContent = fmt.summary;
      bodySlot.appendChild(pre);
    }
  };
  renderApprovalBody();
  card._refreshMode = renderApprovalBody;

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
  if (ap.delete) {
    ok.className = 'btn-deny';
    ok.textContent = 'Delete';
    no.className = 'btn-ghost';
    no.textContent = 'Keep';
  }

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
    const kept = 'Kept. Nothing was deleted.';
    if (ap.delete) actions.textContent = approve ? 'Deleting…' : kept;
    else actions.textContent = approve ? 'Executing & continuing…' : 'Denied: notifying model…';
    clearStoppedSession(streamSessionId);
    const streamEpoch = sessionEpoch;
    const isTargetVisible = streamSessionId ? currentSession === streamSessionId : streamEpoch === sessionEpoch;
    const myAbort = new AbortController();
    const streamKey = streamSessionId || `__pending_${++pendingStreamSeq}`;
    const streamEntry = {
      key: streamKey,
      sessionId: streamSessionId,
      abort: myAbort,
      row: null,
      liveBar: null,
      liveness: null,
      userRow: null,
      userText: '',
      baseMessageCount: 0,
      extraNodes: [],
      extraHost: document.createElement('div'),
      steps: [],
      flushRender: null,
    };
    initStreamEntryTurnUi(streamEntry, !isTargetVisible);
    activeSessionStreams.set(streamKey, streamEntry);
    endedTurns.started(streamKey);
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
          if (ap.delete) {
            if (!approve) actions.textContent = kept;
            else actions.textContent = outcome.status === 'ok' ? '✓ Done.' : `⚠ That did not work: ${clipped}`;
            return;
          }
          actions.textContent = (approve ? `✓ Approved (${tool}: ${outcome.status})` : `✗ Denied (${tool})`)
            + (clipped ? ` : ${clipped}` : '');
        },
        { streamEpoch, streamSessionId, streamEntry }
      );
    } catch (err) {
      streamFailed = true;
      let view = null;
      if (err.name === 'AbortError') {
        view = streamEntry.liveness?.onAbort?.();
      } else if (err.name === 'StreamStallError') {
        view = streamEntry.liveness?.onEofWithoutDone?.();
      } else {
        view = streamEntry.liveness?.onError?.(err.message);
        actions.textContent = `⚠ Error continuing turn: ${err.message}`;
      }
      if (view && streamEntry.liveBar) renderTurnLiveBar(streamEntry.liveBar, view);
      recordStoppedSession(streamEntry.sessionId || streamSessionId, view);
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
  // A delete is asked every time, whatever "Auto" says.
  if (!ap.delete) actions.appendChild(okAuto);
  actions.appendChild(no);
  card.appendChild(h);
  card.appendChild(bodySlot);
  card.appendChild(actions);
  container.appendChild(card);
  if (container === $('#chat')) {
    scrollChat();
  }
  return card;
}

let lastSentAt = -Infinity;

/* A second click on the button that just sent a message must not stop the work. */
function onSendButton() {
  if (!busy || !composerIsEmpty()) send();
  else if (performance.now() - lastSentAt > 600) stopSessionStream(currentSession, true);
}

function attachmentPayload(atts) {
  return {
    images: atts.filter((a) => a.kind === 'image').map((a) => a.dataUrl),
    files: atts.filter((a) => a.kind === 'file').map((a) => ({ name: a.name, mime: a.mime, data: a.dataUrl })),
  };
}

/* Hand a message to the turn that runs in this chat. False when it has just ended, so that the
   message needs a turn of its own. */
async function joinRunningTurn(sid, text, atts) {
  const added = window.StudioModules.AddedMessages;
  const row = added.show(sid, text, addMessage('user', text, true, atts));
  const { went, error } = await added.send(apiFetch, sid, { message: text, ...attachmentPayload(atts) });
  if (went === 'turn') return true;
  if (!added.withdraw(sid, row)) return true;
  if (went === 'answer') {
    if (currentSession === sid) window.StudioModules?.HarnessErgonomics?.answeredInChat?.($('#chat'), text);
    return true;
  }
  if (went === 'none' && (await streamEnded(sid))) return false;
  putBackInComposer(sid, text, atts);
  showToast(`Not sent: ${error || 'The last turn is still ending. Send it again in a moment.'}`, 'warn');
  return true;
}

async function streamEnded(sid) {
  for (let i = 0; i < 60 && getSessionStream(sid); i++) await new Promise((r) => setTimeout(r, 50));
  return !getSessionStream(sid);
}

/* In another chat the arrow keys still bring the text back. */
function putBackInComposer(sid, text, atts) {
  const input = $('#msg');
  if (currentSession !== sid || !input) return;
  input.value = [text, input.value].filter((t) => t.trim()).join('\n\n');
  pendingAttachments = atts.concat(pendingAttachments);
  renderAttachTray();
  input.dispatchEvent(new Event('input', { bubbles: true }));
}

async function send() {
  const input = $('#msg');
  const text = input.value.trim();
  const atts = pendingAttachments.slice();
  if (!text && atts.length === 0) return;
  lastSentAt = performance.now();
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

  const joining = busy ? currentSession : null;
  if (joining && (await joinRunningTurn(joining, text, atts))) return;

  const sendStartEpoch = sessionEpoch;
  let streamSessionId = joining || currentSession;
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
  // Stored messages before this one, to tell later whether the gateway has stored it.
  const baseMessageCount = Math.max(
    cachedSessions.find((x) => x.id === streamSessionId)?.message_count || 0,
    transcript && transcript.sid === streamSessionId ? transcript.total() : 0,
  );
  const userRow = addMessage('user', text, true, atts, { detached: !stillOnTarget });
  if (text && stillOnTarget) lastUserPrompt = text;

  clearStoppedSession(streamSessionId);
  const myAbort = new AbortController();
  const streamKey = streamSessionId || `__pending_${++pendingStreamSeq}`;
  const streamEntry = {
    key: streamKey,
    sessionId: streamSessionId,
    abort: myAbort,
    row: null,
    liveBar: null,
    liveness: null,
    userRow,
    userText: text,
    baseMessageCount,
    extraNodes: [],
    extraHost: document.createElement('div'),
    steps: [],
    flushRender: null,
  };
  initStreamEntryTurnUi(streamEntry, !stillOnTarget);
  lastTurnSteps = streamEntry.steps;
  activeSessionStreams.set(streamKey, streamEntry);
  endedTurns.started(streamKey);
  syncCurrentSessionStreamUi();
  triggerHairlineSweep();
  refreshSessions();

  let streamResult = null;
  let streamFailed = false;
  try {
    const chatPayload = {
      session_id: streamSessionId,
      message: text,
      model: activeModel,
      thinking_level: activeThinkingLevel,
      output_mode: window.ModestyOutputMode?.getBackendOutputMode?.() || 'standard',
      scope: window.StudioModules?.ScopeFrame?.getActive?.()?.name || 'code',
      ...attachmentPayload(atts),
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
    let view = null;
    if (err.name === 'AbortError') {
      view = streamEntry.liveness?.onAbort?.();
    } else if (err.name === 'StreamStallError') {
      view = streamEntry.liveness?.onEofWithoutDone?.();
    } else {
      view = streamEntry.liveness?.onError?.(err.message);
      if (!isStillVisible) {
        showToast(`Background session connection error: ${err.message}`, 'warn');
      }
    }
    if (view && streamEntry.liveBar) {
      renderTurnLiveBar(streamEntry.liveBar, view);
    }
    recordStoppedSession(streamEntry.sessionId || streamSessionId, view);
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
    applyProGateway: async ({ gatewayUrl, gatewayToken, displayName }) => {
      if (!PRO_HOSTED_ACTIVE) LOCAL_API_DEFAULT = API;
      API = String(gatewayUrl || API).replace(/\/+$/, '');
      API_TOKEN = String(gatewayToken || '');
      PRO_HOSTED_ACTIVE = true;
      PRO_DISPLAY_NAME = String(displayName || 'Modesty Pro');
      await pollStatus(true);
    },
    clearProGateway: async () => {
      PRO_HOSTED_ACTIVE = false;
      PRO_DISPLAY_NAME = '';
      API = LOCAL_API_DEFAULT || 'http://127.0.0.1:8790';
      API_TOKEN = '';
      await pollStatus(true);
    },
    isBackendSessionActive: (id) => Boolean(id && backendActiveSessions.has(id)),
    noteTurnStarted: (id) => endedTurns.started(id),
    noteTurnEnded,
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
    onAskAnswered: ({ sessionId }) => {
      const entry = getSessionStream(sessionId || currentSession);
      if (entry?.liveness) {
        const view = entry.liveness.onUserResponded();
        if (entry.liveBar) renderTurnLiveBar(entry.liveBar, view);
        if (!entry.sessionId || entry.sessionId === currentSession) {
          updateSysState();
        }
      }
    },
    applyTheme,
    prefillComposer: (text) => {
      switchView('chat');
      const ta = $('#msg');
      if (!ta) return;
      ta.value = String(text || '');
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      ta.focus();
      ta.setSelectionRange(ta.value.length, ta.value.length);
    },
    on: studioOn,
    emit: studioEmit,
  };
  window.StudioHost = studioHost;

  window.StudioModules?.ScopeFrame?.init?.(studioHost);
  window.StudioModules?.Omnibox?.init?.(studioHost);
  window.StudioModules?.HarnessErgonomics?.init?.(studioHost);
  window.StudioModules?.SubagentsPanel?.init?.(studioHost);
  window.StudioModules?.PaperMouse?.init?.(studioHost);
  window.StudioModules?.BuildWatchPanel?.init?.(studioHost);
  initSplitInspectorResizer();
  window.StudioModules?.JobsPanel?.init?.(studioHost);
  window.StudioModules?.PeersPanel?.init?.(studioHost);
  window.StudioModules?.SitesPanel?.init?.(studioHost);
  window.StudioModules?.SplitChat?.init?.(studioHost);
  window.StudioModules?.UpdatesPanel?.init?.(studioHost);
  window.StudioModules?.OnboardingGuide?.init?.(studioHost);
  window.StudioModules?.SetupWizard?.init?.(studioHost);
  window.StudioModules?.WelcomeExperience?.init?.(studioHost);
  window.StudioModules?.VoiceSight?.init?.(studioHost);
  window.StudioModules?.People?.init?.(studioHost);
  window.StudioModules?.SideStrip?.init?.(studioHost);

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
  chatScrollEl?.addEventListener('scroll', scheduleScrollLatestPill, { passive: true });
  chatScrollEl?.addEventListener('wheel', (e) => {
    if (e.deltaY < 0) {
      unpinChatScroll();
      scheduleScrollLatestPill();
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
  $('#scroll-latest-btn')?.addEventListener('click', () => scrollChat(true, true));

  const ta = $('#msg');
  $('#composer-card')?.addEventListener('mousedown', (e) => {
    if (e.target === ta) return;
    if (e.target.closest('button, a, input, select, textarea, label, [role="button"], .composer-popover')) return;
    e.preventDefault();
    ta?.focus();
  });
  let taResizeRaf = 0;
  let lastTaHeight = '';
  const syncTextareaHeight = () => {
    taResizeRaf = 0;
    const val = ta.value;
    if (!val) {
      if (lastTaHeight !== '') {
        ta.style.height = '';
        lastTaHeight = '';
      }
      return;
    }
    if (lastTaHeight === '' && val.length < 48 && !val.includes('\n')) {
      return;
    }
    ta.style.height = 'auto';
    const nextH = `${Math.min(ta.scrollHeight, 180)}px`;
    ta.style.height = nextH;
    lastTaHeight = nextH;
  };
  ta.addEventListener('input', () => {
    if (!taResizeRaf) taResizeRaf = requestAnimationFrame(syncTextareaHeight);
    syncSendButton();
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
  $('#send').onclick = onSendButton;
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
    || document.querySelector('.nocturne-modal-backdrop:not(.hidden), .welcome-stage-backdrop:not(.hidden)')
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

  // Theme selection (dots + settings cards). Until someone picks one, the shell says which look
  // this install starts with: sage on a new one, rack on one that was there before.
  const savedTheme = localStorage.getItem('modesty_theme') || desktopCfg?.startTheme || 'rack';
  applyTheme(savedTheme);
  window.ThemeStudio?.reapplyActive?.();
  $$('[data-pick-theme]').forEach((el) => {
    el.onclick = () => {
      const t = el.dataset.pickTheme;
      applyTheme(t);
      localStorage.setItem('modesty_theme', t);
      window.ThemeStudio?.reapplyActive?.();
    };
  });

  // Electron GlassOS Desktop Window Translucency toggle (reuse awaited desktopCfg)
  const glassCheckbox = $('#set-glass-window');
  const glassRelaunchBtn = $('#relaunch-glass-btn');
  const glassRow = $('#glass-window-row');
  const cfgUiScale = Number(desktopCfg?.uiScale) || 1;
  if (window.modestyDesktop?.getConfig && desktopCfg) {
    if (desktopCfg.glassWindow) document.body.classList.add('glass-window');
    // The slider only does something while this window is actually translucent.
    const glassOpacity = $('[data-postfx-slider="glassOpacity"]');
    if (glassOpacity) glassOpacity.disabled = !desktopCfg.glassWindow;
    $('#glass-opacity-hint')?.classList.toggle('hidden', Boolean(desktopCfg.glassWindow));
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
  const buttonStyleSelect = $('#set-button-style');
  if (buttonStyleSelect) {
    buttonStyleSelect.value = localStorage.getItem('modesty_button_style') === 'gloss' ? 'gloss' : 'flat';
    buttonStyleSelect.onchange = () => {
      localStorage.setItem('modesty_button_style', buttonStyleSelect.value);
      applyButtonStyle(buttonStyleSelect.value);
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

  // Output Mode (plain / standard / technical) synchronization
  const syncOutputModeUi = (mode, plainReplyStyle) => {
    const om = window.ModestyOutputMode;
    const m = mode || om?.getOutputMode?.() || 'standard';
    const prs = plainReplyStyle !== undefined ? Boolean(plainReplyStyle) : (om?.getPlainReplyStyle?.() ?? true);
    document.body.dataset.outputMode = m;
    document.documentElement.dataset.outputMode = m;
    $$('#m01-output-mode-seg [data-m01-output-mode]').forEach((btn) => {
      const active = btn.dataset.m01OutputMode === m;
      btn.classList.toggle('is-active', active);
      btn.setAttribute('aria-checked', active ? 'true' : 'false');
    });
    const m01Plain = $('#m01-plain-reply-style');
    if (m01Plain) m01Plain.checked = prs;
    const setModeSel = $('#set-output-mode');
    if (setModeSel) setModeSel.value = m;
    const setPlainReply = $('#set-plain-reply-style');
    if (setPlainReply) setPlainReply.checked = prs;
  };

  $('#set-output-mode')?.addEventListener('change', (e) => {
    window.ModestyOutputMode?.setOutputMode?.(e.target.value);
  });
  $('#set-plain-reply-style')?.addEventListener('change', (e) => {
    window.ModestyOutputMode?.setPlainReplyStyle?.(e.target.checked);
  });
  studioOn('outputMode:changed', (payload) => {
    const m = payload?.mode || window.ModestyOutputMode?.getOutputMode?.() || 'standard';
    syncOutputModeUi(m, payload?.plainReplyStyle);
    for (const entry of activeSessionStreams.values()) {
      if (entry.liveness && entry.liveBar) {
        renderTurnLiveBar(entry.liveBar, entry.liveness.getView());
      }
    }
    $$('#chat .tir-activity').forEach((act) => act._refreshSummary?.());
    $$('#chat .msg-footer').forEach((foot) => formatFooterElement(foot, m));
    $$('#chat .approval-card').forEach((card) => card._refreshMode?.(m));
    $$('#chat .ask-user-card:not(.resolved) [data-ask-badge-label]').forEach((el) => {
      el.textContent = m === 'plain' ? 'Question' : 'Clarification';
    });
  });
  syncOutputModeUi();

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
    window.StudioModules?.PaperMouse?.toggleCompanion?.();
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
    if (!defaultSystemPrompt) return;
    $('#set-system-prompt').value = defaultSystemPrompt;
    window.SettingsShell?.markDirty('settings');
  };
  $('#set-save-policy').onclick = savePolicySettings;
  $('#set-open-data').onclick = () => window.modestyDesktop?.openPath?.('~/.modesty');
  $('#set-open-repo').onclick = () => window.modestyDesktop?.openPath?.('~/modesty');

  $('#tg-save').onclick = () => saveTelegram(true);
  $('#tg-stop').onclick = () => saveTelegram(false);
  $('#dc-save').onclick = () => saveDiscord(true);
  $('#dc-stop').onclick = () => saveDiscord(false);
  $('#sms-save').onclick = saveSms;

  await Promise.all([pollStatus(true), loadModels(true), refreshSessions()]);
  await openMainChat();
  // Defer non-chat settings/telemetry requests off the critical boot path so
  // interactive chat and window.__modestyReady settle immediately.
  setTimeout(() => {
    if (!document.hidden) loadGateways();
  }, 450);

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
