// The page behind the link of a team: say your name, and you are in the chat.
//
// A guest is a member like the others, with keys of its own that stay in this browser. All it
// knows came sealed from the Modesty that keeps the team; the relay only passes it on.

import { fromB64, hex, linkToken, makeCard, newIdentity, openEnvelope, openLink, readCard, readLink, sealEnvelope, sha256, toB64 } from './crypto.js'
import { Mailbox } from './relay.js'
import {
  MAX_PIECE_BYTES, PART_BYTES, collect, colourOf, isPicture, newState, openThings, partCount, projectsOf, propose,
  take, todosOf, unread,
} from './log.js'
import { cutAtTags, isFor, matching, tagChoices, tagStart, tagsIn } from './tags.js'

const FILES = new URL('.', import.meta.url).pathname
const app = document.getElementById('app')

// ---- What is kept in this browser ----

const memory = new Map()
let database = null
const opening = new Promise(done => {
  try {
    const ask = indexedDB.open('modesty-join', 1)
    ask.onupgradeneeded = () => { ask.result.createObjectStore('teams'); ask.result.createObjectStore('files') }
    ask.onsuccess = () => done(ask.result)
    ask.onerror = ask.onblocked = () => done(null)
  } catch { done(null) }
})
const stored = (table, mode, action) => new Promise((done, fail) => {
  const t = database.transaction(table, mode)
  const r = action(t.objectStore(table))
  t.oncomplete = () => done(r?.result)
  t.onerror = t.onabort = () => fail(t.error)
})
// A private window may keep nothing. Then the page works for as long as it is open.
const put = async (table, key, value) => database ? stored(table, 'readwrite', s => s.put(value, key)) : memory.set(table + key, value)
const get = async (table, key) => database ? stored(table, 'readonly', s => s.get(key)) : memory.get(table + key)
const all = async table => database ? stored(table, 'readonly', s => s.getAll()) : []

let state = null
let saving = Promise.resolve()
const save = () => (saving = saving.catch(() => {}).then(() => put('teams', state.link.id, state)))

// ---- Small things ----

function h(tag, props = {}, ...children) {
  const [name, ...classes] = tag.split('.')
  const node = document.createElement(name || 'div')
  if (classes.length) node.className = classes.join(' ')
  for (const [key, value] of Object.entries(props)) {
    if (value === undefined || value === null || value === false) continue
    if (key.startsWith('on')) node.addEventListener(key.slice(2), value)
    else if (key === 'style') Object.assign(node.style, value)
    else if (key in node && key !== 'list') node[key] = value
    else node.setAttribute(key, value === true ? '' : value)
  }
  node.append(...children.flat(9).filter(c => c !== null && c !== undefined && c !== false))
  return node
}

const SVG = {
  up: 'M12 19V5.5M6 11l6-6 6 6', plus: 'M12 4.5v15M4.5 12h15', back: 'M15 4.5 7.5 12l7.5 7.5', x: 'M6 6l12 12M18 6 6 18', tick: 'm5.5 12.5 4.2 4.2 8.8-9.2',
  file: 'M7 3.5h7l4 4v13H7zM14 3.5V8h4', page: 'M4 5h16v14H4zM4 9h16', go: 'm9 5 7 7-7 7',
  house: 'M4 11.5 12 4.5l8 7V20h-5.5v-5.5h-5V20H4z', people: 'M9 11a3.2 3.2 0 1 0 0-6.4A3.2 3.2 0 0 0 9 11zM3.5 19c.3-3.3 2.5-5 5.5-5s5.2 1.7 5.5 5M16 10.8a2.7 2.7 0 1 0-1-5.2M16.5 14.2c2.3.2 3.8 1.7 4 4.3',
  stack: 'M5 9h14v10.5H5zM7 6h10M9 3.5h6', ball: 'M12 3.5a8.5 8.5 0 1 0 0 17 8.5 8.5 0 0 0 0-17zM12 8l3.6 2.6-1.4 4.2H9.8l-1.4-4.2zM12 3.5V8M20 10l-4.4.6M17 19l-2.8-4.2M7 19l2.8-4.2M4 10l4.4.6',
  run: 'M14.5 5.5a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3zM8 9l4-2 3 3 3.5 1M12 7.5 10.5 13l3.5 3-1 5M10 14.5 8 18l-4 .5',
  school: 'M2.5 9 12 4.5 21.5 9 12 13.5zM6.5 11v5c3 2.5 8 2.5 11 0v-5M21.5 9v5.5', work: 'M4 8h16v11.5H4zM9 8V5h6v3M4 13h16', shop: 'M3 4.5h3l2.5 11h9l2-8H7M9.5 20h.01M16.5 20h.01',
  leaf: 'M5 19C4 10 9 4.5 19.5 4.5 20 15 14.5 20 7 17.5M5 20c2-5 5-8 9-10', plane: 'M3 12.5 21 4l-5.5 16-4-6.5zM11.5 13.5 21 4', music: 'M9 17.5V5.5l10-2v12M9 17.5a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0zM19 15.5a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0z',
  book: 'M12 6.5C9.5 4.5 6.5 4.5 4 5v13.5c2.5-.5 5.5-.5 8 1.5 2.5-2 5.5-2 8-1.5V5c-2.5-.5-5.5-.5-8 1.5zM12 6.5V20', game: 'M7.5 8h9c3 0 4.5 3 4.5 6.5S18 19 16 16h-8c-2 3-5 2-5-1.5S4.5 8 7.5 8zM8 10.5v3M6.5 12h3M15.5 11h.01M17.5 13h.01',
  paw: 'M12 12c-3 0-5.5 3-5.5 5.5S9 20 12 19s5.5 1 5.5-1.5S15 12 12 12zM5 11.5h.01M9 7h.01M15 7h.01M19 11.5h.01', food: 'M7 3.5v7M4.5 3.5v5a2.5 2.5 0 0 0 5 0v-5M7 11v9.5M17 3.5c-2.5 1-3 4-3 8h3zM17 3.5v17',
  car: 'M4 13l2-6h12l2 6v5H4zM4 13h16M7.5 15.5h.01M16.5 15.5h.01M6 18v2M18 18v2', gift: 'M4 10h16v10H4zM3 7h18v3H3zM12 7v13M12 7C9 7 7 6 7.5 4.5S11 3.5 12 7c1-3.5 4-4 4.5-2.5S15 7 12 7z', camera: 'M4 8h4l1.5-2.5h5L16 8h4v11H4zM12 16a3 3 0 1 0 0-6 3 3 0 0 0 0 6z', money: 'M12 3.5a8.5 8.5 0 1 0 0 17 8.5 8.5 0 0 0 0-17zM14.5 9c-.5-1-1.5-1.5-2.5-1.5-3 0-3 4 0 4.5s3 4.5 0 4.5c-1 0-2-.5-2.5-1.5M12 6v1.5M12 16.5V18',
}
function icon(name, size = 22) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg')
  svg.setAttribute('viewBox', '0 0 24 24')
  svg.setAttribute('width', size)
  svg.setAttribute('height', size)
  svg.setAttribute('aria-hidden', 'true')
  const path = document.createElementNS('http://www.w3.org/2000/svg', 'path')
  path.setAttribute('d', SVG[name])
  svg.append(path)
  return svg
}

