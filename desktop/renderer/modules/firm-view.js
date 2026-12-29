/* Firm: the rooms people and their Modestys share. Rooms and people sit in a column on
 * the left, the conversation in the middle, and what is waiting on the owner on the right.
 * Everything comes through `source` below, so the service behind it can change
 * without this screen changing. */
(function initFirmView(root) {
  'use strict';

  const TICK_MS = 2500;
  const MAX_FILE_BYTES = 48 * 1024 * 1024;
  const LIST_EVERY = 4; // the room list is refreshed every fourth tick
  const READS_KEY = 'modesty_firm_reads';
  const ROOM_KEY = 'modesty_firm_room';

  // ── Pure helpers (also used by the tests) ────────────────────────────────

  function initial(name) {
    return (String(name || '').trim()[0] || '?').toUpperCase();
  }

  function clock(ts, now = new Date()) {
    const d = new Date(Number(ts) || 0);
    if (!ts || Number.isNaN(d.getTime())) return '';
    const time = d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
    const sameDay = d.toDateString() === now.toDateString();
    return sameDay ? time : `${d.toLocaleDateString([], { month: 'short', day: 'numeric' })} ${time}`;
  }

  function ageLabel(secs) {
    const s = Math.max(0, Number(secs) || 0);
    if (s < 60) return 'just now';
    if (s < 3600) return `${Math.floor(s / 60)} min`;
    if (s < 86400) return `${Math.floor(s / 3600)} h`;
    return `${Math.floor(s / 86400)} d`;
  }

  /** What I asked other people's Modestys in this conversation, newest first, with how it stands. */
  function askedByMe(messages, meId) {
    const out = [];
    for (const m of messages || []) {
      if (m.from !== meId) continue;
      const target = (m.mentions || [])[0];
      if (!target) continue;
      const replies = (messages || []).filter((r) => r.reply_to === m.id && r.from === target.id);
      const last = replies[replies.length - 1];
      let state = 'sent';
      let note = '';
      if (last) {
        if (/Waiting for an OK \(/.test(last.text)) state = 'approval';
        else if (/^Passed to /.test(last.text)) state = 'waiting';
        else if (/^Not now\.?$/.test(last.text.trim())) state = 'declined';
        else { state = 'done'; note = last.text || fileNames(last.files); }
      }
      out.push({ id: m.id, to: target.name, text: m.text || fileNames(m.files), ts: m.ts, state, note });
    }
    return out.reverse();
  }

  function stateLabel(item) {
    if (item.state === 'waiting') return `Waiting for ${item.to.replace(/'s Modesty$/, '')} to confirm`;
    if (item.state === 'approval') return `Waiting for ${item.to.replace(/'s Modesty$/, '')} to allow a step`;
    if (item.state === 'declined') return 'Not now';
    if (item.state === 'done') return 'Done';
    return 'Sent';
  }

  /** Rooms whose newest message is from someone else and newer than what was read. */
  function unreadRoomIds(rooms, reads, meId) {
    return (rooms || [])
      .filter((r) => r.last && r.last.from !== meId && Number(r.last.ts) > Number((reads || {})[r.id] || 0))
      .map((r) => r.id);
  }

  /** Who a message can be addressed to: other people's Modestys first, then the people. */
  function addressees(people, me) {
    const others = (people || []).filter((p) => !p.me && p.id !== (me && me.agent_id));
    return [...others.filter((p) => p.agent), ...others.filter((p) => !p.agent)];
  }

  function fileNames(files) {
    return (files || []).map((f) => f.name).join(', ');
  }

  /** What a Modesty wrote, and the step it waits for. The codes to answer by hand are left out: the owner has the card. */
  function splitApproval(text) {
    const m = /(?:^|\n+)Waiting for an OK \([^)]*\): ([\s\S]*?)\nConfirm on the desk card[\s\S]*$/.exec(text || '');
    return m ? { text: text.slice(0, m.index).trim(), step: m[1].trim() } : { text: text || '', step: '' };
  }

  function sizeLabel(bytes) {
    const n = Number(bytes) || 0;
    if (n >= 1048576) return `${(n / 1048576).toFixed(1)} MB`;
    if (n >= 1024) return `${Math.round(n / 1024)} KB`;
    return `${n} B`;
  }

  /** The room's own line of conversation, with the size of the thread under each message. */
  function mainLine(messages) {
    const counts = {};
    for (const m of messages || []) if (m.thread) counts[m.thread] = (counts[m.thread] || 0) + 1;
    const ids = new Set((messages || []).map((m) => m.id));
    // A thread whose first message is too old to be on the page still shows its replies.
    return (messages || [])
      .filter((m) => !m.thread || !ids.has(m.thread))
      .map((m) => ({ ...m, replies: counts[m.id] || 0 }));
  }

  /** One thread: its first message, then what was said under it. */
  function threadLine(messages, rootId) {
    return (messages || []).filter((m) => m.id === rootId || m.thread === rootId);
  }

  const dmFor = (rooms, userId) => (rooms || []).find((r) => r.dm && r.dm.id === userId) || null;

  const EMOJI = ('👍 👎 ✅ 🚫 👀 🙏 🎉 ❤️ 😂 🙂 😊 😅 🤔 😮 😢 😡 👏 💪 🤝 👋 🔥 ⭐ 💯 🚀 '
    + '📎 📄 📁 📌 📅 ⏰ ⏳ 📞 ✉️ 🖨️ 🧾 💰 💵 📈 📉 🔒 ⚠️ ❗ ❓ ➕ ☕ 🍕 🎂 🏆').split(' ');
  const QUICK = ['👍', '✅', '👀', '🙏'];

  const pure = {
    initial, clock, ageLabel, askedByMe, stateLabel, unreadRoomIds, addressees,
    fileNames, sizeLabel, splitApproval, mainLine, threadLine, dmFor, EMOJI,
  };

  if (!root.document || !root.document.getElementById) {
    root.StudioModules = root.StudioModules || {};
    root.StudioModules.FirmView = pure;
    return;
  }

  // ── Where the data comes from ────────────────────────────────────────────

  async function getJson(path) {
    const res = await root.apiFetch(path);
    if (!res.ok) throw new Error(String(res.status));
    return res.json();
  }

  async function postJson(path, body) {
    const res = await root.apiFetch(path, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
    if (!res.ok && res.status !== 404) throw new Error(String(res.status));
    return res;
  }

  const source = {
    list: () => getJson('/api/rooms'),
    messages: (roomId) => getJson(`/api/rooms/${encodeURIComponent(roomId)}/messages?limit=200`),
    send: (roomId, message) => postJson(`/api/rooms/${encodeURIComponent(roomId)}/send`, message),
    react: (roomId, message, emoji, remove) => postJson(`/api/rooms/${encodeURIComponent(roomId)}/react`, { message, emoji, remove: remove || null }),
    direct: async (user) => (await postJson('/api/rooms/direct', { user })).json(),
    save: async (file) => {
      const res = await postJson('/api/rooms/media/save', { address: file.address, name: file.name });
      if (!res.ok) throw new Error(String(res.status));
      return res.json();
    },
    upload: async (file) => {
      const res = await root.apiFetch(`/api/rooms/media/upload?name=${encodeURIComponent(file.name)}`, { method: 'POST', body: file });
      if (!res.ok) throw new Error(String(res.status));
      return res.json();
    },
    waiting: () => getJson('/api/rooms/requests'),
    decide: (kind, id, approve) => postJson(`/api/rooms/${kind}/${encodeURIComponent(id)}/decide`, { approve }),
  };

  // ── State ────────────────────────────────────────────────────────────────

  const st = {
    configured: false,
    me: null,
    rooms: [],
    people: [],
    roomId: null,
    messages: [],
    waiting: { requests: [], approvals: [] },
    threadId: null,
    mounted: false,
    tick: 0,
    lastSig: '',
    railSig: '',
    sideSig: '',
  };
  /** The two places to write: the room itself, and the open thread. */
  const drafts = {
    main: { to: null, reply: null, files: [], uploads: 0, busy: false },
    thread: { to: null, reply: null, files: [], uploads: 0, busy: false },
  };

  const esc = (s) => String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
  const view = () => document.getElementById('view-firm');
  const side = () => view()?.querySelector('#firm-col');
  const isActive = () => document.body.dataset.activeView === 'firm';
  const toast = (msg) => { if (typeof root.showToast === 'function') root.showToast(msg, 'warn'); };

  function loadReads() {
    try { return JSON.parse(localStorage.getItem(READS_KEY) || '{}') || {}; } catch { return {}; }
  }
  function saveRead(roomId, ts) {
    const reads = loadReads();
    if (Number(reads[roomId] || 0) >= Number(ts)) return;
    reads[roomId] = Number(ts);
    try { localStorage.setItem(READS_KEY, JSON.stringify(reads)); } catch { /* private mode */ }
  }

  const currentRoom = () => st.rooms.find((r) => r.id === st.roomId) || null;
  const waitingCount = () => st.waiting.requests.length + st.waiting.approvals.length;

  // ── Sidebar and nav ──────────────────────────────────────────────────────

  function renderSide() {
    const el = side();
    const nav = document.getElementById('nav-firm');
    if (nav) {
      // The strip at the side (modules/side-strip.js) reads its Firm button from here.
      nav.classList.toggle('hidden', !st.configured);
      const news = st.configured && unreadRoomIds(st.rooms, loadReads(), st.me && st.me.id).length > 0;
      nav.classList.toggle('has-unread', news && !isActive());
    }
    const badge = document.getElementById('nav-firm-count');
    if (badge) {
      const n = waitingCount();
      badge.textContent = String(n);
      badge.classList.toggle('hidden', n === 0);
    }
    if (!el || !st.configured) return;
    const unread = new Set(unreadRoomIds(st.rooms, loadReads(), st.me && st.me.id));
    const open = (r) => Boolean(r) && isActive() && r.id === st.roomId;
    const dot = (r) => (r && unread.has(r.id) && !open(r) ? '<span class="firm-unread" title="New messages"></span>' : '');
    const rooms = st.rooms.filter((r) => !r.dm).map((r) => `
      <button type="button" class="firm-room${open(r) ? ' active' : ''}" data-room="${esc(r.id)}">
        <span class="firm-hash" aria-hidden="true">#</span><span class="firm-room-name">${esc(r.name || 'room')}</span>${dot(r)}
      </button>`).join('');
    const person = (p, label) => {
      const dm = dmFor(st.rooms, p.id);
      return `
      <button type="button" class="firm-person${open(dm) ? ' active' : ''}" data-direct="${esc(p.id)}" title="Message ${esc(p.name)}">
        <span class="firm-avatar sm${p.agent ? ' agent' : ''}">${p.agent ? 'M' : esc(initial(p.name))}</span><span class="firm-room-name">${esc(label || p.name)}</span>${dot(dm)}
      </button>`;
    };
    const mine = st.people.find((p) => p.agent && st.me && p.id === st.me.agent_id);
    const others = st.people.filter((p) => !p.me && p !== mine);
    const html = `
      <div class="section-label">Rooms</div>
      <div class="firm-list">${rooms}</div>
      <div class="section-label">People</div>
      <div class="firm-list">${others.filter((p) => !p.agent).map((p) => person(p)).join('')}</div>
      <div class="section-label">Modestys</div>
      <div class="firm-list">${mine ? person(mine, 'Your Modesty') : ''}${others.filter((p) => p.agent).map((p) => person(p)).join('')}</div>`;
    if (html === st.sideSig && el.childElementCount) return;
    st.sideSig = html;
    el.innerHTML = html;
  }

  async function onSideClick(ev) {
    const room = ev.target.closest('[data-room]');
    if (room) { openRoom(room.dataset.room); return; }
    const person = ev.target.closest('[data-direct]');
    if (!person) return;
    const known = dmFor(st.rooms, person.dataset.direct);
    if (known) { openRoom(known.id); return; }
    try {
      const d = await source.direct(person.dataset.direct);
      if (!d.id) throw new Error('no room');
      await loadList();
      openRoom(d.id);
    } catch {
      toast('That conversation did not open. Try again.');
    }
  }

  // ── The view ─────────────────────────────────────────────────────────────

  const ICON = {
    clip: '<path d="M12.8 7.4l-5 5a3 3 0 01-4.300-4.300l5.400-5.400a2 2 0 012.900 2.900l-5.300 5.300a1 1 0 01-1.500-1.500l4.700-4.700" />',
    smile: '<circle cx="8" cy="8" r="5.8"/><path d="M5.500 9.400c1.200 1.700 3.800 1.700 5 0M6 6.300v.1M10 6.300v.1"/>',
    reply: '<path d="M6.500 4L2.800 7.600l3.700 3.600M3 7.600h6.200c2.400 0 4 1.500 4 4"/>',
    thread: '<path d="M2.500 3.500h11v7h-6l-3 2.500v-2.500h-2zM5.300 6.200h5.400M5.300 8.200h3.400"/>',
    send: '<path d="M8 13V3M3.5 7.5L8 3l4.5 4.5"/>',
    close: '<path d="M4 4l8 8M12 4l-8 8"/>',
    file: '<path d="M4 2h5l3 3v9H4zM9 2v3h3"/>',
  };
  const icon = (name) => `<svg viewBox="0 0 16 16" width="15" height="15" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">${ICON[name]}</svg>`;

  const composerHtml = (kind) => `
    <form class="firm-composer" data-kind="${kind}">
      <div class="firm-draft-reply hidden"></div>
      <div class="firm-draft-files hidden"></div>
      <div class="firm-draft-row">
        <div class="firm-to-wrap">
          <button type="button" class="firm-to" aria-haspopup="listbox"></button>
          <div class="firm-menu firm-to-menu hidden" role="listbox"></div>
        </div>
        <textarea rows="1" aria-label="Message"></textarea>
        <button type="button" class="firm-tool" data-tool="files" title="Attach files" aria-label="Attach files">${icon('clip')}</button>
        <button type="button" class="firm-tool" data-tool="emoji" title="Emoji" aria-label="Emoji">${icon('smile')}</button>
        <button type="submit" class="firm-send" title="Send (Enter)" aria-label="Send">${icon('send')}</button>
      </div>
      <input type="file" multiple hidden />
    </form>`;

  const form = (kind) => view()?.querySelector(`.firm-composer[data-kind="${kind}"]`);

  function mount() {
    const v = view();
    if (!v || st.mounted) return;
    v.innerHTML = `
      <div class="firm-shell">
        <nav class="firm-col" id="firm-col" aria-label="Rooms and people"></nav>
        <div class="firm-main" data-drop="main">
          <header class="firm-head"><h2 id="firm-title"></h2><span id="firm-topic"></span></header>
          <div class="firm-timeline" id="firm-timeline" role="log" aria-live="polite"></div>
          ${composerHtml('main')}
        </div>
        <section class="firm-thread hidden" id="firm-thread" aria-label="Thread" data-drop="thread">
          <header class="firm-head"><h2>Thread</h2><button type="button" class="firm-tool" id="firm-thread-close" title="Close thread" aria-label="Close thread">${icon('close')}</button></header>
          <div class="firm-timeline" id="firm-thread-line" role="log" aria-live="polite"></div>
          ${composerHtml('thread')}
        </section>
        <aside class="firm-rail" id="firm-rail" aria-label="Hand-offs"></aside>
        <div class="firm-menu firm-emoji hidden" id="firm-emoji" role="menu" aria-label="Emoji"></div>
      </div>`;
    wireComposer('main');
    wireComposer('thread');
    v.querySelector('#firm-rail').addEventListener('click', onRailClick);
    v.querySelector('#firm-col').addEventListener('click', onSideClick);
    v.querySelector('#firm-timeline').addEventListener('click', onMessageClick);
    v.querySelector('#firm-thread-line').addEventListener('click', onMessageClick);
    v.querySelector('#firm-thread-close').addEventListener('click', () => openThread(null));
    v.querySelector('#firm-emoji').addEventListener('click', (e) => {
      const b = e.target.closest('[data-emoji]');
      if (!b || !st.onEmoji) return;
      const use = st.onEmoji;
      closeEmoji();
      use(b.dataset.emoji);
    });
    wireDrop(v);
    document.addEventListener('click', (e) => {
      if (!e.target.closest('.firm-to-wrap')) v.querySelectorAll('.firm-to-menu').forEach((m) => m.classList.add('hidden'));
      if (!e.target.closest('#firm-emoji, [data-tool="emoji"], [data-act="react"]')) closeEmoji();
    });
    st.mounted = true;
    renderComposer('main');
    renderComposer('thread');
  }

  // ── Writing ──────────────────────────────────────────────────────────────

  function wireComposer(kind) {
    const f = form(kind);
    const draft = drafts[kind];
    const input = f.querySelector('textarea');
    const picker = f.querySelector('input[type="file"]');
    f.addEventListener('submit', (e) => { e.preventDefault(); sendNow(kind); });
    input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); sendNow(kind); }
      if (e.key === 'Escape' && draft.reply) { draft.reply = null; renderComposer(kind); }
    });
    input.addEventListener('input', () => fitInput(input));
    input.addEventListener('paste', (e) => {
      const files = [...(e.clipboardData?.files || [])];
      if (files.length) { e.preventDefault(); addFiles(kind, files); }
    });
    picker.addEventListener('change', () => { addFiles(kind, [...picker.files]); picker.value = ''; });
    f.addEventListener('click', (e) => {
      const tool = e.target.closest('[data-tool]');
      if (tool?.dataset.tool === 'files') picker.click();
      if (tool?.dataset.tool === 'emoji') {
        openEmoji(tool, (emoji) => {
          input.setRangeText(emoji, input.selectionStart, input.selectionEnd, 'end');
          input.focus();
        });
      }
      const drop = e.target.closest('[data-drop-file]');
      if (drop) { draft.files.splice(Number(drop.dataset.dropFile), 1); renderComposer(kind); }
      if (e.target.closest('[data-drop-reply]')) { draft.reply = null; renderComposer(kind); }
      if (e.target.closest('.firm-to')) toggleToMenu(kind);
      const opt = e.target.closest('[data-to]');
      if (opt) {
        draft.to = st.people.find((p) => p.id === opt.dataset.to) || null;
        f.querySelector('.firm-to-menu').classList.add('hidden');
        renderComposer(kind);
        input.focus();
      }
    });
  }

  function fitInput(input) {
    input.style.height = 'auto';
    input.style.height = `${Math.min(input.scrollHeight, 160)}px`;
  }

  /**
   * Files dropped anywhere on this screen go to the thread when they land on it, and to the
   * room otherwise. The main window must not see these events: it would put its own
   * "drop to attach" cover over the app and never take it away again.
   */
  function wireDrop(v) {
    const mark = (area) => v.querySelectorAll('[data-drop]').forEach((a) => a.classList.toggle('dropping', a === area));
    for (const type of ['dragenter', 'dragover', 'dragleave', 'drop']) {
      v.addEventListener(type, (e) => {
        if (![...(e.dataTransfer?.types || [])].includes('Files')) return;
        e.preventDefault();
        e.stopPropagation();
        const area = e.target.closest?.('[data-drop]') || v.querySelector('[data-drop="main"]');
        if (type === 'dragover') mark(area);
        if (type === 'dragleave' && !v.contains(e.relatedTarget)) mark(null);
        if (type === 'drop') {
          mark(null);
          addFiles(area.dataset.drop, [...e.dataTransfer.files]);
        }
      });
    }
  }

  async function addFiles(kind, files) {
    const draft = drafts[kind];
    const spot = () => `${st.roomId}|${kind === 'thread' ? st.threadId : ''}`;
    const from = spot();
    await Promise.all(files.map(async (file) => {
      if (!file.size) { toast(`${file.name} is empty.`); return; }
      if (file.size > MAX_FILE_BYTES) { toast(`${file.name} is larger than 48 MB.`); return; }
      draft.uploads += 1;
      renderComposer(kind);
      try {
        const sent = await source.upload(file);
        // The person moved on to another conversation: the file does not follow them there.
        if (spot() === from) draft.files.push(sent);
      } catch {
        // Do not send without a file the person meant to send.
        draft.waiting = false;
        toast(`${file.name} was not attached. Try again.`);
      } finally {
        draft.uploads -= 1;
        if (draft.uploads === 0 && draft.waiting) sendNow(kind);
        renderComposer(kind);
      }
    }));
  }

  function toggleToMenu(kind) {
    const menu = form(kind)?.querySelector('.firm-to-menu');
    if (!menu) return;
    const opts = addressees(st.people, st.me).map((p) => `
      <button type="button" role="option" class="firm-opt" data-to="${esc(p.id)}">
        <span class="firm-avatar sm${p.agent ? ' agent' : ''}">${p.agent ? 'M' : esc(initial(p.name))}</span>${esc(p.name)}
      </button>`).join('');
    menu.innerHTML = `<button type="button" role="option" class="firm-opt" data-to="">Everyone in the room</button>${opts}`;
    menu.classList.toggle('hidden');
  }

  function renderComposer(kind) {
    const f = form(kind);
    if (!f) return;
    const draft = drafts[kind];
    const dm = currentRoom()?.dm;
    const to = f.querySelector('.firm-to');
    f.querySelector('.firm-to-wrap').classList.toggle('hidden', Boolean(dm));
    to.textContent = draft.to ? `@ ${draft.to.name}` : 'To everyone';
    to.classList.toggle('set', Boolean(draft.to));
    f.querySelector('textarea').placeholder = kind === 'thread' ? 'Reply in thread…' : dm ? `Message ${dm.name}…` : 'Ask a person or a Modesty…';
    const reply = f.querySelector('.firm-draft-reply');
    reply.classList.toggle('hidden', !draft.reply);
    reply.innerHTML = draft.reply
      ? `${icon('reply')}<span><b>${esc(draft.reply.name)}</b> ${esc(draft.reply.text || fileNames(draft.reply.files))}</span><button type="button" class="firm-x" data-drop-reply title="Do not reply" aria-label="Do not reply">${icon('close')}</button>`
      : '';
    const files = f.querySelector('.firm-draft-files');
    files.classList.toggle('hidden', !draft.files.length && !draft.uploads);
    files.innerHTML = draft.files.map((x, i) => `<span class="firm-file-chip">${icon('file')}<span>${esc(x.name)}</span><button type="button" class="firm-x" data-drop-file="${i}" title="Remove" aria-label="Remove ${esc(x.name)}">${icon('close')}</button></span>`).join('')
      + (draft.uploads ? `<span class="firm-file-chip is-busy">${draft.waiting ? 'Sends when attached' : `Attaching ${draft.uploads}`}…</span>` : '');
    f.querySelector('.firm-send').disabled = draft.busy || Boolean(draft.waiting);
  }

  // ── Emoji ────────────────────────────────────────────────────────────────

  function openEmoji(anchor, use) {
    const menu = view()?.querySelector('#firm-emoji');
    if (!menu) return;
    st.onEmoji = use;
    if (!menu.childElementCount) {
      menu.innerHTML = EMOJI.map((e) => `<button type="button" role="menuitem" data-emoji="${e}">${e}</button>`).join('');
    }
    menu.classList.remove('hidden');
    const a = anchor.getBoundingClientRect();
    const box = view().querySelector('.firm-shell').getBoundingClientRect();
    const left = Math.min(Math.max(a.right - box.left - menu.offsetWidth, 8), box.width - menu.offsetWidth - 8);
    const above = a.top - box.top - menu.offsetHeight - 6;
    menu.style.left = `${left}px`;
    menu.style.top = `${above > 4 ? above : a.bottom - box.top + 6}px`;
  }

  function closeEmoji() {
    st.onEmoji = null;
    view()?.querySelector('#firm-emoji')?.classList.add('hidden');
  }

  async function react(message, emoji) {
    const had = (message.reactions || []).find((r) => r.emoji === emoji);
    try {
      await source.react(st.roomId, message.id, emoji, had && had.mine);
      await loadMessages();
    } catch {
      toast('The reaction did not go through.');
    }
  }

  // ── Reading ──────────────────────────────────────────────────────────────

  function renderHead() {
    const r = currentRoom();
    const v = view();
    if (!v || !st.mounted) return;
    v.querySelector('#firm-title').textContent = r ? (r.dm ? r.dm.name : `# ${r.name || 'room'}`) : 'Firm';
    let about = r ? r.topic || '' : '';
    if (r && r.dm) about = r.dm.agent && r.dm.id !== st.me?.agent_id ? 'What you ask here waits for its owner to confirm' : 'Only the two of you';
    v.querySelector('#firm-topic').textContent = about;
    renderComposer('main');
  }

  function messageHtml(m, inThread) {
    const mention = currentRoom()?.dm ? null : (m.mentions || [])[0];
    const said = splitApproval(m.text);
    const answered = m.reply_to && m.reply_to !== m.thread ? st.messages.find((x) => x.id === m.reply_to) : null;
    const files = (m.files || []).map((f, i) => `
      <button type="button" class="firm-file" data-act="save" data-file="${i}" title="Save to Downloads and open">
        ${icon('file')}<span>${esc(f.name)}</span><small>${esc(sizeLabel(f.size))}</small>
      </button>`).join('');
    const reactions = (m.reactions || []).map((r) => `
      <button type="button" class="firm-reaction${r.mine ? ' mine' : ''}" data-act="toggle" data-emoji="${esc(r.emoji)}" title="${esc(r.names.join(', '))}">${esc(r.emoji)} <b>${r.names.length}</b></button>`).join('');
    return `
      <article class="firm-msg${m.agent ? ' agent' : ''}" data-id="${esc(m.id)}">
        <span class="firm-avatar${m.agent ? ' agent' : ''}" aria-hidden="true">${m.agent ? 'M' : esc(initial(m.name))}</span>
        <div class="firm-msg-body">
          ${answered ? `<div class="firm-quote">${icon('reply')}<span><b>${esc(answered.name)}</b> ${esc(answered.text || fileNames(answered.files))}</span></div>` : ''}
          <div class="firm-msg-who">${esc(m.name)}${m.agent ? '<span class="firm-tag">Agent</span>' : ''}<time>${esc(clock(m.ts))}</time></div>
          ${said.text || mention ? `<div class="firm-msg-text">${mention ? `<span class="firm-at">@${esc(mention.name)}</span> ` : ''}${esc(said.text)}</div>` : ''}
          ${said.step ? `<div class="firm-step">Waiting for an OK: <span>${esc(said.step)}</span></div>` : ''}
          ${files ? `<div class="firm-files">${files}</div>` : ''}
          ${reactions ? `<div class="firm-reactions">${reactions}</div>` : ''}
          ${!inThread && m.replies ? `<button type="button" class="firm-replies" data-act="thread">${m.replies} ${m.replies === 1 ? 'reply' : 'replies'}</button>` : ''}
        </div>
        <div class="firm-actions">
          ${QUICK.map((e) => `<button type="button" data-act="toggle" data-emoji="${e}" title="React ${e}">${e}</button>`).join('')}
          <button type="button" data-act="react" title="More emoji" aria-label="More emoji">${icon('smile')}</button>
          <button type="button" data-act="reply" title="Reply" aria-label="Reply">${icon('reply')}</button>
          ${inThread ? '' : `<button type="button" data-act="thread" title="Reply in a thread" aria-label="Reply in a thread">${icon('thread')}</button>`}
        </div>
      </article>`;
  }

  async function onMessageClick(ev) {
    const btn = ev.target.closest('[data-act]');
    const row = ev.target.closest('.firm-msg');
    if (!btn || !row) return;
    const m = st.messages.find((x) => x.id === row.dataset.id);
    if (!m) return;
    const act = btn.dataset.act;
    if (act === 'toggle') react(m, btn.dataset.emoji);
    if (act === 'react') openEmoji(btn, (emoji) => react(m, emoji));
    if (act === 'thread') openThread(m.thread || m.id);
    if (act === 'reply') {
      const kind = row.closest('#firm-thread') ? 'thread' : 'main';
      drafts[kind].reply = m;
      renderComposer(kind);
      form(kind)?.querySelector('textarea').focus();
    }
    if (act === 'save') {
      btn.disabled = true;
      try {
        const d = await source.save(m.files[Number(btn.dataset.file)]);
        const name = String(d.path || '').split(/[\\/]/).pop();
        if (typeof root.showToast === 'function') root.showToast(`Saved to Downloads: ${name}`, 'info');
        root.modestyDesktop?.openPath?.(d.path);
      } catch {
        toast('The file was not saved. Try again.');
      } finally {
        btn.disabled = false;
      }
    }
  }

  function fillLine(el, list, inThread, empty, stick) {
    const nearEnd = stick || el.scrollHeight - el.scrollTop - el.clientHeight < 80;
    el.innerHTML = list.length ? list.map((m) => messageHtml(m, inThread)).join('') : `<p class="firm-empty">${empty}</p>`;
    if (nearEnd) el.scrollTop = el.scrollHeight;
  }

  function renderTimeline() {
    const v = view();
    const tl = v?.querySelector('#firm-timeline');
    if (!tl) return;
    const sig = `${st.roomId}|${st.threadId || ''}|${JSON.stringify(st.messages)}`;
    if (sig === st.lastSig) return;
    const [oldRoom, oldThread] = st.lastSig.split('|');
    st.lastSig = sig;
    fillLine(tl, mainLine(st.messages), false, 'Nothing here yet. Say hello, or ask a Modesty for something.', oldRoom !== st.roomId);
    v.querySelector('#firm-thread').classList.toggle('hidden', !st.threadId);
    v.querySelector('#firm-rail').classList.toggle('hidden', Boolean(st.threadId));
    if (st.threadId) {
      fillLine(v.querySelector('#firm-thread-line'), threadLine(st.messages, st.threadId), true, 'No replies yet.', oldThread !== st.threadId);
    }
  }

  function openThread(id) {
    st.threadId = id;
    Object.assign(drafts.thread, { to: null, reply: null, files: [], waiting: false });
    renderComposer('thread');
    renderTimeline();
    if (id) form('thread')?.querySelector('textarea').focus();
  }

  function renderRail() {
    const rail = view()?.querySelector('#firm-rail');
    if (!rail) return;
    const approvals = st.waiting.approvals.map((a) => `
      <div class="firm-card" data-kind="approvals" data-id="${esc(a.id)}">
        <div class="firm-card-top"><span>Your Modesty needs an OK</span></div>
        <p class="firm-card-text">${esc(a.summary)}</p>
        <div class="firm-card-actions"><button type="button" class="firm-yes" data-approve="1">Allow</button><button type="button" class="firm-no" data-approve="0">Don't</button></div>
      </div>`).join('');
    const requests = st.waiting.requests.map((r) => `
      <div class="firm-card" data-kind="requests" data-id="${esc(r.id)}">
        <div class="firm-card-top"><span>${esc(r.from)} asks${r.room ? ` · ${esc(r.room)}` : ''}</span><time>${esc(ageLabel(r.age_secs))}</time></div>
        ${r.text ? `<p class="firm-card-text">${esc(r.text)}</p>` : ''}
        ${(r.files || []).map((f) => `<span class="firm-file-chip">${icon('file')}<span>${esc(f)}</span></span>`).join('')}
        <div class="firm-card-actions"><button type="button" class="firm-yes" data-approve="1">Do it</button><button type="button" class="firm-no" data-approve="0">Not now</button></div>
      </div>`).join('');
    const asked = askedByMe(st.messages, st.me && st.me.id).slice(0, 6);
    const askedHtml = asked.map((a) => `
      <div class="firm-card quiet is-${esc(a.state)}">
        <div class="firm-card-top"><span>${esc(a.to)}</span><time>${esc(clock(a.ts))}</time></div>
        <p class="firm-card-text">${esc(a.text)}</p>
        <div class="firm-card-state"><span class="firm-state-dot"></span>${esc(stateLabel(a))}</div>
        ${a.note ? `<p class="firm-card-note">${esc(a.note)}</p>` : ''}
      </div>`).join('');
    const n = waitingCount();
    const html = `
      <h3 class="firm-rail-title">Waiting on you<span>${n}</span></h3>
      ${n ? approvals + requests : '<p class="firm-empty sm">Nothing is waiting.</p>'}
      <h3 class="firm-rail-title">You asked<span>${asked.length}</span></h3>
      ${asked.length ? askedHtml : '<p class="firm-empty sm">Requests you send to a Modesty show here.</p>'}`;
    // Drawn again only when something changed, so a click or a selection is not lost.
    if (html === st.railSig) return;
    st.railSig = html;
    rail.innerHTML = html;
  }

  async function onRailClick(ev) {
    const btn = ev.target.closest('[data-approve]');
    const card = ev.target.closest('.firm-card[data-id]');
    if (!btn || !card) return;
    card.querySelectorAll('button').forEach((b) => { b.disabled = true; });
    try {
      await source.decide(card.dataset.kind, card.dataset.id, btn.dataset.approve === '1');
      st.waiting[card.dataset.kind] = st.waiting[card.dataset.kind].filter((x) => x.id !== card.dataset.id);
    } catch {
      toast('That did not go through. Try again.');
    }
    st.railSig = '';
    renderRail();
    renderSide();
  }

  // ── Loading ──────────────────────────────────────────────────────────────

  async function loadList() {
    try {
      const d = await source.list();
      st.configured = Boolean(d.configured);
      st.me = d.me || null;
      st.rooms = d.rooms || [];
      st.people = d.people || [];
      if (st.configured && !currentRoom()) {
        let saved = null;
        try { saved = localStorage.getItem(ROOM_KEY); } catch { /* ignore */ }
        const pick = st.rooms.find((r) => r.id === saved) || st.rooms.find((r) => r.name === 'work') || st.rooms[0];
        st.roomId = pick ? pick.id : null;
      }
    } catch {
      /* keep what is shown; the next tick tries again */
    }
    renderSide();
    if (isActive()) renderHead();
  }

  async function loadMessages() {
    if (!st.roomId) return;
    const roomId = st.roomId;
    try {
      const d = await source.messages(roomId);
      if (roomId !== st.roomId) return;
      st.messages = d.messages || [];
      const last = st.messages[st.messages.length - 1];
      if (last) saveRead(roomId, last.ts);
    } catch {
      return;
    }
    renderTimeline();
    renderRail();
  }

  async function loadWaiting() {
    try {
      const d = await source.waiting();
      st.waiting = { requests: d.requests || [], approvals: d.approvals || [] };
    } catch {
      return;
    }
    renderSide();
    if (isActive()) renderRail();
  }

  function openRoom(roomId) {
    st.roomId = roomId;
    st.messages = [];
    st.lastSig = '';
    st.threadId = null;
    for (const d of Object.values(drafts)) Object.assign(d, { to: null, reply: null, files: [], waiting: false });
    try { localStorage.setItem(ROOM_KEY, roomId); } catch { /* ignore */ }
    if (!isActive()) root.switchView('firm');
    else { renderHead(); renderTimeline(); renderRail(); renderSide(); loadMessages(); }
  }

  async function sendNow(kind) {
    const draft = drafts[kind];
    const input = form(kind)?.querySelector('textarea');
    const text = (input?.value || '').trim();
    // Still attaching: send as soon as the files are there.
    if (draft.uploads) { draft.waiting = true; renderComposer(kind); return; }
    draft.waiting = false;
    if ((!text && !draft.files.length) || !st.roomId || draft.busy) return;
    draft.busy = true;
    renderComposer(kind);
    try {
      const res = await source.send(st.roomId, {
        text,
        // A direct message to a Modesty is always a request to it.
        to: draft.to ? draft.to.id : currentRoom()?.dm?.agent ? currentRoom().dm.id : null,
        reply_to: draft.reply ? draft.reply.id : null,
        thread: kind === 'thread' ? st.threadId : null,
        files: draft.files,
      });
      if (!res.ok) throw new Error(String(res.status));
      input.value = '';
      fitInput(input);
      Object.assign(draft, { to: null, reply: null, files: [] });
      await loadMessages();
      const line = view()?.querySelector(kind === 'thread' ? '#firm-thread-line' : '#firm-timeline');
      if (line) line.scrollTop = line.scrollHeight;
    } catch {
      toast('The message was not sent. Try again.');
    } finally {
      draft.busy = false;
      renderComposer(kind);
    }
  }

  async function tick() {
    st.tick += 1;
    if (document.hidden) return;
    if (!st.configured) {
      if (st.tick % 12 === 1) await loadList();
      return;
    }
    await loadWaiting();
    if (st.tick % LIST_EVERY === 0) await loadList();
    if (isActive()) await loadMessages();
  }

  function onViewChange(name) {
    if (name === 'firm') {
      mount();
      renderHead();
      renderTimeline();
      renderRail();
      loadMessages();
    }
    renderSide();
  }

  loadList().then(() => { if (st.configured) loadWaiting(); });
  setInterval(tick, TICK_MS);

  root.StudioModules = root.StudioModules || {};
  root.StudioModules.FirmView = Object.assign({}, pure, { onViewChange, reload: loadList });
})(typeof globalThis !== 'undefined' ? globalThis : this);
