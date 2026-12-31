import test from 'node:test';
import assert from 'node:assert/strict';
import path from 'node:path';
import zlib from 'node:zlib';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const { fromText, fromHermes, fromJson, fromFile } = createRequire(import.meta.url)(path.join(DESKTOP, 'renderer/modules/memory-import.js'));

// A zip as the services make it. `big` writes the sizes the way files over 4 GB need it.
function zip(files, { big = false } = {}) {
  const parts = [];
  const dir = [];
  let at = 0;
  for (const [name, text, store] of files) {
    const n = Buffer.from(name);
    const raw = Buffer.from(text);
    const data = store ? raw : zlib.deflateRawSync(raw);
    const head = Buffer.alloc(30);
    head.writeUInt32LE(0x04034b50, 0);
    head.writeUInt16LE(store ? 0 : 8, 8);
    head.writeUInt16LE(n.length, 26);
    head.writeUInt16LE(3, 28); // extra bytes here that the list at the end does not have
    parts.push(head, n, Buffer.from('abc'), data);
    const c = Buffer.alloc(46);
    c.writeUInt32LE(0x02014b50, 0);
    c.writeUInt16LE(store ? 0 : 8, 10);
    c.writeUInt16LE(n.length, 28);
    let extra = Buffer.alloc(0);
    if (big) {
      extra = Buffer.alloc(28);
      extra.writeUInt16LE(1, 0);
      extra.writeUInt16LE(24, 2);
      [raw.length, data.length, at].forEach((v, i) => extra.writeBigUInt64LE(BigInt(v), 4 + i * 8));
      [20, 24, 42].forEach((o) => c.writeUInt32LE(0xffffffff, o));
      c.writeUInt16LE(extra.length, 30);
    } else {
      c.writeUInt32LE(data.length, 20);
      c.writeUInt32LE(raw.length, 24);
      c.writeUInt32LE(at, 42);
    }
    dir.push(c, n, extra);
    at += 30 + n.length + 3 + data.length;
  }
  const list = Buffer.concat(dir);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(files.length, 10);
  const tail = [];
  if (big) {
    const rec = Buffer.alloc(56);
    rec.writeUInt32LE(0x06064b50, 0);
    rec.writeBigUInt64LE(BigInt(list.length), 40);
    rec.writeBigUInt64LE(BigInt(at), 48);
    const loc = Buffer.alloc(20);
    loc.writeUInt32LE(0x07064b50, 0);
    loc.writeBigUInt64LE(BigInt(at + list.length), 8);
    tail.push(rec, loc);
    end.writeUInt32LE(0xffffffff, 12);
    end.writeUInt32LE(0xffffffff, 16);
  } else {
    end.writeUInt32LE(list.length, 12);
    end.writeUInt32LE(at, 16);
  }
  return new Blob([...parts, list, ...tail, end]);
}

const node = (message) => ({ message });
const bio = (text, at) => node({ author: { role: 'assistant' }, recipient: 'bio', create_time: at, content: { content_type: 'text', parts: [text] } });
const CHATS = [{
  title: 'A chat', create_time: 1,
  mapping: {
    a: node(null),
    b: node({ author: { role: 'user' }, recipient: 'all', content: { parts: ['A secret question that is no memory'] } }),
    c: bio('User has a dog named Rex.', 20),
    d: node({ author: { role: 'tool', name: 'bio' }, recipient: 'all', content: { parts: ['Model set context updated.'] } }),
    e: bio('Forget that the user likes tea.', 30),
    f: node({ author: { role: 'user' }, create_time: 5, recipient: 'all', content: { content_type: 'user_editable_context', user_profile: 'About:\n```Old job```', user_instructions: '' } }),
  },
}, {
  title: 'Another', create_time: 2,
  mapping: {
    a: bio('User lives near the sea.\nUser has a dog named Rex.', 10),
    b: node({ create_time: 40, author: { role: 'user' }, content: { content_type: 'user_editable_context', user_profile: 'The user profile:\n```Preferred name: Sam\nRole: Baker```', user_instructions: 'How to respond:\n```Be brief.```' } }),
  },
}];

