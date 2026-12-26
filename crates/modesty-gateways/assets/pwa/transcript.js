
/* The open chat, kept in step with the server by message id.
   Rows from the server come first in #chat-inner, each marked with its id. Bubbles this page
   made itself while streaming a turn follow them, until the server's rows replace those. */
const TRANSCRIPT_PAGE = 40;
let sessionListStale = false;
let transcript = null; // { sid, cursor, older, lastId, els: message id -> element, loading, failed }

function currentTranscript() {
  return transcript && transcript.sid === currentSession ? transcript : null;
}
async function fetchTranscript(sid, params) {
  const qs = new URLSearchParams({ view: 'chat', limit: TRANSCRIPT_PAGE, ...params });
  const r = await apiFetch('/api/sessions/' + encodeURIComponent(sid) + '/messages?' + qs);
  return r.ok ? r.json() : null;
}

function renderStoredMessage(m) {
  const images = Array.isArray(m.images) ? m.images : [];
  const atts = images.map((url, i) => ({ kind: 'image', name: 'image-' + (i + 1), dataUrl: String(url).startsWith('/') ? API_PREFIX + url : url }));
  const div = buildMessage(m.role, m.content, m.role === 'user', false, atts);
  div.dataset.mid = m.id;
  for (const a of m.attachments || []) {
    addFileAttach(div, { path: a.path, label: a.label, name: a.path.split('/').pop(), size: 0 });
  }
  for (const hop of m.tir_hops || []) addTirPill(div, hop);
  const reasoning = (m.reasoning_content || '').trim();
  if (m.role === 'assistant' && reasoning) {
    attachReasoningBox(div, `Thought (${reasoning.length} chars · tap to view)`, reasoning);
  }
  return div;
}

/* Draw a page of the open chat. Returns false if it does not fit what is on screen. */
function applyTranscript(sid, page) {
  if (sid !== currentSession || !(page.reset || currentTranscript())) return false;
  const inner = $('#chat-inner');
  const follow = chatPinned;
  const waiting = recoveryState && recoveryState.sid === sid ? recoveryState.assistantDiv : null;
  if (page.reset) {
    inner.replaceChildren();
    transcript = { sid, cursor: null, older: page.older, lastId: 0, els: new Map(), loading: false, failed: false };
  } else if (page.messages.length) {
    while (inner.lastElementChild && !inner.lastElementChild.dataset.mid && inner.lastElementChild.id !== 'older-btn') {
      inner.lastElementChild.remove();
    }
  }
  const tx = transcript, drawn = [];
  const added = document.createDocumentFragment();
  for (const m of page.messages) {
    const div = renderStoredMessage(m), old = tx.els.get(m.id);
    if (old) old.replaceWith(div); else added.appendChild(div);
    tx.els.set(m.id, div);
    drawn.push(div);
    tx.lastId = Math.max(tx.lastId, m.id);
  }
  inner.appendChild(added);
  watchPictures(drawn);
  if (waiting && !waiting.isConnected) {
    // Stored steps of the turn now show what the cut-off bubble had, so only its note stays.
    const asked = page.messages.map(m => m.role).lastIndexOf('user');
    if (page.messages.slice(asked + 1).some(m => m.role === 'assistant')) {
      waiting.replaceChildren(...waiting.querySelectorAll('.recover-note'));
    }
    inner.appendChild(waiting);
  }
  tx.cursor = page.cursor;
  lastRenderedSessionId = sid;
  lastRenderedMsgCount = page.total;
  paintOlderButton();
  showEmpty();
  scrollChat(follow);
  return true;
}

/* Catch up with a turn another device is running. */
async function syncOpenSession() {
  const tx = currentTranscript();
  if (!tx) return selectSession(currentSession, true);
  const page = await fetchTranscript(tx.sid, { after: tx.cursor });
  // Opened again, left, or started a turn from here meanwhile: the next check sorts it out.
  if (!page || currentTranscript() !== tx || activeAbort) return;
  applyTranscript(tx.sid, page);
  loadTodos(tx.sid);
  refreshGoalPlan(false);
  // The list is hidden on a phone. It loads again when it is opened.
  if ($('#sidebar').getBoundingClientRect().right > 0) refresh(); else sessionListStale = true;
}

/* Older messages load as the reader nears the top. */
function paintOlderButton(label) {
  let btn = $('#older-btn');
  if (!transcript.older) { btn?.remove(); return; }
  if (!btn) {
    btn = document.createElement('button');
    btn.type = 'button'; btn.id = 'older-btn';
    btn.onclick = loadOlder;
    $('#chat-inner').prepend(btn);
  }
  btn.textContent = label || 'Show earlier messages';
}
async function loadOlder() {
  const tx = currentTranscript();
  if (!tx || !tx.older || tx.loading) return;
  tx.loading = true;
  paintOlderButton('Loading earlier messages…');
  let page = null;
  try { page = await fetchTranscript(tx.sid, { before: tx.older }); } catch (e) {}
  tx.loading = false;
  tx.failed = !page;
  if (currentTranscript() !== tx) return;
  if (!page) { paintOlderButton('Could not load earlier messages. Tap to try again'); return; }
  const rows = page.messages.map(m => {
    const div = renderStoredMessage(m);
    tx.els.set(m.id, div);
    return div;
  });
  tx.older = page.older;
  // Keep what is being read in place. The browser's own anchoring would move it twice.
  const sc = $('#chat'), first = $('#older-btn').nextElementSibling;
  sc.style.overflowAnchor = 'none';
  const top = first ? first.getBoundingClientRect().top : 0;
  $('#older-btn').after(...rows);
  watchPictures(rows);
  paintOlderButton();
  if (first) sc.scrollTop += first.getBoundingClientRect().top - top;
  requestAnimationFrame(() => { sc.style.overflowAnchor = ''; loadOlderNearTop(); });
}
function loadOlderNearTop() {
  const sc = $('#chat');
  // After a failure only a tap tries again, not every scroll.
  if (!transcript?.failed && sc.scrollTop < sc.clientHeight * 1.5) loadOlder();
}
$('#chat').addEventListener('scroll', loadOlderNearTop, { passive: true });

/* A picture has no height until it arrives. Hold the reader's place when it does. */
const PICTURE_BOXES = '.msg-attachments, .attach-preview';
const pictureHeights = new WeakMap();
const pictureWatch = new ResizeObserver(entries => {
  const sc = $('#chat');
  for (const { target } of entries) {
    const h = target.offsetHeight, grew = h - pictureHeights.get(target);
    pictureHeights.set(target, h);
    if (!grew || !target.isConnected) continue;
    if (chatPinned) sc.scrollTop = sc.scrollHeight;
    // Safari does not anchor. A box that ended at or above the top edge, or just under it
    // while still empty, pushes down what is being read.
    else if (!CSS.supports('overflow-anchor', 'auto') && target.getBoundingClientRect().bottom - grew < sc.getBoundingClientRect().top + 80) sc.scrollTop += grew;
  }
});
function watchPictures(rows) {
  for (const row of rows) for (const box of row.querySelectorAll(PICTURE_BOXES)) {
    pictureHeights.set(box, box.offsetHeight);
    pictureWatch.observe(box);
  }
}
