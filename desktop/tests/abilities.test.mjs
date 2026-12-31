import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => fs.readFileSync(path.join(DESKTOP, rel), 'utf8');

const INFO = (over = {}) => ({
  web: { on: true, sources: [], ...over.web },
  browser: { on: false, working: false, problem: null, own_plugin: false, name: 'Microsoft Edge', asks: true, ...over.browser },
  memory: { notes: 0, room: 32768, always_read: 3072, used: 0, ...over.memory },
});

// The page as text, with just enough of an element to press buttons and turn switches.
function screen() {
  const el = { isConnected: true, parts: new Map(), document: { activeElement: null } };
  let html = '';
  Object.defineProperty(el, 'innerHTML', { get: () => html, set: (v) => { html = v; el.parts.clear(); el.document.activeElement = null; } });
  el.querySelectorAll = (selector) => {
    const attr = selector.slice(1, -1);
    return [...html.matchAll(new RegExp(`${attr}="([^"]+)"([^>]*)`, 'g'))].map((m) => {
      const key = `${attr}:${m[1]}`;
      if (!el.parts.has(key)) {
        const on = {};
        const name = attr.replace(/^data-/, '').replace(/-(\w)/g, (_, c) => c.toUpperCase());
        el.parts.set(key, { on, dataset: { [name]: m[1] }, checked: / checked/.test(m[2]), disabled: / disabled/.test(m[2]), value: '', addEventListener: (t, fn) => { on[t] = fn; }, closest: () => null, focus() { el.document.activeElement = this; } });
      }
      return el.parts.get(key);
    });
  };
  el.querySelector = (selector) => {
    const [, attr, id] = selector.match(/^\[(data-ab[\w-]*)="([^"]*)"\]$/) || [];
    return (attr && el.querySelectorAll(`[${attr}]`) && el.parts.get(`${attr}:${id}`)) || null;
  };
  el.contains = (part) => [...el.parts.values()].includes(part);
  const get = (attr, id) => el.querySelectorAll(`[${attr}]`) && el.parts.get(`${attr}:${id}`);
  el.press = (id) => { const b = get('data-ab', id); assert.ok(b && !b.disabled, `button ${id}:\n${html}`); return b.on.click(); };
  el.turn = (id, on) => { const b = get('data-ab-switch', id); b.checked = on; return b.on.change(); };
  el.tick = (i, on) => { const b = get('data-ab-item', i); b.checked = on; return b.on.change(); };
  el.type = (id, value) => { const b = get('data-ab-field', id); b.value = value; b.on.input(); };
  return el;
}

function page(replies) {
  const calls = [];
  const opened = [];
  const window = { modestyDesktop: { openPath: async (u) => { opened.push(u); return true; } } };
  const el = screen();
  const box = { window, document: el.document, console, navigator: { clipboard: { writeText: async () => {} } }, setTimeout };
  vm.runInNewContext(read('renderer/modules/memory-import.js'), box);
  vm.runInNewContext(read('renderer/modules/abilities.js'), box);
  const apiFetch = async (url, opts = {}) => {
    calls.push([url, opts.body ? JSON.parse(opts.body) : null]);
    const reply = typeof replies[url] === 'function' ? replies[url](opts.body && JSON.parse(opts.body)) : replies[url];
    const [status, body] = Array.isArray(reply) ? reply : [200, reply];
    return { ok: status < 400, status, text: async () => (typeof body === 'string' ? body : JSON.stringify(body)) };
  };
  const api = window.StudioModules.Abilities;
  api.mount(el, { apiFetch, style: 'settings' });
  return { api, el, calls, opened, load: () => api.load(apiFetch), rest: () => new Promise((r) => setTimeout(r, 5)) };
}

test('no card says ready on trust', async () => {
  let info = INFO();
  const p = page({ '/api/abilities': () => info });
  await p.load();
  assert.match(p.el.innerHTML, /Searching needs a free key/);
  assert.match(p.el.innerHTML, /Off\. It would use Microsoft Edge\./);
  assert.equal(p.api.summary(), 'Reading web pages, Memory');

  info = INFO({ web: { sources: ['Tavily'] }, browser: { on: true, working: true }, memory: { notes: 1 } });
  await p.load();
  assert.match(p.el.innerHTML, /Ready, through Tavily\./);
  assert.match(p.el.innerHTML, /Ready, with Microsoft Edge\./);
  assert.match(p.el.innerHTML, /Ready\. 1 note so far\./);
  assert.equal(p.api.summary(), 'Web search, Browser, Memory');

  info = INFO({ browser: { on: true, working: false, problem: 'it <b>broke</b>' } });
  await p.load();
  assert.match(p.el.innerHTML, /Not working\. it &lt;b&gt;broke&lt;\/b&gt;/);

  assert.match(p.el.innerHTML, /It asks you before it clicks/);

  info = INFO({ browser: { name: null, asks: false } });
  await p.load();
  assert.match(p.el.innerHTML, /Needs Google Chrome or Microsoft Edge\./);
  assert.match(p.el.innerHTML, /without asking, as set in Permissions/);
  p.el.press('chrome');
  assert.deepEqual(p.opened, ['https://www.google.com/chrome/']);
});

test('a key is checked, kept out of the page afterwards, and a wrong one is named as wrong', async () => {
  let info = INFO();
  let answer = { ok: false, why: 'refused' };
  const p = page({ '/api/abilities': () => info, '/api/abilities/web/key': () => { if (answer.ok) info = INFO({ web: { sources: ['Tavily'] } }); return answer; } });
  await p.load();
  p.el.type('key', ' tvly-test ');
  p.el.press('save-key');
  await p.rest();
  assert.deepEqual(p.calls.find((c) => c[1])[1], { service: 'tavily', key: 'tvly-test' });
  assert.match(p.el.innerHTML, /Tavily does not know this key/);
  answer = { ok: true };
  p.el.press('save-key');
  await p.rest();
  assert.match(p.el.innerHTML, /stored in your vault/);
  assert.ok(!p.el.innerHTML.includes('tvly-test'));
  assert.equal(p.api.getState().key, '');
});

