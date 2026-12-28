// The page behind the link of a team, without a browser around it: the language it speaks, and
// what it knows of a team. `crates/modesty-peer/tests/browser.rs` is the other half.

import assert from 'node:assert/strict'
import { createCipheriv, createHash, generateKeyPairSync, randomBytes } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'
import test from 'node:test'

const web = new URL('../../crates/modesty-relay/web/', import.meta.url)
const c = await import(new URL('crypto.js', web))
const log = await import(new URL('log.js', web))
const tag = await import(new URL('tags.js', web))
const { readEvents } = await import(new URL('relay.js', web))

const file = new URL('../../crates/modesty-peer/tests/browser.json', import.meta.url)
const both = JSON.parse(readFileSync(file, 'utf8'))
const { here } = both
const b64 = bytes => Buffer.from(bytes).toString('base64url')

/** An identity with known private keys. In a browser they are made there and cannot be read. */
async function identity(person, signing, boxing) {
  const key = (secret, short, name, use) => {
    const long = c.longKey(c.fromB64(short))
    const jwk = { kty: 'EC', crv: 'P-256', d: b64(new Uint8Array(32).fill(secret)), x: b64(long.subarray(1, 33)), y: b64(long.subarray(33)) }
    return crypto.subtle.importKey('jwk', jwk, { name, namedCurve: 'P-256' }, false, use)
  }
  return { ...person, signing: await key(signing, person.ik, 'ECDSA', ['sign']), boxing: await key(boxing, person.ek, 'ECDH', ['deriveBits']) }
}
const guest = await identity(here.guest, 3, 4)
const host = await identity(here.host, 1, 2)
const project = { kind: 'project', thread_id: 'p1', hop: 0, max_hops: 6, body: '{}', artifacts: [], meta: { requires_human: false } }

if (process.env.WRITE_BROWSER_JSON) {
  const now = Date.UTC(2026, 11, 28)
  const card_uri = await c.makeCard(guest, 'Bén & Co', 'https://relay.example.com')
  both.browser = {
    hello: await c.sealEnvelope(guest, host, {
      ...project, kind: 'hello', body: "Hi, it's Ben 👋", meta: { requires_human: false, extra: { guest: true } }, card_uri, invite_token: here.token,
    }, now),
    note: await c.sealEnvelope(guest, host, { ...project, artifacts: [{ name: 'part', mime_type: 'application/octet-stream', content: 'AAEC' }] }, now),
    sign_in: await c.relayAuth(guest, 'relay.example.com', 'nonce'),
  }
  writeFileSync(file, JSON.stringify(both, null, 2) + '\n')
}

test('the encryption is the one everybody uses', () => {
  for (const size of [0, 1, 15, 16, 17, 63, 64, 65, 1000, 120 * 1024]) {
    const [key, nonce, aad, plain] = [32, 12, size % 40, size].map(n => new Uint8Array(randomBytes(n)))
    const node = createCipheriv('chacha20-poly1305', key, nonce, { authTagLength: 16 })
    node.setAAD(aad, { plaintextLength: size })
    const box = Buffer.concat([node.update(plain), node.final(), node.getAuthTag()])
    assert.deepEqual(Buffer.from(c.seal(key, nonce, aad, plain)), box, `${size} bytes`)
    assert.deepEqual(c.open(key, nonce, aad, new Uint8Array(box)), plain)
    box[size >> 1] ^= 1
    assert.throws(() => c.open(key, nonce, aad, new Uint8Array(box)))
  }
})

test('the short form of a key gives the long one back', () => {
  for (let i = 0; i < 40; i++) {
    const { x, y } = generateKeyPairSync('ec', { namedCurve: 'P-256' }).publicKey.export({ format: 'jwk' })
    const long = Buffer.concat([Buffer.from([4]), Buffer.from(x, 'base64url'), Buffer.from(y, 'base64url')])
    const short = Buffer.concat([Buffer.from([2 + (long[64] & 1)]), long.subarray(1, 33)])
    assert.deepEqual(Buffer.from(c.longKey(new Uint8Array(short))), long)
  }
  assert.throws(() => c.longKey(new Uint8Array(33).fill(0xff)))
  assert.throws(() => c.longKey(c.join([2], new Uint8Array(32).fill(0xff))), 'not on the curve')
})

