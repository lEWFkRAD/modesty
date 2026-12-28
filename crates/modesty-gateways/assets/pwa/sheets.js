function decorateInkTip(bodyEl, cooling) {
  const walker = document.createTreeWalker(bodyEl, NodeFilter.SHOW_TEXT);
  let lastInline = null, lastAny = null, n;
  while ((n = walker.nextNode())) {
    if (!n.nodeValue || !n.nodeValue.trim()) continue;
    lastAny = n;
    if (n.parentElement && !n.parentElement.closest('pre, code, button, .code-block, script, style')) lastInline = n;
  }
  if (lastInline && lastInline === lastAny) {
    const v = lastInline.nodeValue;
    const take = Math.min(28, v.length), split = v.length - take;
    const frag = document.createDocumentFragment();
    if (split > 0) frag.appendChild(document.createTextNode(v.slice(0, split)));
    const wake = document.createElement('span');
    wake.className = cooling ? 'ink-wake cooling' : 'ink-wake';
    wake.textContent = v.slice(split);
    frag.appendChild(wake);
    if (!cooling) { const cur = document.createElement('span'); cur.className = 'ink-cursor'; frag.appendChild(cur); }
    lastInline.parentNode.replaceChild(frag, lastInline);
  } else if (!cooling && lastAny && lastAny.parentElement) {
    const cur = document.createElement('span'); cur.className = 'ink-cursor';
    lastAny.parentElement.appendChild(cur);
  }
}

/* Zero-reflow alternating hairline effects */
let hlTimers = {};
let rippleFlip = false;
function fireHairline(cls, ms, rx) {
  const hl = $('#hairline'); if (!hl) return;
  if (rx != null) hl.style.setProperty('--rx', rx + '%');
  if (cls === 'ripple') {
    rippleFlip = !rippleFlip;
    hl.classList.remove(rippleFlip ? 'ripple-b' : 'ripple-a');
    hl.classList.add(rippleFlip ? 'ripple-a' : 'ripple-b');
    clearTimeout(hlTimers.ripple);
    hlTimers.ripple = setTimeout(() => hl.classList.remove('ripple-a', 'ripple-b'), ms);
    return;
  }
  hl.classList.remove(cls);
  requestAnimationFrame(() => hl.classList.add(cls));
  clearTimeout(hlTimers[cls]);
  hlTimers[cls] = setTimeout(() => hl.classList.remove(cls), ms);
}

/* Whether to stay at the newest message. Only scrolling up ends that: a picture that arrives
   makes the page longer, which is not the reader moving. */
let chatPinned = true, lastChatTop = 0;
function updateJumpBtn() {
  const sc = $('#chat'), jb = $('#jump-bottom');
  if (!sc || !jb) return;
  const dist = sc.scrollHeight - sc.scrollTop - sc.clientHeight;
  jb.classList.toggle('show', dist > 160);
  if (dist < 140) chatPinned = true;
  else if (sc.scrollTop < lastChatTop) chatPinned = false;
  lastChatTop = sc.scrollTop;
}
function scrollChat(force) {
  const sc = $('#chat'); if (!sc) return;
  const dist = sc.scrollHeight - sc.scrollTop - sc.clientHeight;
  if (force || dist < 140) sc.scrollTop = sc.scrollHeight;
  updateJumpBtn();
}
$('#chat').addEventListener('scroll', updateJumpBtn, { passive: true });
$('#jump-bottom').onclick = () => {
  const sc = $('#chat');
  if (sc) sc.scrollTo({ top: sc.scrollHeight, behavior: 'smooth' });
};

function syncViewport() {
  const sc = $('#chat');
  const wasBottom = !sc || (sc.scrollHeight - sc.scrollTop - sc.clientHeight < 120);
  const vv = window.visualViewport;
  const h = vv ? vv.height : window.innerHeight;
  const t = vv ? vv.offsetTop : 0;
  document.documentElement.style.setProperty('--vvh', Math.round(h) + 'px');
  document.documentElement.style.setProperty('--vvt', Math.round(t) + 'px');
  const kbOpen = Boolean(vv && (window.innerHeight - vv.height) > 120);
  document.body.classList.toggle('kb-open', kbOpen);
  if (window.scrollY !== 0) window.scrollTo(0, 0);
  if (wasBottom && sc) requestAnimationFrame(() => { sc.scrollTop = sc.scrollHeight; });
}
if (window.visualViewport) {
  window.visualViewport.addEventListener('resize', syncViewport);
  window.visualViewport.addEventListener('scroll', syncViewport);
}
window.addEventListener('resize', syncViewport);
syncViewport();

