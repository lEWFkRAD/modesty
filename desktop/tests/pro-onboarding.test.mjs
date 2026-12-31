import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';

const REPO_ROOT = path.resolve(import.meta.dirname, '..', '..');
const WIZARD_PATH = path.join(REPO_ROOT, 'desktop', 'renderer', 'modules', 'setup-wizard.js');

function createMockDom() {
  const byId = new Map();
  const listeners = new Map();

  function makeElement(id, tag = 'div') {
    const classes = new Set();
    const el = {
      id,
      tagName: tag.toUpperCase(),
      _innerHTML: '',
      textContent: '',
      value: '',
      disabled: false,
      dataset: {},
      classList: {
        add: (...c) => c.forEach((x) => classes.add(x)),
        remove: (...c) => c.forEach((x) => classes.delete(x)),
        contains: (c) => classes.has(c),
      },
      setAttribute() {},
      addEventListener(evt, fn) {
        if (!listeners.has(el)) listeners.set(el, {});
        listeners.get(el)[evt] = fn;
      },
      click() {
        const fn = listeners.get(el)?.click;
        if (fn) return fn({ target: el });
      },
      focus() {},
      contains: () => false,
      querySelectorAll(sel) {
        return el._queryAll ? el._queryAll(sel) : [];
      },
      get innerHTML() {
        return el._innerHTML;
      },
      set innerHTML(val) {
        el._innerHTML = String(val || '');
        // Extract child elements by id so test can interact with rendered buttons/inputs.
        const idMatches = [...el._innerHTML.matchAll(/id="([^"]+)"/g)];
        for (const m of idMatches) {
          const cid = m[1];
          if (!byId.has(cid)) byId.set(cid, makeElement(cid));
        }
        // Extract data-setup-plan buttons for plan choice clicks.
        const planButtons = [];
        for (const m of el._innerHTML.matchAll(/data-setup-plan="([^"]+)"/g)) {
          const b = makeElement('', 'button');
          b.dataset.setupPlan = m[1];
          planButtons.push(b);
        }
        el._queryAll = (sel) => (sel === '[data-setup-plan]' ? planButtons : []);
      },
    };
    if (id) byId.set(id, el);
    return el;
  }

  const body = makeElement('document-body', 'body');
  body.appendChild = (node) => {
    if (node.id) byId.set(node.id, node);
    return node;
  };

  const storage = new Map();
  const localStorage = {
    getItem: (k) => (storage.has(k) ? storage.get(k) : null),
    setItem: (k, v) => storage.set(k, String(v)),
    removeItem: (k) => storage.delete(k),
  };

  const document = {
    body,
    activeElement: null,
    getElementById: (id) => byId.get(id) || null,
    createElement: (tag) => makeElement('', tag),
  };

  return { document, localStorage, byId };
}

function loadWizard(dom, modules = {}) {
  const code = fs.readFileSync(WIZARD_PATH, 'utf8');
  const sandbox = {
    window: { StudioModules: { ...modules } },
    document: dom.document,
    localStorage: dom.localStorage,
    URL: { createObjectURL: () => 'blob:mock', revokeObjectURL: () => {} },
    setTimeout,
    clearTimeout,
    AbortController,
    fetch: async () => {
      throw new Error('unexpected global fetch');
    },
  };
  vm.runInNewContext(code, sandbox, { filename: 'setup-wizard.js' });
  return sandbox.window.StudioModules.SetupWizard;
}

test('MOD-1150: first-run defaults to Free Local and leaves local path intact', async () => {
  const dom = createMockDom();
  const wizard = loadWizard(dom);
  let loadedRecs = false;

  await wizard.init({
    apiFetch: async (url) => {
      if (url.startsWith('/api/setup/status')) {
        return { ok: true, json: async () => ({ first_run_needed: true, engine_running: false }) };
      }
      if (url.startsWith('/api/status')) {
        return { ok: true, json: async () => ({ basalt: { reachable: false, loaded: false } }) };
      }
      if (url.startsWith('/api/setup/recommendations')) {
        loadedRecs = true;
        return {
          ok: true,
          json: async () => ({
            hardware: { gpus: [], ram: { total_mib: 16384 }, disk: { free_bytes: 50e9 }, cpu: { model: 'Test CPU', logical_cores: 8 } },
            packs: [],
          }),
        };
      }
      return { ok: false, status: 404, json: async () => ({}) };
    },
  });

  assert.equal(wizard.isOpen(), true);
  assert.equal(wizard.getState().step, 'plan');
  assert.equal(wizard.getState().planChoice, 'free_local');
  const bodyHtml = dom.byId.get('setup-wizard-body').innerHTML;
  assert.match(bodyHtml, /Run Locally on This Computer/);
  assert.match(bodyHtml, /Free · Default/);
  assert.match(bodyHtml, /Connect Modesty Pro \(Hosted\)/);

  // Clicking continue with default Free Local proceeds straight to MOD-871 hardware recommendations.
  await dom.byId.get('setup-plan-continue-btn').click();
  assert.equal(wizard.getState().step, 'select');
  assert.equal(loadedRecs, true);
});

