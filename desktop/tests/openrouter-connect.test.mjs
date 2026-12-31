import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => fs.readFileSync(path.join(DESKTOP, rel), 'utf8');
const SOURCE = read('renderer/modules/openrouter-connect.js');
const AUTH = 'https://openrouter.ai/auth?code_challenge=x&state=flow-1';
const FREE = 'openrouter/openrouter/free';

// Just enough of an element: a button or input exists while its data attribute is in the markup.
function fakeElement() {
  const el = { isConnected: true, parts: new Map() };
  let html = '';
  Object.defineProperty(el, 'innerHTML', { get: () => html, set: (v) => { html = v; el.parts.clear(); } });
  el.querySelector = (selector) => {
    const attr = selector.slice(1, -1);
    if (!html.includes(attr)) return null;
    if (!el.parts.has(attr)) {
      const on = {};
      el.parts.set(attr, { on, value: '', addEventListener: (type, fn) => { on[type] = fn; } });
    }
    return el.parts.get(attr);
  };
  el.press = (act) => {
    const part = el.querySelector(`[data-or="${act}"]`);
    assert.ok(part, `button ${act} must be on screen:\n${html}`);
    return part.on.click();
  };
  el.type = (text) => {
    const input = el.querySelector('[data-or-code]');
    input.value = text;
    input.on.input();
  };
  return el;
}

function load(replies, style = 'setup', opens = true) {
  const calls = [];
  const opened = [];
  const timers = [];
  const inPage = [];
  const window = {
    modestyDesktop: { openPath: async (url) => { opened.push(url); return opens; } },
    open: (url) => { inPage.push(url); },
  };
  vm.runInNewContext(SOURCE, {
    window,
    console,
    setTimeout: (fn) => timers.push(fn),
    clearTimeout: () => { timers.length = 0; },
  });
  const changes = [];
  const apiFetch = async (url, opts = {}) => {
    const key = `${opts.method || 'GET'} ${url}`;
    calls.push({ key, body: opts.body ? JSON.parse(opts.body) : null });
    const reply = Array.isArray(replies[key]?.[0]) ? replies[key].shift() : replies[key];
    if (!reply) throw new Error('offline');
    const [status, body] = reply;
    return { ok: status < 400, status, text: async () => (typeof body === 'string' ? body : JSON.stringify(body)) };
  };
  const el = fakeElement();
  const or = window.StudioModules.OpenRouterConnect;
  or.mount(el, { apiFetch, style, onChange: () => changes.push(1) });
  return { or, el, calls, opened, inPage, changes, timers, apiFetch, tick: () => timers.shift()() };
}

const START = 'POST /api/routers/openrouter/connect';
const STATUS = 'GET /api/routers/openrouter/connect/flow-1';
const FINISH = 'POST /api/routers/openrouter/finish';
const browser = [200, { ok: true, state: 'flow-1', authorize_url: AUTH, mode: 'browser' }];

test('signing in through the browser finishes by itself', async () => {
  const s = load({ [START]: browser, [STATUS]: [[200, { status: 'pending' }], [200, { status: 'connected' }]] });
  assert.match(s.el.innerHTML, /What you send to these models leaves this computer/);
  await s.el.press('start');
  assert.deepEqual(s.opened, [AUTH]);
  assert.match(s.el.innerHTML, /Finish signing in/);
  await s.tick();
  assert.match(s.el.innerHTML, /Finish signing in/);
  await s.tick();
  assert.match(s.el.innerHTML, /OpenRouter is connected/);
  assert.equal(s.changes.length, 1);
  assert.equal(s.timers.length, 0, 'polling stops');
});

test('a phone or remote Modesty takes a pasted code', async () => {
  const s = load({ [START]: [200, { state: 'flow-1', authorize_url: AUTH, mode: 'code' }], [FINISH]: [200, { ok: true }] });
  await s.el.press('start');
  assert.equal(s.timers.length, 0, 'nothing to wait for');
  s.el.type('  abc-123 ');
  await s.el.press('send');
  assert.deepEqual(s.calls.at(-1), { key: FINISH, body: { state: 'flow-1', code: 'abc-123' } });
  assert.match(s.el.innerHTML, /OpenRouter is connected/);
});

test('every failure says so and lets the user try again', async () => {
  const cases = [
    [{}, /could not start/],
    [{ [START]: [500, 'oops'] }, /could not start/],
    [{ [START]: [404, ''] }, /older version/],
    [{ [START]: [200, { state: 'flow-1', authorize_url: 'https://evil.example/auth', mode: 'browser' }] }, /could not start/],
    [{ [START]: browser, [STATUS]: [200, { status: 'error', error: 'No <b>luck</b>' }] }, /No &lt;b&gt;luck/],
    [{ [START]: browser, [STATUS]: [200, { status: 'expired' }] }, /took too long/],
  ];
  for (const [replies, message] of cases) {
    const s = load(replies);
    await s.el.press('start');
    if (s.timers.length) await s.tick();
    assert.match(s.el.innerHTML, message);
    assert.match(s.el.innerHTML, /data-or="start"/);
    assert.equal(s.changes.length, 0);
  }
});