function showEmpty() {
  const inner = $('#chat-inner');
  if (inner && !inner.querySelector('.msg')) {
    inner.innerHTML = EMPTY_HTML;
  }
}

/* Live Todo Strip */
$('#todo-toggle')?.addEventListener('click', () => {
  $('#todo-strip')?.classList.toggle('open');
  haptic(8);
});
function renderTodos(items) {
  const strip = $('#todo-strip'), listEl = $('#todo-list'), progEl = $('#todo-prog'), sumEl = $('#todo-summary');
  if (!strip || !listEl) return;
  const arr = Array.isArray(items) ? items : [];
  if (!arr.length) { strip.classList.remove('show', 'open'); listEl.innerHTML = ''; return; }
  const done = arr.filter(x => x.status === 'done' || x.status === 'completed' || x.status === 'skipped').length;
  const active = arr.find(x => x.status === 'active' || x.status === 'in_progress');
  if (sumEl) sumEl.textContent = active ? ('◐ ' + (active.content || 'Working…')) : '✓ Checklist';
  if (progEl) progEl.textContent = done + '/' + arr.length;
  listEl.innerHTML = '';
  const markMap = { pending: '☐', active: '◐', in_progress: '◐', done: '☑', completed: '☑', skipped: '✖' };
  for (const it of arr) {
    const row = document.createElement('div');
    const st = String(it.status || 'pending').toLowerCase();
    row.className = 'todo-row' + (st === 'done' || st === 'completed' ? ' done' : '');
    row.textContent = (markMap[st] || '☐') + ' ' + (it.content || '');
    listEl.appendChild(row);
  }
  strip.classList.add('show');
}

/* Sidebar + Edge-Swipe Gestures */
function toggleSidebar(force) {
  const sb = $('#sidebar'), scrim = $('#scrim');
  const open = force !== undefined ? force : !sb.classList.contains('open');
  sb.classList.toggle('open', open);
  scrim.classList.toggle('show', open);
  if (open && sessionListStale) refresh();
}
$('#menu-btn').onclick = () => toggleSidebar();
$('#scrim').onclick = () => toggleSidebar(false);

let touchStartX = null, touchStartY = null;
window.addEventListener('touchstart', e => {
  if (!e.touches || e.touches.length !== 1) return;
  touchStartX = e.touches[0].clientX;
  touchStartY = e.touches[0].clientY;
}, { passive: true });
window.addEventListener('touchend', e => {
  if (touchStartX == null || !e.changedTouches || !e.changedTouches.length) return;
  const dx = e.changedTouches[0].clientX - touchStartX;
  const dy = Math.abs(e.changedTouches[0].clientY - touchStartY);
  if (dy < 60) {
    if (touchStartX < 34 && dx > 56) toggleSidebar(true);
    else if (dx < -64 && $('#sidebar').classList.contains('open')) toggleSidebar(false);
  }
  touchStartX = touchStartY = null;
}, { passive: true });

/* Bottom Control Sheet */
function toggleSheet(force) {
  const sheet = $('#control-sheet'), scrim = $('#sheet-scrim');
  const open = force !== undefined ? force : !sheet.classList.contains('open');
  sheet.classList.toggle('open', open);
  scrim.classList.toggle('show', open);
  if (open) { loadSheetModels(); loadSheetScopes(); }
}
$('#basalt-pill').onclick = () => toggleSheet(true);
$('#ctrl-btn').onclick = () => toggleSheet(true);
$('#sheet-close').onclick = () => toggleSheet(false);
$('#sheet-scrim').onclick = () => { toggleSheet(false); toggleGpSheet(false); toggleSitesSheet(false); toggleDocsSheet(false); };

