import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const MODULES = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../renderer/modules');

function element() {
  const classes = new Set();
  return {
    innerHTML: '',
    title: '',
    dataset: {},
    classList: {
      add: (c) => classes.add(c),
      remove: (c) => classes.delete(c),
      toggle: (c, on) => (on ? classes.add(c) : classes.delete(c)),
    },
    addEventListener() {},
  };
}

/** The real panel on a stub page. `respond(url)` plays the gateway. */
async function mountPanel(respond) {
  const dock = element();
  const pill = element();
  const urls = [];
  const events = {};
  const page = { sid: 's1' };
  const document = {
    hidden: false,
    getElementById: (id) => ({ 'subagents-dock': dock, 'subagents-pill-btn': pill })[id] || null,
    querySelectorAll: () => [],
    addEventListener() {},
  };
  const context = vm.createContext({
    window: {}, document, console, TextDecoder, AbortController,
    setTimeout: () => 0, clearTimeout() {}, setInterval: () => 0, clearInterval() {},
  });
  context.window.document = document;
  context.window.addEventListener = () => {};
  for (const file of ['utils.js', 'panel-shell.js', 'subagents-panel.js']) {
    vm.runInContext(fs.readFileSync(path.join(MODULES, file), 'utf8'), context);
  }
  const panel = context.window.StudioModules.SubagentsPanel.init({
    getSessionId: () => page.sid,
    on: (name, fn) => { events[name] = fn; },
    apiFetch: async (url) => {
      urls.push(url);
      const body = respond(new URL(url, 'http://gateway'));
      return { ok: Boolean(body), json: async () => structuredClone(body) };
    },
  });
  await panel.refresh(true);
  return { panel, dock, pill, urls, events, page };
}

const run = (id, extra) => ({
  id, parent_session_id: 's1', role: `role-${id}`, status: 'done', step: 2, max_steps: 8,
  elapsed_ms: 5000, prompt_preview: `task ${id}`, last_activity: 'completed', ...extra,
});
const summary = { total: 2, running: 1, paused: 0, done: 1, error: 0, max_concurrent: 4 };
const full = (rows) => ({ ok: true, summary, delta: { elapsed: {}, rows } });
const knownOf = (url) => new URL(url, 'http://gateway').searchParams.get('known');

test('subagent poll sends the versions it holds and draws the same rail from changes only', async () => {
  let reply = full([{ v: 'a1', info: run('a', { status: 'running' }) }, { v: 'b1', info: run('b') }]);
  const { panel, dock, pill, urls } = await mountPanel(() => reply);
  assert.equal(knownOf(urls[0]), '', 'the first poll holds nothing');
  assert.match(dock.innerHTML, /role-a[\s\S]*role-b/);
  assert.match(pill.innerHTML, /1\/4 agents/);
  const drawn = dock.innerHTML;

  // Local edits from live events never leak into what an unchanged poll restores.
  panel.handleSubagentProgress({ id: 'a', step: 7, activity: 'local only' });
  assert.notEqual(dock.innerHTML, drawn);
  reply = { ok: true, summary, delta: { elapsed: { a: 5000 } } };
  urls.length = 0;
  await panel.refresh(true);
  assert.deepEqual(urls.map(knownOf), ['a1,b1', 'a1,b1']);
  assert.equal(dock.innerHTML, drawn);

  // The clock of an active run moves without its row being sent.
  reply = { ok: true, summary, delta: { elapsed: { a: 65000 } } };
  await panel.refresh(true);
  assert.notEqual(dock.innerHTML, drawn);
  assert.match(dock.innerHTML, /role-a[\s\S]*role-b/);

  // One changed row, one kept row, new order.
  reply = full([1, { v: 'a2', info: run('a', { last_activity: 'finished now' }) }]);
  urls.length = 0;
  await panel.refresh(true);
  assert.match(dock.innerHTML, /role-b[\s\S]*role-a[\s\S]*/);
  assert.match(dock.innerHTML, /finished now/);
  await panel.refresh(true);
  assert.equal(knownOf(urls.at(-1)), 'b1,a2');
});

test('subagent poll keeps its rows through a failed poll and drops them on a session switch', async () => {
  let reply = full([{ v: 'a1', info: run('a') }]);
  const { panel, dock, urls, events, page } = await mountPanel(() => reply);
  const drawn = dock.innerHTML;
  reply = null;
  await panel.refresh(true);
  assert.equal(dock.innerHTML, drawn);
  reply = { ok: true, summary, delta: { elapsed: {} } };
  await panel.refresh(true);
  assert.equal(knownOf(urls.at(-1)), 'a1');
  assert.equal(dock.innerHTML, drawn);

  page.sid = 's2';
  urls.length = 0;
  events['session:changed']();
  assert.equal(knownOf(urls.find((u) => u.includes('session_id=s2'))), '');
  assert.equal(dock.innerHTML, '');
});

test('subagent poll still works against a gateway that only sends whole lists', async () => {
  const { panel, dock, urls } = await mountPanel(() => ({ ok: true, summary, subagents: [run('a')] }));
  assert.match(dock.innerHTML, /role-a/);
  await panel.refresh(true);
  assert.equal(knownOf(urls.at(-1)), '');
  assert.match(dock.innerHTML, /role-a/);
});
