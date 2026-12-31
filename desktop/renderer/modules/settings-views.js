// Memory, Gateways, Approvals, RSI, Audit, Vault, Nous Usage & Settings Views - loaded before app.js.
/* ── Memory View ────────────────────────────────────────────────────────── */

function updateMemoryKbMeter() {
  const ta = $('#mem-memory');
  const meter = $('#mem-kb-meter');
  if (!ta || !meter) return;
  const bytes = new Blob([ta.value || '']).size;
  const kb = (bytes / 1024).toFixed(1);
  meter.textContent = `${kb} / 32 KB`;
  meter.classList.toggle('live', bytes > 0 && bytes <= 28 * 1024);
}

async function loadMemory() {
  try {
    const r = await apiFetch('/api/memory');
    if (!r.ok) return;
    const m = await r.json();
    if (!window.SettingsShell?.isDirty('memory')) {
      $('#mem-soul').value = m.soul || '';
      $('#mem-user').value = m.user || '';
      $('#mem-memory').value = m.memory || '';
    }
    updateMemoryKbMeter();
    const hs = $('#hindsight-state');
    if (hs) {
      const ok = Boolean(m.hindsight?.healthy);
      hs.textContent = ok
        ? `Hindsight: Live (${m.hindsight.bank || 'default'})`
        : 'Hindsight: Offline';
      hs.className = 'state-pill' + (ok ? ' live' : '');
    }
  } catch {}
}

async function saveMemory() {
  const msg = $('#mem-msg');
  msg.textContent = 'Saving…';
  try {
    const r = await apiFetch('/api/memory', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        soul: $('#mem-soul').value,
        user: $('#mem-user').value,
        memory: $('#mem-memory').value,
      }),
    });
    msg.textContent = r.ok ? 'Saved' : `⚠ Save failed (${r.status})`;
    if (r.ok) {
      window.SettingsShell?.markSaved('memory');
      showToast('Memory saved', 'success');
    }
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

/* ── Gateways ───────────────────────────────────────────────────────────── */

async function loadGateways() {
  try {
    const r = await apiFetch('/api/gateways');
    if (!r.ok) return;
    const g = await r.json();
    let active = 0;

    const tgPill = $('#tg-state');
    const tgMsg = $('#tg-msg');
    if (g.telegram?.last_error) {
      tgPill.textContent = 'Error';
      tgPill.className = 'state-pill';
      if (tgMsg && !tgMsg.textContent) tgMsg.textContent = g.telegram.last_error;
    } else if (g.telegram?.running) {
      tgPill.textContent = g.telegram.bot_username ? `Live (@${g.telegram.bot_username})` : 'Live';
      tgPill.className = 'state-pill live';
      active++;
    } else if (g.telegram?.configured) {
      tgPill.textContent = 'Paused';
      tgPill.className = 'state-pill';
    } else {
      tgPill.textContent = 'Offline';
      tgPill.className = 'state-pill';
    }
    if (g.telegram?.allowed_chat_ids != null) $('#tg-chats').value = g.telegram.allowed_chat_ids;
    if (g.telegram?.parse_mode != null && g.telegram.parse_mode !== '') {
      const pm = String(g.telegram.parse_mode).toLowerCase();
      const map = { html: 'rich', rich: 'rich', markdown: 'markdown', md: 'markdown', mark: 'markdown', plain: 'plain', none: 'plain' };
      $('#tg-parse').value = map[pm] || 'rich';
    }

    const dcPill = $('#dc-state');
    if (g.discord?.running) {
      dcPill.textContent = 'Live';
      dcPill.className = 'state-pill live';
      active++;
    } else if (g.discord?.configured) {
      dcPill.textContent = 'Paused';
      dcPill.className = 'state-pill';
    } else {
      dcPill.textContent = 'Offline';
      dcPill.className = 'state-pill';
    }
    if (g.discord?.channel_ids != null) $('#dc-channels').value = g.discord.channel_ids;
    if (g.discord?.allowed_user_ids != null) $('#dc-users').value = g.discord.allowed_user_ids;

    const smsPill = $('#sms-state');
    if (g.sms?.configured) {
      smsPill.textContent = 'Configured';
      smsPill.className = 'state-pill live';
      active++;
    } else {
      smsPill.textContent = 'Webhook ready';
      smsPill.className = 'state-pill';
    }
    if (g.sms?.from_number) $('#sms-from').value = g.sms.from_number;
    if (g.sms?.allowed_from != null) $('#sms-allowed').value = g.sms.allowed_from;

    const badge = $('#gw-active-count');
    badge.textContent = active;
    badge.classList.toggle('hidden', active === 0);
  } catch {}
}