// The same words and pictures as in the apps, see GroupSymbol there.
const SYMBOLS = {
  house: 'house home family flat apartment', ball: 'soccer football basketball baseball softball tennis', run: 'running runners marathon gym fitness',
  school: 'school class teachers parents study homework', work: 'office work firm company business clients', shop: 'shop store market', leaf: 'garden yard farm',
  plane: 'trip travel vacation holiday holidays', music: 'band music choir song songs', book: 'book books reading', game: 'game games gaming', paw: 'dog dogs cat cats pet pets',
  food: 'kitchen cooking dinner food recipes', car: 'car cars', gift: 'birthday party wedding', camera: 'photo photos pictures', money: 'money taxes tax budget',
}
function symbolOf(title, isTeam) {
  for (const word of title.toLowerCase().split(/[^\p{L}]+/u)) {
    const hit = word && Object.keys(SYMBOLS).find(k => SYMBOLS[k].split(' ').includes(word))
    if (hit) return hit
  }
  return isTeam ? 'people' : 'stack'
}

const px = n => ({ width: n + 'px', height: n + 'px' })
const face = (id, name, size = 28) => h('span.face', { style: { ...px(size), fontSize: size * 0.42 + 'px', background: colourOf(id) }, 'aria-hidden': 'true' }, ([...name.trim()][0] ?? '?').toUpperCase())
const tile = (id, title, isTeam, size = 36) => h('span.tile', { style: { ...px(size), borderRadius: size * 0.27 + 'px', background: colourOf(id) } }, icon(symbolOf(title, isTeam), size * 0.56))
const mark = size => h('picture.mark', {}, h('source', { srcset: FILES + 'on-light.png', media: '(prefers-color-scheme: light)' }), h('img', { src: FILES + 'on-dark.png', alt: '', style: px(size) }))
const key = (text, onclick, ...more) => h('button.key' + more.map(m => '.' + m).join(''), { type: 'button', onclick }, text)

const room = id => state.rooms[id]
const person = (r, id) => r.people.find(p => p.id === id) ?? room(state.team)?.people.find(p => p.id === id)
const nameOf = (r, id) => id === state.me.id ? 'You' : person(r, id)?.name ?? 'Someone'
const hostName = () => room(state.team)?.people.find(p => p.id === state.host.id)?.name ?? state.host.name
const inviter = () => state.by || hostName()

const clock = at => new Date(at * 1000).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })
function day(at) {
  const date = new Date(at * 1000), today = new Date()
  const days = Math.round((new Date(today.toDateString()) - new Date(date.toDateString())) / 864e5)
  if (days <= 0) return 'Today'
  if (days === 1) return 'Yesterday'
  return days < 7 ? date.toLocaleDateString([], { weekday: 'long' }) : date.toLocaleDateString([], { day: 'numeric', month: 'long' })
}

/** Who a message speaks to. What a Modesty writes tags nobody. */
const tagsOf = (r, t) => t.kind === 'message' && !t.by_modesty ? tagsIn(t.text, t.by, r.people) : []
/** Whether something was written to this person that they have not seen. */
const isTagged = r => r.talk.some(t => t.seq > r.read && t.by !== state.me.id && tagsOf(r, t).some(tag => isFor(tag, state.me.id)))
const count = (r, n) => n ? h('i.n', {}, isTagged(r) ? '@ ' + n : n) : null

/** Text with its web addresses as links and its tags in bold. Never as markup. */
function words(text, tags = []) {
  return cutAtTags(text, tags).map(part => part.tag ? h('b.tag' + (isFor(part.tag, state.me.id) ? '.you' : ''), {}, part.text) : links(part.text))
}
function links(text) {
  return text.split(/(https?:\/\/[^\s<>"]+[^\s<>".,;:!?)])/).map((part, i) =>
    i % 2 ? h('a', { href: part, target: '_blank', rel: 'noopener noreferrer' }, part) : part)
}

// ---- Talking to the one who keeps the log ----

let mailbox = null
const isOurs = projectId => projectId === state.team || !!room(projectId)

const note = (projectId, body, artifacts = []) => mailbox.send(now => sealEnvelope(state.me, state.host, {
  kind: 'project', thread_id: projectId, hop: 0, max_hops: 6, body: JSON.stringify(body), artifacts, meta: { requires_human: false },
}, now))

async function hello(said) {
  state.said = said
  await save()
  const card_uri = await makeCard(state.me, state.name, state.host.relay)
  const invite_token = await linkToken(state.link)
  await mailbox.send(now => sealEnvelope(state.me, state.host, {
    kind: 'hello', thread_id: 'thr_hello_' + crypto.randomUUID(), hop: 0, max_hops: 6, body: said, artifacts: [],
    meta: { requires_human: false, extra: { guest: true } }, card_uri, invite_token,
  }, now))
}