test('A machine that fits no pack sees what else to connect, and cannot start a download', async () => {
  const dom = createMockDom();
  const wizard = loadWizard(dom);
  let noFitMessage = 'No downloadable model pack fits this machine. Connect <another> server.';
  await wizard.init({
    apiFetch: async (url) => {
      if (url.startsWith('/api/setup/recommendations')) {
        return {
          ok: true,
          json: async () => ({
            hardware: { gpus: [], ram: { total_mib: 16384 }, disk: { free_bytes: 50e9 }, cpu: { model: 'CPU', logical_cores: 8 } },
            packs: [{ compatible: false, recommended: false, fit_reason: 'Requires a GPU.', pack: { pack_id: 'pack-a', display_name: 'Pack A' } }],
            matched_tier: { tier_id: 'fallback', tier_note: 'Tier note text.' },
            no_fit_message: noFitMessage,
          }),
        };
      }
      return { ok: true, json: async () => ({ first_run_needed: false }) };
    },
  });

  await wizard.open({ step: 'select' });
  let html = dom.byId.get('setup-wizard-body').innerHTML;
  assert.match(html, /No downloadable model pack fits this machine\. Connect &lt;another&gt; server\./);
  assert.doesNotMatch(html, /CPU fallback/);
  assert.doesNotMatch(html, /Tier note text/, 'the message replaces the tier note');
  assert.doesNotMatch(dom.byId.get('setup-wizard-foot').innerHTML, /setup-install-btn/);

  // A gateway that sends no message still gets a plain sentence.
  noFitMessage = undefined;
  await wizard.open({ step: 'select' });
  html = dom.byId.get('setup-wizard-body').innerHTML;
  assert.match(html, /No compatible model packs were found for this machine\./);
});

test('Where no model fits, the setup window offers a model over the internet', async () => {
  const dom = createMockDom();
  let mounted = null;
  let inUse = false;
  let status = null;
  const wizard = loadWizard(dom, {
    OpenRouterConnect: { mount: (_el, opts) => { mounted = opts; }, setStatus: (m) => { status = m; }, inUse: () => inUse },
  });
  let compatible = false;
  await wizard.init({
    apiFetch: async (url) => ({
      ok: true,
      json: async () => {
        if (url === '/api/models') return { active_model: 'm', routers: { openrouter: false } };
        if (!url.startsWith('/api/setup/recommendations')) return { first_run_needed: false };
        return {
          hardware: { gpus: [], ram: { total_mib: 16384 }, disk: { free_bytes: 50e9 }, cpu: { model: 'CPU', logical_cores: 8 } },
          packs: [{ compatible, recommended: compatible, fit_reason: '', pack: { pack_id: 'pack-a', display_name: 'Pack A' } }],
          no_fit_message: compatible ? undefined : 'No model fits.',
        };
      },
    }),
  });
  const html = (id) => dom.byId.get(id).innerHTML;

  await wizard.open({ step: 'select' });
  assert.equal(status.active_model, 'm');
  assert.match(html('setup-wizard-body'), /A model over the internet/);
  assert.equal(mounted.needed, true);
  assert.doesNotMatch(html('setup-wizard-foot'), /Start Chatting/);
  inUse = true;
  mounted.onChange();
  assert.match(html('setup-wizard-foot'), /Start Chatting/);

  // A computer with a fitting model keeps its own way.
  compatible = true;
  mounted = null;
  await wizard.open({ step: 'select' });
  assert.equal(mounted, null);
  assert.doesNotMatch(html('setup-wizard-body'), /A model over the internet/);
});

