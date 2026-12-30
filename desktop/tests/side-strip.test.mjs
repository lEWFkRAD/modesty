import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';

const require = createRequire(import.meta.url);
const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const strip = require(path.join(DESKTOP, 'renderer/modules/side-strip.js'));
const read = (rel) => fs.readFileSync(path.join(DESKTOP, rel), 'utf8');

const NOW = new Date(2026, 11, 28, 15, 0, 0);
const at = (d, h = 12) => new Date(2026, 11, d, h).toISOString();
const chat = (id, d, over = {}) => ({ id, title: `Chat ${id}`, last_line: '', updated_at: at(d), ...over });
const names = (rows) => rows.map((r) => r.title);

test('Main leads the list as Modesty, then the newest chat, and an unnamed chat still has a name', () => {
  const rows = strip.chatRows([chat('a', 20), chat('b', 27, { title: 'New session' }), chat('m', 1, { main: true, title: 'Main' })]);
  assert.deepEqual(names(rows), ['Modesty', 'New chat', 'Chat a']);
});

test('people and teams stand between the chats by time, and a project stands under its team', () => {
  const people = [
    { kind: 'project', id: 'p1', parent: 't1', title: 'Roof', at: Date.parse(at(28)) },
    { kind: 'person', id: 'sam', title: 'Sam', line: 'When do the tiles come?', at: Date.parse(at(26)) },
    { kind: 'team', id: 't1', title: 'Our house', at: Date.parse(at(25)) },
    { kind: 'project', id: 'p2', parent: 'gone', title: 'Garden', at: Date.parse(at(1)) },
  ];
  const sessions = [chat('m', 1, { main: true }), chat('a', 27)];
  const all = strip.chatRows(sessions, people);
  assert.deepEqual(names(all), ['Modesty', 'Chat a', 'Sam', 'Our house', 'Roof', 'Garden']);
  assert.deepEqual(all.filter((r) => r.nested).map((r) => r.id), ['p1']);
  assert.deepEqual(names(strip.chatRows(sessions, people, { filter: 'people' })), ['Sam']);
  assert.deepEqual(names(strip.chatRows(sessions, people, { filter: 'teams' })), ['Our house', 'Roof', 'Garden']);
  assert.deepEqual(names(strip.chatRows(sessions, people, { filter: 'modesty' })), ['Modesty', 'Chat a']);
});

test('the search keeps what the gateway found, and looks through people itself', () => {
  const people = [
    { kind: 'team', id: 't1', title: 'Our house', at: 2 },
    { kind: 'project', id: 'p1', parent: 't1', title: 'Roof tiles', at: 1 },
    { kind: 'person', id: 'maya', title: 'Maya', at: 3 },
  ];
  // "tiles" is said inside this chat, so its name does not show it.
  const rows = strip.chatRows([chat('a', 20)], people, { query: 'TILES' });
  assert.deepEqual(names(rows), ['Chat a', 'Our house', 'Roof tiles']);
});

test('a chat that was never used stays out of the list, unless it is open or at work', () => {
  const empty = (id, d, over = {}) => chat(id, d, { title: 'New session', message_count: 0, ...over });
  const sessions = [empty('m', 1, { main: true, title: 'Main' }), empty('e1', 23), empty('e2', 23), empty('named', 22, { title: 'Taxes' }), chat('a', 20, { message_count: 4 })];
  assert.deepEqual(strip.chatRows(sessions).map((r) => r.id), ['m', 'named', 'a']);
  assert.deepEqual(strip.chatRows(sessions, [], { keep: ['e2'] }).map((r) => r.id), ['m', 'e2', 'named', 'a']);
  // An older gateway does not say how many messages there are. Nothing is hidden on a guess.
  assert.equal(strip.chatRows([chat('b', 27, { title: '' })]).length, 1);
});

test('a name does not show the marks of the text it was taken from', () => {
  assert.equal(strip.plainTitle('## Status: step 6'), 'Status: step 6');
  assert.equal(strip.plainTitle('**Bold** and `code`'), 'Bold and code');
  assert.equal(strip.plainTitle('- first thing'), 'first thing');
  for (const same of ['Room #4', 'a * b * c', '__init__.py', '#hashtag', '##', '']) assert.equal(strip.plainTitle(same), same);
  assert.deepEqual(names(strip.chatRows([chat('a', 20, { title: '## Status' })])), ['Status']);
});

test('chats stand under their day, then under their month, and a row does not repeat its heading', () => {
  assert.equal(strip.dayGroup(at(28, 9), NOW), 'Today');
  assert.equal(strip.dayGroup(at(27, 23), NOW), 'Yesterday');
  assert.equal(strip.dayGroup(at(22), NOW), 'Last 7 days');
  assert.match(strip.dayGroup(at(21), NOW), /^[^\d]+$/);
  assert.notEqual(strip.dayGroup(at(21), NOW), 'Last 7 days');
  assert.match(strip.dayGroup(new Date(2025, 5, 3), NOW), /2025/);
  assert.equal(strip.dayGroup(0, NOW), 'Older');
  assert.equal(strip.dayGroup('nonsense', NOW), 'Older');
  assert.match(strip.rowTime(at(27, 9), NOW), /9/);
  assert.equal(strip.rowTime(at(3), NOW), strip.shortTime(at(3), NOW));
  assert.equal(strip.rowTime('', NOW), '');
});