/* Tailscale Hosted Sites Sheet */
let pwaSitesCache = [];
function toggleSitesSheet(force) {
  const sheet = $('#sites-sheet'), scrim = $('#sheet-scrim');
  if (!sheet) return;
  const open = force !== undefined ? force : !sheet.classList.contains('open');
  if (open) { toggleSheet(false); toggleGpSheet(false); toggleDocsSheet(false); }
  sheet.classList.toggle('open', open);
  scrim.classList.toggle('show', open);
  if (open) loadPwaSites();
}
async function loadPwaSites() {
  const hostEl = $('#pwa-sites-host'), listEl = $('#pwa-sites-list');
  try {
    const r = await apiFetch('/api/sites');
    const d = await r.json();
    const ts = d.tailscale || {};
    hostEl.textContent = ts.online
      ? `● ${ts.dns_name || ts.hostname || 'Tailscale online'} · Next port :${d.next_port || 8500}`
      : (ts.error || 'Tailscale offline on host');
    pwaSitesCache = Array.isArray(d.sites) ? d.sites : [];
    if (!pwaSitesCache.length) {
      listEl.innerHTML = '<div style="font-size:.82rem;color:var(--muted);padding:12px 0">No Tailscale sites yet. Tap + Site or ask Modesty to host one.</div>';
      return;
    }
    listEl.innerHTML = pwaSitesCache.map((s) => {
      const badge = s.exposure === 'funnel' ? '<span class="site-badge funnel">Funnel</span>' : (s.serving ? '<span class="site-badge live">Live</span>' : '<span class="site-badge">Stopped</span>');
      const ctrl = s.source === 'managed'
        ? (s.serving
            ? `<button type="button" class="seg-btn" data-sa="stop" data-sid="${escAttr(s.id)}">Stop</button><button type="button" class="seg-btn" data-sa="restart" data-sid="${escAttr(s.id)}">Restart</button>`
            : `<button type="button" class="seg-btn" data-sa="start" data-sid="${escAttr(s.id)}">Start</button>`)
        : '';
      return `<div class="site-card"><div class="site-top"><span class="site-name">${esc(s.name || s.id)}</span><div>${badge} <span class="site-badge">${esc(s.source)}</span></div></div><a class="site-url" href="${escAttr(s.url)}" target="_blank" rel="noopener noreferrer">${esc(s.url)}</a><div class="site-actions"><button type="button" class="seg-btn" data-sa="preview" data-sid="${escAttr(s.id)}">Preview</button><a class="seg-btn" href="${escAttr(s.url)}" target="_blank" rel="noopener noreferrer" style="text-decoration:none">Open ↗</a>${ctrl}</div></div>`;
    }).join('');
  } catch (e) {
    hostEl.textContent = 'Failed to load Tailscale sites.';
  }
}
$('#sites-btn').onclick = () => toggleSitesSheet(true);

