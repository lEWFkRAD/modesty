// The same language the Modestys speak with each other, for a browser.
// See crates/modesty-peer/src/{crypto,envelope,card,link}.rs; the tests hold both together.
//
// Browsers do P-256, HKDF and SHA-256 themselves. Only ChaCha20-Poly1305 and the short form of
// a public key are missing there, so those two are here.

const enc = new TextEncoder()
const dec = new TextDecoder('utf-8', { fatal: true })
const subtle = globalThis.crypto.subtle

export const utf8 = text => enc.encode(text)
export const random = n => crypto.getRandomValues(new Uint8Array(n))

export function join(...parts) {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0))
  let at = 0
  for (const p of parts) { out.set(p, at); at += p.length }
  return out
}

export function toB64(bytes) {
  let text = ''
  for (let i = 0; i < bytes.length; i += 0x8000) text += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  return btoa(text).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '')
}

export function fromB64(text) {
  if (!/^[A-Za-z0-9_-]*$/.test(text)) throw new Error('not base64url')
  const raw = atob(text.replaceAll('-', '+').replaceAll('_', '/'))
  return Uint8Array.from(raw, c => c.charCodeAt(0))
}

export const sha256 = async bytes => new Uint8Array(await subtle.digest('SHA-256', bytes))
export const hex = bytes => Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('')

export async function hkdf(secret, salt, info) {
  const key = await subtle.importKey('raw', secret, 'HKDF', false, ['deriveBits'])
  return new Uint8Array(await subtle.deriveBits({ name: 'HKDF', hash: 'SHA-256', salt, info }, key, 256))
}

// ---- ChaCha20-Poly1305 (RFC 8439) ----

function chacha(key, nonce, counter, data) {
  const k = new DataView(key.buffer, key.byteOffset, 32)
  const n = new DataView(nonce.buffer, nonce.byteOffset, 12)
  const start = new Uint32Array(16)
  start.set([0x61707865, 0x3320646e, 0x79622d32, 0x6b206574])
  for (let i = 0; i < 8; i++) start[4 + i] = k.getUint32(i * 4, true)
  for (let i = 0; i < 3; i++) start[13 + i] = n.getUint32(i * 4, true)
  const x = new Uint32Array(16)
  const block = new DataView(new ArrayBuffer(64))
  const out = new Uint8Array(data.length)
  const turn = (a, b, c, d) => {
    let v
    x[a] += x[b]; v = x[d] ^ x[a]; x[d] = (v << 16) | (v >>> 16)
    x[c] += x[d]; v = x[b] ^ x[c]; x[b] = (v << 12) | (v >>> 20)
    x[a] += x[b]; v = x[d] ^ x[a]; x[d] = (v << 8) | (v >>> 24)
    x[c] += x[d]; v = x[b] ^ x[c]; x[b] = (v << 7) | (v >>> 25)
  }
  for (let at = 0; at < data.length; at += 64) {
    start[12] = counter++
    x.set(start)
    for (let i = 0; i < 10; i++) {
      turn(0, 4, 8, 12); turn(1, 5, 9, 13); turn(2, 6, 10, 14); turn(3, 7, 11, 15)
      turn(0, 5, 10, 15); turn(1, 6, 11, 12); turn(2, 7, 8, 13); turn(3, 4, 9, 14)
    }
    for (let i = 0; i < 16; i++) block.setUint32(i * 4, x[i] + start[i], true)
    for (let i = 0; i < 64 && at + i < data.length; i++) out[at + i] = data[at + i] ^ block.getUint8(i)
  }
  return out
}

function poly1305(key, data) {
  const number = bytes => {
    let n = 0n
    for (let i = bytes.length - 1; i >= 0; i--) n = (n << 8n) | BigInt(bytes[i])
    return n
  }
  const P = (1n << 130n) - 5n
  const r = number(key.subarray(0, 16)) & 0x0ffffffc0ffffffc0ffffffc0fffffffn
  const s = number(key.subarray(16, 32))
  const view = new DataView(data.buffer, data.byteOffset, data.length)
  let a = 0n
  for (let i = 0; i < data.length; i += 16) {
    const piece = data.length - i >= 16
      ? view.getBigUint64(i, true) | (view.getBigUint64(i + 8, true) << 64n) | (1n << 128n)
      : number(data.subarray(i)) | (1n << BigInt((data.length - i) * 8))
    a = ((a + piece) * r) % P
  }
  let tag = (a + s) & ((1n << 128n) - 1n)
  return Uint8Array.from({ length: 16 }, () => { const b = Number(tag & 255n); tag >>= 8n; return b })
}

