/* M-01 Exploding Pill Experimental Theme Controller (Desktop GUI)
 * Active only when document.documentElement.dataset.theme === 'm01-pill'.
 * Streamlined, zero-redundancy Teenage Engineering / M-01 hardware deck:
 *   Topbar Left  : [TH · SESSIONS]  [01 · MENU]
 *   Topbar Right : [FX · DECK]      (panels + chassis theme strip)
 *   Composer     : [MD · MODEL]     [RIG · THINK] (both explode upward)
 *   Inspector    : [01 · SIDECAR]   (5 inspector lenses)
 */
(() => {
  'use strict';

  const MODE_ITEMS = [
    { id: 'chat', idx: '01', label: 'CHAT', triggerLabel: 'MENU', sub: 'Main thread', tone: 'coral', clickSel: '.nav-item[data-view="chat"]' },
    { id: 'settings', idx: '02', label: 'GENERAL', sub: 'Prefs & host', tone: 'teal', clickSel: '.subnav-tab[data-subview="settings"]', parentView: 'settings' },
    { id: 'memory', idx: '03', label: 'MEMORY', sub: 'Recall & notes', tone: 'sky', clickSel: '.subnav-tab[data-subview="memory"]', parentView: 'settings' },
    { id: 'gateways', idx: '04', label: 'CHANNELS', sub: 'Gateways & bots', tone: 'teal', clickSel: '.subnav-tab[data-subview="gateways"]', parentView: 'settings' },
    { id: 'plugins', idx: '05', label: 'CONNECTORS', sub: 'MCP & keys', tone: 'amber', clickSel: '.subnav-tab[data-subview="plugins"]', parentView: 'settings' },
    { id: 'approvals', idx: '06', label: 'APPROVALS', sub: 'Safety gates', tone: 'coral', clickSel: '.subnav-tab[data-subview="approvals"]', parentView: 'settings' },
    { id: 'audit', idx: '07', label: 'ACTIVITY', sub: 'SHA-256 log', tone: 'violet', clickSel: '.subnav-tab[data-subview="audit"]', parentView: 'settings' },
    { id: 'rsi', idx: '08', label: 'TELEMETRY', sub: 'Engine & RSI', tone: 'teal', clickSel: '.subnav-tab[data-subview="rsi"]', parentView: 'settings' },
  ];

  const SIDECAR_ITEMS = [
    { id: 'screen', idx: '01', label: 'SCREEN / DIFF', sub: 'Verified diffs', tone: 'coral' },
    { id: 'build-watch', idx: '02', label: 'PREVIEW', sub: 'Live HTML/build', tone: 'teal' },
    { id: 'steps', idx: '03', label: 'STEPS', sub: 'Tool trace', tone: 'sky' },
    { id: 'inside', idx: '04', label: 'LOOK INSIDE', sub: 'Context & KV', tone: 'amber' },
    { id: 'provenance', idx: '05', label: 'PROVENANCE', sub: 'Source trail', tone: 'violet' },
  ];

  const PANEL_ACTIONS = [
    { id: 'inspector', idx: '01', label: 'INSPECTOR', sub: 'Sidecar (Ctrl+\\)', tone: 'teal', targetSel: '#split-toggle-btn' },
    { id: 'preview', idx: '02', label: 'PREVIEW', sub: 'Build watch', tone: 'sky', targetSel: '#build-watch-toggle-btn' },
    { id: 'autoexec', idx: '03', label: 'EXEC MODE', sub: 'Confirm / Auto', tone: 'amber', targetSel: '#auto-exec-btn' },
    { id: 'auditseal', idx: '04', label: 'AUDIT SEAL', sub: 'Verify chain', tone: 'teal', targetSel: '#audit-seal-pill' },
    { id: 'subagents', idx: '05', label: 'SUBAGENTS', sub: 'Agent fleet', tone: 'violet', targetSel: '#subagents-pill-btn' },
    { id: 'jobs', idx: '06', label: 'JOBS', sub: 'Durable runs', tone: 'coral', targetSel: '#jobs-pill-btn' },
  ];

  const THEME_CHOICES = [
    { id: 'm01-pill', label: 'M-01', swatch: ['#1e1d1c', '#ff5442', '#6cf2ea'] },
    { id: 'nocturne', label: 'NOCT', swatch: ['#272524', '#ff5442', '#6cf2ea'] },
    { id: 'rack', label: 'RACK', swatch: ['#26262a', '#ff6556', '#3fbdb6'] },
    { id: 'instrument', label: 'INST', swatch: ['#f2efe9', '#e85d2a', '#1d1d1b'] },
    { id: 'nocturne-paper', label: 'PAPR', swatch: ['#f8f5ef', '#b4741d', '#1c1a17'] },
    { id: 'daylight', label: 'DAY', swatch: ['#fdfcfa', '#0f766e', '#e6dfd3'] },
    { id: 'oled', label: 'OLED', swatch: ['#000000', '#0a84ff', '#1c1c1e'] },
  ];

  const EFFORT_ITEMS = [
    { id: 'off', label: 'OFF', sub: 'Direct' },
    { id: 'low', label: 'LOW', sub: '2K' },
    { id: 'medium', label: 'MED', sub: '6K' },
    { id: 'high', label: 'HIGH', sub: '12K' },
    { id: 'max', label: 'MAX', sub: 'Full' },
  ];

  let mounted = false;
  let syncRaf = 0;

  function isPillTheme() {
    return document.documentElement.dataset.theme === 'm01-pill';
  }

  function esc(str) {
    return String(str || '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  function shortLabel(str, max = 18) {
    const clean = String(str || '').trim();
    if (!clean) return 'NEW CHAT';
    return clean.length > max ? `${clean.slice(0, max - 1)}…` : clean;
  }

  function shortModel(str, max = 16) {
    const clean = String(str || '').trim();
    if (!clean) return 'ENGINE';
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
    if (next) {
      syncAllPills();
      const focusTarget = pillEl.querySelector('.m01-sess-search-input');
      if (focusTarget) setTimeout(() => focusTarget.focus(), 60);
    }
  }

  function createPillShell(id, deckTitle, deckHint, opts = {}) {
    const wrap = document.createElement('div');
    const classes = ['m01-exp-pill'];
    if (opts.alignRight) classes.push('align-right');
    if (opts.dropUp) classes.push('drop-up');
    if (opts.wide) classes.push('is-wide');
    wrap.className = classes.join(' ');
    wrap.id = id;
    wrap.innerHTML = `
      <button type="button" class="m01-exp-trigger" aria-expanded="false" aria-haspopup="true">
        <span class="m01-exp-led" aria-hidden="true"></span>
        <span class="m01-exp-idx">${esc(opts.idx || '01')}</span>
        <span class="m01-exp-name">${esc(opts.name || 'DECK')}</span>
        <span class="m01-exp-badge hidden"></span>
        <span class="m01-exp-sep" aria-hidden="true"></span>
        <span class="m01-exp-dots" aria-hidden="true"><i></i><i></i><i></i><i></i></span>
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
    return wrap;
  }

  function activateMode(item) {
    if (item.parentView === 'settings') {
      const settingsNav = document.querySelector('.nav-item[data-view="settings"]');
      if (settingsNav && !settingsNav.classList.contains('active')) {
        settingsNav.click();
      }
    }
    const target = document.querySelector(item.clickSel);
    if (target) target.click();
    closeAllPills();
    scheduleSync();
  }

  function getRealSessionNodes() {
    return Array.from(document.querySelectorAll('#sessions .session-item'));
  }

  function stepSession(delta) {
    const nodes = getRealSessionNodes();
    if (nodes.length < 2) return;
    const activeIdx = Math.max(0, nodes.findIndex((n) => n.classList.contains('active')));
    const nextIdx = (activeIdx + delta + nodes.length) % nodes.length;
    nodes[nextIdx].click();
    scheduleSync();
  }

  function scheduleSync() {
    if (syncRaf) return;
    syncRaf = requestAnimationFrame(() => {
      syncRaf = 0;
      if (isPillTheme()) syncAllPills();
    });
  }

  function mountPills() {
    if (mounted) return;
    mounted = true;

    const topLeft = document.querySelector('.topbar-left');
    const topRight = document.querySelector('.topbar-right');

    // 1. SESSIONS CARTRIDGE (Topbar Left #1)
    if (topLeft && !document.getElementById('m01-desk-sessions-pill')) {
      const sessPill = createPillShell('m01-desk-sessions-pill', 'M-01 // SESSIONS', 'CTRL+B · SCROLL', {
        idx: 'TH',
        name: 'SESSIONS',
        wide: true,
      });
      sessPill.setAttribute('data-tone', 'teal');

      const extra = sessPill.querySelector('.m01-exp-extra');
      extra.innerHTML = `
        <div class="m01-sess-toolbar">
          <button type="button" class="m01-sess-cta" data-m01-new-chat="1">
            <span>+ NEW CHAT</span>
          </button>
          <input type="text" class="m01-sess-search-input" placeholder="Filter threads…" aria-label="Filter threads" />
        </div>
      `;

      const searchInp = extra.querySelector('.m01-sess-search-input');
      searchInp.addEventListener('input', () => {
        const realSearch = document.getElementById('session-search');
        if (realSearch) {
          realSearch.value = searchInp.value;
          realSearch.dispatchEvent(new Event('input', { bubbles: true }));
        }
        setTimeout(syncSessionsDeck, 40);
      });
      searchInp.addEventListener('keydown', (e) => {
        if (e.key === 'Escape') {
          e.stopPropagation();
          closeAllPills();
        }
      });

      extra.addEventListener('click', (e) => {
        if (e.target.closest('[data-m01-new-chat]')) {
          closeAllPills();
          const chatNav = document.querySelector('.nav-item[data-view="chat"]');
          if (chatNav && !chatNav.classList.contains('active')) chatNav.click();
          document.getElementById('new-session')?.click();
          setTimeout(scheduleSync, 80);
        }
      });

      const grid = sessPill.querySelector('.m01-exp-grid');
      grid.classList.add('cols-2', 'm01-sess-grid');
      grid.addEventListener('click', (e) => {
        const actBtn = e.target.closest('[data-m01-sess-act]');
        const card = e.target.closest('[data-m01-sess-id]');
        if (!card) return;
        const sid = card.dataset.m01SessId;
        const realItem = getRealSessionNodes().find((n) => n.dataset.sessionId === sid);
        if (!realItem) return;

        if (actBtn) {
          e.stopPropagation();
          const act = actBtn.dataset.m01SessAct;
          const btns = Array.from(realItem.querySelectorAll('.sess-act-btn'));
          if (act === 'split' && btns[0]) {
            closeAllPills();
            btns[0].click();
          } else if (act === 'delete') {
            const delBtn = btns.find((b) => /delete|remove|trash|×/i.test(b.title || b.textContent || '')) || btns[btns.length - 1];
            if (delBtn) delBtn.click();
            setTimeout(syncSessionsDeck, 120);
          }
          return;
        }

        const chatNav = document.querySelector('.nav-item[data-view="chat"]');
        if (chatNav && !chatNav.classList.contains('active')) chatNav.click();
        realItem.click();
        closeAllPills();
        setTimeout(scheduleSync, 50);
      });

      sessPill.querySelector('.m01-exp-trigger').addEventListener('wheel', (e) => {
        if (!isPillTheme()) return;
        e.preventDefault();
        stepSession(e.deltaY > 0 ? 1 : -1);
      }, { passive: false });

      topLeft.insertBefore(sessPill, topLeft.firstChild);
    }

    // 2. WORKSPACE MODE CARTRIDGE (Topbar Left #2)
    if (topLeft && !document.getElementById('m01-desk-mode-pill')) {
      const modePill = createPillShell('m01-desk-mode-pill', 'M-01 // WORKSPACE MODE', 'SCROLL · ESC', {
        idx: '01',
        name: 'CHAT',
      });
      const grid = modePill.querySelector('.m01-exp-grid');
      grid.classList.add('cols-4');
      grid.innerHTML = MODE_ITEMS.map((it, i) => `
        <button type="button" class="m01-exp-key" style="--k-i:${i}" data-m01-mode="${it.id}" data-tone="${it.tone}">
          <span class="m01-ek-top">
            <span class="m01-ek-idx">${it.idx}</span>
            <span class="m01-ek-led is-${it.tone}" aria-hidden="true"></span>
          </span>
          <span class="m01-ek-label">${it.label}</span>
          <span class="m01-ek-sub">${it.sub}</span>
        </button>
      `).join('');
      grid.addEventListener('click', (e) => {
        const btn = e.target.closest('[data-m01-mode]');
        if (!btn) return;
        const item = MODE_ITEMS.find((x) => x.id === btn.dataset.m01Mode);
        if (item) activateMode(item);
      });
      modePill.querySelector('.m01-exp-trigger').addEventListener('wheel', (e) => {
        if (!isPillTheme()) return;
        e.preventDefault();
        const activeId = getCurrentModeId();
        const curIdx = Math.max(0, MODE_ITEMS.findIndex((x) => x.id === activeId));
        const step = e.deltaY > 0 ? 1 : -1;
        activateMode(MODE_ITEMS[(curIdx + step + MODE_ITEMS.length) % MODE_ITEMS.length]);
      }, { passive: false });

      const sessPill = document.getElementById('m01-desk-sessions-pill');
      if (sessPill && sessPill.nextSibling) {
        topLeft.insertBefore(modePill, sessPill.nextSibling);
      } else {
        topLeft.appendChild(modePill);
      }
    }

    // 3. PANELS & CHASSIS DECK (Topbar Right — Sidecars + Theme Swatch Strip)
    if (topRight && !document.getElementById('m01-desk-panels-pill')) {
      const panelsPill = createPillShell('m01-desk-panels-pill', 'M-01 // PANELS & CHASSIS', 'SIDECARS · THEME', {
        idx: 'FX',
        name: 'DECK',
        alignRight: true,
      });
      panelsPill.setAttribute('data-tone', 'amber');
      const grid = panelsPill.querySelector('.m01-exp-grid');
      grid.classList.add('cols-3');
      grid.innerHTML = PANEL_ACTIONS.map((act, i) => `
        <button type="button" class="m01-exp-key" style="--k-i:${i}" data-m01-panel="${act.id}" data-tone="${act.tone}">
          <span class="m01-ek-top">
            <span class="m01-ek-idx">${act.idx}</span>
            <span class="m01-ek-led is-${act.tone}" aria-hidden="true"></span>
          </span>
          <span class="m01-ek-label">${act.label}</span>
          <span class="m01-ek-sub" data-m01-panel-sub="${act.id}">${act.sub}</span>
        </button>
      `).join('');
      grid.addEventListener('click', (e) => {
        const btn = e.target.closest('[data-m01-panel]');
        if (!btn) return;
        const act = PANEL_ACTIONS.find((x) => x.id === btn.dataset.m01Panel);
        if (!act) return;
        const real = document.querySelector(act.targetSel);
        closeAllPills();
        if (real) real.click();
        setTimeout(scheduleSync, 60);
      });

      const foot = panelsPill.querySelector('.m01-exp-foot');
      foot.innerHTML = `
        <div class="m01-theme-strip">
          <span class="m01-theme-strip-lbl">CHASSIS</span>
          <div class="m01-theme-strip-keys">
            ${THEME_CHOICES.map((th) => `
              <button type="button" class="m01-th-btn" data-m01-theme="${th.id}" title="Switch theme: ${th.label}">
                <span class="m01-th-swatch">${th.swatch.map((c) => `<i style="background:${c}"></i>`).join('')}</span>
                <span>${th.label}</span>
              </button>
            `).join('')}
          </div>
        </div>
      `;
      foot.addEventListener('click', (e) => {
        const btn = e.target.closest('[data-m01-theme]');
        if (!btn) return;
        const realThemeBtn = document.querySelector(`.theme-dot[data-pick-theme="${btn.dataset.m01Theme}"]`);
        closeAllPills();
        if (realThemeBtn) realThemeBtn.click();
        setTimeout(scheduleSync, 50);
      });

      topRight.appendChild(panelsPill);
    }

    // 4. INSPECTOR SIDECAR CARTRIDGE
    const splitTabs = document.getElementById('split-tabs');
    if (splitTabs && !document.getElementById('m01-desk-sidecar-pill')) {
      const scPill = createPillShell('m01-desk-sidecar-pill', 'M-01 // SIDECAR INSPECTOR', '5 LENSES', {
        idx: '01',
        name: 'SCREEN / DIFF',
      });
      const grid = scPill.querySelector('.m01-exp-grid');
      grid.classList.add('cols-2');
      grid.innerHTML = SIDECAR_ITEMS.map((it, i) => `
        <button type="button" class="m01-exp-key" style="--k-i:${i}" data-m01-sidecar="${it.id}" data-tone="${it.tone}">
          <span class="m01-ek-top">
            <span class="m01-ek-idx">${it.idx}</span>
            <span class="m01-ek-led is-${it.tone}" aria-hidden="true"></span>
          </span>
          <span class="m01-ek-label">${it.label}</span>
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

    // 5. COMPOSER MODEL & ENGINE CARTRIDGE (Explodes UPWARD right in the composer)
    const composerLeft = document.querySelector('.composer-left');
    if (composerLeft && !document.getElementById('m01-desk-hw-pill')) {
      const hwPill = createPillShell('m01-desk-hw-pill', 'M-01 // MODEL & ENGINE', 'VRAM · KV · SWITCH', {
        idx: 'MD',
        name: 'MODEL',
        dropUp: true,
      });
      hwPill.setAttribute('data-tone', 'teal');
      hwPill.querySelector('.m01-exp-extra').innerHTML = `
        <div class="m01-hw-telemetry">
          <div class="m01-hw-top">
            <span class="m01-hw-model" id="m01-hw-model">qwen4-35b-a3b</span>
            <span class="m01-hw-stats" id="m01-hw-stats">—°C · 256K</span>
          </div>
          <div class="m01-hw-bar-row">
            <span>VRAM</span>
            <div class="m01-hw-track"><div class="m01-hw-fill is-coral" id="m01-hw-vram-fill"></div></div>
            <span id="m01-hw-vram-lbl">…</span>
          </div>
          <div class="m01-hw-bar-row">
            <span>KV</span>
            <div class="m01-hw-track"><div class="m01-hw-fill is-teal" id="m01-hw-kv-fill"></div></div>
            <span id="m01-hw-kv-lbl">0%</span>
          </div>
          <div class="m01-hw-foot">
            <span id="m01-hw-mcp">0 MCP</span>
            <span class="m01-hw-tag">SELECT ACTIVE MODEL</span>
          </div>
        </div>
      `;

      const grid = hwPill.querySelector('.m01-exp-grid');
      grid.classList.add('cols-2');
      grid.addEventListener('click', (e) => {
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

      composerLeft.insertBefore(hwPill, composerLeft.firstChild);
    }

    // 6. COMPOSER RIG CARTRIDGE (Explodes UPWARD — Effort, Attach, Trace, Commands)
    if (composerLeft && !document.getElementById('m01-desk-composer-pill')) {
      const compPill = createPillShell('m01-desk-composer-pill', 'M-01 // COMPOSER RIG', 'EFFORT · ATTACH · TRACE', {
        idx: 'RIG',
        name: 'THINK · HIGH',
        dropUp: true,
      });
      compPill.setAttribute('data-tone', 'coral');

      const extra = compPill.querySelector('.m01-exp-extra');
      extra.innerHTML = `
        <div class="m01-effort-strip">
          ${EFFORT_ITEMS.map((ef) => `
            <button type="button" class="m01-eff-key" data-m01-effort="${ef.id}">
              <span>${ef.label}</span>
              <small>${ef.sub}</small>
            </button>
          `).join('')}
        </div>
      `;
      extra.addEventListener('click', (e) => {
        const btn = e.target.closest('[data-m01-effort]');
        if (!btn) return;
        const val = btn.dataset.m01Effort;
        const realOpt = document.querySelector(`.think-opt[data-think="${val}"]`)
          || document.querySelector(`.effort-menu-item[data-effort-pick="${val}"]`);
        if (realOpt) realOpt.click();
        closeAllPills();
        setTimeout(scheduleSync, 50);
      });

      const grid = compPill.querySelector('.m01-exp-grid');
      grid.classList.add('cols-3');
      grid.innerHTML = `
        <button type="button" class="m01-exp-key" style="--k-i:0" data-m01-comp="attach" data-tone="coral">
          <span class="m01-ek-top"><span class="m01-ek-idx">01</span><span class="m01-ek-led is-coral"></span></span>
          <span class="m01-ek-label">+ ATTACH</span>
          <span class="m01-ek-sub">Files &amp; images</span>
        </button>
        <button type="button" class="m01-exp-key" style="--k-i:1" data-m01-comp="trace" data-tone="teal">
          <span class="m01-ek-top"><span class="m01-ek-idx">02</span><span class="m01-ek-led is-teal"></span></span>
          <span class="m01-ek-label">TRACE</span>
          <span class="m01-ek-sub" id="m01-comp-trace-sub">Expand: ON</span>
        </button>
        <button type="button" class="m01-exp-key" style="--k-i:2" data-m01-comp="palette" data-tone="sky">
          <span class="m01-ek-top"><span class="m01-ek-idx">03</span><span class="m01-ek-led is-sky"></span></span>
          <span class="m01-ek-label">COMMANDS</span>
          <span class="m01-ek-sub">Palette (Ctrl+K)</span>
        </button>
      `;
      grid.addEventListener('click', (e) => {
        const btn = e.target.closest('[data-m01-comp]');
        if (!btn) return;
        const act = btn.dataset.m01Comp;
        if (act === 'attach') {
          closeAllPills();
          document.getElementById('attach-btn')?.click();
        } else if (act === 'trace') {
          const cb = document.getElementById('show-thinking');
          if (cb) {
            cb.checked = !cb.checked;
            cb.dispatchEvent(new Event('change', { bubbles: true }));
          }
          scheduleSync();
        } else if (act === 'palette') {
          closeAllPills();
          document.getElementById('omnibox-trigger')?.click();
        }
      });

      const hwPill = document.getElementById('m01-desk-hw-pill');
      if (hwPill && hwPill.nextSibling) {
        composerLeft.insertBefore(compPill, hwPill.nextSibling);
      } else {
        composerLeft.appendChild(compPill);
      }
    }

    // Crisp click-outside & keyboard dismissal (zero whole-window blur scrim)
    document.addEventListener('click', (e) => {
      if (!e.target.closest('.m01-exp-pill')) closeAllPills();
    });
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') {
        closeAllPills();
      } else if (isPillTheme() && (e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'b' && !e.shiftKey) {
        e.preventDefault();
        e.stopPropagation();
        togglePill(document.getElementById('m01-desk-sessions-pill'));
      }
    }, true);

    const obs = new MutationObserver(() => {
      if (isPillTheme()) scheduleSync();
    });
    obs.observe(document.body, { attributes: true, attributeFilter: ['data-theme', 'data-active-view'] });
    [
      '#sessions',
      '.split-tablist',
      '#settings-subnav',
      '#auto-exec-btn',
      '#composer-model-select',
      '#composer-effort-label',
      '#composer-think-seg',
      '#model-label',
      '#temp-label',
      '#vram-label',
      '#kv-label',
      '#approval-count',
      '#header-title',
    ].forEach((sel) => {
      const node = document.querySelector(sel);
      if (node) obs.observe(node, { attributes: true, childList: true, subtree: true, characterData: true });
    });

    syncAllPills();
  }

  function getCurrentModeId() {
    const activeView = document.body.dataset.activeView || 'chat';
    if (activeView === 'chat') return 'chat';
    const activeSub = document.querySelector('.subnav-tab.active');
    if (activeSub && activeSub.dataset.subview) return activeSub.dataset.subview;
    return activeView;
  }

  function syncSessionsDeck() {
    const sessPill = document.getElementById('m01-desk-sessions-pill');
    if (!sessPill) return;

    const realNodes = getRealSessionNodes();
    const activeNode = realNodes.find((n) => n.classList.contains('active'));
    const rawTitle = activeNode?.querySelector('.session-title')?.textContent?.trim() || '';
    const isGeneric = !rawTitle || /^(new chat|new session|chat)$/i.test(rawTitle);
    const activeTitle = isGeneric ? 'SESSIONS' : rawTitle;
    const anyRunning = realNodes.some((n) => n.classList.contains('running'));

    sessPill.setAttribute('data-tone', anyRunning ? 'coral' : 'teal');
    sessPill.querySelector('.m01-exp-name').textContent = shortLabel(activeTitle, 20).toUpperCase();
    const badge = sessPill.querySelector('.m01-exp-badge');
    if (badge) {
      badge.textContent = String(realNodes.length);
      badge.classList.toggle('hidden', realNodes.length === 0);
    }

    const grid = sessPill.querySelector('.m01-sess-grid');
    if (!grid) return;

    if (realNodes.length === 0) {
      grid.innerHTML = `<div class="m01-sess-empty">No matching threads — hit + NEW CHAT above.</div>`;
      return;
    }

    grid.innerHTML = realNodes.slice(0, 24).map((node, i) => {
      const sid = node.dataset.sessionId || '';
      const title = node.querySelector('.session-title')?.textContent?.trim() || 'New chat';
      const origin = node.querySelector('.session-origin')?.textContent?.trim() || '';
      const isAct = node.classList.contains('active');
      const isRun = node.classList.contains('running');
      const tone = isRun ? 'coral' : (isAct ? 'teal' : 'sky');
      const idx = String(i + 1).padStart(2, '0');
      return `
        <div class="m01-exp-key m01-sess-card${isAct ? ' is-active' : ''}${isRun ? ' is-running' : ''}" style="--k-i:${Math.min(i, 12)}" data-m01-sess-id="${esc(sid)}" data-tone="${tone}" role="menuitem" tabindex="0">
          <div class="m01-ek-top">
            <span class="m01-ek-idx">${idx}${isRun ? ' · LIVE' : ''}</span>
            <span class="m01-sess-card-acts">
              <button type="button" class="m01-mini-btn" data-m01-sess-act="split" title="Open side-by-side">▥</button>
              <button type="button" class="m01-mini-btn is-danger" data-m01-sess-act="delete" title="Delete thread">×</button>
              <span class="m01-ek-led is-${tone}" aria-hidden="true"></span>
            </span>
          </div>
          <div class="m01-ek-label">${esc(title)}</div>
          <div class="m01-ek-sub">${esc(origin || (isAct ? 'Active thread' : 'Click to open'))}</div>
        </div>
      `;
    }).join('');
  }

  function syncHardwarePill() {
    const hwPill = document.getElementById('m01-desk-hw-pill');
    if (!hwPill) return;

    const modelTxt = document.getElementById('model-label')?.textContent?.trim()
      || document.getElementById('composer-model-select')?.value
      || 'qwen4-35b-a3b';
    const tempTxt = document.getElementById('temp-label')?.textContent?.trim() || '—°C';
    const ctxTxt = document.getElementById('ctx-label')?.textContent?.trim() || '256K';
    const vramTxt = document.getElementById('vram-label')?.textContent?.trim() || '…';
    const kvTxt = document.getElementById('kv-label')?.textContent?.trim() || '0%';
    const mcpTxt = document.getElementById('plugins-chip')?.textContent?.trim() || '0 MCP';
    const vramW = document.getElementById('vram-fill')?.style.width || '0%';
    const kvW = document.getElementById('kv-fill')?.style.width || '0%';
    const online = document.getElementById('conn-dot')?.classList.contains('ok')
      || document.getElementById('gpu-conn-dot')?.classList.contains('ok');

    hwPill.setAttribute('data-tone', online ? 'teal' : 'amber');
    hwPill.querySelector('.m01-exp-name').textContent = shortModel(modelTxt, 16).toUpperCase();
    const badge = hwPill.querySelector('.m01-exp-badge');
    if (badge) {
      badge.textContent = tempTxt;
      badge.classList.toggle('hidden', !tempTxt || tempTxt === '—°C');
    }

    const elModel = document.getElementById('m01-hw-model');
    const elStats = document.getElementById('m01-hw-stats');
    const elVramF = document.getElementById('m01-hw-vram-fill');
    const elVramL = document.getElementById('m01-hw-vram-lbl');
    const elKvF = document.getElementById('m01-hw-kv-fill');
    const elKvL = document.getElementById('m01-hw-kv-lbl');
    const elMcp = document.getElementById('m01-hw-mcp');
    if (elModel) elModel.textContent = modelTxt;
    if (elStats) elStats.textContent = `${tempTxt} · ${ctxTxt}`;
    if (elVramF) elVramF.style.width = vramW;
    if (elVramL) elVramL.textContent = vramTxt;
    if (elKvF) elKvF.style.width = kvW;
    if (elKvL) elKvL.textContent = kvTxt;
    if (elMcp) elMcp.textContent = mcpTxt;

    const sel = document.getElementById('composer-model-select');
    const grid = hwPill.querySelector('.m01-exp-grid');
    if (sel && grid) {
      const opts = Array.from(sel.options || []);
      const curVal = sel.value;
      grid.innerHTML = opts.slice(0, 10).map((opt, i) => {
        const active = opt.value === curVal;
        return `
          <button type="button" class="m01-exp-key${active ? ' is-active' : ''}" style="--k-i:${i}" data-m01-model-val="${esc(opt.value)}" data-tone="${active ? 'teal' : 'sky'}">
            <span class="m01-ek-top">
              <span class="m01-ek-idx">${String(i + 1).padStart(2, '0')}</span>
              <span class="m01-ek-led is-${active ? 'teal' : 'sky'}"></span>
            </span>
            <span class="m01-ek-label">${esc(shortModel(opt.textContent || opt.value, 18))}</span>
            <span class="m01-ek-sub">${active ? 'Active engine' : 'Tap to switch'}</span>
          </button>
        `;
      }).join('');
    }
  }

  function syncComposerPill() {
    const compPill = document.getElementById('m01-desk-composer-pill');
    if (!compPill) return;

    const effortLbl = document.getElementById('composer-effort-label')?.textContent?.trim()
      || document.querySelector('.think-opt.active')?.textContent?.trim()
      || 'High';
    const activeEffortKey = document.querySelector('.think-opt.active')?.dataset.think
      || document.querySelector('.effort-menu-item.active')?.dataset.effortPick
      || effortLbl.toLowerCase();
    const traceOn = Boolean(document.getElementById('show-thinking')?.checked);

    compPill.querySelector('.m01-exp-name').textContent = `THINK · ${effortLbl.toUpperCase()}`;
    compPill.setAttribute('data-tone', activeEffortKey === 'off' ? 'teal' : 'coral');

    compPill.querySelectorAll('[data-m01-effort]').forEach((b) => {
      b.classList.toggle('is-active', b.dataset.m01Effort === activeEffortKey);
    });
    const traceKey = compPill.querySelector('[data-m01-comp="trace"]');
    if (traceKey) traceKey.classList.toggle('is-active', traceOn);
    const traceSub = document.getElementById('m01-comp-trace-sub');
    if (traceSub) traceSub.textContent = `Expand: ${traceOn ? 'ON' : 'OFF'}`;
  }

  function syncAllPills() {
    syncSessionsDeck();
    syncHardwarePill();
    syncComposerPill();

    // Sync Mode Pill
    const modePill = document.getElementById('m01-desk-mode-pill');
    if (modePill) {
      const curId = getCurrentModeId();
      const meta = MODE_ITEMS.find((x) => x.id === curId) || MODE_ITEMS[0];
      modePill.setAttribute('data-tone', meta.tone);
      modePill.querySelector('.m01-exp-idx').textContent = meta.idx;
      modePill.querySelector('.m01-exp-name').textContent = meta.triggerLabel || meta.label;
      const appBadge = document.getElementById('approval-count');
      const pillBadge = modePill.querySelector('.m01-exp-badge');
      const appCnt = appBadge && !appBadge.classList.contains('hidden') ? appBadge.textContent.trim() : '';
      if (pillBadge) {
        pillBadge.textContent = appCnt;
        pillBadge.classList.toggle('hidden', !appCnt || appCnt === '0');
      }
      modePill.querySelectorAll('[data-m01-mode]').forEach((k) => {
        k.classList.toggle('is-active', k.dataset.m01Mode === meta.id);
      });
    }

    // Sync Panels & Chassis Deck
    const panelsPill = document.getElementById('m01-desk-panels-pill');
    if (panelsPill) {
      const splitOpen = document.getElementById('split-toggle-btn')?.getAttribute('aria-pressed') === 'true';
      const prevOpen = document.getElementById('build-watch-toggle-btn')?.getAttribute('aria-pressed') === 'true';
      const autoOn = document.getElementById('auto-exec-btn')?.classList.contains('on');
      const autoLbl = document.getElementById('auto-exec-label')?.textContent || 'Confirm';
      panelsPill.querySelector('[data-m01-panel="inspector"]')?.classList.toggle('is-active', Boolean(splitOpen));
      panelsPill.querySelector('[data-m01-panel="preview"]')?.classList.toggle('is-active', Boolean(prevOpen));
      panelsPill.querySelector('[data-m01-panel="autoexec"]')?.classList.toggle('is-active', Boolean(autoOn));
      const autoSub = panelsPill.querySelector('[data-m01-panel-sub="autoexec"]');
      if (autoSub) autoSub.textContent = `Mode: ${autoLbl}`;
      const activeCount = [splitOpen, prevOpen, autoOn].filter(Boolean).length;
      const badge = panelsPill.querySelector('.m01-exp-badge');
      if (badge) {
        badge.textContent = String(activeCount);
        badge.classList.toggle('hidden', activeCount === 0);
      }
      const curTheme = document.documentElement.dataset.theme || 'm01-pill';
      panelsPill.querySelectorAll('[data-m01-theme]').forEach((k) => {
        k.classList.toggle('is-active', k.dataset.m01Theme === curTheme);
      });
    }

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
