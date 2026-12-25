/* Modesty Desktop - Personal Commissioning (Center-Stage Host + British Gentleman Voice)
 * - 6 quiet calibration plates: intro -> purpose -> boundaries -> voice_devices -> engine -> commission
 * - Canonical geometric faceted Obsidian Mouse floats center-stage (no side box) as the spoken host
 * - Real local British gentleman voice (Kokoro bm_george clips + live RMS crystal reactivity + en-GB fallback)
 * - Persists real preferences on Save & Enter Workspace:
 *   - USER.md profile & personal boundaries via POST /api/memory (idempotent section merge)
 *   - Action policy (confirm / read_only / hands_on) via POST /api/settings
 *   - OutputMode (plain STE-100 / standard / technical) via ModestyOutputMode
 *   - Hardware & local model pack calibration via /api/setup/*
 *   - Optional Phone QR pairing via /api/pairing.svg when user selects phone access
 * - Zero em dashes (enforced by tests)
 */
(() => {
  'use strict';

  const COMPLETED_KEY = 'modesty_welcome_completed';
  const PROFILE_KEY = 'modesty_commissioning_profile_v1';
  const PLATES = ['intro', 'purpose', 'boundaries', 'voice_devices', 'engine', 'commission'];

  const PLATE_META = {
    intro: { idx: '01', code: 'INTRODUCTION', short: 'You' },
    purpose: { idx: '02', code: 'PURPOSE', short: 'Use Cases' },
    boundaries: { idx: '03', code: 'BOUNDARIES', short: 'Boundaries' },
    voice_devices: { idx: '04', code: 'STYLE & DEVICES', short: 'Setup' },
    engine: { idx: '05', code: 'LOCAL ENGINE', short: 'Engine' },
    commission: { idx: '06', code: 'COMMISSION', short: 'Summary' },
  };

  const DEFAULT_HOST_LINES = {
    intro: "Oh, hello there. Do come in and make yourself comfortable. I'm Modesty. Before we set anything to work, I'd love to get this desk fitted properly to you. First things first: what should I call you?",
    purpose: "Lovely. Now, tell me where an extra pair of hands would actually make your week a bit easier. Pick whatever feels right, and we'll arrange the place around it.",
    boundaries: "Right then. Every good workshop has a few house rules, and you're the one who sets them. Tell me how much freedom you're comfortable with, and if there's anything I shouldn't touch, just say the word.",
    voice_devices: 'Now, how would you like me to write to you: plain and straightforward, or with all the technical nuts and bolts? And is it just this computer today, or your phone and other machines as well?',
    engine: 'Bear with me a tick while I have a quiet look under the bonnet. Everything here stays right on your own machine, mind you. Not a single word leaves this room.',
    commission: "There we are. Have a quick look over everything we've set out. Nothing gets saved until you give the nod, and whenever you're ready, we'll step right inside.",
  };

  const USE_CASES = [
    {
      id: 'writing',
      label: 'Writing & Correspondence',
      sub: 'Clear emails, letters, notes, and structured drafts',
      starter: 'Help me draft a clear, direct note. Ask me who it is for and what needs to be said.',
    },
    {
      id: 'files',
      label: 'Files & Notes',
      sub: 'Finding, summarizing, and organizing documents on this PC',
      starter: 'Inspect the files in my current folder and give me a brief summary without editing anything.',
    },
    {
      id: 'finances',
      label: 'Finances & Records',
      sub: 'Spreadsheets, reconciliations, and careful number checks',
      starter: 'Explain how private scopes and read-only checks work before we look at any financial records.',
    },
    {
      id: 'research',
      label: 'Research & Learning',
      sub: 'Plain-language explanations and careful document review',
      starter: 'Ask me what topic I am exploring today and help me break it into clear, plain notes.',
    },
    {
      id: 'code',
      label: 'Software & Technical Work',
      sub: 'Reading repositories, planning diffs, and running tests',
      starter: 'Report the active workspace scope, available tools, and policy settings for this repository.',
    },
    {
      id: 'home',
      label: 'Home & Personal Planning',
      sub: 'Lists, schedules, and everyday household organization',
      starter: 'Help me organize a clear checklist for what I need to get done this week.',
    },
  ];

  const COMFORT_TIERS = [
    {
      id: 'confirm',
      label: 'Ask before making changes',
      tag: 'Recommended',
      sub: 'Reads freely and answers questions; pauses for your click before editing files or running commands.',
    },
    {
      id: 'read_only',
      label: 'Read and draft only',
      tag: 'Strictest',
      sub: 'Never writes files or runs commands. Drafts everything in chat for you to review and copy.',
    },
    {
      id: 'hands_on',
      label: 'Edit files without asking',
      tag: 'Builder',
      sub: 'Creates and edits files on its own. Still asks before running commands, using plugins that change things, or sending messages.',
    },
  ];

  const GUARDRAILS = [
    {
      id: 'offline_first',
      label: 'Ask before going online',
      sub: 'Tells Modesty to check with you before using websites or cloud services.',
    },
    {
      id: 'private_records',
      label: 'Treat my records as private',
      sub: 'Tells Modesty to keep sensitive work out of anything it shares. To block training exports, work in the Accounting or Personal scope.',
    },
    {
      id: 'backups_first',
      label: 'Back up before changing originals',
      sub: 'Tells Modesty to confirm a backup before overwriting or deleting existing files.',
    },
  ];

  const VOICE_MODES = [
    {
      id: 'plain',
      label: 'Plain English (STE-100)',
      tag: 'Clear',
      sub: 'Short, active sentences with plain everyday words and simplified step status.',
    },
    {
      id: 'standard',
      label: 'Standard',
      tag: 'Balanced',
      sub: 'Natural replies with expandable step details when you want to look closer.',
    },
    {
      id: 'technical',
      label: 'Technical',
      tag: 'Detailed',
      sub: 'Raw tool names, millisecond timings, output tails, and KV cache metrics.',
    },
  ];

  const DEVICE_MODES = [
    {
      id: 'single_pc',
      label: 'This computer only',
      sub: 'You use Modesty from this computer.',
    },
    {
      id: 'pc_and_phone',
      label: 'This computer + my phone',
      sub: 'Show private QR pairing on the final card to reach Modesty from your phone.',
    },
    {
      id: 'multi_device',
      label: 'Multiple computers or household',
      sub: 'Include Peers and Channels setup pointers for additional machines or family devices.',
    },
  ];

  const RUN_MODES = [
    {
      id: 'free_local',
      label: 'Run on this computer',
      tag: 'Free',
      sub: 'Uses your own hardware. No account, and nothing is sent to Onyx.',
    },
    {
      id: 'pro_hosted',
      label: 'Connect Modesty Pro',
      tag: 'Paid, optional',
      sub: 'Uses an Onyx-hosted gateway. Needs an activation key. You can switch back to free at any time.',
    },
  ];

  function proClient() {
    const pro = typeof window !== 'undefined' ? window.StudioModules?.SetupWizard?.getProClientState?.() : null;
    return pro?.active ? pro : null;
  }

  function esc(val) {
    if (typeof window !== 'undefined' && window.ModestyUtils?.escHtml) {
      return window.ModestyUtils.escHtml(val);
    }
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
    return `${(n / 1024).toFixed(1)} GB`;
  }

  function formatBytes(bytes) {
    const n = Number(bytes) || 0;
    if (n >= 1024 ** 3) return `${(n / (1024 ** 3)).toFixed(1)} GB`;
    if (n >= 1024 ** 2) return `${(n / (1024 ** 2)).toFixed(0)} MB`;
    return `${Math.round(n / 1024)} KB`;
  }

  function getHostLine(plateId) {
    return window.ModestyWelcomeAudio?.getScript?.(plateId)
      || DEFAULT_HOST_LINES[plateId]
      || DEFAULT_HOST_LINES.intro;
  }

  function describeHardwarePlainly(hardware) {
    if (!hardware) {
      return {
        headline: 'Checking this machine',
        summary: 'Reading graphics memory, system RAM, and available disk space.',
        tier: 'checking',
      };
    }
    const gpus = Array.isArray(hardware.gpus) ? hardware.gpus : [];
    const topGpu = gpus.reduce((best, g) => {
      const v = Number(g?.vram_total_mib) || 0;
      return (!best || v > (Number(best.vram_total_mib) || 0)) ? g : best;
    }, null);
    const vramGib = topGpu ? (Number(topGpu.vram_total_mib) || 0) / 1024 : 0;
    const ramGib = (Number(hardware.ram?.total_mib) || 0) / 1024;

    if (topGpu && vramGib >= 14) {
      return {
        headline: 'Dedicated graphics ready',
        summary: `${vramGib.toFixed(0)} GB of graphics memory is available for fast, full-capability local models.`,
        tier: 'high',
      };
    }
    if (topGpu && vramGib >= 6) {
      return {
        headline: 'Graphics acceleration ready',
        summary: `${vramGib.toFixed(0)} GB of graphics memory is matched to fast local models that stay responsive offline.`,
        tier: 'mid',
      };
    }
    if (ramGib >= 15) {
      return {
        headline: 'System memory profile ready',
        summary: `${ramGib.toFixed(0)} GB of system memory is matched to compact local models without a dedicated GPU.`,
        tier: 'cpu',
      };
    }
    return {
      headline: 'Compact local profile ready',
      summary: 'Matched to lightweight local models designed to stay responsive on modest hardware.',
      tier: 'light',
    };
  }

  // Every setting is spelled out. The gateway's auto_approve switch is left out on purpose:
  // it also turns on shell commands and plugin tools, which no choice here offers.
  function buildPolicyPatch(comfortTier) {
    const patch = {
      auto_apply_verified_diff: false,
      write_file: 'confirm',
      exec_command: 'confirm',
      send_message: 'confirm',
      plugin_tool: 'confirm',
    };
    if (comfortTier === 'read_only') {
      patch.write_file = 'deny';
      patch.exec_command = 'deny';
      patch.send_message = 'deny';
    } else if (comfortTier === 'hands_on') {
      patch.auto_apply_verified_diff = true;
      patch.write_file = 'auto';
    }
    return patch;
  }

  function pickRecommendedScope(useCases, guardrails) {
    const cases = new Set(Array.isArray(useCases) ? useCases : []);
    const guards = new Set(Array.isArray(guardrails) ? guardrails : []);
    if (cases.has('finances') || guards.has('private_records')) return 'accounting';
    if (cases.has('code')) return 'code';
    if (cases.has('home')) return 'personal';
    return 'code';
  }

  function buildPersonalizedStarters(useCases, outputMode) {
    const chosen = Array.isArray(useCases) ? useCases : [];
    const out = [];
    for (const id of chosen) {
      const item = USE_CASES.find((u) => u.id === id);
      if (item) out.push({ id: item.id, label: item.label, prompt: item.starter });
      if (out.length >= 3) break;
    }
    if (out.length === 0) {
      const defaults = outputMode === 'technical'
        ? ['code', 'files', 'research']
        : ['files', 'writing', 'research'];
      for (const id of defaults) {
        const item = USE_CASES.find((u) => u.id === id);
        if (item) out.push({ id: item.id, label: item.label, prompt: item.starter });
      }
    }
    return out;
  }

  const PROFILE_BEGIN = '<!-- modesty-commissioning:begin -->';
  const PROFILE_END = '<!-- modesty-commissioning:end -->';

  function buildUserProfileMarkdown(existingMd, answers) {
    const lines = [
      PROFILE_BEGIN,
      '## Commissioning Profile',
    ];
    const name = String(answers?.userName || '').trim();
    const role = String(answers?.userRole || '').trim();
    const todayNote = String(answers?.todayGoal || '').trim();
    const offLimits = String(answers?.offLimits || '').trim();
    const cases = (Array.isArray(answers?.useCases) ? answers.useCases : [])
      .map((id) => USE_CASES.find((u) => u.id === id)?.label || id);
    const tierObj = COMFORT_TIERS.find((t) => t.id === answers?.comfortTier) || COMFORT_TIERS[0];
    const voiceObj = VOICE_MODES.find((v) => v.id === answers?.outputMode) || VOICE_MODES[0];
    const devObj = DEVICE_MODES.find((d) => d.id === answers?.deviceMode) || DEVICE_MODES[0];
    const guards = (Array.isArray(answers?.guardrails) ? answers.guardrails : [])
      .map((id) => GUARDRAILS.find((g) => g.id === id)?.label || id);

    if (name) lines.push(`- Preferred name: ${name}`);
    if (role) lines.push(`- Context: ${role}`);
    if (cases.length) lines.push(`- Primary use cases: ${cases.join(', ')}`);
    if (todayNote) lines.push(`- Current focus: ${todayNote}`);
    lines.push(`- Voice preference: ${voiceObj.label}`);
    lines.push(`- Action comfort policy: ${tierObj.label}`);
    if (guards.length) lines.push(`- Standing instructions: ${guards.join('; ')}`);
    if (offLimits) lines.push(`- Strictly off-limits: ${offLimits}`);
    lines.push(`- Devices: ${devObj.label}`);
    lines.push(PROFILE_END);

    const block = lines.join('\n');
    const prev = String(existingMd || '').trim();
    if (!prev) {
      return `# User Profile\n\n${block}\n`;
    }
    const startIdx = prev.indexOf(PROFILE_BEGIN);
    const endIdx = prev.indexOf(PROFILE_END);
    if (startIdx !== -1 && endIdx !== -1 && endIdx > startIdx) {
      const before = prev.slice(0, startIdx).trimEnd();
      const after = prev.slice(endIdx + PROFILE_END.length).trimStart();
      return [before, block, after].filter(Boolean).join('\n\n') + '\n';
    }
    return `${prev}\n\n${block}\n`;
  }

  function loadSavedProfile() {
    try {
      const raw = localStorage.getItem(PROFILE_KEY);
      if (!raw) return null;
      const parsed = JSON.parse(raw);
      return parsed && typeof parsed === 'object' ? parsed : null;
    } catch {
      return null;
    }
  }

  function saveLocalProfile(profile) {
    try {
      localStorage.setItem(PROFILE_KEY, JSON.stringify(profile));
    } catch {}
  }

  const state = {
    host: null,
    open: false,
    plate: 'intro',
    userName: '',
    userRole: '',
    useCases: ['files', 'writing'],
    todayGoal: '',
    comfortTier: 'confirm',
    guardrails: ['offline_first', 'backups_first'],
    offLimits: '',
    outputMode: 'plain',
    deviceMode: 'single_pc',
    runMode: 'free_local',
    loadingHw: false,
    hwError: '',
    hardware: null,
    noFitMessage: '',
    packs: [],
    selectedPackId: '',
    engineAlreadyReady: false,
    activeModelName: '',
    installStarted: false,
    jobId: '',
    job: null,
    pairingSvgUrl: '',
    pairingMeta: null,
    saving: false,
    saveError: '',
    pollTimer: null,
    sseAbort: null,
    stageCtrl: null,
    unsubLevel: null,
    unsubVoiceState: null,
  };

  function el(id) {
    return document.getElementById(id);
  }

  function clickSound(kind) {
    window.ModestyWelcomeAudio?.play?.(kind || 'detent');
  }

  function stopTracking() {
    if (state.pollTimer) { clearTimeout(state.pollTimer); state.pollTimer = null; }
    if (state.sseAbort) { state.sseAbort.abort(); state.sseAbort = null; }
  }

  function revokePairingSvg() {
    if (state.pairingSvgUrl) {
      try { URL.revokeObjectURL(state.pairingSvgUrl); } catch {}
      state.pairingSvgUrl = '';
    }
  }

  function syncVoiceButton(voiceState) {
    const btn = el('comm-voice-btn');
    const replayBtn = el('comm-replay-btn');
    const speechRow = el('comm-host-speech');
    const voiceOn = window.ModestyWelcomeAudio?.isVoiceEnabled?.() ?? true;
    const isSpeaking = voiceState === 'speaking' || Boolean(window.ModestyWelcomeAudio?.isSpeaking?.());
    const isBlocked = voiceState === 'blocked' || Boolean(window.ModestyWelcomeAudio?.isAudioBlocked?.());

    if (btn) {
      btn.textContent = voiceOn ? 'VOICE: ON' : 'VOICE: OFF';
      btn.setAttribute('aria-pressed', voiceOn ? 'true' : 'false');
      btn.classList.toggle('is-active', voiceOn);
    }
    if (speechRow) {
      speechRow.classList.toggle('is-speaking', isSpeaking);
    }
    if (replayBtn) {
      if (!voiceOn) {
        replayBtn.textContent = 'LISTEN';
        replayBtn.title = 'Turn host voice on and speak this line';
      } else if (isBlocked) {
        replayBtn.textContent = 'LISTEN';
        replayBtn.title = 'Click to hear Modesty speak';
      } else if (isSpeaking) {
        replayBtn.textContent = 'SPEAKING';
        replayBtn.title = 'Replay host line';
      } else {
        replayBtn.textContent = 'REPLAY';
        replayBtn.title = 'Hear this line again';
      }
    }
  }

  function speakCurrentPlate(force) {
    if (!state.open) return;
    window.ModestyWelcomeAudio?.speakPlate?.(state.plate, { force: Boolean(force) });
  }

  function ensureBackdrop() {
    let backdrop = el('welcome-stage-backdrop');
    if (backdrop) return backdrop;

    backdrop = document.createElement('div');
    backdrop.id = 'welcome-stage-backdrop';
    backdrop.className = 'welcome-stage-backdrop hidden';
    backdrop.setAttribute('role', 'dialog');
    backdrop.setAttribute('aria-modal', 'true');
    backdrop.setAttribute('aria-labelledby', 'comm-plate-heading');
    backdrop.innerHTML = `
      <div class="comm-chassis" id="comm-chassis">
        <header class="comm-header">
          <div class="comm-brand">
            <span class="comm-led" aria-hidden="true"></span>
            <span class="comm-brand-code">MODESTY</span>
          </div>
          <nav class="comm-step-rail" id="comm-step-rail" aria-label="Commissioning steps"></nav>
          <div class="comm-header-acts">
            <button type="button" class="comm-key-sm" id="comm-voice-btn" aria-pressed="true" title="Toggle Modesty spoken host voice">VOICE: ON</button>
            <button type="button" class="comm-key-sm" id="comm-close-btn" title="Close (Esc)">CLOSE</button>
          </div>
        </header>

        <div class="comm-stage-scroll" id="comm-stage-scroll">
          <div class="comm-host-hero">
            <div class="comm-mouse-stage" id="comm-mouse-stage" role="button" tabindex="0" aria-label="Modesty geometric host. Click to replay spoken line."></div>
            <div class="comm-host-speech" id="comm-host-speech">
              <span class="comm-voice-led" aria-hidden="true"></span>
              <h1 class="comm-host-line" id="comm-plate-heading"></h1>
              <button type="button" class="comm-key-sm comm-replay-btn" id="comm-replay-btn" title="Hear this line again">REPLAY</button>
            </div>
          </div>

          <section class="comm-plate-col" id="comm-plate-col"></section>
        </div>

        <div class="comm-install-dock hidden" id="comm-install-dock" aria-live="polite"></div>
      </div>
    `;
    document.body.appendChild(backdrop);

    el('comm-close-btn')?.addEventListener('click', () => close({ markCompleted: false }));
    el('comm-voice-btn')?.addEventListener('click', () => {
      const on = window.ModestyWelcomeAudio?.toggleVoiceEnabled?.();
      syncVoiceButton(on ? 'idle' : 'idle');
      if (on) speakCurrentPlate(true);
    });
    el('comm-replay-btn')?.addEventListener('click', () => {
      if (!window.ModestyWelcomeAudio?.isVoiceEnabled?.()) {
        window.ModestyWelcomeAudio?.setVoiceEnabled?.(true);
        syncVoiceButton('idle');
      }
      state.stageCtrl?.triggerPulse?.('crown');
      speakCurrentPlate(true);
    });

    const chassis = el('comm-chassis');
    const stageHost = el('comm-mouse-stage');
    if (chassis && stageHost) {
      chassis.addEventListener('pointerdown', () => {
        window.ModestyWelcomeAudio?.unlockPending?.();
      });
      chassis.addEventListener('pointermove', (e) => {
        if (!state.stageCtrl) return;
        const r = stageHost.getBoundingClientRect();
        if (!r.width || !r.height) return;
        const nx = (e.clientX - (r.left + r.width / 2)) / (r.width * 1.15);
        const ny = -(e.clientY - (r.top + r.height / 2)) / (r.height * 1.15);
        state.stageCtrl.setPointer(nx, ny);
      });
      stageHost.addEventListener('click', () => {
        state.stageCtrl?.handleClick?.();
        if (window.ModestyWelcomeAudio?.isVoiceEnabled?.()) {
          speakCurrentPlate(true);
        } else {
          clickSound('detent');
        }
      });
      stageHost.addEventListener('keydown', (e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          state.stageCtrl?.handleClick?.();
          if (window.ModestyWelcomeAudio?.isVoiceEnabled?.()) {
            speakCurrentPlate(true);
          }
        }
      });
    }
    return backdrop;
  }

  function renderStepRail() {
    const rail = el('comm-step-rail');
    if (!rail) return;
    const curIdx = PLATES.indexOf(state.plate);
    rail.innerHTML = PLATES.map((id, i) => {
      const meta = PLATE_META[id];
      const cls = i < curIdx ? 'done' : i === curIdx ? 'active' : '';
      return `
        <button type="button" class="comm-rail-step ${cls}" data-jump-plate="${id}" aria-current="${i === curIdx ? 'step' : 'false'}">
          <span class="comm-rail-num">${meta.idx}</span>
          <span class="comm-rail-lbl">${meta.short}</span>
        </button>
      `;
    }).join('');
    rail.querySelectorAll('[data-jump-plate]').forEach((btn) => {
      btn.addEventListener('click', () => {
        clickSound('detent');
        goToPlate(btn.dataset.jumpPlate);
      });
    });
  }

  function renderInstallDock() {
    const dock = el('comm-install-dock');
    if (!dock) return;
    if (!state.installStarted || !state.job) {
      dock.classList.add('hidden');
      return;
    }
    const job = state.job;
    const pct = Math.max(0, Math.min(100, Number(job.progress_pct) || 0));
    const labels = {
      queued: 'QUEUED',
      downloading: 'DOWNLOADING WEIGHTS',
      verifying: 'VERIFYING SHA-256',
      launching: 'STARTING LOCAL ENGINE',
      ready: 'ENGINE ONLINE',
      error: 'SETUP INTERRUPTED',
    };
    dock.classList.remove('hidden');
    dock.dataset.stage = job.stage || 'queued';
    dock.innerHTML = `
      <div class="comm-dock-row">
        <span class="comm-dock-led" aria-hidden="true"></span>
        <span class="comm-dock-stage">${esc(labels[job.stage] || 'CALIBRATING')}</span>
        <span class="comm-dock-meta">${esc(job.total_bytes ? `${formatBytes(job.received_bytes)} / ${formatBytes(job.total_bytes)}` : (job.message || ''))}</span>
        <span class="comm-dock-pct">${pct.toFixed(0)}%</span>
      </div>
      <div class="comm-dock-bar"><div class="comm-dock-fill" style="width:${pct.toFixed(1)}%"></div></div>
      ${job.error ? `<div class="comm-dock-err" role="alert">${esc(job.error)} <button type="button" class="comm-key-sm" id="comm-retry-install">Retry</button></div>` : ''}
    `;
    el('comm-retry-install')?.addEventListener('click', () => startInstall());
  }

  async function loadEngineData() {
    state.loadingHw = true;
    state.hwError = '';
    if (state.plate === 'engine') renderPlate();
    try {
      const [statusRes, recRes] = await Promise.all([
        state.host?.apiFetch?.('/api/status').catch(() => null),
        state.host?.apiFetch?.('/api/setup/recommendations?refresh=0').catch(() => null),
      ]);
      if (statusRes && statusRes.ok) {
        const st = await statusRes.json().catch(() => null);
        if (st?.basalt?.reachable && st?.basalt?.loaded) {
          state.engineAlreadyReady = true;
          state.activeModelName = st.active_model || st.basalt?.model || 'Local model';
        }
      }
      if (recRes && recRes.ok) {
        const rec = await recRes.json().catch(() => null);
        if (rec) {
          state.hardware = rec.hardware || null;
          state.noFitMessage = rec.no_fit_message || '';
          state.packs = Array.isArray(rec.recommendations) ? rec.recommendations : [];
          const pick = state.packs.find((p) => p.compatible && p.recommended) || state.packs.find((p) => p.compatible);
          state.selectedPackId = pick ? pick.pack.pack_id : '';
        }
      }
    } catch (err) {
      state.hwError = err?.message || 'Unable to inspect local hardware.';
    } finally {
      state.loadingHw = false;
      if (state.open && state.plate === 'engine') renderPlate();
    }
  }

  async function loadPhonePairingPreview() {
    if (state.deviceMode !== 'pc_and_phone' || !state.host?.apiFetch) return;
    try {
      const [metaRes, svgRes] = await Promise.all([
        state.host.apiFetch('/api/pairing').catch(() => null),
        state.host.apiFetch(`/api/pairing.svg?t=${Date.now()}`).catch(() => null),
      ]);
      if (metaRes && metaRes.ok) {
        state.pairingMeta = await metaRes.json().catch(() => null);
      }
      if (svgRes && svgRes.ok) {
        const blob = await svgRes.blob();
        revokePairingSvg();
        state.pairingSvgUrl = URL.createObjectURL(blob);
      }
      if (state.open && state.plate === 'commission') renderPlate();
    } catch {}
  }

  async function onInstallDone(job) {
    stopTracking();
    state.job = job;
    renderInstallDock();
    if (job.stage === 'error') return;
    try {
      await state.host?.apiFetch?.('/api/setup/complete', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ pack_id: state.selectedPackId }),
      });
    } catch {}
    await state.host?.pollStatus?.();
    state.engineAlreadyReady = true;
    clickSound('confirm');
    goToPlate('commission');
  }

  function trackInstall(jobId) {
    stopTracking();
    const poll = async () => {
      try {
        const r = await state.host?.apiFetch?.(`/api/setup/progress/${encodeURIComponent(jobId)}`);
        if (r && r.ok) {
          const d = await r.json();
          if (d?.job) {
            state.job = d.job;
            renderInstallDock();
            if (d.job.done) { await onInstallDone(d.job); return; }
          }
        }
      } catch {}
      state.pollTimer = setTimeout(poll, 700);
    };
    const sse = async () => {
      if (typeof state.host?.apiStreamFetch !== 'function' || typeof state.host?.readSseEvents !== 'function') {
        state.pollTimer = setTimeout(poll, 400);
        return;
      }
      const ac = new AbortController();
      state.sseAbort = ac;
      let sawDone = false;
      try {
        const res = await state.host.apiStreamFetch(`/api/setup/progress/${encodeURIComponent(jobId)}?stream=1`, {
          method: 'GET',
          headers: { Accept: 'text/event-stream' },
          signal: ac.signal,
        });
        if (!res.ok || !res.body) throw new Error('SSE unavailable');
        await state.host.readSseEvents(res, async (payload) => {
          if (!payload || typeof payload !== 'object') return;
          state.job = payload;
          renderInstallDock();
          if (payload.done) { sawDone = true; await onInstallDone(payload); }
        });
      } catch {}
      if (!ac.signal.aborted && !sawDone) state.pollTimer = setTimeout(poll, 400);
    };
    sse();
  }

  async function startInstall() {
    if (!state.selectedPackId || !state.host?.apiFetch) return;
    state.installStarted = true;
    state.job = { stage: 'queued', progress_pct: 2, message: 'Preparing verified download...' };
    renderInstallDock();
    try {
      const res = await state.host.apiFetch('/api/setup/install', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ pack_id: state.selectedPackId }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok || !data?.job_id) throw new Error(data?.error || `Install failed (HTTP ${res.status})`);
      state.jobId = data.job_id;
      if (data.job) state.job = data.job;
      renderInstallDock();
      trackInstall(data.job_id);
    } catch (err) {
      state.job = { stage: 'error', progress_pct: 0, error: err?.message || 'Download failed.' };
      renderInstallDock();
    }
  }

  async function commitCommissioning() {
    state.saving = true;
    state.saveError = '';
    renderPlate();

    const profile = {
      userName: state.userName.trim(),
      userRole: state.userRole.trim(),
      useCases: state.useCases.slice(),
      todayGoal: state.todayGoal.trim(),
      comfortTier: state.comfortTier,
      guardrails: state.guardrails.slice(),
      offLimits: state.offLimits.trim(),
      outputMode: state.outputMode,
      deviceMode: state.deviceMode,
    };

    try {
      if (state.host?.apiFetch) {
        // Permissions first: they matter most if the second save fails.
        await saveStep('your permission choice', '/api/settings', buildPolicyPatch(profile.comfortTier));

        // Add to the USER.md that is there. If it cannot be read, leave it alone.
        let current = null;
        try {
          const memRes = await state.host.apiFetch('/api/memory');
          current = memRes?.ok ? (await memRes.json())?.user : null;
        } catch {}
        if (typeof current !== 'string') {
          throw new Error('Your permission choice is saved, but your existing profile could not be read, so it was left unchanged. Try again.');
        }
        await saveStep('your profile', '/api/memory', { user: buildUserProfileMarkdown(current, profile) });
        try { await state.host.pollStatus?.(); } catch {}
      }

      window.ModestyOutputMode?.setOutputMode?.(profile.outputMode);
      if (profile.outputMode === 'plain') {
        window.ModestyOutputMode?.setPlainReplyStyle?.(true);
      }
      saveLocalProfile(profile);

      clickSound('confirm');
      state.saving = false;
      close({ markCompleted: true });
      applyPersonalizedEmptyState(profile);
      return true;
    } catch (err) {
      state.saving = false;
      state.saveError = err?.message || 'Could not save your setup. Try again.';
      renderPlate();
      return false;
    }
  }

  async function saveStep(what, path, body) {
    let res = null;
    try {
      res = await state.host.apiFetch(path, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body),
      });
    } catch {}
    if (res?.ok) return;
    const detail = res ? String(await res.text?.().catch(() => '') || '').trim().slice(0, 200) : '';
    throw new Error(`Could not save ${what}. ${detail || (res ? `The gateway answered with error ${res.status}.` : 'The gateway did not answer.')}`);
  }

  function applyPersonalizedEmptyState(profile) {
    const p = profile || loadSavedProfile();
    if (!p) return;
    const heading = document.querySelector('#empty-state .empty-heading');
    if (heading && p.userName) {
      heading.textContent = `Ready when you are, ${p.userName}.`;
    }
  }

  function renderPlate() {
    const col = el('comm-plate-col');
    const hostLineEl = el('comm-plate-heading');
    if (!col) return;
    renderStepRail();
    renderInstallDock();
    syncVoiceButton();

    if (hostLineEl) {
      hostLineEl.textContent = getHostLine(state.plate);
    }

    if (state.plate === 'intro') {
      col.innerHTML = `
        <div class="comm-field-grid">
          <label class="comm-field">
            <span class="comm-field-lbl">How should I address you?</span>
            <input type="text" id="comm-name-input" maxlength="48" placeholder="First name (optional)" value="${esc(state.userName)}" />
          </label>
          <label class="comm-field">
            <span class="comm-field-lbl">What fills most of your week?</span>
            <input type="text" id="comm-role-input" maxlength="120" placeholder="e.g. Running a small business, writing, managing home, engineering" value="${esc(state.userRole)}" />
          </label>
        </div>
        <div class="comm-plate-foot">
          <span class="comm-foot-hint">Saved to USER.md when you finish. It stays on this computer unless you choose Modesty Pro.</span>
          <div class="comm-foot-acts">
            <button type="button" class="comm-key-primary" id="comm-next-btn">Continue</button>
          </div>
        </div>
      `;
      const nameInput = el('comm-name-input');
      const roleInput = el('comm-role-input');
      nameInput?.addEventListener('input', (e) => { state.userName = e.target.value; });
      roleInput?.addEventListener('input', (e) => { state.userRole = e.target.value; });
      const onEnter = (e) => {
        if (e.key === 'Enter') {
          e.preventDefault();
          clickSound('detent');
          goToPlate('purpose');
        }
      };
      nameInput?.addEventListener('keydown', onEnter);
      roleInput?.addEventListener('keydown', onEnter);
      el('comm-next-btn')?.addEventListener('click', () => { clickSound('detent'); goToPlate('purpose'); });
      return;
    }

    if (state.plate === 'purpose') {
      const chosen = new Set(state.useCases);
      col.innerHTML = `
        <div class="comm-key-grid cols-2" role="group" aria-label="Use cases">
          ${USE_CASES.map((u) => {
            const on = chosen.has(u.id);
            return `
              <button type="button" class="comm-choice-key ${on ? 'selected' : ''}" data-use-case="${u.id}" aria-pressed="${on ? 'true' : 'false'}">
                <span class="comm-key-head">
                  <span class="comm-key-title">${esc(u.label)}</span>
                  <span class="comm-key-tick" aria-hidden="true"></span>
                </span>
                <span class="comm-key-sub">${esc(u.sub)}</span>
              </button>
            `;
          }).join('')}
        </div>
        <label class="comm-field">
          <span class="comm-field-lbl">Anything specific on your plate today? (optional)</span>
          <input type="text" id="comm-today-input" maxlength="140" placeholder="e.g. Organizing tax folders, drafting a letter, tidying notes" value="${esc(state.todayGoal)}" />
        </label>
        <div class="comm-plate-foot">
          <button type="button" class="comm-key-ghost" id="comm-back-btn">Back</button>
          <div class="comm-foot-acts">
            <button type="button" class="comm-key-primary" id="comm-next-btn">Continue</button>
          </div>
        </div>
      `;
      col.querySelectorAll('[data-use-case]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const id = btn.dataset.useCase;
          if (chosen.has(id)) chosen.delete(id);
          else chosen.add(id);
          state.useCases = Array.from(chosen);
          state.stageCtrl?.triggerPulse('select');
          clickSound('select');
          renderPlate();
        });
      });
      el('comm-today-input')?.addEventListener('input', (e) => { state.todayGoal = e.target.value; });
      el('comm-back-btn')?.addEventListener('click', () => { clickSound('detent'); goToPlate('intro'); });
      el('comm-next-btn')?.addEventListener('click', () => { clickSound('detent'); goToPlate('boundaries'); });
      return;
    }

    if (state.plate === 'boundaries') {
      const activeGuards = new Set(state.guardrails);
      col.innerHTML = `
        <div class="comm-section-label">Action Comfort Level</div>
        <div class="comm-key-grid cols-3" role="radiogroup" aria-label="Action comfort level">
          ${COMFORT_TIERS.map((t) => {
            const on = state.comfortTier === t.id;
            return `
              <button type="button" class="comm-choice-key ${on ? 'selected' : ''}" data-comfort="${t.id}" role="radio" aria-checked="${on ? 'true' : 'false'}">
                <span class="comm-key-head">
                  <span class="comm-key-title">${esc(t.label)}</span>
                  <span class="comm-key-tag">${esc(t.tag)}</span>
                </span>
                <span class="comm-key-sub">${esc(t.sub)}</span>
              </button>
            `;
          }).join('')}
        </div>
        <div class="comm-section-label">Standing Instructions</div>
        <div class="comm-device-note">Modesty is told to follow these. They are not technical locks; the choice above is.</div>
        <div class="comm-guard-list">
          ${GUARDRAILS.map((g) => `
            <label class="comm-guard-row">
              <input type="checkbox" data-guardrail="${g.id}" ${activeGuards.has(g.id) ? 'checked' : ''} />
              <span>
                <span class="comm-guard-title">${esc(g.label)}</span>
                <span class="comm-guard-sub">${esc(g.sub)}</span>
              </span>
            </label>
          `).join('')}
        </div>
        <label class="comm-field">
          <span class="comm-field-lbl">Folders, accounts, or topics strictly off-limits (optional)</span>
          <input type="text" id="comm-offlimits-input" maxlength="160" placeholder="e.g. Tax returns, client folders, personal photos" value="${esc(state.offLimits)}" />
        </label>
        <div class="comm-plate-foot">
          <button type="button" class="comm-key-ghost" id="comm-back-btn">Back</button>
          <div class="comm-foot-acts">
            <button type="button" class="comm-key-primary" id="comm-next-btn">Continue</button>
          </div>
        </div>
      `;
      col.querySelectorAll('[data-comfort]').forEach((btn) => {
        btn.addEventListener('click', () => {
          state.comfortTier = btn.dataset.comfort || 'confirm';
          state.stageCtrl?.triggerPulse('select');
          clickSound('select');
          renderPlate();
        });
      });
      col.querySelectorAll('[data-guardrail]').forEach((inp) => {
        inp.addEventListener('change', () => {
          const id = inp.dataset.guardrail;
          if (inp.checked) activeGuards.add(id);
          else activeGuards.delete(id);
          state.guardrails = Array.from(activeGuards);
          clickSound('detent');
        });
      });
      el('comm-offlimits-input')?.addEventListener('input', (e) => { state.offLimits = e.target.value; });
      el('comm-back-btn')?.addEventListener('click', () => { clickSound('detent'); goToPlate('purpose'); });
      el('comm-next-btn')?.addEventListener('click', () => { clickSound('detent'); goToPlate('voice_devices'); });
      return;
    }

    if (state.plate === 'voice_devices') {
      col.innerHTML = `
        <div class="comm-section-label">Written Language &amp; Detail</div>
        <div class="comm-key-grid cols-3" role="radiogroup" aria-label="Language and detail">
          ${VOICE_MODES.map((v) => {
            const on = state.outputMode === v.id;
            return `
              <button type="button" class="comm-choice-key ${on ? 'selected' : ''}" data-voice="${v.id}" role="radio" aria-checked="${on ? 'true' : 'false'}">
                <span class="comm-key-head">
                  <span class="comm-key-title">${esc(v.label)}</span>
                </span>
                <span class="comm-key-sub">${esc(v.sub)}</span>
              </button>
            `;
          }).join('')}
        </div>
        <div class="comm-section-label">Devices</div>
        <div class="comm-key-grid cols-3" role="radiogroup" aria-label="Device setup">
          ${DEVICE_MODES.map((d) => {
            const on = state.deviceMode === d.id;
            return `
              <button type="button" class="comm-choice-key ${on ? 'selected' : ''}" data-device="${d.id}" role="radio" aria-checked="${on ? 'true' : 'false'}">
                <span class="comm-key-head">
                  <span class="comm-key-title">${esc(d.label)}</span>
                  <span class="comm-key-tick" aria-hidden="true"></span>
                </span>
                <span class="comm-key-sub">${esc(d.sub)}</span>
              </button>
            `;
          }).join('')}
        </div>
        <div class="comm-section-label">Where Modesty Runs</div>
        <div class="comm-key-grid cols-2" role="radiogroup" aria-label="Where Modesty runs">
          ${RUN_MODES.map((m) => {
            const on = state.runMode === m.id;
            const connected = m.id === 'pro_hosted' && proClient();
            return `
              <button type="button" class="comm-choice-key ${on ? 'selected' : ''}" data-run-mode="${m.id}" role="radio" aria-checked="${on ? 'true' : 'false'}">
                <span class="comm-key-head">
                  <span class="comm-key-title">${esc(m.label)}</span>
                  <span class="comm-key-tag">${esc(connected ? 'Connected' : m.tag)}</span>
                </span>
                <span class="comm-key-sub">${esc(m.sub)}</span>
              </button>
            `;
          }).join('')}
        </div>
        <div class="comm-plate-foot">
          <button type="button" class="comm-key-ghost" id="comm-back-btn">Back</button>
          <div class="comm-foot-acts">
            <button type="button" class="comm-key-primary" id="comm-next-btn">${state.runMode === 'pro_hosted' && !proClient() ? 'Enter Activation Key' : 'Continue'}</button>
          </div>
        </div>
      `;
      col.querySelectorAll('[data-run-mode]').forEach((btn) => {
        btn.addEventListener('click', () => {
          state.runMode = btn.dataset.runMode === 'pro_hosted' ? 'pro_hosted' : 'free_local';
          state.stageCtrl?.triggerPulse('select');
          clickSound('select');
          renderPlate();
        });
      });
      col.querySelectorAll('[data-voice]').forEach((btn) => {
        btn.addEventListener('click', () => {
          state.outputMode = btn.dataset.voice || 'plain';
          window.ModestyOutputMode?.setOutputMode?.(state.outputMode);
          state.stageCtrl?.triggerPulse('select');
          clickSound('select');
          renderPlate();
        });
      });
      col.querySelectorAll('[data-device]').forEach((btn) => {
        btn.addEventListener('click', () => {
          state.deviceMode = btn.dataset.device || 'single_pc';
          state.stageCtrl?.triggerPulse('select');
          clickSound('select');
          renderPlate();
        });
      });
      el('comm-back-btn')?.addEventListener('click', () => { clickSound('detent'); goToPlate('boundaries'); });
      el('comm-next-btn')?.addEventListener('click', () => { clickSound('detent'); continueFromRunMode(); });
      return;
    }

    if (state.plate === 'engine') {
      const hwDesc = describeHardwarePlainly(state.hardware);
      const compat = state.packs.filter((p) => p.compatible);
      const gpuStr = state.hardware?.gpus?.length
        ? state.hardware.gpus.map((g) => `${g.name} (${formatGib(g.vram_total_mib)})`).join(', ')
        : 'CPU only';
      const ramStr = state.hardware ? formatGib(state.hardware.ram?.total_mib) : '...';
      const diskStr = state.hardware ? formatBytes(state.hardware.disk?.free_bytes) : '...';

      const engineBody = state.engineAlreadyReady
        ? `
          <div class="comm-status-plate ok">
            <span class="comm-status-led" aria-hidden="true"></span>
            <div>
              <strong>LOCAL ENGINE ONLINE</strong>
              <p>Connected to <code>${esc(state.activeModelName)}</code>. Ready for immediate use with no download required.</p>
            </div>
          </div>
        `
        : state.loadingHw
          ? '<div class="comm-empty-box">Inspecting hardware and matching compatible offline model packs...</div>'
          : (compat.length > 0
            ? `
              <div class="comm-key-grid cols-1">
                ${compat.slice(0, 3).map((rec) => {
                  const p = rec.pack;
                  const on = state.selectedPackId === p.pack_id;
                  return `
                    <button type="button" class="comm-choice-key ${on ? 'selected' : ''}" data-pack="${esc(p.pack_id)}" aria-pressed="${on ? 'true' : 'false'}">
                      <span class="comm-key-head">
                        <span class="comm-key-title">${esc(p.display_name)}</span>
                        <span class="comm-key-tag">${rec.recommended ? 'Recommended' : `${esc(String(rec.tradeoffs?.size_gib ?? ''))} GB`}</span>
                      </span>
                      <span class="comm-key-sub">${esc(rec.tradeoffs?.note || p.plain_note || rec.fit_reason || '')}</span>
                    </button>
                  `;
                }).join('')}
              </div>
            `
            : `<div class="comm-empty-box">${esc(state.noFitMessage || `${hwDesc.summary} You can configure or change local models anytime in Settings -> General.`)}</div>`);

      col.innerHTML = `
        ${state.hardware ? `
          <div class="comm-spec-strip">
            <div class="comm-spec-cell"><span>GPU</span><strong>${esc(gpuStr)}</strong></div>
            <div class="comm-spec-cell"><span>MEMORY</span><strong>${esc(ramStr)}</strong></div>
            <div class="comm-spec-cell"><span>FREE DISK</span><strong>${esc(diskStr)}</strong></div>
          </div>
        ` : ''}
        ${state.hwError ? `<div class="comm-err-line" role="alert">${esc(state.hwError)}</div>` : ''}
        ${engineBody}
        <div class="comm-plate-foot">
          <button type="button" class="comm-key-ghost" id="comm-back-btn">Back</button>
          <div class="comm-foot-acts">
            ${!state.engineAlreadyReady && compat.length > 0 && state.selectedPackId && !state.installStarted
              ? '<button type="button" class="comm-key-ghost" id="comm-install-btn">Download &amp; Verify</button>'
              : ''}
            <button type="button" class="comm-key-primary" id="comm-next-btn">Review Profile</button>
          </div>
        </div>
      `;

      col.querySelectorAll('[data-pack]').forEach((btn) => {
        btn.addEventListener('click', () => {
          state.selectedPackId = btn.dataset.pack || '';
          clickSound('select');
          renderPlate();
        });
      });
      el('comm-install-btn')?.addEventListener('click', () => { clickSound('select'); startInstall(); });
      el('comm-back-btn')?.addEventListener('click', () => { clickSound('detent'); goToPlate('voice_devices'); });
      el('comm-next-btn')?.addEventListener('click', () => { clickSound('detent'); goToPlate('commission'); });
      return;
    }

    // Plate 06: Commission Build Sheet
    const tierObj = COMFORT_TIERS.find((t) => t.id === state.comfortTier) || COMFORT_TIERS[0];
    const voiceObj = VOICE_MODES.find((v) => v.id === state.outputMode) || VOICE_MODES[0];
    const devObj = DEVICE_MODES.find((d) => d.id === state.deviceMode) || DEVICE_MODES[0];
    const focusNames = state.useCases.map((id) => USE_CASES.find((u) => u.id === id)?.label || id);
    const scopeRec = pickRecommendedScope(state.useCases, state.guardrails);
    const starters = buildPersonalizedStarters(state.useCases, state.outputMode);
    const profileTag = state.userName.trim() ? `COMMISSION BUILD SHEET // ${state.userName.trim().toUpperCase()}` : 'COMMISSION BUILD SHEET';

    const pro = proClient();

    let deviceExtra = '';
    if (state.deviceMode === 'pc_and_phone') {
      deviceExtra = state.pairingSvgUrl
        ? `
          <div class="comm-device-card">
            <img src="${esc(state.pairingSvgUrl)}" alt="Phone pairing QR code" class="comm-qr-img" />
            <div>
              <strong>Phone Pairing Ready</strong>
              <p>Open the Modesty companion app on your phone and scan this local QR code to connect privately.</p>
            </div>
          </div>
        `
        : '<div class="comm-device-note">Phone pairing QR is available anytime under Settings -> General -> Mobile Pairing.</div>';
    } else if (state.deviceMode === 'multi_device') {
      deviceExtra = '<div class="comm-device-note">To link additional computers or household channels, open Settings -> Channels or Tools -> Peers once inside.</div>';
    }

    col.innerHTML = `
      <div class="comm-section-label">${esc(profileTag)}</div>
      <div class="comm-manifest">
        <div class="comm-manifest-row"><span>FOCUS</span><strong>${esc(focusNames.join(', ') || 'General desk work')}</strong></div>
        <div class="comm-manifest-row"><span>STYLE</span><strong>${esc(voiceObj.label)}</strong></div>
        <div class="comm-manifest-row"><span>POLICY</span><strong>${esc(tierObj.label)}</strong></div>
        <div class="comm-manifest-row"><span>SUGGESTED SCOPE</span><strong>${esc(scopeRec)}${state.offLimits.trim() ? ` · Off-limits: ${esc(state.offLimits.trim())}` : ''}</strong></div>
        <div class="comm-manifest-row"><span>DEVICES</span><strong>${esc(devObj.label)}</strong></div>
        <div class="comm-manifest-row"><span>ENGINE</span><strong>${esc(pro ? 'Modesty Pro (hosted)' : state.engineAlreadyReady ? state.activeModelName : (state.selectedPackId || 'Configure in Settings'))}</strong></div>
      </div>
      ${deviceExtra}
      ${pro ? '<div class="comm-device-note">Your profile and permissions will be saved on your hosted Modesty Pro gateway, not on this computer.</div>' : ''}
      ${state.saveError ? `<div class="comm-err-line" role="alert">${esc(state.saveError)}</div>` : ''}
      <div class="comm-starter-strip">
        <div class="comm-section-label">Or save and begin directly with</div>
        <div class="comm-starter-row">
          ${starters.map((s) => `<button type="button" class="comm-starter-chip" data-start-prompt="${esc(s.prompt)}">${esc(s.label)}</button>`).join('')}
        </div>
      </div>
      <div class="comm-plate-foot">
        <button type="button" class="comm-key-ghost" id="comm-back-btn">Back</button>
        <div class="comm-foot-acts">
          <button type="button" class="comm-key-primary" id="comm-save-btn" ${state.saving ? 'disabled' : ''}>${state.saving ? 'Saving...' : 'Save & Enter Workspace'}</button>
        </div>
      </div>
    `;

    el('comm-back-btn')?.addEventListener('click', () => { clickSound('detent'); goToPlate(state.runMode === 'pro_hosted' ? 'voice_devices' : 'engine'); });
    el('comm-save-btn')?.addEventListener('click', () => commitCommissioning());
    col.querySelectorAll('[data-start-prompt]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        const prompt = btn.dataset.startPrompt || '';
        const saved = await commitCommissioning();
        if (saved && prompt && state.host?.prefillComposer) {
          state.host.prefillComposer(prompt);
        }
      });
    });
  }

  // Pro runs on a hosted gateway, so it skips the local engine step. Free goes through it,
  // disconnecting a hosted gateway first if one is connected.
  async function continueFromRunMode() {
    const wizard = window.StudioModules?.SetupWizard;
    if (state.runMode === 'pro_hosted') {
      if (proClient()) { goToPlate('commission'); return; }
      await wizard?.open?.({
        step: 'pro_activate',
        onClose: () => {
          state.runMode = proClient() ? 'pro_hosted' : 'free_local';
          if (!state.open) return;
          if (proClient()) goToPlate('commission');
          else renderPlate();
        },
      });
      return;
    }
    if (proClient()) await wizard?.disconnectPro?.();
    goToPlate('engine');
  }

  function goToPlate(plate, opts = {}) {
    if (!PLATES.includes(plate)) return;
    // The step rail can jump anywhere. Pro has no local engine step, and its key comes first.
    if (state.runMode === 'pro_hosted') {
      if (!proClient() && (plate === 'engine' || plate === 'commission')) plate = 'voice_devices';
      else if (plate === 'engine') plate = 'commission';
    }
    state.plate = plate;
    if (plate === 'engine') {
      state.stageCtrl?.setMode('calibrating');
      loadEngineData();
    } else if (plate === 'commission') {
      state.stageCtrl?.setMode('ready');
      state.stageCtrl?.triggerPulse('ready');
      loadPhonePairingPreview();
    } else if (plate === 'purpose' || plate === 'boundaries') {
      state.stageCtrl?.setMode('active');
    } else {
      state.stageCtrl?.setMode('idle');
    }
    renderPlate();
    if (!opts.silent && state.open) {
      speakCurrentPlate(false);
    }
  }

  function open(opts = {}) {
    const backdrop = ensureBackdrop();
    const saved = loadSavedProfile();
    if (saved) {
      state.userName = saved.userName || state.userName;
      state.userRole = saved.userRole || state.userRole;
      if (Array.isArray(saved.useCases) && saved.useCases.length) state.useCases = saved.useCases.slice();
      state.todayGoal = saved.todayGoal || '';
      state.comfortTier = saved.comfortTier || state.comfortTier;
      if (Array.isArray(saved.guardrails)) state.guardrails = saved.guardrails.slice();
      state.offLimits = saved.offLimits || '';
      state.deviceMode = saved.deviceMode || state.deviceMode;
    }
    state.outputMode = window.ModestyOutputMode?.getOutputMode?.() || saved?.outputMode || 'plain';
    state.runMode = proClient() ? 'pro_hosted' : 'free_local';
    state.open = true;
    state.saveError = '';
    backdrop.classList.remove('hidden');
    syncVoiceButton();

    const stageHost = el('comm-mouse-stage');
    if (stageHost && window.ModestyObsidianMouse?.createStage) {
      state.stageCtrl?.dispose?.();
      state.stageCtrl = window.ModestyObsidianMouse.createStage(stageHost, { mode: 'idle', hero: true });
      state.stageCtrl?.start?.();
    }

    state.unsubLevel?.();
    state.unsubVoiceState?.();
    state.unsubLevel = window.ModestyWelcomeAudio?.onLevel?.((lvl) => {
      state.stageCtrl?.setSpeechLevel?.(lvl);
    }) || null;
    state.unsubVoiceState = window.ModestyWelcomeAudio?.onStateChange?.((st) => {
      syncVoiceButton(st);
    }) || null;

    window.StudioModules?.ModalManager?.open?.(backdrop, () => close({ markCompleted: false }), {
      label: 'Modesty Personal Commissioning',
      initialFocus: '#comm-name-input',
    });
    goToPlate(opts.plate && PLATES.includes(opts.plate) ? opts.plate : 'intro', { silent: Boolean(opts.silent) });
  }

  function close(opts = {}) {
    if (opts.markCompleted) {
      try { localStorage.setItem(COMPLETED_KEY, '1'); } catch {}
    }
    state.open = false;
    stopTracking();
    revokePairingSvg();
    window.ModestyWelcomeAudio?.stopVoice?.();
    state.unsubLevel?.();
    state.unsubLevel = null;
    state.unsubVoiceState?.();
    state.unsubVoiceState = null;
    state.stageCtrl?.dispose?.();
    state.stageCtrl = null;
    const backdrop = el('welcome-stage-backdrop');
    if (backdrop) {
      backdrop.classList.add('hidden');
      window.StudioModules?.ModalManager?.close?.(backdrop);
    }
  }

  async function init(host) {
    state.host = host || {};
    el('set-open-welcome-tour')?.addEventListener('click', () => open({ plate: 'intro' }));

    applyPersonalizedEmptyState();

    try {
      const done = localStorage.getItem(COMPLETED_KEY) === '1';
      const setupDismissed = localStorage.getItem('modesty_setup_dismissed') === '1';
      if (done || setupDismissed || proClient() || !host?.apiFetch) return;
      const healthRes = await host.apiFetch('/api/status').catch(() => null);
      const health = healthRes && healthRes.ok ? await healthRes.json().catch(() => null) : null;
      if (health?.basalt?.reachable && health?.basalt?.loaded) return;
      const res = await host.apiFetch('/api/setup/status');
      if (!res.ok) return;
      const st = await res.json().catch(() => null);
      if (st?.first_run_needed && !st?.engine_running) {
        open({ plate: 'intro' });
      }
    } catch {}
  }

  const api = {
    PLATES,
    COMPLETED_KEY,
    PROFILE_KEY,
    USE_CASES,
    COMFORT_TIERS,
    GUARDRAILS,
    VOICE_MODES,
    DEVICE_MODES,
    RUN_MODES,
    DEFAULT_HOST_LINES,
    getHostLine,
    describeHardwarePlainly,
    buildPolicyPatch,
    pickRecommendedScope,
    buildPersonalizedStarters,
    buildUserProfileMarkdown,
    init,
    open,
    close,
    goToPlate,
    continueFromRunMode,
    commitCommissioning,
    isOpen: () => state.open,
    getState: () => ({ ...state, stageCtrl: null }),
  };

  if (typeof window !== 'undefined') {
    window.StudioModules = window.StudioModules || {};
    window.StudioModules.WelcomeExperience = api;
  }
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  }
})();
