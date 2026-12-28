// The mailbox of this page at the relay: signing in, what arrives, and what goes out.

import { relayAuth } from './crypto.js'

const wait = ms => new Promise(done => setTimeout(done, ms))

/** Takes a stream of server-sent events apart. Returns what is left over for the next call. */
export function readEvents(text, onEvent) {
  const blocks = text.replaceAll('\r\n', '\n').split('\n\n')
  const rest = blocks.pop()
  for (const block of blocks) {
    let id = '', data = []
    for (const line of block.split('\n')) {
      if (line.startsWith('id:')) id = line.slice(3).trim()
      else if (line.startsWith('data:')) data.push(line.slice(5).replace(/^ /, ''))
    }
    if (data.length) onEvent({ id, data: data.join('\n') })
  }
  return rest
}

export class Mailbox {
  /** `onEnvelope` keeps what came before it returns; only then does the relay forget it. */
  constructor(me, { onEnvelope, onState = () => {}, base = '', host = location.hostname }) {
    Object.assign(this, { me, onEnvelope, onState, base, host, token: null, on: false, queue: [], sending: false, ahead: 0 })
    this.stop = new AbortController()
    this.signedIn = new Promise(done => { this.ready = done })
  }

  async call(path, body, signal) {
    return fetch(this.base + path, {
      method: 'POST', signal, credentials: 'omit',
      headers: { 'content-type': 'application/json', ...(this.token && { authorization: `Bearer ${this.token}` }) },
      body: JSON.stringify(body),
    })
  }

  async signIn() {
    const { id: peer_id, ik } = this.me
    this.token = null
    const ask = await this.call('/v1/auth/challenge', { peer_id, ik })
    if (!ask.ok) throw new Error(`challenge ${ask.status}`)
    // Some phones have the wrong time, and a message from the future is not taken.
    const date = Date.parse(ask.headers.get('date'))
    if (date) this.ahead = Date.now() - date
    const { nonce } = await ask.json()
    const sig = await relayAuth(this.me, this.host, nonce)
    const got = await this.call('/v1/auth/session', { peer_id, ik, nonce, sig })
    if (!got.ok) throw new Error(`session ${got.status}`)
    this.token = (await got.json()).token
  }

  /** Listens until `close`. Comes back by itself after every break. */
  async listen() {
    this.on = true
    let pause = 500
    while (this.on) {
      try {
        if (!this.token) await this.signIn()
        this.ready()
        const answer = await fetch(this.base + '/v1/mailbox/stream', {
          headers: { authorization: `Bearer ${this.token}` }, signal: this.stop.signal, credentials: 'omit', cache: 'no-store',
        })
        if (answer.status === 401) { this.token = null; continue }
        if (!answer.ok) throw new Error(`stream ${answer.status}`)
        this.onState(true)
        pause = 500
        await this.read(answer.body.getReader())
        // The relay ends the stream when the hour of the session is over.
        this.token = null
      } catch (e) {
        if (!this.on) return
        this.token = null
      }
      if (!this.on) return
      this.onState(false)
      await Promise.race([wait(pause + Math.random() * 300), this.nudge()])
      pause = Math.min(pause * 2, 20000)
    }
  }

  /** Ends the waiting when the phone is back online or the page is looked at again. */
  nudge() {
    return new Promise(done => {
      const now = () => { if (document.visibilityState !== 'hidden') { off(); done() } }
      const off = () => { removeEventListener('online', now); document.removeEventListener('visibilitychange', now) }
      addEventListener('online', now)
      document.addEventListener('visibilitychange', now)
    })
  }

  async read(reader) {
    const text = new TextDecoder()
    let rest = '', quiet
    // Without a sign of life for a minute the line is dead, whatever the browser thinks.
    const alive = () => { clearTimeout(quiet); quiet = setTimeout(() => reader.cancel().catch(() => {}), 60000) }
    try {
      for (;;) {
        alive()
        const { done, value } = await reader.read()
        if (done) return
        const came = []
        rest = readEvents(rest + text.decode(value, { stream: true }), e => came.push(e))
        const kept = []
        for (const event of came) {
          let envelope
          try { envelope = JSON.parse(event.data) } catch { continue }
          if (await this.onEnvelope(envelope)) kept.push(envelope.msg_id)
        }
        if (kept.length) await this.call('/v1/mailbox/ack', { msg_ids: kept }, this.stop.signal)
      }
    } finally {
      clearTimeout(quiet)
    }
  }

  /** Puts an envelope on its way. Resolves when the relay has it, however long that takes. */
  send(makeEnvelope) {
    return new Promise((done, fail) => {
      this.queue.push({ makeEnvelope, done, fail })
      this.drain()
    })
  }

  async drain() {
    if (this.sending) return
    this.sending = true
    await this.signedIn
    let pause = 1000
    while (this.queue.length && !this.stop.signal.aborted) {
      const next = this.queue[0]
      try {
        next.envelope ??= await next.makeEnvelope(Date.now() - this.ahead)
        const answer = await this.call('/v1/envelopes', next.envelope, this.stop.signal)
        if (answer.ok) {
          next.done()
        } else if ([400, 403, 413].includes(answer.status)) {
          next.fail(new Error(`refused ${answer.status}`))
        } else {
          throw new Error(`send ${answer.status}`)
        }
        this.queue.shift()
        pause = 1000
      } catch (e) {
        if (this.stop.signal.aborted) break
        await Promise.race([wait(pause), this.nudge()])
        pause = Math.min(pause * 2, 20000)
      }
    }
    this.sending = false
  }

  close() {
    this.on = false
    this.stop.abort()
  }
}