/* Structured Docs (.sdoc) Sheet */
let pwaDocsCache = [];
let pwaActiveDoc = null;
let pwaDocsSourceMode = false;
function toggleDocsSheet(force) {
  const sheet = $('#docs-sheet'), scrim = $('#sheet-scrim');
  if (!sheet) return;
  const open = force !== undefined ? force : !sheet.classList.contains('open');
  if (open) { toggleSheet(false); toggleGpSheet(false); toggleSitesSheet(false); }
  sheet.classList.toggle('open', open);
  scrim.classList.toggle('show', open);
  if (open) { showPwaDocsList(); loadPwaDocs(); }
}
function showPwaDocsList() {
  pwaActiveDoc = null;
  pwaDocsSourceMode = false;
  $('#pwa-docs-list-wrap').style.display = 'block';
  $('#pwa-docs-reader').style.display = 'none';
  $('#pwa-docs-back').style.display = 'none';
  $('#pwa-docs-mode').style.display = 'none';
  $('#pwa-docs-copy').style.display = 'none';
  $('#pwa-docs-refresh').style.display = 'inline-block';
}
function openPwaDoc(doc) {
  pwaActiveDoc = doc;
  pwaDocsSourceMode = false;
  $('#pwa-docs-list-wrap').style.display = 'none';
  $('#pwa-docs-reader').style.display = 'block';
  $('#pwa-docs-back').style.display = 'inline-block';
  $('#pwa-docs-mode').style.display = 'inline-block';
  $('#pwa-docs-mode').textContent = 'Source';
  $('#pwa-docs-copy').style.display = 'inline-block';
  $('#pwa-docs-refresh').style.display = 'none';
  $('#pwa-docs-rendered').innerHTML = renderStructDocHtml(doc.content);
  $('#pwa-docs-rendered').style.display = 'block';
  $('#pwa-docs-raw').textContent = doc.content;
  $('#pwa-docs-raw').style.display = 'none';
}
function renderPwaDocsList() {
  const listEl = $('#pwa-docs-list');
  const q = ($('#pwa-docs-search')?.value || '').trim().toLowerCase();
  const rows = pwaDocsCache.filter(d => {
    if (!q) return true;
    return (d.title || '').toLowerCase().includes(q)
      || (d.subtitle || '').toLowerCase().includes(q)
      || (d.summary || '').toLowerCase().includes(q)
      || (d.content || '').toLowerCase().includes(q);
  });
  if (!rows.length) {
    listEl.innerHTML = '<div style="font-size:.82rem;color:var(--muted);padding:12px 0">No structured docs found yet. Save .sdoc files to ~/.modesty/docs or ask Modesty to write a @doc report.</div>';
    return;
  }
  listEl.innerHTML = rows.map(d => {
    const statusBadge = d.status_level ? `<span class="site-badge ${d.status_level === 'ok' ? 'live' : d.status_level === 'warn' ? 'funnel' : ''}">${esc(d.status_level)}</span>` : '';
    const srcBadge = `<span class="site-badge">${esc(d.source || 'doc')}</span>`;
    return `<div class="site-card" data-doc-id="${escAttr(d.id)}" style="cursor:pointer"><div class="site-top"><span class="site-name">${esc(d.title || 'Structured Doc')}</span><div style="display:flex;gap:4px">${statusBadge}${srcBadge}</div></div><div style="font-size:.74rem;color:var(--dim);font-family:var(--mono)">${esc(d.subtitle || '')}</div>${d.summary ? `<div class="doc-row-summary">${esc(d.summary)}</div>` : ''}</div>`;
  }).join('');
}
async function loadPwaDocs() {
  const listEl = $('#pwa-docs-list');
  listEl.innerHTML = '<div style="font-size:.82rem;color:var(--muted);padding:10px 0">Loading structured docs…</div>';
  try {
    const r = await apiFetch('/api/sdoc');
    const d = await r.json();
    pwaDocsCache = Array.isArray(d.docs) ? d.docs : [];
    renderPwaDocsList();
  } catch (e) {
    listEl.innerHTML = '<div style="font-size:.82rem;color:var(--red);padding:10px 0">Failed to load structured docs.</div>';
  }
}
$('#docs-btn').onclick = () => toggleDocsSheet(true);
$('#docs-close').onclick = () => toggleDocsSheet(false);
$('#pwa-docs-refresh').onclick = () => loadPwaDocs();
$('#pwa-docs-back').onclick = () => showPwaDocsList();
$('#pwa-docs-search').oninput = () => renderPwaDocsList();
$('#pwa-docs-mode').onclick = () => {
  if (!pwaActiveDoc) return;
  pwaDocsSourceMode = !pwaDocsSourceMode;
  $('#pwa-docs-mode').textContent = pwaDocsSourceMode ? 'Rendered' : 'Source';
  $('#pwa-docs-rendered').style.display = pwaDocsSourceMode ? 'none' : 'block';
  $('#pwa-docs-raw').style.display = pwaDocsSourceMode ? 'block' : 'none';
};
$('#pwa-docs-copy').onclick = () => {
  if (!pwaActiveDoc) return;
  copyTextSafe(pwaActiveDoc.content, () => {
    const btn = $('#pwa-docs-copy');
    btn.textContent = 'Copied ✓';
    setTimeout(() => { btn.textContent = 'Copy'; }, 1200);
  });
};
$('#pwa-docs-list').onclick = (ev) => {
  const card = ev.target.closest('[data-doc-id]');
  if (!card) return;
  const doc = pwaDocsCache.find(d => d.id === card.dataset.docId);
  if (doc) openPwaDoc(doc);
};