async function saveTelegram(enable) {
  const msg = $('#tg-msg');
  msg.textContent = enable ? 'Validating token…' : 'Disconnecting…';
  try {
    const r = await apiFetch('/api/gateways/telegram', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        bot_token: $('#tg-token').value,
        allowed_chat_ids: $('#tg-chats').value,
        parse_mode: $('#tg-parse').value,
        enable,
      }),
    });
    const d = await r.json().catch(() => ({ ok: false }));
    $('#tg-token').value = '';
    if (!r.ok) {
      msg.textContent = `⚠ ${d.error || `HTTP ${r.status}`}`;
    } else {
      msg.textContent = d.running
        ? (d.bot_username ? `Connected as @${d.bot_username}` : 'Connected!')
        : (!enable ? 'Disconnected' : `⚠ ${d.error || 'Connection failed'}`);
    }
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
  loadGateways();
}

async function saveDiscord(enable) {
  const msg = $('#dc-msg');
  msg.textContent = 'Saving…';
  try {
    const r = await apiFetch('/api/gateways/discord', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        bot_token: $('#dc-token').value,
        channel_ids: $('#dc-channels').value,
        allowed_user_ids: $('#dc-users').value,
        enable,
      }),
    });
    const d = await r.json().catch(() => ({}));
    $('#dc-token').value = '';
    if (!r.ok) {
      msg.textContent = `⚠ ${d.error || `HTTP ${r.status}`}`;
    } else {
      msg.textContent = d.running
        ? 'Connected!'
        : (!enable ? 'Disconnected' : (d.error ? `⚠ ${d.error}` : 'Saved'));
    }
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
  loadGateways();
}

