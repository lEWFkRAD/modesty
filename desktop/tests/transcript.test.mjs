import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const RENDERER = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', 'renderer');
const source = fs.readFileSync(path.join(RENDERER, 'modules/transcript.js'), 'utf8');

const ROW = 100; // every message is this tall
const VIEW = 300;

/* Just enough of a page: a column of equally tall messages in a scrolling box. */
class El {
  constructor(cls = '') {
    this.cls = cls;
    this.children = [];
    this.dataset = {};
    this.style = {};
    this.parent = null;
    this.classList = { contains: (c) => this.cls.split(' ').includes(c), add: (c) => { this.cls += ` ${c}`; } };
  }
  set className(v) { this.cls = v; }
  get isConnected() { return this.parent !== null; }
  get firstRow() { return this.children.find((e) => e.classList.contains('msg-row')) || null; }
  get nextSibling() { return this.parent?.children[this.parent.children.indexOf(this) + 1] || null; }
  get nextElementSibling() { return this.nextSibling; }
  matches(sel) { return sel.split(', ').some((s) => this.classList.contains(s.slice(1))); }
  querySelector() { return this.firstRow; }
  setAttribute() {}
  remove() {
    if (!this.parent) return;
    this.parent.children.splice(this.parent.children.indexOf(this), 1);
    this.parent = null;
  }
  insertBefore(el, before) {
    const list = el instanceof Fragment ? [...el.children] : [el];
    for (const e of list) e.remove();
    const at = before ? this.children.indexOf(before) : this.children.length;
    this.children.splice(at, 0, ...list);
    for (const e of list) e.parent = this;
  }
  appendChild(el) { this.insertBefore(el, null); }
  replaceWith(el) {
    const { parent } = this;
    parent.insertBefore(el, this);
    this.remove();
  }
  getBoundingClientRect() {
    const above = this.parent.children.slice(0, this.parent.children.indexOf(this)).filter((e) => e.classList.contains('msg-row')).length;
    const top = above * ROW - this.parent.scroller.scrollTop;
    return { top, bottom: top + ROW };
  }
}
class Fragment extends El {}

function chat(gateway) {
  const column = new El();
  const scroller = {
    scrollTop: 0,
    clientHeight: VIEW,
    style: {},
    get scrollHeight() { return column.children.filter((e) => e.classList.contains('msg-row')).length * ROW; },
    getBoundingClientRect: () => ({ top: 0 }),
    addEventListener() {},
    removeEventListener() {},
  };
  column.scroller = scroller;
  const watched = [];
  const window = {};
  vm.runInNewContext(source, {
    window,
    URLSearchParams,
    encodeURIComponent,
    requestAnimationFrame: (f) => f(),
    IntersectionObserver: class { observe(el) { watched.push(el); } unobserve() {} disconnect() {} },
    HTMLImageElement: class {},
    document: { createElement: () => new El(), createDocumentFragment: () => new Fragment() },
  });
  const asked = [];
  const view = { pinned: true };
  const tx = window.ModestyTranscript.open({
    sid: 's 1',
    column,
    scroller,
    apiFetch: async (url) => {
      const u = new URL(url, 'http://x');
      asked.push(Object.fromEntries(u.searchParams));
      const reply = await gateway(Object.fromEntries(u.searchParams), u.pathname);
      if (!reply) throw new TypeError('offline');
      return { ok: true, json: async () => reply };
    },
    drawRow: (m) => {
      if (!m.content) return null;
      const el = new El('msg-row');
      el.text = m.content;
      return { el, chars: m.content.length, prompt: m.role === 'user' ? m.content : '' };
    },
    isPinned: () => view.pinned,
  });
  const texts = () => column.children.filter((e) => e.classList.contains('msg-row')).map((e) => e.text);
  return { tx, column, scroller, asked, view, texts, watched, api: window.ModestyTranscript };
}

const msg = (id, role = 'assistant', content = `m${id}`) => ({ id, role, content });
const last = { messages: [msg(8, 'user'), msg(9)], cursor: '9.a', total: 20, older: 8, reset: true, chars: 50, last_prompt: null };

