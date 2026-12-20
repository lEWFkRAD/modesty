/* M-01 Exploding-Key Deck Controller (Desktop GUI — Universal across all themes)
 * Familiar harness topbar layout with M-01 machined key aesthetics:
 *   Topbar Left  : [CH · CHATS]     [PN · PANELS]   (threads + live workspace tools)
 *   Topbar Right : [01 · SETTINGS]                  (views & config; themes live in General)
 *   Composer     : [+] left  ·  inline prompt  ·  [compact MODEL] [SEND] right
 *   Inspector    : [01 · SIDECAR]   (5 inspector lenses)
 */
(() => {
  'use strict';

  const MODE_ITEMS = [
    { id: 'chat', idx: '01', label: 'Chat', triggerLabel: 'Settings', sub: 'Main chat', tone: 'coral', clickSel: '.nav-item[data-view="chat"]' },
    { id: 'settings', idx: '02', label: 'General', sub: 'Model & host', tone: 'teal', clickSel: '.subnav-tab[data-subview="settings"]', parentView: 'settings' },
    { id: 'appearance', idx: '03', label: 'Appearance', sub: 'Themes & fx', tone: 'amber', clickSel: '.subnav-tab[data-subview="appearance"]', parentView: 'settings' },
    { id: 'memory', idx: '04', label: 'Memory', sub: 'Memory & notes', tone: 'sky', clickSel: '.subnav-tab[data-subview="memory"]', parentView: 'settings' },
    { id: 'gateways', idx: '05', label: 'Channels', sub: 'Telegram & bots', tone: 'teal', clickSel: '.subnav-tab[data-subview="gateways"]', parentView: 'settings' },
    { id: 'plugins', idx: '06', label: 'Connectors', sub: 'Plugins & keys', tone: 'amber', clickSel: '.subnav-tab[data-subview="plugins"]', parentView: 'settings' },
    { id: 'approvals', idx: '07', label: 'Permissions', sub: 'Approval rules', tone: 'coral', clickSel: '.subnav-tab[data-subview="approvals"]', parentView: 'settings' },
    { id: 'audit', idx: '08', label: 'Activity log', sub: 'Audit history', tone: 'violet', clickSel: '.subnav-tab[data-subview="audit"]', parentView: 'settings' },
    { id: 'rsi', idx: '09', label: 'Telemetry', sub: 'Engine & metrics', tone: 'teal', clickSel: '.subnav-tab[data-subview="rsi"]', parentView: 'settings' },
  ];

  const SIDECAR_ITEMS = [
    { id: 'screen', idx: '01', label: 'Screen / Diff', sub: 'Verified diffs', tone: 'coral' },
    { id: 'build-watch', idx: '02', label: 'Preview', sub: 'Live HTML/build', tone: 'teal' },
    { id: 'steps', idx: '03', label: 'Steps', sub: 'Tool trace', tone: 'sky' },
    { id: 'inside', idx: '04', label: 'Look inside', sub: 'Context & KV', tone: 'amber' },
    { id: 'provenance', idx: '05', label: 'Provenance', sub: 'Source trail', tone: 'violet' },
  ];

  const PANEL_ACTIONS = [
    { id: 'inspector', idx: '01', label: 'Inspector', sub: 'Diffs & trace', tone: 'teal', targetSel: '#split-toggle-btn' },
    { id: 'preview', idx: '02', label: 'Preview', sub: 'Live preview', tone: 'sky', targetSel: '#build-watch-toggle-btn' },
    { id: 'autoexec', idx: '03', label: 'Auto-approve', sub: 'Ask / Auto', tone: 'amber', targetSel: '#auto-exec-btn' },
    { id: 'auditseal', idx: '04', label: 'Verify log', sub: 'SHA-256 seal', tone: 'teal', targetSel: '#audit-seal-pill' },
    { id: 'subagents', idx: '05', label: 'Agents', sub: 'Subagents', tone: 'violet', targetSel: '#subagents-pill-btn' },
    { id: 'jobs', idx: '06', label: 'Tasks', sub: 'Background jobs', tone: 'coral', targetSel: '#jobs-pill-btn' },
    { id: 'voice', idx: '07', label: 'Voice', sub: 'Ctrl+Shift+V', tone: 'teal', targetSel: '#desktop-mic-btn' },
    { id: 'sight', idx: '08', label: 'Eye / Hand', sub: 'Ctrl+Shift+E', tone: 'sky', targetSel: '#desktop-sight-btn' },
  ];

  const SETTINGS_ICON_SVG = '<svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><circle cx="8" cy="8" r="2.2" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M8 2v1.6M8 12.4V14M2 8h1.6M12.4 8H14M3.8 3.8l1.1 1.1M11.1 11.1l1.1 1.1M12.2 3.8l-1.1 1.1M4.9 11.1l-1.1 1.1" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/></svg>';
  const CHEVRON_SVG = '<svg viewBox="0 0 12 12" width="11" height="11" aria-hidden="true"><path d="M3 4.5L6 7.5L9 4.5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>';

  const EFFORT_ITEMS = [
    { id: 'off', label: 'OFF', sub: 'Direct', readout: 'OFF · DIRECT', color: '#7f7c76' },
    { id: 'low', label: 'LOW', sub: '2K', readout: 'LOW · 2K', color: '#3fbdb6' },
    { id: 'medium', label: 'MED', sub: '6K', readout: 'MED · 6K', color: '#59a6ff' },
    { id: 'high', label: 'HIGH', sub: '12K', readout: 'HIGH · 12K', color: '#f2b441' },
    { id: 'max', label: 'MAX', sub: 'Full', readout: 'MAX · OVERDRIVE', color: '#ff5442' },
  ];

  const SCOPE_FIRE_PAL = ['#0c0c0f', '#2b0908', '#5e120d', '#9c2214', '#d9401f', '#ff6556', '#f2b441', '#ffe484', '#ffffff'];

  let mounted = false;
  let syncRaf = 0;
  let scopeState = null;
  let suppressOutsideClose = false;

  function setScopeRunning(active) {
    if (!scopeState) return;
    if (!active) {
      if (scopeState.raf) {
        cancelAnimationFrame(scopeState.raf);
        scopeState.raf = 0;
      }
      return;
    }
    if (window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      drawScopeFrame(scopeState, true);
      return;
    }
    if (!scopeState.raf) {
      const step = () => {
        if (!scopeState || !scopeState.pill.classList.contains('is-expanded')) {
          if (scopeState) scopeState.raf = 0;
          return;
        }
        drawScopeFrame(scopeState, false);
        scopeState.raf = requestAnimationFrame(step);
      };
      scopeState.raf = requestAnimationFrame(step);
    }
  }

  function drawScopeFrame(s, staticSnap) {
    const { canvas, ctx, fire, sparks } = s;
    const w = canvas.width;
    const h = canvas.height;
    const lv = s.lv;
    if (staticSnap) {
      s.t = 42;
      if (lv === 4) {
        for (let iter = 0; iter < 32; iter++) {
          for (let x = 0; x < w; x++) fire[(h - 1) * w + x] = 8;
          for (let y = 0; y < h - 1; y++) {
            for (let x = 0; x < w; x++) {
              const src = fire[(y + 1) * w + x];
              const decay = ((x * 7 + y * 13 + iter) % 3 === 0) ? 0 : 1;
              const drift = ((x + y + iter) % 3) - 1;
              const dstX = Math.max(0, Math.min(w - 1, x + drift));
              fire[y * w + dstX] = Math.max(0, src - decay);
            }
          }
        }
      }
    } else {
      s.t += 1;
    }
    const t = s.t;
    ctx.fillStyle = '#0b0b0e';
    ctx.fillRect(0, 0, w, h);

    if (lv === 4) {
      if (!staticSnap) {
        for (let x = 0; x < w; x++) fire[(h - 1) * w + x] = 8;
        for (let y = 0; y < h - 1; y++) {
          for (let x = 0; x < w; x++) {
            const src = fire[(y + 1) * w + x];
            const decay = Math.floor(Math.random() * 2.3);
            const drift = Math.floor(Math.random() * 3) - 1;
            const dstX = Math.max(0, Math.min(w - 1, x + drift));
            fire[y * w + dstX] = Math.max(0, src - decay);
          }
        }
      }
      for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
          const v = fire[y * w + x];
          if (v > 0) {
            ctx.fillStyle = SCOPE_FIRE_PAL[v];
            ctx.fillRect(x, y, 1, 1);
          }
        }
      }
    } else if (lv === 0) {
      ctx.fillStyle = '#26262a';
      ctx.fillRect(0, Math.floor(h / 2), w, 1);
      const rx = Math.floor((t * 0.5) % w);
      ctx.fillStyle = '#7f7c76';
      ctx.fillRect(rx, Math.floor(h / 2), 4, 1);
    } else if (lv === 1) {
      for (let x = 0; x < w; x++) {
        const y = Math.round(h * 0.52 + Math.sin(x * 0.16 + t * 0.08) * 6);
        ctx.fillStyle = '#3fbdb6';
        ctx.fillRect(x, y, 1, 1);
        if ((x + y) % 2 === 0) {
          ctx.fillStyle = 'rgba(63,189,182,0.22)';
          ctx.fillRect(x, y + 2, 1, h - y);
        }
      }
    } else if (lv === 2) {
      for (let x = 0; x < w; x += 2) {
        const y1 = Math.round(h * 0.5 + Math.sin(x * 0.2 + t * 0.16) * 9);
        const y2 = Math.round(h * 0.5 + Math.cos(x * 0.13 - t * 0.12) * 7);
        ctx.fillStyle = '#3fbdb6';
        ctx.fillRect(x, y2, 1, 1);
        ctx.fillStyle = '#59a6ff';
        ctx.fillRect(x, y1, 2, 1);
      }
    } else {
      let prevY = Math.floor(h / 2);
      for (let x = 0; x < w; x += 2) {
        const noise = staticSnap ? Math.sin(x * 1.9) * 3.5 : (Math.random() - 0.5) * 7;
        const jitter = Math.sin(x * 0.4 + t * 0.35) * 10 + noise;
        const y = Math.max(2, Math.min(h - 3, Math.round(h / 2 + jitter)));
        const minY = Math.min(prevY, y);
        const maxY = Math.max(prevY, y);
        ctx.fillStyle = '#f2b441';
        ctx.fillRect(x, minY, 1, maxY - minY + 1);
        ctx.fillStyle = '#ff6556';
        ctx.fillRect(x + 1, y, 1, 1);
        prevY = y;
      }
      if (!staticSnap && t % 2 === 0) {
        sparks.push({ x: Math.random() * w, y: h / 2, vx: (Math.random() - 0.5) * 1.4, vy: -0.6 - Math.random(), life: 14 });
      }
      for (let i = sparks.length - 1; i >= 0; i--) {
        const p = sparks[i];
        p.x += p.vx;
        p.y += p.vy;
        p.life -= 1;
        if (p.life <= 0) {
          sparks.splice(i, 1);
          continue;
        }
        ctx.fillStyle = p.life > 8 ? '#fff7d6' : '#ff6556';
        ctx.fillRect(Math.round(p.x), Math.round(p.y), 1, 1);
      }
    }
  }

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
        if (p.id === 'm01-desk-hw-pill') setScopeRunning(false);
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
    if (pillEl.id === 'm01-desk-hw-pill') setScopeRunning(next);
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
      const items = Array.from(deck.querySelectorAll('.m01-exp-key:not([disabled]), .m01-th-btn:not([disabled])'));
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
            <span>+ NEW CHAT</span>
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

    // 2. TOOLS DECK (Topbar Left #2 — Inspector, Preview, Auto-approve, Agents, Tasks, Voice, Sight)
    if (topLeft && !document.getElementById('m01-desk-panels-pill')) {
      const panelsPill = createPillShell('m01-desk-panels-pill', 'Tools', 'Workspace', {
        idx: '',
        name: 'Tools',
      });
      panelsPill.setAttribute('data-tone', 'amber');
      const grid = panelsPill.querySelector('.m01-exp-grid');
      grid.classList.add('cols-2');
      grid.innerHTML = PANEL_ACTIONS.map((act, i) => {
        const col = i % 2;
        const row = Math.floor(i / 2);
        const fx = -45 - col * 60;
        const fy = -38 - row * 42;
        return `
        <button type="button" class="m01-exp-key" style="--k-i:${i};--k-fx:${fx}px;--k-fy:${fy}px;--k-r:0deg" data-m01-panel="${act.id}" data-tone="${act.tone}">
          <span class="m01-ek-top">
            <span class="m01-ek-idx">${act.idx}</span>
            <span class="m01-ek-led is-${act.tone}" aria-hidden="true"></span>
          </span>
          <span class="m01-ek-label">${act.label}</span>
          <span class="m01-ek-sub" data-m01-panel-sub="${act.id}">${act.sub}</span>
        </button>
      `;
      }).join('');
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

      const sessPill = document.getElementById('m01-desk-sessions-pill');
      if (sessPill && sessPill.nextSibling) {
        topLeft.insertBefore(panelsPill, sessPill.nextSibling);
      } else {
        topLeft.appendChild(panelsPill);
      }
    }

    // 3. SETTINGS (Topbar Right — Views & Config; themes live inside Settings -> General)
    if (topRight && !document.getElementById('m01-desk-mode-pill')) {
      const modePill = createPillShell('m01-desk-mode-pill', 'Settings', 'Esc', {
        idx: '',
        name: 'Settings',
        icon: SETTINGS_ICON_SVG,
        alignRight: true,
      });
      const grid = modePill.querySelector('.m01-exp-grid');
      grid.classList.add('cols-3');
      grid.innerHTML = MODE_ITEMS.map((it, i) => {
        const col = i % 3;
        const row = Math.floor(i / 3);
        const fx = (2 - col) * 62 + 28;
        const fy = -40 - row * 42;
        const rot = (col - 1) * -2.5;
        return `
        <button type="button" class="m01-exp-key" style="--k-i:${i};--k-fx:${fx}px;--k-fy:${fy}px;--k-r:${rot}deg" data-m01-mode="${it.id}" data-tone="${it.tone}">
          <span class="m01-ek-top">
            <span class="m01-ek-idx">${it.idx}</span>
            <span class="m01-ek-led is-${it.tone}" aria-hidden="true"></span>
          </span>
          <span class="m01-ek-label">${it.label}</span>
          <span class="m01-ek-sub">${it.sub}</span>
        </button>
      `;
      }).join('');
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

      topRight.appendChild(modePill);
    }

    // 4. INSPECTOR SIDECAR CARTRIDGE
    const splitTabs = document.getElementById('split-tabs');
    if (splitTabs && !document.getElementById('m01-desk-sidecar-pill')) {
      const scPill = createPillShell('m01-desk-sidecar-pill', 'Inspector', '5 views', {
        idx: '',
        name: 'Screen / Diff',
      });
      const grid = scPill.querySelector('.m01-exp-grid');
      grid.classList.add('cols-2');
      grid.innerHTML = SIDECAR_ITEMS.map((it, i) => {
        const col = i % 2;
        const row = Math.floor(i / 2);
        const fx = col === 0 ? -40 : -95;
        const fy = -36 - row * 40;
        return `
        <button type="button" class="m01-exp-key" style="--k-i:${i};--k-fx:${fx}px;--k-fy:${fy}px;--k-r:0deg" data-m01-sidecar="${it.id}" data-tone="${it.tone}">
          <span class="m01-ek-top">
            <span class="m01-ek-idx">${it.idx}</span>
            <span class="m01-ek-led is-${it.tone}" aria-hidden="true"></span>
          </span>
          <span class="m01-ek-label">${it.label}</span>
          <span class="m01-ek-sub">${it.sub}</span>
        </button>
      `;
      }).join('');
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

    // 5. COMPACT COMPOSER MODEL SELECTOR (Dual-Column C2: Grouped Models + Pixel Scope Fader)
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
        <div class="m01-hw-dual">
          <div class="m01-hw-col m01-hw-models-col" id="m01-hw-models-list" role="group" aria-label="Models"></div>
          <div class="m01-hw-col m01-hw-scope-col">
            <div class="m01-scope-head">
              <span class="m01-scope-lbl">THINKING</span>
              <span class="m01-scope-val" id="m01-scope-val">HIGH · 12K</span>
            </div>
            <div class="m01-scope-vis">
              <div class="m01-oled-frame">
                <canvas class="m01-scope-canvas" id="m01-scope-canvas" width="72" height="36"></canvas>
              </div>
              <div class="m01-scope-ladder" id="m01-scope-ladder" aria-hidden="true">
                <div class="m01-scope-rung"></div>
                <div class="m01-scope-rung"></div>
                <div class="m01-scope-rung"></div>
                <div class="m01-scope-rung"></div>
                <div class="m01-scope-rung"></div>
              </div>
            </div>
            <div class="m01-fader-wrap">
              <div class="m01-fader-track" id="m01-fader-track" role="slider" aria-label="Thinking effort" aria-valuemin="0" aria-valuemax="4" aria-valuenow="3" tabindex="0">
                <div class="m01-fader-rail"><div class="m01-fader-fill" id="m01-fader-fill"></div></div>
                <div class="m01-fader-detents" aria-hidden="true"><i></i><i></i><i></i><i></i><i></i></div>
                <div class="m01-fader-thumb" id="m01-fader-thumb"></div>
              </div>
              <div class="m01-fader-ticks" role="group" aria-label="Thinking effort presets">
                ${EFFORT_ITEMS.map((ef, i) => `
                  <button type="button" class="m01-fader-tick" data-m01-effort="${ef.id}" data-step="${i}">${ef.label}</button>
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
        </div>
      `;

      const canvas = deck.querySelector('#m01-scope-canvas');
      if (canvas && canvas.getContext) {
        scopeState = {
          pill: hwPill,
          canvas,
          ctx: canvas.getContext('2d'),
          lv: 3,
          t: 0,
          raf: 0,
          fire: new Uint8Array(canvas.width * canvas.height),
          sparks: [],
        };
      }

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

      const faderTrack = deck.querySelector('#m01-fader-track');
      const pickFromX = (clientX) => {
        const rect = faderTrack.getBoundingClientRect();
        if (!rect.width) return;
        const ratio = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
        applyEffortStep(ratio * (EFFORT_ITEMS.length - 1));
      };
      faderTrack.addEventListener('pointerdown', (e) => {
        e.stopPropagation();
        if (faderTrack.setPointerCapture) faderTrack.setPointerCapture(e.pointerId);
        pickFromX(e.clientX);
        const onMove = (ev) => pickFromX(ev.clientX);
        const onUp = () => {
          faderTrack.removeEventListener('pointermove', onMove);
          faderTrack.removeEventListener('pointerup', onUp);
        };
        faderTrack.addEventListener('pointermove', onMove);
        faderTrack.addEventListener('pointerup', onUp);
      });
      faderTrack.addEventListener('keydown', (e) => {
        if (!scopeState) return;
        if (e.key === 'ArrowRight' || e.key === 'ArrowUp') {
          e.preventDefault();
          applyEffortStep(scopeState.lv + 1);
        } else if (e.key === 'ArrowLeft' || e.key === 'ArrowDown') {
          e.preventDefault();
          applyEffortStep(scopeState.lv - 1);
        }
      });

      deck.querySelector('.m01-fader-ticks').addEventListener('click', (e) => {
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
      '#desktop-mic-btn',
      '#desktop-sight-btn',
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
        <div class="m01-exp-key m01-sess-card${isAct ? ' is-active' : ''}${isRun ? ' is-running' : ''}" style="--k-i:${Math.min(i, 12)};--k-dir:${i % 2 === 0 ? -1 : 1}" data-m01-sess-id="${esc(sid)}" data-tone="${tone}" role="menuitem" tabindex="0">
          <span class="m01-sess-idx-group">
            <span class="m01-ek-idx">${idx}${isRun ? ' · LIVE' : ''}</span>
            <span class="m01-ek-led is-${tone}" aria-hidden="true"></span>
          </span>
          <div class="m01-ek-label">${esc(title)}</div>
          <div class="m01-ek-sub">${esc(origin || (isAct ? 'Active thread' : 'Click to open'))}</div>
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
    const pct = (lv / (EFFORT_ITEMS.length - 1)) * 100;
    if (scopeState) {
      scopeState.lv = lv;
      if (hwPill.classList.contains('is-expanded') && window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
        drawScopeFrame(scopeState, true);
      }
    }
    const valEl = document.getElementById('m01-scope-val');
    const fillEl = document.getElementById('m01-fader-fill');
    const thumbEl = document.getElementById('m01-fader-thumb');
    const trackEl = document.getElementById('m01-fader-track');
    const ladderEl = document.getElementById('m01-scope-ladder');
    if (valEl) {
      valEl.textContent = meta.readout;
      valEl.style.color = meta.color;
    }
    if (fillEl) {
      fillEl.style.width = `${pct}%`;
      fillEl.style.background = meta.color;
    }
    if (thumbEl) {
      thumbEl.style.left = `${pct}%`;
      thumbEl.style.borderColor = meta.color;
    }
    if (trackEl) {
      trackEl.setAttribute('aria-valuenow', String(lv));
      trackEl.setAttribute('aria-valuetext', meta.readout);
    }
    if (ladderEl) {
      Array.from(ladderEl.children).forEach((rung, i) => {
        const lit = lv > 0 && i <= lv;
        const c = EFFORT_ITEMS[Math.min(4, i + 1)].color;
        rung.style.background = lit ? c : '';
        rung.style.boxShadow = lit ? `0 0 8px ${c}` : '';
      });
    }
    hwPill.querySelectorAll('[data-m01-effort]').forEach((b, i) => {
      b.classList.toggle('is-active', i === lv);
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
    if (sel && modelsList) {
      const opts = Array.from(sel.options || []).slice(0, 12);
      const curVal = sel.value;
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
          const tone = active ? 'teal' : (gLabel === 'Local GPU' ? 'coral' : gLabel === 'Google Gemini' ? 'amber' : 'sky');
          return `
            <button type="button" class="m01-hw-mrow${active ? ' is-active' : ''}" data-m01-model-val="${esc(opt.value)}" data-tone="${tone}">
              <span class="m01-ek-led is-${tone}" aria-hidden="true"></span>
              <span class="m01-hw-mname">${esc(shortModel(cleanName, 24))}</span>
            </button>
          `;
        }).join('');
        return `<div class="m01-hw-mgrp">${esc(gLabel.toUpperCase())}</div>${rows}`;
      }).join('');
    }
  }

  function syncAllPills() {
    syncSessionsDeck();
    syncHardwarePill();

    // Sync Settings & Appearance Pill (Topbar Right)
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
