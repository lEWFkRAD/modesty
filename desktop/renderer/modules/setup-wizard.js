/* Modesty Desktop - First-Run Setup Wizard (Zero-Build, Accessible)
 * - Inspects hardware via GET /api/setup/recommendations
 * - Displays compatible model packs from dataset (never hardcoded) with plain-language tradeoffs
 * - Downloads from public Hugging Face, verifies SHA-256, starts the model via POST /api/setup/install
 * - Streams progress via GET /api/setup/progress/{job_id} (SSE with JSON polling fallback)
 * - Embeds dual-track 'While You Wait' briefing during download and Step 4 interactive walkthrough
 * - Integrates with window.StudioModules.ModalManager, OnboardingGuide, and hasActiveModalForDrop
 */
(() => {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const DISMISS_KEY = 'modesty_setup_dismissed';
  const PRO_STATE_KEY = 'modesty_pro_client_state';
  const DEFAULT_PRO_ACTIVATE_ORIGIN = 'https://modesty.onyxisystems.com';

  const STEPS = [
    { id: 'select', num: '1', label: 'Model Pack' },
    { id: 'progress', num: '2', label: 'Install & Verify' },
    { id: 'ready', num: '3', label: 'Ready & Pair' },
    { id: 'tour', num: '4', label: 'Quick Tour' },
  ];

  const state = {
    host: null,
    open: false,
    step: 'plan', // 'plan' | 'pro_activate' | 'pro_ready' | 'pro_deactivated' | 'select' | 'progress' | 'ready' | 'tour'
    planChoice: 'free_local', // 'free_local' (default) | 'pro_hosted'
    guideTrack: 'first-timer', // 'first-timer' | 'experienced'
    loading: false,
    error: '',
    errorCode: '',
    hardware: null,
    matchedTier: null,
    datasetVersion: '',
    offlineFallback: false,
    packs: [],
    noFitMessage: '',
    selectedPackId: '',
    jobId: '',
    job: null,
    pairing: null,
    pairingSvgUrl: '',
    proActivating: false,
    proServerOrigin: '',
    proClient: null,
    proHealth: null,
    proDeactivatedReason: '',
    pollTimer: null,
    sseAbort: null,
  };

  function readSavedProState() {
    try {
      const raw = localStorage.getItem(PRO_STATE_KEY);
      if (!raw) return null;
      const parsed = JSON.parse(raw);
      if (parsed && parsed.active && parsed.gatewayUrl) return parsed;
    } catch {}
    return null;
  }

  function writeSavedProState(proObj) {
    try {
      if (proObj) localStorage.setItem(PRO_STATE_KEY, JSON.stringify(proObj));
      else localStorage.removeItem(PRO_STATE_KEY);
    } catch {}
  }

  function el(id) {
    return document.getElementById(id);
  }

  function esc(val) {
    if (window.ModestyUtils?.escHtml) return window.ModestyUtils.escHtml(val);
    return String(val ?? '').replace(/[&<>"']/g, (c) => ({
      '&': '&amp;',
      '<': '&lt;',
      '>': '&gt;',
      '"': '&quot;',
      "'": '&#39;',
    }[c]));
  }

  function formatGib(mib) {
    const n = Number(mib) || 0;
    return `${(n / 1024).toFixed(1)} GiB`;
  }

  function formatBytes(bytes) {
    const n = Number(bytes) || 0;
    if (n >= 1024 ** 3) return `${(n / (1024 ** 3)).toFixed(2)} GiB`;
    if (n >= 1024 ** 2) return `${(n / (1024 ** 2)).toFixed(1)} MiB`;
    if (n >= 1024) return `${(n / 1024).toFixed(0)} KiB`;
    return `${n} B`;
  }

  function stopTracking() {
    if (state.pollTimer) {
      clearTimeout(state.pollTimer);
      state.pollTimer = null;
    }
    if (state.sseAbort) {
      state.sseAbort.abort();
      state.sseAbort = null;
    }
  }

  function revokePairingSvg() {
    if (state.pairingSvgUrl) {
      try { URL.revokeObjectURL(state.pairingSvgUrl); } catch {}
      state.pairingSvgUrl = '';
    }
  }

  function renderStepBar(activeStepId) {
    const activeIdx = Math.max(0, STEPS.findIndex((s) => s.id === activeStepId));
    return `
      <ol class="setup-step-bar" aria-label="Setup steps">
        ${STEPS.map((s, idx) => {
          const cls = idx < activeIdx ? 'done' : (idx === activeIdx ? 'active' : '');
          return `
            <li class="setup-step-item ${cls}" ${idx === activeIdx ? 'aria-current="step"' : ''}>
              <span class="setup-step-num">${esc(s.num)}</span>
              <span class="setup-step-label">${esc(s.label)}</span>
            </li>
          `;
        }).join('')}
      </ol>
    `;
  }

  function ensureModal() {
    let backdrop = el('setup-wizard-backdrop');
    if (backdrop) return backdrop;

    backdrop = document.createElement('div');
    backdrop.id = 'setup-wizard-backdrop';
    backdrop.className = 'nocturne-modal-backdrop hidden';
    backdrop.setAttribute('role', 'dialog');
    backdrop.setAttribute('aria-modal', 'true');
    backdrop.setAttribute('aria-labelledby', 'setup-wizard-title');
    backdrop.innerHTML = `
      <div class="nocturne-modal wide setup-wizard-modal" id="setup-wizard-modal">
        <div class="nocturne-modal-head">
          <div>
            <h3 id="setup-wizard-title">Modesty Setup</h3>
            <div class="nocturne-modal-sub" id="setup-wizard-sub">Choose how you want to run Modesty</div>
          </div>
          <button type="button" class="btn-ghost nocturne-sm" id="setup-wizard-close" aria-label="Close setup wizard">Close</button>
        </div>
        <div class="nocturne-modal-body setup-wizard-body" id="setup-wizard-body"></div>
        <div class="setup-wizard-foot" id="setup-wizard-foot"></div>
      </div>
    `;
    document.body.appendChild(backdrop);

    backdrop.addEventListener('click', (e) => {
      if (e.target === backdrop) close({ rememberDismiss: true });
    });
    el('setup-wizard-close')?.addEventListener('click', () => close({ rememberDismiss: true }));
    return backdrop;
  }

  function renderHardwareSummary() {
    const hw = state.hardware;
    if (!hw) {
      return '<div class="setup-hw-card"><div class="setup-hw-line">Detecting system hardware...</div></div>';
    }
    const gpus = Array.isArray(hw.gpus) && hw.gpus.length > 0
      ? hw.gpus.map((g) => `${g.name} (${formatGib(g.vram_total_mib)} VRAM, ${g.backend})`).join(', ')
      : 'No supported GPU detected';
    const ram = formatGib(hw.ram?.total_mib || 0);
    const freeDisk = formatBytes(hw.disk?.free_bytes || 0);
    const cpu = hw.cpu?.model ? `${hw.cpu.model} (${hw.cpu.logical_cores || 0} threads)` : 'Detected CPU';
    const tierNote = state.matchedTier?.tier_note && !state.noFitMessage
      ? `<div class="setup-tier-note">${esc(state.matchedTier.tier_note)}</div>`
      : '';
    const offlinePill = state.offlineFallback
      ? '<span class="setup-badge warn">Offline cached catalog</span>'
      : '<span class="setup-badge ok">Catalog ready</span>';

    return `
      <div class="setup-hw-card">
        <div class="setup-hw-head">
          <strong>Detected Hardware</strong>
          <div class="setup-hw-pills">
            ${offlinePill}
            ${state.datasetVersion ? `<span class="setup-badge">v${esc(state.datasetVersion)}</span>` : ''}
          </div>
        </div>
        <div class="setup-hw-grid">
          <div class="setup-hw-cell"><span>GPU</span><strong>${esc(gpus)}</strong></div>
          <div class="setup-hw-cell"><span>Memory</span><strong>${esc(ram)} RAM</strong></div>
          <div class="setup-hw-cell"><span>Processor</span><strong>${esc(cpu)}</strong></div>
          <div class="setup-hw-cell"><span>Free Disk</span><strong>${esc(freeDisk)}</strong></div>
        </div>
        ${tierNote}
      </div>
    `;
  }

  function renderPlanStep() {
    const body = el('setup-wizard-body');
    const foot = el('setup-wizard-foot');
    const title = el('setup-wizard-title');
    const sub = el('setup-wizard-sub');
    if (!body || !foot) return;

    if (title) title.textContent = 'Choose Your Modesty Setup';
    if (sub) {
      sub.textContent = 'Modesty is free to run locally on your own computer. Or connect an Onyx-hosted Modesty Pro gateway with an activation key.';
    }

    const isFree = state.planChoice !== 'pro_hosted';
    const isPro = state.planChoice === 'pro_hosted';

    body.innerHTML = `
      <div class="setup-plan-grid" role="radiogroup" aria-label="Modesty setup plan">
        <button type="button" class="setup-pack-card setup-plan-card ${isFree ? 'selected' : ''}" data-setup-plan="free_local" aria-pressed="${isFree ? 'true' : 'false'}">
          <div class="setup-pack-top">
            <span class="setup-pack-name">Run Locally on This Computer</span>
            <span class="setup-badge ok">Free · Default</span>
          </div>
          <div class="setup-pack-note">The model runs on this computer. Nothing is sent to Onyx and you need no account.</div>
          <div class="setup-pack-fit">Includes hardware check, verified Hugging Face model download, local connectors, and phone pairing.</div>
        </button>

        <button type="button" class="setup-pack-card setup-plan-card ${isPro ? 'selected' : ''}" data-setup-plan="pro_hosted" aria-pressed="${isPro ? 'true' : 'false'}">
          <div class="setup-pack-top">
            <span class="setup-pack-name">Connect Modesty Pro (Hosted)</span>
            <span class="setup-badge">Optional Paid Tier</span>
          </div>
          <div class="setup-pack-note">Connect this desktop to your dedicated Onyx-hosted gateway and powered connectors using your Pro activation key.</div>
          <div class="setup-pack-fit">No always-on computer required. You can switch back to free local Modesty at any time.</div>
        </button>
      </div>
    `;

    foot.innerHTML = `
      <button type="button" class="btn-ghost" id="setup-skip-btn">Later</button>
      <button type="button" class="btn-primary" id="setup-plan-continue-btn">${isFree ? 'Continue with Free Local' : 'Continue with Modesty Pro'}</button>
    `;

    body.querySelectorAll('[data-setup-plan]').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.planChoice = btn.dataset.setupPlan === 'pro_hosted' ? 'pro_hosted' : 'free_local';
        renderPlanStep();
      });
    });
    el('setup-skip-btn')?.addEventListener('click', () => close({ rememberDismiss: true }));
    el('setup-plan-continue-btn')?.addEventListener('click', async () => {
      if (state.planChoice === 'pro_hosted') {
        state.step = 'pro_activate';
        state.error = '';
        state.errorCode = '';
        renderProActivateStep();
      } else {
        state.step = 'select';
        await loadRecommendations(false);
      }
    });
  }

  function renderProActivateStep() {
    const body = el('setup-wizard-body');
    const foot = el('setup-wizard-foot');
    const title = el('setup-wizard-title');
    const sub = el('setup-wizard-sub');
    if (!body || !foot) return;

    if (title) title.textContent = 'Activate Modesty Pro';
    if (sub) {
      sub.textContent = 'Enter the activation key from your Modesty Pro signup. Your gateway credentials are exchanged securely and never shown in plain text.';
    }

    const errBlock = state.error
      ? `
        <div class="setup-error-banner" role="alert">
          <div>${esc(state.error)}</div>
          <div style="margin-top:8px;">
            <button type="button" class="btn-ghost nocturne-sm" id="setup-fallback-free-btn">Switch to Free Local Setup</button>
          </div>
        </div>
      `
      : '';

    const defaultServer = state.proServerOrigin || DEFAULT_PRO_ACTIVATE_ORIGIN;
    body.innerHTML = `
      ${errBlock}
      <div class="setup-pro-form">
        <label class="setup-pro-label" for="setup-pro-key-input">Pro Activation Key</label>
        <input
          type="text"
          id="setup-pro-key-input"
          class="setup-pro-input"
          placeholder="MPRO-XXXX-XXXX-XXXX-XXXX"
          autocomplete="off"
          spellcheck="false"
          ${state.proActivating ? 'disabled' : ''}
        />
        <div class="setup-pack-note">Per-customer key issued at Pro signup. Revocable at any time from your subscription.</div>

        <details class="setup-incompat-details" style="margin-top:12px;">
          <summary>Advanced: Activation server URL</summary>
          <div style="padding-top:8px;">
            <input
              type="url"
              id="setup-pro-server-input"
              class="setup-pro-input"
              value="${esc(defaultServer)}"
              placeholder="https://modesty.onyxisystems.com"
              ${state.proActivating ? 'disabled' : ''}
            />
          </div>
        </details>
      </div>
    `;

    foot.innerHTML = `
      <button type="button" class="btn-ghost" id="setup-pro-back-btn" ${state.proActivating ? 'disabled' : ''}>Back to Plan Choice</button>
      <button type="button" class="btn-primary" id="setup-pro-submit-btn" ${state.proActivating ? 'disabled' : ''}>${state.proActivating ? 'Activating...' : 'Activate & Connect'}</button>
    `;

    el('setup-pro-back-btn')?.addEventListener('click', () => {
      state.step = 'plan';
      state.error = '';
      state.errorCode = '';
      renderPlanStep();
    });
    el('setup-fallback-free-btn')?.addEventListener('click', () => switchToFreeLocalSetup());
    el('setup-pro-submit-btn')?.addEventListener('click', () => submitProActivation());
    el('setup-pro-key-input')?.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter') submitProActivation();
    });
  }

  async function submitProActivation() {
    const keyInput = el('setup-pro-key-input');
    const serverInput = el('setup-pro-server-input');
    const rawKey = String(keyInput?.value || '').trim();
    const serverOrigin = String(serverInput?.value || state.proServerOrigin || DEFAULT_PRO_ACTIVATE_ORIGIN)
      .trim()
      .replace(/\/+$/, '');

    if (!rawKey) {
      state.error = 'Enter your Modesty Pro activation key, or switch to Free local setup.';
      state.errorCode = 'missing_key';
      renderProActivateStep();
      return;
    }

    state.proServerOrigin = serverOrigin;
    state.proActivating = true;
    state.error = '';
    state.errorCode = '';
    renderProActivateStep();

    try {
      const endpoint = `${serverOrigin}/api/pro/activate`;
      const fetchFn = state.host?.rawFetch || fetch;
      const res = await fetchFn(endpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ activation_key: rawKey }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok || !data?.ok || !data.gateway_url || !data.gateway_token) {
        state.errorCode = data?.code || `http_${res.status}`;
        state.error = data?.message || data?.error || `Activation failed (HTTP ${res.status}).`;
        state.proActivating = false;
        renderProActivateStep();
        return;
      }

      const proState = {
        active: true,
        mode: 'hosted',
        tier: data.tier || 'pro',
        customerId: data.customer_id || '',
        displayName: data.display_name || 'Modesty Pro',
        gatewayUrl: String(data.gateway_url).replace(/\/+$/, ''),
        activationOrigin: serverOrigin,
        activatedAt: new Date().toISOString(),
      };
      // Persist non-secret Pro client metadata; hand gateway_token directly to host silently.
      // Never render or log gateway_token in the DOM.
      writeSavedProState(proState);
      state.proClient = proState;
      await state.host?.applyProGateway?.({
        gatewayUrl: proState.gatewayUrl,
        gatewayToken: data.gateway_token,
        customerId: proState.customerId,
        displayName: proState.displayName,
        tier: proState.tier,
      });

      // Verify hosted gateway health right away (same health surface as local gateways).
      let healthOk = false;
      let healthStatus = 'unknown';
      try {
        const hRes = await state.host?.apiFetch?.('/api/health');
        if (hRes && hRes.ok) {
          const hJson = await hRes.json().catch(() => ({}));
          healthOk = true;
          healthStatus = hJson.status || 'ok';
        }
      } catch {}
      state.proHealth = { healthy: healthOk, status: healthStatus };
      state.proActivating = false;
      state.step = 'pro_ready';
      renderProReadyStep();
    } catch (err) {
      state.proActivating = false;
      state.errorCode = 'network_error';
      state.error = err?.message || 'Could not reach the Modesty Pro activation server. Check your connection or switch to Free local setup.';
      renderProActivateStep();
    }
  }

  function renderProReadyStep() {
    const body = el('setup-wizard-body');
    const foot = el('setup-wizard-foot');
    const title = el('setup-wizard-title');
    const sub = el('setup-wizard-sub');
    if (!body || !foot) return;

    const pro = state.proClient || readSavedProState() || {};
    const health = state.proHealth || { healthy: true, status: 'ok' };
    if (title) title.textContent = 'Modesty Pro Connected';
    if (sub) {
      sub.textContent = 'Your desktop is connected to your hosted Modesty Pro gateway. Gateway credentials are stored securely and hidden.';
    }

    const healthBadge = health.healthy
      ? '<span class="setup-badge ok">Hosted Gateway Healthy</span>'
      : '<span class="setup-badge warn">Hosted Gateway Connecting</span>';

    body.innerHTML = `
      <div class="setup-ready-card">
        <div class="setup-hw-head">
          <strong>${esc(pro.displayName || 'Modesty Pro')}</strong>
          ${healthBadge}
        </div>
        <div class="setup-ready-meta">
          <div><span>Plan</span><code>Modesty Pro (Hosted)</code></div>
          <div><span>Account</span><code>${esc(pro.customerId || 'pro')}</code></div>
          <div><span>Hosted Gateway</span><code>${esc(pro.gatewayUrl || '')}</code></div>
          <div><span>Credentials</span><code>Stored securely (hidden)</code></div>
        </div>
      </div>
    `;

    foot.innerHTML = `
      <button type="button" class="btn-ghost" id="setup-pro-switch-free-btn">Switch to Free Local</button>
      <button type="button" class="btn-primary" id="setup-pro-finish-btn">Start Chatting</button>
    `;

    el('setup-pro-switch-free-btn')?.addEventListener('click', () => switchToFreeLocalSetup());
    el('setup-pro-finish-btn')?.addEventListener('click', async () => {
      try { localStorage.removeItem(DISMISS_KEY); } catch {}
      await state.host?.pollStatus?.();
      close({ rememberDismiss: false });
      if (!window.StudioModules?.WelcomeExperience?.isOpen?.()) el('msg')?.focus();
    });
  }

  function renderProDeactivatedStep() {
    const body = el('setup-wizard-body');
    const foot = el('setup-wizard-foot');
    const title = el('setup-wizard-title');
    const sub = el('setup-wizard-sub');
    if (!body || !foot) return;

    if (title) title.textContent = 'Modesty Pro Key Deactivated';
    if (sub) {
      sub.textContent = 'Your hosted Pro connection is no longer active. You can enter a new key or switch straight to free local Modesty.';
    }

    const reason = state.proDeactivatedReason
      || 'Your Modesty Pro activation key was revoked or your subscription is no longer active.';

    body.innerHTML = `
      <div class="setup-error-banner" role="alert">${esc(reason)}</div>
      <div class="setup-ready-card">
        <div class="setup-hw-head">
          <strong>Keep using Modesty for free</strong>
          <span class="setup-badge ok">Free Local Available</span>
        </div>
        <div class="setup-pack-note">Free local Modesty runs directly on this computer with no subscription required.</div>
      </div>
    `;

    foot.innerHTML = `
      <button type="button" class="btn-ghost" id="setup-deact-reenter-btn">Enter New Pro Key</button>
      <button type="button" class="btn-primary" id="setup-deact-free-btn">Switch to Free Local Setup</button>
    `;

    el('setup-deact-reenter-btn')?.addEventListener('click', () => {
      state.step = 'pro_activate';
      state.error = '';
      renderProActivateStep();
    });
    el('setup-deact-free-btn')?.addEventListener('click', () => switchToFreeLocalSetup());
  }

  async function disconnectPro() {
    writeSavedProState(null);
    state.proClient = null;
    state.proHealth = null;
    state.planChoice = 'free_local';
    state.error = '';
    state.errorCode = '';
    await state.host?.clearProGateway?.();
  }

  async function switchToFreeLocalSetup() {
    await disconnectPro();
    state.step = 'select';
    await loadRecommendations(false);
  }

  function openProDeactivated(reason) {
    const backdrop = ensureModal();
    state.open = true;
    state.step = 'pro_deactivated';
    state.proDeactivatedReason = String(reason || '');
    backdrop.classList.remove('hidden');
    window.StudioModules?.ModalManager?.open?.(backdrop, () => close({ rememberDismiss: false }), {
      label: 'Modesty Pro Key Deactivated',
      initialFocus: '#setup-deact-free-btn',
    });
    renderProDeactivatedStep();
  }

  function renderSelectStep(opts = {}) {
    const title = el('setup-wizard-title');
    if (title) title.textContent = 'Local Model Setup (Free)';
    const body = el('setup-wizard-body');
    const foot = el('setup-wizard-foot');
    const sub = el('setup-wizard-sub');
    if (!body || !foot) return;

    const activeEl = document.activeElement;
    const focusedPackId = activeEl?.closest?.('[data-setup-pack]')?.dataset?.setupPack || '';
    const focusWasInBody = Boolean(activeEl && body.contains(activeEl));
    const shouldRestorePackFocus = Boolean(
      opts.preservePackFocus && (focusedPackId || focusWasInBody)
    );

    if (sub) {
      sub.textContent = 'Pick a model that fits this computer. It is downloaded from Hugging Face and checked before it is used.';
    }

    if (state.loading) {
      body.innerHTML = `${renderStepBar('select')}${renderHardwareSummary()}<div class="setup-loading-box">Checking hardware and model recommendations...</div>`;
      foot.innerHTML = '<button type="button" class="btn-ghost" id="setup-skip-btn">Skip for now</button>';
      el('setup-skip-btn')?.addEventListener('click', () => close({ rememberDismiss: true }));
      return;
    }

    const errHtml = state.error
      ? `<div class="setup-error-banner" role="alert">${esc(state.error)}</div>`
      : '';

    const compat = state.packs.filter((p) => p.compatible);
    const incompat = state.packs.filter((p) => !p.compatible);
    // Nothing fits on this computer: offer a model over the internet right here.
    const openRouter = window.StudioModules?.OpenRouterConnect;
    const needsCloud = Boolean(openRouter && state.hardware) && !state.error && compat.length === 0;
    const cloudInUse = needsCloud && openRouter.inUse();
    if (sub && needsCloud) sub.textContent = 'This computer cannot run a model itself, but Modesty works here with one over the internet.';

    const compatCards = compat.map((rec) => {
      const p = rec.pack;
      const isSelected = state.selectedPackId === p.pack_id;
      const recBadge = rec.recommended
        ? '<span class="setup-badge ok">Recommended</span>'
        : '<span class="setup-badge">Compatible</span>';
      return `
        <button type="button" class="setup-pack-card ${isSelected ? 'selected' : ''}" data-setup-pack="${esc(p.pack_id)}" aria-pressed="${isSelected ? 'true' : 'false'}">
          <div class="setup-pack-top">
            <span class="setup-pack-name">${esc(p.display_name)}</span>
            ${recBadge}
          </div>
          <div class="setup-pack-metrics">
            <span>Speed: <strong>${esc(rec.tradeoffs?.speed || p.speed_label)}</strong></span>
            <span>Quality: <strong>${esc(rec.tradeoffs?.quality || p.quality_label)}</strong></span>
            <span>Download: <strong>${esc(String(rec.tradeoffs?.size_gib ?? ''))} GiB</strong></span>
          </div>
          <div class="setup-pack-fit">${esc(rec.fit_reason)}</div>
          <div class="setup-pack-note">${esc(rec.tradeoffs?.note || p.plain_note)}</div>
        </button>
      `;
    }).join('');

    const incompatHtml = incompat.length > 0
      ? `
        <details class="setup-incompat-details">
          <summary>Incompatible packs on this hardware (${incompat.length})</summary>
          <div class="setup-incompat-list">
            ${incompat.map((rec) => `
              <div class="setup-incompat-row">
                <strong>${esc(rec.pack.display_name)}</strong>
                <span>${esc(rec.fit_reason)}</span>
              </div>
            `).join('')}
          </div>
        </details>
      `
      : '';

    const explainerHtml = `
      <details class="setup-incompat-details setup-explainer-details">
        <summary>New to local AI? Why model weights download separately</summary>
        <div class="setup-incompat-list">
          <div class="setup-incompat-row">
            <strong>Small installer, verified local weights</strong>
            <span>The Modesty installer stays compact and ships zero weights. On first run, it downloads your chosen model pack directly from Hugging Face, checks its SHA-256 digest, and runs everything on your own computer with zero cloud uploads.</span>
          </div>
          <div class="setup-incompat-row">
            <strong>Choosing between Speed and Quality</strong>
            <span>Packs marked Recommended fit cleanly in your detected VRAM and RAM for fast responses. Larger packs trade extra disk and memory for stronger multi-step reasoning, and you can switch packs or point Modesty at an external server later in Settings.</span>
          </div>
        </div>
      </details>
    `;

    body.innerHTML = `
      ${renderStepBar('select')}
      ${errHtml}
      ${renderHardwareSummary()}
      <div class="setup-section-head">
        <span>Compatible Model Packs</span>
        <button type="button" class="btn-ghost nocturne-sm" id="setup-refresh-btn">Check for Catalog Updates</button>
      </div>
      <div class="setup-pack-grid">
        ${compatCards || `<div class="setup-empty">${esc(state.noFitMessage || 'No compatible model packs were found for this machine.')}</div>`}
      </div>
      ${needsCloud ? '<div class="setup-section-head"><span>A model over the internet</span></div><div class="or-connect" id="setup-openrouter"></div>' : ''}
      ${explainerHtml}
      ${incompatHtml}
    `;

    const hasSelection = Boolean(compat.find((r) => r.pack.pack_id === state.selectedPackId));
    const guideBtnHtml = window.StudioModules?.OnboardingGuide && !state.onClose
      ? '<button type="button" class="btn-ghost" id="setup-preview-guide-btn">Preview Guide</button>'
      : '';
    foot.innerHTML = `
      <button type="button" class="btn-ghost" id="setup-back-plan-btn">Back to Plan Choice</button>
      ${guideBtnHtml}
      <button type="button" class="btn-ghost" id="setup-skip-btn">Later</button>
      ${cloudInUse ? '<button type="button" class="btn-primary" id="setup-cloud-done-btn">Start Chatting</button>' : ''}
      ${compat.length > 0 ? `<button type="button" class="btn-primary" id="setup-install-btn" ${hasSelection ? '' : 'disabled'}>Download, Verify &amp; Start</button>` : ''}
    `;

    body.querySelectorAll('[data-setup-pack]').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.selectedPackId = btn.dataset.setupPack || '';
        renderSelectStep({ preservePackFocus: true });
      });
    });
    if (shouldRestorePackFocus && state.selectedPackId) {
      const targetBtn = Array.from(body.querySelectorAll('[data-setup-pack]')).find(
        (node) => node.dataset.setupPack === state.selectedPackId
      );
      if (targetBtn && typeof targetBtn.focus === 'function') {
        targetBtn.focus({ preventScroll: true });
      }
    }
    el('setup-back-plan-btn')?.addEventListener('click', () => {
      state.step = 'plan';
      renderPlanStep();
    });
    el('setup-refresh-btn')?.addEventListener('click', () => loadRecommendations(true));
    el('setup-preview-guide-btn')?.addEventListener('click', () => {
      state.step = 'tour';
      renderTourStep();
    });
    el('setup-skip-btn')?.addEventListener('click', () => close({ rememberDismiss: true }));
    el('setup-install-btn')?.addEventListener('click', () => startInstall());
    if (needsCloud) {
      openRouter.mount(el('setup-openrouter'), {
        apiFetch: state.host?.apiFetch,
        style: 'settings',
        needed: true,
        onChange: () => { if (state.open && state.step === 'select') renderSelectStep(); },
      });
      el('setup-cloud-done-btn')?.addEventListener('click', () => {
        close({ rememberDismiss: true });
        state.host?.pollStatus?.();
        el('msg')?.focus();
      });
    }
  }

  function renderWaitBriefingSlot() {
    const slot = el('setup-wait-briefing-slot');
    const guide = window.StudioModules?.OnboardingGuide;
    if (!slot || !guide?.renderWaitBriefing) return;
    slot.innerHTML = guide.renderWaitBriefing(state.guideTrack);
    guide.bindWaitBriefing?.(slot, (nextTrack) => {
      state.guideTrack = nextTrack;
      renderWaitBriefingSlot();
    });
  }

  function renderProgressStep(opts = {}) {
    const body = el('setup-wizard-body');
    const foot = el('setup-wizard-foot');
    const sub = el('setup-wizard-sub');
    if (!body || !foot) return;

    const job = state.job || {
      stage: 'queued',
      progress_pct: 0,
      received_bytes: 0,
      total_bytes: 0,
      message: 'Starting installation...',
      error: '',
    };

    if (sub) {
      sub.textContent = 'Downloading the model, checking it, and starting it. You can close this window, and an interrupted download goes on where it stopped.';
    }

    const isError = job.stage === 'error' || Boolean(job.error);
    const pct = Math.max(0, Math.min(100, Number(job.progress_pct) || 0));
    const bytesLine = job.total_bytes > 0
      ? `${formatBytes(job.received_bytes)} / ${formatBytes(job.total_bytes)} (${pct}%)`
      : `${pct}%`;
    const stageText = String(job.stage || 'queued').replace(/_/g, ' ').toUpperCase();

    // Update progress nodes in-place when already mounted so the 'While You Wait'
    // briefing never flickers or drops reading position during SSE/poll ticks.
    const existingStage = !opts.forceRebuild && el('setup-progress-stage');
    if (existingStage) {
      existingStage.textContent = stageText;
      const bytesEl = el('setup-progress-bytes');
      if (bytesEl) bytesEl.textContent = bytesLine;
      const fillEl = el('setup-progress-fill');
      if (fillEl) {
        fillEl.style.width = `${pct}%`;
        fillEl.classList?.toggle?.('is-error', isError);
      }
      const msgEl = el('setup-progress-msg');
      if (msgEl) msgEl.textContent = job.message || '';
      const errSlot = el('setup-progress-error-slot');
      if (errSlot) {
        errSlot.innerHTML = isError
          ? `<div class="setup-error-banner" role="alert">${esc(job.error || job.message)}</div>`
          : '';
      }
    } else {
      const hasGuide = Boolean(window.StudioModules?.OnboardingGuide?.renderWaitBriefing);
      body.innerHTML = `
        ${renderStepBar('progress')}
        <div class="setup-progress-card">
          <div class="setup-progress-head">
            <strong id="setup-progress-stage">${esc(stageText)}</strong>
            <span id="setup-progress-bytes">${esc(bytesLine)}</span>
          </div>
          <div class="setup-progress-bar">
            <div class="setup-progress-fill ${isError ? 'is-error' : ''}" id="setup-progress-fill" style="width: ${pct}%"></div>
          </div>
          <div class="setup-progress-msg" id="setup-progress-msg">${esc(job.message || '')}</div>
          <div id="setup-progress-error-slot">${isError ? `<div class="setup-error-banner" role="alert">${esc(job.error || job.message)}</div>` : ''}</div>
        </div>
        ${hasGuide ? '<div id="setup-wait-briefing-slot"></div>' : ''}
      `;
      if (hasGuide) renderWaitBriefingSlot();
    }

    foot.innerHTML = isError
      ? '<button type="button" class="btn-ghost" id="setup-back-btn">Choose Another Pack</button>'
      : '<button type="button" class="btn-ghost" id="setup-hide-btn">Run in Background</button>';

    el('setup-back-btn')?.addEventListener('click', () => {
      stopTracking();
      state.step = 'select';
      renderSelectStep();
    });
    el('setup-hide-btn')?.addEventListener('click', () => close({ rememberDismiss: false }));
  }

  async function finishAndFocusChat() {
    try { localStorage.removeItem(DISMISS_KEY); } catch {}
    await state.host?.pollStatus?.();
    close({ rememberDismiss: false });
    if (!window.StudioModules?.WelcomeExperience?.isOpen?.()) el('msg')?.focus();
  }

  function renderReadyStep() {
    const body = el('setup-wizard-body');
    const foot = el('setup-wizard-foot');
    const sub = el('setup-wizard-sub');
    if (!body || !foot) return;

    const res = state.job?.result;
    if (sub) {
      sub.textContent = 'Your model is loaded and ready for chat. From now on it starts together with Modesty.';
    }

    const pairingBlock = state.pairing
      ? `
        <div class="setup-pairing-card">
          <div>
            <strong>Optional: Pair the Modesty Mobile App</strong>
            <div class="setup-pack-note">Scan this QR code in Modesty on iOS to connect directly without a third-party VPN or account.</div>
          </div>
          ${state.pairingSvgUrl ? `<img class="setup-pairing-qr" src="${esc(state.pairingSvgUrl)}" alt="Phone pairing QR code" width="320" height="320" />` : ''}
        </div>
      `
      : '';

    body.innerHTML = `
      ${renderStepBar('ready')}
      <div class="setup-ready-card">
        <div class="setup-hw-head">
          <strong>Model Ready</strong>
          <span class="setup-badge ok">SHA-256 Verified</span>
        </div>
        <div class="setup-ready-meta">
          <div><span>Active Model</span><code>${esc(res?.served_model_id || state.selectedPackId)}</code></div>
          <div><span>Engine Endpoint</span><code>${esc(res?.base_url || 'http://127.0.0.1:8717/v1')}</code></div>
          <div><span>Pack Path</span><code>${esc(res?.pack_path || '')}</code></div>
        </div>
      </div>
      ${pairingBlock}
    `;

    // Personal Commissioning carries on when the wizard closes, so it skips the tour.
    const hasGuide = Boolean(window.StudioModules?.OnboardingGuide?.renderWalkthroughStep) && !state.onClose;
    if (hasGuide) {
      foot.innerHTML = `
        <button type="button" class="btn-ghost" id="setup-finish-btn">Skip to Chat</button>
        <button type="button" class="btn-primary" id="setup-tour-btn">Start 2-Minute Walkthrough</button>
      `;
      el('setup-tour-btn')?.addEventListener('click', () => {
        state.step = 'tour';
        renderTourStep();
      });
    } else {
      foot.innerHTML = `
        <button type="button" class="btn-primary" id="setup-finish-btn">Start Chatting</button>
      `;
    }
    el('setup-finish-btn')?.addEventListener('click', () => finishAndFocusChat());
  }

  function renderTourStep() {
    const body = el('setup-wizard-body');
    const foot = el('setup-wizard-foot');
    const sub = el('setup-wizard-sub');
    const guide = window.StudioModules?.OnboardingGuide;
    if (!body || !foot) return;

    if (sub) {
      sub.textContent = 'Pick your track: first-timer orientation with safe starter prompts, or a technical guide to TIR, RSI, and local architecture.';
    }

    const tourHtml = guide?.renderWalkthroughStep
      ? guide.renderWalkthroughStep(state.guideTrack)
      : '<div class="setup-empty">Onboarding guide content is unavailable.</div>';

    body.innerHTML = `
      ${renderStepBar(state.job?.result ? 'tour' : 'select')}
      <div id="setup-tour-slot">${tourHtml}</div>
    `;

    const backLabel = state.job?.result ? 'Back to Model Summary' : 'Back to Model Picker';
    foot.innerHTML = `
      <button type="button" class="btn-ghost" id="setup-tour-back-btn">${esc(backLabel)}</button>
      <button type="button" class="btn-primary" id="setup-finish-btn">Start Chatting</button>
    `;

    const slot = el('setup-tour-slot');
    guide?.bindWalkthroughStep?.(slot, {
      onTrackChange: (nextTrack) => {
        state.guideTrack = nextTrack;
        renderTourStep();
      },
      onPickPrompt: (promptText) => {
        try { localStorage.removeItem(DISMISS_KEY); } catch {}
        guide.prefillStarterPrompt(promptText);
      },
    });

    el('setup-tour-back-btn')?.addEventListener('click', () => {
      if (state.job?.result) {
        state.step = 'ready';
        renderReadyStep();
      } else {
        state.step = 'select';
        renderSelectStep();
      }
    });
    el('setup-finish-btn')?.addEventListener('click', () => finishAndFocusChat());
  }

  async function loadRecommendations(forceRefresh = false) {
    state.loading = true;
    state.error = '';
    renderSelectStep();
    try {
      const apiFetch = state.host?.apiFetch;
      if (!apiFetch) throw new Error('Gateway API unavailable');
      const [res, models] = await Promise.all([
        apiFetch(`/api/setup/recommendations?refresh=${forceRefresh ? '1' : '0'}`),
        apiFetch('/api/models').then((r) => (r.ok ? r.json() : null)).catch(() => null),
      ]);
      window.StudioModules?.OpenRouterConnect?.setStatus(models);
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const data = await res.json();
      state.hardware = data.hardware || null;
      state.matchedTier = data.matched_tier || null;
      state.datasetVersion = data.dataset_version || '';
      state.offlineFallback = Boolean(data.offline_fallback);
      state.packs = Array.isArray(data.packs) ? data.packs : [];
      state.noFitMessage = data.no_fit_message || '';

      const firstCompat = state.packs.find((r) => r.compatible && r.recommended)
        || state.packs.find((r) => r.compatible);
      if (!state.packs.some((r) => r.compatible && r.pack.pack_id === state.selectedPackId)) {
        state.selectedPackId = firstCompat ? firstCompat.pack.pack_id : '';
      }
    } catch (err) {
      state.error = err?.message || 'Failed to load hardware recommendations.';
    } finally {
      state.loading = false;
      if (state.open && state.step === 'select') renderSelectStep();
    }
  }

  async function startInstall() {
    if (!state.selectedPackId || !state.host?.apiFetch) return;
    stopTracking();
    state.error = '';
    state.step = 'progress';
    state.job = {
      stage: 'queued',
      progress_pct: 2,
      received_bytes: 0,
      total_bytes: 0,
      message: 'Starting download...',
    };
    renderProgressStep({ forceRebuild: true });

    try {
      const res = await state.host.apiFetch('/api/setup/install', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ pack_id: state.selectedPackId }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok || !data.job_id) {
        throw new Error(data.error || `Install request failed (HTTP ${res.status})`);
      }
      state.jobId = data.job_id;
      trackInstallProgress(data.job_id);
    } catch (err) {
      state.job = {
        stage: 'error',
        progress_pct: 0,
        received_bytes: 0,
        total_bytes: 0,
        message: err?.message || 'Failed to start pack installation.',
        error: err?.message || 'Failed to start pack installation.',
      };
      renderProgressStep({ forceRebuild: true });
    }
  }

  async function onJobComplete(job) {
    stopTracking();
    state.job = job;
    if (job.stage === 'error') {
      renderProgressStep();
      return;
    }
    try {
      const compRes = await state.host.apiFetch('/api/setup/complete', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ pack_id: state.selectedPackId }),
      });
      if (compRes.ok) {
        const comp = await compRes.json().catch(() => null);
        if (comp?.pairing_available && comp.pairing) {
          state.pairing = comp.pairing;
          const svgRes = await state.host.apiFetch(`/api/pairing.svg?t=${Date.now()}`);
          if (svgRes.ok) {
            const blob = await svgRes.blob();
            revokePairingSvg();
            state.pairingSvgUrl = URL.createObjectURL(blob);
          }
        }
      }
    } catch {}
    await state.host?.pollStatus?.();
    state.step = 'ready';
    if (state.open) renderReadyStep();
  }

  function trackInstallProgress(jobId) {
    stopTracking();
    const pollOnce = async () => {
      try {
        const res = await state.host.apiFetch(`/api/setup/progress/${encodeURIComponent(jobId)}`);
        if (!res.ok) return;
        const data = await res.json();
        if (data?.job) {
          state.job = data.job;
          if (data.job.done) {
            await onJobComplete(data.job);
            return;
          }
          if (state.open && state.step === 'progress') renderProgressStep();
        }
      } catch {}
      state.pollTimer = setTimeout(pollOnce, 600);
    };

    const startSse = async () => {
      const canSse = typeof state.host?.apiStreamFetch === 'function'
        && typeof state.host?.readSseEvents === 'function';
      if (!canSse) {
        state.pollTimer = setTimeout(pollOnce, 350);
        return;
      }
      const ac = new AbortController();
      state.sseAbort = ac;
      let sawDone = false;
      try {
        const res = await state.host.apiStreamFetch(
          `/api/setup/progress/${encodeURIComponent(jobId)}?stream=1`,
          {
            method: 'GET',
            headers: { Accept: 'text/event-stream' },
            signal: ac.signal,
          }
        );
        if (!res.ok || !res.body) {
          throw new Error(`SSE unavailable (${res.status})`);
        }
        await state.host.readSseEvents(res, async (payload) => {
          if (!payload || typeof payload !== 'object') return;
          state.job = payload;
          if (payload.done) {
            sawDone = true;
            await onJobComplete(payload);
          } else if (state.open && state.step === 'progress') {
            renderProgressStep();
          }
        });
      } catch {
        // Fall back to JSON polling on stream error unless aborted or already finished.
      }
      if (!ac.signal.aborted && !sawDone) {
        state.pollTimer = setTimeout(pollOnce, 350);
      }
    };

    startSse();
  }

  async function open(opts = {}) {
    const backdrop = ensureModal();
    state.open = true;
    state.onClose = typeof opts.onClose === 'function' ? opts.onClose : null;
    state.error = '';
    state.errorCode = '';
    state.proClient = readSavedProState();
    const startStep = opts.step || 'plan';
    state.step = startStep;
    backdrop.classList.remove('hidden');
    window.StudioModules?.ModalManager?.open?.(backdrop, () => close({ rememberDismiss: true }), {
      label: 'Modesty Setup',
      initialFocus: '#setup-wizard-close',
    });
    if (startStep === 'select') {
      await loadRecommendations(false);
    } else if (startStep === 'pro_activate') {
      renderProActivateStep();
    } else {
      state.planChoice = 'free_local';
      renderPlanStep();
    }
  }

  function close(opts = {}) {
    // onClose: another screen opened the wizard and carries on when it closes, so closing it
    // is not the same as putting setup off.
    const onClose = state.onClose;
    state.onClose = null;
    if (opts.rememberDismiss && state.step !== 'ready' && state.step !== 'tour' && !onClose) {
      try { localStorage.setItem(DISMISS_KEY, '1'); } catch {}
    }
    state.open = false;
    stopTracking();
    revokePairingSvg();
    const backdrop = el('setup-wizard-backdrop');
    if (backdrop) {
      backdrop.classList.add('hidden');
      window.StudioModules?.ModalManager?.close?.(backdrop);
    }
    onClose?.();
  }

  async function init(host) {
    state.host = host;
    state.proClient = readSavedProState();
    el('set-open-setup-wizard')?.addEventListener('click', () => {
      try { localStorage.removeItem(DISMISS_KEY); } catch {}
      open();
    });

    // If desktop is already configured as an active Pro client, skip local first-run wizard.
    if (state.proClient?.active) {
      return;
    }
    // When WelcomeExperience is active, it owns the first-run auto-launch so two modals never collide.
    if (window.StudioModules?.WelcomeExperience) return;

    try {
      const dismissed = localStorage.getItem(DISMISS_KEY) === '1';
      if (dismissed || !host?.apiFetch) return;
      const res = await host.apiFetch('/api/setup/status');
      if (!res.ok) return;
      const st = await res.json();
      if (st?.first_run_needed && !st?.engine_running) {
        // Also check whether another model server is already loaded and serving.
        const healthRes = await host.apiFetch('/api/status?live=1').catch(() => null);
        const health = healthRes && healthRes.ok ? await healthRes.json().catch(() => null) : null;
        const alreadyLoaded = Boolean(health?.basalt?.reachable && health?.basalt?.loaded);
        if (!alreadyLoaded) {
          open();
        }
      }
    } catch {}
  }

  window.StudioModules.SetupWizard = {
    init,
    open,
    close,
    openProDeactivated,
    switchToFreeLocalSetup,
    disconnectPro,
    getProClientState: () => readSavedProState(),
    isOpen: () => state.open,
    getState: () => ({ ...state }),
  };
})();
