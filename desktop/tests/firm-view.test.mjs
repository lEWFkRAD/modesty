import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

// Values made inside the vm context have their own Array prototype.
const plain = (v) => JSON.parse(JSON.stringify(v));

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

function load() {
  const ctx = {};
  ctx.globalThis = ctx;
  vm.createContext(ctx);
  vm.runInContext(fs.readFileSync(path.join(DESKTOP, 'renderer/modules/firm-view.js'), 'utf8'), ctx);
  return ctx.StudioModules.FirmView;
}

const ME = '@jeff:firm';
const JORDAN_M = { id: '@modesty-jordan:firm', name: "Jordan's Modesty" };

test('what I asked a Modesty is followed through its replies', () => {
  const F = load();
  const messages = [
    { id: '1', from: ME, text: 'print it', ts: 1, mentions: [JORDAN_M] },
    { id: '2', from: JORDAN_M.id, text: 'Passed to Jordan. It starts when they confirm.', ts: 2, reply_to: '1', mentions: [] },
    { id: '3', from: ME, text: 'scan it', ts: 3, mentions: [JORDAN_M] },
    { id: '4', from: JORDAN_M.id, text: 'Passed to Jordan. It starts when they confirm.', ts: 4, reply_to: '3', mentions: [] },
    { id: '5', from: JORDAN_M.id, text: 'Scanned, two pages.', ts: 5, reply_to: '3', mentions: [] },
    { id: '6', from: ME, text: 'hello all', ts: 6, mentions: [] },
    { id: '7', from: '@robin:firm', text: 'print', ts: 7, mentions: [JORDAN_M] },
    { id: '8', from: ME, text: 'file it', ts: 8, mentions: [JORDAN_M] },
    { id: '9', from: JORDAN_M.id, text: 'Not now.', ts: 9, reply_to: '8', mentions: [] },
    { id: '10', from: ME, text: 'one more', ts: 10, mentions: [JORDAN_M] },
  ];
  const asked = F.askedByMe(messages, ME);
  assert.deepEqual(plain(asked.map((a) => [a.id, a.state])), [['10', 'sent'], ['8', 'declined'], ['3', 'done'], ['1', 'waiting']]);
  assert.equal(asked[2].note, 'Scanned, two pages.');
  assert.equal(F.stateLabel(asked[3]), 'Waiting for Jordan to confirm');
});

test('a room is unread only for newer messages from someone else', () => {
  const F = load();
  const rooms = [
    { id: 'a', last: { from: '@robin:firm', ts: 10 } },
    { id: 'b', last: { from: ME, ts: 10 } },
    { id: 'c', last: { from: '@robin:firm', ts: 10 } },
    { id: 'd', last: null },
  ];
  assert.deepEqual(plain(F.unreadRoomIds(rooms, { c: 10 }, ME)), ['a']);
});

test('messages can go to other Modestys and people, never to myself or my own Modesty', () => {
  const F = load();
  const people = [
    { id: ME, name: 'Jeff', agent: false, me: true },
    { id: '@modesty-jeff:firm', name: "Jeff's Modesty", agent: true },
    { id: '@robin:firm', name: 'Robin', agent: false },
    JORDAN_M && { ...JORDAN_M, agent: true },
  ];
  const list = F.addressees(people, { id: ME, agent_id: '@modesty-jeff:firm' });
  assert.deepEqual(plain(list.map((p) => p.name)), ["Jordan's Modesty", 'Robin']);
});

test('small labels', () => {
  const F = load();
  assert.equal(F.initial(' robin'), 'S');
  assert.equal(F.initial(''), '?');
  assert.equal(F.ageLabel(5), 'just now');
  assert.equal(F.ageLabel(600), '10 min');
  assert.equal(F.ageLabel(7300), '2 h');
  assert.equal(F.clock(0), '');
});

test('threads leave the main line and are counted on their first message', () => {
  const F = load();
  const messages = [
    { id: '1', text: 'a' }, { id: '2', text: 'b', thread: '1' }, { id: '3', text: 'c' },
    { id: '4', text: 'd', thread: '1' }, { id: '5', text: 'e', thread: 'gone' },
  ];
  assert.deepEqual(plain(F.mainLine(messages).map((m) => [m.id, m.replies])), [['1', 2], ['3', 0], ['5', 0]]);
  assert.deepEqual(plain(F.threadLine(messages, '1').map((m) => m.id)), ['1', '2', '4']);
});

test('a request that waits for an OK is not shown as done, and an answer of files is', () => {
  const F = load();
  const ask = { id: '1', from: ME, text: 'send it', ts: 1, mentions: [JORDAN_M] };
  const ok = { id: '2', from: JORDAN_M.id, text: 'Looking.\n\nWaiting for an OK (Medium): Exec: dir', ts: 2, reply_to: '1' };
  assert.equal(F.askedByMe([ask, ok], ME)[0].state, 'approval');
  const file = { id: '3', from: JORDAN_M.id, text: '', files: [{ name: 'a.pdf' }], ts: 3, reply_to: '1' };
  const done = F.askedByMe([ask, ok, file], ME)[0];
  assert.equal(done.state, 'done');
  assert.equal(done.note, 'a.pdf');
});

test('direct messages are found by the other person, and sizes read well', () => {
  const F = load();
  const rooms = [{ id: 'a', dm: null }, { id: 'b', dm: { id: '@robin:firm' } }];
  assert.equal(F.dmFor(rooms, '@robin:firm').id, 'b');
  assert.equal(F.dmFor(rooms, '@casey:firm'), null);
  assert.equal(F.sizeLabel(500), '500 B');
  assert.equal(F.sizeLabel(20480), '20 KB');
  assert.equal(F.sizeLabel(3 * 1048576), '3.0 MB');
  assert.equal(new Set(F.EMOJI).size, F.EMOJI.length);
});

test('the codes for answering an OK by hand are not shown in the room', () => {
  const F = load();
  const whole = 'Writing it.\n\nWaiting for an OK (Medium): Write file C:\\a.txt\nConfirm on the desk card, or reply `!approve 1` or `!deny 1`';
  assert.deepEqual(plain(F.splitApproval(whole)), { text: 'Writing it.', step: 'Write file C:\\a.txt' });
  assert.equal(F.splitApproval(whole.slice(13)).text, '');
  assert.deepEqual(plain(F.splitApproval('Just words')), { text: 'Just words', step: '' });
});
