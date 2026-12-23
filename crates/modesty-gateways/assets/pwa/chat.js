let lastRenderedSessionId = null;
let lastRenderedMsgCount = null;
let externalSyncInFlight = false;
async function pollStatus(syncCountOnly = false) {
  try {
    const qs = currentSession ? ('?session_id=' + encodeURIComponent(currentSession)) : '';
    const r = await apiFetch('/api/status' + qs);
    if (!r.ok) return;
    const d = await r.json();
    const b = d.basalt || {};
    activeModel = d.active_model || b.model || activeModel;
    activeThink = d.thinking_level || activeThink;
    activeScope = d.active_scope || activeScope || 'default';
    $('#basalt-pill').innerHTML = '<span class="dot"></span><span class="pill-txt">' + esc(activeModel) + '</span>';
    const tp = $('#think-pill');
    tp.textContent = activeThink + (d.auto_approve ? ' · auto' : '');
    tp.classList.toggle('auto-on', Boolean(d.auto_approve));
    const used = b.vram_used_mib != null ? (b.vram_used_mib / 1024).toFixed(1) : '?';
    const tot = b.vram_total_mib != null ? (b.vram_total_mib / 1024).toFixed(0) : '?';
    $('#vram-pill').textContent = `${used}/${tot}G`;
    $('#temp-pill').textContent = (b.temp_c != null ? Math.round(b.temp_c) : '?') + '°C';
    const n = d.pending_approvals || 0;
    const badge = $('#badge');
    badge.style.display = n ? 'inline' : 'none'; badge.textContent = n;
    $$('#sheet-think .seg-btn').forEach(btn => btn.classList.toggle('active', btn.dataset.think === activeThink));
    $$('#sheet-scope .seg-btn').forEach(btn => btn.classList.toggle('active', btn.dataset.scope === activeScope));
    $('#sheet-auto').checked = Boolean(d.auto_approve);
    if (currentSession && typeof d.session_message_count === 'number') {
      if (syncCountOnly || lastRenderedSessionId !== currentSession || lastRenderedMsgCount === null) {
        lastRenderedSessionId = currentSession;
        lastRenderedMsgCount = d.session_message_count;
      } else if (!activeAbort && !externalSyncInFlight && d.session_message_count !== lastRenderedMsgCount) {
        externalSyncInFlight = true;
        try { await selectSession(currentSession, true); } finally { externalSyncInFlight = false; }
      }
    }
  } catch(e) {}
}
setInterval(() => { if (!document.hidden && !authPromptOpen) pollStatus(false); }, 3500); pollStatus(true);

async function loadSessions() {
  const r = await apiFetch('/api/sessions');
  if (!r.ok) return;
  const list = await r.json();
  const el = $('#sessions'); el.innerHTML = '';
  for (const s of list) {
    const row = document.createElement('div');
    row.className = 'session' + (s.id === currentSession ? ' active' : '');
    const title = document.createElement('span');
    title.className = 'session-title';
    title.textContent = s.title || s.id;
    title.onclick = () => selectSession(s.id);
    const ren = document.createElement('button');
    ren.type = 'button'; ren.className = 'sess-act'; ren.title = 'Rename'; ren.textContent = '✎';
    ren.onclick = async e => {
      e.stopPropagation();
      const next = prompt('Rename session:', s.title || '');
      if (!next || !next.trim()) return;
      await apiFetch('/api/sessions/' + encodeURIComponent(s.id), {
        method:'PATCH', headers:{'Content-Type':'application/json'},
        body: JSON.stringify({ title: next.trim() })
      });
      loadSessions();
    };
    const del = document.createElement('button');
    del.type = 'button'; del.className = 'sess-act del'; del.title = 'Delete'; del.textContent = '×';
    del.onclick = async e => {
      e.stopPropagation();
      if (!confirm('Delete "' + (s.title || s.id) + '"?')) return;
      await apiFetch('/api/sessions/' + encodeURIComponent(s.id), { method:'DELETE' });
      if (currentSession === s.id) { currentSession = null; $('#chat-inner').innerHTML = ''; renderTodos([]); showEmpty(); }
      loadSessions();
    };
    row.appendChild(title); row.appendChild(ren); row.appendChild(del);
    el.appendChild(row);
  }
}
async function loadRsi() {
  try {
    const r = await apiFetch('/api/rsi');
    if (!r.ok) return;
    const d = await r.json();
    $('#rsi').textContent = `${d.total_turns || 0} turns · ${d.total_tir_hops || 0} TIR · ${(d.median_decode_tok_s || 0).toFixed(0)} t/s`;
  } catch(e) { $('#rsi').textContent = 'RSI: n/a'; }
}
async function refresh() { await loadSessions(); await loadRsi(); }
$('#new-session').onclick = async () => {
  const r = await apiFetch('/api/sessions', {method:'POST'});
  if (!r.ok) return;
  const d = await r.json();
  currentSession = d.id; $('#chat-inner').innerHTML = ''; renderTodos([]); showEmpty(); toggleSidebar(false); await refresh();
};

function attachReasoningBox(msgDiv, labelText, fullReasoning) {
  if (!fullReasoning || !fullReasoning.trim()) return;
  const box = document.createElement('div');
  box.className = 'reason-box';
  box.innerHTML = `<button type="button" class="reason-toggle"><span class="r-dot"></span><span class="r-lbl">${esc(labelText)}</span><span class="r-chev">▸</span></button><div class="reason-body"></div>`;
  box.querySelector('.reason-body').textContent = fullReasoning;
  box.querySelector('.reason-toggle').onclick = () => box.classList.toggle('open');
  msgDiv.insertBefore(box, msgDiv.querySelector('.body'));
}

let selectSessionEpoch = 0;