test('MOD-1150: Pro activation exchanges key, hides raw gateway token, and handles revocation with free fallback', async () => {
  const dom = createMockDom();
  const wizard = loadWizard(dom);
  const SECRET_GW_TOKEN = 'super-secret-hosted-gw-token-987654321';
  let appliedGateway = null;
  let clearedGateway = false;
  let keyRevoked = false;

  await wizard.init({
    apiFetch: async (url) => {
      if (url === '/api/health') {
        return { ok: true, json: async () => ({ status: 'ok' }) };
      }
      if (url.startsWith('/api/setup/recommendations')) {
        return { ok: true, json: async () => ({ hardware: { gpus: [], ram: { total_mib: 16384 }, disk: { free_bytes: 50e9 }, cpu: { model: 'CPU', logical_cores: 8 } }, packs: [] }) };
      }
      return { ok: true, json: async () => ({ first_run_needed: false }) };
    },
    rawFetch: async (_url, opts) => {
      const payload = JSON.parse(opts.body);
      if (keyRevoked) {
        return {
          ok: false,
          status: 403,
          json: async () => ({
            ok: false,
            code: 'key_revoked',
            message: 'This Modesty Pro activation key has been deactivated.',
            fallback: 'free_local',
          }),
        };
      }
      assert.equal(payload.activation_key, 'MPRO-TEST-1111-2222-3333');
      return {
        ok: true,
        status: 200,
        json: async () => ({
          ok: true,
          customer_id: 'pilot-firm',
          display_name: 'Pilot Firm',
          mode: 'hosted',
          tier: 'pro',
          gateway_url: 'https://pilot-firm.modesty.onyxisystems.com',
          gateway_token: SECRET_GW_TOKEN,
        }),
      };
    },
    applyProGateway: async (cfg) => {
      appliedGateway = cfg;
    },
    clearProGateway: async () => {
      clearedGateway = true;
    },
    pollStatus: async () => true,
  });

  await wizard.open({ step: 'pro_activate' });
  dom.byId.get('setup-pro-key-input').value = 'MPRO-TEST-1111-2222-3333';
  await dom.byId.get('setup-pro-submit-btn').click();

  assert.equal(wizard.getState().step, 'pro_ready');
  assert.equal(appliedGateway.gatewayUrl, 'https://pilot-firm.modesty.onyxisystems.com');
  assert.equal(appliedGateway.gatewayToken, SECRET_GW_TOKEN);

  // Critical MOD-1150 security check: raw gateway_token must NEVER appear in the DOM or saved Pro metadata.
  const readyHtml = dom.byId.get('setup-wizard-body').innerHTML;
  assert.ok(!readyHtml.includes(SECRET_GW_TOKEN), 'gateway token must never be rendered in UI');
  assert.match(readyHtml, /Hosted Gateway Healthy/);
  assert.ok(
    !JSON.stringify(wizard.getProClientState()).includes(SECRET_GW_TOKEN),
    'gateway token must not be stored in plain Pro metadata'
  );

  // Deactivated key flow produces plain explanation and a 1-click path back to Free local setup.
  wizard.openProDeactivated('Your Pro key was revoked.');
  assert.equal(wizard.getState().step, 'pro_deactivated');
  assert.match(dom.byId.get('setup-wizard-body').innerHTML, /Your Pro key was revoked/);
  await dom.byId.get('setup-deact-free-btn').click();
  assert.equal(clearedGateway, true);
  assert.equal(wizard.getProClientState(), null);
  assert.equal(wizard.getState().step, 'select');

  // Re-trying a revoked key on pro_activate shows plain error + fallback button.
  keyRevoked = true;
  await wizard.open({ step: 'pro_activate' });
  dom.byId.get('setup-pro-key-input').value = 'MPRO-TEST-1111-2222-3333';
  await dom.byId.get('setup-pro-submit-btn').click();
  assert.equal(wizard.getState().step, 'pro_activate');
  assert.equal(wizard.getState().errorCode, 'key_revoked');
  assert.match(dom.byId.get('setup-wizard-body').innerHTML, /Switch to Free Local Setup/);
});

test('Setup wizard previews the guide, but not when the welcome screen opened it', async () => {
  const dom = createMockDom();
  const wizard = loadWizard(dom, {
    WelcomeExperience: { isOpen: () => false },
    OnboardingGuide: {
      renderWalkthroughStep: (track) => `<p>tour for ${track}</p>`,
      bindWalkthroughStep() {},
    },
  });
  await wizard.init({
    apiFetch: async () => ({
      ok: true,
      json: async () => ({
        hardware: { gpus: [], ram: { total_mib: 16384 }, disk: { free_bytes: 50e9 }, cpu: { model: 'CPU', logical_cores: 8 } },
        packs: [],
      }),
    }),
  });
  assert.equal(wizard.isOpen(), false, 'the welcome screen owns the first launch');

  await wizard.open();
  await dom.byId.get('setup-plan-continue-btn').click();
  assert.match(dom.byId.get('setup-wizard-foot').innerHTML, /setup-preview-guide-btn/);
  dom.byId.get('setup-preview-guide-btn').click();
  assert.equal(wizard.getState().step, 'tour');
  const tourHtml = dom.byId.get('setup-wizard-body').innerHTML;
  assert.match(tourHtml, /tour for first-timer/);
  assert.doesNotMatch(tourHtml, /setup-step-item done/, 'a preview must not mark setup steps as done');
  wizard.close({ rememberDismiss: false });

  let closed = 0;
  await wizard.open({ onClose: () => { closed += 1; } });
  await dom.byId.get('setup-plan-continue-btn').click();
  assert.equal(wizard.getState().step, 'select');
  assert.doesNotMatch(dom.byId.get('setup-wizard-foot').innerHTML, /setup-preview-guide-btn/);
  wizard.close({ rememberDismiss: true });
  assert.equal(closed, 1);
});