/** Sends a change by this person. It is on the screen at once. */
function change(projectId, what) {
  const o = propose(state, projectId, what, crypto.randomUUID().replaceAll('-', ''))
  save()
  post(o)
  draw()
  return o
}

async function post(o) {
  try {
    await note(o.projectId, { type: 'propose', event_id: o.event_id, created_at: o.created_at, what: o.what })
    if (o.what.kind === 'piece') await sendParts(o.projectId, o.what.blob)
    o.sent = true
  } catch {
    o.failed = true
  }
  save()
  draw()
}

async function sendParts(projectId, blob) {
  const file = await get('files', blob)
  if (!file) return
  const bytes = new Uint8Array(await file.arrayBuffer())
  const count = partCount(bytes.length)
  for (let index = 0; index < count; index++) {
    const content = toB64(bytes.subarray(index * PART_BYTES, (index + 1) * PART_BYTES))
    await note(projectId, { type: 'part', blob, index, count }, [{ name: 'part', mime_type: 'application/octet-stream', content }])
  }
}

// Files this page asked for, and what is here of them.
const asked = new Map()
const urls = new Map()

async function want(projectId, piece) {
  if (urls.has(piece.blob) || asked.has(piece.blob)) return
  const waiting = { size: piece.size, mime: piece.mime }
  asked.set(piece.blob, waiting)
  const here = await get('files', piece.blob)
  if (here) return show(piece.blob, here)
  note(projectId, { type: 'want', blob: piece.blob }).catch(() => {})
  // Asked again when it does not come: the other computer may have been off.
  waiting.again = setTimeout(() => { if (asked.get(piece.blob) === waiting) { asked.delete(piece.blob); draw() } }, 90000)
}

function show(blob, file) {
  clearTimeout(asked.get(blob)?.again)
  asked.delete(blob)
  urls.set(blob, URL.createObjectURL(file))
  draw()
  // The tap that asked for a page also opens it, if the person is still there.
  if (tapped?.piece.blob === blob && tapped.at === shell?.name && Date.now() - tapped.time < 10000 && !viewed) openPage(tapped.piece)
}
let tapped = null

async function receive(envelope) {
  if (envelope.from !== state.host.id) return true
  let payload
  try { payload = await openEnvelope(state.me, state.host, envelope) } catch { return true }
  if (payload.kind !== 'project') return true
  let message
  try { message = JSON.parse(payload.body) } catch { return true }
  const projectId = payload.thread_id
  state.heard = Date.now()
  if (message.type === 'part') {
    const waiting = asked.get(message.blob)
    if (!waiting || !payload.artifacts?.[0]) return true
    const bytes = collect(waiting, message, fromB64(payload.artifacts[0].content), waiting.size)
    if (bytes && hex(await sha256(bytes)) === message.blob) {
      const file = new Blob([bytes], { type: waiting.mime })
      await put('files', message.blob, file)
      show(message.blob, file)
    }
    return true
  }
  if (message.type === 'want') {
    if (isOurs(projectId)) sendParts(projectId, message.blob).catch(() => {})
    return true
  }
  const { back, news } = take(state, projectId, message)
  for (const b of back) note(b.projectId, b.note).catch(() => {})
  if (news.some(n => n.in)) cameIn()
  if (state.door === 'out') mailbox.close()
  try { await save() } catch { return false }
  draw()
  return true
}

function cameIn() {
  view = { tab: 'chat' }
  // On a phone the keyboard would hide what is going on, so there it waits for a tap.
  if (matchMedia('(pointer: fine)').matches) setTimeout(() => document.querySelector('.box textarea')?.focus({ preventScroll: true }), 60)
}

/** Shows that this page is still there, and asks for what may have been missed while it was not. */
function checkIn() {
  const away = Date.now() - (state.checked ?? 0)
  if (state.door !== 'in' || away < 12 * 3600e3) return
  const rooms = away > 6 * 86400e3 ? Object.values(state.rooms) : [room(state.team)]
  for (const r of rooms) if (r) note(r.id, { type: 'catch_up', after: r.last }).catch(() => {})
  state.checked = Date.now()
  save()
}

async function connect() {
  mailbox = new Mailbox(state.me, { onEnvelope: receive, onState: on => { online = on; draw() } })
  mailbox.listen()
  for (const o of state.out) post(o)
  setTimeout(checkIn, 4000)
  setInterval(checkIn, 3600e3)
}

// ---- Screens ----

let view = { tab: 'chat' }
let online = true
let link = null, inside = null
let lastDrawn = ''

function screen(name, ...children) {
  app.className = name
  app.replaceChildren(...children.filter(Boolean))
  lastDrawn = name
}

function notice(title, text, ...keys) {
  screen('notice', h('.middle', {}, mark(64), h('h1', {}, title), h('p', {}, text), keys.length ? h('.keys', {}, keys) : null))
}

const gone = () => notice("This link doesn't work any more", 'Ask the person who sent it for a new one.')

/** Something like a chat behind the question for a name. Made up, not the real one. */
const behind = () => h('.behind', { 'aria-hidden': 'true' },
  h('.bar', {}, h('.nav', {}, h('span.tile', { style: { ...px(36), background: colourOf(inside.id) } }), h('i', { style: { width: '120px' } }))),
  [62, 40, 74, 52, 33, 68].map((w, i) => h('.row' + (i % 5 === 3 ? '.me' : ''), {}, h('span.face', { style: { ...px(28), background: colourOf('x' + i * 7) } }), h('i', { style: { width: w + '%' } }))))