async function selectSession(id, silent = false) {
  const myEpoch = ++selectSessionEpoch;
  currentSession = id; if (!silent) toggleSidebar(false); await refresh();
  if (myEpoch !== selectSessionEpoch) return;
  refreshGoalPlan(false);
  const r = await apiFetch('/api/sessions/' + encodeURIComponent(id) + '/messages');
  if (!r.ok || myEpoch !== selectSessionEpoch) return;
  const msgs = await r.json();
  if (myEpoch !== selectSessionEpoch) return;
  lastRenderedSessionId = id;
  lastRenderedMsgCount = Array.isArray(msgs) ? msgs.length : 0;
  try {
    const tr = await apiFetch('/api/todos/' + encodeURIComponent(id));
    if (tr.ok && myEpoch === selectSessionEpoch) { const td = await tr.json(); renderTodos(td.items || []); }
  } catch (e) {}
  if (myEpoch !== selectSessionEpoch) return;
  const inner = $('#chat-inner'); inner.innerHTML = '';
  const attachedOk = new Set();
  for (const m of msgs) {
    const c = extractMsgContent(m.content).text;
    if (m.role === 'tool' && m.name === 'file_attach' && m.tool_call_id && c.startsWith('attached')) attachedOk.add(m.tool_call_id);
  }
  for (const m of msgs) {
    if (m.role === 'system' || m.role === 'tool') continue;
    const parsed = extractMsgContent(m.content);
    const body = parsed.text.trim();
    const reasoning = (m.reasoning_content || '').trim();
    const imgs = [];
    const seenImgs = new Set();
    for (const u of [...(Array.isArray(m.images) ? m.images : []), ...parsed.images]) {
      if (u && !seenImgs.has(u)) { seenImgs.add(u); imgs.push(u); }
    }
    const hasAttach = m.role === 'assistant' && Array.isArray(m.tool_calls) && m.tool_calls.some(tc => ((tc.function && tc.function.name) || tc.name) === 'file_attach' && attachedOk.has(tc.id));
    if (m.role === 'assistant' && !body && !reasoning && !hasAttach && !imgs.length) continue;
    const atts = imgs.map((url, idx) => ({ kind: 'image', name: 'image-' + (idx + 1), dataUrl: url }));
    const div = addMessage(m.role, parsed.text, m.role === 'user', false, atts);
    if (m.role === 'assistant' && Array.isArray(m.tool_calls)) {
      for (const tc of m.tool_calls) {
        const nm = (tc.function && tc.function.name) || tc.name;
        if (nm !== 'file_attach' || !attachedOk.has(tc.id)) continue;
        let a = {};
        try { a = JSON.parse((tc.function && tc.function.arguments) || tc.arguments || '{}'); } catch(e) {}
        if (a.path) addFileAttach(div, { path: a.path, label: a.label || null, name: String(a.path).split('/').pop(), size: 0 });
      }
    }
    if (m.role === 'assistant' && Array.isArray(m.tir_hops)) {
      for (const hop of m.tir_hops) addTirPill(div, hop);
    }
    if (m.role === 'assistant' && reasoning) {
      attachReasoningBox(div, `Thought (${reasoning.length} chars · tap to view)`, reasoning);
    }
  }
  showEmpty();
  scrollChat(true);
}

function openImgModal(src) {
  const safe = safeImageSrc(src);
  if (!safe) return;
  $('#img-modal-src').src = safe;
  $('#img-modal').classList.add('show');
}

