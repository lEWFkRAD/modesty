import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';

const require = createRequire(import.meta.url);
const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const wall = require(path.join(DESKTOP, 'renderer/modules/work-wall.js'));
const read = (rel) => fs.readFileSync(path.join(DESKTOP, rel), 'utf8');

const NOW = new Date(2026, 11, 25, 15, 0, 0);
const at = (y, m, d, h = 12) => new Date(y, m, d, h).toISOString();
const piece = (over = {}) => ({
  id: 'ast_1', kind: 'html', group: 'page', title: 'Lisbon trip budget', version_count: 1,
  updated_at: at(2026, 11, 25), current: { mime: 'text/html', size_bytes: 900, content_hash: 'abc' }, ...over,
});

test('days read the way a person says them', () => {
  assert.equal(wall.relDay(at(2026, 11, 25, 1), NOW), 'today');
  assert.equal(wall.relDay(at(2026, 11, 24, 23), NOW), 'yesterday');
  assert.match(wall.relDay(at(2026, 11, 21), NOW), /^[A-Za-z]{2,4}\.?$/);
  assert.match(wall.relDay(at(2026, 10, 3), NOW), /3/);
  assert.match(wall.relDay(at(2025, 10, 3), NOW), /2025/);
  assert.equal(wall.relDay('not a date', NOW), '');
});

test('pieces are grouped under this week, this month, then by month', () => {
  const sections = wall.groupSections([
    piece({ id: 'a', updated_at: at(2026, 11, 25) }),
    piece({ id: 'b', updated_at: at(2026, 11, 20) }),
    piece({ id: 'c', updated_at: at(2026, 11, 4) }),
    piece({ id: 'd', updated_at: at(2026, 9, 9) }),
    piece({ id: 'e', updated_at: at(2025, 9, 9) }),
  ], NOW);
  assert.deepEqual(sections.map((s) => s.items.map((a) => a.id).join('')), ['ab', 'c', 'd', 'e']);
  assert.equal(sections[0].label, 'This week');
  assert.equal(sections[1].label, 'Earlier this month');
  assert.doesNotMatch(sections[2].label, /2026/);
  assert.match(sections[3].label, /2025/);
});

test('a tile says its kind, its version when revised, and its day', () => {
  assert.equal(wall.tileMeta(piece(), NOW), 'Page · today');
  assert.equal(wall.tileMeta(piece({ version_count: 3 }), NOW), 'Page · v3 · today');
  assert.equal(wall.tileMeta(piece({ group: 'model', kind: 'model3d', updated_at: at(2026, 11, 24) }), NOW), '3D model · yesterday');
});

test('the newest piece is large only on the unfiltered wall; documents stand tall', () => {
  assert.equal(wall.tileSpan(piece(), 0, true), 'hero');
  assert.equal(wall.tileSpan(piece(), 0, false), '');
  assert.equal(wall.tileSpan(piece(), 1, true), '');
  assert.equal(wall.tileSpan(piece({ group: 'document' }), 2, true), 'tall');
});

test('each kind gets the right sort of thumbnail', () => {
  assert.equal(wall.thumbMode(piece()), 'frame');
  assert.equal(wall.thumbMode(piece({ kind: 'svg', group: 'picture' })), 'svg');
  assert.equal(wall.thumbMode(piece({ kind: 'image', group: 'picture', current: { mime: 'image/png', size_bytes: 4000 } })), 'image');
  assert.equal(wall.thumbMode(piece({ kind: 'image', group: 'picture', current: { mime: 'image/png', size_bytes: 90 * 1024 * 1024 } })), 'glyph');
  assert.equal(wall.thumbMode(piece({ kind: 'audio', group: 'sound' })), 'wave');
  assert.equal(wall.thumbMode(piece({ kind: 'document', group: 'document', current: { mime: 'text/markdown', size_bytes: 3000 } })), 'paper');
  assert.equal(wall.thumbMode(piece({ kind: 'pdf', group: 'document', current: { mime: 'application/pdf', size_bytes: 3000 } })), 'glyph');
  assert.equal(wall.thumbMode(piece({ kind: 'model3d', group: 'model' })), 'glyph');
});

test('a sound keeps the same waveform every time', () => {
  const a = wall.waveBars('hash-one');
  assert.equal(a.length, 28);
  assert.deepEqual(a, wall.waveBars('hash-one'));
  assert.notDeepEqual(a, wall.waveBars('hash-two'));
  assert.ok(a.every((h) => h >= 18 && h <= 100));
});

test('filters and search become the gateway query', () => {
  assert.equal(wall.listQuery('all', ''), 'limit=60');
  assert.equal(wall.listQuery('picture', ''), 'group=picture&limit=60');
  assert.equal(wall.listQuery('pinned', ' lisbon '), 'pinned=true&q=lisbon&limit=60');
  assert.equal(wall.listQuery('all', '', 60), 'limit=60&offset=60');
});

test('a paper preview drops front matter and markdown marks', () => {
  const out = wall.paperExcerpt('---\ntitle: x\n---\n# Lease summary\n\n\n**Rent** is `1,450`.\n> note');
  assert.equal(out, 'Lease summary\n\nRent is 1,450.\n note');
});

test('the wall is wired into the app and replaces the old library', () => {
  const html = read('renderer/index.html');
  const app = read('renderer/app.js');
  const nu = read('renderer/modules/nocturne-upgrades.js');
  const src = read('renderer/modules/work-wall.js');
  assert.match(html, /<section class="view" id="view-work"/);
  assert.match(html, /data-view="work"/);
  assert.ok(html.indexOf('src="modules/asset-stage.js"') < html.indexOf('src="modules/work-wall.js"'));
  assert.match(app, /work: 'Pieces'/);
  assert.match(app, /WorkWall\?\.onViewChange\?\.\(name\)/);
  assert.doesNotMatch(nu, /nocturne-artifact-modal|modesty_saved_artifacts_v1/);
  assert.match(src, /sandbox="allow-scripts"/, 'page thumbnails must stay sandboxed');
  assert.doesNotMatch(src, /allow-same-origin/);
});