function askName() {
  const field = h('input', { type: 'text', name: 'name', placeholder: 'Your name', maxLength: 40, autocomplete: 'given-name', autocapitalize: 'words', enterKeyHint: inside.ask ? 'next' : 'go', 'aria-label': 'Your name', required: true })
  const go = inside.ask ? h('button.key.main', {}, 'Knock') : h('button.go', { 'aria-label': 'Come in' }, icon('up', 19))
  const form = h('form.name', {
    onsubmit: e => {
      e.preventDefault()
      const name = field.value.trim().replace(/\s+/g, ' ')
      if (!name) return field.focus()
      go.disabled = true
      start(name).catch(() => { go.disabled = false; notice('That did not work', 'Please open the link again.', key('Try again', () => location.reload(), 'main')) })
    },
  }, field, go)
  const people = inside.people ?? []
  const more = inside.count - people.length
  const faces = h('span.faces', {}, people.map(p => face(p.id, p.name, inside.ask ? 46 : 28)))
  const own = h('a.own', { href: `${inside.card}&project=${encodeURIComponent(inside.title)}${inside.room ? '&team=1' : ''}` }, 'I have Modesty')
  const invited = `${inviter0()} invited you`
  if (inside.ask) {
    screen('front', h('.glow', { style: { background: `linear-gradient(${colourOf(inside.id)}, transparent)` } }), h('.middle', {},
      tile(inside.id, inside.title, inside.room, 84), h('h1', {}, inside.title), h('p', {}, invited),
      h('.ask', {}, h('label', {}, "What's your name?", form), h('small', {}, `${inside.host.name} lets you in. You see only this ${inside.room ? 'team' : 'project'}.`)), own))
  } else {
    screen('sheet-screen', behind(), h('.sheet', {},
      h('.who', {}, tile(inside.id, inside.title, inside.room, 46), h('div', {}, h('h1', {}, inside.title), h('p', {}, invited)), faces, more > 0 ? h('small', {}, `+${more}`) : null),
      form, h('.under', {}, h('small', {}, 'Your first name is enough'), own)))
  }
  field.focus()
}
const inviter0 = () => link.by || inside.host.name

async function start(name) {
  const me = await newIdentity()
  state = newState({ link, me, host: inside.host, name, inside, by: link.by })
  await save()
  await connect()
  hello('').catch(() => {})
  draw()
}

let startedAt = null

function drawKnocking() {
  startedAt ??= Date.now()
  const full = state.door === 'full', no = state.door === 'no'
  const title = no ? 'Not this time' : full ? "There's no room right now"
    : state.door === 'waiting' ? `${hostName()} knows you're here` : state.ask ? 'Knocking…' : 'Coming in…'
  const slow = Date.now() - startedAt > 6500
  if (!slow) later('knock', startedAt + 7000)
  const text = no ? `${hostName()} did not let you in.` : full ? 'Too many people are in it already. Try again later.'
    : state.door === 'waiting' ? `This page opens by itself when ${hostName()} says yes.`
    : slow ? `${hostName()}'s Modesty is not answering right now. You come in as soon as it does. You can close this page and open the link again later.` : ''
  const canSay = state.ask && !no && !full
  const said = state.said && h('.talk', {}, h('.msg.me.ghost', {}, state.said), h('.after', {}, "Goes out when you're in"))
  if (lastDrawn === 'knock' && app.dataset.door === state.door + !!state.said + slow) return
  app.dataset.door = state.door + !!state.said + slow
  screen('knock', h('.middle', {}, tile(state.team, state.title, state.room, 72), h('h1', {}, title), h('p', {}, text)), said,
    canSay && !state.said ? composer(state.team, 'Say hello', { onText: t => hello(t.slice(0, 500)).then(draw), onlyWords: true }) : null)
}

const tabs = (list, now) => h('.tabs', { role: 'tablist' }, list.map(([id, title, count]) =>
  h('button', { type: 'button', role: 'tab', 'aria-selected': String(id === now), onclick: () => { view.tab = id; draw() } }, title, count ? h('i', {}, count) : null)))

/** Everything once somebody is in. What scrolls and what is written stays where it is. */
let shell = null
function drawTeam() {
  const r = room(view.room) ?? room(state.team)
  if (!r) return drawKnocking()
  const isTeam = r.id === state.team
  if (!isTeam && !['chat', 'todo', 'photos'].includes(view.tab)) view.tab = 'chat'
  const people = r.people.filter(p => p.here)
  const name = r.id + view.tab
  if (lastDrawn !== 'team' || shell?.name !== name) {
    const bar = h('.bar'), scroll = h('.scroll'), foot = view.tab === 'chat' ? composer(r.id, isTeam && state.room ? 'Message the team' : 'Message', {
      onText: text => change(r.id, { kind: 'message', text }),
      onFiles: files => shareFiles(r.id, files),
      tags: () => tagChoices(state.me.id, (room(r.id) ?? r).people),
    }) : null
    shell = { name, bar, scroll, foot, end: true }
    const mine = shell
    scroll.addEventListener('scroll', () => {
      // When a picture has just made the chat longer, it was not the person who moved it.
      if (mine.high === scroll.scrollHeight) mine.end = scroll.scrollTop > restAt(scroll) - 80
      else toEnd()
    }, { passive: true })
    screen('team', bar, scroll, foot)
  }
  const inTeam = projectsOf(state)
  shell.bar.replaceChildren(
    h('.nav', {},
      isTeam ? null : h('button.icon', { type: 'button', 'aria-label': 'Back', onclick: () => history.back() }, icon('back', 24)),
      tile(r.id, r.title, r.room, 36),
      h('div', {}, h('h1', {}, r.title), h('p', {}, !online ? 'Connecting…' : r.room ? `Team, ${people.length} people` : isTeam ? `${people.length} people` : `In ${room(state.team)?.title ?? 'the team'}`))),
    tabs(isTeam && r.room
      ? [['chat', 'Chat'], ['projects', 'Projects', inTeam.length], ['people', 'People']]
      : [['chat', 'Chat'], ['todo', 'To do', todosOf(state, r).filter(t => !t.done).length], isTeam ? ['people', 'People'] : ['photos', 'Photos']], view.tab))
  const draws = { chat: chatOf, projects: projectsTab, people: peopleTab, todo: todoTab, photos: photosTab }
  const top = shell.scroll.scrollTop
  const typing = shell.scroll.contains(document.activeElement) ? document.activeElement : null
  const typed = typing?.value
  shell.scroll.replaceChildren(...[draws[view.tab](r)].flat(9).filter(Boolean))
  if (typing?.id) {
    const again = shell.scroll.querySelector('#' + typing.id)
    if (again) { again.value = typed; again.focus({ preventScroll: true }) }
  }
  shell.scroll.scrollTop = top
  toEnd()
  if (view.tab === 'chat' && document.visibilityState === 'visible' && r.read < r.last) { r.read = r.last; save() }
  const news = Object.values(state.rooms).reduce((n, x) => n + unread(state, x), 0)
  document.title = (news && document.visibilityState !== 'visible' ? `(${news}) ` : '') + state.title
}