$('#sites-close').onclick = () => toggleSitesSheet(false);
$('#pwa-sites-refresh').onclick = () => loadPwaSites();
$('#pwa-sites-add-btn').onclick = () => {
  const f = $('#pwa-sites-form');
  f.style.display = f.style.display === 'none' ? 'block' : 'none';
};
$('#pwa-site-cancel').onclick = () => { $('#pwa-sites-form').style.display = 'none'; };
$('#pwa-site-kind').onchange = () => {
  $('#pwa-site-cmd').style.display = $('#pwa-site-kind').value === 'proxy' ? 'block' : 'none';
};
$('#pwa-preview-close').onclick = () => {
  $('#pwa-sites-preview').style.display = 'none';
  $('#pwa-preview-frame').src = 'about:blank';
};
$('#pwa-sites-list').onclick = async (ev) => {
  const btn = ev.target.closest('[data-sa]');
  if (!btn) return;
  const act = btn.dataset.sa, id = btn.dataset.sid;
  const s = pwaSitesCache.find((x) => x.id === id);
  if (!s) return;
  if (act === 'preview') {
    $('#pwa-preview-title').textContent = s.name || s.id;
    $('#pwa-preview-open').href = s.url;
    $('#pwa-preview-frame').src = s.url;
    $('#pwa-sites-preview').style.display = 'block';
  } else if (act === 'start' || act === 'stop' || act === 'restart') {
    await apiFetch(`/api/sites/${encodeURIComponent(id)}/${act}`, { method: 'POST', body: '{}' });
    loadPwaSites();
  }
};
$('#pwa-site-submit').onclick = async () => {
  const kind = $('#pwa-site-kind').value;
  const slug = $('#pwa-site-slug').value.trim();
  const name = $('#pwa-site-name').value.trim();
  const target = $('#pwa-site-target').value.trim();
  const cmd = $('#pwa-site-cmd').value.trim();
  if (!slug) { alert('Enter a slug (e.g. my-site)'); return; }
  const payload = { slug, name: name || undefined, kind };
  if (kind === 'external') { payload.external_url = target; payload.pinned = true; }
  else if (kind === 'proxy') {
    if (/^\d+$/.test(target)) payload.local_port = Number(target);
    else payload.upstream_url = target;
    if (cmd) { payload.command = cmd; payload.auto_start = true; }
  } else if (target) { payload.source_dir = target; }
  const r = await apiFetch('/api/sites', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(payload) });
  const d = await r.json().catch(() => ({}));
  if (!r.ok || d.ok === false) { alert(d.error || 'Failed to host site'); return; }
  $('#pwa-sites-form').style.display = 'none';
  $('#pwa-site-slug').value = ''; $('#pwa-site-name').value = ''; $('#pwa-site-target').value = ''; $('#pwa-site-cmd').value = '';
  loadPwaSites();
};