function addMessage(role, content, isUser, animate, attachments) {
  const inner = $('#chat-inner');
  inner.querySelector('.empty-hint')?.remove();
  const div = document.createElement('div');
  div.className = 'msg ' + (isUser ? 'user' : 'assistant') + (animate ? ' entering' : '');
  const meta = document.createElement('div'); meta.className = 'meta';
  div.appendChild(meta);
  if (attachments && attachments.length) {
    const attBox = document.createElement('div'); attBox.className = 'msg-attachments';
    for (const a of attachments) {
      const safeImg = a.kind === 'image' ? safeImageSrc(a.dataUrl) : null;
      if (safeImg) {
        const img = document.createElement('img'); img.className = 'msg-att-img'; img.src = safeImg; img.alt = a.name || 'image';
        img.onclick = () => openImgModal(safeImg);
        attBox.appendChild(img);
      } else {
        const chip = document.createElement('span'); chip.className = 'msg-att-chip';
        chip.textContent = '📎 ' + (a.name || 'file') + (a.sizeLabel ? ' · ' + a.sizeLabel : '');
        attBox.appendChild(chip);
      }
    }
    div.appendChild(attBox);
  }
  const body = document.createElement('div'); body.className = 'body';
  if (isUser) body.textContent = content;
  else { body.innerHTML = renderMd(content); wireCodeCopies(body); wireHtmlCards(body); }
  div.appendChild(body);
  inner.appendChild(div);
  scrollChat(animate || isUser);
  if (animate) setTimeout(() => div.classList.remove('entering'), 600);
  return div;
}
function addTirPill(parent, ev) {
  const meta = parent.querySelector('.meta');
  if (!meta) return;
  const msNum = ev.latency_ms != null ? Number(ev.latency_ms) : 0;
  const batchId = ev.batch_id ? String(ev.batch_id).trim() : '';
  if (batchId) {
    let det = meta.querySelector('details.tir-batch-pill[data-batch-id="' + CSS.escape(batchId) + '"]');
    if (!det) {
      det = document.createElement('details');
      det.className = 'tir-batch-pill';
      det.dataset.batchId = batchId;
      det._b = { count: 0, parallel: 0, serialized: 0, err: 0, maxMs: 0, wallMs: null };
      const sum = document.createElement('summary');
      sum.className = 'tir-pill';
      sum.style.cursor = 'pointer';
      const list = document.createElement('div');
      list.className = 'tir-batch-list';
      list.style.cssText = 'display:flex;flex-direction:column;gap:2px;margin-top:4px;font-size:.72rem;opacity:.9';
      det.appendChild(sum);
      det.appendChild(list);
      meta.appendChild(det);
    }
    det._b.count += 1;
    if (msNum > det._b.maxMs) det._b.maxMs = msNum;
    if (ev.ok === false) det._b.err += 1;
    if (ev.execution_mode === 'parallel') det._b.parallel += 1;
    else if (ev.execution_mode === 'serialized') det._b.serialized += 1;
    if (ev.batch_wall_ms != null && Number.isFinite(Number(ev.batch_wall_ms))) det._b.wallMs = Number(ev.batch_wall_ms);
    const item = document.createElement('div');
    const mark = ev.ok === false ? '✗ ' : '✓ ';
    const mode = ev.execution_mode ? ' [' + ev.execution_mode + ']' : '';
    const sumTxt = ev.summary ? ' — ' + ev.summary : '';
    item.textContent = mark + (ev.tool || 'tool') + mode + ' ' + msNum.toFixed(1) + 'ms' + sumTxt;
    det.querySelector('.tir-batch-list').appendChild(item);
    const dispMs = det._b.wallMs != null ? det._b.wallMs : det._b.maxMs;
    const parts = [det._b.count + ' calls'];
    if (det._b.parallel) parts.push(det._b.parallel + ' par');
    if (det._b.serialized) parts.push(det._b.serialized + ' ser');
    if (det._b.err) parts.push(det._b.err + ' err');
    det.querySelector('summary').textContent = '⚡ batch (' + parts.join(' · ') + ') ' + dispMs.toFixed(1) + 'ms';
    return;
  }
  const p = document.createElement('span'); p.className = 'tir-pill';
  const ms = ev.latency_ms != null ? ' ' + msNum.toFixed(0) + 'ms' : '';
  p.textContent = '⚡ ' + (ev.tool || 'tool') + ms; p.title = ev.summary || '';
  meta.appendChild(p);
}
function upsertSubagentBadge(parent, ev, isDone) {
  const meta = parent.querySelector('.meta');
  if (!meta) return;
  const key = String(ev.id || ev.role || 'subagent');
  let pill = meta.querySelector('.badge.subagent[data-sid="' + CSS.escape(key) + '"]');
  if (!pill) {
    pill = document.createElement('span');
    pill.className = 'badge subagent';
    pill.dataset.sid = key;
    meta.appendChild(pill);
  }
  const role = ev.role || ev.persona || 'specialist';
  if (isDone) {
    const sec = ev.elapsed_ms != null ? (Number(ev.elapsed_ms) / 1000).toFixed(1) + 's' : '';
    const hops = ev.tir_hops ? (', ' + ev.tir_hops + ' TIR') : '';
    pill.textContent = '🤖 ' + role + ' · ' + (ev.status || 'done') + (sec ? ' (' + sec + hops + ')' : '');
    pill.title = ev.summary || '';
  } else {
    pill.textContent = '🤖 ' + role + ' · running…';
    pill.title = ev.prompt_preview || '';
  }
}
function addFileAttach(parent, ev) {
  const a = document.createElement('a');
  a.className = 'file-chip';
  a.href = API_PREFIX + '/api/file?path=' + encodeURIComponent(ev.path || '');
  a.target = '_blank';
  a.rel = 'noopener';
  const label = ev.label || ev.name || 'file';
  const size = ev.size != null ? ' · ' + fmtSize(ev.size) : '';
  a.textContent = '📎 ' + label + size;
  a.title = ev.path || '';
  parent.querySelector('.meta').appendChild(a);
  const fname = (ev.name || '').toLowerCase();
  const isHtml = /\.html?$/i.test(fname);
  if (isHtml) {
    a.href = encodeRawPath(ev.path || '');
  }
  const buildNode = () => {
    if (isHtml) {
      const fr = document.createElement('iframe');
      fr.className = 'html-frame';
      fr.setAttribute('sandbox', 'allow-scripts');
      fr.src = a.href;
      return fr;
    }
    if (/\.(png|jpe?g|gif|webp|svg|bmp|avif)$/i.test(fname)) {
      const img = document.createElement('img');
      img.className = 'attach-img';
      img.src = a.href;
      img.alt = ev.name || 'image';
      img.onclick = () => openImgModal(a.href);
      return img;
    }
    if (/\.(mp4|webm|mov|m4v)$/i.test(fname)) {
      const v = document.createElement('video');
      v.className = 'attach-video';
      v.controls = true;
      v.playsInline = true;
      v.preload = 'metadata';
      v.src = a.href;
      return v;
    }
    if (/\.(mp3|wav|m4a|ogg|flac)$/i.test(fname)) {
      const au = document.createElement('audio');
      au.className = 'attach-audio';
      au.controls = true;
      au.preload = 'metadata';
      au.src = a.href;
      return au;
    }
    return null;
  };
  let wrap = null;
  const closePreview = () => { if (wrap) { wrap.remove(); wrap = null; } };
  const openPreview = () => {
    if (wrap) return;
    const node = buildNode();
    if (!node) return;
    wrap = document.createElement('div');
    wrap.className = 'attach-preview';
    const x = document.createElement('button');
    x.type = 'button';
    x.className = 'attach-close';
    x.textContent = '✕';
    x.title = 'Close preview';
    x.setAttribute('aria-label', 'Close preview');
    x.onclick = (e) => { e.preventDefault(); e.stopPropagation(); closePreview(); haptic(8); };
    wrap.appendChild(node);
    wrap.appendChild(x);
    parent.appendChild(wrap);
  };
  if (isHtml || /\.(png|jpe?g|gif|webp|svg|bmp|avif|mp4|webm|mov|m4v|mp3|wav|m4a|ogg|flac)$/i.test(fname)) {
    a.addEventListener('click', (e) => {
      e.preventDefault();
      if (wrap) closePreview(); else openPreview();
      haptic(8);
    });
    openPreview();
  }
}
function addBadge(parent, kind, text) {
  const b = document.createElement('span');
  b.className = 'badge ' + (kind === 'rollback' ? 'rollback' : 'fold'); b.textContent = text;
  parent.querySelector('.meta').appendChild(b);
}
function addAskUserCard(ev) {
  const inner = $('#chat-inner');
  const card = document.createElement('div'); card.className = 'ask-card';
  const title = document.createElement('strong'); title.textContent = 'Clarification requested';
  const q = document.createElement('div'); q.style.marginTop = '4px'; q.textContent = ev.question || 'Please clarify:';
  card.appendChild(title); card.appendChild(q);
  const selected = new Set();
  const opts = Array.isArray(ev.options) ? ev.options : [];
  const multi = Boolean(ev.multi_select);
  const submitAnswer = async (ansText) => {
    const selArr = Array.from(selected);
    const answer = (ansText || '').trim() || selArr.join(', ');
    if (!answer && !selArr.length) return;
    card.querySelectorAll('button, input').forEach(el => { el.disabled = true; });
    haptic(10);
    try {
      const r = await apiFetch('/api/ask/' + encodeURIComponent(ev.id), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ answer, selected: selArr })
      });
      if (r.ok) {
        card.textContent = '✓ Answered: ' + answer;
      } else {
        card.textContent = '✗ Could not submit answer (HTTP ' + r.status + ')';
      }
    } catch (e) {
      card.textContent = '✗ Error submitting answer: ' + (e.message || e);
    }
  };
  if (opts.length) {
    const optRow = document.createElement('div'); optRow.className = 'row';
    for (const opt of opts) {
      const b = document.createElement('button');
      b.type = 'button'; b.className = 'ask-opt'; b.textContent = String(opt);
      b.onclick = () => {
        if (multi) {
          if (selected.has(opt)) { selected.delete(opt); b.classList.remove('selected'); }
          else { selected.add(opt); b.classList.add('selected'); }
          haptic(8);
        } else {
          selected.clear(); selected.add(opt);
          submitAnswer(opt);
        }
      };
      optRow.appendChild(b);
    }
    card.appendChild(optRow);
  }
  const inputRow = document.createElement('div'); inputRow.className = 'row';
  const inp = document.createElement('input');
  inp.type = 'text'; inp.className = 'ask-input';
  inp.placeholder = opts.length ? 'Or type a custom answer…' : 'Type your answer…';
  const sub = document.createElement('button');
  sub.type = 'button'; sub.className = 'ask-submit'; sub.textContent = 'Send';
  sub.onclick = () => submitAnswer(inp.value);
  inp.addEventListener('keydown', e => { if (e.key === 'Enter') { e.preventDefault(); submitAnswer(inp.value); } });
  inputRow.appendChild(inp); inputRow.appendChild(sub);
  card.appendChild(inputRow);
  inner.appendChild(card); scrollChat(true);
}

