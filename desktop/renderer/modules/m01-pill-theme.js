/* M-01 Exploding Pill Experimental Theme Controller (Desktop GUI)
 * Active only when document.documentElement.dataset.theme === 'm01-pill'.
 * Replaces cluttered menus, sidecar inspector tabs, and topbar panel buttons
 * with tactile Teenage Engineering / M-01 exploding keycap pills.
 */
(() => {
  'use strict';

  const MODE_ITEMS = [
    { id: 'chat', idx: '01', label: 'CHAT', sub: 'Main thread', tone: 'coral', clickSel: '.nav-item[data-view="chat"]' },
    { id: 'settings', idx: '02', label: 'GENERAL', sub: 'Model & theme', tone: 'teal', clickSel: '.subnav-tab[data-subview="settings"]', parentView: 'settings' },
    { id: 'memory', idx: '03', label: 'MEMORY', sub: 'Recall & notes', tone: 'sky', clickSel: '.subnav-tab[data-subview="memory"]', parentView: 'settings' },
    { id: 'gateways', idx: '04', label: 'CHANNELS', sub: 'Gateways & bots', tone: 'teal', clickSel: '.subnav-tab[data-subview="gateways"]', parentView: 'settings' },
    { id: 'plugins', idx: '05', label: 'CONNECTORS', sub: 'MCP & keys', tone: 'amber', clickSel: '.subnav-tab[data-subview="plugins"]', parentView: 'settings' },
    { id: 'approvals', idx: '06', label: 'APPROVALS', sub: 'Safety gates', tone: 'coral', clickSel: '.subnav-tab[data-subview="approvals"]', parentView: 'settings', badgeSel: '#approval-count' },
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

  let mounted = false;

  function isPillTheme() {
    return document.documentElement.dataset.theme === 'm01-pill';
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
  }

  function createPillShell(id, deckTitle, deckHint, alignRight = false) {
    const wrap = document.createElement('div');
    wrap.className = `m01-exp-pill${alignRight ? ' align-right' : ''}`;
    wrap.id = id;
    wrap.innerHTML = `
      <button type="button" class="m01-exp-trigger" aria-expanded="false" aria-haspopup="true">
        <span class="m01-exp-led" aria-hidden="true"></span>
        <span class="m01-exp-idx">01</span>
        <span class="m01-exp-name">CHAT</span>
        <span class="m01-exp-badge hidden"></span>
        <span class="m01-exp-sep" aria-hidden="true"></span>
        <span class="m01-exp-dots" aria-hidden="true"><i></i><i></i><i></i><i></i></span>
      </button>
      <div class="m01-exp-deck" role="menu">
        <div class="m01-exp-hairline" aria-hidden="true"></div>
        <div class="m01-exp-head">
          <span>${deckTitle}</span>
          <span class="m01-exp-hint">${deckHint}</span>
        </div>
        <div class="m01-exp-grid"></div>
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
    requestAnimationFrame(syncAllPills);
  }

  function mountPills() {
    if (mounted) return;
    mounted = true;

    // 1. Topbar Mode Selector Pill (Chat + all Settings sections)
    const topLeft = document.querySelector('.topbar-left');
    if (topLeft && !document.getElementById('m01-desk-mode-pill')) {
      const modePill = createPillShell('m01-desk-mode-pill', 'M-01 // WORKSPACE MODE', 'SCROLL · ESC', false);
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
      const titleEl = document.getElementById('header-title');
      if (titleEl && titleEl.parentElement === topLeft) {
        topLeft.insertBefore(modePill, titleEl);
      } else {
        topLeft.appendChild(modePill);
      }
    }

    // 2. Topbar Quick-Panels Exploding Pill (Inspector, Preview, Auto-Exec, Audit, Subagents, Jobs)
    const topRight = document.querySelector('.topbar-right');
    if (topRight && !document.getElementById('m01-desk-panels-pill')) {
      const panelsPill = createPillShell('m01-desk-panels-pill', 'M-01 // PANELS & SIDECARS', 'QUICK DECK', true);
      panelsPill.setAttribute('data-tone', 'teal');
      panelsPill.querySelector('.m01-exp-idx').textContent = 'FX';
      panelsPill.querySelector('.m01-exp-name').textContent = 'PANELS';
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
        setTimeout(syncAllPills, 60);
      });
      topRight.insertBefore(panelsPill, topRight.firstChild);
    }

    // 3. Sidecar Inspector Exploding Pill (replaces 5 cramped split-tabs)
    const splitTabs = document.getElementById('split-tabs');
    if (splitTabs && !document.getElementById('m01-desk-sidecar-pill')) {
      const scPill = createPillShell('m01-desk-sidecar-pill', 'M-01 // SIDECAR INSPECTOR', '5 LENSES', false);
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
        requestAnimationFrame(syncAllPills);
      });
      splitTabs.insertBefore(scPill, splitTabs.firstChild);
    }

    document.addEventListener('click', (e) => {
      if (!e.target.closest('.m01-exp-pill')) closeAllPills();
    });
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') closeAllPills();
    });

    // Observe view/tab/theme mutations to stay in lockstep
    const obs = new MutationObserver(() => {
      if (isPillTheme()) syncAllPills();
    });
    obs.observe(document.body, { attributes: true, attributeFilter: ['data-theme', 'data-active-view'] });
    const splitList = document.querySelector('.split-tablist');
    if (splitList) obs.observe(splitList, { attributes: true, subtree: true, attributeFilter: ['class'] });
    const subnav = document.getElementById('settings-subnav');
    if (subnav) obs.observe(subnav, { attributes: true, subtree: true, attributeFilter: ['class'] });
    const autoBtn = document.getElementById('auto-exec-btn');
    if (autoBtn) obs.observe(autoBtn, { attributes: true, childList: true, subtree: true });

    syncAllPills();
  }

  function getCurrentModeId() {
    const activeView = document.body.dataset.activeView || 'chat';
    if (activeView === 'chat') return 'chat';
    const activeSub = document.querySelector('.subnav-tab.active');
    if (activeSub && activeSub.dataset.subview) return activeSub.dataset.subview;
    return activeView;
  }

  function syncAllPills() {
    // Sync Mode Pill
    const modePill = document.getElementById('m01-desk-mode-pill');
    if (modePill) {
      const curId = getCurrentModeId();
      const meta = MODE_ITEMS.find((x) => x.id === curId) || MODE_ITEMS[0];
      modePill.setAttribute('data-tone', meta.tone);
      modePill.querySelector('.m01-exp-idx').textContent = meta.idx;
      modePill.querySelector('.m01-exp-name').textContent = meta.label;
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

    // Sync Panels Pill active states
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
