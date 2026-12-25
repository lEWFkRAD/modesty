import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DESKTOP = path.resolve(__dirname, '..');
const require = createRequire(import.meta.url);

const meshData = require(path.join(DESKTOP, 'renderer/modules/obsidian-mouse-mesh.js'));
const mouseApi = require(path.join(DESKTOP, 'renderer/modules/obsidian-mouse-stage.js'));
const audioApi = require(path.join(DESKTOP, 'renderer/modules/welcome-audio.js'));
const welcomeApi = require(path.join(DESKTOP, 'renderer/modules/welcome-experience.js'));

function read(rel) {
  return fs.readFileSync(path.join(DESKTOP, rel), 'utf8');
}

test('canonical geometric Obsidian Mouse mesh has exact 283 verts, 514 tris, 532 edges, 13 bones and reacts to speech level', () => {
  assert.equal(meshData.vertexCount, 283);
  assert.equal(meshData.triangleCount, 514);
  assert.equal(meshData.edgeCount, 532);
  assert.equal(meshData.boneCount, 13);
  assert.equal(meshData.basePos.length, 283 * 3);
  assert.equal(meshData.bones.length, 283);
  assert.equal(meshData.vertMats.length, 283);
  assert.equal(meshData.vertGlow.length, 283);
  assert.equal(meshData.tris.length, 514 * 4);
  assert.equal(meshData.edges.length, 532 * 3);

  for (const b of meshData.bones) {
    assert.ok(b >= 0 && b < 13, `bone out of range: ${b}`);
  }
  for (let i = 0; i < meshData.tris.length; i += 4) {
    for (let k = 0; k < 3; k++) {
      const vi = meshData.tris[i + k];
      assert.ok(vi >= 0 && vi < 283, `tri vertex out of range: ${vi}`);
    }
  }
  for (let i = 0; i < meshData.edges.length; i += 3) {
    assert.ok(meshData.edges[i] >= 0 && meshData.edges[i] < 283);
    assert.ok(meshData.edges[i + 1] >= 0 && meshData.edges[i + 1] < 283);
  }

  const quietBrain = mouseApi.createMouseBrain();
  const quietFrame = quietBrain.step(0.05);
  assert.equal(quietFrame.speech, 0);

  const talkBrain = mouseApi.createMouseBrain();
  talkBrain.setPointer(0.4, -0.2);
  talkBrain.setMode('calibrating');
  talkBrain.setSpeechLevel(0.85);
  const talkFrame = talkBrain.step(0.05);
  assert.ok(talkFrame.speech > 0.3, `speech envelope should rise smoothly, got ${talkFrame.speech}`);

  const quietDeformed = mouseApi.deformMesh(meshData, quietFrame);
  const talkDeformed = mouseApi.deformMesh(meshData, talkFrame);
  assert.equal(talkDeformed.length, 283 * 3);
  for (let i = 0; i < talkDeformed.length; i++) {
    assert.ok(Number.isFinite(talkDeformed[i]), `deformed coord ${i} must be finite`);
  }

  // Crown vertices (bone 4) should lift visibly during speech
  const crownIdx = meshData.bones.findIndex((b) => b === 4);
  assert.ok(crownIdx >= 0, 'mesh must include crown bone 4');
  assert.ok(talkDeformed[crownIdx * 3 + 1] > quietDeformed[crownIdx * 3 + 1], 'crown should lift while speaking');
});