test('ChatGPT: saved memories and the newest custom instructions, and nothing else', async () => {
  const want = ['Preferred name: Sam', 'Role: Baker', 'Be brief.', 'User lives near the sea.', 'User has a dog named Rex.'];
  assert.deepEqual(fromJson(CHATS), { from: 'ChatGPT', items: want });
  // Newer exports cut the chats into several files, and pictures lie beside them.
  const parts = [['photo.png', 'x', true], ['conversations-000.json', JSON.stringify([CHATS[0]])], ['export/conversations-001.json', JSON.stringify([CHATS[1]])], ['user.json', '{"email":"sam@example.com"}']];
  for (const big of [false, true]) {
    const got = await fromFile(zip(parts, { big }));
    assert.equal(got.from, 'ChatGPT');
    assert.ok(got.items.includes('User lives near the sea.') && got.items.includes('Be brief.'), JSON.stringify(got));
    assert.ok(!JSON.stringify(got).includes('secret question') && !JSON.stringify(got).includes('example.com'));
  }
});

test('Claude: its own file of memories, cut into lines that can be ticked', async () => {
  const long = `Sam runs a bakery in Portland and works on a plan for a second shop. ${'He prefers short answers with a clear next step. '.repeat(6)}`.trim();
  const memories = [{ conversations_memory: `**Work context**\n\n${long}\n\n**Personal**\n\nHas a dog named Rex.`, project_memories: { p1: 'The second shop opens in May.' } }];
  const got = await fromFile(zip([['conversations.json', JSON.stringify([{ chat_messages: [{ text: 'no memory' }] }])], ['memories.json', JSON.stringify(memories)]]));
  assert.equal(got.from, 'Claude');
  assert.ok(got.items[0].startsWith('Sam runs a bakery'));
  assert.ok(got.items.every((l) => l.length <= 280 && !l.includes('**')), JSON.stringify(got.items));
  assert.ok(got.items.includes('Has a dog named Rex.') && got.items.includes('The second shop opens in May.'));
  assert.deepEqual(fromJson([{ chat_messages: [] }]), { from: 'Claude', items: [] });
});

test('a pasted answer: only the list, without dashes, dates and friendly words', () => {
  const said = 'Sure! Here is everything I remember:\n\n## About you\n- Name is **Sam**\n* Has a dog\n3. Bakes bread\n- [2025-04-01] - Likes tea\n- has a dog\n\nLet me know if I missed something!';
  assert.deepEqual(fromText(said), ['Name is Sam', 'Has a dog', 'Bakes bread', 'Likes tea']);
  assert.deepEqual(fromText('I have a dog.\nI bake bread.'), ['I have a dog.', 'I bake bread.']);
  assert.deepEqual(fromText('  \n'), []);
});

test('Hermes: one line for each note, also from its file', async () => {
  const text = 'Name is Sam\n§\nRuns a bakery in Portland,\nwith two ovens\n§\n- Likes tea\n§\nName is Sam';
  const want = ['Name is Sam', 'Runs a bakery in Portland, with two ovens', 'Likes tea'];
  assert.deepEqual(fromHermes(text), want);
  const got = await fromFile(new Blob([text]));
  assert.deepEqual([got.from, got.items], ['Hermes', want]);
});

test('what is no export is refused with words, and nothing is made up', async () => {
  await assert.rejects(fromFile(zip([['holiday.jpg', 'x']])), /not an export from ChatGPT or Claude/);
  await assert.rejects(fromFile(new Blob(['PK\x03\x04 broken'])), /not a zip file/);
  assert.equal(fromJson({ some: 'thing' }), null);
  assert.equal((await fromFile(new Blob(['- One fact\n- Two facts\n- Three facts']))).items.length, 3);
});