test('what Modesty seals opens in a browser', async () => {
  const url = new URL(here.url)
  const link = c.readLink(url.pathname, url.hash)
  assert.equal(link.by, 'Zoë')
  assert.deepEqual(await c.openLink(link, here.sealed), here.inside)
  assert.equal(await c.linkToken(link), here.token)
  await assert.rejects(c.openLink({ ...link, id: link.id + 'x' }, here.sealed))

  const card = await c.readCard(here.inside.card)
  assert.deepEqual([card.name, card.id], ['Zoë & Co', here.host.id])
  await assert.rejects(c.readCard(here.inside.card.replace('Zo', 'Yo')))

  const payload = await c.openEnvelope(guest, card, here.envelope)
  assert.equal(payload.body, '{"type":"removed"}')
  await assert.rejects(c.openEnvelope(guest, { ...card, ik: guest.ik }, here.envelope), 'somebody else signed it')
  await assert.rejects(c.openEnvelope(guest, card, { ...here.envelope, sent_at: here.envelope.sent_at + 1 }))
})

test('new keys work and stay in the browser', async () => {
  const me = await c.newIdentity()
  assert.equal(me.id, await c.peerId(me.ik))
  assert.ok(!me.signing.extractable && !me.boxing.extractable)
  const card = await c.readCard(await c.makeCard(me, 'Ben', 'https://relay.example.com'))
  const envelope = await c.sealEnvelope(me, here.host, project)
  assert.deepEqual(await c.openEnvelope(host, card, envelope), project)
})

test('only whole links are links', () => {
  for (const [path, hash] of [['/join/garden-abc', '#AAECAwQFBgcICQoLDA0ODw'], ['/join/garden-abcDEF123456', ''], ['/join/garden-abcDEF123456', '#short']]) {
    assert.equal(c.readLink(path, hash), null, path + hash)
  }
  assert.equal(c.readLink('/join/abcDEF123456', '#AAECAwQFBgcICQoLDA0ODw.%%').by, '')
})

test('the stream of a mailbox is taken apart, wherever it is cut', () => {
  const text = 'id: 7\r\nevent: envelope\r\ndata: {"a":\r\ndata: 1}\r\n\r\n: ping\n\nid: 8\ndata: x\n\n'
  for (let cut = 0; cut <= text.length; cut++) {
    const got = []
    const rest = readEvents(text.slice(0, cut), e => got.push(e))
    assert.equal(readEvents(rest + text.slice(cut), e => got.push(e)), '')
    assert.deepEqual(got, [{ id: '7', data: '{"a":\n1}' }, { id: '8', data: 'x' }], `cut at ${cut}`)
  }
})

// ---- What it knows of a team ----

function team() {
  const state = log.newState({ link: { id: 'l' }, me: { id: 'ben' }, host: { id: 'maya', name: 'Maya' }, name: 'Ben', by: '', inside: { id: 'garden', title: 'Garden club', room: true } })
  let seq = {}
  const event = (id, author, what) => ({ seq: (seq[id] = (seq[id] ?? 0) + 1), event_id: `${id}${seq[id]}`, author, created_at: 100 + seq[id], what })
  const come = (id, ...events) => log.take(state, id, { type: 'events', after: events[0].seq - 1, events })
  return { state, event, come }
}