test('British gentleman host voice defaults ON, ships all 6 local MP3 clips, and prefers en-GB male voices', () => {
  const store = new Map();
  const sandbox = {
    window: {},
    localStorage: {
      getItem: (k) => (store.has(k) ? store.get(k) : null),
      setItem: (k, v) => store.set(k, String(v)),
    },
  };
  vm.runInNewContext(read('renderer/modules/welcome-audio.js'), sandbox);
  const audio = sandbox.window.ModestyWelcomeAudio;

  assert.equal(audio.VOICE_PROFILE.id, 'bm_george', 'the host must not use a voice made from a real person');
  assert.equal(audio.VOICE_PROFILE.fallbackId, 'bm_lewis');
  assert.equal(audio.VOICE_PROFILE.lang, 'en-GB');
  assert.equal(audio.isVoiceEnabled(), true, 'host voice should default ON');
  assert.equal(audio.toggleVoiceEnabled(), false);
  assert.equal(store.get(audio.VOICE_ON_KEY), '0');
  assert.equal(audio.toggleVoiceEnabled(), true);
  assert.equal(store.get(audio.VOICE_ON_KEY), '1');

  // Mechanical clicks stay quiet by default
  assert.equal(audio.isEnabled(), false, 'instrument clicks should default OFF');

  // All 6 bundled local British gentleman clips exist and are non-empty
  for (const plate of welcomeApi.PLATES) {
    assert.ok(audio.getScript(plate).length > 20, `script missing for ${plate}`);
    const relUrl = audio.CLIP_URLS[plate];
    assert.ok(relUrl, `clip url missing for ${plate}`);
    const fullPath = path.join(DESKTOP, 'renderer', relUrl);
    assert.ok(fs.existsSync(fullPath), `missing bundled voice clip: ${relUrl}`);
    assert.ok(fs.statSync(fullPath).size > 10000, `voice clip too small: ${relUrl}`);
  }

  // Browser speechSynthesis fallback prefers en-GB male voice
  const picked = audio.pickBritishSpeechVoice([
    { name: 'Samantha', lang: 'en-US' },
    { name: 'Google UK English Female', lang: 'en-GB' },
    { name: 'Daniel', lang: 'en-GB' },
  ]);
  assert.equal(picked?.name, 'Daniel');
  assert.equal(typeof audioApi.speakPlate, 'function');
});

test('commissioning host floats center-stage with zero side-box well', () => {
  const js = read('renderer/modules/welcome-experience.js');
  const css = read('renderer/styles/overlays.css');
  assert.match(js, /comm-host-hero/);
  assert.match(js, /comm-host-speech/);
  assert.doesNotMatch(js, /comm-specimen-well/, 'host must not be boxed inside a side well');
  assert.doesNotMatch(js, /comm-specimen-col/, 'host must not live in a side column');
  assert.doesNotMatch(css, /comm-specimen-well/, 'side well CSS must be removed');
});

test('commissioning builders produce valid policy patches, scope picks, starters, and idempotent USER.md merges', () => {
  assert.deepEqual(welcomeApi.PLATES, ['intro', 'purpose', 'boundaries', 'voice_devices', 'engine', 'commission']);

  const ro = welcomeApi.buildPolicyPatch('read_only');
  assert.equal(ro.write_file, 'deny');
  assert.equal(ro.exec_command, 'deny');

  const cf = welcomeApi.buildPolicyPatch('confirm');
  assert.equal(cf.write_file, 'confirm');
  assert.equal(cf.exec_command, 'confirm');

  const ho = welcomeApi.buildPolicyPatch('hands_on');
  assert.equal(ho.write_file, 'auto');
  assert.equal(ho.auto_apply_verified_diff, true);
  assert.equal(ho.exec_command, 'confirm', 'editing files on its own must not include commands');
  assert.equal(ho.plugin_tool, 'confirm', 'editing files on its own must not include plugins');
  assert.equal(ho.send_message, 'confirm');
  for (const patch of [ro, cf, ho]) {
    assert.ok(!('auto_approve' in patch), 'auto_approve also turns on commands and plugins');
  }

  assert.equal(welcomeApi.pickRecommendedScope(['finances'], []), 'accounting');
  assert.equal(welcomeApi.pickRecommendedScope(['writing'], ['private_records']), 'accounting');
  assert.equal(welcomeApi.pickRecommendedScope(['home'], []), 'personal');
  assert.equal(welcomeApi.pickRecommendedScope(['code'], []), 'code');

  const starters = welcomeApi.buildPersonalizedStarters(['writing', 'finances'], 'plain');
  assert.equal(starters.length, 2);
  assert.equal(starters[0].id, 'writing');
  assert.equal(starters[1].id, 'finances');

  const existing = '# User Profile\n\n- Manual note: keep this line.\n';
  const merged1 = welcomeApi.buildUserProfileMarkdown(existing, {
    userName: 'Sam',
    userRole: 'CPA and small firm owner',
    useCases: ['finances', 'writing'],
    todayGoal: 'Review Q4 spreadsheets',
    comfortTier: 'confirm',
    guardrails: ['offline_first', 'private_records'],
    offLimits: 'Client tax returns',
    outputMode: 'plain',
    deviceMode: 'pc_and_phone',
  });
  assert.match(merged1, /Manual note: keep this line\./);
  assert.match(merged1, /Preferred name: Sam/);
  assert.match(merged1, /Strictly off-limits: Client tax returns/);
  assert.match(merged1, /Plain English \(STE-100\)/);

  const merged2 = welcomeApi.buildUserProfileMarkdown(merged1, {
    userName: 'Sam W.',
    useCases: ['code'],
    comfortTier: 'hands_on',
    guardrails: ['backups_first'],
    outputMode: 'technical',
    deviceMode: 'multi_device',
  });
  assert.match(merged2, /Manual note: keep this line\./);
  assert.match(merged2, /Preferred name: Sam W\./);
  assert.doesNotMatch(merged2, /Preferred name: Sam\n/);
  assert.equal((merged2.match(/modesty-commissioning:begin/g) || []).length, 1);
});