test('a browser the desktop app cannot open is opened from the page', async () => {
  const works = load({ [START]: browser });
  await works.el.press('start');
  assert.equal(works.inPage.length, 0);
  const fails = load({ [START]: browser }, 'setup', false);
  await fails.el.press('start');
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(fails.inPage, [AUTH]);
});

test('an old failure goes away once OpenRouter is connected another way', async () => {
  const s = load({});
  await s.el.press('start');
  assert.match(s.el.innerHTML, /role="alert"/);
  s.or.setStatus({ active_model: 'local-model', routers: { openrouter: true } });
  assert.doesNotMatch(s.el.innerHTML, /role="alert"/);
  await s.el.press('start');
  assert.match(s.el.innerHTML, /role="alert"/, 'a new failure still shows');
});

test('cancel stops waiting, and a late answer is ignored', async () => {
  const s = load({ [START]: browser, [STATUS]: [200, { status: 'connected' }] });
  await s.el.press('start');
  const late = s.timers[0];
  s.el.press('cancel');
  await late();
  assert.equal(s.or.getState().connected, false);
  assert.match(s.el.innerHTML, /data-or="start"/);
});

test('the model changes only when the user asks for it', async () => {
  const s = load({ 'POST /api/model': [200, { ok: true, active_model: FREE }] });
  s.or.setStatus({ active_model: 'local-model', routers: { openrouter: true } });
  assert.equal(s.calls.length, 0);
  assert.equal(s.or.summary(), 'OpenRouter connected. Pick a model in the model menu.');
  assert.match(s.el.innerHTML, /50 free requests a day/);
  await s.el.press('free');
  assert.deepEqual(s.calls, [{ key: 'POST /api/model', body: { model: FREE } }]);
  assert.equal(s.or.summary(), 'OpenRouter free models');
  assert.doesNotMatch(s.el.innerHTML, /data-or="free"/);
});

test('where no model fits on the computer, connecting is the main button', async () => {
  const s = load({ [START]: browser, [STATUS]: [200, { status: 'connected' }], 'POST /api/model': [200, { ok: true, active_model: FREE }] });
  const button = (html, act) => html.match(new RegExp(`class="([^"]+)" data-or="${act}"`))?.[1];
  assert.equal(button(s.el.innerHTML, 'start'), 'comm-key-ghost', 'an extra elsewhere');

  // Like the real screens: told of a change, it draws itself again and mounts anew.
  let el = null;
  let drawn = 0;
  const draw = () => {
    if (el) el.isConnected = false;
    el = fakeElement();
    drawn += 1;
    assert.ok(drawn < 10, 'drawing again must not go on for ever');
    s.or.mount(el, { apiFetch: s.apiFetch, style: 'setup', needed: true, onChange: draw });
  };
  draw();
  assert.equal(button(el.innerHTML, 'start'), 'comm-key-primary');
  await el.press('start');
  await s.tick();
  assert.equal(drawn, 2);
  assert.match(el.innerHTML, /OpenRouter is connected\.<\/strong> One more step/);
  assert.equal(button(el.innerHTML, 'free'), 'comm-key-primary');
  assert.equal(s.or.inUse(), false);
  await el.press('free');
  assert.equal(s.or.inUse(), true);
  assert.doesNotMatch(el.innerHTML, /One more step/);
});

test('setup and settings show the same sign-in', async () => {
  const s = load({ [START]: browser });
  const other = fakeElement();
  s.or.mount(other, { apiFetch: s.apiFetch, style: 'settings' });
  await s.el.press('start');
  assert.match(other.innerHTML, /Finish signing in/);
  other.isConnected = false;
  s.el.press('cancel');
  assert.match(other.innerHTML, /Finish signing in/, 'a screen that is gone is not painted');
});

test('both screens load the button, and the texts hold no em dashes', () => {
  const html = read('renderer/index.html');
  const at = (name) => html.indexOf(`modules/${name}.js`);
  assert.ok(at('openrouter-connect') > 0 && at('openrouter-connect') < at('welcome-experience'));
  assert.match(read('renderer/modules/welcome-experience.js'), /mount\(el\('comm-openrouter'\)/);
  assert.match(read('renderer/modules/nocturne-upgrades.js'), /router-openrouter-connect/);
  assert.doesNotMatch(SOURCE, /\u2014/);
});