test('An open chat asks for its last page once, and after that only for what is new', async () => {
  const c = chat((q) => (q.after
    ? { messages: [msg(9, 'assistant', 'm9 with a file'), msg(11, 'user'), msg(12)], cursor: '12.b', total: 23, older: null, reset: false }
    : last));
  assert.equal(c.tx.apply(await c.tx.fetchNew()), true);
  assert.deepEqual(c.texts(), ['m8', 'm9']);
  const kept = c.column.firstRow;
  // Two rows the view drew itself while a turn ran.
  c.column.appendChild(new El('msg-row'));
  c.column.appendChild(new El('msg-row'));

  assert.equal(c.tx.apply(await c.tx.fetchNew()), true);
  assert.deepEqual(c.texts(), ['m8', 'm9 with a file', 'm11', 'm12']);
  assert.equal(c.column.firstRow, kept, 'a message that did not change is not drawn again');
  assert.deepEqual(c.asked.map((q) => [q.view, q.after]), [['chat', undefined], ['chat', '9.a']]);
  assert.equal(c.tx.total(), 23);
  // 50 for the whole session, then the change to m9 and two new messages.
  assert.equal(c.tx.chars(), 50 + ' with a file'.length + 'm11m12'.length);
  assert.equal(c.tx.lastPrompt(), 'm11');
});

test('Nothing new leaves the chat as it is, and a fresh page replaces it', async () => {
  const replies = [
    last,
    { messages: [], cursor: '9.a', total: 20, older: null, reset: false },
    { messages: [msg(9, 'assistant', 'edited')], cursor: '9.c', total: 19, older: null, reset: true, chars: 6, last_prompt: ' asked long ago ' },
  ];
  const c = chat(() => replies.shift());
  c.tx.apply(await c.tx.fetchNew());
  const live = new El('msg-row');
  c.column.appendChild(live);
  assert.equal(c.tx.apply(await c.tx.fetchNew()), false);
  assert.equal(live.isConnected, true);

  c.tx.apply(await c.tx.fetchNew());
  assert.deepEqual(c.texts(), ['edited']);
  assert.equal(c.tx.chars(), 6);
  assert.equal(c.tx.lastPrompt(), 'asked long ago', 'Retry needs the prompt from an earlier page');
});

test('Earlier messages load once, in order, without moving the reader', async () => {
  let online = false;
  const older = { messages: [msg(5), msg(6, 'user'), msg(7)], cursor: '9.a', total: 20, older: null, reset: false };
  const c = chat((q) => (q.before ? online && older : last));
  c.tx.apply(await c.tx.fetchNew());
  c.view.pinned = false;
  c.scroller.scrollTop = 40;
  const button = c.column.children[0];

  c.tx.checkTop();
  c.tx.checkTop();
  await new Promise(setImmediate);
  assert.equal(c.asked.length, 2, 'one request at a time');
  assert.match(button.textContent, /did not load/);
  c.tx.checkTop();
  assert.equal(c.asked.length, 2, 'only a click tries again');

  online = true;
  await button.onclick();
  assert.equal(c.asked[2].before, '8');
  assert.deepEqual(c.texts(), ['m5', 'm6', 'm7', 'm8', 'm9']);
  assert.equal(c.scroller.scrollTop, 40 + 3 * ROW);
  assert.equal(button.isConnected, false, 'nothing is above the first message');
  assert.equal(c.tx.chars(), 50, 'the gateway counted these already');
});

test('A gateway from before the chat view still works', async () => {
  const all = [{ role: 'system', content: 'rules' }, { role: 'user', content: 'q' }, { role: 'tool', content: 'output' }, { role: 'assistant', content: 'a' }];
  const c = chat(() => all);
  c.tx.apply(await c.tx.fetchNew());
  all.push({ role: 'user', content: 'q2' });
  c.tx.apply(await c.tx.fetchNew());
  assert.deepEqual(c.texts(), ['q', 'a', 'q2']);
  assert.equal(c.asked[1].after, undefined, 'without a cursor there is only the whole transcript');
  assert.equal(c.tx.total(), 5);
  assert.equal(c.tx.chars(), 'qaq2'.length);
});

test('A lost connection reads as no answer, not as an empty chat', async () => {
  const c = chat(() => null);
  assert.equal(await c.tx.fetchNew(), null);
});

test('Stored pictures are fetched with the gateway token when they come near the screen', async () => {
  const c = chat(() => last);
  assert.equal(c.api.isPicturePath('/api/sessions/s%201/messages/4/images/0?v=ab'), true);
  for (const url of ['data:image/png;base64,AA', 'https://x/api/sessions/s/messages/4/images/0', '/api/file?path=x']) {
    assert.equal(c.api.isPicturePath(url), false, url);
  }
  const box = c.tx.picture('/api/sessions/s%201/messages/4/images/0', 'image-1', () => new El());
  assert.deepEqual(c.watched, [box]);
  assert.equal(c.asked.length, 0, 'not before it is needed');
  const app = fs.readFileSync(path.join(RENDERER, 'app.js'), 'utf8');
  assert.match(app, /isPicturePath\(url\)\) return image\(url\);\s+return \{ node: tx\.picture\(/);
});