function tagOf(key, nonce, aad, sealed) {
  const pad = n => new Uint8Array((16 - (n % 16)) % 16)
  const sizes = new DataView(new ArrayBuffer(16))
  sizes.setBigUint64(0, BigInt(aad.length), true)
  sizes.setBigUint64(8, BigInt(sealed.length), true)
  const once = chacha(key, nonce, 0, new Uint8Array(32))
  return poly1305(once, join(aad, pad(aad.length), sealed, pad(sealed.length), new Uint8Array(sizes.buffer)))
}

export function seal(key, nonce, aad, plain) {
  const sealed = chacha(key, nonce, 1, plain)
  return join(sealed, tagOf(key, nonce, aad, sealed))
}

export function open(key, nonce, aad, box) {
  if (box.length < 16 || nonce.length !== 12) throw new Error('too short')
  const sealed = box.subarray(0, box.length - 16)
  const tag = tagOf(key, nonce, aad, sealed)
  let off = 0
  for (let i = 0; i < 16; i++) off |= tag[i] ^ box[box.length - 16 + i]
  if (off) throw new Error('does not fit')
  return chacha(key, nonce, 1, sealed)
}

// ---- P-256 keys ----

const P = 0xffffffff00000001000000000000000000000000ffffffffffffffffffffffffn
const B = 0x5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604bn
const mod = n => ((n % P) + P) % P

function power(base, exponent) {
  let out = 1n
  for (let b = mod(base), e = exponent; e; e >>= 1n) {
    if (e & 1n) out = (out * b) % P
    b = (b * b) % P
  }
  return out
}

/** The 65 bytes a browser understands, from the 33 that travel. */
export function longKey(short) {
  if (short.length !== 33 || (short[0] !== 2 && short[0] !== 3)) throw new Error('not a key')
  const x = BigInt('0x' + hex(short.subarray(1)))
  const square = mod(x * x * x - 3n * x + B)
  let y = power(square, (P + 1n) / 4n)
  if (x >= P || (y * y) % P !== square) throw new Error('not a key')
  if (Number(y & 1n) !== short[0] - 2) y = P - y
  const bytes = Uint8Array.from(y.toString(16).padStart(64, '0').match(/../g), b => parseInt(b, 16))
  return join([4], short.subarray(1), bytes)
}

const shortKey = async key => {
  const raw = new Uint8Array(await subtle.exportKey('raw', key))
  return join([2 + (raw[64] & 1)], raw.subarray(1, 33))
}

const signKey = b64 => subtle.importKey('raw', longKey(fromB64(b64)), { name: 'ECDSA', namedCurve: 'P-256' }, false, ['verify'])
const boxKey = b64 => subtle.importKey('raw', longKey(fromB64(b64)), { name: 'ECDH', namedCurve: 'P-256' }, false, [])

const ES256 = { name: 'ECDSA', hash: 'SHA-256' }
const sign = async (me, bytes) => toB64(new Uint8Array(await subtle.sign(ES256, me.signing, bytes)))
const verify = async (ik, sig, bytes) => subtle.verify(ES256, await signKey(ik), fromB64(sig), bytes)

export async function peerId(ik) {
  const digest = await sha256(join(utf8('modesty-peer-id-v1'), fromB64(ik)))
  return 'm1_' + toB64(digest.subarray(0, 20))
}

/** New keys for this browser. The private halves cannot be read, not even by this page. */
export async function newIdentity() {
  const signing = await subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify'])
  const boxing = await subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, false, ['deriveBits'])
  const ik = toB64(await shortKey(signing.publicKey))
  return {
    id: await peerId(ik),
    ik,
    ek: toB64(await shortKey(boxing.publicKey)),
    signing: signing.privateKey,
    boxing: boxing.privateKey,
  }
}

export const relayAuth = (me, host, nonce) => sign(me, utf8(`modesty-relay-auth-v1|${host}|${me.id}|${nonce}`))

// ---- Cards and links ----

const cardText = c => `modesty-card-v1\n${c.id}\n${c.name}\n${c.relay}\n${c.ik}\n${c.ek}\n${c.inv}`