async function saveSms() {
  const msg = $('#sms-msg');
  msg.textContent = 'Saving…';
  try {
    const r = await apiFetch('/api/gateways/sms', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        account_sid: $('#sms-sid').value,
        auth_token: $('#sms-token').value,
        from_number: $('#sms-from').value,
        allowed_from: $('#sms-allowed').value,
      }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) {
      msg.textContent = `⚠ ${d.error || `Save failed (HTTP ${r.status})`}`;
      return;
    }
    $('#sms-token').value = '';
    msg.textContent = d.warning ? `⚠ Saved. ${d.warning}` : 'Saved in encrypted vault!';
    loadGateways();
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

/* ── Approvals, RSI, Audit, Vault & Settings ────────────────────────────── */

async function loadApprovals() {
  const el = $('#approvals-list');
  el.innerHTML = '';
  try {
    const r = await apiFetch('/api/approvals');
    if (!r.ok) {
      el.innerHTML = `<div class="panel-card muted">Could not load approvals (HTTP ${escHtml(r.status)}).</div>`;
      return;
    }
    const list = await r.json().catch(() => []);
    const count = Array.isArray(list) ? list.length : 0;
    pendingCount = count;
    const badge = $('#approval-count');
    if (badge) {
      badge.textContent = count;
      badge.classList.toggle('hidden', count === 0);
    }
    const sideAlert = $('#sidebar-approvals-alert');
    const sideCount = $('#sidebar-approval-count');
    if (sideAlert && sideCount) {
      sideCount.textContent = count;
      sideAlert.classList.toggle('hidden', count === 0);
    }
    updateSysState();
    if (!Array.isArray(list) || !list.length) {
      el.innerHTML = '<div class="panel-card muted">Nothing is waiting for your approval.</div>';
      return;
    }
    for (const ap of list) makeApprovalCard(ap, el);
  } catch (err) {
    el.innerHTML = `<div class="panel-card muted">Could not load approvals: ${escHtml(err.message)}</div>`;
  }
}

async function loadRsi() {
  try {
    const r = await apiFetch('/api/rsi');
    if (!r.ok) return;
    const sc = await r.json();
    const topArr = Array.isArray(sc.top_tir_tools) ? sc.top_tir_tools : [];
    const maxCount = Math.max(1, ...topArr.map(([, n]) => Number(n || 0)));
    const toolsHtml = topArr.length
      ? topArr.slice(0, 8).map(([t, n]) => {
          const pct = Math.max(4, Math.round((Number(n || 0) / maxCount) * 100));
          return `
            <div class="rsi-tool-row">
              <span class="rsi-tool-name">${escHtml(t)}</span>
              <div class="rsi-tool-track"><div class="rsi-tool-fill" style="width:${pct}%"></div></div>
              <span class="rsi-tool-cnt">${Number(n || 0)}</span>
            </div>
          `;
        }).join('')
      : '<div class="card-sub">No tool calls recorded yet.</div>';

    $('#rsi-body').innerHTML = `
      <div class="stat-grid">
        <div class="stat-card"><div class="k">Total turns</div><div class="v">${Number(sc.total_turns || 0)}</div><div class="s">${Number(sc.feedback_good || 0)} positive · ${Number(sc.feedback_bad || 0)} negative</div></div>
        <div class="stat-card"><div class="k">Step efficiency</div><div class="v">${Number(sc.tir_efficiency_pct || 0).toFixed(1)}%</div><div class="s">${Number(sc.total_tir_hops || 0)} steps (${Number(sc.tir_ok_hops || 0)} ok)</div></div>
        <div class="stat-card"><div class="k">Memory cache hit</div><div class="v">${Number(sc.kv_cache_hit_pct || 0).toFixed(1)}%</div><div class="s">${Number(sc.total_kv_folds || 0)} folds · ${Number(sc.total_kv_rollbacks || 0)} rollbacks</div></div>
        <div class="stat-card"><div class="k">Median speed</div><div class="v">${Number(sc.median_decode_tok_s || 0).toFixed(0)} tok/s</div><div class="s">Verified diffs: ${Number(sc.verified_diffs_applied || 0)}</div></div>
        <div class="stat-card"><div class="k">Tools per turn</div><div class="v">${Number(sc.mean_client_tools_per_turn || 0).toFixed(2)}</div><div class="s">Baseline 9.9 · p90 ${Number(sc.p90_client_tools_per_turn || 0)}</div></div>
        <div class="stat-card"><div class="k">Flagged turns</div><div class="v">${Number(sc.anomalous_turns || 0)}</div><div class="s">Prioritized for review</div></div>
      </div>
      <div class="panel-card">
        <div class="card-head"><div><h3>Most used tools</h3><div class="card-sub">Frequency across recorded turns.</div></div></div>
        <div class="rsi-tool-bars">${toolsHtml}</div>
      </div>
    `;
  } catch {}
}

async function exportRsi() {
  if (window.StudioModules?.ScopeFrame?.isRsiExportLocked?.()) {
    const reason = window.StudioModules.ScopeFrame.getLockReason()
      || 'Training export is locked in this vaulted scope so private data never enters rsi.db.';
    showToast(reason, 'info');
    return;
  }
  const out = $('#rsi-export-out');
  out.classList.remove('hidden');
  out.innerHTML = '<div class="card-sub">Exporting zero-PII traces…</div>';
  try {
    const r = await apiFetch('/api/rsi/export', { method: 'POST' });
    const d = await r.json().catch(() => ({}));
    if (!r.ok || d.ok === false) {
      throw new Error(d.locked_reason || d.error || `HTTP ${r.status}`);
    }
    out.innerHTML = `
      <div class="card-head"><h3>Exported ${Number(d.exported_traces || 0)} Traces</h3><span class="state-pill live">Dry-Run Ready</span></div>
      <div class="card-sub">Dataset: <code>${escHtml(d.dataset_path || '')}</code></div>
      <div class="code-wrap"><div class="code-head"><span>Trainer Command</span><button class="copy-btn" data-copy="rsi_cmd_code">Copy</button></div><pre><code id="rsi_cmd_code">${escHtml(d.dry_run_command || '')}</code></pre></div>
    `;
  } catch (err) {
    out.innerHTML = `<div class="card-sub">⚠ Export failed: ${escHtml(err.message)}</div>`;
  }
}

let cachedAuditRows = [];
let activeAuditFilter = 'all';

function renderAuditList() {
  const el = $('#audit-list');
  if (!el) return;
  el.innerHTML = '';
  const q = ($('#audit-search')?.value || '').trim().toLowerCase();
  const filtered = cachedAuditRows.filter((row) => {
    const dec = String(row.decision || '').toLowerCase();
    if (activeAuditFilter === 'allow' && dec !== 'allow' && dec !== 'auto') return false;
    if (activeAuditFilter === 'deny' && dec !== 'deny' && dec !== 'block') return false;
    if (activeAuditFilter === 'err' && row.ok !== false) return false;
    if (q) {
      const hay = `${row.decision || ''} ${row.kind || ''} ${row.summary || ''} ${row.ts || ''}`.toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  });
  if (!filtered.length) {
    el.innerHTML = `<div class="panel-card muted">${cachedAuditRows.length ? 'No matching activity records.' : 'No audit records yet.'}</div>`;
    return;
  }
  const frag = document.createDocumentFragment();
  for (const row of filtered) {
    const div = document.createElement('div');
    div.className = 'audit-row';
    const dec = String(row.decision || 'allow').toLowerCase();
    const toneClass = !row.ok ? 'is-err' : (dec === 'deny' || dec === 'block' ? 'is-deny' : 'is-ok');
    div.innerHTML = `
      <div class="audit-head">
        <span class="audit-lead">
          <span class="audit-badge ${toneClass}">${escHtml(row.decision)}</span>
          <strong class="audit-kind">${escHtml(row.kind)}</strong>
          ${row.ok ? '' : '<span class="audit-badge is-err">err</span>'}
        </span>
        <span class="audit-ts">${escHtml(row.ts)}</span>
      </div>
      <div class="audit-summary"></div>
    `;
    div.querySelector('.audit-summary').textContent = row.summary || '';
    frag.appendChild(div);
  }
  el.appendChild(frag);
}

async function loadAudit() {
  const el = $('#audit-list');
  if (!el) return;
  try {
    const r = await apiFetch('/api/audit');
    if (!r.ok) {
      el.innerHTML = `<div class="panel-card muted">Could not load audit log (HTTP ${escHtml(r.status)}).</div>`;
      return;
    }
    const rows = await r.json().catch(() => []);
    cachedAuditRows = Array.isArray(rows) ? rows : [];
    renderAuditList();
  } catch (err) {
    el.innerHTML = `<div class="panel-card muted">Could not load audit log: ${escHtml(err.message)}</div>`;
  }
}

async function loadPluginsAndVault() {
  try {
    const [pRes, sRes] = await Promise.all([
      apiFetch('/api/plugins'),
      apiFetch('/api/secrets'),
    ]);
    if (!pRes.ok || !sRes.ok) return;
    const [pr, sr] = await Promise.all([
      pRes.json().catch(() => ({})),
      sRes.json().catch(() => ({})),
    ]);
    const sl = $('#secrets-list');
    sl.innerHTML = '';
    const handles = sr.handles || [];
    if (!handles.length) {
      sl.innerHTML = '<div class="muted">Vault is empty.</div>';
    } else {
      for (const h of handles) {
        const row = document.createElement('div');
        row.className = 'secret-row';
        const span = document.createElement('span');
        span.textContent = h;
        const del = document.createElement('button');
        del.className = 'btn-ghost';
        del.textContent = 'Revoke';
        del.onclick = async () => {
          del.disabled = true;
          try {
            const rest = h.replace(/^secret:\/\//, '');
            const slashIdx = rest.indexOf('/');
            const scope = slashIdx === -1 ? rest : rest.slice(0, slashIdx);
            const name = slashIdx === -1 ? '' : rest.slice(slashIdx + 1);
            const r = await apiFetch(`/api/secrets/${encodeURIComponent(scope)}/${encodeURIComponent(name)}`, { method: 'DELETE' });
            if (!r.ok) {
              const d = await r.json().catch(() => ({}));
              throw new Error(d.error || `HTTP ${r.status}`);
            }
            showToast(`Revoked ${h}.`, 'ok');
            loadPluginsAndVault();
            loadGateways();
          } catch (err) {
            del.disabled = false;
            showToast(`Failed to revoke secret: ${err.message}`, 'err');
          }
        };
        row.appendChild(span);
        row.appendChild(del);
        sl.appendChild(row);
      }
    }

    if (window.ModestyConnectors && typeof window.ModestyConnectors.refresh === 'function') {
      await window.ModestyConnectors.refresh();
    } else {
      const pl = $('#plugins-list');
      pl.innerHTML = '';
      const manifests = pr.manifests || [];
      const tools = pr.tools || [];
      if (!manifests.length && !tools.length) {
        pl.innerHTML = '<div class="muted">No MCP plugins installed in ~/.modesty/plugins yet.</div>';
      } else {
        for (const m of manifests) {
          const div = document.createElement('div');
          div.className = 'audit-row';
          div.innerHTML = `<div class="audit-head"><span>${escHtml(m.name)}</span><span>${m.enabled ? 'enabled' : 'disabled'}</span></div><div class="muted">scopes: ${escHtml((m.secret_scopes || []).join(', ') || 'none')}</div>`;
          pl.appendChild(div);
        }
        for (const t of tools) {
          const div = document.createElement('div');
          div.className = 'audit-row';
          div.innerHTML = `<div class="audit-head"><span>${escHtml(t.qualified_name)}</span></div><div class="muted">${escHtml(t.description || '')}</div>`;
          pl.appendChild(div);
        }
      }
    }
  } catch {}
}

async function saveSecretHandle() {
  const msg = $('#sec-msg');
  msg.textContent = 'Sealing…';
  try {
    const r = await apiFetch('/api/secrets', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        scope: $('#sec-scope').value,
        name: $('#sec-name').value,
        value: $('#sec-value').value,
      }),
    });
    const d = await r.json().catch(() => ({ ok: false }));
    if (r.ok && d.ok) {
      $('#sec-value').value = '';
      msg.textContent = `Sealed ${d.handle}`;
      loadPluginsAndVault();
      loadGateways();
    } else {
      msg.textContent = `⚠ ${d.error || `Failed (HTTP ${r.status})`}`;
    }
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

async function loadSettings() {
  try {
    const r = await apiFetch('/api/settings');
    if (!r.ok) return;
    const d = await r.json();
    const cfg = d.config || {};
    const pol = cfg.policy || {};
    defaultSystemPrompt = d.default_system_prompt || '';

    $('#set-git-rev').textContent = `git ${d.git_rev || 'dev'}`;
    $('#set-cfg-path').textContent = `Config: ${d.config_path || '~/.modesty/config.toml'}`;
    if (!window.SettingsShell?.isDirty('settings')) {
      $('#set-base-url').value = cfg.base_url || '';
      $('#set-model').value = cfg.model || '';
      if ($('#set-thinking-level')) $('#set-thinking-level').value = cfg.thinking_level || 'high';
      $('#set-tir-mode').value = cfg.tir_mode || 'kernel_merge';
      $('#set-cwd').value = cfg.cwd || '';
      $('#set-system-prompt').value = cfg.system_prompt || '';
    }

    if (!window.SettingsShell?.isDirty('approvals')) {
      $('#set-auto-approve').checked = Boolean(cfg.auto_approve);
      $('#set-auto-diff').checked = pol.auto_apply_verified_diff !== false;
      $('#set-pol-write').value = pol.write_file || 'confirm';
      $('#set-pol-exec').value = pol.exec_command || 'confirm';
      if ($('#set-pol-plugin-read')) $('#set-pol-plugin-read').value = pol.plugin_tool_read || 'auto';
      $('#set-pol-plugin').value = pol.plugin_tool || 'confirm';
      $('#set-pol-msg').value = pol.send_message || 'confirm';
      $('#set-workspaces').value = (pol.allowed_workspaces || []).join('\n');
      $('#set-deny-patterns').value = (pol.deny_command_patterns || []).join('\n');
    }
  } catch {}
}


/* ── Nous Portal usage (gateway snapshot collected on Omarchy) ─────────── */
function nousUsd(v) {
  return typeof v === 'number' && isFinite(v) ? `$${v.toFixed(2)}` : '-';
}
function nousNum(v) {
  return typeof v === 'number' && isFinite(v) ? v.toLocaleString('en-US') : '-';
}
async function loadNousUsage() {
  const body = $('#nous-body');
  if (!body) return;
  try {
    const r = await apiFetch('/api/nous/usage');
    if (!r.ok) throw new Error('http ' + r.status);
    const d = await r.json();
    const acct = d.account || {};
    if (d.available === false || acct.available === false) {
      $('#nous-fetched').textContent = 'unavailable';
      body.innerHTML = '<p class="card-sub">Nous usage is unavailable right now. The collector snapshot has not arrived yet.</p>';
      return;
    }
    const when = d.fetched_at ? new Date(d.fetched_at * 1000).toLocaleString() : '-';
    $('#nous-fetched').textContent = (d.stale ? 'stale · ' : '') + when;
    const rows = [];
    rows.push(`<div class="form-grid two-col">
      <label><span>Plan</span><div>${escHtml(acct.plan || '-')}${acct.monthly_charge_usd ? ` · ${nousUsd(acct.monthly_charge_usd)}/mo` : ''}</div></label>
      <label><span>Usable credits</span><div>${nousUsd(acct.total_usable_credits_usd)}</div></label>
      <label><span>Member spend (period)</span><div>${nousUsd(acct.member_spend_usd)}</div></label>
      <label><span>Renews</span><div>${acct.renews_at ? escHtml(String(acct.renews_at).slice(0, 10)) : '-'}</div></label>
    </div>`);
    for (const w of acct.windows || []) {
      const pct = Math.max(0, Math.min(100, Number(w.used_percent) || 0));
      rows.push(`<div class="nous-win-row">
        <div class="row-between"><span class="card-sub">${escHtml(w.label || w.id || 'Window')}</span><span class="nous-pct">${pct.toFixed(1)}% used</span></div>
        <div class="nous-bar-track"><div class="nous-bar-fill" style="width:${pct}%"></div></div>
      </div>`);
    }
    const models = (d.usage && d.usage.last_30d && d.usage.last_30d.length ? d.usage.last_30d : (d.usage || {}).all_time || []).slice(0, 5);
    if (models.length) {
      const period = d.usage.last_30d && d.usage.last_30d.length ? 'last 30 days' : 'all time';
      rows.push(`<div class="nous-models-head">Hermes calls by model (${period})</div>` +
        models.map(m => `<div class="row-between nous-model-row"><span>${escHtml(m.model)}</span><span class="card-sub">${nousNum(m.api_calls)} calls · ${nousNum((Number(m.input_tokens) || 0) + (Number(m.cache_read_tokens) || 0))} in · ${nousNum(m.output_tokens)} out</span></div>`).join(''));
    }
    body.innerHTML = rows.join('');
  } catch (e) {
    $('#nous-fetched').textContent = 'unavailable';
    body.innerHTML = '<p class="card-sub">Nous usage is unavailable right now.</p>';
  }
}

async function saveModelSettings() {
  const msg = $('#set-model-msg');
  msg.textContent = 'Saving…';
  try {
    const r = await apiFetch('/api/settings', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        base_url: $('#set-base-url').value,
        model: $('#set-model').value,
        thinking_level: $('#set-thinking-level')?.value || activeThinkingLevel,
        tir_mode: $('#set-tir-mode').value,
        cwd: $('#set-cwd').value,
        system_prompt: $('#set-system-prompt').value,
      }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok) {
      msg.textContent = `⚠ ${d.error || `Save failed (HTTP ${r.status})`}`;
      return;
    }
    await loadModels(true);
    msg.textContent = d.restart_needed
      ? 'Saved. Restart the gateway to use the new endpoint or tool setting.'
      : 'Saved';
    window.SettingsShell?.markSaved('settings');
    showToast(msg.textContent, 'success');
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

/* Auto-approve is a shortcut for these settings, so the page keeps them in step. */
const AUTO_APPROVE_SELECTS = ['#set-pol-write', '#set-pol-exec', '#set-pol-plugin'];

function showAutoApprove(enabled) {
  const [from, to] = enabled ? ['confirm', 'auto'] : ['auto', 'confirm'];
  for (const sel of AUTO_APPROVE_SELECTS.map((id) => $(id))) {
    if (sel && sel.value === from) sel.value = to;
  }
  showAutoApproveSwitch();
}

function showAutoApproveSwitch() {
  const chosen = AUTO_APPROVE_SELECTS.map((id) => $(id)?.value);
  const box = $('#set-auto-approve');
  if (box) box.checked = chosen.includes('auto') && !chosen.includes('confirm');
}

async function savePolicySettings() {
  const msg = $('#set-policy-msg');
  msg.textContent = 'Saving…';
  const splitLines = (s) => s.split('\n').map((x) => x.trim()).filter(Boolean);
  try {
    const r = await apiFetch('/api/settings', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        auto_approve: $('#set-auto-approve').checked,
        auto_apply_verified_diff: $('#set-auto-diff').checked,
        write_file: $('#set-pol-write').value,
        exec_command: $('#set-pol-exec').value,
        plugin_tool_read: $('#set-pol-plugin-read')?.value || 'auto',
        plugin_tool: $('#set-pol-plugin').value,
        send_message: $('#set-pol-msg').value,
        allowed_workspaces: splitLines($('#set-workspaces').value),
        deny_command_patterns: splitLines($('#set-deny-patterns').value),
      }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok) {
      msg.textContent = `⚠ ${d.error || `Save failed (HTTP ${r.status})`}`;
      return;
    }
    autoApproveEnabled = Boolean(d.auto_approve);
    renderAutoExecBtn();
    const setAuto = $('#set-auto-approve');
    if (setAuto) setAuto.checked = autoApproveEnabled;
    msg.textContent = 'Saved';
    window.SettingsShell?.markSaved('approvals');
    showToast('Permissions saved', 'success');
  } catch (err) {
    msg.textContent = `⚠ ${err.message}`;
  }
}

/* ── Legal & Licenses Card (Settings) ─────────────────────────────────── */

function openLegalExternalUrl(url) {
  if (!url) return;
  if (window.modestyDesktop && typeof window.modestyDesktop.openPath === 'function') {
    window.modestyDesktop.openPath(url).catch(() => {
      window.open(url, '_blank', 'noopener,noreferrer');
    });
  } else {
    window.open(url, '_blank', 'noopener,noreferrer');
  }
}

function mountLegalLicensesCard() {
  if (document.getElementById('legal-licenses-card')) return;
  const col = document.querySelector('#view-about .page-column');
  if (!col) return;

  const card = document.createElement('section');
  card.className = 'set-section legal-licenses-card';
  card.id = 'legal-licenses-card';
  card.setAttribute('aria-labelledby', 'legal-licenses-title');
  card.innerHTML = `
    <div class="card-head"><div><h3 id="legal-licenses-title">Legal and licenses</h3><div class="card-sub">481 crates and 6 fonts.</div></div></div>
    <div class="set-group">
    <div class="legal-links-grid">
      <a class="legal-link-key" href="https://onyxisystems.com/terms" target="_blank" rel="noopener noreferrer" data-legal-url="https://onyxisystems.com/terms">
        <span class="legal-link-label">Terms of Service</span>
        <span class="legal-link-url">onyxisystems.com/terms</span>
      </a>
      <a class="legal-link-key" href="https://onyxisystems.com/privacy" target="_blank" rel="noopener noreferrer" data-legal-url="https://onyxisystems.com/privacy">
        <span class="legal-link-label">Privacy Policy</span>
        <span class="legal-link-url">onyxisystems.com/privacy</span>
      </a>
      <a class="legal-link-key" href="https://onyxisystems.com/security" target="_blank" rel="noopener noreferrer" data-legal-url="https://onyxisystems.com/security">
        <span class="legal-link-label">Security and vulnerability disclosure</span>
        <span class="legal-link-url">onyxisystems.com/security (security@onyxisystems.com)</span>
      </a>
    </div>
    <div class="legal-disclaimer">
      <strong>AI Output Disclaimer:</strong> AI responses are generated probabilistically and may contain errors or omissions. Modesty outputs do not constitute licensed legal, tax, accounting, financial, or medical advice. Verify critical outputs independently.
    </div>
    <details class="legal-notices-disclosure" id="legal-notices-details">
      <summary class="legal-notices-summary">
        <span>Third-party notices and fonts</span>
        <span class="disclosure-chev" aria-hidden="true">&#9662;</span>
      </summary>
      <div class="legal-notices-body">
        <p><strong>Modesty Software:</strong> Copyright (c) 2026 Onyx Intelligence Systems LLC. Released under the MIT License.</p>
        <p><strong>Rust Dependencies (481 external crates):</strong> Audited against <code>deny.toml</code> v2. Includes 5 unmodified <strong>MPL-2.0</strong> crates (<code>cssparser</code>, <code>cssparser-macros</code>, <code>dtoa-short</code>, <code>option-ext</code>, <code>selectors</code>) with source available per MPL-2.0 Section 3.2.</p>
        <p><strong>Multi-License Elections:</strong> <code>r-efi</code> elects <code>MIT</code> or <code>Apache-2.0</code> (never <code>LGPL-2.1-or-later</code>); <code>ryu</code> elects <code>Apache-2.0</code> (never <code>BSL-1.0</code>). Additional permissive dependencies include <code>webpki-roots</code> (<code>CDLA-Permissive-2.0</code>), <code>target-lexicon</code> (<code>Apache-2.0 WITH LLVM-exception</code>), <code>foldhash</code> and <code>zlib-rs</code> (<code>Zlib</code>), and <code>Unicode-3.0</code> crates.</p>
        <p><strong>Local model:</strong> Setup downloads <a href="https://github.com/ggml-org/llama.cpp" target="_blank" rel="noopener noreferrer">llama.cpp</a> (<code>MIT</code>) from its official release, and the model you pick from Hugging Face: Qwen3.8 or Gemma 4 (both <code>Apache-2.0</code>). They are not part of the installer.</p>
        <p><strong>Bundled Fonts (6 SIL OFL 1.1 fonts):</strong></p>
        <ul class="legal-font-list">
          <li><strong>Chakra Petch</strong> (<code>ChakraPetch</code>): Copyright 2018 The Chakra Petch Project Authors</li>
          <li><strong>Fraunces</strong>: Copyright 2018 The Fraunces Project Authors</li>
          <li><strong>Nunito</strong>: Copyright 2014 The Nunito Project Authors</li>
          <li><strong>Lora</strong>: Copyright 2011 The Lora Project Authors (Reserved Font Name "Lora")</li>
          <li><strong>Karla</strong>: Copyright 2019 The Karla Project Authors</li>
          <li><strong>Atkinson Hyperlegible</strong> (<code>AtkinsonHyperlegible</code>): Copyright 2020 Braille Institute of America, Inc.</li>
        </ul>
      </div>
    </details>
    </div>
  `;

  card.addEventListener('click', (e) => {
    const link = e.target.closest('a[data-legal-url]');
    if (!link) return;
    if (window.modestyDesktop && typeof window.modestyDesktop.openPath === 'function') {
      e.preventDefault();
      openLegalExternalUrl(link.dataset.legalUrl);
    }
  });

  col.appendChild(card);
}

/* ── Settings Submenu Ergonomics (Memory KB meter, Audit filters, Plugin tabs) ── */
document.addEventListener('DOMContentLoaded', () => {
  $('#set-auto-approve')?.addEventListener('change', (e) => showAutoApprove(e.target.checked));
  for (const id of AUTO_APPROVE_SELECTS) $(id)?.addEventListener('change', showAutoApproveSwitch);
  mountLegalLicensesCard();
  window.SettingsShell?.onDiscard('settings', loadSettings);
  window.SettingsShell?.onDiscard('approvals', loadSettings);
  window.SettingsShell?.onDiscard('memory', loadMemory);
  const memTa = $('#mem-memory');
  if (memTa) {
    memTa.addEventListener('input', updateMemoryKbMeter);
    updateMemoryKbMeter();
  }
  document.addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's' && document.body.dataset.activeView === 'memory') {
      e.preventDefault();
      saveMemory();
    }
  });

  const auditSearch = $('#audit-search');
  if (auditSearch) auditSearch.addEventListener('input', renderAuditList);
  const auditBar = $('#audit-filter-bar');
  if (auditBar) {
    auditBar.addEventListener('click', (e) => {
      const btn = e.target.closest('[data-audit-filter]');
      if (!btn) return;
      activeAuditFilter = btn.dataset.auditFilter || 'all';
      auditBar.querySelectorAll('[data-audit-filter]').forEach((b) => b.classList.toggle('active', b === btn));
      renderAuditList();
    });
  }

  const plugTabs = $('#plugins-section-tabs');
  if (plugTabs) {
    plugTabs.addEventListener('click', (e) => {
      const btn = e.target.closest('[data-plugin-sec]');
      if (!btn) return;
      const sec = btn.dataset.pluginSec || 'all';
      plugTabs.querySelectorAll('[data-plugin-sec]').forEach((b) => b.classList.toggle('active', b === btn));
      const view = $('#view-plugins');
      if (!view) return;
      view.querySelectorAll('[data-plugin-group]').forEach((card) => {
        card.classList.toggle('hidden', sec !== 'all' && card.dataset.pluginGroup !== sec);
      });
    });
  }
});

