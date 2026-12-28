import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import fs from 'node:fs';

const require = createRequire(import.meta.url);
const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
require(path.join(DESKTOP, 'renderer/modules/output-mode.js'));
const core = require(path.join(DESKTOP, 'renderer/modules/people-core.js'));
const read = (rel) => fs.readFileSync(path.join(DESKTOP, rel), 'utf8');
const modules = ['icons', 'core', 'board', 'parts', 'sheets', 'cards', 'work', 'panel'];

const NOW = new Date(2026, 11, 28, 15, 0, 0).getTime();
const ago = (minutes) => Math.floor(NOW / 1000) - minutes * 60;
const choices = [
  { text: '@Modesty', name: 'Modesty', kind: 'mine' }, { text: '@Sam', name: 'Sam Lee', kind: 'person' }, { text: '@Zoë', name: 'Zoë', kind: 'guest' },
  { text: '@Everyone', name: 'Everyone', kind: 'everyone' }, { text: "@Sam's Modesty", name: "Sam's Modesty", kind: 'modesty' },
];
const offered = (text, cursor) => core.tagOffers(core.tagStart(text, cursor), choices).map((c) => c.text);

test('the list opens behind an @ and follows what is written', () => {
  assert.equal(offered('@').length, 5);
  assert.deepEqual(offered('ask @sa'), ['@Sam', "@Sam's Modesty"]);
  assert.deepEqual(offered('ask @lee'), ['@Sam'], 'any word of a name');
  assert.deepEqual(offered('@zoe'), ['@Zoë'], 'without the accent');
  assert.deepEqual(offered('@sam\u2019s'), ["@Sam's Modesty"], 'with a curly apostrophe');
  assert.deepEqual(offered('@Sam '), [], 'the whole name is there');
  assert.deepEqual(offered('jo@sam'), [], 'an address is not a tag');
  assert.deepEqual(offered('@Sam'.concat('\nhello')), []);
  assert.deepEqual(offered('@sa and more', 3), ['@Sam', "@Sam's Modesty"], 'the cursor counts, not the end');
});

test('a tagged name is marked once, the longer one first', () => {
  const tags = [{ text: '@Sam', you: true }, { text: "@Sam's Modesty", you: false }];
  const parts = core.wordParts("@Sam's Modesty, tell @Sam and @Samuel: https://a.example/x?q=@Sam.", tags);
  assert.deepEqual(parts.filter((p) => p.tag).map((p) => p.text), ["@Sam's Modesty", '@Sam']);
  assert.deepEqual(parts.filter((p) => p.url).map((p) => p.url), ['https://a.example/x?q=@Sam']);
  assert.equal(parts.map((p) => p.text).join(''), "@Sam's Modesty, tell @Sam and @Samuel: https://a.example/x?q=@Sam.", 'nothing is lost');
});

test('only pages open with a click', () => {
  assert.deepEqual(core.linkPlaces('see www.example.com/a_(b), or javascript:alert(1) or file:///etc').map((l) => l.url), ['https://www.example.com/a_(b)']);
});

test('a gap is asked for, and filled in', () => {
  assert.deepEqual(core.gapsOf('They come on [day] at [time].'), ['day', 'time']);
  assert.equal(core.filled('They come on [day] at [time].', ['Friday', '']), 'They come on Friday at [time].');
  assert.deepEqual(core.gapsOf('An empty [] and one that never ends [day'), []);
});

test('a team stands where its newest project puts it, with its projects behind it', () => {
  const list = [
    { type: 'person', id: 'sam', at: 50 }, { type: 'project', id: 'house', room: true, at: 10 },
    { type: 'project', id: 'garden', team: 'house', at: 20 }, { type: 'project', id: 'kitchen', team: 'house', at: 90 },
    { type: 'project', id: 'lost', team: 'gone', at: 60 },
  ];
  assert.deepEqual(core.arrangeRows(list).map((r) => (r.isInside ? '  ' : '') + r.entry.id), ['house', '  kitchen', '  garden', 'lost', 'sam']);
});

test('news: a number, an @ when it was meant for you, and what waits for a yes', () => {
  assert.equal(core.badgeOf({ unread: 0 }), '');
  assert.equal(core.badgeOf({ unread: 3, tagged: true }), '@ 3');
  assert.equal(core.badgeOf({ unread: 240 }), '99+');
  assert.equal(core.newsCount({ list: [{ unread: 2 }, { unread: 0 }], cards: [{ type: 'knock' }, { type: 'message' }, { type: 'something-new' }] }), 2);
  assert.deepEqual(core.knownCards({ cards: [{ type: 'something-new' }, { type: 'draft' }] }), [{ type: 'draft' }]);
});