test('commissioning modules load in classic browser vm context and contain zero em dashes', () => {
  const files = [
    'renderer/modules/obsidian-mouse-mesh.js',
    'renderer/modules/obsidian-mouse-stage.js',
    'renderer/modules/welcome-audio.js',
    'renderer/modules/welcome-experience.js',
    'tests/welcome-experience.test.mjs',
  ];
  for (const rel of files) {
    assert.doesNotMatch(read(rel), /\u2014/, `${rel} must contain zero em dashes`);
  }

  const sandbox = {
    window: {},
    document: {
      getElementById: () => null,
      querySelector: () => null,
      addEventListener: () => {},
      body: { dataset: { theme: 'instrument', activeView: 'chat' } },
      documentElement: { dataset: { theme: 'instrument' } },
    },
    localStorage: { getItem: () => null, setItem: () => {}, removeItem: () => {} },
    console,
    setTimeout,
    clearTimeout,
  };
  vm.runInNewContext(read('renderer/modules/obsidian-mouse-mesh.js'), sandbox);
  vm.runInNewContext(read('renderer/modules/obsidian-mouse-stage.js'), sandbox);
  vm.runInNewContext(read('renderer/modules/welcome-audio.js'), sandbox);
  vm.runInNewContext(read('renderer/modules/welcome-experience.js'), sandbox);
  assert.equal(sandbox.window.ModestyObsidianMouseMesh?.vertexCount, 283);
  assert.equal(typeof sandbox.window.ModestyObsidianMouse?.createStage, 'function');
  assert.equal(typeof sandbox.window.ModestyWelcomeAudio?.speakPlate, 'function');
  assert.equal(typeof sandbox.window.StudioModules?.WelcomeExperience?.open, 'function');
});

const PROFILE_SAVED = 'modesty_commissioning_profile_v1';

function loadWelcome({ responses = {}, wizard = null } = {}) {
  const calls = [];
  const store = new Map([['modesty_welcome_completed', '1']]);
  const sandbox = {
    window: { StudioModules: wizard ? { SetupWizard: wizard } : {} },
    document: { getElementById: () => null, querySelector: () => null, addEventListener: () => {} },
    localStorage: {
      getItem: (k) => (store.has(k) ? store.get(k) : null),
      setItem: (k, v) => store.set(k, String(v)),
      removeItem: (k) => store.delete(k),
    },
    console,
    setTimeout,
    clearTimeout,
  };
  vm.runInNewContext(read('renderer/modules/welcome-experience.js'), sandbox);
  const host = {
    apiFetch: async (url, opts = {}) => {
      const key = `${opts.method || 'GET'} ${url}`;
      calls.push({ key, body: opts.body ? JSON.parse(opts.body) : null });
      const reply = responses[key] ?? [200, {}];
      if (reply === 'offline') throw new Error('offline');
      const [status, body] = reply;
      return {
        ok: status < 400,
        status,
        json: async () => (typeof body === 'string' ? JSON.parse(body) : body),
        text: async () => (typeof body === 'string' ? body : JSON.stringify(body)),
      };
    },
  };
  return { welcome: sandbox.window.StudioModules.WelcomeExperience, host, calls, store };
}

