// What this page knows of a team, and how it changes with what arrives. No network and no
// screen in here, so it can be tested alone. Everything in a state can be stored as it is.

export const PART_BYTES = 120 * 1024
export const MAX_PIECE_BYTES = 4 * 1024 * 1024

export const newState = ({ link, me, host, name, inside, by }) => ({
  link, me, host, by, name,
  title: inside.title, team: inside.id, room: !!inside.room, ask: !!inside.ask,
  // 'knocking', 'waiting', 'no', 'full', 'in', 'out'
  door: 'knocking', said: '', brief: null, briefClosed: false,
  rooms: {}, out: [], came: 0, heard: 0,
})

const newRoom = (id, note) => ({
  id, title: note.title, room: !!note.room, team: note.team ?? null,
  last: 0, read: 0, people: [], talk: [], todos: [], requests: [],
})

/** Takes one log entry. The rules are those of `insert_event` and `project_todos` in the host. */
function add(room, e) {
  const w = e.what
  const talk = () => room.talk.push({ seq: e.seq, id: e.event_id, by: e.author, at: e.created_at, ...w })
  switch (w.kind) {
    case 'message': case 'piece': case 'started': case 'renamed':
      if (w.kind === 'renamed') room.title = w.title
      talk()
      break
    case 'joined': {
      const known = room.people.find(p => p.id === w.member)
      const person = { id: w.member, name: w.name, guest: !!w.guest, here: true }
      if (known) Object.assign(known, person)
      else room.people.push(person)
      talk()
      break
    }
    case 'named': {
      const known = room.people.find(p => p.id === w.member)
      if (known) known.name = w.name
      talk()
      break
    }
    case 'left': {
      const gone = room.people.find(p => p.id === w.member)
      if (gone) gone.here = false
      talk()
      break
    }
    case 'todo_add':
      if (!room.todos.some(t => t.id === w.todo)) room.todos.push({ id: w.todo, text: w.text, who: w.who || null, done: false })
      break
    case 'todo_set': {
      const at = room.todos.findIndex(t => t.id === w.todo)
      if (at < 0) break
      if (w.removed) { room.todos.splice(at, 1); break }
      const t = room.todos[at]
      if (w.done !== undefined) t.done = w.done
      if (w.text !== undefined) t.text = w.text
      if (w.who !== undefined) t.who = w.who || null
      break
    }
    case 'request':
      if (!room.requests.some(r => r.id === w.request)) {
        room.requests.push({ id: w.request, from: e.author, who: w.who, text: w.text, state: 'open', at: e.created_at })
        talk()
      }
      break
    case 'request_set': {
      const r = room.requests.find(r => r.id === w.request && r.who === e.author)
      if (r) { r.state = w.state; r.note = w.note ?? r.note }
      break
    }
  }
}

/**
 * Takes a note from the one who keeps the log. Returns notes to send back, and what is new.
 * Anything this page does not know is left alone.
 */
export function take(state, projectId, note) {
  const back = [], news = []
  const room = state.rooms[projectId]
  switch (note.type) {
    case 'invite':
      if (projectId !== state.team && note.team !== state.team) break
      if (!room) state.rooms[projectId] = newRoom(projectId, note)
      if (projectId === state.team) {
        if (state.door !== 'in') { state.came = Date.now(); news.push({ in: true }) }
        state.door = 'in'
        state.title = note.title
      }
      break
    case 'door':
      if (projectId === state.team && state.door !== 'in' && ['waiting', 'no', 'full'].includes(note.state)) state.door = note.state
      break
    case 'events': {
      if (!room) break
      if (note.after > room.last) { back.push({ projectId, note: { type: 'catch_up', after: room.last } }); break }
      for (const e of note.events) {
        if (e.seq !== room.last + 1) continue
        add(room, e)
        room.last = e.seq
        state.out = state.out.filter(o => o.event_id !== e.event_id)
        news.push({ projectId, event: e })
      }
      if (projectId === state.team) state.title = room.title
      break
    }
    case 'brief':
      if (projectId === state.team && typeof note.text === 'string') state.brief = note.text.slice(0, 600)
      break
    case 'removed':
      if (projectId === state.team) state.door = 'out'
      else delete state.rooms[projectId]
      break
  }
  return { back, news }
}

/** An own change on its way. It shows at once and is confirmed when it is in the log. */
export function propose(state, projectId, what, id) {
  const o = { projectId, event_id: id, created_at: Math.floor(Date.now() / 1000), what, sent: false }
  state.out.push(o)
  return o
}

/** The to-dos as they will be when everything of this page has arrived. */
export function todosOf(state, room) {
  const copy = { ...room, talk: [], requests: [], todos: room.todos.map(t => ({ ...t })) }
  for (const o of state.out) if (o.projectId === room.id && o.what.kind.startsWith('todo_')) add(copy, { ...o, author: state.me.id, seq: 0 })
  return copy.todos
}

export const projectsOf = state => Object.values(state.rooms)
  .filter(r => r.team === state.team)
  .sort((a, b) => lastAt(b) - lastAt(a))

export const lastAt = room => room.talk.at(-1)?.at ?? 0

/** What others wrote since this page last showed the room. */
export const unread = (state, room) =>
  room.talk.filter(t => t.seq > room.read && t.by !== state.me.id && ['message', 'piece', 'request', 'started'].includes(t.kind)).length

/** The latest picture and the first things nobody does yet, for somebody who just came in. */
export function openThings(state) {
  const rooms = Object.values(state.rooms)
  const picture = rooms
    .flatMap(r => r.talk.filter(t => isPicture(t) && t.by !== state.me.id).map(t => ({ ...t, projectId: r.id })))
    .sort((a, b) => b.at - a.at)[0] ?? null
  const todos = rooms
    .flatMap(r => todosOf(state, r).filter(t => !t.done && !t.who).map(t => ({ ...t, projectId: r.id, in: r.team ? r.title : '' })))
  return { picture, todos }
}

export const isPicture = t => t.kind === 'piece' && /^image\/(png|jpeg|gif|webp|svg\+xml|heic)$/.test(t.mime)

export const partCount = size => Math.ceil(size / PART_BYTES)

/** Collects the parts of one file. Returns the bytes once they are all here. */
export function collect(parts, note, bytes, size) {
  if (note.count !== partCount(size) || !(note.index >= 0 && note.index < note.count)) return null
  parts.got ??= new Array(note.count).fill(null)
  parts.got[note.index] = bytes
  if (parts.got.some(p => !p)) return null
  const all = new Uint8Array(parts.got.reduce((n, p) => n + p.length, 0))
  let at = 0
  for (const p of parts.got) { all.set(p, at); at += p.length }
  parts.got = null
  return all
}

// The same colour for the same person as in the apps.
const COLOURS = ['#f2c76b', '#8fd1c2', '#baa6f5', '#a6c7f7', '#f5b3a8', '#b8d98c']
export const colourOf = id => {
  let h = 7
  for (const c of new TextEncoder().encode(id)) h = (Math.imul(h, 31) + c) & 0xffff
  return COLOURS[h % COLOURS.length]
}
