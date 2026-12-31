import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => fs.readFileSync(path.join(DESKTOP, rel), 'utf8');
const HTML = read('renderer/index.html');
const PAGE = 'https://github.com/o/r/releases/tag/v1.0.2';
const DEB = 'https://github.com/o/r/releases/download/v1.0.2/m.deb';

const UPDATE = { update_available: true, server_version: '1.0.1', latest: { version: '3.0.0', channel: 'stable', bytes: 1 } };
const NOTHING = { update_available: false, server_version: '1.0.1', latest: null };
const notice = (how, extra = {}) => ({
  enabled: true, managed: false, current_version: '1.0.1', checked_at: 1, error: null,
  new_version: how && { version: '1.0.2', how, download_url: null, command: null, page_url: PAGE, ...extra },
});

// An element per id that the page or the module's own markup holds.
function load({ release, check = NOTHING, api = 'http://127.0.0.1:8790', saves = true }) {
  const els = new Map();
  const element = (id) => {
    const classes = new Set(new RegExp(`class="[^"]*hidden[^"]*" id="${id}"`).test(HTML) ? ['hidden'] : []);
    const on = {};
    return {
      id, on, innerHTML: '', textContent: '', checked: false, style: {}, value: '',
      classList: {
        add: (c) => classes.add(c), remove: (c) => classes.delete(c), contains: (c) => classes.has(c),
        toggle: (c, want) => (want ? classes.add(c) : classes.delete(c)),
      },
      addEventListener: (type, fn) => { on[type] = fn; },
      scrollIntoView() {},
    };
  };
  const byId = (id) => {
    const made = [...els.values()].some((el) => el.innerHTML.includes(`id="${id}"`));
    if (!made && !HTML.includes(`id="${id}"`)) return null;
    if (!els.has(id)) els.set(id, element(id));
    return els.get(id);
  };
  const calls = [];
  const opened = [];
  const toasts = [];
  const views = [];
  const copied = [];
  const timers = [];
  const store = new Map();
  const escHtml = (s) => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/"/g, '&quot;');
  const window = {
    ModestyUtils: { $: (sel) => byId(sel.slice(1)), escHtml },
    PanelShell: {
      formatBytes: String,
      openExternalUrl: (url) => opened.push(url),
      copyText: async (text) => { copied.push(text); return true; },
    },
  };
  vm.runInNewContext(read('renderer/modules/updates-panel.js'), {
    window, URL, URLSearchParams, console, document: { getElementById: byId },
    localStorage: { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v), removeItem: (k) => store.delete(k) },
    setTimeout: (fn) => timers.push(fn), setInterval: () => {},
  });
  const apiFetch = async (url, opts = {}) => {
    calls.push(opts.body ? `${url} ${opts.body}` : url);
    if (url.startsWith('/api/updates/check')) return { ok: true, json: async () => check };
    if (url.startsWith('/api/settings')) return { ok: saves, status: 500 };
    return { ok: Boolean(release), status: 404, json: async () => release };
  };
  const panel = window.StudioModules.UpdatesPanel;
  const host = { apiFetch, getApi: () => api, showToast: (t) => toasts.push(t), switchView: (v) => views.push(v) };
  return { panel, host, byId, calls, opened, toasts, views, copied, timers, shown: (id) => Boolean(byId(id)) && !byId(id).classList.contains('hidden') };
}

async function start(opts) {
  const s = load(opts);
  await s.panel.init(s.host);
  await s.timers.shift()();
  await new Promise((r) => setImmediate(r));
  return s;
}

test('the page knows the module before app.js starts it', () => {
  assert.ok(HTML.indexOf('src="modules/updates-panel.js"') < HTML.indexOf('src="app.js"'));
});