export async function makeCard(me, name, relay) {
  const card = { id: me.id, name, relay, ik: me.ik, ek: me.ek, inv: toB64(random(16)) }
  const query = new URLSearchParams({ v: '1', ...card, sig: await sign(me, utf8(cardText(card))) })
  return `modesty://peer?${query}`
}

export async function readCard(uri) {
  if (!uri.startsWith('modesty://peer?')) throw new Error('not a card')
  const query = new URLSearchParams(uri.slice('modesty://peer?'.length))
  const card = {}
  for (const field of ['id', 'name', 'relay', 'ik', 'ek', 'inv', 'sig']) {
    card[field] = query.get(field)
    if (!card[field]) throw new Error('not a card')
  }
  if (query.get('v') !== '1' || await peerId(card.ik) !== card.id) throw new Error('not a card')
  if (!await verify(card.ik, card.sig, utf8(cardText(card)))) throw new Error('not a card')
  return card
}

/** The id and the secret of the link this page was opened with, and who sent it. */
export function readLink(path, fragment) {
  const id = path.split('/').pop().split('-').pop()
  const [secret, by] = fragment.replace(/^#/, '').split('.')
  if (!/^[A-Za-z0-9]{8,32}$/.test(id) || !/^[A-Za-z0-9_-]{22}$/.test(secret)) return null
  let name = ''
  try { name = by ? dec.decode(fromB64(by)).slice(0, 48) : '' } catch { /* a name is a nicety */ }
  return { id, secret, by: name }
}

export async function openLink(link, sealed) {
  const raw = fromB64(sealed)
  const key = await hkdf(fromB64(link.secret), utf8(link.id), utf8('modesty-link-v1'))
  const plain = open(key, raw.subarray(0, 12), utf8(`modesty-link-v1|${link.id}`), raw.subarray(12))
  return JSON.parse(dec.decode(plain))
}

export async function linkToken(link) {
  return toB64((await hkdf(fromB64(link.secret), utf8(link.id), utf8('modesty-link-inv-v1'))).subarray(0, 16))
}

// ---- Envelopes ----

const WEEK = 7 * 86400

function digestOf(e) {
  const numbers = new DataView(new ArrayBuffer(12))
  numbers.setBigInt64(0, BigInt(e.sent_at))
  numbers.setUint32(8, e.ttl_secs)
  return sha256(join(utf8('modesty-env-v1'), utf8(e.msg_id), utf8(e.to), utf8(e.from),
    new Uint8Array(numbers.buffer), utf8(e.eph_pk), utf8(e.nonce), utf8(e.ciphertext)))
}

async function envelopeKey(secret, publicKey, ephemeral, recipientKey, e) {
  const shared = await subtle.deriveBits({ name: 'ECDH', public: publicKey }, secret, 256)
  const salt = await sha256(join(ephemeral, fromB64(recipientKey)))
  return hkdf(new Uint8Array(shared), salt, utf8(`modesty-e2e-v1|${e.from}|${e.to}|${e.msg_id}`))
}

const envelopeAad = e => utf8(`modesty-aad-v1|${e.msg_id}|${e.from}|${e.to}`)

/** Seals what goes to `to` (a card). */
export async function sealEnvelope(me, to, payload, now = Date.now()) {
  const once = await subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, false, ['deriveBits'])
  const ephemeral = await shortKey(once.publicKey)
  const nonce = random(12)
  const e = {
    v: 1, msg_id: crypto.randomUUID(), to: to.id, from: me.id,
    sent_at: Math.floor(now / 1000), ttl_secs: WEEK, eph_pk: toB64(ephemeral), nonce: toB64(nonce),
  }
  const key = await envelopeKey(once.privateKey, await boxKey(to.ek), ephemeral, to.ek, e)
  e.ciphertext = toB64(seal(key, nonce, envelopeAad(e), utf8(JSON.stringify(payload))))
  e.sig = await sign(me, await digestOf(e))
  return e
}

/** Opens what came from `from` (a card). Checks who sent it before anything else. */
export async function openEnvelope(me, from, e) {
  if (e.v !== 1 || e.to !== me.id || e.from !== from.id) throw new Error('not for this page')
  if (!await verify(from.ik, e.sig, await digestOf(e))) throw new Error('not from them')
  const ephemeral = fromB64(e.eph_pk)
  const key = await envelopeKey(me.boxing, await boxKey(e.eph_pk), ephemeral, me.ek, e)
  return JSON.parse(dec.decode(open(key, fromB64(e.nonce), envelopeAad(e), fromB64(e.ciphertext))))
}