test('saving stores the permission choice first and adds to the existing USER.md', async () => {
  const { welcome, host, calls, store } = loadWelcome({
    responses: { 'GET /api/memory': [200, { user: '# User Profile\n\n- Keep me.\n' }] },
  });
  await welcome.init(host);
  assert.equal(await welcome.commitCommissioning(), true);
  const posts = calls.filter((c) => c.key.startsWith('POST'));
  assert.deepEqual(posts.map((c) => c.key), ['POST /api/settings', 'POST /api/memory']);
  assert.match(posts[1].body.user, /- Keep me\./);
  assert.ok(store.has(PROFILE_SAVED));
});

test('a profile that cannot be read is never overwritten, and the screen says so', async () => {
  for (const bad of [[500, 'boom'], [200, 'not json'], [200, {}], 'offline']) {
    const { welcome, host, calls, store } = loadWelcome({ responses: { 'GET /api/memory': bad } });
    await welcome.init(host);
    assert.equal(await welcome.commitCommissioning(), false);
    assert.ok(!calls.some((c) => c.key === 'POST /api/memory'), `USER.md was overwritten after ${bad}`);
    assert.match(welcome.getState().saveError, /could not be read, so it was left unchanged/);
    assert.equal(welcome.getState().saving, false);
    assert.ok(!store.has(PROFILE_SAVED));
  }
});

test('a permission choice that is not saved is reported and stops the rest', async () => {
  const cases = [[[403, 'locked by your firm'], /permission choice.*locked by your firm/], ['offline', /did not answer/]];
  for (const [bad, message] of cases) {
    const { welcome, host, calls } = loadWelcome({ responses: { 'POST /api/settings': bad } });
    await welcome.init(host);
    assert.equal(await welcome.commitCommissioning(), false);
    assert.match(welcome.getState().saveError, message);
    assert.ok(!calls.some((c) => c.key === 'POST /api/memory'));
  }
});

test('first run offers Free and Pro as separate choices, with Free as the default', async () => {
  assert.deepEqual(welcomeApi.RUN_MODES.map((m) => m.id), ['free_local', 'pro_hosted']);
  let pro = null;
  let opened = null;
  const wizard = {
    getProClientState: () => pro,
    open: async (opts) => { opened = opts; },
    disconnectPro: async () => { pro = null; },
  };
  const { welcome, host } = loadWelcome({ wizard });
  await welcome.init(host);
  assert.equal(welcome.getState().runMode, 'free_local');
  await welcome.continueFromRunMode();
  assert.equal(welcome.getState().plate, 'engine');
  assert.equal(opened, null, 'Free never asks for a key');

  pro = { active: true };
  await welcome.continueFromRunMode();
  assert.equal(pro, null, 'choosing Free disconnects a connected Pro gateway');
});

test('first run keeps the message for a machine that fits no model pack', async () => {
  const message = 'No downloadable model pack fits this machine.';
  const { welcome, host } = loadWelcome({
    responses: {
      'GET /api/setup/recommendations?refresh=0': [200, { hardware: { gpus: [] }, packs: [], no_fit_message: message }],
    },
  });
  await welcome.init(host);
  await welcome.continueFromRunMode();
  for (let i = 0; i < 20 && !welcome.getState().hardware; i += 1) await new Promise((r) => setTimeout(r, 5));
  assert.equal(welcome.getState().noFitMessage, message);
  assert.match(read('renderer/modules/welcome-experience.js'), /comm-empty-box">\$\{esc\(state\.noFitMessage \|\|/);
});

test('the boundaries step calls its promises instructions, not locks', () => {
  const js = read('renderer/modules/welcome-experience.js');
  assert.doesNotMatch(js, /Strict offline boundary|Private records isolation|Standing Guardrails/);
  assert.match(js, /They are not technical locks/);
  for (const g of welcomeApi.GUARDRAILS) assert.match(g.sub, /^Tells Modesty to /);
});
