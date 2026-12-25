/* Modesty Desktop - Interactive Onboarding Guide & Tutorials (Zero-Build, Accessible)
 * - Dual-track onboarding: First-Timer tutorials & Experienced User deep-dive (TIR, RSI, Local vs Cloud)
 * - Reusable renderers embedded into SetupWizard (Step 2 'While You Wait' & Step 4 Walkthrough)
 * - Standalone replayable modal accessible from Settings, Ctrl+K Omnibox, and the empty chat screen
 * - Clickable starter prompts prefill and focus the chat composer without auto-sending
 * - Zero em dashes (enforced by ui-core.test.mjs)
 */
(() => {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const STARTER_PROMPTS = [
    {
      id: 'explore-scope',
      title: 'Inspect Your Current Scope',
      tag: 'Read-only',
      desc: 'Learn which workspace scope is active, which tools are available, and which actions require approval.',
      prompt: 'Explain what workspace scope I am in, which tools are available here, and what actions require my approval.',
    },
    {
      id: 'summarize-folder',
      title: 'Summarize Local Files Safely',
      tag: 'Read-only',
      desc: 'Have Modesty read files in your active workspace and report back without modifying disk.',
      prompt: 'Inspect the files in my current folder and give me a short summary without editing anything.',
    },
    {
      id: 'plan-before-edit',
      title: 'Draft a Plan Before Editing',
      tag: 'Confirm first',
      desc: 'Practice the review-before-write workflow where Modesty outlines changes and waits for your sign-off.',
      prompt: 'Help me outline a clear checklist for my next task and wait for my approval before writing any files.',
    },
  ];

  const LOCAL_VS_CLOUD_ROWS = [
    {
      area: 'Data & Secrets',
      cloud: 'Prompts and attached files are sent to the provider and kept under its policy.',
      modesty: 'With a local engine, prompts and history stay on this computer. Secrets sit in an XChaCha20-Poly1305 vault, and a redactor removes known key formats from prompts and logs. If you connect Modesty Pro or another server, your prompts go to that server.',
    },
    {
      area: 'Tool Execution',
      cloud: 'Tools usually run as separate requests, with a round trip for each step.',
      modesty: 'With Barbatos TIR (kernel_merge), read-only inspection, math, and shadow tests run inside the decode loop, without a round trip for each step.',
    },
    {
      area: 'Context & Speed',
      cloud: 'Usually a subscription or a price per token, with rate limits.',
      modesty: 'Frozen per-turn system prompts plus Outer KV-Fold keep the local KV cache reusable, with no price per token on your own hardware.',
    },
    {
      area: 'File Safety & Audit',
      cloud: 'Depends on the product. Actions often run in a remote sandbox with the provider\'s own logs.',
      modesty: 'Tiered Auto/Confirm/Deny policy, hard-deny destructive filters, automatic rollback backups, and a SHA-256 hash-chained append-only audit log.',
    },
    {
      area: 'Customization',
      cloud: 'Limited to the settings the provider offers.',
      modesty: 'Own your SOUL.md, USER.md, compact MEMORY.md, workspace scopes, MCP plugins, themes, terminal app, and portable USB mode.',
    },
  ];

  const FIRST_TIMER_CARDS = [
    {
      num: '01',
      title: 'How Modesty Works on Your Machine',
      body: 'Modesty runs an AI workspace locally against Barbatos (or any OpenAI-compatible server you choose). Your conversations live in a local SQLite database. With a local engine, your prompts stay on this computer too. If you pick a hosted server such as Modesty Pro, they go to that server.',
      bullets: [
        'Start with read-only prompts to inspect files, summarize notes, or draft plans.',
        'Switch between quick replies and deeper reasoning using the Thinking Depth control in the composer.',
      ],
    },
    {
      num: '02',
      title: 'Approvals, Backups & Undo',
      body: 'By default, Modesty asks before it changes anything. Every tool action follows one of three rules, and you can change them in Settings -> Permissions.',
      bullets: [
        'Auto: safe read-only inspections and verified low-risk steps.',
        'Confirm: file writes, shell commands, and outgoing messages pause for your click. If you chose "Edit files without asking" during setup, file writes do not pause.',
        'Deny: destructive commands (such as wiping drives or shutting down the host) are always blocked, even in auto-approve mode.',
        'Automatic snapshots save originals under ~/.modesty/backups/ before diffs apply, and every event chains into ~/.modesty/audit.db.',
      ],
    },
    {
      num: '03',
      title: 'Workspace Scopes & Sealed Secrets',
      body: 'Scopes separate different kinds of work so folders and telemetry never mix.',
      bullets: [
        'Built-in scopes include code, accounting, ops, and personal, each confined to its own allowed workspace roots.',
        'The accounting and personal scopes set no_rsi_export = true, so their turns never enter telemetry exports.',
        'Store API tokens in Settings -> Connectors & Keys (~/.modesty/vault.enc) instead of pasting them into chat.',
      ],
    },
    {
      num: '04',
      title: 'Make It Fit Your Desk & Phone',
      body: 'Change how Modesty looks and reach it from your phone.',
      bullets: [
        'Open Settings -> Appearance to pick a theme, or build your own in Theme Studio.',
        'Press Ctrl+K anytime to open the Omnibox to jump between threads, panels, and guides.',
        'Pair the free mobile app with the QR code in Settings -> Devices. Treat that code like a password.',
      ],
    },
  ];

  const EXPERIENCED_CARDS = [
    {
      num: '01',
      title: 'Tool-Integrated Reasoning (TIR): Inner Loop vs Outer Membrane',
      body: 'Many agent harnesses send every ls, grep, file read, calculation, and unit test through an outer HTTP tool call. Each hop adds latency and can cost KV cache reuse.',
      bullets: [
        'Inner Loop (Barbatos decode loop, tir_mode = "kernel_merge"): read-only inspection (fs_inspect, kb_recall, sys_probe), math (python_calc), and shadow testing (sandbox_shell, sandbox_patch, sandbox_test, sandbox_diff) run inside one streaming decode turn.',
        'Outer Membrane (Modesty in Rust): owns persistent file writes, terminal execution, encrypted secrets, SSRF-blocked fetches, approval queues, and SHA-256 hash-chained audit logging.',
        'Fallback Modes: set tir_mode = "intercept" for proxy capture or tir_mode = "off" to run Modesty outer tools against any standard OpenAI-compatible server (vLLM, llama.cpp, SGLang, or cloud APIs).',
        'Live Visibility: expand the ReasoningPanel during or after a turn to inspect TIR hop pills, tool summaries, and elapsed timing.',
      ],
    },
    {
      num: '02',
      title: 'Recursive Self-Improvement (RSI): Zero-PII Telemetry & Feedback',
      body: 'Modesty tracks objective execution telemetry locally in ~/.modesty/rsi.db so operators can measure TIR efficiency and curate high-signal evaluation and training datasets.',
      bullets: [
        'Captured Metrics: decode tok/s, TIR hop counts and latency, KV cache hit percentage, KV rollbacks and folds, tool error recoveries, and implicit user corrections.',
        'Hard Privacy Wall: SecretRedactor scrubs credentials before storage, and scopes with no_rsi_export = true are skipped completely.',
        'Automatic Anomaly Tagging: flags tir_bypass_burst, tir_error_retry, low_decode_tps, and kv_rollback_spike for fast diagnosis.',
        'Operator Commands: rate turns with /good or /bad, run modesty rsi status for scorecards, and run modesty rsi export ./traces.jsonl to export prioritized zero-PII trajectories for offline LoRA or RLVR training. Weights are never auto-promoted silently.',
      ],
    },
    {
      num: '03',
      title: 'KV Prefix Preservation & Prompt Hygiene',
      body: 'Local inference speed depends on keeping the KV prefix cache hot across multi-round turns.',
      bullets: [
        'Frozen Turn Prefix: SOUL.md, USER.md, and MEMORY.md load once at turn start and stay frozen across tool rounds so Barbatos reuses cached prompt blocks.',
        'Outer KV-Fold: completed turns strip old reasoning traces and fold oversized stale tool outputs while keeping the active turn verbatim.',
        'Best Practice: treat MEMORY.md as a compact routing index and place long project notes in separate files read on demand.',
      ],
    },
    {
      num: '04',
      title: 'Power-User Workflows & Shortcuts',
      body: 'Modesty ships native orchestration tools in the same single Rust binary and desktop shell.',
      bullets: [
        'Subagent Fleet (Ctrl+Shift+A, or Ctrl+F in TUI): spawn parallel session-scoped specialists, watch live reasoning in the split inspector, and steer, pause, resume, or stop them mid-flight.',
        'Preview pane (Ctrl+Shift+W): see drafts and build activity beside the chat, synced to the active session.',
        'Tailscale Hosted Sites (Ctrl+Shift+S): publish tailnet-private HTML dashboards or supervised local dev servers over HTTPS.',
        'MCP Plugins & Peers: drop TOML manifests in ~/.modesty/plugins/ using secret://scope/name handles, message peers over end-to-end encrypted relay, run modesty tui in any terminal, or stamp a USB drive with modesty portable.',
      ],
    },
  ];

  const WAIT_BRIEFINGS = {
    'first-timer': {
      heading: 'While your local model downloads: 3 things to know',
      items: [
        {
          title: 'Private by default',
          text: 'With a model on this computer, your prompts and files stay here. No cloud account is required.',
        },
        {
          title: 'You approve real changes',
          text: 'By default, file edits and terminal commands pause for your approval, and automatic backups save originals before writing.',
        },
        {
          title: 'Start simple',
          text: 'After setup finishes, pick a one-click starter prompt to inspect your workspace safely before editing anything.',
        },
      ],
    },
    experienced: {
      heading: 'While your pack verifies: TIR, RSI, and local-first architecture',
      items: [
        {
          title: 'In-loop TIR (kernel_merge)',
          text: 'Barbatos runs read, search, calc, and shadow-test hops inside the decode loop while Modesty gates side effects in Rust.',
        },
        {
          title: 'Zero-PII RSI telemetry',
          text: 'Eligible turns log TIR efficiency, KV hit rate, and anomaly tags to ~/.modesty/rsi.db. Scopes with no_rsi_export = true are excluded.',
        },
        {
          title: 'Hot KV prefix reuse',
          text: 'Frozen per-turn prompts and Outer KV-Fold cut prefill overhead across multi-tool sessions. Keep MEMORY.md compact.',
        },
      ],
    },
  };

  const state = {
    host: null,
    open: false,
    track: 'first-timer', // 'first-timer' | 'experienced'
    section: 'overview',  // 'overview' | 'compare' | 'starters'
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

  function normalizeTrack(track) {
    return track === 'experienced' ? 'experienced' : 'first-timer';
  }

  function renderWaitBriefing(activeTrack) {
    const track = normalizeTrack(activeTrack);
    const data = WAIT_BRIEFINGS[track];
    return `
      <div class="setup-wait-briefing" data-wait-briefing>
        <div class="setup-wait-head">
          <div class="setup-wait-title">
            <span class="setup-badge">While You Wait</span>
            <strong>${esc(data.heading)}</strong>
          </div>
          <div class="guide-track-tabs" role="tablist" aria-label="Onboarding track">
            <button type="button" role="tab" class="guide-track-tab ${track === 'first-timer' ? 'active' : ''}" data-wait-track="first-timer" aria-selected="${track === 'first-timer' ? 'true' : 'false'}">First-Timer</button>
            <button type="button" role="tab" class="guide-track-tab ${track === 'experienced' ? 'active' : ''}" data-wait-track="experienced" aria-selected="${track === 'experienced' ? 'true' : 'false'}">Experienced (TIR / RSI)</button>
          </div>
        </div>
        <div class="setup-wait-grid">
          ${data.items.map((item) => `
            <div class="setup-wait-item">
              <strong>${esc(item.title)}</strong>
              <p>${esc(item.text)}</p>
            </div>
          `).join('')}
        </div>
      </div>
    `;
  }

  function bindWaitBriefing(container, onTrackChange) {
    if (!container) return;
    container.querySelectorAll('[data-wait-track]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const next = normalizeTrack(btn.dataset.waitTrack);
        if (typeof onTrackChange === 'function') onTrackChange(next);
      });
    });
  }

  function renderStarterCardsHtml() {
    return `
      <div class="guide-starters-block">
        <div class="setup-section-head">
          <span>Try a Safe First Prompt (prefills composer, you press Enter)</span>
        </div>
        <div class="guide-starter-grid">
          ${STARTER_PROMPTS.map((item) => `
            <button type="button" class="guide-starter-card" data-starter-prompt="${esc(item.id)}">
              <div class="guide-starter-top">
                <strong>${esc(item.title)}</strong>
                <span class="setup-badge ok">${esc(item.tag)}</span>
              </div>
              <p class="guide-starter-desc">${esc(item.desc)}</p>
              <code class="guide-starter-preview">${esc(item.prompt)}</code>
            </button>
          `).join('')}
        </div>
      </div>
    `;
  }

  function renderCompareTableHtml() {
    return `
      <div class="guide-compare-wrap">
        <div class="setup-section-head">
          <span>How Local Modesty Differs From Cloud AI Providers</span>
        </div>
        <div class="guide-compare-table" role="table" aria-label="Local Modesty versus cloud providers">
          <div class="guide-compare-row guide-compare-head" role="row">
            <div role="columnheader">Area</div>
            <div role="columnheader">Typical Cloud Provider</div>
            <div role="columnheader">Local Modesty + Barbatos</div>
          </div>
          ${LOCAL_VS_CLOUD_ROWS.map((row) => `
            <div class="guide-compare-row" role="row">
              <div class="guide-compare-area" role="cell">${esc(row.area)}</div>
              <div class="guide-compare-cloud" role="cell">${esc(row.cloud)}</div>
              <div class="guide-compare-local" role="cell">${esc(row.modesty)}</div>
            </div>
          `).join('')}
        </div>
      </div>
    `;
  }

  function renderCardsHtml(cards) {
    return `
      <div class="guide-cards-grid">
        ${cards.map((card) => `
          <article class="guide-card">
            <div class="guide-card-head">
              <span class="guide-card-num">${esc(card.num)}</span>
              <h4>${esc(card.title)}</h4>
            </div>
            <p class="guide-card-body">${esc(card.body)}</p>
            <ul class="guide-card-list">
              ${card.bullets.map((b) => `<li>${esc(b)}</li>`).join('')}
            </ul>
          </article>
        `).join('')}
      </div>
    `;
  }

  function renderWalkthroughStep(activeTrack) {
    const track = normalizeTrack(activeTrack);
    const cards = track === 'experienced' ? EXPERIENCED_CARDS : FIRST_TIMER_CARDS;
    const lead = track === 'experienced'
      ? 'Deep dive into Barbatos Tool-Integrated Reasoning (TIR), zero-PII Recursive Self-Improvement (RSI), KV prefix caching, and power-user workflows.'
      : 'Step-by-step orientation covering safe local prompts, approval tiers, workspace scopes, sealed secrets, and phone pairing.';

    return `
      <div class="guide-track-bar">
        <div class="guide-track-tabs" role="tablist" aria-label="Choose onboarding track">
          <button type="button" role="tab" class="guide-track-tab ${track === 'first-timer' ? 'active' : ''}" data-tour-track="first-timer" aria-selected="${track === 'first-timer' ? 'true' : 'false'}">First-Timer Tutorial</button>
          <button type="button" role="tab" class="guide-track-tab ${track === 'experienced' ? 'active' : ''}" data-tour-track="experienced" aria-selected="${track === 'experienced' ? 'true' : 'false'}">Experienced Users: TIR, RSI &amp; Architecture</button>
        </div>
        <p class="guide-track-lead">${esc(lead)}</p>
      </div>
      ${renderCardsHtml(cards)}
      ${track === 'first-timer' ? renderStarterCardsHtml() : renderCompareTableHtml()}
    `;
  }

  function bindWalkthroughStep(container, callbacks = {}) {
    if (!container) return;
    container.querySelectorAll('[data-tour-track]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const next = normalizeTrack(btn.dataset.tourTrack);
        if (typeof callbacks.onTrackChange === 'function') callbacks.onTrackChange(next);
      });
    });
    container.querySelectorAll('[data-starter-prompt]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const id = btn.dataset.starterPrompt;
        const found = STARTER_PROMPTS.find((p) => p.id === id);
        if (!found) return;
        if (typeof callbacks.onPickPrompt === 'function') {
          callbacks.onPickPrompt(found.prompt);
        } else {
          prefillStarterPrompt(found.prompt);
        }
      });
    });
  }

  function prefillStarterPrompt(promptText) {
    if (!promptText) return false;
    if (state.open) close();
    if (window.StudioModules?.SetupWizard?.isOpen?.()) {
      window.StudioModules.SetupWizard.close({ rememberDismiss: false });
    }
    state.host?.switchView?.('chat');
    const msgEl = el('msg');
    if (msgEl) {
      // Keep a message the user has already started, and add the prompt below it.
      const draft = String(msgEl.value || '').trimEnd();
      msgEl.value = draft ? `${draft}\n\n${promptText}` : promptText;
      if (typeof msgEl.dispatchEvent === 'function') {
        try {
          msgEl.dispatchEvent(new Event('input', { bubbles: true }));
        } catch {}
      }
      if (typeof msgEl.focus === 'function') {
        msgEl.focus();
        // ModalManager returns focus to the opening button on the next frame, so focus again after it.
        window.requestAnimationFrame?.(() => msgEl.focus());
      }
      if (typeof msgEl.setSelectionRange === 'function') {
        const len = msgEl.value.length;
        msgEl.setSelectionRange(len, len);
      }
      return true;
    }
    return false;
  }

  function ensureModal() {
    let backdrop = el('onboarding-guide-backdrop');
    if (backdrop) return backdrop;

    backdrop = document.createElement('div');
    backdrop.id = 'onboarding-guide-backdrop';
    backdrop.className = 'nocturne-modal-backdrop hidden';
    backdrop.setAttribute('role', 'dialog');
    backdrop.setAttribute('aria-modal', 'true');
    backdrop.setAttribute('aria-labelledby', 'onboarding-guide-title');
    backdrop.innerHTML = `
      <div class="nocturne-modal wide setup-wizard-modal onboarding-guide-modal" id="onboarding-guide-modal">
        <div class="nocturne-modal-head">
          <div>
            <h3 id="onboarding-guide-title">Modesty Guide &amp; Tutorials</h3>
            <div class="nocturne-modal-sub" id="onboarding-guide-sub">First-timer tutorials, TIR &amp; RSI architecture, and local-vs-cloud reference</div>
          </div>
          <button type="button" class="btn-ghost nocturne-sm" id="onboarding-guide-close" aria-label="Close Modesty guide">Close</button>
        </div>
        <div class="nocturne-modal-body setup-wizard-body" id="onboarding-guide-body"></div>
        <div class="setup-wizard-foot" id="onboarding-guide-foot"></div>
      </div>
    `;
    document.body.appendChild(backdrop);

    backdrop.addEventListener('click', (e) => {
      if (e.target === backdrop) close();
    });
    el('onboarding-guide-close')?.addEventListener('click', () => close());
    return backdrop;
  }

  function renderModal() {
    const body = el('onboarding-guide-body');
    const foot = el('onboarding-guide-foot');
    const sub = el('onboarding-guide-sub');
    if (!body || !foot) return;

    if (sub) {
      sub.textContent = state.track === 'experienced'
        ? 'TIR inner-loop execution, zero-PII RSI telemetry, KV prefix caching, and power features.'
        : 'Step-by-step first-timer guide covering safe prompts, approvals, scopes, and phone pairing.';
    }

    const sectionTabs = [
      { id: 'overview', label: state.track === 'experienced' ? 'TIR, RSI & Workflows' : 'First-Timer Steps' },
      { id: 'compare', label: 'Local vs Cloud' },
      { id: 'starters', label: 'Starter Prompts' },
    ];

    let contentHtml = '';
    if (state.section === 'compare') {
      contentHtml = renderCompareTableHtml();
    } else if (state.section === 'starters') {
      contentHtml = renderStarterCardsHtml();
    } else {
      const cards = state.track === 'experienced' ? EXPERIENCED_CARDS : FIRST_TIMER_CARDS;
      contentHtml = renderCardsHtml(cards);
    }

    body.innerHTML = `
      <div class="guide-modal-toolbar">
        <div class="guide-track-tabs" role="tablist" aria-label="Guide audience track">
          <button type="button" role="tab" class="guide-track-tab ${state.track === 'first-timer' ? 'active' : ''}" data-guide-track="first-timer" aria-selected="${state.track === 'first-timer' ? 'true' : 'false'}">First-Timer</button>
          <button type="button" role="tab" class="guide-track-tab ${state.track === 'experienced' ? 'active' : ''}" data-guide-track="experienced" aria-selected="${state.track === 'experienced' ? 'true' : 'false'}">Experienced (TIR &amp; RSI)</button>
        </div>
        <div class="guide-section-pills" role="tablist" aria-label="Guide section">
          ${sectionTabs.map((t) => `
            <button type="button" role="tab" class="guide-section-pill ${state.section === t.id ? 'active' : ''}" data-guide-section="${esc(t.id)}" aria-selected="${state.section === t.id ? 'true' : 'false'}">${esc(t.label)}</button>
          `).join('')}
        </div>
      </div>
      ${contentHtml}
    `;

    foot.innerHTML = `
      <button type="button" class="btn-ghost" id="guide-open-setup-btn">Open Model Setup Wizard</button>
      <button type="button" class="btn-primary" id="guide-done-btn">Back to Workspace</button>
    `;

    body.querySelectorAll('[data-guide-track]').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.track = normalizeTrack(btn.dataset.guideTrack);
        renderModal();
      });
    });
    body.querySelectorAll('[data-guide-section]').forEach((btn) => {
      btn.addEventListener('click', () => {
        state.section = btn.dataset.guideSection || 'overview';
        renderModal();
      });
    });
    body.querySelectorAll('[data-starter-prompt]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const found = STARTER_PROMPTS.find((p) => p.id === btn.dataset.starterPrompt);
        if (found) prefillStarterPrompt(found.prompt);
      });
    });

    el('guide-open-setup-btn')?.addEventListener('click', () => {
      close();
      window.StudioModules?.SetupWizard?.open?.();
    });
    el('guide-done-btn')?.addEventListener('click', () => close());
  }

  function open(opts = {}) {
    const backdrop = ensureModal();
    state.track = normalizeTrack(opts.track || state.track);
    state.section = opts.section || 'overview';
    state.open = true;
    backdrop.classList.remove('hidden');
    window.StudioModules?.ModalManager?.open?.(backdrop, () => close(), {
      label: 'Modesty Guide & Tutorials',
      initialFocus: '#onboarding-guide-close',
    });
    renderModal();
  }

  function close() {
    state.open = false;
    const backdrop = el('onboarding-guide-backdrop');
    if (backdrop) {
      backdrop.classList.add('hidden');
      window.StudioModules?.ModalManager?.close?.(backdrop);
    }
  }

  function init(host) {
    state.host = host;
    el('set-open-onboarding-guide')?.addEventListener('click', () => {
      open({ track: 'first-timer', section: 'overview' });
    });
    el('empty-open-guide-btn')?.addEventListener('click', () => {
      open({ track: 'first-timer', section: 'overview' });
    });
  }

  window.StudioModules.OnboardingGuide = {
    init,
    open,
    close,
    isOpen: () => state.open,
    getState: () => ({ ...state }),
    prefillStarterPrompt,
    renderWaitBriefing,
    bindWaitBriefing,
    renderWalkthroughStep,
    bindWalkthroughStep,
    STARTER_PROMPTS,
    LOCAL_VS_CLOUD_ROWS,
  };
})();