/* WHATWG SSE (§9.2.6) Stream Consumer */
async function consumeSseStream(res, onEvent) {
  const MAX_SSE_BUF = 4 * 1024 * 1024;
  const reader = res.body.getReader();
  const dec = new TextDecoder();
  let buf = '';
  let dataLines = [];
  let firstChunk = true;

  const dispatch = () => {
    if (!dataLines.length) return;
    const payload = dataLines.join('\n');
    dataLines = [];
    let ev;
    try { ev = JSON.parse(payload); } catch (e) { return; }
    onEvent(ev);
  };

  const drainLines = (eof) => {
    let start = 0;
    while (start < buf.length) {
      let nl = -1;
      for (let i = start; i < buf.length; i++) {
        const c = buf.charCodeAt(i);
        if (c === 10 || c === 13) { nl = i; break; }
      }
      if (nl === -1) break;
      const ch = buf.charCodeAt(nl);
      if (ch === 13 && nl + 1 === buf.length && !eof) break;
      const line = buf.slice(start, nl);
      start = (ch === 13 && nl + 1 < buf.length && buf.charCodeAt(nl + 1) === 10) ? nl + 2 : nl + 1;
      if (line === '') {
        dispatch();
      } else if (line.charCodeAt(0) === 58) {
        // SSE comment line
      } else {
        const colon = line.indexOf(':');
        const field = colon === -1 ? line : line.slice(0, colon);
        let val = colon === -1 ? '' : line.slice(colon + 1);
        if (val.startsWith(' ')) val = val.slice(1);
        if (field === 'data') dataLines.push(val);
      }
    }
    if (start > 0) buf = buf.slice(start);
    if (buf.length > MAX_SSE_BUF) {
      buf = '';
      dataLines = [];
      throw new Error('SSE buffer limit exceeded');
    }
  };

  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    let chunk = dec.decode(value, { stream: true });
    if (firstChunk) {
      firstChunk = false;
      if (chunk.startsWith('\uFEFF')) chunk = chunk.slice(1);
    }
    buf += chunk;
    drainLines(false);
  }
  const tail = dec.decode();
  if (tail) buf += tail;
  drainLines(true);
  if (buf.length) {
    const line = buf;
    buf = '';
    if (line.charCodeAt(0) !== 58) {
      const colon = line.indexOf(':');
      const field = colon === -1 ? line : line.slice(0, colon);
      let val = colon === -1 ? '' : line.slice(colon + 1);
      if (val.startsWith(' ')) val = val.slice(1);
      if (field === 'data') dataLines.push(val);
    }
  }
  if (dataLines.length) dispatch();
}

