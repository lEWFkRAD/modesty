/* People, teams and shared projects: what their pages are made of. Faces, bubbles, small
 * windows, menus and the message box.
 *
 * What others write is never read as HTML: every word goes in as text. */
(function () {
  'use strict';
  if (typeof window === 'undefined' || typeof document === 'undefined') return;
  const SM = window.StudioModules = window.StudioModules || {};
  const Core = SM.PeopleCore;
  const { icon } = SM.PeopleIcons;
  const { openExternalUrl } = window.PanelShell;
  let host = null;

  /** h('button.key', { onclick }, 'Words'): an element. Words go in as text. */
  function h(spec, props, ...kids) {
    const [tag, ...classes] = spec.split('.');
    const el = document.createElement(tag || 'div');
    if (classes.length) el.className = classes.join(' ');
    if (tag === 'button') el.type = 'button';
    for (const [key, value] of Object.entries(props || {})) {
      if (value == null || value === false) continue;
      if (key.startsWith('on')) el.addEventListener(key.slice(2), value);
      else if (key in el && typeof value !== 'string') el[key] = value;
      else el.setAttribute(key, value === true ? '' : value);
    }
    el.append(...kids.flat(Infinity).filter((kid) => kid != null && kid !== false && kid !== ''));
    return el;
  }

  /** Puts these elements into a box and leaves those alone that are there already. */
  function sync(box, wanted) {
    let at = box.firstChild;
    for (const el of wanted) {
      if (el === at) at = at.nextSibling;
      else box.insertBefore(el, at);
    }
    while (at) { const next = at.nextSibling; at.remove(); at = next; }
  }

  // ── Faces and pictures ───────────────────────────────────────────────────

  const colour = (id) => `people-c${['#f2c76b', '#8fd1c2', '#baa6f5', '#a6c7f7', '#f5b3a8', '#b8d98c'].indexOf(Core.colourOf(String(id)))}`;
  const letter = (name) => [...String(name || '?').trim()][0]?.toUpperCase() || '?';

  /** Somebody's first letter on their own colour. A person has the same colour everywhere. */
  const face = (id, name, size = 34) => h(`span.people-face.${colour(id)}.is-${size}`, { 'aria-hidden': 'true' }, letter(name));

  /** A team or a project: square, so nobody takes it for a person. A project shows its newest picture. */
  function badge(id, title, isTeam, picturePath, size = 34) {
    const el = h(`span.people-face.is-group.${colour(id)}.is-${size}`, { 'aria-hidden': 'true' }, icon(Core.symbolFor(title, isTeam), Math.round(size * 0.54)));
    if (picturePath) picture(picturePath).then((url) => { if (url) el.append(h('img', { src: url, alt: '' })); });
    return el;
  }
  const faceOf = (entry, size) => (entry.type === 'project' ? badge(entry.id, entry.name, entry.room, entry.room ? null : entry.picture, size) : face(entry.id, entry.name, size));

  const modestyFace = (size = 28) => h(`span.people-modesty.is-${size}`, { 'aria-hidden': 'true' },
    h('img.brand-icon.brand-icon-dark', { src: 'assets/app-icon-dark-256.png', alt: '' }), h('img.brand-icon.brand-icon-light', { src: 'assets/app-icon-light-256.png', alt: '' }));

  const pictures = new Map();
  const fetchFile = async (path) => {
    const res = await host.apiFetch(`/api/file?path=${encodeURIComponent(path)}`);
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return res.blob();
  };
  /** Where a shared picture can be shown from. Empty when it cannot be read. */
  function picture(path) {
    if (!pictures.has(path)) pictures.set(path, fetchFile(path).then((blob) => URL.createObjectURL(blob)).catch(() => { pictures.delete(path); return ''; }));
    return pictures.get(path);
  }
  const ready = new Map();
  /** The same, without waiting: empty until it is there, and then `then` is called once. */
  function pictureNow(path, then) {
    if (!ready.has(path)) {
      ready.set(path, '');
      picture(path).then((url) => { if (!url) { ready.delete(path); return; } ready.set(path, url); then(); });
    }
    return ready.get(path);
  }
  function forgetPictures() {
    for (const url of pictures.values()) url.then((u) => u && URL.revokeObjectURL(u));
    pictures.clear();
    ready.clear();
  }
  const isPicture = (piece) => piece.mime.startsWith('image/') && piece.mime !== 'image/svg+xml';

  function pictureOf(piece, className) {
    const el = h(`button.${className}`, { title: Core.readable(piece.name), 'aria-label': Core.readable(piece.name), onclick: () => openPiece(piece) }, icon('Photo', 22));
    if (piece.path) picture(piece.path).then((url) => { if (url) el.replaceChildren(h('img', { src: url, alt: '', draggable: false })); });
    return el;
  }

  /** A file by its name. */
  const fileLine = (piece) => h('button.people-file', { disabled: !piece.path, onclick: () => openPiece(piece) },
    icon(isPicture(piece) ? 'Photo' : 'File', 22),
    h('span.people-file-words', null, h('strong', null, Core.readable(piece.name)), h('small', null, piece.path ? `From ${piece.by === 'You' ? 'you' : piece.by}` : 'On its way')));

  async function savePiece(piece) {
    let blob;
    try { blob = await fetchFile(piece.path); } catch { host.showToast('This file can\u2019t be read right now.', 'warn'); return; }
    try { host.showToast(`Saved in Downloads: ${await window.ModestyUtils.saveFile(piece.name, blob)}`, 'ok'); } catch (e) { host.showToast(e.message, 'warn'); }
  }

  /** Opens what somebody shared. A page of theirs runs only now, shut off from everything else. */
  async function openPiece(piece) {
    if (!piece.path) return;
    const title = Core.readable(piece.name);
    const isPage = /^text\/html|^image\/svg/.test(piece.mime);
    const isText = /^text\/|json/.test(piece.mime) && !isPage;
    const win = sheet(title, { wide: true, note: `From ${piece.by === 'You' ? 'you' : piece.by}` });
    win.body.classList.add('is-piece');
    const keys = row(key('Save a copy', () => savePiece(piece)));
    if (isPicture(piece)) {
      const url = await picture(piece.path);
      win.body.append(url ? h('img.people-look', { src: url, alt: title }) : problem('This picture can\u2019t be shown.'), keys);
      return;
    }
    if (!isPage && !isText) { win.body.append(h('p.people-quiet', null, 'This kind of file opens in another program. Save it first.'), keys); return; }
    const text = await fetchFile(piece.path).then((blob) => blob.text()).catch(() => null);
    if (win.isClosed) return;
    if (text == null) { win.body.append(problem('This file can\u2019t be read right now.')); return; }
    if (isText) { win.body.append(h('pre.people-text', null, text.slice(0, 200000)), keys); return; }
    const frame = h('iframe.stage-frame.people-page-frame', { sandbox: 'allow-scripts', title });
    frame.setAttribute('srcdoc', SM.AssetStage.stageSrcdoc(text, piece.mime.startsWith('image/svg')));
    win.body.append(frame, keys);
    SM.AssetStage.wakeFrames?.(win.body);
  }

  // ── Keys, small windows, menus ───────────────────────────────────────────

  const key = (words, act, { main = false, disabled = false, title } = {}) => h(`button.people-key.${main ? 'btn-primary' : 'btn-secondary'}`, { onclick: act, disabled, title }, words);
  const row = (...keys) => h('div.people-keys', null, ...keys);
  const plainKey = (name, label, act) => h('button.icon-btn.people-plain', { title: label, 'aria-label': label, onclick: act }, icon(name, 19));
  const problem = (words) => h('p.people-problem', { role: 'alert' }, words);
  const quiet = (words) => h('p.people-quiet', null, words);
  const field = (hint, value, { onenter, oninput, lines } = {}) => {
    const el = h(lines ? 'textarea.people-field' : 'input.people-field', { placeholder: hint, 'aria-label': hint, rows: lines, maxLength: lines ? 8000 : 80, autocomplete: 'off', oninput });
    el.value = value || '';
    if (onenter) el.addEventListener('keydown', (e) => { if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); onenter(); } });
    return el;
  };

  /** Something to switch on or off, and what that means right now. */
  function switchRow(title, notes, isOn, change) {
    const note = h('div.toggle-sub', null, notes[isOn ? 0 : 1]);
    const box = h('input', { type: 'checkbox', checked: isOn });
    const show = (on) => { box.checked = on; note.textContent = notes[on ? 0 : 1]; };
    box.addEventListener('change', async () => {
      show(box.checked);
      if (await change(box.checked)) show(!box.checked);
    });
    return h('label.toggle-row.people-switch', null, h('div', null, h('div.toggle-title', null, title), note), box);
  }

  /** A small window over the page. */
  function sheet(title, { wide = false, note = '', onclosed } = {}) {
    const body = h('div.people-sheet-body');
    const heading = h('h3', null, title);
    const self = { body, isClosed: false, close, rename: (words) => { heading.textContent = words; }, show };
    const back = h('div.nocturne-modal-backdrop.people-back.hidden', null,
      h(`div.nocturne-modal.people-sheet${wide ? '.wide' : ''}`, { role: 'dialog', 'aria-label': title },
        h('div.nocturne-modal-head', null, h('div', null, heading, note && h('div.nocturne-modal-sub', null, note)), h('button.icon-btn', { title: 'Close (Esc)', 'aria-label': 'Close', onclick: close }, '\u00d7')), body));
    /** Puts this in the window. What is written into comes first. */
    function show(...kids) {
      body.replaceChildren(...kids.flat(Infinity).filter(Boolean));
      // At once, so that the first letters typed do not land in the box behind. The window's own opening moves the focus once more.
      toFirst();
      requestAnimationFrame(toFirst);
    }
    function toFirst() {
      if (!self.isClosed && !body.contains(document.activeElement)) (body.querySelector('.people-field:not(.is-calm)') || body.querySelector('.btn-primary'))?.focus();
    }
    function close() {
      if (self.isClosed) return;
      self.isClosed = true;
      window.PanelShell.closeModal(back);
      back.remove();
      onclosed?.();
    }
    back.addEventListener('mousedown', (e) => { if (e.target === back) close(); });
    document.body.append(back);
    window.PanelShell.openModal(back, close, { initialFocus: '.people-field:not(.is-calm), .btn-primary' });
    return self;
  }

  /** Keys that do something on the computer: while one works all wait, and what went wrong shows above them. */
  function keysFor() {
    const slot = h('div.people-slot');
    const bar = row();
    const say = (words) => slot.replaceChildren(...(words ? [problem(words)] : []));
    function add(words, act, opts = {}) {
      const el = key(words, run, opts);
      async function run() {
        if (el.disabled) return;
        const locked = [...bar.children].filter((k) => !k.disabled);
        for (const k of locked) k.disabled = true;
        if (opts.wait !== '') el.textContent = opts.wait || 'One moment';
        say('');
        const failed = await act();
        el.textContent = words;
        for (const k of locked) k.disabled = false;
        if (failed) say(failed);
      }
      el.run = run;
      bar.append(el);
      return el;
    }
    return { slot, bar, say, add };
  }

  let openMenu = null;
  /** A short list of things to do, next to what was clicked. */
  function menu(anchor, choices, { above = false } = {}) {
    const again = openMenu?.anchor === anchor;
    openMenu?.close();
    if (again) return;
    const el = h('div.people-menu', { role: 'menu' }, choices.filter(Boolean).map((c) => h('button.people-menu-row', { role: 'menuitem', onclick: () => { close(); c.act(); } }, c.icon && icon(c.icon, 18), h('span', null, c.text))));
    function close() {
      el.remove();
      document.removeEventListener('pointerdown', outside, true);
      document.removeEventListener('keydown', keys, true);
      window.removeEventListener('resize', close);
      openMenu = null;
    }
    const outside = (e) => { if (!el.contains(e.target) && !anchor.contains(e.target)) close(); };
    const keys = (e) => {
      const all = [...el.children];
      const at = all.indexOf(document.activeElement);
      if (e.key === 'Escape') close();
      else if (e.key === 'ArrowDown') all[(at + 1) % all.length].focus();
      else if (e.key === 'ArrowUp') all[(at - 1 + all.length) % all.length].focus();
      else return;
      e.preventDefault();
      e.stopPropagation();
      if (e.key === 'Escape') anchor.focus();
    };
    document.body.append(el);
    const at = anchor.getBoundingClientRect();
    const { width, height } = el.getBoundingClientRect();
    const isAbove = above || at.bottom + 6 + height > innerHeight;
    el.style.left = `${Math.max(8, Math.min(at.left, innerWidth - width - 8))}px`;
    el.style.top = `${Math.max(8, isAbove ? at.top - height - 6 : at.bottom + 6)}px`;
    document.addEventListener('pointerdown', outside, true);
    document.addEventListener('keydown', keys, true);
    window.addEventListener('resize', close);
    openMenu = { anchor, close };
    el.firstElementChild?.focus();
  }

  // ── What was said ────────────────────────────────────────────────────────

  function words(parts) {
    return parts.map((p) => {
      if (p.url) return h('a', { href: p.url, onclick: (e) => { e.preventDefault(); openExternalUrl(p.url); } }, p.text);
      if (p.tag) return h(`b.people-tag${p.tag.you ? '.is-you' : ''}`, null, p.text);
      if (p.gap) return h('mark.people-gap', null, `${p.text}?`);
      if (p.bold) return h('strong', null, p.text);
      if (p.code) return h('code', null, p.text);
      return document.createTextNode(p.text);
    });
  }

  /** One thing in a conversation. */
  function talkLine(item, { isGroup = false, go } = {}) {
    if (item.kind === 'time') return h('div.people-small', null, Core.lineTime(item.at));
    if (item.kind === 'joined') return h('div.people-small', null, `${Core.namesOf([...item.names].sort((a, b) => (b === 'You') - (a === 'You')))} joined`);
    if (item.kind === 'note') return item.project ? h('button.people-small.is-link', { onclick: () => go?.(item.project) }, item.text) : h('div.people-small', null, item.text);
    const hasFace = isGroup && !item.mine;
    const content = item.piece ? (isPicture(item.piece) && item.piece.path ? pictureOf(item.piece, 'people-shot') : fileLine(item.piece))
      : h('div.people-bubble', null, words(item.modesty ? Core.markedParts(item.text) : Core.wordParts(item.text, item.tags)));
    return h(`div.people-said${item.mine ? '.is-mine' : ''}${item.isFirst ? '.is-first' : ''}`, null,
      hasFace && h('div.people-said-face', null, item.isLast && (item.modesty ? modestyFace(28) : face(item.by, item.name.replace(/, guest$/, ''), 28))),
      h('div.people-said-main', null, hasFace && item.isFirst && h('div.people-said-name', null, item.name), content, item.status && h('div.people-said-note', null, item.status)));
  }

  /** Ready but not sent: pale, on the owner's side. With a gap in it, the click asks for the missing words. */
  function paleLine(text, note, { send, change }) {
    const hasGap = Core.gapsOf(text).length > 0;
    const line = h('div.people-said-note', null, `${note} ${hasGap ? 'Click to finish and send.' : 'Click to send.'}`);
    const bubble = h('button.people-bubble.is-pale', { title: hasGap ? 'Finish and send' : 'Send', onclick: async () => {
      if (hasGap) { change(); return; }
      bubble.disabled = true;
      line.textContent = 'Sending';
      await send();
      bubble.disabled = false;
    } }, words(Core.gapParts(text)));
    if (!hasGap) line.append(' ', h('button.people-link', { onclick: change }, 'Change'));
    return h('div.people-said.is-mine.is-first', null, h('div.people-said-main', null, bubble, line));
  }

  // ── The message box ──────────────────────────────────────────────────────

  /**
   * The box to write in. `choices()` says who can be tagged. Enter sends, Shift+Enter
   * starts a new line, and while the list of names is open Enter takes the marked one.
   */
  function talkBox({ hint, id, choices = () => [], add, send, files }) {
    const board = SM.PeopleBoard;
    const list = h('div.people-taglist.hidden', { role: 'listbox', 'aria-label': 'Who do you mean?' });
    const text = h('textarea', { placeholder: hint, 'aria-label': hint, rows: 1 });
    const go = h('button.people-send', { title: 'Send (Enter)', 'aria-label': 'Send' }, icon('Send', 18));
    const plus = add && h('button.icon-btn.people-plain', { title: 'Add', 'aria-label': 'Add', onclick: () => menu(plus, add(), { above: true }) }, icon('Plus', 20));
    const el = h('div.people-foot', null, list, h('div.people-box', null, plus, text, go));
    let offers = [];
    let at = 0;
    let start = null;
    let shut = -1;

    function grow() {
      text.style.height = 'auto';
      text.style.height = `${Math.min(text.scrollHeight, 168)}px`;
      go.disabled = !text.value.trim();
    }
    function look() {
      start = document.activeElement === text ? Core.tagStart(text.value, text.selectionStart) : null;
      if (!start || start.at !== shut) shut = -1;
      offers = start && shut < 0 ? Core.tagOffers(start, choices()) : [];
      at = Math.min(at, Math.max(0, offers.length - 1));
      draw();
    }
    function draw() {
      list.classList.toggle('hidden', !offers.length);
      list.replaceChildren(...offers.map((c, i) => h(`button.people-tagrow${i === at ? '.is-on' : ''}`, { role: 'option', 'aria-selected': String(i === at), onmousedown: (e) => { e.preventDefault(); take(c); } },
        c.kind === 'mine' || c.kind === 'modesty' ? modestyFace(28) : c.kind === 'everyone' ? h('span.people-face.is-28.is-all', null, icon('People', 16)) : face(c.who || c.name, c.name, 28),
        h('span.people-tagname', null, c.name), h('small', null, Core.tagNote(c.kind)))));
      list.children[at]?.scrollIntoView({ block: 'nearest' });
    }
    function take(choice) {
      const end = text.selectionStart;
      put(text.value.slice(0, start.at) + choice.text + ' ' + text.value.slice(end).replace(/^ /, ''), start.at + choice.text.length + 1);
    }
    function put(value, cursor = value.length) {
      text.value = value;
      text.focus();
      text.setSelectionRange(cursor, cursor);
      board.keepDraft(id, value);
      at = 0;
      grow();
      look();
    }
    /** Adds to what is written. */
    const write = (more) => put(more ? text.value + (!text.value || /\s$/.test(text.value) ? '' : ' ') + more : text.value);

    async function submit() {
      const said = text.value.trim();
      if (!said) return;
      put('');
      // Nothing typed may get lost.
      if (await send(said)) put(text.value ? `${said}\n${text.value}` : said);
    }
    text.addEventListener('input', () => { board.keepDraft(id, text.value); grow(); look(); });
    text.addEventListener('keyup', (e) => { if (/^(Arrow(Left|Right)|Home|End)$/.test(e.key)) look(); });
    text.addEventListener('click', look);
    text.addEventListener('blur', look);
    text.addEventListener('keydown', (e) => {
      if (e.isComposing) return;
      if (offers.length) {
        const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
        if (step) at = (at + step + offers.length) % offers.length;
        else if (e.key === 'Escape') { shut = start.at; offers = []; }
        else if (e.key === 'Enter' || e.key === 'Tab') { e.preventDefault(); take(offers[at]); return; }
        else return;
        e.preventDefault();
        e.stopPropagation();
        draw();
        return;
      }
      if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); submit(); }
    });
    if (files) text.addEventListener('paste', (e) => {
      const got = [...(e.clipboardData?.files || [])];
      if (got.length) { e.preventDefault(); files(got); }
    });
    go.addEventListener('click', submit);
    text.value = board.draft(id);
    requestAnimationFrame(grow);
    return { el, text, write, focus: () => text.focus() };
  }

  /** A photo gets smaller and loses the place it was taken. Any other file stays as it is. */
  async function readyFile(file) {
    if (/^image\/(jpeg|png|webp|heic|heif)$/.test(file.type) && (file.type !== 'image/png' || file.size > 1500000)) {
      try {
        const pic = await createImageBitmap(file, { imageOrientation: 'from-image' });
        const part = Math.min(1, 2048 / Math.max(pic.width, pic.height));
        const canvas = h('canvas', { width: Math.round(pic.width * part), height: Math.round(pic.height * part) });
        canvas.getContext('2d').drawImage(pic, 0, 0, canvas.width, canvas.height);
        const blob = await new Promise((done) => { canvas.toBlob(done, 'image/jpeg', 0.85); });
        return { name: `${file.name.replace(/\.[^.]+$/, '') || 'Photo'}.jpg`, blob };
      } catch { return { error: 'This photo can\u2019t be opened.' }; }
    }
    return file.size > 4 * 1024 * 1024 ? { error: 'This file is too big. The most is 4 MB.' } : { name: file.name || 'file', blob: file };
  }
  const base64 = (blob) => new Promise((done, fail) => {
    const reader = new FileReader();
    reader.onload = () => done(String(reader.result).split(',')[1] || '');
    reader.onerror = () => fail(reader.error);
    reader.readAsDataURL(blob);
  });

  SM.PeopleParts = {
    init: (studioHost) => { host = studioHost; },
    h, sync, icon, face, badge, faceOf, modestyFace, picture, pictureNow, pictureOf, forgetPictures, isPicture, fileLine, openPiece, key, row, plainKey, problem, quiet, field, switchRow, sheet, keysFor, menu,
    words, talkLine, paleLine, talkBox, readyFile, base64,
  };
})();