/* Goal & Plan pills + drawer */
let gpGoal = null, gpPlan = null;
const GP_CYCLE = { pending: 'active', active: 'done', done: 'skipped', skipped: 'pending' };
const GP_MARK = { pending: '☐', active: '◐', done: '☑', skipped: '✖' };
function toggleGpSheet(force) {
  const sheet = $('#gp-sheet'), scrim = $('#sheet-scrim');
  const open = force !== undefined ? force : !sheet.classList.contains('open');
  if (open) toggleSheet(false);
  sheet.classList.toggle('open', open);
  scrim.classList.toggle('show', open);
  if (open) refreshGoalPlan(true);
}
async function refreshGoalPlan(renderSheet) {
  const sid = currentSession;
  let goal = null, plan = null;
  if (sid) {
    try {
      const r = await apiFetch('/api/goal?session_id=' + encodeURIComponent(sid));
      if (r.ok) goal = (await r.json()).goal || null;
    } catch (e) {}
    try {
      const r = await apiFetch('/api/sessions/' + encodeURIComponent(sid) + '/plan');
      if (r.ok) plan = (await r.json()).plan || null;
    } catch (e) {}
  }
  // Another chat was opened meanwhile: its own refresh paints it.
  if (sid !== currentSession) return;
  gpGoal = goal; gpPlan = plan;
  paintGoalPlanPills();
  if (renderSheet) paintGpSheet();
}
function paintGoalPlanPills() {
  const gp = $('#goal-pill'), pp = $('#plan-pill');
  if (!gp || !pp) return;
  if (gpGoal && gpGoal.status === 'active') { gp.style.display = ''; gp.classList.add('ok'); }
  else gp.style.display = 'none';
  if (gpPlan && gpPlan.steps && gpPlan.steps.length) {
    const done = gpPlan.steps.filter(s => s.status === 'done' || s.status === 'skipped').length;
    pp.textContent = '📋 ' + done + '/' + gpPlan.steps.length;
    pp.style.display = '';
    pp.classList.toggle('ok', gpPlan.mode === 'done');
  } else pp.style.display = 'none';
}
function paintGpSheet() {
  const gb = $('#gp-goal-body');
  if (gpGoal) {
    let txt = gpGoal.text + '\n\n' + (gpGoal.status === 'active' ? 'Active' : 'Done') + ' · set ' + String(gpGoal.created_at || '').slice(0, 10);
    if (gpGoal.log && gpGoal.log.length) txt += '\n' + gpGoal.log.slice(-5).map(e => '· ' + e.note).join('\n');
    gb.textContent = txt;
  } else gb.textContent = 'No goal in this chat. Use /goal <text> to set one.';
  const pb = $('#gp-plan-body'), stepsEl = $('#gp-steps'), goBtn = $('#gp-go');
  stepsEl.innerHTML = '';
  if (gpPlan) {
    pb.textContent = gpPlan.task + ' (' + gpPlan.mode + ')';
    gpPlan.steps.forEach((s, i) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'gp-step' + (s.status === 'done' ? ' done' : '');
      const mark = document.createElement('span');
      mark.className = 'gp-mark';
      mark.textContent = GP_MARK[s.status] || '☐';
      const label = document.createElement('span');
      label.textContent = (i + 1) + '. ' + s.text;
      b.appendChild(mark); b.appendChild(label);
      b.onclick = () => cycleStep(i + 1, s.status);
      stepsEl.appendChild(b);
    });
    goBtn.style.display = (gpPlan.mode === 'drafting' && gpPlan.steps.length) ? '' : 'none';
  } else {
    pb.textContent = 'No plan in this session. Use /plan <task> in the chat.';
    goBtn.style.display = 'none';
  }
}
async function cycleStep(n, cur) {
  if (!currentSession) return;
  const next = GP_CYCLE[cur] || 'done';
  try {
    const r = await apiFetch('/api/sessions/' + encodeURIComponent(currentSession) + '/plan/step', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ step: n, status: next }) });
    if (r.ok) {
      const d = await r.json();
      if (d.plan) { gpPlan = d.plan; paintGoalPlanPills(); paintGpSheet(); }
    }
  } catch (e) {}
}
$('#goal-pill').onclick = () => toggleGpSheet(true);
$('#plan-pill').onclick = () => toggleGpSheet(true);
$('#gp-close').onclick = () => toggleGpSheet(false);
$('#gp-go').onclick = () => { toggleGpSheet(false); const input = $('#msg'); input.value = '/plan go'; send(); };
refreshGoalPlan(false);