function addApproval(ap) {
  const inner = $('#chat-inner');
  const card = document.createElement('div'); card.className = 'approval';
  const title = document.createElement('strong'); title.textContent = 'Approval required · ' + (ap.risk || 'medium');
  const desc = document.createElement('div'); desc.style.marginTop = '4px';
  desc.textContent = ap.summary || (ap.request && ap.request.kind) || 'effect';
  card.appendChild(title); card.appendChild(desc);
  const row = document.createElement('div'); row.className = 'row';
  const ok = document.createElement('button'); ok.className = 'approve'; ok.textContent = 'Approve';
  const no = document.createElement('button'); no.className = 'deny'; no.textContent = 'Deny';
  const decide = async (approve) => {
    if (isBusy) return;
    unlockTtsAudio();
    ok.disabled = no.disabled = true; haptic(12);
    card.textContent = (approve ? '✓ Approved — resuming turn…' : '✗ Denied — resuming turn…');
    const contDiv = addMessage('assistant', '', false, false);
    const body = contDiv.querySelector('.body');
    contDiv.classList.add('thinking');
    body.innerHTML = '<span class="think-orb"></span><span class="think-whisper">continuing…</span>';
    let rawText = '', rawReason = '', hopCount = 0, reasonAttached = false, turnCp = null, finalTrace = null;
    let contRaf = null;
    const scheduleContPaint = () => {
      if (contRaf) return;
      contRaf = requestAnimationFrame(() => {
        contRaf = null;
        livePaint = true;
        body.innerHTML = renderMd(rawText);
        wireCodeCopies(body); wireHtmlCards(body);
        scrollChat(false);
      });
    };
    const startedAt = performance.now();
    const foldReason = () => {
      if (reasonAttached || !rawReason.trim()) return;
      reasonAttached = true;
      const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
      attachReasoningBox(contDiv, `Thought ${sec}s${hopCount ? ' · ' + hopCount + ' TIR' : ''} · tap to view`, rawReason);
    };
    activeAbort = new AbortController();
    setBusyUi(true);
    try {
      const r = await apiFetch('/api/approvals/' + encodeURIComponent(ap.id) + '/decide-stream', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        signal: activeAbort.signal,
        body: JSON.stringify({ approve })
      });
      if (!r.ok || !r.body) {
        contDiv.classList.remove('thinking');
        body.textContent = '[Error] HTTP ' + r.status;
        return;
      }
      let contNeedsHopBreak = false;
      await consumeSseStream(r, ev => {
        const kind = ev.event || ev.type;
        if (kind === 'content_delta') {
          if (contDiv.classList.contains('thinking')) { contDiv.classList.remove('thinking'); foldReason(); }
          let chunk = String(ev.text || '').replace(/\r\n/g, '\n');
          if (contNeedsHopBreak) {
            if (!chunk.trim()) return;
            if (!/\n[ \t]*\n[ \t]*$/.test(rawText) && !/^[ \t]*\n[ \t]*\n/.test(chunk)) {
              const sep = (/\n[ \t]*$/.test(rawText) || /^[ \t]*\n/.test(chunk)) ? '\n' : '\n\n';
              chunk = sep + chunk.replace(/^[ \t]+/, '');
            }
            contNeedsHopBreak = false;
          }
          rawText += chunk;
          scheduleContPaint();
        } else if (kind === 'reasoning_delta') {
          if (rawText.trim()) contNeedsHopBreak = true;
          rawReason += ev.text || '';
        } else if (kind === 'tir_hop') {
          if (rawText.trim()) contNeedsHopBreak = true;
          hopCount++; addTirPill(contDiv, ev);
        } else if (kind === 'tool_call_pending' && ev.approval) {
          if (rawText.trim()) contNeedsHopBreak = true;
          addApproval(ev.approval); pollStatus();
        } else if (kind === 'ask_user') {
          if (rawText.trim()) contNeedsHopBreak = true;
          addAskUserCard(ev);
        } else if (kind === 'todo_updated') {
          renderTodos(ev.items);
        } else if (kind === 'subagent_start') {
          if (rawText.trim()) contNeedsHopBreak = true;
          upsertSubagentBadge(contDiv, ev, false);
        } else if (kind === 'subagent_done') {
          if (rawText.trim()) contNeedsHopBreak = true;
          upsertSubagentBadge(contDiv, ev, true);
        } else if (kind === 'checkpoint_created') {
          turnCp = ev;
        } else if (kind === 'file_attached') {
          addFileAttach(contDiv, ev);
        } else if (kind === 'tool_executed' && ev.outcome) {
          if (rawText.trim()) contNeedsHopBreak = true;
          addBadge(contDiv, 'fold', (ev.outcome.ok ? '✓ ' : '✗ ') + ev.tool);
        } else if (kind === 'error') {
          contDiv.classList.remove('thinking');
          rawText += (rawText ? '\n\n' : '') + '> **Error:** ' + (ev.message || 'unknown');
          livePaint = false; body.innerHTML = renderMd(rawText);
        } else if (kind === 'done') {
          contDiv.classList.remove('thinking'); foldReason();
          finalTrace = ev.trace || null;
          if (ev.trace && ev.trace.session_id) currentSession = ev.trace.session_id;
        }
      });
      contDiv.classList.remove('thinking'); foldReason();
      if (rawText) {
        livePaint = false;
        body.innerHTML = renderMd(rawText);
        wireCodeCopies(body); wireHtmlCards(body);
        const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
        const tokS = finalTrace && finalTrace.decode_tok_s ? `${Number(finalTrace.decode_tok_s).toFixed(0)} t/s · ` : '';
        addFeedback(contDiv, currentSession, rawText, `${tokS}${sec}s`, turnCp);
      } else {
        contDiv.remove();
      }
    } catch (e) {
      contDiv.classList.remove('thinking');
      body.textContent = '[Error] ' + (e.message || e);
    } finally {
      if (contRaf) { cancelAnimationFrame(contRaf); contRaf = null; }
      livePaint = false;
      activeAbort = null;
      setBusyUi(false);
    }
    refresh(); pollStatus(true);
  };
  ok.onclick = () => decide(true); no.onclick = () => decide(false);
  row.appendChild(ok); row.appendChild(no); card.appendChild(row);
  inner.appendChild(card); scrollChat(true);
}

function addFeedback(parent, sessionId, rawReply, statsTxt, checkpointEv) {
  const row = document.createElement('div'); row.className = 'feedback';
  const cp = document.createElement('button'); cp.textContent = 'Copy';
  cp.onclick = () => {
    copyTextSafe(rawReply || '', () => {
      haptic(8); cp.textContent = 'Copied ✓';
      setTimeout(() => { cp.textContent = 'Copy'; }, 1200);
    });
  };
  const spk = document.createElement('button'); spk.className = 'speak-btn fb-icon-btn'; spk.title = 'Speak reply'; spk.setAttribute('aria-label', 'Speak reply');
  spk.innerHTML = '<svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.5 6.2h2.4l3.3-2.7v9L4.9 9.8H2.5a.8.8 0 0 1-.8-.8V7a.8.8 0 0 1 .8-.8z"/><path d="M10.8 5.5a3.5 3.5 0 0 1 0 5M12.6 3.8a6 6 0 0 1 0 8.4"/></svg>';
  spk.onclick = () => speakText(rawReply || '', spk);
  const up = document.createElement('button'); up.className = 'fb-icon-btn'; up.title = 'Good response'; up.setAttribute('aria-label', 'Good response');
  up.innerHTML = '<svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M5.5 7.2V13.5M5.5 7.2L8.4 2.8a1.1 1.1 0 0 1 2 .75L9.8 6.5h3.1a1.3 1.3 0 0 1 1.28 1.54l-.75 4.2a1.4 1.4 0 0 1-1.38 1.26H3.3A1.3 1.3 0 0 1 2 12.2V8.5a1.3 1.3 0 0 1 1.3-1.3h2.2z"/></svg>';
  const down = document.createElement('button'); down.className = 'fb-icon-btn'; down.title = 'Needs improvement'; down.setAttribute('aria-label', 'Needs improvement');
  down.innerHTML = '<svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M10.5 8.8V2.5M10.5 8.8L7.6 13.2a1.1 1.1 0 0 1-2-.75l.6-2.95H3.1a1.3 1.3 0 0 1-1.28-1.54l.75-4.2A1.4 1.4 0 0 1 3.95 2.5h8.75A1.3 1.3 0 0 1 14 3.8v3.7a1.3 1.3 0 0 1-1.3 1.3h-2.2z"/></svg>';
  up.onclick = () => { sendFeedback(sessionId, 'good'); up.classList.add('fb-active-good'); down.classList.remove('fb-active-bad'); haptic(8); };
  down.onclick = () => { sendFeedback(sessionId, 'bad'); down.classList.add('fb-active-bad'); up.classList.remove('fb-active-good'); haptic(8); };
  row.appendChild(cp); row.appendChild(spk); row.appendChild(up); row.appendChild(down);
  if (checkpointEv && checkpointEv.turn_id) {
    const undo = document.createElement('button');
    undo.className = 'undo-btn';
    undo.textContent = '↩ Undo Turn';
    undo.title = checkpointEv.label || 'Restore checkpoint before this turn';
    undo.onclick = async () => {
      if (!confirm('Revert workspace files to the checkpoint before this turn?')) return;
      undo.disabled = true; haptic(12);
      const sid = checkpointEv.session_id || sessionId || currentSession || '';
      try {
        const r = await apiFetch('/api/checkpoints/' + encodeURIComponent(sid) + '/' + encodeURIComponent(checkpointEv.turn_id) + '/restore', { method: 'POST' });
        const d = await r.json().catch(() => ({}));
        if (r.ok && d.ok !== false) {
          undo.textContent = '↩ Reverted ✓';
        } else {
          undo.disabled = false;
          alert('Revert failed: ' + (d.error || ('HTTP ' + r.status)));
        }
      } catch (e) {
        undo.disabled = false;
        alert('Revert error: ' + (e.message || e));
      }
    };
    row.appendChild(undo);
  }
  if (statsTxt) {
    const st = document.createElement('span'); st.className = 'meta-stats'; st.textContent = statsTxt;
    row.appendChild(st);
  }
  parent.appendChild(row);
  if (autoSpeak && rawReply) speakText(rawReply, spk);
}
async function sendFeedback(sessionId, fb) {
  if (!sessionId) return;
  await apiFetch('/api/rsi/feedback', {method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({session_id: sessionId, feedback: fb})});
  loadRsi();
}