test('somebody waits, comes in, and sees what is there', () => {
  const { state, event, come } = team()
  log.take(state, 'garden', { type: 'door', state: 'waiting' })
  assert.equal(state.door, 'waiting')
  // Nothing of a team they are not in.
  log.take(state, 'other', { type: 'invite', title: 'Other', room: false })
  assert.deepEqual(Object.keys(state.rooms), [])
  const { news } = log.take(state, 'garden', { type: 'invite', title: 'Garden club', room: true })
  assert.deepEqual([state.door, news], ['in', [{ in: true }]])
  log.take(state, 'roses', { type: 'invite', title: 'Roses', room: false, team: 'garden' })
  come('garden',
    event('garden', 'maya', { kind: 'joined', member: 'maya', name: 'Maya' }),
    event('garden', 'maya', { kind: 'message', text: 'Hello' }),
    event('garden', 'maya', { kind: 'started', project: 'roses', title: 'Roses' }),
    event('garden', 'ben', { kind: 'joined', member: 'ben', name: 'Ben', guest: true }))
  come('roses',
    event('roses', 'maya', { kind: 'joined', member: 'maya', name: 'Maya' }),
    event('roses', 'maya', { kind: 'todo_add', todo: 't1', text: 'Buy soil' }),
    event('roses', 'maya', { kind: 'piece', blob: 'b', name: 'plan.png', mime: 'image/png', size: 3 }))
  assert.deepEqual(state.rooms.garden.people.map(p => [p.name, p.guest]), [['Maya', false], ['Ben', true]])
  assert.equal(log.unread(state, state.rooms.garden), 2)
  const { picture, todos } = log.openThings(state)
  assert.deepEqual([picture.name, picture.projectId, todos[0].text, todos[0].in], ['plan.png', 'roses', 'Buy soil', 'Roses'])
  assert.deepEqual(log.projectsOf(state).map(p => p.title), ['Roses'])
  // A door that closes late does not put them out again.
  log.take(state, 'garden', { type: 'door', state: 'no' })
  assert.equal(state.door, 'in')
  log.take(state, 'garden', { type: 'removed' })
  assert.equal(state.door, 'out')
})

test('a gap is asked for, and nothing counts twice', () => {
  const { state, event, come } = team()
  log.take(state, 'garden', { type: 'invite', title: 'Garden club', room: true })
  const all = ['a', 'b', 'c', 'd'].map(text => event('garden', 'maya', { kind: 'message', text }))
  come('garden', all[0])
  const { back } = come('garden', all[2])
  assert.deepEqual(back, [{ projectId: 'garden', note: { type: 'catch_up', after: 1 } }])
  come('garden', ...all.slice(1, 3))
  come('garden', ...all)
  assert.deepEqual(state.rooms.garden.talk.map(t => t.text), ['a', 'b', 'c', 'd'])
})

test('somebody goes by a new name', () => {
  const { state, event, come } = team()
  log.take(state, 'garden', { type: 'invite', title: 'Garden club', room: true })
  come('garden',
    event('garden', 'maya', { kind: 'joined', member: 'maya', name: 'Onyx' }),
    event('garden', 'maya', { kind: 'message', text: 'Hello' }),
    event('garden', 'maya', { kind: 'named', member: 'maya', name: 'Maya', was: 'Onyx' }),
    event('garden', 'maya', { kind: 'named', member: 'nobody', name: 'No', was: 'body' }))
  const { people, talk } = state.rooms.garden
  assert.deepEqual(people.map(p => p.name), ['Maya'])
  assert.deepEqual([talk[2].kind, talk[2].was, talk[2].name], ['named', 'Onyx', 'Maya'])
  assert.equal(log.unread(state, state.rooms.garden), 1)
})

test('an own change shows at once and is there once', () => {
  const { state, event, come } = team()
  log.take(state, 'garden', { type: 'invite', title: 'Garden club', room: true })
  come('garden', event('garden', 'maya', { kind: 'todo_add', todo: 't', text: 'Rake' }))
  const o = log.propose(state, 'garden', { kind: 'todo_set', todo: 't', who: 'ben' }, 'mine')
  assert.equal(log.todosOf(state, state.rooms.garden)[0].who, 'ben')
  assert.equal(state.rooms.garden.todos[0].who, null, 'not settled yet')
  come('garden', { ...event('garden', 'ben', o.what), event_id: 'mine' })
  assert.deepEqual([state.out, state.rooms.garden.todos[0].who], [[], 'ben'])
  come('garden', event('garden', 'maya', { kind: 'todo_set', todo: 't', who: '' }))
  assert.equal(state.rooms.garden.todos[0].who, null)
  // Everything can be stored and read back.
  assert.deepEqual(structuredClone(state), state)
})

