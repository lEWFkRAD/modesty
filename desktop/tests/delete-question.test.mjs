import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const RENDERER = path.join(path.dirname(fileURLToPath(import.meta.url)), '../renderer');
const source = fs.readFileSync(path.join(RENDERER, 'modules/sse-transport.js'), 'utf8');

class El {
  constructor(tag = 'div') { Object.assign(this, { tag, children: [], dataset: {}, className: '', textContent: '' }); }
  append(...kids) { this.children.push(...kids); }
  remove() { this.removed = true; }
  texts() { return [this.textContent, ...this.children.flatMap((c) => c.texts())].filter(Boolean); }
}

function load() {
  const window = {};
  vm.runInNewContext(source, { window, document: { createElement: (tag) => new El(tag) } });
  return window.StudioModules.SseTransport;
}

const question = {
  summary: 'Delete 2 folders, 12 GB?',
  request: { kind: 'exec_command', command: 'rm -rf a b' },
  delete: {
    title: 'Delete 2 folders, 12 GB?',
    items: [{ name: '~/a', detail: '12 GB' }, { name: '~/<b>', detail: 'not there now' }],
  },
};

test('A delete question lists every folder with its size and folds the command away', () => {
  const body = load().deleteCardBody(question);
  assert.deepEqual(body.texts(), ['~/a', '12 GB', '~/<b>', 'not there now', 'Show the command', 'rm -rf a b']);
  assert.equal(body.children[1].tag, 'details');
});

test('The same question again replaces the open one, and leaves answered and other cards', () => {
  const { dropOlderQuestion } = load();
  const cards = [new El(), new El(), new El()];
  const chat = { querySelectorAll: () => cards };
  const none = { querySelectorAll: () => [] };
  dropOlderQuestion(none, cards[0], question);
  dropOlderQuestion(none, cards[1], question);
  cards[1].dataset.dismissed = '1';
  dropOlderQuestion(none, cards[2], { delete: { items: [{ name: '~/a' }] } });
  // The size has changed since, but it asks about the same folders.
  const items = question.delete.items.map((i) => ({ ...i, detail: '13 GB' }));
  dropOlderQuestion(chat, new El(), { delete: { items } });
  assert.deepEqual(cards.map((c) => !!c.removed), [true, false, false]);
  dropOlderQuestion(chat, new El(), { summary: 'Write a file' });
  assert.equal(cards[2].removed, undefined, 'an ordinary approval replaces nothing');
});

test('The chat shows Delete and Keep, and no button to stop asking', () => {
  const app = fs.readFileSync(path.join(RENDERER, 'app.js'), 'utf8');
  const card = app.slice(app.indexOf('\nfunction makeApprovalCard('), app.indexOf('\nlet lastSentAt'));
  assert.match(card, /ok\.textContent = 'Delete'/);
  assert.match(card, /no\.textContent = 'Keep'/);
  assert.match(card, /if \(!ap\.delete\) actions\.appendChild\(okAuto\)/);
});