/* Attachments */
let pendingAttachments = [];
function fmtSize(n) {
  if (n < 1024) return n + ' B';
  if (n < 1048576) return (n / 1024).toFixed(1) + ' KB';
  return (n / 1048576).toFixed(1) + ' MB';
}
function readAsDataUrl(file) {
  return new Promise((resolve, reject) => {
    const r = new FileReader(); r.onload = () => resolve(String(r.result || '')); r.onerror = () => reject(r.error); r.readAsDataURL(file);
  });
}
async function compressImageIfLarge(file, dataUrl) {
  if (file.size <= 1200000 || file.type === 'image/gif') return { dataUrl, mime: file.type || 'image/png' };
  try {
    const img = await new Promise((resolve, reject) => { const el = new Image(); el.onload = () => resolve(el); el.onerror = reject; el.src = dataUrl; });
    const scale = Math.min(1, 1600 / Math.max(img.width, img.height));
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, Math.round(img.width * scale));
    canvas.height = Math.max(1, Math.round(img.height * scale));
    canvas.getContext('2d').drawImage(img, 0, 0, canvas.width, canvas.height);
    return { dataUrl: canvas.toDataURL('image/jpeg', 0.86), mime: 'image/jpeg' };
  } catch (e) { return { dataUrl, mime: file.type || 'image/png' }; }
}
function renderAttachTray() {
  const tray = $('#attach-tray'); tray.innerHTML = '';
  tray.classList.toggle('show', pendingAttachments.length > 0);
  pendingAttachments.forEach((a, idx) => {
    const rm = () => { pendingAttachments.splice(idx, 1); renderAttachTray(); };
    if (a.kind === 'image') {
      const box = document.createElement('div'); box.className = 'att-thumb';
      const img = document.createElement('img'); img.src = a.dataUrl; img.alt = a.name; img.onclick = () => openImgModal(a.dataUrl);
      const x = document.createElement('button'); x.className = 'att-x'; x.type = 'button'; x.textContent = '×'; x.onclick = rm;
      box.appendChild(img); box.appendChild(x); tray.appendChild(box);
    } else {
      const chip = document.createElement('div'); chip.className = 'att-file';
      chip.innerHTML = `<span>📎</span><span class="att-name">${esc(a.name)}</span><span class="att-size">${esc(a.sizeLabel)}</span>`;
      const x = document.createElement('button'); x.className = 'att-x'; x.type = 'button'; x.textContent = '×'; x.onclick = rm;
      chip.appendChild(x); tray.appendChild(chip);
    }
  });
}
async function ingestFiles(fileList) {
  let totalBytes = pendingAttachments.reduce((s, a) => s + (a.rawSize || 0), 0);
  const MAX_TOTAL_BYTES = 100 * 1024 * 1024;
  for (const file of Array.from(fileList || [])) {
    if (pendingAttachments.length >= 8) break;
    if (file.size > MAX_TOTAL_BYTES || totalBytes + file.size > MAX_TOTAL_BYTES) {
      alert(file.name + ' exceeds the 100 MB total attachment limit.');
      continue;
    }
    try {
      const rawUrl = await readAsDataUrl(file);
      const isImg = (file.type || '').startsWith('image/') || /\.(png|jpe?g|webp|gif|bmp)$/i.test(file.name);
      if (isImg) {
        const { dataUrl, mime } = await compressImageIfLarge(file, rawUrl);
        pendingAttachments.push({ kind: 'image', name: file.name || 'photo.jpg', mime, dataUrl, rawSize: file.size, sizeLabel: fmtSize(file.size) });
      } else {
        pendingAttachments.push({ kind: 'file', name: file.name || 'file.bin', mime: file.type || 'application/octet-stream', dataUrl: rawUrl, rawSize: file.size, sizeLabel: fmtSize(file.size) });
      }
      totalBytes += file.size;
    } catch (e) {}
  }
  renderAttachTray();
}

function setBusyUi(flag) {
  isBusy = flag;
  document.body.classList.toggle('busy', flag);
  document.body.dataset.sysState = flag ? 'busy' : 'idle';
  document.body.dataset.workMode = flag ? 'coding' : 'idle';
  const btn = $('#send');
  btn.classList.toggle('streaming', flag);
  btn.textContent = flag ? '■' : '↑';
  btn.title = flag ? 'Stop generation' : 'Send';
}