/* Turn recovery */
let recoveryState = null;
function noteRecovery(assistantDiv, msg) {
  let note = assistantDiv.querySelector('.recover-note');
  if (!note) {
    note = document.createElement('div');
    note.className = 'recover-note';
    note.style.cssText = 'font-size:.8rem;color:var(--amber);margin-top:8px';
    assistantDiv.appendChild(note);
  }
  note.textContent = msg;
}
async function resolveSessionByText(text) {
  try {
    const r = await apiFetch('/api/sessions');
    if (!r.ok) return null;
    const list = await r.json();
    const sessions = Array.isArray(list) ? list : (list.sessions || []);
    for (const s of sessions.slice(0, 3)) {
      const page = await fetchTranscript(s.id, {});
      const asked = page && page.messages.reverse().find(m => m.role === 'user');
      if (!asked) continue;
      const pt = asked.content.trim();
      const want = (text || '').trim();
      if (want ? (pt === want || pt.startsWith(want + '\n\n[Attached ')) : pt.startsWith('Please inspect the attached')) return s.id;
    }
  } catch (e) {}
  return null;
}
async function startRecovery(assistantDiv, body, sidHint, userText, partialText) {
  if (partialText) { try { body.innerHTML = renderMd(partialText); } catch (e) {} }
  noteRecovery(assistantDiv, 'Connection lost. The turn keeps running on the server — checking for its answer…');
  const tx = sidHint && currentTranscript();
  // `base` is the last row stored before this turn, and `cursor` moves on with each check.
  recoveryState = {
    assistantDiv, sid: sidHint || null, userText: userText || '', tries: 0, timer: null, run: 0,
    cursor: tx ? tx.cursor : null, base: tx ? tx.lastId : 0, asked: false, finished: false, missed: false
  };
  if (!recoveryState.sid) recoveryState.sid = await resolveSessionByText(userText);
  pollRecovery();
}
async function pollRecovery() {
  const st = recoveryState;
  if (!st) return;
  st.timer = null;
  st.tries++;
  const run = ++st.run;
  if (st.sid) {
    try {
      const page = await fetchTranscript(st.sid, st.cursor ? { after: st.cursor } : {});
      if (page && recoveryState === st) {
        st.cursor = page.cursor;
        for (const m of page.messages) {
          if (m.id <= st.base) continue;
          if (m.role === 'user') { st.asked = true; st.finished = false; }
          else if (st.asked && m.content.trim()) st.finished = true;
        }
        if (activeAbort || !applyTranscript(st.sid, page)) st.missed = true;
      }
    } catch (e) {}
  } else if (st.tries % 4 === 0) {
    st.sid = await resolveSessionByText(st.userText);
  }
  if (recoveryState !== st) return;
  // Never redraw under a turn that is streaming here: look again when it is done.
  if (st.finished && !activeAbort) {
    const sid = st.sid;
    recoveryState = null;
    if (currentSession === sid && !st.missed) {
      st.assistantDiv.remove();
      loadTodos(sid);
    } else if (!currentSession || currentSession === sid) {
      noteRecovery(st.assistantDiv, 'Answer recovered — reloading the conversation.');
      try { await selectSession(sid); } catch (e) {}
    }
    try { refresh(); } catch (e) {}
    refreshGoalPlan(false);
    return;
  }
  // Coming back to the page starts another check, which then keeps the schedule.
  if (run !== st.run) return;
  if (st.tries >= 80) {
    noteRecovery(st.assistantDiv, 'Still no finished answer after 4 minutes. The turn may have failed — reopen the session to see its true state.');
    recoveryState = null;
    return;
  }
  noteRecovery(st.assistantDiv, 'Connection lost. The turn keeps running on the server — checking for its answer… (' + (st.tries * 3) + 's)');
  st.timer = setTimeout(pollRecovery, 3000);
}
function resumeRecovery() {
  if (!recoveryState) return;
  if (recoveryState.timer) { clearTimeout(recoveryState.timer); recoveryState.timer = null; }
  pollRecovery();
}
document.addEventListener('visibilitychange', () => { if (!document.hidden) resumeRecovery(); });
window.addEventListener('pageshow', resumeRecovery);

async function loadSheetModels() {
  try {
    const r = await apiFetch('/api/models');
    if (!r.ok) return;
    const d = await r.json();
    const list = Array.isArray(d) ? d : (d.models || d.data || []);
    const sel = $('#sheet-model');
    sel.innerHTML = '';
    const seen = new Set();
    for (const m of list) {
      const id = typeof m === 'string' ? m : (m.id || m.name);
      if (!id || seen.has(id)) continue;
      seen.add(id);
      const opt = document.createElement('option');
      opt.value = id; opt.textContent = id;
      if (id === activeModel) opt.selected = true;
      sel.appendChild(opt);
    }
    if (!seen.has(activeModel)) {
      const opt = document.createElement('option');
      opt.value = activeModel; opt.textContent = activeModel; opt.selected = true;
      sel.appendChild(opt);
    }
  } catch (e) {}
}

