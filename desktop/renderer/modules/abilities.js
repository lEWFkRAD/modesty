/* "What Modesty may do": the web, a browser and memory, each with a switch and an honest word on
 * whether it works. Shown in first-run setup and in Settings, Abilities. Both share one state.
 */
(() => {
  'use strict';

  const SERVICES = {
    tavily: { name: 'Tavily', note: '1,000 searches a month free, no card', url: 'https://app.tavily.com/home' },
    brave: { name: 'Brave Search', note: 'needs a card, small free amount', url: 'https://api-dashboard.search.brave.com/app/keys' },
    exa: { name: 'Exa', note: 'paid, with some free to start', url: 'https://dashboard.exa.ai/api-keys' },
  };
  const CHROME = 'https://www.google.com/chrome/';

  const state = {
    info: null,
    error: '',
    busy: '', // the card or button that is at work
    says: {}, // a line for each card, from the last thing done there
    keyOpen: false,
    service: 'tavily',
    key: '',
    // The import: '' closed, 'how' asking for the text or file, 'pick' choosing lines.
    step: '',
    from: '', // the assistant that was chosen
    text: '',
    items: [],
  };
  const targets = new Map();

  const esc = (v) => String(v ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
  const importer = () => window.StudioModules?.MemoryImport;
  // Who has Hermes on this computer most likely wants to bring that over.
  const hermesHere = () => Boolean(state.info?.memory.hermes);
  const source = () => state.from || (hermesHere() ? 'Hermes' : 'ChatGPT');
  const OTHER = 'Another assistant';
  // The same inside a sentence, and in the heading of the notes.
  const called = () => (source() === OTHER ? 'another assistant' : source());

  function openInBrowser(url) {
    const desktop = window.modestyDesktop?.openPath;
    const inPage = () => window.open(url, '_blank', 'noopener,noreferrer');
    if (typeof desktop === 'function') desktop(url).then((ok) => { if (ok === false) inPage(); }, inPage);
    else inPage();
  }

  async function ask(apiFetch, path, body) {
    try {
      const res = await apiFetch(path, body === undefined ? {} : {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body),
      });
      const text = await res.text();
      let data = null;
      try { data = JSON.parse(text); } catch {}
      return { ok: res.ok, status: res.status, data: data || {}, text: String(text || '').trim() };
    } catch {
      return { ok: false, status: 0, data: {}, text: '' };
    }
  }

  function tellScreens() {
    for (const opts of [...targets.values()]) opts.onChange?.();
  }

  async function load(apiFetch) {
    const r = await ask(apiFetch, '/api/abilities');
    if (r.ok && r.data.web) Object.assign(state, { info: r.data, error: '' });
    else {
      state.error = r.status === 404
        ? 'The Modesty gateway is an older version that has no such page yet. Update it first.'
        : 'Modesty could not be asked what is set up. Try again.';
    }
    paintAll();
    tellScreens();
  }

  // One thing at a time: `what` is at work until `work` is done.
  async function during(apiFetch, what, card, work) {
    if (state.busy) return;
    state.busy = what;
    state.says[card] = null;
    paintAll();
    let said = null;
    try { said = await work(); } catch (e) { said = { bad: true, text: e?.message || 'That did not work. Try again.' }; }
    state.says[card] = said && { ...said, at: what };
    state.busy = '';
    await load(apiFetch);
  }

  const switchWeb = (f, on) => during(f, 'web', 'web', async () => {
    const r = await ask(f, '/api/abilities/web', { on });
    if (!r.ok) return { bad: true, text: 'That could not be saved. Try again.' };
    return r.data.ok ? null : { bad: true, text: 'Your company has turned this off for this computer.' };
  });

  const tryWeb = (f) => during(f, 'try', 'web', async () => {
    const r = await ask(f, '/api/abilities/web/try', {});
    if (r.data.ok) return { text: `It works. ${r.data.by} answered.` };
    return {
      bad: true,
      text: r.data.needs_key
        ? 'Without a key, no search service answers this computer. A free key is enough.'
        : `No search service answered. ${r.data.said || ''}`,
    };
  });

  const saveKey = (f) => during(f, 'key', 'web', async () => {
    const { name } = SERVICES[state.service];
    const r = await ask(f, '/api/abilities/web/key', { service: state.service, key: state.key.trim() });
    if (r.data.ok) {
      Object.assign(state, { key: '', keyOpen: false });
      return { text: `${name} answered a test search, and the key is stored in your vault.` };
    }
    const why = {
      refused: `${name} does not know this key. Copy it again.`,
      used_up: `The key is right, but its searches are used up for now. It was not stored.`,
      unreachable: `${name} could not be reached. The key was not stored.`,
    }[r.data.why];
    return { bad: true, text: why || r.text || 'The key could not be checked. Try again.' };
  });

  const switchBrowser = (f, on) => during(f, 'browser', 'browser', async () => {
    const r = await ask(f, '/api/abilities/browser', { on });
    if (r.data.ok) return null;
    if (r.data.why === 'no_browser') return { bad: true, text: 'Modesty needs Google Chrome or Microsoft Edge for this.' };
    return { bad: true, text: `The browser could not be switched ${on ? 'on' : 'off'}. ${r.data.why || r.text}` };
  });

  // Lines the person has taken out stay out when more is added.
  function offer({ from, items }) {
    state.from = from || source();
    if (!items.length) {
      state.says.memory = { bad: true, text: `Nothing that ${from || 'the assistant'} remembers was found in there. Use the question instead.` };
    } else {
      Object.assign(state, { step: 'pick', items: items.map((text) => ({ text, on: true })) });
      state.says.memory = null;
    }
  }

  const readFile = (f, file) => during(f, 'file', 'memory', async () => {
    offer(await importer().fromFile(file));
    return state.says.memory;
  });

  const readHermes = (f) => during(f, 'hermes', 'memory', async () => {
    const r = await ask(f, '/api/memory/import/hermes');
    if (!r.ok) return { bad: true, text: r.status === 404 ? 'Hermes has no notes on this computer.' : 'The notes could not be read. Try again.' };
    offer({ from: 'Hermes', items: importer().fromHermes(r.data.text) });
    return state.says.memory;
  });

  function readText() {
    offer({ from: source(), items: importer().fromText(state.text) });
    if (state.says.memory) state.says.memory = { bad: true, at: 'read', text: 'There is no list in that text. Paste the whole answer.' };
    paintAll();
  }

  const keep = (f) => during(f, 'keep', 'memory', async () => {
    const items = state.items.filter((i) => i.on).map((i) => i.text);
    const r = await ask(f, '/api/memory/import', { from: called(), items });
    if (!r.ok) return { bad: true, text: r.text || 'That could not be saved. Try again.' };
    Object.assign(state, { step: '', items: [], text: '' });
    const { added, known, always_read: always } = r.data;
    const lines = (n) => `${n} ${n === 1 ? 'line' : 'lines'}`;
    return {
      text: `${added ? `${lines(added)} added to Modesty's notes.` : 'Nothing new was added.'}`
        + `${known ? ` ${lines(known)} ${known === 1 ? 'was' : 'were'} there already.` : ''}`
        + `${added && !always ? ' The notes are long now: Modesty has the first part in mind in every chat and looks up the rest.' : ''}`,
    };
  });

  /* ── Drawing ─────────────────────────────────────────────────────────── */

  function look(style) {
    const setup = style === 'setup';
    const main = setup ? 'comm-key-primary' : 'btn-primary nocturne-sm';
    const quiet = setup ? 'comm-key-ghost' : 'btn-ghost nocturne-sm';
    const off = (yes) => (yes || state.busy ? ' disabled' : '');
    return {
      setup,
      button: (act, label, strong = false, no = false) => `<button type="button" class="${strong ? main : quiet}" data-ab="${act}"${off(no)}>${label}</button>`,
      off,
    };
  }

  // A message stands right below the buttons it belongs to, so nothing moves away under the mouse.
  const line = (said) => (said ? `<p class="or-line${said.bad ? ' or-error' : ''}" role="${said.bad ? 'alert' : 'status'}">${esc(said.text)}</p>` : '');
  let shown = null;
  function row(id, what, inner) {
    const said = state.says[id];
    const mine = said?.at === what;
    if (mine) shown = said;
    return `<div class="or-acts">${inner}</div>${mine ? line(said) : ''}`;
  }

  function card({ id, title, about, status, good, on, body = '' }) {
    const said = state.says[id];
    const box = on === undefined ? '' : `<input type="checkbox" role="switch" data-ab-switch="${id}" aria-label="${title}"${on ? ' checked' : ''}${state.busy ? ' disabled' : ''} />`;
    return `
      <section class="ab-card" data-ab-card="${id}">
        <label class="ab-head">
          <span class="ab-words"><strong>${title}</strong><span>${about}</span></span>
          ${box}
        </label>
        <p class="ab-status${good ? ' good' : ''}">${status}</p>
        ${body}
        ${said === shown ? '' : line(said)}
      </section>`;
  }

  function webCard(ui) {
    const { on, sources } = state.info.web;
    const ready = sources.length > 0;
    const status = !on ? 'Off. Modesty answers from what it knows.'
      : ready ? `Ready, through ${esc(sources.join(' and '))}.`
        : 'Reading pages works. Searching needs a free key.';
    const s = SERVICES[state.service];
    const form = () => `
      <div class="or-acts">
        <select data-ab-field="service" aria-label="Search service"${ui.off()}>
          ${Object.entries(SERVICES).map(([id, v]) => `<option value="${id}"${id === state.service ? ' selected' : ''}>${v.name}: ${v.note}</option>`).join('')}
        </select>
        ${ui.button('get-key', `Get a key from ${s.name}`)}
      </div>
      ${row('web', 'key', `
        <input type="password" class="or-code" data-ab-field="key" autocomplete="off" spellcheck="false" aria-label="${s.name} key" placeholder="Paste the key here" value="${esc(state.key)}"${ui.off()} />
        ${ui.button('save-key', state.busy === 'key' ? 'Checking...' : 'Check and save', !ui.setup)}`)}`;
    const open = on && (state.keyOpen || !ready);
    return card({
      id: 'web',
      title: 'Search the web',
      about: 'Looks things up and reads web pages. Your search words go to the search service.',
      status,
      good: on && ready,
      on,
      body: !on ? '' : `${open ? form() : ''}
        ${row('web', 'try', `
          ${ui.button('try-web', state.busy === 'try' ? 'Searching...' : ready ? 'Test it' : 'Try without a key')}
          ${ready ? ui.button('key', open ? 'Close' : 'Change the key') : ''}`)}`,
    });
  }

  function browserCard(ui) {
    const b = state.info.browser;
    const status = b.own_plugin ? (b.on ? 'On, through a browser plugin that was set up by hand.' : 'Off. A browser plugin was set up by hand.')
      : !b.name && !b.on ? 'Needs Google Chrome or Microsoft Edge.'
        : !b.on ? `Off. It would use ${esc(b.name)}.`
          : b.working ? `Ready, with ${esc(b.name || 'your browser')}.` : `Not working. ${esc(b.problem || 'Switch it off and on again.')}`;
    return card({
      id: 'browser',
      title: 'Use a browser',
      about: `Opens sites in a window of its own, clicks and fills in forms while you watch. It cannot see your tabs or saved passwords. ${b.asks ? 'It asks you before it clicks or types.' : 'It clicks and types without asking, as set in Permissions.'}`,
      status,
      good: b.on && b.working,
      on: b.on,
      body: !b.name && !b.own_plugin ? `<div class="or-acts">${ui.button('chrome', 'Get Google Chrome')}${ui.button('again', 'Look again')}</div>` : '',
    });
  }

  function importBody(ui) {
    if (state.step === 'pick') {
      const n = state.items.filter((i) => i.on).length;
      const size = state.items.filter((i) => i.on).reduce((sum, i) => sum + i.text.length + 3, 0);
      const tooMuch = size > state.info.memory.room - 80;
      return `
        <p class="or-line">From ${esc(called())}. Take out what Modesty should not keep. Nothing is saved yet.</p>
        <div class="ab-list">${state.items.map((it, i) => `<label><input type="checkbox" data-ab-item="${i}"${it.on ? ' checked' : ''} /><span>${esc(it.text)}</span></label>`).join('')}</div>
        ${tooMuch ? '<p class="or-line or-error" role="alert">That is more than the notes can hold. Take some lines out.</p>' : ''}
        <div class="or-acts">
          ${ui.button('keep', state.busy === 'keep' ? 'Saving...' : `Keep ${n} ${n === 1 ? 'line' : 'lines'}`, true, !n || tooMuch)}
          ${ui.button('none', n ? 'Take all out' : 'Put all back')}
          ${ui.button('stop', 'Cancel')}
        </div>`;
    }
    const choice = `
      <div class="or-acts">
        <select data-ab-field="from" aria-label="Where the memories are"${ui.off()}>
          ${['ChatGPT', 'Claude', 'Gemini', 'Hermes', OTHER].map((n) => `<option${n === source() ? ' selected' : ''}>${n}</option>`).join('')}
        </select>
      </div>`;
    if (source() === 'Hermes' && hermesHere()) {
      return `${choice}
      <p class="or-line">Hermes is on this computer. Modesty reads its notes and changes nothing there.</p>
      ${row('memory', 'hermes', `${ui.button('read-hermes', state.busy === 'hermes' ? 'Reading...' : 'Show what is in it', true)}${ui.button('stop', 'Cancel')}`)}`;
    }
    const files = source() === 'Hermes'
      ? '<strong>With its files.</strong> USER.md and MEMORY.md, in the folder "memories" of Hermes. They are'
      : '<strong>With an export file.</strong> The zip file you get from ChatGPT or Claude when you ask for your data. It is';
    return `${choice}
      <p class="or-line"><strong>With a question.</strong> Copy it, send it to ${source() === OTHER ? 'the other assistant' : esc(source())}, and paste the answer here.</p>
      ${row('memory', 'copy', ui.button('copy', 'Copy the question'))}
      <textarea class="ab-paste" data-ab-field="text" rows="4" aria-label="The answer" placeholder="Paste the answer here"${ui.off()}>${esc(state.text)}</textarea>
      ${row('memory', 'read', ui.button('read-text', 'Show what is in it', true))}
      <p class="or-line">${files} read here and sent nowhere.</p>
      <div class="or-acts">
        <label class="ab-file">${state.busy === 'file' ? 'Reading...' : 'Choose the file'}<input type="file" accept=".zip,.json,.md,.txt,application/zip,application/json,text/plain" data-ab-file${ui.off()} /></label>
        ${ui.button('stop', 'Cancel')}
      </div>`;
  }

  function memoryCard(ui) {
    const n = state.info.memory.notes;
    return card({
      id: 'memory',
      title: 'Remember you',
      about: 'Keeps what you tell it in files on this computer. Bring over what another assistant already knows.',
      status: n ? `Ready. ${n} ${n === 1 ? 'note' : 'notes'} so far.` : 'Ready. Nothing noted yet.',
      good: true,
      body: state.step ? importBody(ui) : `<div class="or-acts">${ui.button('import', 'Bring memories over')}</div>`,
    });
  }

  function markup(opts) {
    const ui = look(opts.style);
    if (!state.info) {
      return state.error
        ? `<p class="or-line or-error" role="alert">${esc(state.error)}</p><div class="or-acts">${ui.button('again', 'Try again')}</div>`
        : '<p class="or-line" role="status">Looking at what is set up...</p>';
    }
    return webCard(ui) + browserCard(ui) + memoryCard(ui);
  }

  // Every step draws the page anew. Who works with the keyboard stays where they were.
  const PLACES = ['ab', 'abField', 'abSwitch', 'abItem', 'abFile'];
  const attribute = (k) => `data-${k.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`)}`;
  function place(el) {
    const now = typeof document === 'undefined' ? null : document.activeElement;
    if (!now?.dataset || now === el || !el.contains?.(now)) return null;
    const k = PLACES.find((p) => now.dataset[p] !== undefined);
    return k && {
      find: `[${attribute(k)}="${now.dataset[k]}"]`,
      card: now.closest('[data-ab-card]')?.dataset.abCard,
      from: now.selectionStart ?? null,
      to: now.selectionEnd ?? null,
    };
  }
  function putBack(el, was) {
    const same = el.querySelector(was.find);
    if (same?.disabled) return false;
    const to = same || el.querySelector(`[data-ab-card="${was.card}"] :is(button, select, input):not(:disabled)`);
    to?.focus({ preventScroll: Boolean(same) });
    if (same && was.from !== null) { try { same.setSelectionRange(was.from, was.to); } catch { /* not a text field */ } }
    return true;
  }

  function paint(el, opts) {
    const f = opts.apiFetch;
    const was = place(el) || opts.was;
    const list = el.querySelector('.ab-list');
    const at = list?.scrollTop || 0;
    shown = null;
    el.innerHTML = markup(opts);
    // While something is at work the buttons are off. The place is kept until they are back.
    opts.was = was && !putBack(el, was) ? was : null;
    if (at) { const again = el.querySelector('.ab-list'); if (again) again.scrollTop = at; }
    const act = {
      again: () => load(f),
      'try-web': () => tryWeb(f),
      'get-key': () => openInBrowser(SERVICES[state.service].url),
      'save-key': () => { if (state.key.trim()) saveKey(f); },
      key: () => { state.keyOpen = !state.keyOpen; paintAll(); },
      chrome: () => openInBrowser(CHROME),
      import: () => { state.step = 'how'; state.says.memory = null; paintAll(); },
      stop: () => { Object.assign(state, { step: '', items: [], text: '' }); state.says.memory = null; paintAll(); },
      copy: () => copyQuestion(),
      'read-text': () => readText(),
      'read-hermes': () => readHermes(f),
      none: () => { const on = !state.items.some((i) => i.on); for (const i of state.items) i.on = on; paintAll(); },
      keep: () => keep(f),
    };
    el.querySelectorAll('[data-ab]').forEach((b) => b.addEventListener('click', () => act[b.dataset.ab]?.()));
    el.querySelectorAll('[data-ab-switch]').forEach((b) => b.addEventListener('change', () => {
      (b.dataset.abSwitch === 'web' ? switchWeb : switchBrowser)(f, b.checked);
    }));
    el.querySelectorAll('[data-ab-item]').forEach((b) => b.addEventListener('change', () => {
      state.items[b.dataset.abItem].on = b.checked;
      paintAll();
    }));
    el.querySelectorAll('[data-ab-field]').forEach((b) => {
      const k = b.dataset.abField;
      b.addEventListener('input', () => { state[k] = b.value; });
      if (k === 'service' || k === 'from') b.addEventListener('change', () => { state[k] = b.value; paintAll(); });
      if (k === 'key') b.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); act['save-key'](); } });
    });
    el.querySelector('[data-ab-file]')?.addEventListener('change', (e) => { const file = e.target.files?.[0]; if (file) readFile(f, file); });
  }

  async function copyQuestion() {
    try {
      await navigator.clipboard.writeText(importer().QUESTION);
      state.says.memory = { at: 'copy', text: 'Copied. Send it to the other assistant, then paste its answer here.' };
    } catch {
      state.says.memory = { at: 'copy', text: `Copy this: ${importer().QUESTION}` };
    }
    paintAll();
  }

  function paintAll() {
    for (const [el, opts] of targets) {
      if (el.isConnected === false) targets.delete(el);
      else paint(el, opts);
    }
  }

  function mount(el, opts) {
    if (!el || typeof opts?.apiFetch !== 'function') return;
    for (const old of targets.keys()) if (old.isConnected === false) targets.delete(old);
    targets.set(el, opts);
    paint(el, opts);
  }

  // One line for the setup summary.
  function summary() {
    const i = state.info;
    if (!i) return '';
    return [
      i.web.on && (i.web.sources.length ? 'Web search' : 'Reading web pages'),
      i.browser.on && i.browser.working && 'Browser',
      'Memory',
    ].filter(Boolean).join(', ');
  }

  window.StudioModules = window.StudioModules || {};
  window.StudioModules.Abilities = { mount, load, summary, getState: () => ({ ...state }) };
})();