/** Draws again at a time from now on, once per reason. */
const planned = {}
function later(why, at) {
  clearTimeout(planned[why])
  planned[why] = setTimeout(draw, Math.max(300, at - Date.now()))
}

/** Where the chat rests: at the last word, or at what is going on while that is the last. */
function restAt(scroll) {
  const end = scroll.scrollHeight - scroll.clientHeight
  const card = scroll.querySelector('.talk > .start:last-child')
  return card ? Math.min(end, card.offsetTop - 44) : end
}

function toEnd() {
  if (!shell) return
  shell.high = shell.scroll.scrollHeight
  if (shell.end && view.tab === 'chat') shell.scroll.scrollTop = restAt(shell.scroll)
}

/** Whether somebody is in the middle of a tap or marks a text. Then nothing moves under them. */
let pressed = false, late = false
const isBusy = () => {
  const marked = getSelection()
  return pressed || (marked && !marked.isCollapsed && !!shell?.scroll.contains(marked.anchorNode))
}
const catchUp = () => { if (late && !isBusy()) draw() }
addEventListener('pointerdown', () => { pressed = true }, true)
for (const end of ['pointerup', 'pointercancel']) addEventListener(end, () => setTimeout(() => { pressed = false; catchUp() }, 30), true)
document.addEventListener('selectionchange', catchUp)

function draw() {
  if (!state) return
  late = isBusy()
  if (late) return
  if (state.door === 'out') {
    return notice(`You are not in ${state.title} any more`, 'Ask for a new link if you would like to come back.')
  }
  if (state.door !== 'in') return drawKnocking()
  drawTeam()
}

// ---- The chat ----

const nextTo = (a, b) => a && b && a.by === b.by && !!a.by_modesty === !!b.by_modesty && isSaid(a) && isSaid(b) && b.at - a.at < 1800
const isSaid = t => t.kind === 'message' || t.kind === 'piece' || t.kind === 'request'

function chatOf(r) {
  const out = []
  const mine = state.me.id
  const list = [...r.talk, ...state.out.filter(o => o.projectId === r.id && (o.what.kind === 'message' || o.what.kind === 'piece'))
    .map(o => ({ ...o.what, by: mine, at: o.created_at, id: o.event_id, sending: o }))]
  const cameAt = list.findLastIndex(t => t.kind === 'joined' && t.member === mine)
  const lastSaid = list.findLastIndex(isSaid)
  let before = null
  list.forEach((t, i) => {
    if (!before || new Date(t.at * 1000).toDateString() !== new Date(before.at * 1000).toDateString() || t.at - before.at > 3600) {
      out.push(h('.when', {}, `${day(t.at)} ${clock(t.at)}`))
    }
    out.push(entry(r, t, before, list[i + 1], i === lastSaid))
    before = t
    if (i === cameAt && r.id === state.team) out.push(startCard())
  })
  if (!list.some(isSaid) && !out.some(n => n?.classList?.contains('start'))) out.push(h('.empty', {}, 'Say hello. Everybody in here sees what you write.'))
  return h('.talk', {}, out)
}

function entry(r, t, before, after, newest) {
  const mine = t.by === state.me.id
  const who = nameOf(r, t.by)
  switch (t.kind) {
    case 'joined':
      if (t.member !== state.me.id) return h('.sys', {}, t.member === state.host.id && t.seq === 1 ? `${t.name} started ${r.room ? 'the team' : 'this'}` : `${t.name} came in`)
      return h('.sys', {}, r.id !== state.team ? 'You are in' : state.ask ? `${hostName()} let you in` : `You came in with ${inviter()}'s link`)
    case 'left': return h('.sys', {}, `${nameOf(r, t.member)} left`)
    case 'renamed': return h('.sys', {}, `${who} named it ${t.title}`)
    case 'named': return h('.sys', {}, `${t.was} is now called ${t.name}`)
    case 'started': return h('button.sys', { type: 'button', onclick: () => openRoom(t.project) }, `${who} started `, h('b', {}, t.title))
  }
  const first = !nextTo(before, t), last = !nextTo(t, after)
  const bubble = t.kind === 'piece' ? pieceOf(r, t) : t.kind === 'request' ? requestOf(r, t)
    : h('.msg', {}, words(t.text, tagsOf(r, t)))
  bubble.classList.toggle('me', mine)
  bubble.classList.toggle('last', last)
  if (mine) {
    const o = t.sending
    const slow = o?.sent && Date.now() / 1000 - o.created_at > 20
    const line = o?.failed ? 'This did not go out' : slow ? `Waits for ${hostName()}'s Modesty` : o ? 'Sending' : newest ? 'Sent' : null
    if (o) bubble.classList.add('sending')
    if (o?.sent && !slow) later('slow', o.created_at * 1000 + 21000)
    return [bubble, line && h('.after', {}, line), last ? h('.gap') : null]
  }
  const speaker = t.by_modesty ? `${who}'s Modesty` : who
  return [first ? h('.speaker', {}, speaker, person(r, t.by)?.guest ? h('span', {}, 'Guest') : null) : null,
    h('.line', {}, last ? (t.by_modesty ? mark(28) : face(t.by, who, 28)) : h('span.nobody'), bubble),
    last && after?.by === state.me.id ? h('.gap') : null]
}