async function loadSheetScopes() {
  try {
    const qs = currentSession ? ('?session_id=' + encodeURIComponent(currentSession)) : '';
    const r = await apiFetch('/api/scopes' + qs);
    if (!r.ok) return;
    const d = await r.json();
    const scopes = Array.isArray(d.scopes) ? d.scopes : [];
    if (d.active) activeScope = d.active;
    const row = $('#sheet-scope');
    if (!row || !scopes.length) return;
    row.innerHTML = '';
    for (const sc of scopes) {
      const name = sc.name || String(sc);
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'seg-btn' + (name === activeScope ? ' active' : '');
      btn.dataset.scope = name;
      if (sc.no_rsi_export) {
        btn.innerHTML = '<svg viewBox="0 0 16 16" width="11" height="11" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true"><rect x="3.5" y="7.5" width="9" height="6.2" rx="1.4"/><path d="M5.5 7.5V5.5a2.5 2.5 0 0 1 5 0v2" stroke-linecap="round"/></svg>';
        btn.appendChild(document.createTextNode(sc.label || name));
      } else {
        btn.textContent = sc.label || name;
      }
      btn.onclick = async () => {
        activeScope = name;
        $$('#sheet-scope .seg-btn').forEach(b => b.classList.toggle('active', b === btn));
        await apiFetch('/api/scopes/active', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ scope: activeScope, session_id: currentSession })
        }).catch(() => {});
        haptic(8); pollStatus();
      };
      row.appendChild(btn);
    }
  } catch (e) {}
}

$('#sheet-model').onchange = async e => {
  activeModel = e.target.value;
  await apiFetch('/api/model', { method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({ model: activeModel }) }).catch(() => {});
  pollStatus();
};
$$('#sheet-think .seg-btn').forEach(btn => {
  btn.onclick = async () => {
    activeThink = btn.dataset.think;
    $$('#sheet-think .seg-btn').forEach(b => b.classList.toggle('active', b === btn));
    await apiFetch('/api/model', { method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({ thinking_level: activeThink }) }).catch(() => {});
    haptic(8); pollStatus();
  };
});
$$('#sheet-theme .seg-btn').forEach(btn => {
  btn.onclick = () => { applyTheme(btn.dataset.theme); haptic(8); };
});
$('#sheet-auto').onchange = async e => {
  await apiFetch('/api/policy/auto-approve', { method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify({ enabled: e.target.checked }) }).catch(() => {});
  haptic(10); pollStatus();
};
$('#sheet-voice-send').checked = autoSendVoice;
$('#sheet-voice-send').onchange = e => { autoSendVoice = e.target.checked; localStorage.setItem('modesty_mob_autosend_voice', autoSendVoice ? '1' : '0'); };
$('#sheet-voice-speak').checked = autoSpeak;
$('#sheet-voice-speak').onchange = e => { autoSpeak = e.target.checked; localStorage.setItem('modesty_mob_autospeak', autoSpeak ? '1' : '0'); };

async function loadSheetVoices() {
  const sel = $('#sheet-voice');
  if (!sel) return;
  try {
    const r = await apiFetch('/api/voice/voices');
    if (!r.ok) return;
    const data = await r.json();
    const list = Array.isArray(data.voices) ? data.voices : [];
    if (!list.length) return;
    if (!localStorage.getItem('modesty_mob_tts_voice') && data.default) {
      activeTtsVoice = data.default;
    }
    const groups = new Map();
    for (const v of list) {
      const g = v.group || 'Voices';
      if (!groups.has(g)) groups.set(g, []);
      groups.get(g).push(v);
    }
    sel.innerHTML = '';
    for (const [gName, items] of groups.entries()) {
      const og = document.createElement('optgroup');
      og.label = gName;
      for (const v of items) {
        const opt = document.createElement('option');
        opt.value = v.id;
        opt.textContent = v.label || v.id;
        if (v.id === activeTtsVoice) opt.selected = true;
        og.appendChild(opt);
      }
      sel.appendChild(og);
    }
    if (sel.value && sel.value !== activeTtsVoice && !list.some(v => v.id === activeTtsVoice)) {
      activeTtsVoice = sel.value;
    } else {
      sel.value = activeTtsVoice;
    }
  } catch (e) {}
}
if ($('#sheet-voice')) {
  $('#sheet-voice').onchange = e => {
    activeTtsVoice = e.target.value || 'af_heart';
    localStorage.setItem('modesty_mob_tts_voice', activeTtsVoice);
    haptic(8);
  };
}
if ($('#sheet-voice-preview')) {
  $('#sheet-voice-preview').onclick = () => {
    const sample = 'Hello! I am Modesty, ready whenever you are.';
    speakText(sample, $('#sheet-voice-preview'));
  };
}

/* Voice Input (Local GPU Whisper STT + Web Speech Fallback) & Spoken Replies (iOS-Unlocked TTS) */
