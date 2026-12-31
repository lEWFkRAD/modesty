import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (p) => fs.readFileSync(path.join(DESKTOP, p), 'utf8');
const source = read('renderer/modules/voice-sight.js');
const settle = async () => { for (let i = 0; i < 20; i++) await new Promise((r) => setImmediate(r)); };

/** A page with just enough in it. `answer` is what pressing a button in the question says, or null to leave it open. */
function page({ status = { code: 200, body: { ok: true, speech_to_text: true } }, granted = false, answer = 'yes', mic = 'NotFoundError', bridge = true } = {}) {
  const seen = { toasts: [], questions: 0, asked: 0, prefs: { microphone: granted } };
  const node = () => ({
    listeners: {}, checked: false, hidden: null,
    classList: { add() {}, remove() {}, toggle(c, on) { this.last = [c, on]; } },
    addEventListener(k, f) { this.listeners[k] = f; }, blur() {}, remove() {},
  });
  const nodes = { 'desktop-mic-btn': node(), 'mic-setting': node(), 'set-microphone': node() };
  const document = {
    hidden: false, addEventListener() {}, getElementById: (id) => nodes[id] || null, createElement: node,
    body: { dataset: {}, appendChild(el) {
      seen.questions += 1;
      seen.text = el.innerHTML;
      if (answer) setImmediate(() => el.listeners.click({ target: { closest: () => ({ dataset: { mic: answer } }) } }));
    } },
  };
  const window = { addEventListener() {}, AudioContext: class {}, WebSocket: class {} };
  if (bridge) window.modestyDesktop = {
    getPermissions: async () => ({ ...seen.prefs }),
    setPermission: async (k, v) => { seen.prefs[k] = v; return { ...seen.prefs }; },
  };
  const navigator = { platform: 'MacIntel', mediaDevices: { getUserMedia: async () => { seen.asked += 1; throw Object.assign(new Error('Invalid constraint'), { name: mic }); } } };
  vm.runInNewContext(source, { window, document, navigator, setTimeout: () => 0, clearTimeout() {}, setInterval: () => 0, clearInterval() {}, location: { host: 'x', protocol: 'http:' }, WebSocket: window.WebSocket, AbortSignal, console });
  const voice = window.StudioModules.VoiceSight;
  const host = {
    showToast: (m) => seen.toasts.push(m),
    apiFetch: async () => { if (!status) throw new Error('starting'); return { ok: status.code === 200, status: status.code, json: async () => status.body }; },
  };
  voice.init(host);
  return { voice, seen, nodes };
}

test('without a speech service nothing offers to listen, and the microphone stays off', async () => {
  const p = page({ status: { code: 200, body: { ok: true, speech_to_text: false } } });
  await settle();
  assert.equal(p.voice.canListen(), false);
  await p.voice.toggleVoice();
  assert.deepEqual([p.seen.questions, p.seen.asked], [0, 0]);
  assert.match(p.seen.toasts[0], /no speech service answers/);
  assert.match(read('renderer/modules/side-strip.js'), /press: '#desktop-mic-btn', there: \(\) => mods\(\)\.VoiceSight\?\.canListen\?\.\(\)/);
});

test('a gateway that is still starting offers nothing yet; an older one that cannot say keeps the offer', async () => {
  const starting = page({ status: null });
  const older = page({ status: { code: 404 } });
  await settle();
  assert.equal(starting.voice.canListen(), false);
  assert.equal(older.voice.canListen(), true);
});

test('the first time Modesty asks, keeps a yes, and the switch takes it back', async () => {
  const p = page();
  await settle();
  await p.voice.toggleVoice();
  assert.deepEqual([p.seen.questions, p.seen.asked, p.seen.prefs.microphone], [1, 1, true]);
  assert.match(p.seen.text, /May Modesty use the microphone\?/);
  await p.voice.toggleVoice();
  assert.deepEqual([p.seen.questions, p.seen.asked], [1, 2], 'a yes is asked for once');
  assert.equal(p.nodes['set-microphone'].checked, true);
  p.nodes['set-microphone'].listeners.change({ target: { checked: false } });
  await settle();
  assert.equal(p.seen.prefs.microphone, false);
  await p.voice.toggleVoice();
  assert.equal(p.seen.questions, 2);
});

test('"Not now" changes nothing and never reaches the microphone', async () => {
  const p = page({ answer: 'no' });
  await settle();
  await p.voice.toggleVoice();
  assert.deepEqual([p.seen.questions, p.seen.asked, p.seen.prefs.microphone, p.seen.toasts.length], [1, 0, false, 0]);
});

test('two presses while the question is open ask once', async () => {
  const p = page({ answer: null });
  await settle();
  p.voice.toggleVoice(); p.voice.toggleVoice();
  await settle();
  assert.equal(p.seen.questions, 1);
});

test('a browser asks for itself', async () => {
  const p = page({ bridge: false });
  await settle();
  await p.voice.toggleVoice();
  assert.deepEqual([p.seen.questions, p.seen.asked], [0, 1]);
});

test('what went wrong is said in words that help', async () => {
  const p = page({ granted: true, mic: 'OverconstrainedError' });
  await settle();
  await p.voice.toggleVoice();
  assert.deepEqual(p.seen.toasts, ['No microphone found. Connect one and try again.']);
  assert.match(p.voice.micProblem({ name: 'NotAllowedError' }, true), /System Settings/);
  assert.doesNotMatch(p.voice.micProblem({ name: 'NotAllowedError' }, false), /Mac|System Settings/);
  assert.doesNotMatch(p.voice.micProblem(new Error('Invalid constraint')), /constraint/);
});