/** A picture that was drawn before is used again, so that it does not blink. */
const drawn = new Map()
function once(name, make) {
  if (!name) return make()
  const id = name.join()
  if (!drawn.has(id)) drawn.set(id, make())
  return drawn.get(id)
}

function pieceOf(r, t) {
  const url = urls.get(t.blob)
  if (isPicture(t)) {
    if (!url) want(r.id, t)
    return once(url && [view.tab, r.id, t.seq ?? t.id, t.blob], () => h('button.pic', { type: 'button', 'aria-label': `Photo: ${t.name}`, onclick: () => url && viewer(h('img', { src: url, alt: t.name }), t.name) },
      url ? h('img', { src: url, alt: t.name, onload: toEnd, onerror: e => e.target.replaceWith(h('span.file', {}, icon('file'), t.name)) }) : h('span.shimmer')))
  }
  const isPage = t.mime === 'text/html'
  const go = async () => {
    want(r.id, t)
    if (!urls.has(t.blob)) { tapped = isPage ? { piece: t, at: shell?.name, time: Date.now() } : null; return }
    if (isPage) return openPage(t)
    h('a', { href: urls.get(t.blob), download: t.name }).click()
  }
  const waits = asked.has(t.blob)
  return h('button.msg.file', { type: 'button', onclick: go }, icon(isPage ? 'page' : 'file', 26),
    h('span', {}, h('b', {}, isPage ? t.name.replace(/\.html?$/i, '').replaceAll('_', ' ') : t.name), h('small', {}, waits ? 'Getting it' : url ? (isPage ? 'Tap to open' : 'Tap to save') : `${isPage ? 'Page' : 'File'}, ${size(t.size)}`)))
}
const size = n => n < 1e6 ? `${Math.max(1, Math.round(n / 1000))} KB` : `${(n / 1e6).toFixed(1)} MB`

/** A shared page runs in a frame of its own, without the network and without this chat. */
async function openPage(t) {
  const html = await (await get('files', t.blob)).text()
  const frame = h('iframe', { src: FILES + 'frame.html', title: t.name, sandbox: 'allow-scripts', onload: () => frame.contentWindow.postMessage(html, '*') })
  viewer(frame, t.name.replace(/\.html?$/i, '').replaceAll('_', ' '))
}

/** One photo or page over everything. Going back, in whatever way, closes it. */
let viewed = null
function viewer(content, title) {
  if (viewed) return
  const close = () => history.back()
  const onKey = e => { if (e.key === 'Escape') close() }
  history.pushState({ ...history.state }, '')
  viewed = () => { viewed = null; box.remove(); removeEventListener('keydown', onKey) }
  const box = h('.viewer', { role: 'dialog', 'aria-label': title }, h('.nav', {}, h('h1', {}, title), h('button.icon', { type: 'button', 'aria-label': 'Close', onclick: close }, icon('x', 24))), h('.inside', {}, content))
  addEventListener('keydown', onKey)
  document.body.append(box)
}

function requestOf(r, t) {
  const now = r.requests.find(x => x.id === t.request) ?? { state: 'open' }
  const forMe = t.who === state.me.id
  const set = value => change(r.id, { kind: 'request_set', request: t.request, state: value })
  const answered = state.out.some(o => o.what.request === t.request && o.what.kind === 'request_set')
  const said = { open: '', accepted: `${nameOf(r, t.who)} will do it`, declined: `${nameOf(r, t.who)} can't`, done: 'Done' }[now.state]
  return h('.msg.asks', {}, h('small', {}, `For ${forMe ? 'you' : nameOf(r, t.who)}`), h('div', {}, words(t.text)),
    forMe && !answered && now.state === 'open' ? h('.keys', {}, key("I'll do it", () => set('accepted'), 'main'), key("I can't", () => set('declined'))) : null,
    forMe && !answered && now.state === 'accepted' ? h('.keys', {}, key("It's done", () => set('done'), 'main')) : null,
    said ? h('small', {}, said) : null)
}

// ---- What is going on ----

/** The first thing somebody sees inside: what this is about, the latest picture, and what
 *  nobody does yet. Only they see it. */
function startCard() {
  if (state.briefClosed) return null
  const { picture, todos } = openThings(state)
  const fresh = Date.now() - state.came < 25000
  if (state.brief === null && fresh) later('brief', state.came + 26000)
  if (!state.brief && (!fresh || state.brief === '') && !picture && !todos.length) return null
  if (picture) want(picture.projectId, picture)
  const url = picture && urls.get(picture.blob)
  const take = t => {
    change(t.projectId, { kind: 'todo_set', todo: t.id, who: state.me.id })
    change(state.team, { kind: 'message', text: `I'll do this: ${t.text}` })
  }
  return h('.start', {},
    h('.head', {}, mark(22), h('b', {}, "What's going on"), h('small', {}, 'Only you see this'),
      h('button.icon', { type: 'button', 'aria-label': 'Close', onclick: () => { state.briefClosed = true; save(); draw() } }, icon('x', 17))),
    state.brief ? h('p', {}, state.brief) : state.brief === null && fresh ? h('p.writing', { 'aria-label': 'Modesty is writing' }, h('i'), h('i')) : null,
    url ? once(['start', picture.blob], () => h('button.pic', { type: 'button', onclick: () => viewer(h('img', { src: url, alt: picture.name }), picture.name) }, h('img', { src: url, alt: picture.name, onload: toEnd }))) : null,
    todos.slice(0, 2).map(t => h('.open', {}, h('div', {}, h('b', {}, t.text), h('small', {}, t.in ? `${t.in}. Nobody has it yet` : 'Nobody has it yet')), key("I'll do it", () => take(t)))))
}

