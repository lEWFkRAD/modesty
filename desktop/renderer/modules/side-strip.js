/* Modesty Desktop — the strip at the side.
 * Every place has its own button that is always there: Chats, Pieces, People,
 * Firm (when this computer belongs to a firm), Tools, and Find and Settings at
 * the bottom. What runs and the websites are
 * rows in Tools; the strip itself only says when Modesty waits for an OK.
 * It is as narrow as its pictures; a name shows when its button is pointed at.
 *
 * The list of chats stands under headings: a day while a chat is fresh, then its
 * month. Only Main and other people have a picture. A chat that was never used is
 * not shown, but it is not deleted either.
 *
 * The strip owns no data. It reads the chats from the host, what runs from the
 * panels that already poll for it, and people from window.StudioModules.People
 * when that is loaded (without it the People button and the filters stay away):
 *   isThere(), unread(), rows(), open(route), startNew(anchor)
 * and the host event 'people:changed'.
 */
(() => {
  'use strict';

  const CHATS_OPEN_KEY = 'modesty_chats_open';
  const NARROW = '(max-width: 1000px)';
  const SETTINGS_VIEWS = new Set(['settings', 'abilities', 'appearance', 'memory', 'rsi', 'gateways', 'plugins', 'audit', 'approvals', 'devices', 'about']);

  const ICONS = {
    chats: '<path d="M3 3.500h10A1.500 1.500 0 0114.500 5v6a1.500 1.500 0 01-1.500 1.500H6.500L3 15v-2.500A1.500 1.500 0 011.500 11V5A1.500 1.500 0 013 3.500z"/>',
    pieces: '<rect x="2" y="2.300" width="5" height="5" rx="1"/><rect x="9" y="2.300" width="5" height="5" rx="1"/><rect x="2" y="9" width="5" height="5" rx="1"/><rect x="9" y="9" width="5" height="5" rx="1"/>',
    people: '<circle cx="6" cy="5.500" r="2.200"/><path d="M2 13.200c0-2.400 1.700-3.900 4-3.900s4 1.500 4 3.900M10.700 3.600a2 2 0 010 3.900M12 9.700c1.300.500 2.100 1.700 2.100 3.500"/>',
    firm: '<rect x="2.6" y="2.2" width="10.8" height="11.6" rx="1"/><path d="M5.600 5.200h1.400M9 5.200h1.400M5.600 8h1.400M9 8h1.400M6.700 13.800v-2.800h2.600v2.800"/>',
    tools: '<path d="M2.800 13.200l5.400-5.400M7.600 5.200a3.100 3.100 0 014.300-2.900L10 4.200 11.800 6l1.900-1.900a3.100 3.100 0 01-4.300 3.900"/>',
    find: '<circle cx="7" cy="7" r="4.600"/><path d="M10.500 10.500L14 14"/>',
    plus: '<path d="M8 3.200v9.600M3.200 8h9.600"/>',
    split: '<rect x="2" y="2.800" width="12" height="10.400" rx="1.300"/><path d="M8 2.800v10.400"/>',
    rename: '<path d="M10.900 2.700l2.400 2.400-7.600 7.600-3 .600.600-3zM9.300 4.300l2.400 2.400"/>',
    remove: '<path d="M2.800 4.300h10.400M6.300 4.300V2.700h3.400v1.600M4.200 4.300l.600 9h6.400l.600-9M6.700 6.800v4M9.300 6.800v4"/>',
    settings: '<circle cx="8" cy="8" r="2.200"/><path d="M8 1.900v1.700M8 12.400v1.700M1.900 8h1.700M12.400 8h1.700M3.700 3.700l1.200 1.200M11.100 11.100l1.200 1.200M12.300 3.700l-1.200 1.200M4.900 11.100l-1.200 1.200"/>',
  };
  const icon = (name, size = 19) => `<svg viewBox="0 0 16 16" width="${size}" height="${size}" fill="none" stroke="currentColor" stroke-width="1.350" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${ICONS[name]}</svg>`;

  const PLACES = [
    { id: 'chats', label: 'Chats', keys: 'Ctrl+B' },
    { id: 'pieces', label: 'Pieces', keys: 'Ctrl+Shift+A' },
    { id: 'people', label: 'People' },
    { id: 'firm', label: 'Firm' },
    { id: 'tools', label: 'Tools', deck: true },
    { id: 'find', label: 'Find', keys: 'Ctrl+K', low: true },
    { id: 'settings', label: 'Settings', low: true },
  ];

  const mods = () => window.StudioModules || {};
  // `press` names the control that already does the work; it also says whether the tool is on.
  // `there` leaves a tool out where it cannot work.
  const TOOLS = [
    { group: 'Yours', id: 'running', label: "What's running", run: () => showDeck('running', true) },
    { group: 'Yours', id: 'websites', label: 'My websites', keys: 'Ctrl+Shift+S', run: () => mods().SitesPanel?.open?.() },
    { group: 'With this chat', id: 'split', label: 'Two chats at once', keys: 'Ctrl+Shift+D', chat: true, run: () => mods().SplitChat?.toggle?.() },
    { group: 'With this chat', id: 'inspector', label: 'Changes and steps', keys: 'Ctrl+\\', chat: true, press: '#split-toggle-btn' },
    { group: 'With this chat', id: 'preview', label: 'Live preview', keys: 'Ctrl+Shift+W', chat: true, press: '#build-watch-toggle-btn' },
    { group: 'Do something', id: 'voice', label: 'Talk to Modesty', keys: 'Ctrl+Shift+V', chat: true, press: '#desktop-mic-btn', there: () => mods().VoiceSight?.canListen?.() },
    { group: 'Do something', id: 'sight', label: 'Eye and hand', keys: 'Ctrl+Shift+E', chat: true, press: '#desktop-sight-btn' },
    { group: 'Do something', id: 'reader', label: 'Read a document', keys: 'Ctrl+Shift+O', chat: true, run: () => mods().DocumentReader?.open?.() },
    { group: 'This computer', id: 'computers', label: 'Connected computers', run: () => mods().PeersPanel?.open?.() },
    { group: 'This computer', id: 'autoexec', label: 'Act without asking', press: '#auto-exec-btn', says: (on) => (on ? 'On' : 'Off') },
    { group: 'This computer', id: 'auditseal', label: 'Check the log', press: '#audit-seal-pill' },
  ];

  /* ── Worked out apart from the page, so it can be tested ─────────────── */

  const num = (v) => Math.max(0, Number(v) || 0);

  /** What runs, in plain words. `count` and `ask` (Modesty waits for an OK) make the note of the row in Tools. */
  function runningState({ helpers = {}, jobs = {}, background = 0, approvals = 0 } = {}) {
    const working = num(helpers.running), paused = num(helpers.paused);
    const going = num(jobs.running), waiting = num(jobs.awaiting_approval), stuck = num(jobs.blocked), parked = num(jobs.parked);
    const ask = num(approvals) + waiting;
    const first = (...pairs) => (pairs.find(([n]) => n > 0) || [0, ''])[1];
    const count = working + paused + going + waiting + num(background);
    return {
      count,
      ask,
      note: ask ? 'Needs your OK' : count ? String(count) : 'Nothing',
      rows: [
        { id: 'helpers', label: 'Helpers', note: first([working, `${working} working`], [paused, `${paused} paused`]) || 'None', on: working + paused > 0 },
        { id: 'jobs', label: 'Long tasks', note: first([waiting, `${waiting} waiting for you`], [going, `${going} working`], [stuck, `${stuck} stuck`], [parked, `${parked} paused`]) || 'None', on: going + waiting > 0 },
        { id: 'background', label: 'Commands in the background', note: num(background) ? `${num(background)} working` : 'None', on: num(background) > 0 },
        { id: 'approvals', label: 'Needs your OK', note: num(approvals) ? String(num(approvals)) : 'Nothing', on: num(approvals) > 0 },
      ],
    };
  }

  /** "3:27 PM" today, "Yesterday", "Sun" within a week, then "Dec 3". */
  function shortTime(at, now = new Date()) {
    const d = new Date(at);
    if (!at || Number.isNaN(d.getTime())) return '';
    const day = (x) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
    const days = Math.round((day(now) - day(d)) / 86400000);
    if (days <= 0) return d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
    if (days === 1) return 'Yesterday';
    if (days < 7) return d.toLocaleDateString([], { weekday: 'short' });
    return d.toLocaleDateString([], { month: 'short', day: 'numeric', ...(d.getFullYear() === now.getFullYear() ? {} : { year: 'numeric' }) });
  }

  const midnight = (x) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const daysAgo = (at, now) => Math.round((midnight(now) - midnight(new Date(at))) / 86400000);

  /** The heading a chat stands under: a day while it is fresh, then the month. */
  function dayGroup(at, now = new Date()) {
    const d = new Date(at);
    if (!at || Number.isNaN(d.getTime())) return 'Older';
    const days = daysAgo(at, now);
    if (days <= 0) return 'Today';
    if (days === 1) return 'Yesterday';
    if (days < 7) return 'Last 7 days';
    return d.toLocaleDateString([], { month: 'long', ...(d.getFullYear() === now.getFullYear() ? {} : { year: 'numeric' }) });
  }

  /** The time in a row. Its heading already says "Yesterday", so the row says at what time. */
  function rowTime(at, now = new Date()) {
    const d = new Date(at);
    if (!at || Number.isNaN(d.getTime())) return '';
    return daysAgo(at, now) === 1 ? d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' }) : shortTime(at, now);
  }

  /** A name without the marks of the text it was taken from: "## Status" is "Status". */
  function plainTitle(title) {
    const words = String(title || '').trim();
    const plain = words
      .replace(/^(?:#{1,6}|>|[-*+])\s+/, '')
      .replace(/(\*\*|`)(?=\S)(.+?)\1/g, '$2')
      .trim();
    return plain || words;
  }

  /** One list, Main first and then the newest. A project stands under its team.
   *  A chat that was opened and never used stays out, unless its id is in `keep`. */
  function chatRows(sessions = [], people = [], { filter = 'all', query = '', keep = [] } = {}) {
    const kept = new Set(keep);
    const unnamed = (s) => { const t = (s.title || '').trim(); return !t || t === 'New session' || t === 'New chat'; };
    const unused = (s) => s.main !== true && s.message_count === 0 && unnamed(s) && !kept.has(s.id);
    const words = query.trim().toLowerCase();
    const fits = (r) => !words || `${r.title || ''} ${r.line || ''}`.toLowerCase().includes(words);
    const own = filter === 'all' || filter === 'modesty'
      ? sessions.filter((s) => !unused(s)).map((s) => {
        return {
          kind: 'modesty', id: s.id, main: s.main === true, at: Date.parse(s.updated_at) || 0,
          title: s.main === true ? 'Modesty' : (unnamed(s) ? 'New chat' : plainTitle(s.title)),
          line: (s.last_line || '').trim(), origin: typeof s.origin === 'string' ? s.origin.trim() : '',
        };
      })
      : [];
    const wanted = { all: () => true, people: (k) => k === 'person', teams: (k) => k !== 'person', modesty: () => false }[filter] || (() => true);
    const others = people.filter((r) => wanted(r.kind));
    const teams = new Set(others.filter((r) => r.kind === 'team').map((r) => r.id));
    const under = new Map();
    const top = [];
    for (const r of others) {
      if (r.kind === 'project' && teams.has(r.parent)) under.set(r.parent, [...(under.get(r.parent) || []), r]);
      else top.push(r);
    }
    const newest = (a, b) => (b.at || 0) - (a.at || 0);
    const out = [];
    const shown = [...own, ...top].sort((a, b) => Number(Boolean(b.main)) - Number(Boolean(a.main)) || newest(a, b));
    for (const r of shown) {
      const inside = r.kind === 'team' ? (under.get(r.id) || []).filter((p) => fits(p) || fits(r)).sort(newest) : [];
      // The gateway has already searched Modesty's own chats, also inside them.
      if (r.kind !== 'modesty' && !fits(r) && !inside.length) continue;
      out.push(r, ...inside.map((p) => ({ ...p, nested: true })));
    }
    return out;
  }

  /** Which button is lit for the page that is open. */
  function placeOf(view) {
    if (view === 'work') return 'pieces';
    if (view === 'people') return 'people';
    if (view === 'firm') return 'firm';
    if (SETTINGS_VIEWS.has(view)) return 'settings';
    return 'chats';
  }

  const pure = { runningState, shortTime, dayGroup, rowTime, plainTitle, chatRows, placeOf, PLACES, TOOLS };
  if (typeof module !== 'undefined' && module.exports) { module.exports = pure; return; }

  /* ── The page ────────────────────────────────────────────────────────── */

  let host = null;
  let nav = null, deck = null, panel = null, listEl = null;
  let openDeck = '';
  let filter = 'all';
  let lastSettings = 'settings';
  let lastList = '';
  let frame = 0;
  let holdClick = false;

  const $ = (sel, root = document) => root.querySelector(sel);
  const esc = (s) => window.PanelShell.escHtml(s);
  const people = () => { const p = mods().People; return p?.isThere?.() ? p : null; };
  const view = () => document.body.dataset.activeView || 'chat';
  const key = (id) => nav.querySelector(`[data-place="${id}"]`);
  const realRow = (id) => [...document.querySelectorAll('#sessions .session-item')].find((n) => n.dataset.sessionId === id);
  const isNarrow = () => window.matchMedia(NARROW).matches;
  const chatsOpen = () => document.body.classList.contains('chats-open');

  function showChats(open, { keep = true } = {}) {
    document.body.classList.toggle('chats-open', open);
    // A narrow window shows the list over the chat for a moment; that is not a choice to remember.
    if (keep && !isNarrow()) localStorage.setItem(CHATS_OPEN_KEY, open ? '1' : '0');
    if (open) renderList(true);
    sync();
  }

  function toggleChats() {
    if (view() === 'chat' || view() === 'people') showChats(!chatsOpen());
    else host.switchView('chat');
  }

  const go = (id) => ({
    chats: toggleChats,
    pieces: () => host.switchView(view() === 'work' ? 'chat' : 'work'),
    people: () => people()?.open?.(),
    find: () => mods().Omnibox?.toggle?.(),
    firm: () => host.switchView(view() === 'firm' ? 'chat' : 'firm'),
    settings: () => host.switchView(lastSettings),
  }[id]);

  function press(id) {
    // In a narrow window the open list would lie on top of the place just chosen.
    if (id !== 'chats' && chatsOpen() && isNarrow()) showChats(false, { keep: false });
    if (PLACES.find((p) => p.id === id)?.deck) { showDeck(openDeck ? '' : id); return; }
    showDeck('');
    go(id)?.();
  }

  /* ── Tools, and what runs ────────────────────────────────────────────── */

  const readRunning = () => runningState({
    helpers: mods().SubagentsPanel?.summary?.(),
    jobs: mods().JobsPanel?.summary?.(),
    background: mods().HarnessErgonomics?.activeTasks?.(),
    approvals: $('#approval-count')?.classList.contains('hidden') ? 0 : $('#approval-count')?.textContent,
  });

  const isOn = (el) => Boolean(el) && (el.getAttribute('aria-pressed') === 'true' || ['on', 'active', 'speaking'].some((c) => el.classList.contains(c)));

  const row = (id, label, note, on, noteOnly = false) => `<button type="button" class="side-item${on ? ' is-on' : ''}" role="menuitem" tabindex="-1" data-item="${id}"><span>${esc(label)}</span>${note ? `<span class="side-note${noteOnly ? ' is-keys' : ''}">${esc(note)}</span>` : ''}</button>`;

  function runningRow() {
    const run = readRunning();
    return row('running', "What's running", run.note, run.count > 0 || run.ask > 0);
  }

  function deckHtml(id) {
    if (id === 'running') return `<button type="button" class="side-item side-back" role="menuitem" tabindex="-1" data-item="back">‹ Tools</button>${readRunning().rows.map((r) => row(r.id, r.label, r.note, r.on)).join('')}`;
    let group = '';
    const items = TOOLS.filter((t) => !t.there || t.there()).map((t) => {
      const head = t.group === group ? '' : `<div class="side-group" role="presentation">${esc(t.group)}</div>`;
      group = t.group;
      if (t.id === 'running') return head + runningRow();
      const on = t.id === 'split' ? Boolean(mods().SplitChat?.isOpen?.()) : isOn($(t.press || '#none'));
      return head + row(t.id, t.label, t.says ? t.says(on) : t.keys, on, !t.says);
    }).join('');
    const mode = window.ModestyOutputMode?.getOutputMode?.() || document.body.dataset.outputMode || 'standard';
    const plain = window.ModestyOutputMode?.getPlainReplyStyle?.() ?? true;
    return `${items}
      <div class="side-foot">
        <div class="side-group" id="side-answers-label">Answers</div>
        <div class="m01-effort-seg m01-output-seg" id="m01-output-mode-seg" role="radiogroup" aria-labelledby="side-answers-label">
          ${[['plain', 'Plain'], ['standard', 'Standard'], ['technical', 'Technical']].map(([m, label]) => `<button type="button" class="m01-ef-btn${m === mode ? ' is-active' : ''}" data-m01-output-mode="${m}" role="radio" aria-checked="${m === mode}">${label}</button>`).join('')}
        </div>
        <label class="m01-output-toggle"><input type="checkbox" id="m01-plain-reply-style"${plain ? ' checked' : ''} /><span>Short, plain sentences</span></label>
      </div>`;
  }

  /** The list of tools stays as it is while it is open; only this row follows what runs. */
  function renderRunningRow() {
    const html = runningRow();
    if (html === deck.dataset.html) return;
    const old = deck.querySelector('[data-item="running"]');
    const had = old === document.activeElement;
    old.outerHTML = html;
    deck.dataset.html = html;
    if (had) deck.querySelector('[data-item="running"]').focus();
  }

  function renderRunning() {
    const html = deckHtml('running');
    if (html === deck.dataset.html) return;
    const at = document.activeElement?.closest?.('#side-deck .side-item')?.dataset.item;
    deck.innerHTML = html;
    deck.dataset.html = html;
    if (at) deck.querySelector(`[data-item="${at}"]`)?.focus();
  }

  function showDeck(id, focus = false) {
    openDeck = id;
    key('tools').setAttribute('aria-expanded', String(Boolean(id)));
    deck.classList.toggle('hidden', !id);
    if (!id) return;
    deck.setAttribute('aria-label', id === 'running' ? "What's running" : 'Tools');
    deck.innerHTML = deckHtml(id);
    delete deck.dataset.html;
    const from = key('tools').getBoundingClientRect();
    deck.style.left = `${Math.round(from.right + 6)}px`;
    deck.style.top = `${Math.round(Math.max(8, Math.min(from.top, window.innerHeight - deck.offsetHeight - 8)))}px`;
    if (focus) deck.querySelector('.side-item')?.focus();
  }

  function runItem(id) {
    const from = openDeck;
    showDeck('');
    if (from === 'running') {
      if (id === 'back') { showDeck('tools'); deck.querySelector('[data-item="running"]').focus(); }
      else if (id === 'helpers') mods().SubagentsPanel?.open?.();
      else if (id === 'jobs') mods().JobsPanel?.open?.();
      else if (id === 'approvals') host.switchView('approvals');
      // The list closes on any click outside it, this one included.
      else setTimeout(() => mods().HarnessErgonomics?.openTasksPopover?.(), 0);
      return;
    }
    const tool = TOOLS.find((t) => t.id === id);
    if (!tool) return;
    if (tool.chat && view() !== 'chat') host.switchView('chat');
    if (tool.run) tool.run(); else $(tool.press)?.click();
  }

  /* ── The list of chats ───────────────────────────────────────────────── */

  const mark = '<span class="side-face is-modesty side-mark" aria-hidden="true"><img class="brand-icon brand-icon-dark" src="assets/app-icon-dark-256.png" alt="" /><img class="brand-icon brand-icon-light" src="assets/app-icon-light-256.png" alt="" /></span>';

  /** Only Main and other people have a face. A list where every row has the same one says nothing with it. */
  function faceHtml(r) {
    if (r.main) return mark;
    if (r.kind === 'modesty') return '';
    return r.avatar || `<span class="side-face is-${esc(r.kind)}" aria-hidden="true">${esc((r.title || '?').trim().charAt(0).toUpperCase())}</span>`;
  }

  const actHtml = (id, title, label, more = '') => `<button type="button" class="side-act${more}" data-act="${id}" title="${title}" aria-label="${esc(label)}">${icon(id, 15)}</button>`;

  function rowHtml(r, active) {
    const acts = r.kind !== 'modesty' ? '' : `<span class="side-acts">${actHtml('split', 'Open next to this chat', `Open ${r.title} next to this chat`)}${r.main ? '' : actHtml('rename', 'Rename', `Rename ${r.title}`) + actHtml('remove', 'Delete', `Delete ${r.title}`, ' is-danger')}</span>`;
    const line = r.running ? 'Working on it' : r.line;
    const state = [active && 'is-active', r.main && 'is-main', r.nested && 'is-nested', r.running && 'is-running', r.badge && 'is-unread'].filter(Boolean).map((c) => ` ${c}`).join('');
    return `<li class="side-row${state}" data-kind="${esc(r.kind)}" data-id="${esc(r.id)}">
      <button type="button" class="side-open"${active ? ' aria-current="true"' : ''}>
        <span class="side-head">${faceHtml(r)}<span class="side-title" title="${esc(r.title)}">${esc(r.title)}</span><span class="side-when">${esc(r.origin || rowTime(r.at))}</span></span>
        ${line || r.badge ? `<span class="side-sub"><span class="side-line">${esc(line || '')}</span>${r.badge ? `<b class="side-badge">${esc(r.badge)}</b>` : ''}</span>` : ''}
      </button>${acts}</li>`;
  }

  /** The rows, with a heading where a new day or month begins. A project stays with its team. */
  function listHtml(rows, current) {
    let group = '';
    return rows.map((r) => {
      const next = r.main ? '' : r.nested ? group : dayGroup(r.at);
      const head = next === group ? '' : `<li class="side-day">${esc(next)}</li>`;
      group = next;
      return head + rowHtml(r, `${r.kind}:${r.id}` === current);
    }).join('');
  }

  function renderList(force = false) {
    if (!chatsOpen() || (!force && listEl.querySelector('.side-rename'))) return;
    const folk = people();
    panel.querySelector('.side-filters').classList.toggle('hidden', !folk);
    if (!folk) filter = 'all';
    const query = panel.querySelector('.m01-sess-search-input').value;
    const current = view() === 'people' ? document.body.dataset.peopleOpen : `modesty:${host.getSessionId() || ''}`;
    const running = new Set([...document.querySelectorAll('#sessions .session-item.running')].map((n) => n.dataset.sessionId));
    // A new chat has no messages yet. It shows while it is open here, beside this one, or at work.
    const keep = [host.getSessionId(), ...running, ...(mods().SplitChat?.openIds?.() || [])].filter(Boolean);
    const rows = chatRows(host.getSessions() || [], folk?.rows?.() || [], { filter, query, keep })
      .map((r) => ({ ...r, running: r.kind === 'modesty' && running.has(r.id) }));
    const html = listHtml(rows, current)
      || `<li class="side-empty">${query.trim() ? 'No chat found' : 'No chats yet'}</li>`;
    if (!force && html === lastList) return;
    lastList = html;
    const top = listEl.scrollTop;
    const focused = document.activeElement?.closest?.('.side-row')?.dataset;
    const again = focused && listEl.contains(document.activeElement) ? { ...focused } : null;
    listEl.innerHTML = html;
    listEl.scrollTop = top;
    if (again) [...listEl.children].find((n) => n.dataset.id === again.id && n.dataset.kind === again.kind)?.querySelector('.side-open')?.focus();
  }

  function openRow(kind, id) {
    if (isNarrow()) showChats(false, { keep: false });
    if (kind !== 'modesty') { people()?.open?.({ kind, id }); return; }
    if (view() !== 'chat') host.switchView('chat');
    realRow(id)?.click();
  }

  function rename(li) {
    const id = li.dataset.id;
    const was = li.querySelector('.side-title').textContent;
    const field = document.createElement('input');
    field.className = 'side-rename m01-sess-search-input';
    field.value = was;
    field.setAttribute('aria-label', 'New name');
    li.replaceChildren(field);
    field.focus();
    field.select();
    let done = false;
    const finish = async (save) => {
      if (done) return;
      done = true;
      const title = field.value.trim();
      if (save && title && title !== was) {
        const r = await host.apiFetch(`/api/sessions/${encodeURIComponent(id)}`, {
          method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ title }),
        }).catch(() => null);
        if (!r?.ok) host.showToast('The name could not be changed.', 'warn');
        await host.refreshSessions(true);
      }
      renderList(true);
    };
    field.onkeydown = (e) => {
      if (e.key !== 'Enter' && e.key !== 'Escape') return;
      e.preventDefault();
      e.stopPropagation();
      finish(e.key === 'Enter');
    };
    field.onblur = () => finish(true);
  }

  function onListClick(e) {
    const li = e.target.closest('.side-row');
    if (!li || holdClick) { holdClick = false; return; }
    const act = e.target.closest('[data-act]')?.dataset.act;
    if (act === 'rename') rename(li);
    else if (act === 'split') { if (view() !== 'chat') host.switchView('chat'); mods().SplitChat?.open?.(li.dataset.id, li.querySelector('.side-title').textContent); }
    else if (act === 'remove') {
      // A chat is gone for good, so the first press only asks.
      const b = e.target.closest('[data-act]');
      if (b.classList.contains('is-asking')) { realRow(li.dataset.id)?.querySelector('.sess-act-btn.del')?.click(); return; }
      b.classList.add('is-asking');
      b.textContent = 'Delete?';
      b.addEventListener('blur', () => { b.classList.remove('is-asking'); b.innerHTML = icon('remove', 15); }, { once: true });
      b.focus();
    } else if (e.target.closest('.side-open')) openRow(li.dataset.kind, li.dataset.id);
  }

  // A chat can be dragged from the list onto the page, to open it beside the other.
  function onListDrag(e) {
    const li = e.target.closest('.side-row[data-kind="modesty"]');
    if (e.button !== 0 || !li || e.target.closest('[data-act], input')) return;
    const stop = () => ['pointermove', 'pointerup', 'pointercancel'].forEach((t, i) => window.removeEventListener(t, i ? stop : move, true));
    const move = (ev) => {
      if (Math.hypot(ev.clientX - e.clientX, ev.clientY - e.clientY) < 6) return;
      stop();
      holdClick = true;
      setTimeout(() => { holdClick = false; }, 200);
      mods().SplitChat?.startPointerDrag?.({ kind: 'session', id: li.dataset.id, title: li.querySelector('.side-title')?.textContent || 'Chat', clientX: ev.clientX, clientY: ev.clientY });
    };
    window.addEventListener('pointermove', move, true);
    window.addEventListener('pointerup', stop, true);
    window.addEventListener('pointercancel', stop, true);
  }

  /* ── Keeping it up to date ───────────────────────────────────────────── */

  function badge(id, text, ask = false) {
    const b = key(id).querySelector('.side-badge');
    b.textContent = text;
    b.classList.toggle('hidden', !text);
    b.classList.toggle('is-ask', ask);
  }

  function sync() {
    const now = view();
    if (SETTINGS_VIEWS.has(now)) lastSettings = now;
    const lit = placeOf(now);
    for (const p of PLACES) {
      const on = p.id === lit;
      key(p.id).classList.toggle('is-current', on);
      if (on) key(p.id).setAttribute('aria-current', 'page'); else key(p.id).removeAttribute('aria-current');
    }
    key('chats').setAttribute('aria-expanded', String(chatsOpen() && (lit === 'chats' || lit === 'people')));
    key('chats').classList.toggle('is-live', Boolean($('#sessions .session-item.running')));

    const run = readRunning();
    badge('tools', run.ask ? '!' : '', run.ask > 0);
    const tip = key('tools').querySelector('.side-tip');
    const says = run.ask ? 'Tools: Modesty needs your OK' : 'Tools';
    if (tip.textContent !== says) tip.textContent = says;

    const folk = people();
    key('people').classList.toggle('hidden', !folk);
    const unread = num(folk?.unread?.());
    badge('people', unread ? (unread > 99 ? '99+' : String(unread)) : '');
    // The Firm page (modules/firm-view.js) keeps its button in the hidden sidebar up to date.
    const firm = $('#nav-firm');
    const waits = $('#nav-firm-count');
    key('firm').classList.toggle('hidden', !firm || firm.classList.contains('hidden'));
    key('firm').classList.toggle('is-live', Boolean(firm?.classList.contains('has-unread')));
    badge('firm', waits && !waits.classList.contains('hidden') ? waits.textContent : '');
    badge('settings', $('#sidebar-update-badge') && !$('#sidebar-update-badge').classList.contains('hidden') ? '1' : '');

    const title = $('#header-title')?.textContent?.trim() || '';
    const name = $('#topbar-place');
    const words = !title || title === 'Chat' || title === 'Main' ? 'Modesty' : plainTitle(title);
    if (name && name.textContent !== words) name.textContent = words;
  }

  function later() {
    if (frame) return;
    frame = requestAnimationFrame(() => { frame = 0; sync(); renderList(); if (openDeck === 'running') renderRunning(); else if (openDeck) renderRunningRow(); });
  }

  function build() {
    const button = (p) => `<button type="button" class="side-key" data-place="${p.id}"${p.deck ? ' aria-haspopup="menu" aria-expanded="false"' : ''}>${icon(p.id, 18)}<span class="side-tip">${esc(p.label)}${p.keys ? `<i aria-hidden="true">${esc(p.keys)}</i>` : ''}</span><b class="side-badge hidden"></b></button>`;
    nav = document.createElement('nav');
    nav.className = 'side-strip';
    nav.id = 'side-strip';
    nav.setAttribute('aria-label', 'Places');
    nav.innerHTML = `<div class="side-logo side-mark" aria-hidden="true"><img class="brand-icon brand-icon-dark" src="assets/app-icon-dark-256.png" alt="" /><img class="brand-icon brand-icon-light" src="assets/app-icon-light-256.png" alt="" /></div>
      ${PLACES.filter((p) => !p.low).map(button).join('')}<div class="side-gap"></div>${PLACES.filter((p) => p.low).map(button).join('')}`;

    panel = document.createElement('section');
    panel.className = 'side-chats';
    panel.id = 'side-chats';
    panel.setAttribute('aria-label', 'Chats');
    panel.innerHTML = `<div class="side-top"><label class="side-search">${icon('find', 14)}<input type="search" class="m01-sess-search-input" placeholder="Find a chat" aria-label="Find a chat" /></label><button type="button" class="m01-sess-cta" data-new title="New chat (Ctrl+N)">${icon('plus', 14)}New</button></div>
      <div class="side-filters hidden" role="group" aria-label="Show">${[['all', 'All'], ['people', 'People'], ['teams', 'Teams'], ['modesty', 'Modesty']].map(([id, label]) => `<button type="button" data-filter="${id}" aria-pressed="${id === 'all'}">${label}</button>`).join('')}</div>
      <ul class="side-list"></ul>`;
    listEl = panel.querySelector('.side-list');

    deck = document.createElement('div');
    deck.className = 'side-deck hidden';
    deck.id = 'side-deck';
    deck.setAttribute('role', 'menu');

    const app = $('.app');
    app.prepend(nav, panel);
    document.body.appendChild(deck);
  }

  function wire() {
    nav.addEventListener('click', (e) => { const b = e.target.closest('[data-place]'); if (b) press(b.dataset.place); });
    nav.addEventListener('keydown', (e) => {
      const b = e.target.closest('[data-place]');
      if (!b) return;
      if (e.key === 'ArrowRight' && PLACES.find((p) => p.id === b.dataset.place)?.deck) { e.preventDefault(); showDeck(b.dataset.place, true); return; }
      const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
      if (!step) return;
      e.preventDefault();
      const all = [...nav.querySelectorAll('.side-key:not(.hidden)')];
      all[(all.indexOf(b) + step + all.length) % all.length].focus();
    });
    // The wheel steps through chats or settings pages, as it did on the old menus.
    nav.addEventListener('wheel', (e) => {
      const id = e.target.closest('[data-place]')?.dataset.place;
      const all = [...document.querySelectorAll({ chats: '#sessions .session-item', settings: '.subnav-tab' }[id] || '#none')];
      if (!all.length || (id === 'settings' && !SETTINGS_VIEWS.has(view()))) return;
      e.preventDefault();
      const at = Math.max(0, all.findIndex((n) => n.classList.contains('active')));
      all[(at + (e.deltaY > 0 ? 1 : -1) + all.length) % all.length].click();
    }, { passive: false });
    // The empty part of the strip moves the window, like the top bar.
    nav.addEventListener('mousedown', (e) => {
      if (e.button === 0 && !e.target.closest('button') && document.body.classList.contains('is-frameless')) window.modestyDesktop?.startDrag?.().catch(() => {});
    });

    deck.addEventListener('click', (e) => {
      const item = e.target.closest('[data-item]');
      if (item) { runItem(item.dataset.item); return; }
      const mode = e.target.closest('[data-m01-output-mode]');
      if (mode) window.ModestyOutputMode?.setOutputMode?.(mode.dataset.m01OutputMode);
    });
    deck.addEventListener('change', (e) => { if (e.target.id === 'm01-plain-reply-style') window.ModestyOutputMode?.setPlainReplyStyle?.(e.target.checked); });
    deck.addEventListener('keydown', (e) => {
      const from = openDeck;
      if (e.key === 'ArrowLeft') { e.preventDefault(); if (from === 'running') runItem('back'); else { showDeck(''); key(from).focus(); } return; }
      const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
      if (!step) return;
      e.preventDefault();
      const items = [...deck.querySelectorAll('.side-item')];
      items[(items.indexOf(document.activeElement) + step + items.length) % items.length].focus();
    });

    const search = panel.querySelector('input');
    let wait = 0;
    search.addEventListener('input', () => {
      renderList();
      clearTimeout(wait);
      wait = setTimeout(() => {
        const real = $('#session-search');
        if (!real) return;
        real.value = search.value;
        real.dispatchEvent(new Event('input', { bubbles: true }));
      }, 40);
    });
    search.addEventListener('keydown', (e) => {
      if (e.key !== 'Escape' || (!search.value && !isNarrow())) return;
      e.stopPropagation();
      if (!search.value) { showChats(false, { keep: false }); return; }
      search.value = '';
      search.dispatchEvent(new Event('input'));
    });
    panel.addEventListener('click', (e) => {
      const f = e.target.closest('[data-filter]');
      if (f) {
        filter = f.dataset.filter;
        panel.querySelectorAll('[data-filter]').forEach((b) => b.setAttribute('aria-pressed', String(b === f)));
        renderList(true);
      }
      const add = e.target.closest('[data-new]');
      if (!add) return;
      if (people()?.startNew) { people().startNew(add); return; }
      if (view() !== 'chat') host.switchView('chat');
      if (isNarrow()) showChats(false, { keep: false });
      host.createNewChat();
    });
    listEl.addEventListener('click', onListClick);
    listEl.addEventListener('pointerdown', onListDrag);

    document.addEventListener('click', (e) => {
      // A press can redraw the list it was made in, so ask where it started.
      const path = e.composedPath();
      if (openDeck && !path.includes(deck) && !path.includes(key('tools'))) showDeck('');
      if (chatsOpen() && isNarrow() && !path.includes(panel) && !path.includes(nav)) showChats(false, { keep: false });
    });
    document.addEventListener('keydown', (e) => {
      // Esc also stops the work, so it must not get that far while it closes something here.
      // The fields in the list have their own Esc: clear the search, or keep the old name.
      if (e.key === 'Escape' && (openDeck || (chatsOpen() && isNarrow() && !e.target.closest?.('#side-chats input')))) {
        e.stopPropagation();
        if (openDeck) { showDeck(''); key('tools').focus(); } else showChats(false, { keep: false });
        return;
      }
      // A mouse press leaves the focus where it was, so the arrows have to find the open list.
      if (openDeck && e.key === 'ArrowDown' && !deck.contains(document.activeElement)) {
        e.preventDefault();
        e.stopPropagation();
        deck.querySelector('.side-item')?.focus();
        return;
      }
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'b') { e.preventDefault(); e.stopPropagation(); toggleChats(); }
    }, true);
    window.addEventListener('resize', () => showDeck(''));

    const seen = new MutationObserver(later);
    seen.observe(document.body, { attributes: true, attributeFilter: ['data-active-view', 'data-people-open'] });
    for (const id of ['sessions', 'header-title', 'approval-count', 'subagents-pill-btn', 'jobs-pill-btn', 'bg-tasks-btn', 'sidebar-update-badge', 'nav-firm']) {
      const el = document.getElementById(id);
      if (el) seen.observe(el, { attributes: true, childList: true, characterData: true, subtree: true });
    }
    host.on?.('people:changed', later);
    host.on?.('session:changed', later);
  }

  window.StudioModules = window.StudioModules || {};
  window.StudioModules.SideStrip = Object.assign({}, pure, {
    init(studioHost) {
      if (nav || !$('.app')) return;
      host = studioHost;
      build();
      wire();
      const asLeft = () => showChats(!isNarrow() && localStorage.getItem(CHATS_OPEN_KEY) === '1', { keep: false });
      window.matchMedia(NARROW).addEventListener?.('change', asLeft);
      asLeft();
    },
  });
})();