test('a request is answered by whoever was asked', () => {
  const { state, event, come } = team()
  log.take(state, 'garden', { type: 'invite', title: 'Garden club', room: true })
  come('garden',
    event('garden', 'maya', { kind: 'request', request: 'r', text: 'Bring a rake', who: 'ben' }),
    event('garden', 'maya', { kind: 'request_set', request: 'r', state: 'done' }))
  assert.equal(state.rooms.garden.requests[0].state, 'open')
  come('garden', event('garden', 'ben', { kind: 'request_set', request: 'r', state: 'accepted' }))
  assert.equal(state.rooms.garden.requests[0].state, 'accepted')
})

test('a file is put together from its parts', () => {
  const bytes = new Uint8Array(randomBytes(250 * 1024))
  const count = log.partCount(bytes.length)
  assert.equal(count, 3)
  const waiting = {}
  const part = i => bytes.subarray(i * log.PART_BYTES, (i + 1) * log.PART_BYTES)
  assert.equal(log.collect(waiting, { index: 2, count }, part(2), bytes.length), null)
  assert.equal(log.collect(waiting, { index: 0, count: 9 }, part(0), bytes.length), null)
  assert.equal(log.collect(waiting, { index: 0, count }, part(0), bytes.length), null)
  const whole = log.collect(waiting, { index: 1, count }, part(1), bytes.length)
  assert.equal(createHash('sha256').update(whole).digest('hex'), createHash('sha256').update(bytes).digest('hex'))
})

test('tags are read as they are in Modesty', () => {
  const all = JSON.parse(readFileSync(new URL('../../crates/modesty-peer/tests/tags.json', import.meta.url), 'utf8'))
  for (const { text, by = 'jo', tags } of all.cases) {
    const found = tag.tagsIn(text, by, all.people)
    assert.deepEqual(found, tags, `${by}: ${text}`)
    const parts = tag.cutAtTags(text, found)
    assert.equal(parts.map(p => p.text).join(''), text)
    assert.ok(found.every(t => parts.some(p => p.tag?.text === t.text)), text)
  }
  const list = tag.tagChoices('ben', all.people)
  assert.deepEqual(list.map(c => c.text), all.choices.ben)
  assert.deepEqual(tag.tagChoices('jo', all.people.slice(0, 2)).map(c => c.text), ['@Sam'], 'one other person is everyone')
})

test('the list opens behind an "@" and gets shorter with every letter', () => {
  const list = [{ name: 'Sam Lee' }, { name: 'Maya' }, { name: 'Everyone' }]
  const offers = before => { const s = tag.tagStart(before); return s && tag.matching(list, s.query).map(c => c.name) }
  assert.deepEqual(offers('Hi @'), ['Sam Lee', 'Maya', 'Everyone'])
  assert.deepEqual(offers('@m'), ['Maya'])
  assert.deepEqual(offers('(@le'), ['Sam Lee'])
  assert.deepEqual(offers('@Sam l'), ['Sam Lee'])
  assert.deepEqual(offers('@xy'), [])
  for (const no of ['', 'Hi', 'me@m', 'x@', '@Maya\nHi']) assert.equal(offers(no), null, no)
  const cut = tag.cutAtTags('@Sam and @Samuel, @sam!', [{ text: '@Sam', who: 's', modesty: false }])
  assert.deepEqual(cut.map(p => !!p.tag), [true, false, true, false])
})

test('nothing from others is ever put on the page as markup', () => {
  const app = readFileSync(new URL('app.js', web), 'utf8')
  assert.ok(!/innerHTML|outerHTML|insertAdjacentHTML|document\.write|\beval\(/.test(app))
})