// ---- The other tabs ----

function openRoom(id) {
  if (!room(id)) return
  history.pushState({ room: id }, '')
  view = { room: id, tab: 'chat' }
  draw()
}

function projectsTab(r) {
  const list = projectsOf(state)
  return [h('.list', {}, list.map(p => {
    const last = p.talk.findLast(isSaid)
    const text = !last ? 'Nothing written yet' : last.kind === 'piece' ? `${nameOf(p, last.by)} shared ${isPicture(last) ? 'a photo' : last.name}` : `${nameOf(p, last.by)}: ${last.text}`
    const n = unread(state, p)
    return h('button.item', { type: 'button', onclick: () => openRoom(p.id) }, tile(p.id, p.title, false, 48),
      h('span', {}, h('b', {}, p.title), h('small', {}, text)), count(p, n) ?? icon('go', 18))
  })), list.length ? null : h('.empty', {}, 'No projects yet.'), h('h2', {}, 'For the whole team'), todoTab(r)]
}

function todoTab(r) {
  const todos = todosOf(state, r)
  const row = t => {
    const set = what => change(r.id, { kind: 'todo_set', todo: t.id, ...what })
    return h('.todo' + (t.done ? '.done' : ''), {},
      h('button.tick', { type: 'button', role: 'checkbox', 'aria-checked': String(t.done), 'aria-label': t.text, onclick: () => set({ done: !t.done }) }, t.done ? icon('tick', 16) : null),
      h('span', {}, t.text, t.who ? h('small', {}, t.who === state.me.id ? 'You' : nameOf(r, t.who)) : null),
      !t.done && !t.who ? key("I'll do it", () => set({ who: state.me.id })) : null)
  }
  const field = h('input', { id: 'add-' + r.id, type: 'text', placeholder: 'Add something to do', maxLength: 200, enterKeyHint: 'done', 'aria-label': 'Add something to do' })
  return h('.todos', {}, todos.filter(t => !t.done).map(row),
    h('form.add', { onsubmit: e => { e.preventDefault(); const text = field.value.trim(); if (text) { field.value = ''; change(r.id, { kind: 'todo_add', todo: crypto.randomUUID().replaceAll('-', ''), text }) } } }, icon('plus', 20), field),
    todos.filter(t => t.done).map(row))
}

function photosTab(r) {
  const list = r.talk.filter(isPicture).reverse()
  if (!list.length) return h('.empty', {}, 'No photos yet. What you share in the chat shows here too.')
  return h('.photos', {}, list.map(t => pieceOf(r, t)))
}

function peopleTab(r) {
  const people = r.people.filter(p => p.here)
  const leave = () => {
    if (leaving) {
      note(state.team, { type: 'leave' }).then(() => { state.door = 'out'; mailbox.close(); save(); draw() })
      return
    }
    leaving = true
    draw()
    setTimeout(() => { leaving = false; draw() }, 5000)
  }
  return [h('.list', {}, people.map(p => h('.item', {}, face(p.id, p.name, 42),
    h('span', {}, h('b', {}, p.id === state.me.id ? 'You' : p.name),
      h('small', {}, p.id === state.me.id ? `${p.name}, in this browser` : p.id === state.host.id ? `Started ${r.room ? 'the team' : 'this'}` : p.guest ? 'Guest' : 'Has their own Modesty'))))),
  h('.leave', {}, key(leaving ? 'Tap again to leave' : r.room ? 'Leave the team' : 'Leave', leave))]
}
let leaving = false

// ---- Writing ----

// What is written but not sent yet, per chat. It stays when the screen is drawn again.
const drafts = {}

function composer(place, placeholder, { onText, onFiles, onlyWords, tags = () => [] }) {
  const field = h('textarea', { rows: 1, placeholder, maxLength: 4000, 'aria-label': placeholder })
  // The keyboard of a phone stays open for the next message.
  let writing = false
  const go = h('button.go', { 'aria-label': 'Send', hidden: true, onpointerdown: () => { writing = document.activeElement === field }, onmousedown: e => e.preventDefault() }, icon('up', 19))
  const grow = () => {
    drafts[place] = field.value
    field.style.height = 'auto'
    field.style.height = Math.min(field.scrollHeight, 132) + 'px'
    go.hidden = !field.value.trim()
  }
  const list = tagList(field, tags, grow)
  field.addEventListener('input', grow)
  if (drafts[place]) { field.value = drafts[place]; requestAnimationFrame(grow) }
  const form = h('form.box', {
    onsubmit: e => {
      e.preventDefault()
      const text = field.value.trim()
      if (!text) return
      field.value = ''
      grow()
      list.look()
      if (shell) shell.end = true
      onText(text)
      if (writing) field.focus({ preventScroll: true })
    },
  })
  // On a phone, Return makes a new line, as in other chats.
  const finePointer = matchMedia('(pointer: fine)').matches
  field.addEventListener('keydown', e => { if (!e.defaultPrevented && e.key === 'Enter' && !e.shiftKey && !e.isComposing && finePointer) { e.preventDefault(); form.requestSubmit() } })
  const pick = h('input', { type: 'file', multiple: true, hidden: true, onchange: () => { onFiles([...pick.files]); pick.value = '' } })
  if (!onlyWords) form.append(h('button.icon', { type: 'button', 'aria-label': 'Add a photo or file', onclick: () => pick.click() }, icon('plus', 25)), pick)
  form.append(h('.field', {}, field, go))
  return h('.foot', {}, list.box, form)
}

