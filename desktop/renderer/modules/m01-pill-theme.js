/* M-01 menus that open from a key, and the window's own title bar (all themes):
 *   Composer  : [+] left · inline prompt · [compact MODEL] [SEND] right
 *   Inspector : [SIDECAR] (5 inspector lenses)
 *   Title bar : drag area, minimize, maximize, close
 * The places (Chats, Pieces, Running, Tools, Settings) are in side-strip.js.
 */
(() => {
  'use strict';

  const SIDECAR_ITEMS = [
    { id: 'screen', idx: '01', label: 'Screen / Diff', sub: 'Verified diffs', tone: 'coral' },
    { id: 'build-watch', idx: '02', label: 'Preview', sub: 'Live HTML/build', tone: 'teal' },
    { id: 'steps', idx: '03', label: 'Steps', sub: 'Tool trace', tone: 'sky' },
    { id: 'inside', idx: '04', label: 'Look inside', sub: 'Context & KV', tone: 'amber' },
    { id: 'provenance', idx: '05', label: 'Provenance', sub: 'Source trail', tone: 'violet' },
  ];

  const CHEVRON_SVG = '<svg viewBox="0 0 12 12" width="11" height="11" aria-hidden="true"><path d="M3 4.5L6 7.5L9 4.5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>';

  const EFFORT_ITEMS = [
    { id: 'off', label: 'Off', sub: 'Direct', readout: 'Off · Direct' },
    { id: 'low', label: 'Low', sub: '2K', readout: 'Low · 2K' },
    { id: 'medium', label: 'Med', sub: '6K', readout: 'Med · 6K' },
    { id: 'high', label: 'High', sub: '12K', readout: 'High · 12K' },
    { id: 'max', label: 'Max', sub: 'Full', readout: 'Max · Full' },
  ];

  const CHECK_SVG = '<svg viewBox="0 0 12 12" width="11" height="11" aria-hidden="true"><path d="M2.5 6.2L5 8.7L9.5 3.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>';

  let mounted = false;
  let syncRaf = 0;
  let suppressOutsideClose = false;
  let lastModelsSig = null;

  function isPillTheme() {
    return true;
  }

  function esc(str) {
    return String(str || '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  function shortModel(str, max = 28) {
    const clean = String(str || '').trim();
    if (!clean) return 'Model';
    const base = clean.split('/').pop() || clean;
    return base.length > max ? `${base.slice(0, max - 1)}…` : base;
  }

  function closeAllPills(exceptEl = null) {
    document.querySelectorAll('.m01-exp-pill.is-expanded').forEach((p) => {
      if (p !== exceptEl) {
        p.classList.remove('is-expanded');
        const tr = p.querySelector('.m01-exp-trigger');
        if (tr) tr.setAttribute('aria-expanded', 'false');
      }
    });
  }

  function togglePill(pillEl) {
    if (!pillEl) return;
    const next = !pillEl.classList.contains('is-expanded');
    closeAllPills(next ? pillEl : null);
    pillEl.classList.toggle('is-expanded', next);
    const tr = pillEl.querySelector('.m01-exp-trigger');
    if (tr) tr.setAttribute('aria-expanded', next ? 'true' : 'false');
    if (next) syncAllPills();
  }

  function createPillShell(id, deckTitle, deckHint, opts = {}) {
    const wrap = document.createElement('div');
    const classes = ['m01-exp-pill'];
    // Semantic class mirroring the DOM id (m01-desk-hw-pill -> m01-pill-hw),
    // so CSS can target pills without high-specificity #id traps.
    const semantic = id.replace(/^m01-desk-/, '').replace(/-pill$/, '');
    if (semantic) classes.push(`m01-pill-${semantic}`);
    if (opts.alignRight) classes.push('align-right');
    if (opts.dropUp) classes.push('drop-up');
    wrap.className = classes.join(' ');
    wrap.id = id;
    wrap.innerHTML = `
      <button type="button" class="m01-exp-trigger" aria-expanded="false" aria-haspopup="true">
        <span class="m01-exp-led" aria-hidden="true"></span>
        <span class="m01-exp-idx">${esc(opts.idx || '')}</span>
        <span class="m01-exp-name">${esc(opts.name || 'Menu')}</span>
        <span class="m01-exp-badge hidden"></span>
        <span class="m01-exp-chev" aria-hidden="true">${CHEVRON_SVG}</span>
      </button>
      <div class="m01-exp-deck" role="menu">
        <div class="m01-exp-hairline" aria-hidden="true"></div>
        <div class="m01-exp-head">
          <span>${esc(deckTitle)}</span>
          <span class="m01-exp-hint">${esc(deckHint)}</span>
        </div>
        <div class="m01-exp-extra"></div>
        <div class="m01-exp-grid"></div>
        <div class="m01-exp-foot"></div>
      </div>
    `;
    const trig = wrap.querySelector('.m01-exp-trigger');
    trig.addEventListener('click', (e) => {
      e.stopPropagation();
      togglePill(wrap);
    });
    const deck = wrap.querySelector('.m01-exp-deck');
    deck.addEventListener('keydown', (e) => {
      const items = Array.from(deck.querySelectorAll('.m01-exp-key:not([disabled]), .m01-hw-mrow:not([disabled]), .m01-effort-opt:not([disabled])'));
      if (!items.length) return;
      const idx = items.indexOf(document.activeElement);
      if (e.key === 'ArrowDown' || e.key === 'ArrowRight') {
        e.preventDefault();
        items[(idx + 1 + items.length) % items.length].focus();
      } else if (e.key === 'ArrowUp' || e.key === 'ArrowLeft') {
        e.preventDefault();
        items[(idx - 1 + items.length) % items.length].focus();
      } else if (e.key === 'Enter' || e.key === ' ') {
        const act = document.activeElement;
        if (act && act.getAttribute('role') === 'menuitem') {
          e.preventDefault();
          act.click();
        }
      }
    });
    return wrap;
  }

  function scheduleSync() {
    if (syncRaf) return;
    syncRaf = requestAnimationFrame(() => {
      syncRaf = 0;
      if (isPillTheme()) syncAllPills();
    });
  }

  function mountUnifiedTitlebar() {
    const topbar = document.querySelector('.topbar');
    const topLeft = document.querySelector('.topbar-left');
    const topRight = document.querySelector('.topbar-right');
    if (!topbar || !topLeft || !topRight) return;

    // 1. The empty part of the bar moves the window
    if (!document.getElementById('m01-win-drag-space')) {
      const spacer = document.createElement('div');
      spacer.id = 'm01-win-drag-space';
      spacer.className = 'win-drag-space';
      topbar.insertBefore(spacer, topRight);
    }

    // 2. Native frameless window controls (- □ ×), drag, double-click maximize, & edge resize
    const desk = window.modestyDesktop;
    const hasNativeBridge = Boolean(desk && typeof desk.startDrag === 'function');
    if (!hasNativeBridge) return;

    document.body.classList.add('is-frameless');

    if (!document.getElementById('m01-win-controls')) {
      const sep = document.createElement('span');
      sep.className = 'win-sep win-ctrl-sep';
      sep.setAttribute('aria-hidden', 'true');

      const ctrls = document.createElement('div');
      ctrls.id = 'm01-win-controls';
      ctrls.className = 'win-controls';
      ctrls.setAttribute('aria-label', 'Window controls');
      ctrls.innerHTML = `
        <button type="button" class="win-ctrl-btn" id="win-min-btn" title="Minimize" aria-label="Minimize window">
          <svg viewBox="0 0 12 12" width="11" height="11" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" aria-hidden="true"><path d="M2 6h8"/></svg>
        </button>
        <button type="button" class="win-ctrl-btn" id="win-max-btn" title="Maximize" aria-label="Maximize window">
          <svg class="win-ico-max" viewBox="0 0 12 12" width="11" height="11" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true"><rect x="2" y="2" width="8" height="8" rx="1.4"/></svg>
          <svg class="win-ico-restore hidden" viewBox="0 0 12 12" width="11" height="11" fill="none" stroke="currentColor" stroke-width="1.25" aria-hidden="true"><rect x="2" y="3.5" width="6.5" height="6.5" rx="1.2"/><path d="M4 3.5V2.6A1.1 1.1 0 0 1 5.1 1.5h4.3a1.1 1.1 0 0 1 1.1 1.1v4.3A1.1 1.1 0 0 1 9.4 8h-.9"/></svg>
        </button>
        <button type="button" class="win-ctrl-btn is-close" id="win-close-btn" title="Close" aria-label="Close window">
          <svg viewBox="0 0 12 12" width="11" height="11" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" aria-hidden="true"><path d="M2.5 2.5l7 7M9.5 2.5l-7 7"/></svg>
        </button>
      `;
      topRight.appendChild(sep);
      topRight.appendChild(ctrls);

      const syncMaxUi = (isMax) => {
        document.body.classList.toggle('is-maximized', Boolean(isMax));
        const maxBtn = document.getElementById('win-max-btn');
        if (!maxBtn) return;
        maxBtn.title = isMax ? 'Restore' : 'Maximize';
        maxBtn.setAttribute('aria-label', isMax ? 'Restore window' : 'Maximize window');
        maxBtn.querySelector('.win-ico-max')?.classList.toggle('hidden', Boolean(isMax));
        maxBtn.querySelector('.win-ico-restore')?.classList.toggle('hidden', !isMax);
      };

      document.getElementById('win-min-btn')?.addEventListener('click', () => desk.minimize?.().catch(() => {}));
      document.getElementById('win-max-btn')?.addEventListener('click', () => {
        desk.maximize?.().then(syncMaxUi).catch(() => {});
      });
      document.getElementById('win-close-btn')?.addEventListener('click', () => desk.close?.().catch(() => {}));
      desk.isMaximized?.().then(syncMaxUi).catch(() => {});

      let resizeSyncTimer = 0;
      window.addEventListener('resize', () => {
        if (!document.body.classList.contains('is-frameless')) return;
        clearTimeout(resizeSyncTimer);
        resizeSyncTimer = setTimeout(() => {
          desk.isMaximized?.().then(syncMaxUi).catch(() => {});
        }, 120);
      });

      // Drag window from empty topbar space; double-click toggles maximize
      const onDragDown = (e) => {
        if (e.button !== 0 || !document.body.classList.contains('is-frameless')) return;
        if (e.target.closest('button, input, select, a, .m01-exp-pill, .win-controls')) return;
        if (e.detail >= 2) {
          desk.maximize?.().then(syncMaxUi).catch(() => {});
          return;
        }
        closeAllPills();
        desk.startDrag?.().catch(() => {});
      };
      topbar.addEventListener('mousedown', onDragDown);

      // Respect MODESTY_NATIVE_TITLEBAR=1 escape hatch
      desk.getConfig?.().then((cfg) => {
        if (cfg && cfg.frameless === false) {
          document.body.classList.remove('is-frameless', 'is-maximized');
          sep.remove();
          ctrls.remove();
          document.getElementById('m01-win-resizers')?.remove();
        }
      }).catch(() => {});
    }

    // 3. Invisible 5px frameless edge/corner resize handles
    if (!document.getElementById('m01-win-resizers') && typeof desk.startResize === 'function') {
      const wrap = document.createElement('div');
      wrap.id = 'm01-win-resizers';
      wrap.className = 'win-resizers';
      wrap.setAttribute('aria-hidden', 'true');
      const dirs = ['n', 's', 'e', 'w', 'nw', 'ne', 'sw', 'se'];
      wrap.innerHTML = dirs.map((d) => `<div class="win-resize-handle dir-${d}" data-resize-dir="${d}"></div>`).join('');
      wrap.addEventListener('mousedown', (e) => {
        if (e.button !== 0 || document.body.classList.contains('is-maximized')) return;
        const h = e.target.closest('[data-resize-dir]');
        if (!h) return;
        e.preventDefault();
        desk.startResize?.(h.dataset.resizeDir).catch(() => {});
      });
      document.body.appendChild(wrap);
    }
  }

  function mountPills() {
    if (mounted) return;
    mounted = true;

    // 1. INSPECTOR SIDECAR CARTRIDGE
    const splitTabs = document.getElementById('split-tabs');
    if (splitTabs && !document.getElementById('m01-desk-sidecar-pill')) {
      const scPill = createPillShell('m01-desk-sidecar-pill', 'Inspector', '5 views', {
        idx: '',
        name: 'Screen / Diff',
      });
      const grid = scPill.querySelector('.m01-exp-grid');
      grid.classList.add('cols-1');
      grid.innerHTML = SIDECAR_ITEMS.map((it) => `
        <button type="button" class="m01-exp-key" data-m01-sidecar="${it.id}" data-tone="${it.tone}" role="menuitem">
          <span class="m01-ek-row">
            <span class="m01-ek-label">${it.label}</span>
            <span class="m01-ek-dot" aria-hidden="true"></span>
          </span>
          <span class="m01-ek-sub">${it.sub}</span>
        </button>
      `).join('');
      grid.addEventListener('click', (e) => {
        const btn = e.target.closest('[data-m01-sidecar]');
        if (!btn) return;
        const realTab = document.querySelector(`.split-tab[data-split-tab="${btn.dataset.m01Sidecar}"]`);
        if (realTab) realTab.click();
        closeAllPills();
        scheduleSync();
      });
      splitTabs.insertBefore(scPill, splitTabs.firstChild);
    }

    // 2. COMPACT COMPOSER MODEL SELECTOR (Clean Grouped Models + Effort Segmented Control)
    const composerRight = document.querySelector('.composer-right');
    if (composerRight && !document.getElementById('m01-desk-hw-pill')) {
      const hwPill = createPillShell('m01-desk-hw-pill', 'Model & Thinking', 'Effort', {
        idx: '',
        name: 'Model',
        alignRight: true,
        dropUp: true,
      });
      hwPill.classList.add('is-compact');
      hwPill.setAttribute('data-tone', 'teal');

      const deck = hwPill.querySelector('.m01-exp-deck');
      deck.innerHTML = `
        <div class="m01-hw-panel">
          <div class="m01-hw-models-col" id="m01-hw-models-list" role="group" aria-label="Models"></div>
          <div class="m01-hw-effort-sec">
            <div class="m01-scope-head">
              <span class="m01-scope-lbl">Thinking</span>
              <span class="m01-scope-val" id="m01-scope-val">High · 12K</span>
            </div>
            <div class="m01-effort-seg" role="group" aria-label="Thinking effort presets">
              ${EFFORT_ITEMS.map((ef, i) => `
                <button type="button" class="m01-effort-opt" data-m01-effort="${ef.id}" data-step="${i}">${ef.label}</button>
              `).join('')}
            </div>
          </div>
          <div class="m01-hw-telem-foot">
            <div class="m01-hw-telem-cell">
              <div class="m01-hw-telem-row"><span>VRAM</span><span id="m01-hw-vram-lbl">…</span></div>
              <div class="m01-hw-track"><div class="m01-hw-fill is-coral" id="m01-hw-vram-fill"></div></div>
            </div>
            <div class="m01-hw-telem-cell">
              <div class="m01-hw-telem-row"><span id="m01-hw-stats">KV · —°C</span><span id="m01-hw-kv-lbl">0%</span></div>
              <div class="m01-hw-track"><div class="m01-hw-fill is-teal" id="m01-hw-kv-fill"></div></div>
            </div>
          </div>
        </div>
      `;

      const applyEffortStep = (stepIdx) => {
        const idx = Math.max(0, Math.min(EFFORT_ITEMS.length - 1, Math.round(stepIdx)));
        const item = EFFORT_ITEMS[idx];
        if (!item) return;
        const realOpt = document.querySelector(`.think-opt[data-think="${item.id}"]`)
          || document.querySelector(`.effort-menu-item[data-effort-pick="${item.id}"]`);
        if (realOpt) {
          suppressOutsideClose = true;
          try { realOpt.click(); } finally { suppressOutsideClose = false; }
        }
        updateScopeUI(hwPill, idx);
      };

      const modelsCol = deck.querySelector('#m01-hw-models-list');
      modelsCol.addEventListener('click', (e) => {
        const btn = e.target.closest('[data-m01-model-val]');
        if (!btn) return;
        const sel = document.getElementById('composer-model-select');
        if (sel) {
          sel.value = btn.dataset.m01ModelVal;
          sel.dispatchEvent(new Event('change', { bubbles: true }));
        }
        closeAllPills();
        setTimeout(scheduleSync, 50);
      });

      deck.querySelector('.m01-effort-seg').addEventListener('click', (e) => {
        const btn = e.target.closest('[data-m01-effort]');
        if (!btn) return;
        e.stopPropagation();
        applyEffortStep(Number(btn.dataset.step));
      });

      const sendBtn = document.getElementById('send');
      if (sendBtn && sendBtn.parentElement === composerRight) {
        composerRight.insertBefore(hwPill, sendBtn);
      } else {
        composerRight.insertBefore(hwPill, composerRight.firstChild);
      }
    }

    // Crisp click-outside & keyboard dismissal (zero whole-window blur scrim)
    document.addEventListener('click', (e) => {
      if (suppressOutsideClose) return;
      if (!e.target.closest('.m01-exp-pill')) closeAllPills();
    });
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') closeAllPills();
    }, true);

    const SUBTREE_SELECTORS = [
      '.split-tablist',
      '#composer-model-select',
      '#composer-effort-label',
      '#composer-think-seg',
      '#model-label',
      '#temp-label',
      '#vram-label',
      '#kv-label',
    ];
    let subtreeObs = null;
    const syncSubtreeObserver = () => {
      if (isPillTheme()) {
        if (!subtreeObs) {
          subtreeObs = new MutationObserver(() => {
            if (isPillTheme()) scheduleSync();
          });
          SUBTREE_SELECTORS.forEach((sel) => {
            const node = document.querySelector(sel);
            if (node) subtreeObs.observe(node, { attributes: true, childList: true, subtree: true, characterData: true });
          });
        }
        scheduleSync();
      } else if (subtreeObs) {
        subtreeObs.disconnect();
        subtreeObs = null;
      }
    };

    const bodyObs = new MutationObserver(syncSubtreeObserver);
    bodyObs.observe(document.body, { attributes: true, attributeFilter: ['data-theme', 'data-active-view'] });
    syncSubtreeObserver();

    mountUnifiedTitlebar();
    if (isPillTheme()) syncAllPills();
  }

  function updateScopeUI(hwPill, stepIdx) {
    const lv = Math.max(0, Math.min(EFFORT_ITEMS.length - 1, stepIdx));
    const meta = EFFORT_ITEMS[lv] || EFFORT_ITEMS[3];
    const valEl = document.getElementById('m01-scope-val');
    if (valEl) {
      valEl.textContent = meta.readout;
    }
    hwPill.querySelectorAll('[data-m01-effort]').forEach((b, i) => {
      b.classList.toggle('is-active', i === lv);
      b.setAttribute('aria-pressed', i === lv ? 'true' : 'false');
    });
  }

  function syncHardwarePill() {
    const hwPill = document.getElementById('m01-desk-hw-pill');
    if (!hwPill) return;

    const modelTxt = document.getElementById('model-label')?.textContent?.trim()
      || document.getElementById('composer-model-select')?.value
      || 'qwen4-35b-a3b';
    const tempTxt = document.getElementById('temp-label')?.textContent?.trim() || '—°C';
    const vramTxt = document.getElementById('vram-label')?.textContent?.trim() || '…';
    const kvTxt = document.getElementById('kv-label')?.textContent?.trim() || '0%';
    const vramW = document.getElementById('vram-fill')?.style.width || '0%';
    const kvW = document.getElementById('kv-fill')?.style.width || '0%';
    const online = document.getElementById('conn-dot')?.classList.contains('ok')
      || document.getElementById('gpu-conn-dot')?.classList.contains('ok');

    hwPill.setAttribute('data-tone', online ? 'teal' : 'amber');
    hwPill.querySelector('.m01-exp-name').textContent = shortModel(modelTxt, 28);
    const badge = hwPill.querySelector('.m01-exp-badge');
    if (badge) {
      badge.classList.add('hidden');
    }

    const activeEffortKey = document.querySelector('.think-opt.active')?.dataset.think
      || document.querySelector('.effort-menu-item.active')?.dataset.effortPick
      || 'high';
    const activeEffortIdx = Math.max(0, EFFORT_ITEMS.findIndex((x) => x.id === activeEffortKey));
    updateScopeUI(hwPill, activeEffortIdx);

    const elStats = document.getElementById('m01-hw-stats');
    const elVramF = document.getElementById('m01-hw-vram-fill');
    const elVramL = document.getElementById('m01-hw-vram-lbl');
    const elKvF = document.getElementById('m01-hw-kv-fill');
    const elKvL = document.getElementById('m01-hw-kv-lbl');
    if (elStats) elStats.textContent = `KV · ${tempTxt}`;
    if (elVramF) elVramF.style.width = vramW;
    if (elVramL) elVramL.textContent = vramTxt;
    if (elKvF) elKvF.style.width = kvW;
    if (elKvL) elKvL.textContent = kvTxt;

    const sel = document.getElementById('composer-model-select');
    const modelsList = document.getElementById('m01-hw-models-list');
    if (sel && modelsList && (hwPill.classList.contains('is-expanded') || modelsList.childElementCount === 0)) {
      const opts = Array.from(sel.options || []).slice(0, 12);
      const curVal = sel.value;
      const sig = `${curVal}||` + opts.map((o) => `${o.value}:${o.textContent}:${o.parentElement?.label || ''}`).join('|');
      if (sig === lastModelsSig) return;
      lastModelsSig = sig;
      const groupOrder = [];
      const byGroup = new Map();
      opts.forEach((opt) => {
        const gLabel = opt.parentElement && opt.parentElement.tagName === 'OPTGROUP'
          ? opt.parentElement.label
          : (opt.value.startsWith('nous/') ? 'Nous Portal'
            : opt.value.startsWith('gemini/') ? 'Google Gemini'
            : opt.value.startsWith('openrouter/') ? 'OpenRouter' : 'Local GPU');
        if (!byGroup.has(gLabel)) {
          byGroup.set(gLabel, []);
          groupOrder.push(gLabel);
        }
        byGroup.get(gLabel).push(opt);
      });

      modelsList.innerHTML = groupOrder.map((gLabel) => {
        const items = byGroup.get(gLabel);
        const rows = items.map((opt) => {
          const active = opt.value === curVal;
          const cleanName = (opt.textContent || opt.value).replace(/\s*●\s*$/, '').trim();
          return `
            <button type="button" class="m01-hw-mrow${active ? ' is-active' : ''}" data-m01-model-val="${esc(opt.value)}" role="menuitem">
              <span class="m01-hw-mname">${esc(shortModel(cleanName, 28))}</span>
              <span class="m01-hw-check" aria-hidden="true">${active ? CHECK_SVG : ''}</span>
            </button>
          `;
        }).join('');
        return `<div class="m01-hw-mgrp">${esc(gLabel)}</div>${rows}`;
      }).join('');
    }
  }

  function syncAllPills() {
    syncHardwarePill();

    // Sync Sidecar Inspector Pill
    const scPill = document.getElementById('m01-desk-sidecar-pill');
    if (scPill) {
      const activeTab = document.querySelector('.split-tab.active');
      const curTab = (activeTab && activeTab.dataset.splitTab) || 'screen';
      const meta = SIDECAR_ITEMS.find((x) => x.id === curTab) || SIDECAR_ITEMS[0];
      scPill.setAttribute('data-tone', meta.tone);
      scPill.querySelector('.m01-exp-idx').textContent = meta.idx;
      scPill.querySelector('.m01-exp-name').textContent = meta.label;
      scPill.querySelectorAll('[data-m01-sidecar]').forEach((k) => {
        k.classList.toggle('is-active', k.dataset.m01Sidecar === meta.id);
      });
    }
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', mountPills);
  } else {
    mountPills();
  }
})();
