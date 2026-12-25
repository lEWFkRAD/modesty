import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DESKTOP = path.resolve(__dirname, '..');
const require = createRequire(import.meta.url);
const stage = require(path.join(DESKTOP, 'renderer/modules/asset-stage.js'));

test('elapsed time reads as minutes and seconds', () => {
  assert.equal(stage.formatElapsed(0), '0:00');
  assert.equal(stage.formatElapsed(41_400), '0:41');
  assert.equal(stage.formatElapsed(125_000), '2:05');
  assert.equal(stage.formatElapsed(-5), '0:00');
});

test('a piece is named by its own <title>', () => {
  assert.equal(stage.titleFromMarkup('<html><head><TITLE> Lisbon\n budget </TITLE></head></html>'), 'Lisbon budget');
  assert.equal(stage.titleFromMarkup('<svg><rect/></svg>'), '');
});

test('kinds map to the gallery groups the record uses', () => {
  assert.equal(stage.kindToGroup('html'), 'page');
  assert.equal(stage.kindToGroup('image'), 'picture');
  assert.equal(stage.kindToGroup('model3d'), 'model');
  assert.equal(stage.kindToGroup('whatever'), 'file');
  assert.equal(stage.groupLabel('model'), '3D model');
});

test('the stage frame gets a no-network policy without losing the page', () => {
  const full = stage.stageSrcdoc('<!doctype html><html><head><title>T</title></head><body>x</body></html>', false);
  assert.match(full, /<head><meta http-equiv="Content-Security-Policy" content="default-src 'none'/);
  assert.match(full, /<title>T<\/title>/);
  const noHead = stage.stageSrcdoc('<html><body>x</body></html>', false);
  assert.match(noHead, /<html><head><meta http-equiv="Content-Security-Policy"/);
  const svg = stage.stageSrcdoc('<svg viewBox="0 0 1 1"></svg>', true);
  assert.match(svg, /^<!doctype html>/);
  assert.match(svg, /Content-Security-Policy/);
  assert.match(svg, /<svg viewBox="0 0 1 1"><\/svg><\/body>/);
});

test('download names come from the file, else the title and kind', () => {
  assert.equal(stage.downloadName('Dusk ridge', 'image', '/home/u/out/ridge.png'), 'ridge.png');
  assert.equal(stage.downloadName('Lisbon: trip/budget', 'html', null), 'Lisbon trip budget.html');
  assert.equal(stage.downloadName('', 'svg', ''), 'piece.svg');
});

test('the stage opens by itself only when it would not take the pane from other work', () => {
  const closed = { open: false };
  assert.equal(stage.mayAutoOpen({ split: closed }), true);
  assert.equal(stage.mayAutoOpen({ split: closed, autoSetting: '0' }), false);
  assert.equal(stage.mayAutoOpen({ split: closed, dismissed: true }), false);
  assert.equal(stage.mayAutoOpen({ split: closed, splitChatOpen: true }), false);
  assert.equal(stage.mayAutoOpen({ split: { open: true, tab: 'screen', kind: 'asset' } }), true);
  assert.equal(stage.mayAutoOpen({ split: { open: true, tab: 'screen', kind: 'diff' } }), false);
  assert.equal(stage.mayAutoOpen({ split: { open: true, tab: 'screen', kind: 'terminal' } }), false);
  assert.equal(stage.mayAutoOpen({ split: { open: true, tab: 'build-watch', kind: 'asset' } }), false);
});

test('an attached file is matched to its record by path, then by name', () => {
  const assets = [
    { id: 'a', current: { file_path: '/tmp/other.png' } },
    { id: 'b', current: { file_path: '/real/out/ridge.png' } },
    { id: 'c', current: {} },
  ];
  assert.equal(stage.matchAttached(assets, '/real/out/ridge.png').id, 'b');
  assert.equal(stage.matchAttached(assets, '~/out/ridge.png').id, 'b');
  assert.equal(stage.matchAttached(assets, '/x/missing.png'), null);
  assert.equal(stage.matchAttached(null, '/x/y.png'), null);
});

test('a page in the chat is a chip that keeps its source for Copy and the library', () => {
  const ctx = {
    frameSeq: 0,
    escHtml: (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])),
    escAttr: (s) => String(s ?? '').replace(/"/g, '&quot;'),
    window: { StudioModules: { AssetStage: stage } },
    Math,
  };
  vm.createContext(ctx);
  vm.runInContext(fs.readFileSync(path.join(DESKTOP, 'renderer/modules/markdown-blocks.js'), 'utf8'), ctx);
  const done = vm.runInContext("renderHtmlCard('html', '<html><head><title>Trip budget</title></head><body><p>x</p></body></html>', false)", ctx);
  assert.match(done, /data-stage-open="html_1_/);
  assert.match(done, /class="stage-chip-title">Trip budget</);
  assert.match(done, /<code id="src_html_1_[a-z0-9]+" class="language-html">&lt;html&gt;/);
  assert.doesNotMatch(done, /<iframe/, 'no inline frame: the piece opens on the stage');
  const live = vm.runInContext("renderHtmlCard('svg', '<svg>\\n<rect/>', true)", ctx);
  assert.match(live, /is-streaming/);
  assert.match(live, /Drawing…/);
  assert.match(live, /Picture · 2 lines/);
  assert.doesNotMatch(live, /data-stage-open/);
});

test('time taken reads in plain words', () => {
  assert.equal(stage.durationWords(1), '1 second');
  assert.equal(stage.durationWords(41), '41 seconds');
  assert.equal(stage.durationWords(72), '1 min 12 s');
  assert.equal(stage.durationWords(120), '2 min');
  assert.equal(stage.durationWords(3600), '1 hour');
  assert.equal(stage.durationWords(5400), '1.5 hours');
});

test('the craft summary names the time and the number of steps', () => {
  assert.equal(stage.craftSummary({ seconds: 41, steps: [{}, {}, {}] }), '41 seconds · 3 steps');
  assert.equal(stage.craftSummary({ seconds: 5, steps: [{}] }), '5 seconds · 1 step');
  assert.equal(stage.craftSummary({ steps: [] }), 'no tools used');
  assert.equal(stage.craftSummary(null), '');
});

test('the strip lists every version, even ones the record list has not sent', () => {
  const asset = { version_count: 3, current: { version: 3, note: 'newest' } };
  assert.deepEqual(stage.stripVersions({ version_count: 1 }, null), []);
  assert.deepEqual(stage.stripVersions(asset, null), [{ version: 1 }, { version: 2 }, { version: 3, note: 'newest' }]);
  const full = [{ version: 1, note: 'a' }, { version: 2, note: 'b' }, { version: 3, note: 'c' }];
  assert.deepEqual(stage.stripVersions(asset, full).map((v) => v.note), ['a', 'b', 'c']);
});

test('version thumbnails and the side-by-side stay sandboxed', () => {
  const fs = require('node:fs');
  const src = fs.readFileSync(path.join(DESKTOP, 'renderer/modules/asset-stage.js'), 'utf8');
  const frames = src.match(/<iframe[^>]*>/g) || [];
  assert.ok(frames.length >= 3);
  for (const f of frames) assert.match(f, /sandbox="allow-scripts"/);
  assert.doesNotMatch(src, /allow-same-origin/);
});

test('only pictures can become the wallpaper, and drawings keep their shape', () => {
  assert.equal(stage.canBeWallpaper('image'), true);
  assert.equal(stage.canBeWallpaper('svg'), true);
  assert.equal(stage.canBeWallpaper('html'), false);
  assert.equal(stage.canBeWallpaper('audio'), false);
  assert.deepEqual(stage.wallpaperSize(160, 100), { width: 2560, height: 1600 });
  assert.deepEqual(stage.wallpaperSize(0, 0), { width: 2560, height: 1440 });
});

test('only a piece with script of its own asks for a live frame', () => {
  assert.equal(stage.hasOwnScript('<h1>Budget</h1><p>Total 2,840</p>'), false);
  assert.equal(stage.hasOwnScript('<button id="b">+</button><SCRIPT>b.onclick = () => {}</SCRIPT>'), true);
  assert.equal(stage.hasOwnScript('<script type="module">1</script>'), true);
  assert.equal(stage.hasOwnScript('<p>a description of scripts</p>'), false);
  assert.equal(stage.hasOwnScript(null), false);
});