const project = (over) => ({
  title: 'Kitchen', room: false, state: 'active', mine: true, host_name: 'You', projects: [], sending: [], drafts: [], talk: [],
  people: [{ id: 'me', name: 'Jo', you: true, joined: true }, { id: 'sam', name: 'Sam', joined: true }, { id: 'ben', name: 'Ben', joined: true, guest: true }], ...over,
});
const said = (id, by, minutes, text, over = {}) => ({ id, type: 'message', by, by_name: by === 'me' ? 'You' : 'Sam', mine: by === 'me', at: ago(minutes), text, ...over });

test('a conversation: times, who starts talking, and what was sent last', () => {
  const lines = core.projectLines(project({
    talk: [
      { id: 'j1', type: 'joined', by: 'me', by_name: 'You', at: ago(300) }, { id: 'j2', type: 'joined', by: 'sam', by_name: 'Sam', at: ago(300) },
      said('a', 'sam', 20, 'Hi'), said('b', 'sam', 19, 'Anybody?'), said('c', 'me', 5, 'Yes'),
      said('d', 'me', 4, 'Three things', { by_modesty: true }), said('e', 'ben', 3, 'Me too', { by_name: 'Ben' }), { id: 'x', type: 'something-new', at: ago(2) },
    ],
  }), NOW);
  assert.deepEqual(lines.map((l) => l.kind), ['time', 'joined', 'time', 'said', 'said', 'said', 'said', 'said']);
  assert.deepEqual(lines[1].names, ['You', 'Sam']);
  assert.deepEqual(lines.slice(3).map((l) => [l.isFirst, l.isLast]), [[true, false], [false, true], [true, true], [true, true], [true, true]]);
  assert.equal(lines[5].status, 'Sent');
  assert.deepEqual([lines[6].name, lines[6].mine, lines[6].modesty], ['Modesty', false, true], 'my Modesty is not me');
  assert.equal(lines[7].name, 'Ben, guest');
});

test('a new name is one quiet line, in the words of the computer', () => {
  const lines = core.projectLines(project({ talk: [{ id: 'n', type: 'named', by: 'sam', by_name: 'Samuel', at: ago(5), text: 'Sam is now called Samuel' }, { id: 'o', type: 'named', by: 'sam', at: ago(4) }] }), NOW);
  assert.deepEqual(lines.slice(1).map((l) => [l.kind, l.text]), [['note', 'Sam is now called Samuel']]);
});

test('what is on its way stands at the end, and nothing else says "Sent"', () => {
  const lines = core.projectLines(project({ talk: [said('a', 'me', 5, 'Yes')], sending: [{ id: 's', type: 'piece', text: 'green_tiles.png' }] }), NOW);
  assert.deepEqual(lines.filter((l) => l.kind === 'said').map((l) => [l.text, l.status]), [['Yes', ''], ['Green tiles', 'Sending']]);
});

test('who is in it', () => {
  assert.equal(core.whoIsIn(project()), 'You, Sam and Ben');
  assert.equal(core.whoIsIn(project({ room: true })), 'Team, 3 people');
  assert.equal(core.whoIsIn(project({ people: [{ you: true, joined: true, name: 'Jo' }] })), 'Only you so far');
  assert.equal(core.lineAbout(project({ room: true }), { you: true, joined: true, name: 'Jo' }), 'Started the team');
  assert.equal(core.lineAbout(project({ room: true }), { you: true, joined: true, name: 'Jo' }, true), 'Others see you as Jo');
  assert.equal(core.lineAbout(project(), { joined: true, name: 'Sam' }, true), core.lineAbout(project(), { joined: true, name: 'Sam' }));
  assert.equal(core.lineAbout(project(), { joined: true, guest: true, name: 'Ben' }), 'Guest, came with the link');
});

test('a link is found in the words around it', () => {
  const team = core.findLink('Come in to \u201CChoir\u201D: https://relay.example/join/choir-Ab12#abcdefghijklmnopqrstu.Sm8 see you');
  assert.deepEqual([team.raw, team.isSealed], ['https://relay.example/join/choir-Ab12#abcdefghijklmnopqrstu.Sm8', true]);
  assert.equal(core.shortLink(team.raw), 'relay.example/join/choir-Ab12', 'the key is not shown');
  const person = core.findLink('Hi!\n\nmodesty://peer?v=1&name=Sam%20Lee&project=Kitchen&team=1');
  assert.deepEqual([person.name, person.project, person.isTeam, person.isSealed], ['Sam Lee', 'Kitchen', true, false]);
  assert.equal(core.findLink('hello there'), null);
});