test('a new version is announced and leads to the steps for this computer', async () => {
  const s = await start({ release: notice('debian_package', { download_url: DEB, command: 'sudo apt install ./m.deb' }) });
  assert.ok(s.shown('update-available-banner'));
  assert.ok(s.shown('sidebar-update-badge'));
  assert.match(s.byId('update-available-banner').innerHTML, /Modesty 1\.0\.2 is out\..*You have 1\.0\.1\./);
  s.byId('upd-banner-how').on.click();
  assert.deepEqual(s.views, ['about']);
  assert.equal(s.shown('update-available-banner'), false);
  assert.match(s.byId('upd-detail-box').innerHTML, /Download the package\..*sudo apt install \.\/m\.deb/s);
  assert.equal(s.byId('upd-status-pill').textContent, '1.0.2 is out');
  s.byId('upd-release-download').on.click();
  s.byId('upd-release-page').on.click();
  assert.deepEqual(s.opened, [DEB, PAGE]);
  await s.byId('upd-release-copy').on.click();
  assert.deepEqual(s.copied, ['sudo apt install ./m.deb']);
});

test('a Mac app is dragged, plain files are updated in a terminal', async () => {
  const mac = await start({ release: notice('mac_app', { download_url: 'https://github.com/o/r/m.dmg' }) });
  assert.match(mac.byId('upd-detail-box').innerHTML, /drag the new one to Applications/);
  assert.equal(mac.byId('upd-release-copy'), null);
  const files = await start({ release: notice('files', { command: 'modesty update' }) });
  assert.match(files.byId('upd-detail-box').innerHTML, /<code>modesty update<\/code>/);
  assert.equal(files.byId('upd-release-download'), null);
});

test('a dismissed version stays away until the button is pressed', async () => {
  const s = await start({ release: notice('files', { command: 'modesty update' }) });
  s.byId('upd-banner-dismiss').on.click();
  await s.panel.checkForUpdates();
  assert.equal(s.shown('update-available-banner'), false);
  assert.ok(s.calls.at(-1).endsWith('now=false'));
  await s.byId('upd-check-btn').on.click();
  await new Promise((r) => setImmediate(r));
  assert.ok(s.calls.at(-1).endsWith('now=true'));
  assert.ok(s.shown('update-available-banner'));
});

test('a computer with its own source of versions gets those', async () => {
  const s = await start({ check: UPDATE, release: notice('files', { command: 'modesty update' }) });
  assert.match(s.byId('update-available-banner').innerHTML, /v3\.0\.0/);
  assert.doesNotMatch(s.byId('upd-detail-box').innerHTML, /1\.0\.2/);
  const managed = await start({ release: { ...notice(null), managed: true, checked_at: null } });
  assert.equal(managed.shown('upd-look-row'), false);
  assert.equal(managed.byId('upd-status-pill').textContent, 'Up to date');
});

test('another computer and an older server say nothing', async () => {
  const far = await start({ api: 'https://modesty.example.com', release: notice('files') });
  assert.equal(far.calls.some((url) => url.includes('/release')), false);
  assert.equal(far.shown('update-available-banner'), false);
  const old = await start({ release: null });
  assert.equal(old.shown('upd-look-row'), false);
  assert.equal(old.byId('upd-status-pill').textContent, 'Up to date');
});

test('the switch is saved, and says so when it was not', async () => {
  const off = { ...notice(null), enabled: false, checked_at: null };
  const s = await start({ release: off });
  assert.ok(s.shown('upd-look-row'));
  assert.equal(s.byId('upd-look').checked, false);
  assert.equal(s.byId('upd-status-pill').textContent, 'Not checked');
  await s.byId('upd-look').on.change({ target: { checked: true } });
  assert.ok(s.calls.includes('/api/settings {"look_for_updates":true}'));
  const fails = await start({ release: off, saves: false });
  await fails.byId('upd-look').on.change({ target: { checked: true } });
  assert.match(fails.toasts[0], /not saved/);
  assert.equal(fails.byId('upd-look').checked, false);
});

test('a failed look is quiet at start and named after the button', async () => {
  const s = await start({ release: { ...notice(null), checked_at: null, error: 'no network' } });
  assert.deepEqual(s.toasts, []);
  assert.equal(s.byId('upd-status-pill').textContent, 'Not checked');
  await s.byId('upd-check-btn').on.click();
  await new Promise((r) => setImmediate(r));
  assert.match(s.toasts[0], /no network/);
  assert.equal(s.byId('upd-status-pill').textContent, 'Check failed');
});
