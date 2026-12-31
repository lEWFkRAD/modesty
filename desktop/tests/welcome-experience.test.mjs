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

const welcomeApi = require(path.join(DESKTOP, 'renderer/modules/welcome-experience.js'));

function read(rel) {
  return fs.readFileSync(path.join(DESKTOP, rel), 'utf8');
}

test('commissioning host floats center-stage with zero side-box well', () => {
  const js = read('renderer/modules/welcome-experience.js');
  const css = read('renderer/styles/overlays.css');
  assert.match(js, /comm-host-hero/);
  assert.doesNotMatch(js, /comm-specimen-well/, 'host must not be boxed inside a side well');
  assert.doesNotMatch(js, /comm-specimen-col/, 'host must not live in a side column');
  assert.doesNotMatch(css, /comm-specimen-well/, 'side well CSS must be removed');
});

test('the welcome screen is a plain form: no 3D figure, no voice or replay controls, no speech or sounds', () => {
  const js = read('renderer/modules/welcome-experience.js');
  const html = read('renderer/index.html');
  const css = read('renderer/styles/overlays.css');
  assert.doesNotMatch(html, /obsidian-mouse/, 'the 3D figure must not be loaded');
  assert.doesNotMatch(html, /welcome-audio/, 'the voice module must not be loaded');
  assert.ok(!fs.existsSync(path.join(DESKTOP, 'renderer/modules/welcome-audio.js')));
  assert.ok(!fs.existsSync(path.join(DESKTOP, 'renderer/assets/voice')), 'no voice clips are shipped');
  assert.doesNotMatch(js, /ModestyWelcomeAudio/);
  assert.ok(!fs.existsSync(path.join(DESKTOP, 'renderer/modules/obsidian-mouse-stage.js')));
  assert.ok(!fs.existsSync(path.join(DESKTOP, 'renderer/modules/obsidian-mouse-mesh.js')));
  for (const gone of [/comm-mouse-stage/, /comm-voice-btn/, /comm-replay-btn/, /comm-voice-led/, /ObsidianMouse/]) {
    assert.doesNotMatch(js, gone);
    assert.doesNotMatch(css, gone);
  }
  assert.doesNotMatch(js, /speakPlate|ModestyWelcomeAudio\?\.play|toggleVoiceEnabled/, 'the welcome screen must stay silent');
  assert.match(js, /<h1 class="comm-host-line" id="comm-plate-heading"><\/h1>\s*<p class="comm-host-lead" id="comm-plate-lead"><\/p>/);
  for (const plate of welcomeApi.PLATES) {
    const h = welcomeApi.getPlateHeading(plate);
    assert.ok(h.title.length > 8 && h.title.length <= 48, `heading for ${plate} must be short: ${h.title}`);
    assert.ok(h.lead.length > 10 && h.lead.length <= 110, `line under the heading for ${plate}: ${h.lead}`);
  }
});

test('the main welcome button keeps its fill when the Flat button style removes the gradient', () => {
  const depth = read('renderer/styles/depth.css');
  const rule = depth.match(/html body\[data-theme\] \.comm-key-primary \{([^}]*)\}/);
  assert.ok(rule, 'Depth must style .comm-key-primary');
  assert.match(rule[1], /background-color:\s*var\(--accent\)/);
  assert.match(depth, /body\[data-button-style="flat"\] \{ --depth-gloss: none; \}/);
  // Instrument's main buttons are gradient-only in m01.css; Flat must give them a fill.
  assert.match(read('renderer/styles/m01.css'), /body\[data-theme="instrument"\] \.btn-primary, body\[data-theme="instrument"\] \.send-btn \{\s*background: linear-gradient/);
  assert.match(depth, /body\[data-theme="instrument"\]\[data-button-style="flat"\] :is\(\.btn-primary, \.send-btn\) \{ background-color: var\(--accent\); \}/);
  assert.match(depth, /body\[data-theme="instrument"\]\[data-button-style="flat"\] \.send-btn\.streaming \{ background-color: var\(--stop\); \}/);
});

test('commissioning builders produce valid policy patches, scope picks, starters, and idempotent USER.md merges', () => {
  assert.deepEqual(welcomeApi.PLATES, ['intro', 'purpose', 'boundaries', 'voice_devices', 'engine', 'abilities', 'commission']);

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
  vm.runInNewContext(read('renderer/modules/welcome-experience.js'), sandbox);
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

test('first run picks the recommended model that fits, from the field the gateway sends', async () => {
  // The gateway's own source names the field, so the two cannot drift apart unnoticed.
  const gateway = fs.readFileSync(path.join(DESKTOP, '../crates/modesty-gateways/src/routes/setup.rs'), 'utf8');
  const field = gateway.match(/"(\w+)": report\.packs/)[1];
  const pack = (pack_id, compatible, recommended) => ({ compatible, recommended, pack: { pack_id, display_name: pack_id } });
  const { welcome, host } = loadWelcome({
    responses: {
      'GET /api/setup/recommendations?refresh=0': [200, {
        hardware: { gpus: [] },
        [field]: [pack('too-big', false, true), pack('fits', true, false), pack('fits-best', true, true)],
        no_fit_message: null,
      }],
    },
  });
  await welcome.init(host);
  await welcome.continueFromRunMode();
  for (let i = 0; i < 20 && !welcome.getState().hardware; i += 1) await new Promise((r) => setTimeout(r, 5));
  assert.equal(welcome.getState().packs.length, 3);
  assert.equal(welcome.getState().selectedPackId, 'fits-best');
});

test('the boundaries step calls its promises instructions, not locks', () => {
  const js = read('renderer/modules/welcome-experience.js');
  assert.doesNotMatch(js, /Strict offline boundary|Private records isolation|Standing Guardrails/);
  assert.match(js, /They are not technical locks/);
  for (const g of welcomeApi.GUARDRAILS) assert.match(g.sub, /^Tells Modesty to /);
});

test('every phone pairing code is shown large enough to scan', () => {
  // A relay pairing code is 81 squares wide with its border, so 320px gives each about 4px.
  const shown = {
    welcome: read('renderer/styles/overlays.css').match(/\.comm-qr-img \{\s*width: (\d+)px/),
    'setup wizard': read('renderer/modules/setup-wizard.js').match(/class="setup-pairing-qr"[^>]* width="(\d+)"/),
    settings: read('renderer/index.html').match(/id="pairing-qr"[^>]* width="(\d+)"/),
  };
  for (const [place, found] of Object.entries(shown)) {
    assert.ok(found && Number(found[1]) >= 320, `${place}: ${found?.[1]}px`);
  }
});

test('a setup page opens at its top, and stays put when it only redraws', () => {
  const js = read('renderer/modules/welcome-experience.js');
  const go = js.slice(js.indexOf('function goToPlate('), js.indexOf('function open('));
  assert.match(go, /if \(box && state\.plate !== plate\) box\.scrollTop = 0;\s*state\.plate = plate;/);
  assert.equal(js.match(/scrollTop/g).length, 1, 'a redraw of the same page must not move it');
});
