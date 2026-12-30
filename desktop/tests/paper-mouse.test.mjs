// The paper mouse on the message box: what he does and that his core runs without WebAssembly.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

const DESKTOP = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const read = (p) => readFileSync(join(DESKTOP, p), 'utf8');
const { modeOf, endOf, rateOf, timesOf, MODE } = createRequire(import.meta.url)('../renderer/modules/paper-mouse.js');

const source = read('renderer/assets/mouse/mouse-core.js');
const page = { window: {} };
vm.runInNewContext(source, page);
const core = page.window.ModestyMouseCore();
const tool = (name) => {
  const raw = new TextEncoder().encode(name);
  const at = core.text(raw.length);
  new Uint8Array(core.memory.buffer, at, raw.length).set(raw);
  return core.tool_mode();
};
const words = (what) => { const at = core.data(what); return new TextDecoder().decode(new Uint8Array(core.memory.buffer, at, core.size(what))).split('\0'); };
const numbers = (what) => { const at = core.data(what); return new Float32Array(core.memory.buffer, at, core.size(what) / 4); };

test('he shows what the turn is doing', () => {
  assert.equal(modeOf(null, tool), MODE.idle);
  assert.equal(modeOf({ phase: 'thinking' }, tool), MODE.thinking);
  assert.equal(modeOf({ phase: 'writing' }, tool), MODE.writing);
  assert.equal(modeOf({ phase: 'waiting_user' }, tool), MODE.alert);
  assert.equal(modeOf({ phase: 'running_tool', toolName: 'web_search' }, tool), MODE.searching);
  assert.equal(modeOf({ phase: 'running_tool', toolName: 'read_file' }, tool), MODE.reading);
  assert.equal(modeOf({ phase: 'running_tool', toolName: '' }, () => 0), MODE.building);
  assert.equal(modeOf({ phase: 'done', isTerminal: true }, tool), MODE.idle);
});

test('only a longer job is celebrated, and stopping one is no accident', () => {
  assert.equal(endOf({ phase: 'done', isTerminal: true, elapsedMs: 3000, toolExecCount: 0 }), null);
  assert.equal(endOf({ phase: 'done', isTerminal: true, elapsedMs: 25000, toolExecCount: 0 }), 'party');
  assert.equal(endOf({ phase: 'done', isTerminal: true, elapsedMs: 3000, toolExecCount: 4 }), 'party');
  assert.equal(endOf({ phase: 'stopped', isTerminal: true, stopReason: 'error' }), 'crumple');
  assert.equal(endOf({ phase: 'stopped', isTerminal: true, stopReason: 'user' }), null);
  assert.equal(endOf({ phase: 'thinking' }), null);
});

test('he costs nothing when nobody sees him and little when he rests', () => {
  assert.equal(rateOf({ hidden: true, moving: true, focused: true }), 0);
  assert.equal(rateOf({ moving: true, focused: true }), 60);
  assert.ok(rateOf({ moving: false, focused: true }) <= 20);
  assert.ok(rateOf({ moving: false, focused: false }) <= 8);
  assert.ok(rateOf({ moving: false, focused: true, away: true }) <= 4);
  assert.ok(rateOf({ still: true, moving: false, focused: true }) <= 2);
});

test('a slow computer draws less of him, and less often', () => {
  assert.ok(timesOf(200, false) > timesOf(1200, false), 'small he is drawn larger and scaled down');
  assert.equal(timesOf(200, true), 1);
  assert.ok(rateOf({ moving: true, focused: true, plain: true }) < 60);
  assert.ok(rateOf({ moving: false, focused: true, plain: true }) < rateOf({ moving: false, focused: true }));
  assert.equal(rateOf({ hidden: true, moving: true, plain: true }), 0);
});

test('his core is plain JavaScript and every trick draws', () => {
  assert.doesNotMatch(source, /WebAssembly\.(instantiate|compile|Module)|\beval\(|new Function/);
  assert.doesNotMatch(source, /\/home\/|\/Users\//, 'no path of the computer it was made on');
  const names = words(6);
  assert.equal(names.length, 25);
  assert.equal(words(5).length, 7);
  let t = 0;
  for (let i = 13; i < names.length; i++) {
    core.trick(i, t);
    let hidden = 0;
    for (let n = 0; n < 660; n++) {
      t += 1 / 60;
      core.step(t, 1 / 60, 0, 0.3, -0.2, 0, 12, 0);
      const now = numbers(0);
      if (now[6]) hidden++;
      if (n % 60 === 0) assert.ok(now.every(Number.isFinite) && numbers(1).every(Number.isFinite), names[i]);
    }
    assert.ok(hidden > 60 || names[i] === 'Split up', `${names[i]} did not happen`);
    assert.equal(numbers(0)[6], 0, `${names[i]} did not end with the mouse`);
  }
});

test('one helper stands there for every subagent', () => {
  let t = 500;
  for (const want of [3, 1, 6, 0]) {
    for (let n = 0; n < 400; n++) { t += 1 / 60; core.step(t, 1 / 60, want ? 7 : 0, 0, 0, want, 12, 0); }
    assert.equal(numbers(0)[5], want);
  }
});

test('the page loads him late and the companion starts from Settings', () => {
  const html = read('renderer/index.html');
  assert.match(html, /modules\/paper-mouse\.js/);
  assert.doesNotMatch(html, /mouse-core\.js/, 'the core is loaded once the app stands');
  assert.match(html, /id="set-paper-mouse"/);
  assert.match(read('renderer/app.js'), /studioEmit\('turn:live', view\)/);
});
