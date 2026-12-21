/* Modesty Desktop - First-Run Setup Wizard (Zero-Build, Accessible)
 * - Inspects hardware via GET /api/setup/recommendations
 * - Displays compatible model packs from dataset (never hardcoded) with plain-language tradeoffs
 * - Downloads from public Hugging Face, verifies SHA-256, launches Barbatos via POST /api/setup/install
 * - Streams progress via GET /api/setup/progress/{job_id} (SSE with JSON polling fallback)
 * - Integrates with window.StudioModules.ModalManager and hasActiveModalForDrop
 */
(() => {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const DISMISS_KEY = 'modesty_setup_dismissed';

  const state = {
    host: null,
    open: false,
    step: 'select', // 'select' | 'progress' | 'ready'
    loading: false,
    error: '',
    hardware: null,
    matchedTier: null,
    datasetVersion: '',
    offlineFallback: false,
    packs: [],
    selectedPackId: '',
    jobId: '',
    job: null,
    pairing: null,
    pairingSvgUrl: '',
    pollTimer: null,
    sseAbort: null,
  };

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
            <h3 id="setup-wizard-title">Local Model Setup</h3>
            <div class="nocturne-modal-sub" id="setup-wizard-sub">Inspecting hardware and matching compatible Barbatos model packs</div>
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
      : 'No dedicated GPU detected (CPU fallback)';
    const ram = formatGib(hw.ram?.total_mib || 0);
    const freeDisk = formatBytes(hw.disk?.free_bytes || 0);
    const cpu = hw.cpu?.model ? `${hw.cpu.model} (${hw.cpu.logical_cores || 0} threads)` : 'Detected CPU';
    const tierNote = state.matchedTier?.tier_note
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

  function renderSelectStep(opts = {}) {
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
      sub.textContent = 'Select a verified Barbatos pack matched to your machine. Weights download publicly from Hugging Face with SHA-256 verification.';
    }

    if (state.loading) {
      body.innerHTML = `${renderHardwareSummary()}<div class="setup-loading-box">Checking hardware and model recommendations...</div>`;
      foot.innerHTML = '<button type="button" class="btn-ghost" id="setup-skip-btn">Skip for now</button>';
      el('setup-skip-btn')?.addEventListener('click', () => close({ rememberDismiss: true }));
      return;
    }

    const errHtml = state.error
      ? `<div class="setup-error-banner" role="alert">${esc(state.error)}</div>`
      : '';

    const compat = state.packs.filter((p) => p.compatible);
    const incompat = state.packs.filter((p) => !p.compatible);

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

    body.innerHTML = `
      ${errHtml}
      ${renderHardwareSummary()}
      <div class="setup-section-head">
        <span>Compatible Model Packs</span>
        <button type="button" class="btn-ghost nocturne-sm" id="setup-refresh-btn">Check for Catalog Updates</button>
      </div>
      <div class="setup-pack-grid">
        ${compatCards || '<div class="setup-empty">No compatible model packs were found for this machine.</div>'}
      </div>
      ${incompatHtml}
    `;

    const hasSelection = Boolean(compat.find((r) => r.pack.pack_id === state.selectedPackId));
    foot.innerHTML = `
      <button type="button" class="btn-ghost" id="setup-skip-btn">Later</button>
      <button type="button" class="btn-primary" id="setup-install-btn" ${hasSelection ? '' : 'disabled'}>Download, Verify &amp; Start</button>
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
    el('setup-refresh-btn')?.addEventListener('click', () => loadRecommendations(true));
    el('setup-skip-btn')?.addEventListener('click', () => close({ rememberDismiss: true }));
    el('setup-install-btn')?.addEventListener('click', () => startInstall());
  }

  function renderProgressStep() {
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
      sub.textContent = 'Downloading from Hugging Face, verifying SHA-256 checksum, and starting Barbatos.';
    }

    const isError = job.stage === 'error' || Boolean(job.error);
    const pct = Math.max(0, Math.min(100, Number(job.progress_pct) || 0));
    const bytesLine = job.total_bytes > 0
      ? `${formatBytes(job.received_bytes)} / ${formatBytes(job.total_bytes)} (${pct}%)`
      : `${pct}%`;

    body.innerHTML = `
      <div class="setup-progress-card">
        <div class="setup-progress-head">
          <strong>${esc(job.stage.replace(/_/g, ' ').toUpperCase())}</strong>
          <span>${esc(bytesLine)}</span>
        </div>
        <div class="setup-progress-bar">
          <div class="setup-progress-fill ${isError ? 'is-error' : ''}" style="width: ${pct}%"></div>
        </div>
        <div class="setup-progress-msg">${esc(job.message || '')}</div>
        ${isError ? `<div class="setup-error-banner" role="alert">${esc(job.error || job.message)}</div>` : ''}
      </div>
    `;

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

  function renderReadyStep() {
    const body = el('setup-wizard-body');
    const foot = el('setup-wizard-foot');
    const sub = el('setup-wizard-sub');
    if (!body || !foot) return;

    const res = state.job?.result;
    if (sub) {
      sub.textContent = 'Your local model is verified, loaded in Barbatos, and ready for chat.';
    }

    const pairingBlock = state.pairing
      ? `
        <div class="setup-pairing-card">
          <div>
            <strong>Optional: Pair the Modesty Mobile App</strong>
            <div class="setup-pack-note">Scan this QR code in Modesty on iOS to connect directly without a third-party VPN or account.</div>
          </div>
          ${state.pairingSvgUrl ? `<img class="setup-pairing-qr" src="${esc(state.pairingSvgUrl)}" alt="Phone pairing QR code" width="160" height="160" />` : ''}
        </div>
      `
      : '';

    body.innerHTML = `
      <div class="setup-ready-card">
        <div class="setup-hw-head">
          <strong>Model Ready</strong>
          <span class="setup-badge ok">SHA-256 Verified</span>
        </div>
        <div class="setup-ready-meta">
          <div><span>Active Model</span><code>${esc(res?.served_model_id || state.selectedPackId)}</code></div>
          <div><span>Engine Endpoint</span><code>${esc(res?.base_url || 'http://127.0.0.1:8012/v1')}</code></div>
          <div><span>Pack Path</span><code>${esc(res?.pack_path || '')}</code></div>
        </div>
      </div>
      ${pairingBlock}
    `;

    foot.innerHTML = `
      <button type="button" class="btn-primary" id="setup-finish-btn">Start Chatting</button>
    `;
    el('setup-finish-btn')?.addEventListener('click', async () => {
      try { localStorage.removeItem(DISMISS_KEY); } catch {}
      await state.host?.pollStatus?.();
      close({ rememberDismiss: false });
      el('msg')?.focus();
    });
  }

  async function loadRecommendations(forceRefresh = false) {
    state.loading = true;
    state.error = '';
    renderSelectStep();
    try {
      const apiFetch = state.host?.apiFetch;
      if (!apiFetch) throw new Error('Gateway API unavailable');
      const res = await apiFetch(`/api/setup/recommendations?refresh=${forceRefresh ? '1' : '0'}`);
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const data = await res.json();
      state.hardware = data.hardware || null;
      state.matchedTier = data.matched_tier || null;
      state.datasetVersion = data.dataset_version || '';
      state.offlineFallback = Boolean(data.offline_fallback);
      state.packs = Array.isArray(data.packs) ? data.packs : [];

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
    renderProgressStep();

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
      renderProgressStep();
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

  async function open() {
    const backdrop = ensureModal();
    state.open = true;
    state.step = 'select';
    backdrop.classList.remove('hidden');
    window.StudioModules?.ModalManager?.open?.(backdrop, () => close({ rememberDismiss: true }), {
      label: 'Local Model Setup',
      initialFocus: '#setup-wizard-close',
    });
    await loadRecommendations(false);
  }

  function close(opts = {}) {
    if (opts.rememberDismiss && state.step !== 'ready') {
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
  }

  async function init(host) {
    state.host = host;
    el('set-open-setup-wizard')?.addEventListener('click', () => {
      try { localStorage.removeItem(DISMISS_KEY); } catch {}
      open();
    });

    try {
      const dismissed = localStorage.getItem(DISMISS_KEY) === '1';
      if (dismissed || !host?.apiFetch) return;
      const res = await host.apiFetch('/api/setup/status');
      if (!res.ok) return;
      const st = await res.json();
      if (st?.first_run_needed && !st?.engine_running) {
        // Also check whether an external Barbatos is already loaded and serving.
        const healthRes = await host.apiFetch('/api/status').catch(() => null);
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
    isOpen: () => state.open,
    getState: () => ({ ...state }),
  };
})();