test('the times are short and plain', () => {
  assert.match(strip.shortTime(at(28, 9), NOW), /9/);
  assert.equal(strip.shortTime(at(27, 23), NOW), 'Yesterday');
  assert.match(strip.shortTime(at(24), NOW), /^[^\d]+$/);
  assert.match(strip.shortTime(at(3), NOW), /3/);
  assert.match(strip.shortTime(new Date(2025, 5, 3), NOW), /2025/);
  assert.equal(strip.shortTime('', NOW), '');
  assert.equal(strip.shortTime('nonsense', NOW), '');
});

test('the row in Tools counts what runs and says when Modesty waits for an OK', () => {
  const none = strip.runningState();
  assert.equal(none.count, 0);
  assert.equal(none.ask, 0);
  assert.equal(none.note, 'Nothing');
  assert.ok(none.rows.every((r) => !r.on && /^(None|Nothing)$/.test(r.note)));

  const busy = strip.runningState({ helpers: { running: 2, paused: 1 }, jobs: { running: 1 }, background: 1 });
  assert.equal(busy.count, 5);
  assert.equal(busy.ask, 0);
  assert.equal(busy.note, '5');
  assert.equal(busy.rows[0].note, '2 working');

  const asks = strip.runningState({ jobs: { running: 1, awaiting_approval: 1 }, approvals: '3' });
  assert.equal(asks.ask, 4);
  assert.equal(asks.note, 'Needs your OK');
  assert.equal(asks.rows.find((r) => r.id === 'jobs').note, '1 waiting for you');
  assert.equal(asks.rows.find((r) => r.id === 'approvals').note, '3');
});

test('the strip has no button for what runs or for websites; both are the first rows in Tools', () => {
  assert.deepEqual(strip.PLACES.map((p) => p.label), ['Chats', 'Pieces', 'People', 'Firm', 'Tools', 'Find', 'Settings']);
  assert.deepEqual(strip.TOOLS.slice(0, 2).map((t) => t.label), ["What's running", 'My websites']);
  assert.match(read('renderer/modules/harness-ergonomics.js'), /data-place="tools"/);
});

test('a button without a word still says its name', () => {
  assert.match(read('renderer/modules/side-strip.js'), /<span class="side-tip">\$\{esc\(p\.label\)\}/);
  const tip = read('renderer/styles/strip.css').match(/\.side-tip \{[^}]*\}/)[0];
  assert.doesNotMatch(tip, /display: none|visibility: hidden/);
});

test('every page lights the button that leads to it', () => {
  const views = [...read('renderer/index.html').matchAll(/<section class="view[^"]*" id="view-([a-z]+)"/g)].map((m) => m[1]);
  assert.ok(views.length >= 12);
  for (const v of views) {
    const want = { chat: 'chats', work: 'pieces', people: 'people', firm: 'firm' }[v] || 'settings';
    assert.equal(strip.placeOf(v), want, v);
  }
  assert.equal(strip.placeOf('people'), 'people');
});

test('every tool leads to a control or a panel that exists', () => {
  const html = read('renderer/index.html');
  const panels = { split: 'split-chat', reader: 'document-reader', computers: 'peers-panel', websites: 'sites-panel', running: 'side-strip' };
  for (const t of strip.TOOLS) {
    assert.ok(Boolean(t.press) !== Boolean(t.run), t.id);
    if (t.press) assert.ok(html.includes(`id="${t.press.slice(1)}"`), `${t.id} presses ${t.press}`);
    else assert.ok(fs.existsSync(path.join(DESKTOP, `renderer/modules/${panels[t.id]}.js`)), t.id);
  }
});

test('the strip is wired into the app and the old menus are gone from the top bar', () => {
  const html = read('renderer/index.html');
  assert.match(html, /src="modules\/side-strip\.js"/);
  assert.match(html, /id="topbar-place"/);
  assert.match(read('renderer/app.js'), /SideStrip\?\.init\?\.\(studioHost\)/);
  assert.match(read('renderer/styles.css'), /@import "styles\/strip\.css"/);
  assert.doesNotMatch(read('renderer/modules/m01-pill-theme.js'), /m01-desk-(sessions|mode|panels)-pill/);
  for (const [file, name] of [['subagents-panel', 'summary:'], ['jobs-panel', 'summary()'], ['harness-ergonomics', 'activeTasks:']]) {
    assert.ok(read(`renderer/modules/${file}.js`).includes(name), `${file} must tell the strip what runs`);
  }
});

test('the line over the page shows for every workspace with its own colour, and for no other', () => {
  const css = read('renderer/styles/layout.css');
  const own = new Set([...css.matchAll(/^\[data-scope="([a-z]+)"\] \{ --scope-tint:/gm)].map((m) => m[1]));
  const shown = css.match(/\.scope-hairline:not\(([^)]*)\) \{ background: none; \}/)[1];
  assert.deepEqual(new Set([...shown.matchAll(/data-scope="([a-z]+)"/g)].map((m) => m[1])), own);
  assert.ok(own.has('accounting') && !own.has('code'));
});
