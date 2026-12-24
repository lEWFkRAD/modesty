import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const RENDERER = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../renderer');
const read = (rel) => fs.readFileSync(path.join(RENDERER, rel), 'utf8');
const html = read('index.html');
const tabs = [...html.matchAll(/class="subnav-tab[^"]*"[^>]*data-subview="([^"]+)"[^>]*><span>([^<]+)</g)]
  .map((m) => ({ view: m[1], label: m[2].trim().replace(/&amp;/g, '&') }));

const viewHtml = (name) => {
  const start = html.indexOf(`id="view-${name}"`);
  assert.ok(start > 0, `index.html must define #view-${name}`);
  const next = html.indexOf('<section class="view"', start);
  return html.slice(start, next < 0 ? undefined : next);
};

test('every settings menu item opens a page built on the shared layout, under the same name everywhere', () => {
  assert.equal(tabs.length, 10);
  const app = read('app.js');
  const pill = read('modules/m01-pill-theme.js');
  const subviews = app.match(/const SETTINGS_SUBVIEWS = new Set\(\[([^\]]+)\]/)[1];
  for (const { view, label } of tabs) {
    const page = viewHtml(view);
    assert.match(page, /page-column set-page/, `#view-${view} must use the shared settings page`);
    const title = page.match(/<h2>([^<]+)<\/h2>/)[1].replace(/&amp;/g, '&');
    assert.equal(title, label, `#view-${view} heading must match its menu item`);
    assert.ok(subviews.includes(`'${view}'`), `SETTINGS_SUBVIEWS must list ${view}`);
    assert.ok(app.includes(`${view}: '${label}'`), `VIEW_TITLES must call ${view} "${label}"`);
    assert.ok(pill.includes(`id: '${view}'`) && pill.includes(`label: '${label}'`), `the Settings dropdown must list ${label}`);
  }
});

test('a page with fields that wait for Save has exactly one save bar', () => {
  for (const { view } of tabs) {
    const page = viewHtml(view);
    const bars = (page.match(/data-savebar(?!-)/g) || []).length;
    assert.equal(bars, /data-save(?!bar)/.test(page) ? 1 : 0, `#view-${view} save bar count`);
  }
});

test('editing shows the save bar, and saving or discarding hides it', () => {
  const classes = () => {
    const s = new Set(['hidden']);
    return { toggle: (c, on) => (on ? s.add(c) : s.delete(c)), has: (c) => s.has(c) };
  };
  const msg = { textContent: '' };
  const bar = { classList: classes(), querySelector: () => msg };
  const tab = { classList: classes() };
  const view = { id: 'view-settings' };
  const on = {};
  const ctx = vm.createContext({
    window: {},
    document: {
      addEventListener: (type, fn) => { on[type] = fn; },
      querySelector: (sel) => (sel.startsWith('#view-settings ') ? bar : sel.includes('"settings"') ? tab : null),
    },
  });
  vm.runInContext(read('modules/settings-shell.js'), ctx);
  const shell = ctx.window.SettingsShell;
  const field = (inSave) => ({ closest: (sel) => (sel === '.view' ? view : sel === '[data-save]' && inSave ? {} : null) });

  on.input({ target: field(false) });
  assert.equal(shell.isDirty('settings'), false, 'fields outside a save block apply at once');

  on.input({ target: field(true) });
  assert.equal(shell.isDirty('settings'), true);
  assert.equal(bar.classList.has('hidden'), false);
  assert.equal(tab.classList.has('is-dirty'), true);
  assert.equal(msg.textContent, 'Unsaved changes');

  shell.markSaved('settings');
  assert.equal(shell.isDirty('settings'), false);
  assert.equal(bar.classList.has('hidden'), true);

  let reloaded = 0;
  shell.onDiscard('settings', () => { reloaded += 1; });
  shell.markDirty('settings');
  const discard = { closest: (sel) => (sel === '.view' ? view : sel === '[data-savebar-discard]' ? discard : null) };
  on.click({ target: discard });
  assert.equal(shell.isDirty('settings'), false);
  assert.equal(reloaded, 1, 'discard reloads the saved values');
});