function autoGrowInput() {
  const ta = $('#msg');
  if (!ta) return;
  ta.style.height = 'auto';
  ta.style.height = Math.min(ta.scrollHeight, 132) + 'px';
}

async function send() {
  unlockTtsAudio();
  if (isBusy) {
    if (currentSession) {
      apiFetch('/api/sessions/' + encodeURIComponent(currentSession) + '/cancel', { method: 'POST' }).catch(() => {});
    }
    if (activeAbort) { haptic(12); activeAbort.abort(); }
    return;
  }
  const input = $('#msg'); const text = input.value.trim();
  const atts = pendingAttachments.slice();
  if (!text && atts.length === 0) return;
  input.value = '';
  autoGrowInput();
  pendingAttachments = [];
  renderAttachTray();
  stopVoicePlayback();
  haptic(10);
  fireHairline('sweep', 500);
  activeAbort = new AbortController();
  setBusyUi(true);
  addMessage('user', text, true, true, atts);

  const payloadImages = atts.filter(a => a.kind === 'image').map(a => a.dataUrl);
  const payloadFiles = atts.filter(a => a.kind === 'file').map(a => ({ name: a.name, mime: a.mime, data: a.dataUrl }));

  const assistantDiv = addMessage('assistant', '', false, false);
  const body = assistantDiv.querySelector('.body');
  assistantDiv.classList.add('thinking');
  body.innerHTML = '<span class="think-orb"></span><span class="think-whisper">thinking…</span>';
  scrollChat(true);

  const startedAt = performance.now();
  let rawText = '', rawReason = '', hopCount = 0, reasonAttached = false, finalTrace = null, turnCheckpoint = null;
  let revealedPos = 0, revealVel = 60, lastTs = performance.now(), lastLen = 0, raf = null;
  let streamDone = false, onDoneReveal = null;
  let sawDone = false, sawError = false;

  const updateWhisper = () => {
    if (!assistantDiv.classList.contains('thinking')) return;
    const lines = rawReason.split('\n');
    let tail = 'thinking…';
    for (let i = lines.length - 1; i >= 0; i--) {
      const s = lines[i].trim();
      if (s) { tail = s.length > 52 ? '…' + s.slice(-52) : s; break; }
    }
    const w = body.querySelector('.think-whisper');
    if (w) w.textContent = tail;
  };

  const foldReasoning = () => {
    if (reasonAttached || !rawReason.trim()) return;
    reasonAttached = true;
    const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
    const hopTxt = hopCount > 0 ? ` · ${hopCount} TIR` : '';
    attachReasoningBox(assistantDiv, `Thought ${sec}s${hopTxt} · tap to view`, rawReason);
  };

  const paintFrame = (live, cooling) => {
    const slice = live ? rawText.slice(0, Math.min(rawText.length, Math.floor(revealedPos))) : rawText;
    if (!slice) return;
    livePaint = live;
    body.innerHTML = renderMd(slice);
    wireCodeCopies(body); wireHtmlCards(body);
    decorateInkTip(body, cooling);
    scrollChat(false);
  };

  const stepInk = (ts) => {
    raf = null;
    const dt = Math.min(0.05, Math.max(0.008, (ts - lastTs) / 1000));
    lastTs = ts;
    const total = rawText.length;
    if (revealedPos < total) {
      const backlog = total - revealedPos;
      const target = Math.max(58, backlog * (streamDone ? 18 : 11.5));
      revealVel += (target - revealVel) * (1 - Math.exp(-dt * 14));
      revealedPos = Math.min(total, revealedPos + Math.max(1, revealVel * dt));
      const cur = Math.floor(revealedPos);
      if (cur !== lastLen) { lastLen = cur; paintFrame(true, false); }
      if (revealedPos < total) { raf = requestAnimationFrame(stepInk); return; }
    }
    if (streamDone && onDoneReveal) { const cb = onDoneReveal; onDoneReveal = null; cb(); }
  };

  const scheduleInk = () => { if (!raf) { lastTs = performance.now(); raf = requestAnimationFrame(stepInk); } };
  const clearThinking = () => assistantDiv.classList.remove('thinking');

  let needsHopBreak = false;
  const handleEvent = (ev) => {
    const kind = ev.event || ev.type;
    if (kind === 'content_delta') {
      if (assistantDiv.classList.contains('thinking')) { clearThinking(); foldReasoning(); body.innerHTML = ''; }
      let chunk = String(ev.text || '').replace(/\r\n/g, '\n');
      if (needsHopBreak) {
        if (!chunk.trim()) return;
        if (!/\n[ \t]*\n[ \t]*$/.test(rawText) && !/^[ \t]*\n[ \t]*\n/.test(chunk)) {
          const sep = (/\n[ \t]*$/.test(rawText) || /^[ \t]*\n/.test(chunk)) ? '\n' : '\n\n';
          chunk = sep + chunk.replace(/^[ \t]+/, '');
        }
        needsHopBreak = false;
      }
      rawText += chunk;
      scheduleInk();
    } else if (kind === 'reasoning_delta') {
      if (rawText.trim()) needsHopBreak = true;
      rawReason += ev.text || '';
      if (!rawText) updateWhisper();
    } else if (kind === 'tir_hop') {
      if (rawText.trim()) needsHopBreak = true;
      hopCount++; addTirPill(assistantDiv, ev);
    } else if (kind === 'kv_rollback') {
      addBadge(assistantDiv, 'rollback', '↩ KV -' + (ev.tokens_reclaimed || 0) + 't');
    } else if (kind === 'kv_fold') {
      addBadge(assistantDiv, 'fold', '⤓ fold -' + (ev.tokens_saved || 0) + 't');
    } else if (kind === 'tool_call_pending' && ev.approval) {
      if (rawText.trim()) needsHopBreak = true;
      addApproval(ev.approval); pollStatus();
    } else if (kind === 'ask_user') {
      if (rawText.trim()) needsHopBreak = true;
      addAskUserCard(ev);
    } else if (kind === 'todo_updated') {
      renderTodos(ev.items);
    } else if (kind === 'subagent_start') {
      if (rawText.trim()) needsHopBreak = true;
      upsertSubagentBadge(assistantDiv, ev, false);
    } else if (kind === 'subagent_progress') {
      upsertSubagentBadge(assistantDiv, ev, false);
    } else if (kind === 'subagent_done') {
      if (rawText.trim()) needsHopBreak = true;
      upsertSubagentBadge(assistantDiv, ev, true);
    } else if (kind === 'checkpoint_created') {
      turnCheckpoint = ev;
    } else if (kind === 'file_attached') {
      addFileAttach(assistantDiv, ev);
    } else if (kind === 'tool_executed' && ev.outcome) {
      if (rawText.trim()) needsHopBreak = true;
      addBadge(assistantDiv, 'fold', (ev.outcome.ok ? '✓ ' : '✗ ') + ev.tool);
    } else if (kind === 'error') {
      sawError = true;
      clearThinking(); foldReasoning();
      rawText += (rawText ? '\n\n' : '') + '> **Error:** ' + (ev.message || 'unknown');
      revealedPos = rawText.length; lastLen = rawText.length; paintFrame(false, false);
    } else if (kind === 'done') {
      clearThinking(); foldReasoning();
      sawDone = true;
      finalTrace = ev.trace || null;
      if (ev.trace && ev.trace.session_id) currentSession = ev.trace.session_id;
      refreshGoalPlan(false);
    }
  };

  try {
    const res = await apiFetch('/api/chat', {
      method:'POST', headers:{'Content-Type':'application/json'},
      signal: activeAbort.signal,
      body: JSON.stringify({
        session_id: currentSession,
        message: text,
        ...(activeModel ? { model: activeModel } : {}),
        thinking_level: activeThink,
        images: payloadImages,
        files: payloadFiles
      })
    });
    if (!res.ok) {
      clearThinking();
      const t = await res.text().catch(() => '');
      body.textContent = '[Error] HTTP ' + res.status + (t ? ': ' + t.slice(0, 200) : '');
      return;
    }
    if (!res.body) { clearThinking(); body.textContent = '[Error] No response stream.'; return; }
    await consumeSseStream(res, handleEvent);
    if (!sawDone && !sawError) {
      startRecovery(assistantDiv, body, currentSession, text, rawText);
      return;
    }
    streamDone = true;
    foldReasoning();
    if (rawText) {
      if (!document.hidden && revealedPos < rawText.length && rawText.length - revealedPos <= 160) {
        await Promise.race([
          new Promise(r => { onDoneReveal = r; scheduleInk(); }),
          new Promise(r => setTimeout(r, 600))
        ]);
      }
      if (raf) { cancelAnimationFrame(raf); raf = null; }
      revealedPos = rawText.length; lastLen = rawText.length;
      paintFrame(false, true);
      const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
      const tokS = finalTrace && finalTrace.decode_tok_s ? `${Number(finalTrace.decode_tok_s).toFixed(0)} t/s · ` : '';
      addFeedback(assistantDiv, currentSession, rawText, `${tokS}${sec}s`, turnCheckpoint);
    } else {
      clearThinking();
      body.textContent = '(no response)';
    }
    fireHairline('done', 660);
    refresh(); pollStatus(true);
  } catch (e) {
    clearThinking(); foldReasoning();
    if (e && e.name === 'AbortError') {
      if (rawText) { revealedPos = rawText.length; paintFrame(false, false); }
      else body.innerHTML = '<em style="color:var(--dim)">■ Stopped</em>';
    } else {
      startRecovery(assistantDiv, body, currentSession, text, rawText);
    }
  } finally {
    livePaint = false;
    if (raf) cancelAnimationFrame(raf);
    activeAbort = null;
    setBusyUi(false);
  }
}