/** The list over the box while somebody writes "@" and a name. A tap or Return takes one. */
function tagList(field, choices, onChange) {
  const box = h('.tags', { role: 'listbox', 'aria-label': 'Tag someone', hidden: true })
  let found = [], marked = 0
  const start = () => document.activeElement === field && field.selectionStart === field.selectionEnd ? tagStart(field.value.slice(0, field.selectionStart)) : null
  const pick = c => {
    const s = start()
    if (!s) return
    field.setRangeText(c.text + ' ', s.at, field.selectionStart, 'end')
    onChange()
    look()
  }
  const draw = () => {
    box.hidden = !found.length
    box.replaceChildren(...found.map((c, i) => h('button.item', { type: 'button', role: 'option', 'aria-selected': String(i === marked), onmousedown: e => e.preventDefault(), onclick: () => pick(c) },
      c.who ? face(c.who, c.name, 30) : h('span.face.all', {}, icon('people', 18)), h('span', {}, h('b', {}, c.name)), c.guest ? h('small', {}, 'Guest') : null)))
    box.children[marked]?.scrollIntoView({ block: 'nearest' })
  }
  const look = () => {
    const s = start()
    const now = s ? matching(choices(), s.query) : []
    // Somebody who has written the whole name and goes on does not need the list any more.
    found = now.length && !(s.query.endsWith(' ') && now.some(c => c.text.slice(1).toLowerCase() === s.query.trim().toLowerCase())) ? now : []
    marked = 0
    draw()
  }
  field.addEventListener('input', look)
  field.addEventListener('click', look)
  field.addEventListener('blur', () => { found = []; draw() })
  field.addEventListener('keydown', e => {
    if (!found.length || e.isComposing) return
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key]
    if (step) marked = (marked + step + found.length) % found.length
    else if (e.key === 'Escape') found = []
    else if (e.key === 'Enter' || e.key === 'Tab') { e.preventDefault(); return pick(found[marked]) }
    else return
    e.preventDefault()
    draw()
  })
  return { box, look }
}

async function shareFiles(projectId, files) {
  for (const file of files.slice(0, 10)) {
    let blob = file, name = file.name || 'file'
    if (/^image\/(jpeg|png|webp|heic|heif)$/.test(file.type)) {
      const smaller = await photo(file).catch(() => null)
      if (smaller) { blob = smaller; name = name.replace(/\.[^.]*$/, '') + '.jpg' }
    }
    if (!blob.size || blob.size > MAX_PIECE_BYTES) { say(`${name} is too large. The most is 4 MB.`); continue }
    const id = hex(await sha256(new Uint8Array(await blob.arrayBuffer())))
    const mime = (blob.type || 'application/octet-stream').split(';')[0].slice(0, 100)
    await put('files', id, blob)
    urls.set(id, URL.createObjectURL(blob))
    if (shell) shell.end = true
    change(projectId, { kind: 'piece', blob: id, name: safeName(name), mime, size: blob.size })
  }
}
const safeName = name => name.replace(/[^\p{L}\p{N}._ -]/gu, '_').slice(-96) || 'file'

/** A photo in a size that fits a chat, without where and when it was taken. */
async function photo(file) {
  const image = await createImageBitmap(file)
  const scale = Math.min(1, 1600 / Math.max(image.width, image.height))
  const canvas = h('canvas', { width: Math.round(image.width * scale), height: Math.round(image.height * scale) })
  const paint = canvas.getContext('2d')
  paint.fillStyle = '#fff'
  paint.fillRect(0, 0, canvas.width, canvas.height)
  paint.drawImage(image, 0, 0, canvas.width, canvas.height)
  return new Promise((done, fail) => canvas.toBlob(b => b ? done(b) : fail(new Error('no picture')), 'image/jpeg', 0.86))
}

function say(text) {
  document.querySelector('.toast')?.remove()
  const toast = h('.toast', { role: 'status' }, text)
  document.body.append(toast)
  setTimeout(() => toast.remove(), 5000)
}

// ---- Start ----

/** One tab at a time, or two would take each other's messages. The newest one has it. */
async function onlyHere() {
  if (!navigator.locks) return
  await new Promise(have => {
    navigator.locks.request('modesty-' + state.link.id, { steal: true }, () => { have(); return new Promise(() => {}) }).catch(() => {
      mailbox?.close()
      state = null
      notice('Open in another tab', 'This chat is open somewhere else in this browser.', key('Use it here', () => location.reload(), 'main'))
    })
  })
}

function fitKeyboard() {
  const v = visualViewport
  if (!v) return
  const fit = () => {
    document.documentElement.style.setProperty('--high', v.height + 'px')
    document.documentElement.style.setProperty('--down', v.offsetTop + 'px')
    toEnd()
  }
  v.addEventListener('resize', fit)
  v.addEventListener('scroll', fit)
  fit()
}

async function begin() {
  fitKeyboard()
  link = readLink(location.pathname, location.hash)
  if (!link) return gone()
  database = await opening
  const mine = await all('teams')
  let known = mine.find(s => s.link.id === link.id && s.door !== 'out')
  if (!known) {
    const answer = await fetch(`/v1/links/${link.id}`, { credentials: 'omit' }).catch(() => null)
    if (!answer || answer.status === 429 || answer.status >= 500) return notice('No connection', 'Please try again in a moment.', key('Try again', () => location.reload(), 'main'))
    if (!answer.ok) return gone()
    try {
      inside = await openLink(link, (await answer.json()).sealed)
      inside.host = await readCard(inside.card)
    } catch { return gone() }
    // Somebody who is in already does not come in twice because the link is a new one.
    known = mine.find(s => s.team === inside.id && s.host.id === inside.host.id && s.door === 'in')
  }
  if (!known) return askName()
  state = known
  // What is going on is for somebody who just came in.
  if (state.door === 'in' && Date.now() - state.came > 3600e3) state.briefClosed = true
  await onlyHere()
  draw()
  await connect()
  if (state.door === 'knocking') hello(state.said).catch(() => {})
}

addEventListener('popstate', e => { if (viewed) return viewed(); if (state) { view = { room: e.state?.room, tab: e.state?.room ? 'chat' : 'projects' }; draw() } })
document.addEventListener('visibilitychange', () => { if (state) { draw(); if (document.visibilityState === 'visible') checkIn() } })
addEventListener('hashchange', () => location.reload())
begin()