test('times read the way a person says them', () => {
  assert.equal(core.shortTime(ago(0), NOW), 'now');
  assert.equal(core.shortTime(ago(12), NOW), '12 min');
  assert.equal(core.listTime(ago(24 * 60), NOW), 'Yesterday');
  assert.match(core.lineTime(ago(30), NOW), /^Today /);
});

test('the page loads every part, in an order that works, and People before the app starts', () => {
  const html = read('renderer/index.html');
  const at = modules.map((n) => html.indexOf(`<script src="modules/people-${n}.js">`));
  assert.ok(at.every((n) => n > 0));
  assert.deepEqual([...at].sort((a, b) => a - b), at);
  assert.ok(at.at(-1) < html.indexOf('src="app.js"'));
  assert.match(html, /<section class="view" id="view-people"/);
  assert.match(read('renderer/app.js'), /StudioModules\?\.People\?\.init\?\.\(studioHost\)/);
});

test('what others write is never read as HTML', () => {
  for (const n of modules.filter((m) => m !== 'icons')) assert.doesNotMatch(read(`renderer/modules/people-${n}.js`), /innerHTML|insertAdjacentHTML|outerHTML\s*=/, n);
  assert.match(read('renderer/modules/people-parts.js'), /sandbox: 'allow-scripts'/);
});

test('no plain gradient over the dark looks', () => {
  assert.doesNotMatch(read('renderer/styles/people.css'), /gradient\(/);
});

test('a file for one person stands in the chat with them', () => {
  const piece = { id: 'b1', name: 'offer_for_the_tiles.pdf', mime: 'application/pdf', size: 1200, path: '/data/uploads/projects/x/offer.pdf', by: 'Sam', at: 20 };
  const talk = { id: 'sam', name: 'Sam', messages: [
    { id: 'm1', mine: false, text: 'Here it is', at: 10 },
    { id: 'f1', mine: false, text: '', at: 20, piece },
    { id: 'f2', mine: true, text: '', at: 30, piece: { ...piece, id: 'b2', name: 'window.png', mime: 'image/png', by: 'You' } },
  ] };
  const said = core.personLines(talk, [], 40_000).filter((l) => l.kind === 'said');
  assert.deepEqual(said.map((l) => [l.text, l.piece?.id || null, l.status]), [['Here it is', null, ''], ['Offer for the tiles', 'b1', ''], ['Window', 'b2', 'Sent']]);
});

test('the work of Modesty in plain words, for the list and for each step', () => {
  const row = (state, over = {}) => core.lineOf({ type: 'project', state: 'active', line: 'Sam: hello', unread: 0, at: 50, work: { state, done: 2, all: 5, at: 90 }, ...over });
  assert.equal(row('working'), 'Working, 2 of 5 done');
  assert.equal(row('needs_you'), 'Needs you');
  assert.equal(row('finished'), 'Done');
  assert.equal(row('finished', { at: 91 }), 'Sam: hello', 'what was said after it is the news');
  assert.equal(row('working', { unread: 1 }), 'Sam: hello', 'a new message comes first');
  const steps = [{ title: 'Find the prices', state: 'working', needs: [] }, { title: 'Pick a colour', state: 'done', needs: [] }];
  const line = (step) => core.stepLine({ needs: [], ...step }, steps);
  assert.equal(line({ state: 'waiting', needs: ['Find the prices', 'Pick a colour'] }), 'After \u201CFind the prices\u201D');
  assert.equal(line({ state: 'waiting', needs: ['Pick a colour'] }), '');
  assert.equal(line({ state: 'working', doing: null }), 'A helper works on it');
  assert.equal(line({ state: 'working', doing: { tool: 'read_file', what: '/home/jo/shop-modesty/shop-1/prices.txt' } }), 'Reading prices.txt');
  assert.equal(line({ state: 'done', result: '\n Wrote `page.txt`.\nIt has all prices.' }), 'Wrote page.txt.');
  assert.equal(core.newsCount({ list: [], cards: [{ type: 'work', state: 'needs_you' }, { type: 'work', state: 'finished' }] }), 1);
});
