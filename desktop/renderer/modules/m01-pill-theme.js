/* M-01 Exploding-Key Deck Controller (Desktop GUI — Universal across all themes)
 * Familiar harness topbar layout with M-01 machined key aesthetics:
 *   Topbar Left  : [CH · CHATS]     [PN · PANELS]   (threads + live workspace tools)
 *   Topbar Right : [01 · SETTINGS]                  (views & config; themes live in General)
 *   Composer     : [+] left  ·  inline prompt  ·  [compact MODEL] [SEND] right
 *   Inspector    : [01 · SIDECAR]   (5 inspector lenses)
 */
(() => {
  'use strict';

  // Items sharing a `group` must stay adjacent: the deck prints one heading per run.
  const MODE_ITEMS = [
    { id: 'chat', idx: '01', label: 'Back to chat', triggerLabel: 'Settings', sub: 'Return to the conversation', tone: 'coral', clickSel: '.nav-item[data-view="chat"]' },
    { group: 'Assistant', id: 'settings', idx: '02', label: 'General', sub: 'Model & host', tone: 'teal', clickSel: '.subnav-tab[data-subview="settings"]', parentView: 'settings' },
    { group: 'Assistant', id: 'appearance', idx: '03', label: 'Appearance', sub: 'Themes & fx', tone: 'amber', clickSel: '.subnav-tab[data-subview="appearance"]', parentView: 'settings' },
    { group: 'Assistant', id: 'memory', idx: '04', label: 'Memory', sub: 'Memory & notes', tone: 'sky', clickSel: '.subnav-tab[data-subview="memory"]', parentView: 'settings' },
    { group: 'Connections', id: 'gateways', idx: '05', label: 'Channels', sub: 'Telegram & bots', tone: 'teal', clickSel: '.subnav-tab[data-subview="gateways"]', parentView: 'settings' },
    { group: 'Connections', id: 'plugins', idx: '06', label: 'Connectors & Keys', sub: 'Services & keys', tone: 'amber', clickSel: '.subnav-tab[data-subview="plugins"]', parentView: 'settings' },
    { group: 'Connections', id: 'devices', idx: '07', label: 'Devices', sub: 'Phone & companion', tone: 'sky', clickSel: '.subnav-tab[data-subview="devices"]', parentView: 'settings' },
    { group: 'Safety', id: 'approvals', idx: '08', label: 'Permissions', sub: 'Approval rules', tone: 'coral', clickSel: '.subnav-tab[data-subview="approvals"]', parentView: 'settings' },
    { group: 'Safety', id: 'audit', idx: '09', label: 'Activity Log', sub: 'Audit history', tone: 'violet', clickSel: '.subnav-tab[data-subview="audit"]', parentView: 'settings' },
    { group: 'System', id: 'rsi', idx: '10', label: 'Usage', sub: 'Spend & speed', tone: 'teal', clickSel: '.subnav-tab[data-subview="rsi"]', parentView: 'settings' },
    { group: 'System', id: 'about', idx: '11', label: 'Updates & About', sub: 'Versions & legal', tone: 'sky', clickSel: '.subnav-tab[data-subview="about"]', parentView: 'settings' },
  ];

  const SIDECAR_ITEMS = [
    { id: 'screen', idx: '01', label: 'Screen / Diff', sub: 'Verified diffs', tone: 'coral' },
    { id: 'build-watch', idx: '02', label: 'Preview', sub: 'Live HTML/build', tone: 'teal' },
    { id: 'steps', idx: '03', label: 'Steps', sub: 'Tool trace', tone: 'sky' },
    { id: 'inside', idx: '04', label: 'Look inside', sub: 'Context & KV', tone: 'amber' },
    { id: 'provenance', idx: '05', label: 'Provenance', sub: 'Source trail', tone: 'violet' },
  ];

  const PANEL_ACTIONS = [
    { group: 'Workspace', id: 'work', idx: '01', label: 'Work', sub: 'Everything made', tone: 'coral', targetSel: '#artifacts-toggle-btn' },
    { group: 'Workspace', id: 'inspector', idx: '02', label: 'Inspector', sub: 'Diffs & trace', tone: 'teal', targetSel: '#split-toggle-btn' },
    { group: 'Workspace', id: 'preview', idx: '03', label: 'Preview', sub: 'Live preview', tone: 'sky', targetSel: '#build-watch-toggle-btn' },
    { group: 'Workspace', id: 'subagents', idx: '04', label: 'Agents', sub: 'Subagents', tone: 'violet', targetSel: '#subagents-pill-btn' },
    { group: 'Workspace', id: 'jobs', idx: '05', label: 'Tasks', sub: 'Background jobs', tone: 'coral', targetSel: '#jobs-pill-btn' },
    { group: 'Hands-free', id: 'voice', idx: '06', label: 'Voice', sub: 'Ctrl+Shift+V', tone: 'teal', targetSel: '#desktop-mic-btn' },
    { group: 'Hands-free', id: 'sight', idx: '07', label: 'Eye / Hand', sub: 'Ctrl+Shift+E', tone: 'sky', targetSel: '#desktop-sight-btn' },
    { group: 'Safety', id: 'autoexec', idx: '08', label: 'Auto-approve', sub: 'Ask / Auto', tone: 'amber', targetSel: '#auto-exec-btn' },
    { group: 'Safety', id: 'auditseal', idx: '09', label: 'Verify log', sub: 'SHA-256 seal', tone: 'teal', targetSel: '#audit-seal-pill' },
  ];

  const SETTINGS_ICON_SVG = '<svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><circle cx="8" cy="8" r="2.2" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M8 2v1.6M8 12.4V14M2 8h1.6M12.4 8H14M3.8 3.8l1.1 1.1M11.1 11.1l1.1 1.1M12.2 3.8l-1.1 1.1M4.9 11.1l-1.1 1.1" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/></svg>';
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
  let lastSessionsSig = null;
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

  // Render deck items with one heading at the start of each group.
  function groupedKeys(items, renderKey) {
    let last = '';
    return items.map((it) => {
      const head = it.group && it.group !== last ? `<div class="m01-ek-group" role="presentation">${esc(it.group)}</div>` : '';
      last = it.group || last;
      return head + renderKey(it);
    }).join('');
  }

  function shortLabel(str, max = 26) {
    const clean = String(str || '').trim();
    if (!clean) return 'Chats';
    return clean.length > max ? `${clean.slice(0, max - 1)}…` : clean;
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
    if (next) {
      syncAllPills();
      const focusTarget = pillEl.querySelector('.m01-sess-search-input');
      if (focusTarget) setTimeout(() => focusTarget.focus(), 60);
    }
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
    if (opts.wide) classes.push('is-wide');
    wrap.className = classes.join(' ');
    wrap.id = id;
    wrap.innerHTML = `
      <button type="button" class="m01-exp-trigger" aria-expanded="false" aria-haspopup="true">
        <span class="m01-exp-led" aria-hidden="true"></span>
        ${opts.icon ? `<span class="m01-exp-icon" aria-hidden="true">${opts.icon}</span>` : ''}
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

  function mountUnifiedTitlebar() {
    const topbar = document.querySelector('.topbar');
    const topLeft = document.querySelector('.topbar-left');
    const topRight = document.querySelector('.topbar-right');
    if (!topbar || !topLeft || !topRight) return;

    // 1. Compact brand lockup (origami mouse mark + crisp vector wordmark) at the far left of the unified titlebar
    if (!document.getElementById('m01-win-brand') && !topbar.querySelector('.topbar-logo')) {
      const brand = document.createElement('div');
      brand.id = 'm01-win-brand';
      brand.className = 'win-brand';
      brand.title = 'Modesty';
      brand.innerHTML = `
        <span class="win-brand-ico" aria-hidden="true">
          <img class="win-brand-mark brand-mark-dark" src="assets/wordmark-light-on-transparent.png" alt="" draggable="false" />
          <img class="win-brand-mark brand-mark-light" src="assets/wordmark-dark-on-transparent.png" alt="" draggable="false" />
        </span>
        <span class="win-brand-name">Modesty</span>
      `;
      const sep = document.createElement('span');
      sep.className = 'win-sep';
      sep.setAttribute('aria-hidden', 'true');
      topLeft.insertBefore(sep, topLeft.firstChild);
      topLeft.insertBefore(brand, topLeft.firstChild);
    }

    // 2. Flexible draggable titlebar spacer between left pills and right Settings/window buttons
    if (!document.getElementById('m01-win-drag-space')) {
      const spacer = document.createElement('div');
      spacer.id = 'm01-win-drag-space';
      spacer.className = 'win-drag-space';
      topbar.insertBefore(spacer, topRight);
    }

    // 3. Native frameless window controls (- □ ×), drag, double-click maximize, & edge resize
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

      // Drag window from empty topbar space or brand lockup; double-click toggles maximize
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

    // 4. Invisible 5px frameless edge/corner resize handles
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

    const topLeft = document.querySelector('.topbar-left');
    const topRight = document.querySelector('.topbar-right');

    // 1. CHATS / SESSIONS CARTRIDGE (Topbar Left #1)
    if (topLeft && !document.getElementById('m01-desk-sessions-pill')) {
      const sessPill = createPillShell('m01-desk-sessions-pill', 'Chats', 'Ctrl+B', {
        idx: '',
        name: 'Chats',
        wide: true,
      });
      sessPill.setAttribute('data-tone', 'teal');

      const extra = sessPill.querySelector('.m01-exp-extra');
      extra.innerHTML = `
        <div class="m01-sess-toolbar">
          <button type="button" class="m01-sess-cta" data-m01-new-chat="1">
            <span>+ New chat</span>
          </button>
          <input type="text" class="m01-sess-search-input" placeholder="Filter chats…" aria-label="Filter chats" />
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
      grid.classList.add('cols-1', 'm01-sess-grid');
      let suppressSessClick = false;
      grid.addEventListener('pointerdown', (e) => {
        if (e.button !== 0 || e.target.closest('[data-m01-sess-act]')) return;
        const card = e.target.closest('[data-m01-sess-id]');
        if (!card) return;
        const sid = card.dataset.m01SessId;
        const title = card.querySelector('.m01-ek-label')?.textContent?.trim() || 'Chat';
        const startX = e.clientX;
        const startY = e.clientY;
        const onMove = (ev) => {
          if (Math.hypot(ev.clientX - startX, ev.clientY - startY) < 6) return;
          stopWatch();
          suppressSessClick = true;
          closeAllPills();
          window.StudioModules?.SplitChat?.startPointerDrag?.({
            kind: 'session',
            id: sid,
            title,
            clientX: ev.clientX,
            clientY: ev.clientY,
          });
          setTimeout(() => { suppressSessClick = false; }, 120);
        };
        const stopWatch = () => {
          window.removeEventListener('pointermove', onMove, true);
          window.removeEventListener('pointerup', stopWatch, true);
          window.removeEventListener('pointercancel', stopWatch, true);
        };
        window.addEventListener('pointermove', onMove, true);
        window.addEventListener('pointerup', stopWatch, true);
        window.addEventListener('pointercancel', stopWatch, true);
      });
      grid.addEventListener('click', (e) => {
        if (suppressSessClick) {
          suppressSessClick = false;
          return;
        }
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

    // 2. SETTINGS (Topbar Left #2 — Views & Config; themes live inside Settings -> Appearance)
    if (topLeft && !document.getElementById('m01-desk-mode-pill')) {
      const modePill = createPillShell('m01-desk-mode-pill', 'Settings', 'Esc', {
        idx: '',
        name: 'Settings',
        icon: SETTINGS_ICON_SVG,
      });
      const grid = modePill.querySelector('.m01-exp-grid');
      grid.classList.add('cols-2');
      grid.innerHTML = groupedKeys(MODE_ITEMS, (it) => `
        <button type="button" class="m01-exp-key${it.id === 'chat' ? ' is-full-row' : ''}" data-m01-mode="${it.id}" data-tone="${it.tone}" role="menuitem">
          <span class="m01-ek-row">
            <span class="m01-ek-label">${it.label}</span>
            <span class="m01-ek-dot" aria-hidden="true"></span>
          </span>
          <span class="m01-ek-sub">${it.sub}</span>
        </button>
      `);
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

      const foot = modePill.querySelector('.m01-exp-foot');
      if (foot) {
        foot.classList.add('m01-output-foot');
        foot.innerHTML = `
          <div class="m01-output-sec">
            <div class="m01-scope-head">
              <span class="m01-scope-lbl">Output mode</span>
              <span class="m01-scope-val" id="m01-output-mode-val">Standard</span>
            </div>
            <div class="m01-effort-seg m01-output-seg" id="m01-output-mode-seg" role="radiogroup" aria-label="Output mode">
              <button type="button" class="m01-ef-btn" data-m01-output-mode="plain" role="radio" aria-checked="false">Plain</button>
              <button type="button" class="m01-ef-btn is-active" data-m01-output-mode="standard" role="radio" aria-checked="true">Standard</button>
              <button type="button" class="m01-ef-btn" data-m01-output-mode="technical" role="radio" aria-checked="false">Technical</button>
            </div>
            <label class="m01-output-toggle">
              <input type="checkbox" id="m01-plain-reply-style" checked />
              <span>Plain English replies (STE-100)</span>
            </label>
          </div>
        `;
        foot.addEventListener('click', (e) => {
          const btn = e.target.closest('[data-m01-output-mode]');
          if (!btn) return;
          e.stopPropagation();
          window.ModestyOutputMode?.setOutputMode?.(btn.dataset.m01OutputMode);
          scheduleSync();
        });
        foot.querySelector('#m01-plain-reply-style')?.addEventListener('change', (e) => {
          e.stopPropagation();
          window.ModestyOutputMode?.setPlainReplyStyle?.(e.target.checked);
          scheduleSync();
        });
      }

      const sessPill = document.getElementById('m01-desk-sessions-pill');
      if (sessPill && sessPill.nextSibling) {
        topLeft.insertBefore(modePill, sessPill.nextSibling);
      } else {
        topLeft.appendChild(modePill);
      }
    }

    // 3. TOOLS DECK (Topbar Right — Inspector, Preview, Auto-approve, Agents, Tasks, Voice, Sight)
    if (topRight && !document.getElementById('m01-desk-panels-pill')) {
      const panelsPill = createPillShell('m01-desk-panels-pill', 'Tools', 'Workspace', {
        idx: '',
        name: 'Tools',
        alignRight: true,
      });
      panelsPill.setAttribute('data-tone', 'amber');
      const grid = panelsPill.querySelector('.m01-exp-grid');
      grid.classList.add('cols-2');
      grid.innerHTML = groupedKeys(PANEL_ACTIONS, (act) => `
        <button type="button" class="m01-exp-key" data-m01-panel="${act.id}" data-tone="${act.tone}" role="menuitem">
          <span class="m01-ek-row">
            <span class="m01-ek-label">${act.label}</span>
            <span class="m01-ek-dot" aria-hidden="true"></span>
          </span>
          <span class="m01-ek-sub" data-m01-panel-sub="${act.id}">${act.sub}</span>
        </button>
      `);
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

      topRight.appendChild(panelsPill);
    }

    // 4. INSPECTOR SIDECAR CARTRIDGE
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

    // 5. COMPACT COMPOSER MODEL SELECTOR (Clean Grouped Models + Effort Segmented Control)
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
      if (e.key === 'Escape') {
        closeAllPills();
      } else if (isPillTheme() && (e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'b' && !e.shiftKey) {
        e.preventDefault();
        e.stopPropagation();
        togglePill(document.getElementById('m01-desk-sessions-pill'));
      }
    }, true);

    const SUBTREE_SELECTORS = [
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
      '#desktop-mic-btn',
      '#desktop-sight-btn',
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
    bodyObs.observe(document.body, { attributes: true, attributeFilter: ['data-theme', 'data-active-view', 'data-output-mode'] });
    syncSubtreeObserver();

    mountUnifiedTitlebar();
    if (isPillTheme()) syncAllPills();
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
    const activeTitle = isGeneric ? 'Chats' : rawTitle;
    const anyRunning = realNodes.some((n) => n.classList.contains('running'));

    sessPill.setAttribute('data-tone', anyRunning ? 'coral' : 'teal');
    sessPill.classList.toggle('is-running', anyRunning);
    sessPill.querySelector('.m01-exp-name').textContent = shortLabel(activeTitle, 26);
    const badge = sessPill.querySelector('.m01-exp-badge');
    if (badge) {
      badge.classList.add('hidden');
    }

    const grid = sessPill.querySelector('.m01-sess-grid');
    if (!grid) return;
    if (!sessPill.classList.contains('is-expanded') && grid.childElementCount > 0) return;

    const topNodes = realNodes.slice(0, 24);
    const sig = topNodes.map((n) => `${n.dataset.sessionId || ''}:${n.classList.contains('active') ? 1 : 0}:${n.classList.contains('running') ? 1 : 0}:${n.querySelector('.session-title')?.textContent?.trim() || ''}:${n.querySelector('.session-origin')?.textContent?.trim() || ''}`).join('|');
    if (sig === lastSessionsSig) return;
    lastSessionsSig = sig;

    if (topNodes.length === 0) {
      const hasQuery = Boolean(sessPill.querySelector('.m01-sess-search-input')?.value?.trim());
      grid.innerHTML = `<div class="m01-sess-empty">${hasQuery ? 'No matching threads' : 'No threads yet'}</div>`;
      return;
    }

    grid.innerHTML = topNodes.map((node) => {
      const sid = node.dataset.sessionId || '';
      const title = node.querySelector('.session-title')?.textContent?.trim() || 'New chat';
      const origin = node.querySelector('.session-origin')?.textContent?.trim() || '';
      const isAct = node.classList.contains('active');
      const isRun = node.classList.contains('running');
      const subText = isRun ? 'Running' : origin;
      return `
        <div class="m01-exp-key m01-sess-card${isAct ? ' is-active' : ''}${isRun ? ' is-running' : ''}" data-m01-sess-id="${esc(sid)}" role="menuitem" tabindex="0">
          ${isRun ? '<span class="m01-sess-run-dot" aria-hidden="true"></span>' : ''}
          <div class="m01-ek-label">${esc(title)}</div>
          ${subText ? `<div class="m01-ek-sub">${esc(subText)}</div>` : ''}
          <span class="m01-sess-card-acts">
            <button type="button" class="m01-mini-btn" data-m01-sess-act="split" title="Open side-by-side">▥</button>
            <button type="button" class="m01-mini-btn is-danger" data-m01-sess-act="delete" title="Delete thread">×</button>
          </span>
        </div>
      `;
    }).join('');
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
    syncSessionsDeck();
    syncHardwarePill();

    // Sync Settings & Appearance Pill (Topbar Right)
    const modePill = document.getElementById('m01-desk-mode-pill');
    const sessPill = document.getElementById('m01-desk-sessions-pill');
    const curId = getCurrentModeId();
    if (sessPill) {
      sessPill.classList.toggle('is-current-view', curId === 'chat');
    }
    if (modePill) {
      const meta = MODE_ITEMS.find((x) => x.id === curId) || MODE_ITEMS[0];
      modePill.classList.toggle('is-current-view', curId !== 'chat');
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
      const om = window.ModestyOutputMode;
      const curOutMode = om?.getOutputMode?.() || document.body.dataset.outputMode || 'standard';
      const curPlainStyle = om?.getPlainReplyStyle?.() ?? true;
      const outLabels = { plain: 'Plain (STE-100)', standard: 'Standard', technical: 'Technical' };
      const outVal = document.getElementById('m01-output-mode-val');
      if (outVal) outVal.textContent = outLabels[curOutMode] || 'Standard';
      modePill.querySelectorAll('[data-m01-output-mode]').forEach((b) => {
        const active = b.dataset.m01OutputMode === curOutMode;
        b.classList.toggle('is-active', active);
        b.setAttribute('aria-checked', active ? 'true' : 'false');
      });
      const outChk = document.getElementById('m01-plain-reply-style');
      if (outChk) outChk.checked = Boolean(curPlainStyle);
    }

    // Sync Tools Deck (Topbar Left)
    const panelsPill = document.getElementById('m01-desk-panels-pill');
    if (panelsPill) {
      const splitOpen = document.getElementById('split-toggle-btn')?.getAttribute('aria-pressed') === 'true';
      const prevOpen = document.getElementById('build-watch-toggle-btn')?.getAttribute('aria-pressed') === 'true';
      const autoOn = document.getElementById('auto-exec-btn')?.classList.contains('on');
      const autoLbl = document.getElementById('auto-exec-label')?.textContent || 'Confirm';
      const voiceOn = document.getElementById('desktop-mic-btn')?.classList.contains('active')
        || document.getElementById('desktop-mic-btn')?.classList.contains('speaking');
      const sightOn = document.getElementById('desktop-sight-btn')?.classList.contains('active');
      panelsPill.querySelector('[data-m01-panel="inspector"]')?.classList.toggle('is-active', Boolean(splitOpen));
      panelsPill.querySelector('[data-m01-panel="preview"]')?.classList.toggle('is-active', Boolean(prevOpen));
      panelsPill.querySelector('[data-m01-panel="autoexec"]')?.classList.toggle('is-active', Boolean(autoOn));
      panelsPill.querySelector('[data-m01-panel="voice"]')?.classList.toggle('is-active', Boolean(voiceOn));
      panelsPill.querySelector('[data-m01-panel="sight"]')?.classList.toggle('is-active', Boolean(sightOn));
      const autoSub = panelsPill.querySelector('[data-m01-panel-sub="autoexec"]');
      if (autoSub) autoSub.textContent = `Mode: ${autoLbl}`;
      const badge = panelsPill.querySelector('.m01-exp-badge');
      if (badge) {
        badge.classList.add('hidden');
      }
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