test('switches show what the gateway says, not what was clicked', async () => {
  const p = page({ '/api/abilities': INFO(), '/api/abilities/web': { ok: false, on: true }, '/api/abilities/browser': { ok: false, on: false, why: 'no_browser' } });
  await p.load();
  p.el.turn('web', false);
  await p.rest();
  assert.match(p.el.innerHTML, /Your company has turned this off/);
  assert.match(p.el.innerHTML, /aria-label="Search the web" checked/);
  p.el.turn('browser', true);
  await p.rest();
  assert.match(p.el.innerHTML, /needs Google Chrome or Microsoft Edge for this/);
});

test('only the ticked lines are sent, and only after a click', async () => {
  const p = page({ '/api/abilities': INFO(), '/api/memory/import': (b) => ({ ok: true, added: b.items.length, known: 1, always_read: false }) });
  await p.load();
  p.el.press('import');
  p.el.type('text', '- Name is Sam\n- Has a <i>dog</i>\n- Likes tea');
  p.el.press('read-text');
  assert.match(p.el.innerHTML, /Keep 3 lines/);
  assert.match(p.el.innerHTML, /Has a &lt;i&gt;dog&lt;\/i&gt;/);
  p.el.tick(2, false);
  assert.match(p.el.innerHTML, /Keep 2 lines/);
  assert.ok(!p.calls.some((c) => c[0] === '/api/memory/import'));
  p.el.press('keep');
  await p.rest();
  assert.deepEqual(p.calls.find((c) => c[0] === '/api/memory/import')[1], { from: 'ChatGPT', items: ['Name is Sam', 'Has a <i>dog</i>'] });
  assert.match(p.el.innerHTML, /2 lines added to Modesty&#39;s notes\. 1 line was there already\. The notes are long now/);
  assert.equal(p.api.getState().items.length, 0);
});

test('a message stands below its buttons, and the keyboard stays where it was', async () => {
  const p = page({ '/api/abilities': INFO(), '/api/abilities/web/try': { ok: false, needs_key: true } });
  await p.load();
  p.el.querySelector('[data-ab="try-web"]').focus();
  const pressed = p.el.press('try-web');
  assert.equal(p.el.document.activeElement, null, 'a button that is off cannot be in focus');
  await pressed;
  await p.rest();
  assert.equal(p.el.document.activeElement?.dataset.ab, 'try-web');
  const at = (text) => { const i = p.el.innerHTML.indexOf(text); assert.ok(i > 0, text); return i; };
  assert.ok(at('data-ab="try-web"') < at('Without a key, no search service answers'));

  p.el.press('import');
  await p.el.press('copy');
  await p.rest();
  assert.ok(at('data-ab="copy"') < at('Copied. Send it') && at('Copied. Send it') < at('data-ab="read-text"'));
});

test('an assistant without a name reads right in the sentences', async () => {
  const p = page({ '/api/abilities': INFO(), '/api/memory/import': { ok: true, added: 1, known: 0, always_read: true } });
  await p.load();
  p.el.press('import');
  p.el.type('from', 'Another assistant');
  p.el.type('text', '- Likes tea');
  await p.el.press('copy');
  await p.rest();
  assert.match(p.el.innerHTML, /send it to the other assistant, and/);
  p.el.press('read-text');
  assert.match(p.el.innerHTML, /From another assistant\. Take out/);
  await p.el.press('keep');
  await p.rest();
  assert.equal(p.calls.find(([u]) => u === '/api/memory/import')[1].from, 'another assistant');
});

test('Hermes on this computer is offered first and read without a file', async () => {
  const p = page({
    '/api/abilities': INFO({ memory: { hermes: true } }),
    '/api/memory/import/hermes': { text: 'Name is Sam\n§\nLikes tea' },
    '/api/memory/import': { ok: true, added: 1, known: 0, always_read: true },
  });
  await p.load();
  p.el.press('import');
  assert.match(p.el.innerHTML, /<option selected>Hermes<\/option>/);
  assert.match(p.el.innerHTML, /changes nothing there/);
  assert.doesNotMatch(p.el.innerHTML, /data-ab-file/);
  await p.el.press('read-hermes');
  await p.rest();
  p.el.tick(0, false);
  await p.el.press('keep');
  await p.rest();
  assert.deepEqual(p.calls.find(([u]) => u === '/api/memory/import')[1], { from: 'Hermes', items: ['Likes tea'] });
});

test('an older gateway is named as the reason', async () => {
  const p = page({ '/api/abilities': [404, 'not found'] });
  await p.load();
  assert.match(p.el.innerHTML, /older version/);
});

test('the page is in Settings and in setup, in plain words', () => {
  const html = read('renderer/index.html');
  const at = (name) => html.indexOf(`<script src="modules/${name}.js"></script>`);
  assert.ok(at('memory-import') > 0 && at('memory-import') < at('abilities') && at('abilities') < at('welcome-experience'));
  assert.ok(html.includes('data-subview="abilities"') && html.includes('id="view-abilities"') && html.includes('id="set-abilities"'));
  assert.match(read('renderer/app.js'), /SETTINGS_SUBVIEWS = new Set\(\[[^\]]*'abilities'/);
  for (const f of ['abilities', 'memory-import']) {
    assert.ok(!read(`renderer/modules/${f}.js`).includes('\u2014'), `${f} must have no em dashes`);
  }
});