$('#attach-btn').onclick = () => $('#file-picker').click();
$('#file-picker').addEventListener('change', e => {
  if (e.target.files && e.target.files.length) ingestFiles(e.target.files);
  e.target.value = '';
});
$('#msg').addEventListener('paste', e => {
  const items = e.clipboardData && e.clipboardData.files;
  if (items && items.length) { e.preventDefault(); ingestFiles(items); }
});
let dragDepth = 0;
window.addEventListener('dragenter', e => {
  if (e.dataTransfer && Array.from(e.dataTransfer.types || []).includes('Files')) { dragDepth++; $('#drop-veil').classList.add('show'); }
});
window.addEventListener('dragleave', () => { dragDepth = Math.max(0, dragDepth - 1); if (dragDepth === 0) $('#drop-veil').classList.remove('show'); });
window.addEventListener('dragover', e => { e.preventDefault(); });
window.addEventListener('drop', e => {
  e.preventDefault(); dragDepth = 0; $('#drop-veil').classList.remove('show');
  if (e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files.length) ingestFiles(e.dataTransfer.files);
});

$('#send').onclick = send;
$('#msg').addEventListener('input', e => {
  const el = e.target;
  autoGrowInput();
  const pos = el.selectionStart || 0;
  const lineStart = el.value.lastIndexOf('\n', Math.max(0, pos - 1)) + 1;
  const pct = Math.max(6, Math.min(94, ((pos - lineStart) / Math.max(22, (el.clientWidth || 300) / 8.5)) * 100));
  fireHairline('ripple', 440, pct.toFixed(1));
  if (window.scrollY !== 0) window.scrollTo(0, 0);
});
$('#msg').addEventListener('focus', () => { setTimeout(syncViewport, 60); setTimeout(syncViewport, 280); });
$('#msg').addEventListener('blur', () => setTimeout(syncViewport, 80));
$('#msg').addEventListener('keydown', e => {
  if (e.key === 'Enter' && !e.shiftKey && !IS_TOUCH) {
    e.preventDefault();
    send();
  }
});
document.addEventListener('keydown', e => {
  if (e.key !== 'Escape') return;
  if ($('#img-modal')?.classList.contains('show')) { $('#img-modal').classList.remove('show'); return; }
  if ($('#control-sheet')?.classList.contains('open')) { toggleSheet(false); return; }
  if ($('#sites-sheet')?.classList.contains('open')) { toggleSitesSheet(false); return; }
  if ($('#gp-sheet')?.classList.contains('open')) { toggleGpSheet(false); return; }
  if ($('#sidebar')?.classList.contains('open')) { toggleSidebar(false); }
});
showEmpty();
loadSheetScopes();
loadSheetVoices();
refresh();
