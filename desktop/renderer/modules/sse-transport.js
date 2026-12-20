// SSE stream transport, stall watchdog, studio event bus, toasts & compact approval DOM.
// Loaded before app.js in index.html; runtime helpers (apiFetch, buildHeaders, $, escHtml)
// resolve lazily at call time from the shared renderer window scope.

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

