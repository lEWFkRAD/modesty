import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const RENDERER = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', 'renderer');
const source = fs.readFileSync(path.join(RENDERER, 'modules/added-messages.js'), 'utf8');
const app = fs.readFileSync(path.join(RENDERER, 'app.js'), 'utf8');

function load() {
  const window = {};
  vm.runInNewContext(source, { window, Map, String, Boolean, JSON, encodeURIComponent });
  return window.StudioModules.AddedMessages;
}

function row() {
  const cls = new Set();
  return {
    cls,
    gone: false,
    classList: { add: (c) => cls.add(c), remove: (c) => cls.delete(c) },
    removeAttribute() { this.title = ''; },
    remove() { this.gone = true; },
  };
}

test('A message stays marked until the turn has read it, and each is read once', () => {
  const added = load();
  const [first, second, other] = [row(), row(), row()];
  added.show('a', 'which day is it?', first);
  added.show('a', 'and look at this', second);
  added.show('b', 'which day is it?', other);
  assert.ok(first.cls.has('unread'));

  assert.equal(added.read('a', 'from the phone'), null, 'a message of another device has no row here');
  assert.equal(added.read('a', 'and look at this\n\n[Attached file: list.txt]'), second);
  assert.ok(!second.cls.has('unread'));
  assert.equal(added.read('a', 'which day is it?'), first);
  assert.equal(added.read('a', 'which day is it?'), null);
  assert.equal(added.rows('a').length, 0);
  assert.equal(added.rows('b').length, 1);
});

test('What a turn did not read leaves the screen when the turn is over', () => {
  const added = load();
  const [kept, taken] = [row(), row()];
  added.show('a', 'one', kept);
  added.show('a', 'two', taken);
  assert.equal(added.withdraw('a', taken), true);
  assert.equal(added.withdraw('a', taken), false, 'it is gone already');
  added.forget('a');
  assert.ok(kept.gone && taken.gone);
  assert.equal(added.rows('a').length, 0);
});

test('The gateway says where a message went', async () => {
  const added = load();
  const reply = (status, body) => async (url, init) => {
    assert.equal(url, '/api/sessions/s%201/add');
    assert.equal(JSON.parse(init.body).message, 'hi');
    return { ok: status < 300, status, json: async () => body };
  };
  const send = (fetcher) => added.send(fetcher, 's 1', { message: 'hi' });
  assert.equal((await send(reply(200, { joined: 'turn' }))).went, 'turn');
  assert.equal((await send(reply(200, { joined: 'answer' }))).went, 'answer');
  assert.equal((await send(reply(409, { error: 'No turn is running in this chat.' }))).went, 'none');
  const command = await send(reply(422, { error: 'Commands run between turns.' }));
  assert.equal(command.went, 'failed');
  assert.equal(command.error, 'Commands run between turns.');
  assert.match((await send(reply(404, null))).error, /older/);
  assert.equal((await send(async () => { throw new Error('offline'); })).error, 'offline');
});

test('Sending while Modesty works never stops the work', () => {
  const send = app.slice(app.indexOf('async function send() {'), app.indexOf("await apiStreamFetch('/api/chat'"));
  assert.ok(send.length > 0);
  assert.doesNotMatch(send, /stopSessionStream/);
  assert.match(app, /const stops = busy && composerIsEmpty\(\);/);
});
