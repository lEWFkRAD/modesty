/* Modesty Sessions Watch & General Orders Panel (Zero-Build, XSS-Safe)
 * - Lives directly inside the Sessions sidebar (.sessions-wrap): Threads | Watch + Orders
 * - Surfaces Executive Brief, Watchstander posture & Run Tick, Standing Goal idle-watch toggle,
 *   scoped Open Loops (create / resolve / dismiss / jump to thread), Standing Orders summary,
 *   and auto-muted sentinel rule unmute controls
 * - Human-authenticated General Orders editor modal (ORDERS.md & standing-orders.toml)
 *   registered with ModalManager (aria-modal, focus trap, Esc close)
 */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  function createSessionsWatch() {
    let host = null;
    const state = {
      tab: 'threads', // 'threads' | 'watch'
      desk: null,
      orders: null,
      ordersOpen: false,
      addLoopOpen: false,
      loading: false,
      tickBusy: false,
      goalBusy: false,
      pollTimer: null,
      pollFails: 0,
      refreshInFlight: false,
    };

    let backdrop = null;
    let tabThreadsBtn = null;
    let tabWatchBtn = null;
    let badgeEl = null;
    let ordersBtn = null;
    let sessionsEl = null;
    let watchPaneEl = null;

    const esc = (s) => (host ? host.escHtml(String(s ?? '')) : String(s ?? ''));
    const escA = (s) => (host ? host.escAttr(String(s ?? '')) : String(s ?? ''));

    function activeScopeName() {
      return host?.getActiveScope?.()?.name || 'code';
    }

    function ensureSidebarVisible() {
      const sb = document.getElementById('sidebar');
      const toggle = document.getElementById('sidebar-toggle');
      if (sb && sb.classList.contains('collapsed')) {
        sb.classList.remove('collapsed');
        if (toggle) toggle.setAttribute('aria-pressed', 'false');
        try { localStorage.setItem('modesty_sidebar_collapsed', '0'); } catch {}
      }
    }

    function computeAttentionCount() {
      const loops = Array.isArray(state.desk?.open_loops)
        ? state.desk.open_loops.filter((l) => l && l.status === 'open').length
        : 0;
      const pendingProposals = Array.isArray(state.desk?.proposals)
        ? state.desk.proposals.filter((p) => !p.status || p.status.toLowerCase() === 'pending').length
        : 0;
      const failClosed = state.desk?.watch_telemetry?.orders_load_error ? 1 : 0;
      return loops + pendingProposals + failClosed;
    }

    function updateBadge() {
      if (!badgeEl) return;
      const count = computeAttentionCount();
      const hasFail = Boolean(state.desk?.watch_telemetry?.orders_load_error);
      const hasHigh = Array.isArray(state.desk?.open_loops)
        && state.desk.open_loops.some((l) => l && l.status === 'open' && l.priority === 'high');
      badgeEl.classList.toggle('hidden', count === 0);
      badgeEl.classList.toggle('warn', hasFail || hasHigh);
      badgeEl.textContent = count > 99 ? '99+' : String(count);
    }

    function setTab(nextTab) {
      const normalized = nextTab === 'watch' ? 'watch' : 'threads';
      state.tab = normalized;
      const isWatch = normalized === 'watch';
      if (tabThreadsBtn) {
        tabThreadsBtn.classList.toggle('active', !isWatch);
        tabThreadsBtn.setAttribute('aria-selected', isWatch ? 'false' : 'true');
      }
      if (tabWatchBtn) {
        tabWatchBtn.classList.toggle('active', isWatch);
        tabWatchBtn.setAttribute('aria-selected', isWatch ? 'true' : 'false');
      }
      if (sessionsEl) sessionsEl.classList.toggle('hidden', isWatch);
      if (watchPaneEl) watchPaneEl.classList.toggle('hidden', !isWatch);
      if (isWatch) {
        renderWatchPane();
        refresh(true);
      }
    }

    function openWatch() {
      ensureSidebarVisible();
      setTab('watch');
    }

    function schedulePoll() {
      if (state.pollTimer) clearTimeout(state.pollTimer);
      if (document.hidden) return;
      const baseMs = state.tab === 'watch' ? 15000 : 35000;
      const delay = state.pollFails > 0
        ? Math.min(120000, baseMs * Math.pow(2, Math.min(state.pollFails, 4)))
        : baseMs;
      state.pollTimer = setTimeout(() => {
        if (document.hidden) return;
        refresh(false);
      }, delay);
    }

    async function refresh(force = false) {
      if (state.refreshInFlight && !force) return false;
      state.refreshInFlight = true;
      if (force && !state.desk && state.tab === 'watch') {
        state.loading = true;
        renderWatchPane();
      }
      let ok = false;
      try {
        const [deskRes, ordersRes] = await Promise.all([
          host.apiFetch('/api/morning-desk'),
          host.apiFetch('/api/orders'),
        ]);
        if (deskRes.ok) {
          state.desk = await deskRes.json().catch(() => state.desk);
          ok = true;
        }
        if (ordersRes.ok) {
          state.orders = await ordersRes.json().catch(() => state.orders);
        }
        state.pollFails = ok ? 0 : state.pollFails + 1;
      } catch {
        state.pollFails += 1;
      } finally {
        state.loading = false;
        state.refreshInFlight = false;
        updateBadge();
        if (state.tab === 'watch') renderWatchPane();
        schedulePoll();
      }
      return ok;
    }

    async function runTickNow() {
      if (state.tickBusy) return;
      state.tickBusy = true;
      if (state.tab === 'watch') renderWatchPane();
      try {
        const r = await host.apiFetch('/api/watch/tick', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ dry_run: false }),
        });
        const d = await r.json().catch(() => ({}));
        if (!r.ok || d.ok === false) {
          host.showToast(d.error || `Watch tick failed (HTTP ${r.status})`, 'warn');
        } else {
          const rep = d.report || {};
          const outcome = rep.outcome || 'done';
          const detail = rep.detail ? ` — ${rep.detail}` : '';
          host.showToast(`Watchstander: ${outcome}${detail}`, 'info');
        }
      } catch (err) {
        host.showToast(`Watch tick failed: ${err.message}`, 'warn');
      } finally {
        state.tickBusy = false;
        await refresh(true);
      }
    }

    async function toggleGoalWatch(enable) {
      if (state.goalBusy) return;
      state.goalBusy = true;
      renderWatchPane();
      try {
        const r = await host.apiFetch('/api/goal', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ action: enable ? 'watch_on' : 'watch_off' }),
        });
        if (!r.ok) {
          host.showToast(`Could not update Goal watch (HTTP ${r.status})`, 'warn');
        } else {
          host.showToast(enable ? 'Goal idle watch enabled.' : 'Goal idle watch paused.', 'info');
        }
      } catch (err) {
        host.showToast(`Goal update failed: ${err.message}`, 'warn');
      } finally {
        state.goalBusy = false;
        await refresh(true);
      }
    }

    async function createLoop(title, priority, kind) {
      const clean = String(title || '').trim();
      if (!clean) return;
      try {
        const r = await host.apiFetch('/api/loops', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            scope: activeScopeName(),
            session_id: host.getSessionId?.() || null,
            kind: kind || 'follow_up',
            title: clean,
            priority: priority || 'normal',
          }),
        });
        const d = await r.json().catch(() => ({}));
        if (!r.ok || d.ok === false) {
          host.showToast(d.error || `Could not save loop (HTTP ${r.status})`, 'warn');
          return;
        }
        state.addLoopOpen = false;
        host.showToast('Open loop tracked.', 'info');
        await refresh(true);
      } catch (err) {
        host.showToast(`Could not save loop: ${err.message}`, 'warn');
      }
    }

    async function updateLoopStatus(id, action) {
      if (!id) return;
      try {
        const r = await host.apiFetch(`/api/loops/${encodeURIComponent(id)}/${action}`, {
          method: 'POST',
        });
        if (!r.ok) {
          host.showToast(`Loop ${action} failed (HTTP ${r.status})`, 'warn');
          return;
        }
        host.showToast(action === 'resolve' ? 'Loop resolved.' : 'Loop dismissed.', 'info');
        await refresh(true);
      } catch (err) {
        host.showToast(`Loop update failed: ${err.message}`, 'warn');
      }
    }

    async function unmuteRule(ruleKey) {
      if (!ruleKey) return;
      try {
        const r = await host.apiFetch(`/api/sentinels/rules/${encodeURIComponent(ruleKey)}/unmute`, {
          method: 'POST',
        });
        if (!r.ok) {
          host.showToast(`Unmute failed (HTTP ${r.status})`, 'warn');
          return;
        }
        host.showToast(`Unmuted rule ${ruleKey}.`, 'info');
        await refresh(true);
      } catch (err) {
        host.showToast(`Unmute failed: ${err.message}`, 'warn');
      }
    }

    function renderWatchPane() {
      if (!watchPaneEl) return;
      if (state.loading && !state.desk) {
        watchPaneEl.innerHTML = `<div class="sw-empty">Loading Watchstander…</div>`;
        return;
      }

      const desk = state.desk || {};
      const brief = desk.executive_brief || null;
      const wt = desk.watch_telemetry || null;
      const goal = desk.active_goal || null;
      const loops = Array.isArray(desk.open_loops)
        ? desk.open_loops.filter((l) => l && l.status === 'open')
        : [];
      const demoted = Array.isArray(desk.demoted_rules) ? desk.demoted_rules : [];
      const proposals = Array.isArray(desk.proposals)
        ? desk.proposals.filter((p) => !p.status || p.status.toLowerCase() === 'pending')
        : [];
      const ordersList = Array.isArray(state.orders?.orders) ? state.orders.orders : [];
      const pendingApprovals = Number(desk.pending_approvals_count || 0);

      const parts = [];

      // 1. Executive Brief & Watchstander Posture Card
      const failErr = wt?.orders_load_error || state.orders?.load_error || '';
      const outcome = wt?.last_tick_outcome || 'idle';
      const used = wt?.bg_loop_passes_used ?? 0;
      const cap = wt?.bg_loop_passes_cap ?? 0;
      const activeOrders = wt?.active_orders_count ?? ordersList.filter((o) => o.enabled).length;
      const quietActive = Boolean(wt?.quiet_hours_active);

      parts.push(`
        <section class="sw-card">
          <div class="sw-card-head">
            <span class="sw-card-title">Watchstander</span>
            <span class="sw-pill ${failErr ? 'bad' : quietActive ? 'muted' : 'ok'}">${
              failErr ? 'Fail-closed' : quietActive ? 'Quiet hours' : esc(outcome)
            }</span>
          </div>
          ${failErr ? `<div class="sw-alert">${esc(failErr)}</div>` : ''}
          ${brief?.headline ? `<div class="sw-brief-head">${esc(brief.headline)}</div>` : ''}
          ${
            Array.isArray(brief?.bullets) && brief.bullets.length
              ? `<ul class="sw-brief-list">${brief.bullets
                  .slice(0, 3)
                  .map((b) => `<li>${esc(b)}</li>`)
                  .join('')}</ul>`
              : ''
          }
          <div class="sw-meta-line">
            <span>BG ${esc(used)}/${esc(cap)}</span>
            <span>·</span>
            <span>${esc(activeOrders)} order${activeOrders === 1 ? '' : 's'}</span>
            ${pendingApprovals > 0 ? `<span>·</span><button type="button" class="sw-link-btn" data-sw-act="approvals">${esc(pendingApprovals)} approval${pendingApprovals === 1 ? '' : 's'}</button>` : ''}
          </div>
          <div class="sw-btn-row">
            <button type="button" class="sw-btn primary" data-sw-act="tick" ${state.tickBusy ? 'disabled' : ''}>${state.tickBusy ? 'Running…' : 'Run Tick'}</button>
            <button type="button" class="sw-btn" data-sw-act="orders">Orders</button>
            <button type="button" class="sw-btn" data-sw-act="refresh" title="Refresh Watchstander">↻</button>
          </div>
        </section>
      `);

      // 2. Standing Goal + Idle Watch Toggle
      if (goal && goal.status === 'active') {
        const watchOn = Boolean(goal.watch_enabled);
        parts.push(`
          <section class="sw-card">
            <div class="sw-card-head">
              <span class="sw-card-title">Standing Goal</span>
              <button type="button" class="sw-toggle-pill ${watchOn ? 'on' : ''}" data-sw-act="goal-watch" data-next="${watchOn ? '0' : '1'}" ${state.goalBusy ? 'disabled' : ''} title="Allow Watchstander to advance this goal during idle windows">
                Idle Watch: ${watchOn ? 'On' : 'Off'}
              </button>
            </div>
            <div class="sw-goal-text">${esc(goal.text)}</div>
          </section>
        `);
      }

      // 3. Open Loops
      parts.push(`
        <section class="sw-card">
          <div class="sw-card-head">
            <span class="sw-card-title">Open Loops <span class="sw-count">${loops.length}</span></span>
            <button type="button" class="sw-btn sm" data-sw-act="toggle-add-loop">${state.addLoopOpen ? 'Close' : '+ Loop'}</button>
          </div>
          ${
            state.addLoopOpen
              ? `<form class="sw-loop-form" id="sw-loop-form">
                  <input type="text" class="sw-input" id="sw-loop-title" placeholder="Follow up on…" maxlength="180" required />
                  <div class="sw-loop-form-row">
                    <select class="sw-select" id="sw-loop-priority" aria-label="Loop priority">
                      <option value="normal">Normal</option>
                      <option value="high">High</option>
                      <option value="low">Low</option>
                    </select>
                    <select class="sw-select" id="sw-loop-kind" aria-label="Loop kind">
                      <option value="follow_up">Follow-up</option>
                      <option value="commitment">Commitment</option>
                      <option value="blocker">Blocker</option>
                    </select>
                    <button type="submit" class="sw-btn primary sm">Add</button>
                  </div>
                </form>`
              : ''
          }
          ${
            loops.length
              ? `<div class="sw-loop-list">${loops
                  .slice(0, 12)
                  .map((l) => {
                    const prio = String(l.priority || 'normal').toLowerCase();
                    const due = l.due_at ? ` · ${String(l.due_at).slice(0, 10)}` : '';
                    const sidAttr = l.session_id ? ` data-sw-session="${escA(l.session_id)}"` : '';
                    return `
                      <div class="sw-loop-item">
                        <span class="sw-prio-dot ${escA(prio)}" title="Priority: ${escA(prio)}"></span>
                        <div class="sw-loop-copy">
                          <button type="button" class="sw-loop-title${l.session_id ? ' clickable' : ''}"${sidAttr} title="${escA(l.title)}">${esc(l.title)}</button>
                          <div class="sw-loop-sub">${esc(l.scope || 'default')} · ${esc(l.kind || 'loop')}${esc(due)}</div>
                        </div>
                        <div class="sw-loop-acts">
                          <button type="button" class="sw-ico-btn ok" data-sw-loop-act="resolve" data-sw-loop-id="${escA(l.id)}" title="Mark resolved" aria-label="Resolve loop">✓</button>
                          <button type="button" class="sw-ico-btn" data-sw-loop-act="dismiss" data-sw-loop-id="${escA(l.id)}" title="Dismiss loop" aria-label="Dismiss loop">×</button>
                        </div>
                      </div>
                    `;
                  })
                  .join('')}</div>`
              : `<div class="sw-muted-note">No open loops. Modesty tracks follow-ups, stalled plans, and commitments here.</div>`
          }
        </section>
      `);

      // 4. Staged Watch Proposals / Findings (if any)
      if (proposals.length > 0) {
        parts.push(`
          <section class="sw-card">
            <div class="sw-card-head">
              <span class="sw-card-title">Staged Findings <span class="sw-count">${proposals.length}</span></span>
            </div>
            <div class="sw-order-list">
              ${proposals
                .slice(0, 5)
                .map((p) => `
                  <div class="sw-order-row">
                    <div class="sw-order-main">
                      <div class="sw-order-name">${esc(p.title || p.id)}</div>
                      <div class="sw-order-sub">${esc(p.summary || p.layer || 'staged')}</div>
                    </div>
                  </div>
                `)
                .join('')}
            </div>
          </section>
        `);
      }

      // 5. Standing Orders & Auto-Muted Rules
      parts.push(`
        <section class="sw-card">
          <div class="sw-card-head">
            <span class="sw-card-title">Standing Orders</span>
            <button type="button" class="sw-btn sm" data-sw-act="orders">Edit</button>
          </div>
          ${
            ordersList.length
              ? `<div class="sw-order-list">${ordersList
                  .slice(0, 8)
                  .map((o) => `
                    <div class="sw-order-row ${o.enabled ? '' : 'dim'}">
                      <div class="sw-order-main">
                        <div class="sw-order-name">${esc(o.title || o.id)}</div>
                        <div class="sw-order-sub">${esc(o.trigger)} · ${esc(o.delivery || 'morning_desk')}${o.firm_locked ? ' · firm' : ''}</div>
                      </div>
                      <span class="sw-tier-chip">T${esc(o.max_tier)}</span>
                    </div>
                  `)
                  .join('')}</div>`
              : `<div class="sw-muted-note">No standing orders configured yet. Click <strong>Orders</strong> to initialize starter rules.</div>`
          }
          ${
            demoted.length
              ? `<div class="sw-muted-rules">
                  <div class="sw-sub-head">Auto-muted rules (${demoted.length})</div>
                  ${demoted
                    .map((r) => `
                      <div class="sw-muted-rule-row">
                        <span class="sw-muted-rule-key" title="${escA(r.rule_key)}">${esc(r.rule_key)}</span>
                        <button type="button" class="sw-btn sm" data-sw-unmute="${escA(r.rule_key)}">Unmute</button>
                      </div>
                    `)
                    .join('')}
                </div>`
              : ''
          }
        </section>
      `);

      watchPaneEl.innerHTML = parts.join('');
    }

    // ---- Human-Authenticated General Orders Editor Modal ----
    function ensureOrdersModal() {
      if (backdrop) return backdrop;
      backdrop = document.createElement('div');
      backdrop.className = 'nocturne-modal-backdrop hidden';
      backdrop.id = 'sessions-orders-backdrop';
      backdrop.innerHTML = `
        <div class="nocturne-modal wide sw-orders-modal" role="dialog" aria-modal="true" aria-label="General Orders">
          <div class="nocturne-modal-head">
            <div>
              <h3>General Orders &amp; Watchstander Rules</h3>
              <div class="nocturne-modal-sub">Human-authenticated only — Modesty cannot modify its own General Orders. Every save is hash-chained to <code>audit.db</code>.</div>
            </div>
            <button type="button" class="icon-btn" id="sw-orders-close" aria-label="Close">×</button>
          </div>
          <div class="sw-orders-body">
            <div class="sw-orders-banner info hidden" id="sw-orders-firm-banner"></div>
            <div class="sw-orders-banner error hidden" id="sw-orders-err-banner" role="alert"></div>
            <div class="sw-orders-grid">
              <label class="sw-orders-field">
                <span class="sw-orders-lbl">Standing Principles (<code>ORDERS.md</code>)</span>
                <textarea id="sw-orders-md" class="settings-textarea sw-orders-ta" rows="12" placeholder="# General Orders&#10;1. Verify before reporting done..."></textarea>
              </label>
              <label class="sw-orders-field">
                <span class="sw-orders-lbl">Watchstander Schedule &amp; Bounds (<code>standing-orders.toml</code>)</span>
                <textarea id="sw-orders-toml" class="settings-textarea sw-orders-ta mono" rows="12" placeholder="[defaults]&#10;quiet_hours = &quot;22:00-07:00&quot;&#10;allow_tier2 = false"></textarea>
              </label>
            </div>
          </div>
          <div class="sw-orders-foot">
            <div class="sw-orders-foot-left">
              <button type="button" class="btn-ghost btn-xs" id="sw-orders-init">Init Starter Orders</button>
              <button type="button" class="btn-ghost btn-xs" id="sw-orders-reload">Reload</button>
              <span class="inline-msg" id="sw-orders-msg"></span>
            </div>
            <div class="sw-orders-foot-right">
              <button type="button" class="btn-ghost btn-xs" id="sw-orders-cancel">Cancel</button>
              <button type="button" class="btn-primary btn-xs" id="sw-orders-save">Save Orders</button>
            </div>
          </div>
        </div>
      `;
      document.body.appendChild(backdrop);

      backdrop.addEventListener('click', (e) => {
        if (e.target === backdrop) closeOrdersModal();
      });
      backdrop.querySelector('#sw-orders-close')?.addEventListener('click', closeOrdersModal);
      backdrop.querySelector('#sw-orders-cancel')?.addEventListener('click', closeOrdersModal);
      backdrop.querySelector('#sw-orders-reload')?.addEventListener('click', loadOrdersIntoModal);
      backdrop.querySelector('#sw-orders-init')?.addEventListener('click', initStarterOrders);
      backdrop.querySelector('#sw-orders-save')?.addEventListener('click', saveOrdersFromModal);
      return backdrop;
    }

    function populateOrdersModal(data) {
      if (!backdrop || !data) return;
      const mdEl = backdrop.querySelector('#sw-orders-md');
      const tomlEl = backdrop.querySelector('#sw-orders-toml');
      const firmEl = backdrop.querySelector('#sw-orders-firm-banner');
      const errEl = backdrop.querySelector('#sw-orders-err-banner');
      if (mdEl) mdEl.value = data.orders_md || '';
      if (tomlEl) tomlEl.value = data.standing_orders_toml || '';
      if (firmEl) {
        if (data.firm_orders_active || (data.firm_orders_md && data.firm_orders_md.trim())) {
          firmEl.classList.remove('hidden');
          firmEl.textContent = 'Firm General Orders (orders.firm.md / orders.firm.toml) are active and locked underneath local edits.';
        } else {
          firmEl.classList.add('hidden');
          firmEl.textContent = '';
        }
      }
      if (errEl) {
        if (data.load_error) {
          errEl.classList.remove('hidden');
          errEl.textContent = `Fail-closed TOML error: ${data.load_error}`;
        } else {
          errEl.classList.add('hidden');
          errEl.textContent = '';
        }
      }
    }

    async function loadOrdersIntoModal() {
      const msgEl = backdrop?.querySelector('#sw-orders-msg');
      if (msgEl) msgEl.textContent = 'Loading…';
      try {
        const r = await host.apiFetch('/api/orders');
        const d = await r.json().catch(() => null);
        if (!r.ok || !d) {
          if (msgEl) msgEl.textContent = `Load failed (HTTP ${r.status})`;
          return;
        }
        state.orders = d;
        populateOrdersModal(d);
        if (msgEl) msgEl.textContent = '';
      } catch (err) {
        if (msgEl) msgEl.textContent = `Error: ${err.message}`;
      }
    }

    async function initStarterOrders() {
      const msgEl = backdrop?.querySelector('#sw-orders-msg');
      if (msgEl) msgEl.textContent = 'Initializing…';
      try {
        const r = await host.apiFetch('/api/orders/init', { method: 'POST' });
        const d = await r.json().catch(() => ({}));
        if (!r.ok || d.ok === false) {
          if (msgEl) msgEl.textContent = d.error || `Init failed (HTTP ${r.status})`;
          return;
        }
        if (d.orders) {
          state.orders = d.orders;
          populateOrdersModal(d.orders);
        } else {
          await loadOrdersIntoModal();
        }
        if (msgEl) {
          msgEl.textContent = (d.created_md || d.created_toml)
            ? 'Starter General Orders created.'
            : 'General Orders already exist.';
        }
        await refresh(true);
      } catch (err) {
        if (msgEl) msgEl.textContent = `Error: ${err.message}`;
      }
    }

    async function saveOrdersFromModal() {
      const msgEl = backdrop?.querySelector('#sw-orders-msg');
      const errEl = backdrop?.querySelector('#sw-orders-err-banner');
      const mdEl = backdrop?.querySelector('#sw-orders-md');
      const tomlEl = backdrop?.querySelector('#sw-orders-toml');
      if (msgEl) msgEl.textContent = 'Validating & saving…';
      try {
        const r = await host.apiFetch('/api/orders', {
          method: 'PUT',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            orders_md: mdEl ? mdEl.value : '',
            standing_orders_toml: tomlEl ? tomlEl.value : '',
          }),
        });
        const d = await r.json().catch(() => ({}));
        if (!r.ok || d.ok === false) {
          const reason = d.error || `Save rejected (HTTP ${r.status})`;
          if (errEl) {
            errEl.classList.remove('hidden');
            errEl.textContent = reason;
          }
          if (msgEl) msgEl.textContent = 'Validation failed';
          return;
        }
        if (d.orders) {
          state.orders = d.orders;
          populateOrdersModal(d.orders);
        }
        if (msgEl) msgEl.textContent = 'Saved & audited.';
        host.showToast('General Orders saved.', 'info');
        await refresh(true);
      } catch (err) {
        if (msgEl) msgEl.textContent = `Error: ${err.message}`;
      }
    }

    function openOrdersModal() {
      ensureOrdersModal();
      state.ordersOpen = true;
      backdrop.classList.remove('hidden');
      window.StudioModules?.ModalManager?.open?.(backdrop, closeOrdersModal, {
        initialFocus: '#sw-orders-md',
      });
      loadOrdersIntoModal();
    }

    function closeOrdersModal() {
      if (!backdrop || !state.ordersOpen) return;
      state.ordersOpen = false;
      backdrop.classList.add('hidden');
      window.StudioModules?.ModalManager?.close?.(backdrop);
    }

    function bindEvents() {
      tabThreadsBtn?.addEventListener('click', () => setTab('threads'));
      tabWatchBtn?.addEventListener('click', () => setTab('watch'));
      ordersBtn?.addEventListener('click', () => openOrdersModal());

      watchPaneEl?.addEventListener('click', (e) => {
        const actBtn = e.target.closest('[data-sw-act]');
        if (actBtn) {
          const act = actBtn.dataset.swAct;
          if (act === 'tick') runTickNow();
          else if (act === 'orders') openOrdersModal();
          else if (act === 'refresh') refresh(true);
          else if (act === 'approvals') host.switchView?.('approvals');
          else if (act === 'goal-watch') toggleGoalWatch(actBtn.dataset.next === '1');
          else if (act === 'toggle-add-loop') {
            state.addLoopOpen = !state.addLoopOpen;
            renderWatchPane();
            if (state.addLoopOpen) {
              watchPaneEl.querySelector('#sw-loop-title')?.focus();
            }
          }
          return;
        }

        const loopBtn = e.target.closest('[data-sw-loop-act]');
        if (loopBtn) {
          updateLoopStatus(loopBtn.dataset.swLoopId, loopBtn.dataset.swLoopAct);
          return;
        }

        const unmuteBtn = e.target.closest('[data-sw-unmute]');
        if (unmuteBtn) {
          unmuteRule(unmuteBtn.dataset.swUnmute);
          return;
        }

        const sessBtn = e.target.closest('[data-sw-session]');
        if (sessBtn && sessBtn.dataset.swSession) {
          host.selectSession?.(sessBtn.dataset.swSession, sessBtn.textContent || 'Thread');
          setTab('threads');
        }
      });

      watchPaneEl?.addEventListener('submit', (e) => {
        const form = e.target.closest('#sw-loop-form');
        if (!form) return;
        e.preventDefault();
        const title = form.querySelector('#sw-loop-title')?.value || '';
        const priority = form.querySelector('#sw-loop-priority')?.value || 'normal';
        const kind = form.querySelector('#sw-loop-kind')?.value || 'follow_up';
        createLoop(title, priority, kind);
      });

      document.addEventListener('visibilitychange', () => {
        if (document.hidden) {
          if (state.pollTimer) clearTimeout(state.pollTimer);
        } else {
          state.pollFails = 0;
          refresh(false);
        }
      });
    }

    function init(hostApi) {
      host = hostApi;
      tabThreadsBtn = document.getElementById('sessions-tab-threads');
      tabWatchBtn = document.getElementById('sessions-tab-watch');
      badgeEl = document.getElementById('sessions-watch-badge');
      ordersBtn = document.getElementById('sessions-orders-btn');
      sessionsEl = document.getElementById('sessions');
      watchPaneEl = document.getElementById('sessions-watch-pane');
      bindEvents();
      host.on?.('scope:changed', () => refresh(false));
      refresh(false);
    }

    return {
      init,
      setTab,
      openWatch,
      openOrdersModal,
      closeOrdersModal,
      isOrdersOpen: () => state.ordersOpen,
      runTickNow,
      refresh,
    };
  }

  window.StudioModules.SessionsWatch = createSessionsWatch();
})();
