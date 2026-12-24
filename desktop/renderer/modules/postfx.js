/* Modesty Post-Processing Controller
 * Lightweight GPU-composited optical stack (0% idle CPU, zero text blur):
 *   - Selective Emissive Bloom (LEDs, active rings, scope, send button)
 *   - Optical Vignette
 *   - Micro-Scanlines
 *   - Analog Film Grain (pre-baked 128x128 tile)
 *   - Chromatic Fringe (subtle edge bezel split + momentary event pulse)
 *   - Ambient State Edge Glow (reacts to idle / streaming / tools / approval)
 */
(() => {
  'use strict';

  const STORAGE_KEY = 'modesty_postfx_v3';

  const DEFAULT_FX = {
    glassOpacity: 78,
    bloom: 16,
    vignette: 78,
    scanlines: 2,
    grain: 2,
    fringe: 12,
    stateGlow: 47,
  };

  // Window opacity is a separate Display setting, so presets leave it alone.
  const PRESETS = {
    default: { bloom: 16, vignette: 78, scanlines: 2, grain: 2, fringe: 12, stateGlow: 47 },
    clean: { bloom: 0, vignette: 0, scanlines: 0, grain: 0, fringe: 0, stateGlow: 0 },
    crt: { bloom: 75, vignette: 68, scanlines: 65, grain: 45, fringe: 30, stateGlow: 60 },
    overdrive: { bloom: 100, vignette: 60, scanlines: 40, grain: 35, fringe: 65, stateGlow: 95 },
  };

  function loadConfig() {
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      if (!raw) return { ...DEFAULT_FX };
      const parsed = JSON.parse(raw);
      return {
        glassOpacity: Math.max(20, clampPct(parsed.glassOpacity, DEFAULT_FX.glassOpacity)),
        bloom: clampPct(parsed.bloom, DEFAULT_FX.bloom),
        vignette: clampPct(parsed.vignette, DEFAULT_FX.vignette),
        scanlines: clampPct(parsed.scanlines, DEFAULT_FX.scanlines),
        grain: clampPct(parsed.grain, DEFAULT_FX.grain),
        fringe: clampPct(parsed.fringe, DEFAULT_FX.fringe),
        stateGlow: clampPct(parsed.stateGlow, DEFAULT_FX.stateGlow),
      };
    } catch {
      return { ...DEFAULT_FX };
    }
  }

  function clampPct(v, fallback) {
    const n = Number(v);
    if (!Number.isFinite(n)) return fallback;
    return Math.max(0, Math.min(100, Math.round(n)));
  }

  function saveConfig(cfg) {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(cfg));
    } catch {
      // ignore storage quota errors
    }
  }

  let grainTileBaked = false;

  function applyVars(cfg) {
    const root = document.documentElement.style;
    root.setProperty('--glass-alpha', (cfg.glassOpacity / 100).toFixed(2));
    root.setProperty('--fx-bloom', (cfg.bloom / 100).toFixed(2));
    root.setProperty('--fx-vignette', (cfg.vignette / 100).toFixed(2));
    root.setProperty('--fx-scanlines', (cfg.scanlines / 100).toFixed(2));
    root.setProperty('--fx-grain', (cfg.grain / 100).toFixed(2));
    root.setProperty('--fx-fringe', (cfg.fringe / 100).toFixed(2));
    root.setProperty('--fx-state-glow', (cfg.stateGlow / 100).toFixed(2));

    // Cull near-invisible full-viewport layers from WebKitGTK's compositing
    // tree (especially .pp-grain with mix-blend-mode: overlay, which forces a
    // full-screen framebuffer readback on every scroll/stream frame even at
    // imperceptible 0.5% opacity).
    const stack = document.getElementById('m01-postfx-stack');
    if (stack) {
      const grainVisible = (cfg.grain / 100) * 0.24 >= 0.015;
      const scanlinesVisible = (cfg.scanlines / 100) * 0.42 >= 0.015;
      const vignetteVisible = cfg.vignette > 0;
      const fringeVisible = cfg.fringe > 0;
      const glowVisible = cfg.stateGlow > 0;

      const grainEl = document.getElementById('m01-pp-grain');
      if (grainEl) {
        if (grainVisible && !grainTileBaked) {
          grainTileBaked = true;
          const tile = bakeGrainTile();
          if (tile) grainEl.style.backgroundImage = `url(${tile})`;
        }
        grainEl.classList.toggle('is-off', !grainVisible);
      }
      stack.querySelector('.pp-scanlines')?.classList.toggle('is-off', !scanlinesVisible);
      stack.querySelector('.pp-vignette')?.classList.toggle('is-off', !vignetteVisible);
      stack.querySelector('.pp-fringe')?.classList.toggle('is-off', !fringeVisible);
      stack.querySelector('.pp-state-glow')?.classList.toggle('is-off', !glowVisible);
      stack.classList.toggle(
        'is-all-off',
        !grainVisible && !scanlinesVisible && !vignetteVisible && !fringeVisible && !glowVisible
      );
    }
  }

  function bakeGrainTile() {
    try {
      const c = document.createElement('canvas');
      c.width = 128;
      c.height = 128;
      const ctx = c.getContext('2d');
      if (!ctx) return '';
      const img = ctx.createImageData(128, 128);
      for (let i = 0; i < img.data.length; i += 4) {
        const v = Math.floor(Math.random() * 255);
        img.data[i] = v;
        img.data[i + 1] = v;
        img.data[i + 2] = v;
        img.data[i + 3] = 255;
      }
      ctx.putImageData(img, 0, 0);
      return c.toDataURL('image/png');
    } catch {
      return '';
    }
  }

  function mountOverlays() {
    if (document.getElementById('m01-postfx-stack')) return;
    const stack = document.createElement('div');
    stack.id = 'm01-postfx-stack';
    stack.className = 'm01-postfx-stack';
    stack.setAttribute('aria-hidden', 'true');
    stack.innerHTML = `
      <div class="pp-layer pp-grain" id="m01-pp-grain"></div>
      <div class="pp-layer pp-scanlines"></div>
      <div class="pp-layer pp-vignette"></div>
      <div class="pp-layer pp-fringe"></div>
      <div class="pp-layer pp-state-glow">
        <div class="pp-glow-edge pp-glow-top"></div>
        <div class="pp-glow-edge pp-glow-bottom"></div>
        <div class="pp-glow-edge pp-glow-left"></div>
        <div class="pp-glow-edge pp-glow-right"></div>
      </div>
    `;
    document.body.appendChild(stack);
  }

  function anySessionRunning() {
    return Boolean(document.querySelector('#sessions .session-item.running'));
  }

  function detectHarnessState() {
    const approvalAlert = document.getElementById('sidebar-approvals-alert');
    if (approvalAlert && !approvalAlert.classList.contains('hidden')) {
      return 'approval';
    }
    const condEl = document.getElementById('condition-pill');
    const phase = (condEl?.dataset?.phase || '').trim().toLowerCase();
    if (phase === 'waiting_user') return 'approval';
    if (phase === 'drafting_tool' || phase === 'running_tool') return 'tools';
    if (
      phase === 'connecting' ||
      phase === 'thinking' ||
      phase === 'writing' ||
      phase === 'quiet' ||
      phase === 'stalled'
    ) {
      return 'streaming';
    }
    const cond = (condEl?.textContent || '').trim().toLowerCase();
    // "Ready" contains "read": resolve rest first, and match tool verbs as whole words.
    if (!cond || /^(ready|idle)\b/.test(cond)) return anySessionRunning() ? 'streaming' : 'idle';
    if (/approv|confirm|gate|wait|answer/.test(cond)) return 'approval';
    if (/tool|exec|\brun|shell|\bread(ing)?\b|search|build|prepar/.test(cond)) return 'tools';
    if (/stream|think|generat|reply|working|busy|connect|writ|quiet|stall/.test(cond)) return 'streaming';
    return anySessionRunning() ? 'streaming' : 'idle';
  }

  function syncHarnessState() {
    const next = detectHarnessState();
    if (document.body.dataset.postfxState !== next) {
      document.body.dataset.postfxState = next;
    }
  }

  function firePulse() {
    // Intentionally disabled: animating filter: drop-shadow on .workspace forces
    // a full-window rasterization hitch on WebKitGTK right as menus open or sends fire.
  }

  function syncSettingsUI(cfg) {
    const card = document.getElementById('view-appearance');
    if (!card) return;
    Object.entries(cfg).forEach(([key, val]) => {
      const sl = card.querySelector(`[data-postfx-slider="${key}"]`);
      const lbl = card.querySelector(`[data-postfx-val="${key}"]`);
      if (sl && Number(sl.value) !== val) sl.value = String(val);
      if (lbl) lbl.textContent = `${val}%`;
    });
    card.querySelectorAll('[data-postfx-preset]').forEach((btn) => {
      const p = PRESETS[btn.dataset.postfxPreset];
      if (!p) return;
      const matches = Object.keys(p).every((k) => p[k] === cfg[k]);
      btn.classList.toggle('active', matches);
      btn.setAttribute('aria-pressed', matches ? 'true' : 'false');
    });
  }

  function init() {
    const cfg = loadConfig();
    mountOverlays();
    applyVars(cfg);
    syncHarnessState();
    syncSettingsUI(cfg);

    let statePreviewTimer = 0;
    const card = document.getElementById('view-appearance');
    if (card) {
      card.addEventListener('input', (e) => {
        const sl = e.target.closest('[data-postfx-slider]');
        if (!sl) return;
        const key = sl.dataset.postfxSlider;
        cfg[key] = key === 'glassOpacity'
          ? Math.max(20, clampPct(sl.value, DEFAULT_FX.glassOpacity))
          : clampPct(sl.value, DEFAULT_FX[key]);
        applyVars(cfg);
        saveConfig(cfg);
        syncSettingsUI(cfg);
        if (key === 'stateGlow') {
          document.body.dataset.postfxState = cfg.stateGlow > 0 ? 'streaming' : 'idle';
          clearTimeout(statePreviewTimer);
          statePreviewTimer = setTimeout(() => syncHarnessState(), 2400);
        }
      });
      card.addEventListener('change', (e) => {
        const sl = e.target.closest('[data-postfx-slider]');
        if (sl && sl.dataset.postfxSlider === 'fringe') {
          firePulse(cfg);
        }
      });
      card.addEventListener('click', (e) => {
        const btn = e.target.closest('[data-postfx-preset]');
        if (!btn) return;
        const preset = PRESETS[btn.dataset.postfxPreset];
        if (!preset) return;
        Object.assign(cfg, preset);
        applyVars(cfg);
        saveConfig(cfg);
        syncSettingsUI(cfg);
        firePulse(cfg);
      });
    }

    // Wayland/WebKitGTK keyboard focus recovery when clicking into composer or any text field
    document.addEventListener('pointerdown', (e) => {
      const editable = e.target.closest('input, textarea, select, [contenteditable="true"]');
      const inComposer = e.target.closest('#msg') || (e.target.closest('.composer-shell') && !e.target.closest('button, .m01-exp-pill'));
      if (editable || inComposer) {
        const target = editable || document.getElementById('msg');
        const needsFocus = !document.hasFocus() || (target && document.activeElement !== target);
        if (needsFocus && window.modestyDesktop && typeof window.modestyDesktop.focusWebview === 'function') {
          window.modestyDesktop.focusWebview().catch(() => {});
        }
        if (target && document.activeElement !== target) {
          setTimeout(() => target.focus(), 0);
        }
      }
    });

    // Observe live harness state for ambient perimeter edge glow (coalesced per frame)
    let stateSyncRaf = 0;
    const scheduleStateSync = () => {
      if (stateSyncRaf) return;
      stateSyncRaf = requestAnimationFrame(() => {
        stateSyncRaf = 0;
        syncHarnessState();
      });
    };
    const obs = new MutationObserver(scheduleStateSync);
    ['#condition-pill', '#sidebar-approvals-alert', '#sessions'].forEach((sel) => {
      const el = document.querySelector(sel);
      if (el) obs.observe(el, { attributes: true, childList: true, subtree: true, characterData: true });
    });
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
