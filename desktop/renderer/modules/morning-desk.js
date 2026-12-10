/* ==========================================================================
   Sovereign Studio — Morning Desk & Co-Evolution 3-Lane Triage (Pillars 1 & 4)
   Zero-build classic script module (file:// & http:// compatible)
   ========================================================================== */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  function createMorningDesk() {
    let host = null;
    let deskData = null;
    let journalOpen = false;
    let ordersOpen = false;
    let ordersData = null;
    let loaded = false;

    const $ = (sel) => document.querySelector(sel);

    function gateTone(val, threshold, unit) {
      if (val == null || val === '') return 'neutral';
      const n = Number(val);
      if (Number.isNaN(n)) {
        const s = String(val).toLowerCase();
        if (s.includes('pass') || s.includes('ok')) return 'pass';
        if (s.includes('fail') || s.includes('regress')) return 'fail';
        return 'neutral';
      }
      if (threshold == null) return 'pass';
      if (n >= threshold) return 'pass';
      if (n >= threshold * 0.94) return 'warn';
      return 'fail';
    }

    function toFiniteNum(v) {
      if (v == null || v === '') return null;
      const n = Number(v);
      return Number.isFinite(n) ? n : null;
    }

    function renderSparkline(points) {
      const arr = Array.isArray(points)
        ? points.map(Number).filter((v) => Number.isFinite(v))
        : [];
      if (arr.length < 2) {
        return '<div class="drafter-spark-empty">No recent drafter trend samples yet.</div>';
      }
      const w = 220;
      const h = 44;
      const min = Math.min(...arr);
      const max = Math.max(...arr);
      const span = max - min || 1;
      const coords = arr.map((v, i) => {
        const x = (i / (arr.length - 1)) * (w - 8) + 4;
        const y = h - 6 - ((v - min) / span) * (h - 12);
        return `${x.toFixed(1)},${y.toFixed(1)}`;
      }).join(' ');
      return `
        <svg class="drafter-spark" viewBox="0 0 ${w} ${h}" width="100%" height="${h}" aria-hidden="true">
          <polyline fill="none" stroke="var(--accent)" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" points="${coords}" />
        </svg>
      `;
    }

    function updateNavBadge() {
      const badge = $('#morning-nav-badge');
      if (!badge) return;
      if (!deskData) {
        badge.classList.add('hidden');
        return;
      }
      const staged = deskData.latest_brief?.staged_pack ? 1 : 0;
      const proposals = (deskData.harness_proposals || []).filter((p) => p.status !== 'applied').length;
      const openLoops = (deskData.open_loops || []).filter((l) => l.status === 'open').length;
      const total = staged + proposals + openLoops;
      badge.textContent = String(total);
      badge.classList.toggle('hidden', total === 0);
    }

    function cleanBriefSummary(raw) {
      return String(raw || '')
        .replace(/^\s*[-*•]\s+/, '')
        .replace(/\*\*(.+?)\*\*/g, '$1')
        .replace(/__(.+?)__/g, '$1')
        .replace(/`([^`]+)`/g, '$1')
        .replace(/\s+/g, ' ')
        .trim();
    }

    function renderHomeBanner() {
      const banner = $('#morning-brief-banner');
      if (!banner) return;
      const brief = deskData?.latest_brief;
      if (!brief || (!brief.staged_pack && !brief.summary && !brief.consolidated_at)) {
        banner.classList.add('hidden');
        banner.innerHTML = '';
        return;
      }

      const briefId = String(brief.id || brief.date || brief.consolidated_at || brief.summary || '').slice(0, 64);
      if (briefId && localStorage.getItem('modesty_dismissed_brief') === briefId) {
        banner.classList.add('hidden');
        return;
      }

      const esc = host.escHtml;
      const hasPack = Boolean(brief.staged_pack);
      const title = hasPack ? 'Morning Briefing · Update Ready' : 'Morning Briefing';
      const rawSummary = brief.summary || 'Overnight review completed.';
      const cleanSummary = cleanBriefSummary(rawSummary);

      banner.innerHTML = `
        <div class="morning-banner-inner">
          <div class="morning-banner-ico">${hasPack ? '✦' : '☀'}</div>
          <div class="morning-banner-copy">
            <div class="morning-banner-title">${esc(title)}</div>
            <div class="morning-banner-sub">${esc(cleanSummary)}</div>
          </div>
          <div class="morning-banner-actions">
            <button type="button" class="${hasPack ? 'btn-primary' : 'btn-ghost'} btn-xs" id="morning-banner-open">Open Briefing</button>
            <button type="button" class="icon-btn-xs" id="morning-banner-dismiss" title="Dismiss banner" aria-label="Dismiss">×</button>
          </div>
        </div>
      `;
      banner.classList.remove('hidden');

      $('#morning-banner-open').onclick = () => host.switchView('rsi');
      $('#morning-banner-dismiss').onclick = () => {
        if (briefId) localStorage.setItem('modesty_dismissed_brief', briefId);
        banner.classList.add('hidden');
      };
    }

    function renderHero() {
      const el = $('#morning-hero');
      if (!el) return;
      const esc = host.escHtml;

      const brief = deskData?.latest_brief || null;
      const staged = brief?.staged_pack || deskData?.staged_pack || null;
      const gates = Object.assign(
        {},
        deskData?.gates || {},
        brief?.gates || {},
        staged?.gates || {}
      );
      const journal = deskData?.dream_journal || brief?.journal || '';

      const tirVal = gates.tir_v41 ?? gates.tir_pass ?? gates.tir
        ?? staged?.tir_v41 ?? staged?.tir_pass ?? staged?.tir ?? null;
      const bfclVal = gates.bfcl_600 ?? gates.bfcl
        ?? staged?.bfcl_600 ?? staged?.bfcl ?? null;
      const blindVal = gates.blind192 ?? gates.blind
        ?? staged?.blind192 ?? staged?.blind ?? null;
      const draftVal = gates.draft_tok_s ?? gates.decode_tok_s
        ?? staged?.draft_tok_s ?? staged?.decode_tok_s
        ?? deskData?.drafter?.decode_tok_s ?? null;

      const fmtGatePct = (raw) => {
        const n = toFiniteNum(raw);
        if (n != null) return `${n.toFixed(1)}%`;
        return (typeof raw === 'string' && raw.trim()) ? raw.trim() : '—';
      };
      const fmtGateInt = (raw) => {
        const n = toFiniteNum(raw);
        if (n != null) return `${Math.round(n)}`;
        return (typeof raw === 'string' && raw.trim()) ? raw.trim() : '—';
      };

      const gateCards = [
        {
          name: 'TIR-v4.1',
          val: fmtGatePct(tirVal),
          sub: 'Target ≥ baseline',
          tone: gateTone(tirVal, 95),
        },
        {
          name: 'BFCL-600',
          val: fmtGatePct(bfclVal),
          sub: 'Gate ≥ 92%',
          tone: gateTone(bfclVal, 92),
        },
        {
          name: 'Blind192',
          val: fmtGatePct(blindVal),
          sub: 'Gate ≥ 94% · 0% rep',
          tone: gateTone(blindVal, 94),
        },
        {
          name: 'Draft tok/s',
          val: fmtGateInt(draftVal),
          sub: 'Basalt local decode',
          tone: gateTone(draftVal, 450),
        },
      ];

      const summaryText = brief?.summary
        ? cleanBriefSummary(brief.summary)
        : (deskData
          ? 'No overnight update is staged yet. Complete more sessions to generate a briefing.'
          : 'Connecting to briefing service…');

      const promoteLocked = !staged;
      const promoteReason = 'No passing update package is currently staged for live promotion.';

      el.innerHTML = `
        <div class="morning-hero-card">
          <div class="card-head">
            <div>
              <div class="morning-eyebrow">Morning Briefing ${brief?.date ? `· ${esc(brief.date)}` : ''}</div>
              <h3>${staged ? `Staged Update: ${esc(staged.name || staged.id || 'pack')}` : 'Overnight Summary'}</h3>
              <div class="card-sub">${esc(summaryText)}</div>
            </div>
            <span class="state-pill ${staged ? 'live' : ''}">${staged ? 'Ready to Apply' : 'Resting'}</span>
          </div>

          <div class="gate-strip">
            ${gateCards.map((g) => `
              <div class="gate-card tone-${g.tone}">
                <div class="gate-top">
                  <span class="gate-light"></span>
                  <span class="gate-name">${esc(g.name)}</span>
                </div>
                <div class="gate-val">${esc(g.val)}</div>
                <div class="gate-sub">${esc(g.sub)}</div>
              </div>
            `).join('')}
          </div>

          <div class="card-actions">
            <button type="button" class="btn-primary ${promoteLocked ? 'btn-locked' : ''}" id="morning-promote-btn" title="${host.escAttr(promoteLocked ? promoteReason : 'Promote staged update to live with instant rollback')}">
              ${promoteLocked ? '🔒 Promote Update' : 'Promote Update'}
            </button>
            <button type="button" class="btn-ghost" id="morning-journal-btn">
              ${journalOpen ? 'Hide Journal' : 'Read Journal'}
            </button>
            <span class="inline-msg" id="morning-hero-msg"></span>
          </div>

          <div class="dream-journal-drawer ${journalOpen ? '' : 'hidden'}" id="dream-journal-drawer">
            ${journal
              ? `<div class="md">${host.renderMarkdown(journal, false)}</div>`
              : '<div class="muted">No entries in ~/.modesty/dream-journal.md yet.</div>'}
          </div>
        </div>
      `;

      $('#morning-promote-btn').onclick = () => {
        if (promoteLocked) {
          host.showToast(promoteReason, 'info');
          return;
        }
        promotePack(staged);
      };

      $('#morning-journal-btn').onclick = () => {
        journalOpen = !journalOpen;
        renderHero();
      };
    }

    async function promotePack(staged) {
      const msg = $('#morning-hero-msg');
      const btn = $('#morning-promote-btn');
      if (btn) btn.disabled = true;
      if (msg) msg.textContent = 'Requesting candidate promotion…';
      try {
        const res = await host.apiFetch('/api/morning-desk/promote', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ pack: staged.id || staged.name || staged.path }),
        });
        const d = await res.json().catch(() => ({}));
        if (!res.ok || d.ok === false) {
          const reason = d.locked_reason || d.error || d.message || `HTTP ${res.status}`;
          if (msg) msg.textContent = reason;
          host.showToast(reason, 'warn');
          if (btn) btn.disabled = false;
          return;
        }
        if (msg) msg.textContent = d.message || 'Candidate pack promoted cleanly.';
        host.showToast(d.message || 'Staged pack promotion submitted.', 'ok');
        loadMorningDesk();
      } catch (err) {
        const reason = `Could not promote pack: ${err.message}`;
        if (msg) msg.textContent = reason;
        host.showToast(reason, 'warn');
        if (btn) btn.disabled = false;
      }
    }

    function renderTriageBoard() {
      const el = $('#morning-triage');
      if (!el) return;
      const esc = host.escHtml;

      const proposals = deskData?.harness_proposals || [];
      const queue = deskData?.model_queue || [];
      const drafter = deskData?.drafter || {};

      // Lane 1: Harness & TIR Fixes
      const lane1Html = proposals.length
        ? proposals.map((p, idx) => {
            const pid = p.id || `prop_${idx}`;
            return `
              <div class="triage-item">
                <div class="triage-item-top">
                  <strong>${esc(p.title || p.cluster || 'TIR / Harness Fix')}</strong>
                  <span class="triage-chip ok">${esc(p.tests || p.status || 'Shadow verified')}</span>
                </div>
                <div class="triage-item-sub">${esc(p.summary || p.description || '')}</div>
                <div class="triage-item-actions">
                  <button type="button" class="btn-ghost btn-xs" data-inspect-patch="${host.escAttr(pid)}">Inspect Patch</button>
                </div>
              </div>
            `;
          }).join('')
        : '<div class="triage-empty">No tool or workflow fixes queued.</div>';

      // Lane 2: Model Learning Queue
      const lane2Html = queue.length
        ? queue.map((item, idx) => {
            const qid = String(item.id || `q_${idx}`);
            const included = item.included !== false;
            return `
              <div class="triage-item ${included ? '' : 'excluded'}">
                <div class="triage-item-top">
                  <strong>${esc(item.title || item.domain || `Pair #${idx + 1}`)}</strong>
                  <span class="triage-chip">${esc(item.source || 'Counterfactual')}</span>
                </div>
                <div class="triage-item-sub">${esc(item.summary || item.prompt_preview || 'Anonymized (Original Failed, Verified Ghost) pair')}</div>
                <div class="triage-item-actions">
                  <button type="button" class="btn-xs ${included ? 'btn-primary' : 'btn-ghost'}" data-toggle-queue="${host.escAttr(qid)}" data-next-inc="${included ? '0' : '1'}">
                    ${included ? '✓ Included' : 'Excluded · Include'}
                  </button>
                </div>
              </div>
            `;
          }).join('')
        : '<div class="triage-empty">No learning pairs staged for tonight yet.</div>';

      // Lane 3: Drafter & Speed
      const avgDl = toFiniteNum(drafter.avg_dl ?? drafter.dl);
      const hitRate = toFiniteNum(drafter.bng_hit_pct ?? drafter.hit_rate_pct);
      const freshness = drafter.bng_freshness || drafter.updated_at || 'Not refreshed recently';
      const sparkPoints = drafter.history || drafter.dl_history || null;

      // Lane 4: Watchstander, Open Loops & Goal
      const openLoops = Array.isArray(deskData?.open_loops) ? deskData.open_loops : [];
      const demotedRules = Array.isArray(deskData?.demoted_rules) ? deskData.demoted_rules : [];
      const wt = deskData?.watch_telemetry || null;
      const goal = deskData?.active_goal || null;
      const loopsHtml = openLoops.length
        ? openLoops.slice(0, 6).map((l) => `
            <div class="triage-item">
              <div class="triage-item-top">
                <strong>${esc(l.title || 'Open loop')}</strong>
                <span class="triage-chip">${esc(`${l.priority || 'normal'} · ${l.kind || 'follow_up'}`)}</span>
              </div>
              ${l.detail ? `<div class="triage-item-sub">${esc(l.detail)}</div>` : ''}
              <div class="triage-item-actions">
                <button type="button" class="btn-primary btn-xs" data-resolve-loop="${host.escAttr(l.id)}">Resolve</button>
                <button type="button" class="btn-ghost btn-xs" data-dismiss-loop="${host.escAttr(l.id)}">Dismiss</button>
              </div>
            </div>
          `).join('')
        : '<div class="triage-empty">No open loops or blocked tasks.</div>';

      const mutedHtml = demotedRules.length
        ? demotedRules.slice(0, 4).map((r) => `
            <div class="triage-item excluded">
              <div class="triage-item-top">
                <strong>Muted rule: ${esc(r.rule_key)}</strong>
                <span class="triage-chip">${esc(`${r.dismiss_count}× dismissed`)}</span>
              </div>
              <div class="triage-item-actions">
                <button type="button" class="btn-ghost btn-xs" data-unmute-rule="${host.escAttr(r.rule_key)}">Re-enable</button>
              </div>
            </div>
          `).join('')
        : '';

      const watchSummary = wt
        ? `
          <div class="drafter-metrics">
            <div class="drafter-kv"><span>Last sweep</span><strong>${esc(wt.last_tick_outcome || 'never')}</strong></div>
            <div class="drafter-kv"><span>BG budget</span><strong>${Number(wt.bg_loop_passes_used || 0)} / ${Number(wt.bg_loop_passes_cap || 80)}</strong></div>
            <div class="drafter-kv"><span>Active orders</span><strong>${Number(wt.active_orders_count || 0)}${wt.quiet_hours_active ? ' · Quiet' : ''}</strong></div>
          </div>
        `
        : '';

      const goalHtml = goal && goal.status === 'active'
        ? `
          <div class="triage-item">
            <div class="triage-item-top">
              <strong>Goal: ${esc(goal.text)}</strong>
              <span class="triage-chip">${goal.watch_enabled ? 'Watch ON' : 'Watch OFF'}</span>
            </div>
            <div class="triage-item-actions">
              <button type="button" class="btn-ghost btn-xs" id="morning-goal-watch-toggle" data-watch-next="${goal.watch_enabled ? 'watch_off' : 'watch_on'}">
                ${goal.watch_enabled ? 'Pause Idle Watch' : 'Enable Idle Watch (Tier 0/1)'}
              </button>
            </div>
          </div>
        `
        : '';

      const execBrief = deskData?.executive_brief || null;
      const execBriefHtml = execBrief
        ? `
          <div class="triage-item" style="margin-bottom:12px;">
            <div class="triage-item-top">
              <strong>Executive Brief — ${esc(execBrief.headline || 'All clear')}</strong>
              <span class="triage-chip">${esc(execBrief.watch_health || 'idle')}</span>
            </div>
            ${Array.isArray(execBrief.bullets) && execBrief.bullets.length
              ? `<div class="triage-item-sub">${execBrief.bullets.map((b) => `• ${esc(b)}`).join('<br>')}</div>`
              : ''}
          </div>
        `
        : '';

      const ordersDrawerHtml = ordersOpen
        ? (() => {
            const od = ordersData || {};
            const firmNote = od.firm_orders_active
              ? '<div class="triage-item-sub"><strong>Firm General Orders active:</strong> firm-locked defaults and orders cannot be weakened locally.</div>'
              : '';
            const errNote = od.load_error
              ? `<div class="triage-item-sub"><strong>FAIL-CLOSED:</strong> ${esc(od.load_error)}</div>`
              : '';
            return `
              <div class="triage-lane" style="margin-top:12px;">
                <div class="triage-lane-head">
                  <div>
                    <h4>General Orders &amp; Standing Orders</h4>
                    <div class="triage-lane-sub">Human-authenticated doctrine (ORDERS.md &amp; standing-orders.toml)</div>
                  </div>
                  <button type="button" class="btn-ghost btn-xs" id="morning-orders-close">Close</button>
                </div>
                ${firmNote}${errNote}
                <div class="triage-list">
                  <div class="triage-item">
                    <label for="orders-md-editor"><strong>ORDERS.md (Constitutional General Orders)</strong></label>
                    <textarea id="orders-md-editor" rows="7" style="width:100%;margin-top:6px;font-family:var(--font-mono);font-size:12px;">${esc(od.orders_md || '')}</textarea>
                  </div>
                  <div class="triage-item">
                    <label for="orders-toml-editor"><strong>standing-orders.toml (Operational Standing Orders)</strong></label>
                    <textarea id="orders-toml-editor" rows="8" style="width:100%;margin-top:6px;font-family:var(--font-mono);font-size:12px;">${esc(od.standing_orders_toml || '')}</textarea>
                  </div>
                </div>
                <div class="triage-item-actions">
                  <button type="button" class="btn-primary btn-xs" id="morning-orders-save">Save General Orders</button>
                  <button type="button" class="btn-ghost btn-xs" id="morning-orders-init">Initialize Defaults</button>
                  <span class="inline-msg" id="morning-orders-msg"></span>
                </div>
              </div>
            `;
          })()
        : '';

      el.innerHTML = `
        ${execBriefHtml}
        <div class="triage-grid">
          <div class="triage-lane">
            <div class="triage-lane-head">
              <div>
                <h4>1. Tool &amp; Workflow Fixes</h4>
                <div class="triage-lane-sub">Automated fixes · verified before apply</div>
              </div>
              <span class="triage-count">${proposals.length}</span>
            </div>
            <div class="triage-list">${lane1Html}</div>
          </div>

          <div class="triage-lane">
            <div class="triage-lane-head">
              <div>
                <h4>2. Learning Queue</h4>
                <div class="triage-lane-sub">Curated improvement examples</div>
              </div>
              <span class="triage-count">${queue.length}</span>
            </div>
            <div class="triage-list">${lane2Html}</div>
          </div>

          <div class="triage-lane">
            <div class="triage-lane-head">
              <div>
                <h4>3. Draft Speed</h4>
                <div class="triage-lane-sub">Local prediction cache &amp; acceptance</div>
              </div>
              <span class="triage-chip">${avgDl != null ? `dl ${Number(avgDl).toFixed(2)}` : 'Idle'}</span>
            </div>
            <div class="drafter-metrics">
              <div class="drafter-kv"><span>Avg accepted draft (dl)</span><strong>${avgDl != null ? Number(avgDl).toFixed(2) : '—'}</strong></div>
              <div class="drafter-kv"><span>Cache hit rate</span><strong>${hitRate != null ? `${Number(hitRate).toFixed(1)}%` : '—'}</strong></div>
              <div class="drafter-kv"><span>Cache freshness</span><span>${esc(freshness)}</span></div>
            </div>
            ${renderSparkline(sparkPoints)}
            <div class="triage-item-actions">
              <button type="button" class="btn-primary btn-xs" id="morning-refresh-bng">Refresh Cache Now</button>
              <span class="inline-msg" id="morning-bng-msg"></span>
            </div>
          </div>

          <div class="triage-lane">
            <div class="triage-lane-head">
              <div>
                <h4>4. Watchstander &amp; Open Loops</h4>
                <div class="triage-lane-sub">Standing orders, commitments &amp; budget</div>
              </div>
              <span class="triage-count">${openLoops.length}</span>
            </div>
            ${watchSummary}
            ${goalHtml}
            <div class="triage-list">${loopsHtml}${mutedHtml}</div>
            <div class="triage-item-actions">
              <button type="button" class="btn-ghost btn-xs" id="morning-watch-tick">Run Watch Sweep</button>
              <button type="button" class="btn-ghost btn-xs" id="morning-orders-toggle">${ordersOpen ? 'Hide Orders' : 'Edit Orders'}</button>
              <span class="inline-msg" id="morning-watch-msg"></span>
            </div>
          </div>
        </div>
        ${ordersDrawerHtml}
      `;

      el.querySelectorAll('[data-resolve-loop]').forEach((btn) => {
        btn.onclick = () => updateOpenLoop(btn.dataset.resolveLoop, 'resolve', btn);
      });
      el.querySelectorAll('[data-dismiss-loop]').forEach((btn) => {
        btn.onclick = () => updateOpenLoop(btn.dataset.dismissLoop, 'dismiss', btn);
      });
      el.querySelectorAll('[data-unmute-rule]').forEach((btn) => {
        btn.onclick = () => unmuteSentinelRule(btn.dataset.unmuteRule, btn);
      });
      const watchBtn = $('#morning-watch-tick');
      if (watchBtn) watchBtn.onclick = runWatchSweepNow;
      const goalToggleBtn = $('#morning-goal-watch-toggle');
      if (goalToggleBtn) {
        goalToggleBtn.onclick = () => toggleGoalWatch(goalToggleBtn.dataset.watchNext, goalToggleBtn);
      }
      const ordersToggleBtn = $('#morning-orders-toggle');
      if (ordersToggleBtn) ordersToggleBtn.onclick = toggleOrdersEditor;
      const ordersCloseBtn = $('#morning-orders-close');
      if (ordersCloseBtn) {
        ordersCloseBtn.onclick = () => {
          ordersOpen = false;
          renderTriageBoard();
        };
      }
      const ordersSaveBtn = $('#morning-orders-save');
      if (ordersSaveBtn) ordersSaveBtn.onclick = saveOrdersNow;
      const ordersInitBtn = $('#morning-orders-init');
      if (ordersInitBtn) ordersInitBtn.onclick = initOrdersNow;

      el.querySelectorAll('[data-inspect-patch]').forEach((btn) => {
        btn.onclick = () => {
          const pid = btn.dataset.inspectPatch;
          const prop = proposals.find((p, i) => String(p.id || `prop_${i}`) === pid);
          if (!prop) return;
          host.switchView('chat');
          host.openSplitCanvas({
            tab: 'screen',
            title: `Harness Proposal · ${prop.title || prop.cluster || pid}`,
            subtitle: prop.tests || 'Shadow-verified proposal (requires human approval)',
            kind: prop.diff || prop.patch ? 'diff' : 'markdown',
            diff: prop.diff || prop.patch || '',
            markdown: prop.summary || prop.description || 'No patch diff attached to this proposal.',
          });
        };
      });

      el.querySelectorAll('[data-toggle-queue]').forEach((btn) => {
        btn.onclick = () => toggleQueueItem(btn.dataset.toggleQueue, btn.dataset.nextInc === '1', btn);
      });

      const bngBtn = $('#morning-refresh-bng');
      if (bngBtn) bngBtn.onclick = refreshBngNow;
    }

    async function updateOpenLoop(id, action, btnEl) {
      if (btnEl) btnEl.disabled = true;
      try {
        const res = await host.apiFetch(`/api/loops/${encodeURIComponent(id)}/${action}`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({}),
        });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        host.showToast(action === 'resolve' ? 'Open loop resolved.' : 'Open loop dismissed.', 'ok');
        loadMorningDesk();
      } catch (err) {
        if (btnEl) btnEl.disabled = false;
        host.showToast(`Could not update open loop (${err.message}).`, 'warn');
      }
    }

    async function unmuteSentinelRule(ruleKey, btnEl) {
      if (btnEl) btnEl.disabled = true;
      try {
        const res = await host.apiFetch(`/api/sentinels/rules/${encodeURIComponent(ruleKey)}/unmute`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({}),
        });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        host.showToast(`Re-enabled sentinel rule ${ruleKey}.`, 'ok');
        loadMorningDesk();
      } catch (err) {
        if (btnEl) btnEl.disabled = false;
        host.showToast(`Could not re-enable rule (${err.message}).`, 'warn');
      }
    }

    async function runWatchSweepNow() {
      const btn = $('#morning-watch-tick');
      const msg = $('#morning-watch-msg');
      if (btn) btn.disabled = true;
      if (msg) msg.textContent = 'Running Watchstander sweep…';
      try {
        const res = await host.apiFetch('/api/watch/tick', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ dry_run: false }),
        });
        const d = await res.json().catch(() => ({}));
        if (!res.ok || d.ok === false) throw new Error(d.error || `HTTP ${res.status}`);
        const detail = d.report?.detail || d.report?.outcome || 'Sweep completed';
        if (msg) msg.textContent = detail;
        host.showToast(detail, 'info');
        loadMorningDesk();
      } catch (err) {
        if (msg) msg.textContent = `Sweep failed: ${err.message}`;
        host.showToast(`Watchstander sweep failed (${err.message}).`, 'warn');
      } finally {
        if (btn) btn.disabled = false;
      }
    }

    async function toggleGoalWatch(action, btnEl) {
      if (btnEl) btnEl.disabled = true;
      try {
        const res = await host.apiFetch('/api/goal', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ action }),
        });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        host.showToast(
          action === 'watch_on' ? 'Idle watchstanding enabled for goal.' : 'Idle watchstanding paused for goal.',
          'ok'
        );
        loadMorningDesk();
      } catch (err) {
        if (btnEl) btnEl.disabled = false;
        host.showToast(`Could not update goal watch (${err.message}).`, 'warn');
      }
    }

    async function toggleOrdersEditor() {
      ordersOpen = !ordersOpen;
      if (ordersOpen) {
        try {
          const res = await host.apiFetch('/api/orders');
          if (res.ok) ordersData = await res.json();
        } catch {
          ordersData = ordersData || {};
        }
      }
      renderTriageBoard();
    }

    async function initOrdersNow() {
      const msg = $('#morning-orders-msg');
      if (msg) msg.textContent = 'Initializing defaults…';
      try {
        const res = await host.apiFetch('/api/orders/init', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({}),
        });
        const d = await res.json().catch(() => ({}));
        if (!res.ok || d.ok === false) throw new Error(d.error || `HTTP ${res.status}`);
        ordersData = d.orders || ordersData;
        host.showToast('Starter General Orders initialized.', 'ok');
        renderTriageBoard();
        loadMorningDesk();
      } catch (err) {
        if (msg) msg.textContent = `Init failed: ${err.message}`;
        host.showToast(`Orders init failed (${err.message}).`, 'warn');
      }
    }

    async function saveOrdersNow() {
      const btn = $('#morning-orders-save');
      const msg = $('#morning-orders-msg');
      const mdEl = $('#orders-md-editor');
      const tomlEl = $('#orders-toml-editor');
      if (btn) btn.disabled = true;
      if (msg) msg.textContent = 'Validating & saving…';
      try {
        const payload = {};
        if (mdEl) payload.orders_md = mdEl.value;
        if (tomlEl && tomlEl.value.trim()) payload.standing_orders_toml = tomlEl.value;
        const res = await host.apiFetch('/api/orders', {
          method: 'PUT',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(payload),
        });
        const d = await res.json().catch(() => ({}));
        if (!res.ok || d.ok === false) throw new Error(d.error || `HTTP ${res.status}`);
        ordersData = d.orders || ordersData;
        if (msg) msg.textContent = 'Saved and audited.';
        host.showToast('General Orders updated and recorded to audit log.', 'ok');
        loadMorningDesk();
      } catch (err) {
        if (msg) msg.textContent = `Validation rejected: ${err.message}`;
        host.showToast(`Orders rejected: ${err.message}`, 'warn');
      } finally {
        if (btn) btn.disabled = false;
      }
    }

    async function toggleQueueItem(id, nextIncluded, btnEl) {
      if (btnEl) btnEl.disabled = true;
      try {
        let res = await host.apiFetch('/api/morning-desk/queue/toggle', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ id, included: nextIncluded }),
        });
        if (res.status === 404) {
          res = await host.apiFetch(`/api/morning-desk/queue/${encodeURIComponent(id)}/toggle`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ included: nextIncluded }),
          });
        }
        const d = await res.json().catch(() => ({}));
        if (!res.ok || d.ok === false) {
          throw new Error(d.locked_reason || d.error || `HTTP ${res.status}`);
        }
        const item = (deskData?.model_queue || []).find((x, i) => String(x.id || `q_${i}`) === id);
        if (item) item.included = nextIncluded;
        renderTriageBoard();
        host.showToast(
          nextIncluded ? 'Pair included in tonight’s sleep queue.' : 'Pair excluded from tonight’s sleep queue.',
          'info'
        );
      } catch (err) {
        if (btnEl) btnEl.disabled = false;
        host.showToast(`Could not toggle queue item (${err.message}).`, 'warn');
      }
    }

    async function refreshBngNow() {
      const btn = $('#morning-refresh-bng');
      const msg = $('#morning-bng-msg');
      if (btn) btn.disabled = true;
      if (msg) msg.textContent = 'Refreshing .bng corpus…';
      try {
        const res = await host.apiFetch('/api/morning-desk/refresh-bng', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({}),
        });
        const d = await res.json().catch(() => ({}));
        if (!res.ok || d.ok === false) {
          const reason = d.locked_reason || d.error || d.message || `HTTP ${res.status}`;
          if (msg) msg.textContent = reason;
          host.showToast(reason, 'warn');
          return;
        }
        if (msg) msg.textContent = d.message || 'Refreshed .bng corpus!';
        host.showToast(d.message || 'Corpus n-gram (.bng) refresh triggered.', 'ok');
        loadMorningDesk();
      } catch (err) {
        const reason = `Refresh unavailable: ${err.message}`;
        if (msg) msg.textContent = reason;
        host.showToast(reason, 'warn');
      } finally {
        if (btn) btn.disabled = false;
      }
    }

    function normalizeDeskData(raw) {
      if (!raw || typeof raw !== 'object') {
        return { latest_brief: null, harness_proposals: [], model_queue: [], drafter: {} };
      }
      const triage = raw.triage || {};
      const rawProposals = raw.harness_proposals || triage.harness_proposals || raw.proposals || [];
      const harness_proposals = rawProposals.map((p) => ({
        ...p,
        summary: p.summary || p.description || p.raw?.root_cause || '',
        tests: p.tests || (p.raw?.signal_count ? `${p.raw.signal_count}× signal` : (p.status || 'pending')),
      }));

      const rawQueue = raw.model_queue || triage.model_queue || raw.frontier_queue || [];
      const model_queue = rawQueue.map((q) => ({
        ...q,
        source: q.source || (Array.isArray(q.tags) && q.tags[0]) || q.raw?.signal || 'Frontier',
        summary: q.summary || q.prompt_preview || q.raw?.prompt_preview || 'Anonymized frontier trajectory',
      }));

      const dq = raw.drafter || triage.drafter || raw.drafter_queue || {};
      const rawHitPct = toFiniteNum(dq.bng_hit_pct ?? dq.hit_rate_pct);
      const drafter = {
        ...dq,
        decode_tok_s: dq.decode_tok_s ?? dq.avg_tok_s ?? dq.median_tok_s ?? null,
        avg_dl: dq.avg_dl ?? dq.dl ?? null,
        bng_hit_pct: rawHitPct != null ? Math.max(0, Math.min(100, rawHitPct)) : null,
        bng_freshness: dq.bng_freshness || (dq.needs_bng_refresh ? 'Refresh recommended' : (dq.updated_at ? 'Fresh' : 'Not refreshed recently')),
        reason: dq.reason || '',
      };

      let latest_brief = raw.latest_brief || null;
      const sp = raw.staged_pack || latest_brief?.staged_pack || null;
      const mergedGates = Object.assign(
        {},
        raw.gates || {},
        latest_brief?.gates || {},
        sp?.gates || {},
        sp ? {
          ...(sp.bfcl_600 != null ? { bfcl_600: sp.bfcl_600 } : {}),
          ...(sp.blind192 != null ? { blind192: sp.blind192 } : {}),
          ...(sp.tir_pass != null ? { tir_pass: sp.tir_pass } : {}),
          ...(sp.tir_v41 != null ? { tir_v41: sp.tir_v41 } : {}),
          ...(sp.draft_tok_s != null ? { draft_tok_s: sp.draft_tok_s } : {}),
        } : {}
      );
      if (!latest_brief && (sp || (Array.isArray(raw.dream_entries) && raw.dream_entries.length))) {
        const firstEntry = Array.isArray(raw.dream_entries) ? String(raw.dream_entries[0] || '') : '';
        const lines = firstEntry.split('\n').map((l) => l.trim()).filter(Boolean);
        const header = lines[0] ? lines[0].replace(/^#+\s*/, '') : 'Latest Dream Consolidation';
        const bodyLine = lines[1] || 'Overnight dream consolidation logged.';
        latest_brief = {
          id: header,
          date: header.replace(/^Dream\s+/i, ''),
          summary: sp?.summary || bodyLine,
          staged_pack: sp || null,
          gates: mergedGates,
        };
      } else if (latest_brief) {
        latest_brief = {
          ...latest_brief,
          staged_pack: sp || null,
          gates: mergedGates,
        };
      }

      return {
        ...raw,
        latest_brief,
        harness_proposals,
        model_queue,
        drafter,
      };
    }

    async function loadMorningDesk() {
      try {
        const res = await host.apiFetch('/api/morning-desk');
        if (res.ok) {
          deskData = normalizeDeskData(await res.json());
          loaded = true;
        } else if (!loaded) {
          deskData = normalizeDeskData(null);
        }
      } catch {
        if (!loaded) {
          deskData = normalizeDeskData(null);
        }
      }
      updateNavBadge();
      renderHomeBanner();
      renderHero();
      renderTriageBoard();
    }

    function init(studioHost) {
      host = studioHost;
      renderHero();
      renderTriageBoard();
      loadMorningDesk();
    }

    return {
      init,
      load: loadMorningDesk,
      refreshBngNow,
    };
  }

  window.StudioModules.MorningDesk = createMorningDesk();
})();
