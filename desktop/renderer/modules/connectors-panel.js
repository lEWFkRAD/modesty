/* ==========================================================================
   Modesty Connectors Panel — 1-Click Browser OAuth + Vault Setup + Live Reload
   Zero-build classic script (works identically on Electron file:// & http://)
   ========================================================================== */
(function () {
  'use strict';

  const ICONS = {
    mail: '✉',
    cloudflare: '☁',
    stripe: '◈',
    github: '⌥',
    linear: '◩',
    slack: '#',
    notion: '◫',
    custom_http: '⇄',
    custom_stdio: '⌘',
  };

  let state = {
    catalog: [],
    installed: [],
    policy: { plugin_tool_read: 'auto', plugin_tool: 'confirm' },
    activeCategory: 'All',
    expandedPlugins: new Set(),
    modalMode: null, // 'template' | 'custom_http' | 'custom_stdio'
    modalTemplate: null,
    modalExisting: null,
    oauthPollTimer: null,
  };

  const esc = window.ModestyUtils.escHtml;
  const { resolveApiFetch, toast, requestJson, button: makeButton } = window.PanelShell;
  const api = resolveApiFetch;

  function afterConnectorChange() {
    if (typeof window.loadPluginsAndVault === 'function') window.loadPluginsAndVault();
  }

  function openBrowserUrl(url) {
    if (!url) return;
    if (window.modestyDesktop && typeof window.modestyDesktop.openPath === 'function') {
      window.modestyDesktop.openPath(url).catch(() => {
        window.open(url, '_blank', 'noopener,noreferrer');
      });
    } else {
      window.open(url, '_blank', 'noopener,noreferrer');
    }
  }

  function stopOAuthPolling() {
    if (state.oauthPollTimer) {
      clearInterval(state.oauthPollTimer);
      state.oauthPollTimer = null;
    }
  }

  function formatPolicyLabel(v) {
    if (v === 'auto') return 'Auto-allow';
    if (v === 'deny') return 'Blocked';
    return 'Ask first';
  }

  async function refresh() {
    const grid = document.getElementById('connectors-grid');
    if (!grid) return;
    try {
      const r = await api()('/api/connectors');
      if (!r.ok) return;
      const data = await r.json().catch(() => null);
      if (!data) return;
      state.catalog = Array.isArray(data.catalog) ? data.catalog : [];
      state.installed = Array.isArray(data.installed) ? data.installed : [];
      if (data.policy) state.policy = data.policy;
      renderPolicyBanner();
      renderCategories();
      renderCatalogGrid();
      renderInstalledPlugins();
    } catch (err) {
      grid.innerHTML = `<div class="muted">Could not load connectors: ${esc(err.message)}</div>`;
    }
  }

  function renderPolicyBanner() {
    const el = document.getElementById('connectors-policy-pill');
    if (!el) return;
    const rd = formatPolicyLabel(state.policy.plugin_tool_read || 'auto');
    const wr = formatPolicyLabel(state.policy.plugin_tool || 'confirm');
    el.innerHTML = `<span class="conn-badge conn-badge-read">READ: ${esc(rd)}</span> <span class="conn-badge conn-badge-write">WRITE: ${esc(wr)}</span>`;
  }

  function renderCategories() {
    const bar = document.getElementById('connectors-categories');
    if (!bar) return;
    const cats = ['All'];
    for (const c of state.catalog) {
      if (c.category && !cats.includes(c.category)) cats.push(c.category);
    }
    bar.innerHTML = '';
    for (const cat of cats) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'conn-cat-btn' + (state.activeCategory === cat ? ' active' : '');
      btn.textContent = cat;
      btn.onclick = () => {
        state.activeCategory = cat;
        renderCategories();
        renderCatalogGrid();
      };
      bar.appendChild(btn);
    }
  }

  function statusMeta(item) {
    if (item.connected) {
      return { cls: 'connected', text: `Connected · ${item.tool_count || 0} tools` };
    }
    if (item.installed && !item.enabled) {
      return { cls: 'disabled', text: 'Disabled' };
    }
    if (item.installed && item.last_error) {
      return { cls: 'error', text: 'Error' };
    }
    if (item.installed) {
      return { cls: 'pending', text: 'Disconnected' };
    }
    return { cls: 'idle', text: 'Not connected' };
  }

  function renderCatalogGrid() {
    const grid = document.getElementById('connectors-grid');
    if (!grid) return;
    grid.innerHTML = '';
    const list = state.catalog.filter(
      (c) => state.activeCategory === 'All' || c.category === state.activeCategory
    );
    for (const item of list) {
      const st = statusMeta(item);
      const card = document.createElement('div');
      card.className = `conn-card ${st.cls}`;
      const oauthBadge = item.oauth_supported
        ? `<span class="conn-badge conn-badge-oauth">${item.auth_mode === 'oauth' ? 'Signed in' : 'Browser Login'}</span>`
        : '';
      const rwHtml = item.connected
        ? `<div class="conn-rw-counts"><span class="conn-badge conn-badge-read">${item.read_only_count || 0} read</span><span class="conn-badge conn-badge-write">${item.write_count || 0} write</span>${oauthBadge}</div>`
        : (oauthBadge ? `<div class="conn-rw-counts">${oauthBadge}</div>` : '');
      const errHtml = item.last_error
        ? `<div class="conn-card-err" title="${esc(item.last_error)}">${esc(item.last_error)}</div>`
        : '';

      card.innerHTML = `
        <div class="conn-card-top"><div class="conn-ico">${esc(ICONS[item.id] || '⚡')}</div><div class="conn-card-title-wrap"><div class="conn-card-name">${esc(item.name)}</div><div class="conn-card-cat">${esc(item.category)}</div></div><span class="conn-status-pill ${st.cls}">${esc(st.text)}</span></div><div class="conn-card-tagline">${esc(item.tagline)}</div>
        ${rwHtml}
        ${errHtml}
        <div class="conn-card-actions"></div>
      `;

      const actions = card.querySelector('.conn-card-actions');

      if (!item.installed && item.oauth_supported) {
        actions.appendChild(makeButton({
          className: 'btn-primary conn-sm',
          text: `Sign in with ${item.name.split(' ')[0]}`,
          onClick: () => {
            openTemplateModal(item);
            document.getElementById('conn-oauth-hero-btn')?.click();
          },
        }));
        actions.appendChild(makeButton({ text: 'API Key', onClick: () => openTemplateModal(item) }));
      } else {
        actions.appendChild(makeButton({
          className: item.installed ? 'btn-ghost conn-sm' : 'btn-primary conn-sm',
          text: item.installed ? 'Configure' : 'Connect',
          onClick: () => openTemplateModal(item),
        }));
      }

      if (item.installed) {
        const testBtn = makeButton({ text: 'Test', onClick: () => runQuickTest(item.plugin_name, testBtn) });
        actions.appendChild(testBtn);
        const togBtn = makeButton({
          text: item.enabled ? 'Disable' : 'Enable',
          onClick: () => toggleConnector(item.plugin_name, !item.enabled, togBtn),
        });
        actions.appendChild(togBtn);
      }

      grid.appendChild(card);
    }
  }

  function renderInstalledPlugins() {
    const pl = document.getElementById('plugins-list');
    if (!pl) return;
    pl.innerHTML = '';
    if (!state.installed.length) {
      pl.innerHTML = '<div class="muted">No connectors or MCP plugins installed in ~/.modesty/plugins yet.</div>';
      return;
    }

    for (const p of state.installed) {
      const row = document.createElement('div');
      row.className = 'conn-installed-row';
      const st = statusMeta({
        installed: true,
        enabled: p.enabled,
        connected: p.connected,
        tool_count: p.tool_count,
        last_error: p.last_error,
      });
      const isExpanded = state.expandedPlugins.has(p.name);
      const transportLabel = p.transport === 'http' ? 'HTTP MCP' : 'Stdio MCP';
      const tools = Array.isArray(p.tools) ? p.tools : [];

      row.innerHTML = `
        <div class="conn-installed-head"><div class="conn-installed-meta"><span class="conn-installed-name">${esc(p.name)}</span><span class="conn-badge">${esc(transportLabel)}</span>
            ${p.oauth_connected ? '<span class="conn-badge conn-badge-oauth">OAuth</span>' : ''}
            <span class="conn-status-pill ${st.cls}">${esc(st.text)}</span>
            ${p.connected ? `<span class="conn-badge conn-badge-read">${p.read_only_count || 0}R</span><span class="conn-badge conn-badge-write">${p.write_count || 0}W</span>` : ''}
          </div><div class="conn-installed-btns"></div></div><div class="muted conn-installed-desc">${esc(p.description || '')}${p.secret_scopes && p.secret_scopes.length ? ` · scopes: ${esc(p.secret_scopes.join(', '))}` : ''}</div>
        ${p.last_error ? `<div class="conn-card-err">${esc(p.last_error)}</div>` : ''}
      `;

      const btns = row.querySelector('.conn-installed-btns');
      if (tools.length) {
        btns.appendChild(makeButton({
          text: isExpanded ? 'Hide tools' : `Tools (${tools.length})`,
          onClick: () => {
            if (state.expandedPlugins.has(p.name)) state.expandedPlugins.delete(p.name);
            else state.expandedPlugins.add(p.name);
            renderInstalledPlugins();
          },
        }));
      }

      const testBtn = makeButton({ text: 'Test', onClick: () => runQuickTest(p.name, testBtn) });
      btns.appendChild(testBtn);

      if (p.oauth_connected) {
        const refBtn = makeButton({ text: 'Refresh Token', onClick: () => refreshOAuthToken(p.name, refBtn) });
        btns.appendChild(refBtn);
      }

      const relBtn = makeButton({ text: 'Reload', onClick: () => reloadOne(p.name, relBtn) });
      btns.appendChild(relBtn);

      const togBtn = makeButton({
        text: p.enabled ? 'Disable' : 'Enable',
        onClick: () => toggleConnector(p.name, !p.enabled, togBtn),
      });
      btns.appendChild(togBtn);

      if (p.connector_id === 'custom_http' || p.connector_id === 'custom_stdio') {
        btns.appendChild(makeButton({ text: 'Edit', onClick: () => openCustomModal(p.connector_id, p) }));
      } else if (p.connector_id) {
        const tpl = state.catalog.find((c) => c.id === p.connector_id);
        if (tpl) btns.appendChild(makeButton({ text: 'Edit', onClick: () => openTemplateModal(tpl) }));
      }

      if (isExpanded && tools.length) {
        const listEl = document.createElement('div');
        listEl.className = 'conn-tool-list';
        for (const t of tools) {
          const tRow = document.createElement('div');
          tRow.className = 'conn-tool-item';
          tRow.innerHTML = `
            <span class="conn-badge ${t.read_only ? 'conn-badge-read' : 'conn-badge-write'}">${t.read_only ? 'READ' : 'WRITE'}</span><code class="conn-tool-name">${esc(t.name)}</code><span class="muted conn-tool-desc">${esc(t.description || '')}</span>
          `;
          listEl.appendChild(tRow);
        }
        row.appendChild(listEl);
      }

      pl.appendChild(row);
    }
  }

  async function runQuickTest(name, btn) {
    const prev = btn ? btn.textContent : '';
    if (btn) {
      btn.disabled = true;
      btn.textContent = 'Testing…';
    }
    try {
      const r = await requestJson(api(), `/api/connectors/${encodeURIComponent(name)}/test`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ run_health_tool: true }),
      });
      const d = r.data;
      if (r.ok && d.ok) {
        toast(`${name}: OK (${d.tool_count} tools · ${d.latency_ms}ms)`, 'ok');
      } else {
        const detail = d.error || d.health_output || `HTTP ${r.status}`;
        toast(`${name} test failed: ${String(detail).slice(0, 140)}`, 'err');
      }
      await refresh();
    } catch (err) {
      toast(`${name} test failed: ${err.message}`, 'err');
    } finally {
      if (btn) {
        btn.disabled = false;
        btn.textContent = prev;
      }
    }
  }

  async function refreshOAuthToken(name, btn) {
    if (btn) btn.disabled = true;
    try {
      const r = await requestJson(api(), `/api/connectors/${encodeURIComponent(name)}/refresh-token`, { method: 'POST' });
      const d = r.data;
      if (r.ok && d.ok) {
        toast(`Refreshed ${name} token (${d.tool_count || 0} tools).`, 'ok');
      } else {
        toast(`Refresh failed: ${d.error || r.text || `HTTP ${r.status}`}`, 'err');
      }
      await refresh();
    } catch (err) {
      toast(`Refresh failed: ${err.message}`, 'err');
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  async function toggleConnector(name, enabled, btn) {
    if (btn) btn.disabled = true;
    try {
      const r = await requestJson(api(), `/api/connectors/${encodeURIComponent(name)}/toggle`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ enabled }),
      });
      const d = r.data;
      if (r.ok && d.ok) {
        toast(`${name} ${enabled ? 'enabled & connected' : 'disabled'}.`, 'ok');
      } else {
        toast(`${name}: ${d.error || `HTTP ${r.status}`}`, 'err');
      }
      await refresh();
      afterConnectorChange();
    } catch (err) {
      toast(`Failed to toggle ${name}: ${err.message}`, 'err');
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  async function reloadOne(name, btn) {
    if (btn) btn.disabled = true;
    try {
      const r = await requestJson(api(), `/api/connectors/${encodeURIComponent(name)}/reload`, { method: 'POST' });
      const d = r.data;
      if (r.ok && d.ok) {
        toast(`Reloaded ${name} (${d.tool_count || 0} tools).`, 'ok');
      } else {
        toast(`Reload ${name} failed: ${d.error || `HTTP ${r.status}`}`, 'err');
      }
      await refresh();
    } catch (err) {
      toast(`Reload ${name} failed: ${err.message}`, 'err');
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  async function reloadAll(btn) {
    if (btn) btn.disabled = true;
    try {
      const r = await requestJson(api(), '/api/connectors/reload-all', { method: 'POST' });
      const d = r.data;
      if (r.ok && d.ok) {
        const okCount = (d.results || []).filter((x) => x.ok).length;
        toast(`Reloaded connectors (${okCount} active).`, 'ok');
      } else {
        toast('Failed to reload connectors.', 'err');
      }
      await refresh();
    } catch (err) {
      toast(`Reload failed: ${err.message}`, 'err');
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  // ── 1-Click Browser OAuth Flow ────────────────────────────────────────────

  async function startBrowserOAuth(payload, msgEl, triggerBtn) {
    stopOAuthPolling();
    if (triggerBtn) triggerBtn.disabled = true;
    msgEl.className = 'conn-modal-msg';
    msgEl.textContent = 'Preparing secure browser sign-in…';
    try {
      const r = await requestJson(api(), '/api/connectors/oauth/start', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      });
      const d = r.data;
      if (!r.ok || !d.authorize_url || !d.state) {
        msgEl.className = 'conn-modal-msg err';
        msgEl.textContent = `⚠ ${d.error || r.text || `HTTP ${r.status}`}`;
        if (triggerBtn) triggerBtn.disabled = false;
        return;
      }

      openBrowserUrl(d.authorize_url);
      msgEl.className = 'conn-modal-msg';
      msgEl.innerHTML = `Browser opened — click <strong>Allow</strong> to finish connecting <code>${esc(d.connector_name)}</code>. <button type="button" class="btn-ghost conn-sm" id="conn-reopen-oauth-btn" style="margin-left:6px">Open browser again ↗</button>`;
      const reopenBtn = document.getElementById('conn-reopen-oauth-btn');
      if (reopenBtn) reopenBtn.onclick = () => openBrowserUrl(d.authorize_url);

      const flowState = d.state;
      state.oauthPollTimer = setInterval(async () => {
        try {
          const sr = await api()(`/api/connectors/oauth/status/${encodeURIComponent(flowState)}`);
          if (!sr.ok) return;
          const sd = await sr.json().catch(() => ({}));
          if (sd.status === 'connected') {
            stopOAuthPolling();
            toast(`${sd.name || d.connector_name} connected (${sd.tool_count || 0} tools)!`, 'ok');
            closeModal();
            await refresh();
            afterConnectorChange();
          } else if (sd.status === 'error') {
            stopOAuthPolling();
            msgEl.className = 'conn-modal-msg err';
            msgEl.textContent = `⚠ Sign-in failed: ${sd.error || 'unknown error'}`;
            if (triggerBtn) triggerBtn.disabled = false;
            await refresh();
          } else if (sd.status === 'expired') {
            stopOAuthPolling();
            msgEl.className = 'conn-modal-msg err';
            msgEl.textContent = 'Sign-in session timed out. Click Sign in to try again.';
            if (triggerBtn) triggerBtn.disabled = false;
          }
        } catch {}
      }, 1200);
    } catch (err) {
      msgEl.className = 'conn-modal-msg err';
      msgEl.textContent = `⚠ ${err.message}`;
      if (triggerBtn) triggerBtn.disabled = false;
    }
  }

  // ── Setup Modal ───────────────────────────────────────────────────────────

  function openTemplateModal(tpl) {
    stopOAuthPolling();
    state.modalMode = 'template';
    state.modalTemplate = tpl;
    state.modalExisting = state.installed.find((p) => p.name === tpl.plugin_name) || null;
    renderModal();
  }

  function openCustomModal(kind, existing) {
    stopOAuthPolling();
    state.modalMode = kind === 'custom_stdio' ? 'custom_stdio' : 'custom_http';
    state.modalTemplate = null;
    state.modalExisting = existing || null;
    renderModal();
  }

  function closeModal() {
    stopOAuthPolling();
    const bd = document.getElementById('connector-modal-backdrop');
    if (bd) bd.classList.add('hidden');
  }

  function buildFootLeft(name, msgEl) {
    const leftActs = document.createElement('div');
    leftActs.className = 'conn-foot-left';
    if (!name) return leftActs;
    leftActs.appendChild(makeButton({
      className: 'btn-ghost conn-danger',
      text: 'Remove',
      onClick: () => deleteFromModal(name, msgEl),
    }));
    const revokeLbl = document.createElement('label');
    revokeLbl.className = 'conn-inline-check';
    revokeLbl.innerHTML = '<input type="checkbox" id="conn-revoke-secrets" /> <span>Also revoke vault secrets</span>';
    leftActs.appendChild(revokeLbl);
    return leftActs;
  }

  function buildFootRight(extraButton, saveBtn) {
    const rightActs = document.createElement('div');
    rightActs.className = 'conn-foot-right';
    rightActs.appendChild(makeButton({ className: 'btn-ghost', text: 'Cancel', onClick: closeModal }));
    if (extraButton) rightActs.appendChild(extraButton);
    if (saveBtn) rightActs.appendChild(saveBtn);
    return rightActs;
  }

  async function installAndConnect(payload, { msgEl, btn, busyText, successPrefix }) {
    btn.disabled = true;
    msgEl.className = 'conn-modal-msg';
    msgEl.textContent = busyText;
    try {
      const r = await requestJson(api(), '/api/connectors/install', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      });
      const d = r.data;
      if (!r.ok) {
        msgEl.className = 'conn-modal-msg err';
        msgEl.textContent = `⚠ ${d.error || r.text || `HTTP ${r.status}`}`;
        return;
      }
      await refresh();
      afterConnectorChange();
      if (d.connected) {
        toast(`${successPrefix} (${d.tool_count || 0} tools).`, 'ok');
        closeModal();
      } else {
        msgEl.className = 'conn-modal-msg err';
        msgEl.textContent = `Saved manifest, but handshake failed: ${d.error || 'unknown error'}`;
      }
    } catch (err) {
      msgEl.className = 'conn-modal-msg err';
      msgEl.textContent = `⚠ ${err.message}`;
    } finally {
      btn.disabled = false;
    }
  }

  function renderModal() {
    const bd = document.getElementById('connector-modal-backdrop');
    const body = document.getElementById('connector-modal-body');
    const title = document.getElementById('connector-modal-title');
    const sub = document.getElementById('connector-modal-sub');
    const foot = document.getElementById('connector-modal-foot');
    if (!bd || !body || !title || !foot) return;

    bd.classList.remove('hidden');
    body.innerHTML = '';
    foot.innerHTML = '';

    const msgEl = document.createElement('div');
    msgEl.className = 'conn-modal-msg';
    msgEl.id = 'conn-modal-msg';

    if (state.modalMode === 'template' && state.modalTemplate) {
      const tpl = state.modalTemplate;
      title.textContent = `${ICONS[tpl.id] || '⚡'} ${tpl.name}`;
      if (sub) sub.textContent = tpl.description;

      // 1-Click Browser Sign-In Hero (for OAuth-capable connectors)
      if (tpl.oauth_supported) {
        const hero = document.createElement('div');
        hero.className = 'conn-oauth-hero';
        const shortName = tpl.name.split(' ')[0];
        hero.innerHTML = `
          <div class="conn-oauth-hero-text"><strong>Sign in with ${esc(shortName)} in your browser</strong><div class="muted">No API keys to copy. Click Allow on ${esc(shortName)}'s login page and Modesty seals the token in <code>vault.enc</code> automatically.</div></div><button type="button" class="btn-primary" id="conn-oauth-hero-btn">${tpl.auth_mode === 'oauth' ? `Re-sign in with ${esc(shortName)}` : `Sign in with ${esc(shortName)} ↗`}</button>
        `;
        body.appendChild(hero);
        const heroBtn = hero.querySelector('#conn-oauth-hero-btn');
        heroBtn.onclick = () =>
          startBrowserOAuth(
            { connector_id: tpl.id, name: tpl.plugin_name || tpl.id },
            msgEl,
            heroBtn
          );
      }

      // 1-Click GitHub CLI Import Hero
      if (tpl.id === 'github') {
        const ghHero = document.createElement('div');
        ghHero.className = 'conn-oauth-hero';
        ghHero.innerHTML = `
          <div class="conn-oauth-hero-text"><strong>1-Click Connect via GitHub CLI (<code>gh</code>)</strong><div class="muted">Imports your existing local <code>gh</code> login straight into <code>vault.enc</code> — no copy/pasting tokens.</div></div><button type="button" class="btn-primary" id="conn-gh-import-btn">Import from gh CLI</button>
        `;
        body.appendChild(ghHero);
        const ghBtn = ghHero.querySelector('#conn-gh-import-btn');
        ghBtn.onclick = async () => {
          ghBtn.disabled = true;
          msgEl.className = 'conn-modal-msg';
          msgEl.textContent = 'Importing GitHub CLI credentials…';
          try {
            const r = await requestJson(api(), '/api/connectors/github/import-gh', { method: 'POST' });
            const d = r.data;
            if (r.ok && d.ok) {
              toast(`GitHub connected${d.owner ? ` as ${d.owner}` : ''} (${d.tool_count || 0} tools).`, 'ok');
              closeModal();
              await refresh();
              afterConnectorChange();
            } else {
              msgEl.className = 'conn-modal-msg err';
              msgEl.textContent = `⚠ ${d.error || r.text || `HTTP ${r.status}`}`;
            }
          } catch (err) {
            msgEl.className = 'conn-modal-msg err';
            msgEl.textContent = `⚠ ${err.message}`;
          } finally {
            ghBtn.disabled = false;
          }
        };
      }

      // Divider when a 1-click hero is shown above the manual token form
      if (tpl.oauth_supported || tpl.id === 'github') {
        const div = document.createElement('div');
        div.className = 'conn-divider';
        div.innerHTML = '<span>Or connect manually with an API key</span>';
        body.appendChild(div);
      }

      // Quick helper link bar (Open Token / App Password Page)
      let helpLinkBtn = null;
      if (tpl.docs_hint || tpl.token_help_url) {
        const hint = document.createElement('div');
        hint.className = 'conn-docs-hint conn-docs-row';
        const txt = document.createElement('span');
        txt.textContent = tpl.docs_hint || '';
        hint.appendChild(txt);
        if (tpl.token_help_url) {
          helpLinkBtn = document.createElement('button');
          helpLinkBtn.type = 'button';
          helpLinkBtn.className = 'btn-ghost conn-sm';
          helpLinkBtn.textContent = tpl.id === 'mail' ? 'Open App Passwords ↗' : 'Get Token ↗';
          helpLinkBtn.dataset.helpUrl = tpl.token_help_url;
          helpLinkBtn.onclick = () => openBrowserUrl(helpLinkBtn.dataset.helpUrl);
          hint.appendChild(helpLinkBtn);
        }
        body.appendChild(hint);
      }

      if (tpl.presets && tpl.presets.length) {
        const pWrap = document.createElement('div');
        pWrap.className = 'conn-presets-bar';
        const lbl = document.createElement('span');
        lbl.className = 'muted';
        lbl.textContent = 'Provider preset:';
        pWrap.appendChild(lbl);
        for (const p of tpl.presets) {
          const pb = document.createElement('button');
          pb.type = 'button';
          pb.className = 'btn-ghost conn-sm';
          pb.textContent = p.label;
          pb.onclick = () => {
            for (const [k, v] of Object.entries(p.values || {})) {
              const inp = body.querySelector(`[data-field-key="${CSS.escape(k)}"]`);
              if (inp) inp.value = v;
            }
            if (helpLinkBtn && p.help_url) {
              helpLinkBtn.dataset.helpUrl = p.help_url;
              helpLinkBtn.textContent = `Open ${p.label} App Passwords ↗`;
            }
          };
          pWrap.appendChild(pb);
        }
        body.appendChild(pWrap);
      }

      const grid = document.createElement('div');
      grid.className = 'form-grid two-col';
      for (const f of tpl.fields || []) {
        const label = document.createElement('label');
        const isSecret = f.kind === 'secret';
        const alreadySaved = isSecret && Boolean((tpl.secrets_configured || {})[f.key]);
        const curVal = !isSecret ? ((tpl.config_values || {})[f.key] ?? f.default_value ?? '') : '';
        label.innerHTML = `<span>${esc(f.label)}${f.required ? ' *' : ''}${alreadySaved ? ' <em class="conn-saved-tag">saved in vault</em>' : ''}</span>`;
        let ctrl;
        if (f.kind === 'select' && f.options && f.options.length) {
          ctrl = document.createElement('select');
          for (const opt of f.options) {
            const o = document.createElement('option');
            o.value = opt;
            o.textContent = opt;
            if (curVal === opt) o.selected = true;
            ctrl.appendChild(o);
          }
        } else {
          ctrl = document.createElement('input');
          ctrl.type = isSecret ? 'password' : (f.kind === 'number' ? 'number' : 'text');
          ctrl.value = curVal;
          ctrl.placeholder = alreadySaved ? 'Leave blank to keep saved secret' : (f.placeholder || '');
          if (isSecret) ctrl.autocomplete = 'new-password';
        }
        ctrl.dataset.fieldKey = f.key;
        ctrl.dataset.fieldKind = f.kind;
        label.appendChild(ctrl);
        if (f.help) {
          const small = document.createElement('small');
          small.className = 'muted';
          small.textContent = f.help;
          label.appendChild(small);
        }
        grid.appendChild(label);
      }
      body.appendChild(grid);
      body.appendChild(msgEl);

      const saveBtn = makeButton({
        className: tpl.oauth_supported ? 'btn-ghost' : 'btn-primary',
        text: tpl.installed ? 'Save API Key & Reconnect' : 'Save API Key & Connect',
        onClick: () => saveTemplateFromModal(tpl, body, msgEl, saveBtn),
      });
      foot.appendChild(buildFootLeft(tpl.installed ? tpl.plugin_name : null, msgEl));
      foot.appendChild(buildFootRight(null, saveBtn));
      return;
    }

    // Custom HTTP or Stdio MCP Modal
    const isHttp = state.modalMode === 'custom_http';
    const ex = state.modalExisting;
    title.textContent = ex ? `Edit Custom MCP · ${ex.name}` : 'Add Custom MCP Connector';
    if (sub) {
      sub.textContent = 'Connect any Streamable HTTP MCP endpoint (with 1-click Browser OAuth or API token) or local stdio MCP server.';
    }

    const modeTabs = document.createElement('div');
    modeTabs.className = 'conn-presets-bar';
    for (const [mId, mLbl] of [['custom_http', 'Streamable HTTP MCP'], ['custom_stdio', 'Local Stdio MCP']]) {
      const tb = document.createElement('button');
      tb.type = 'button';
      tb.className = 'conn-cat-btn' + (state.modalMode === mId ? ' active' : '');
      tb.textContent = mLbl;
      tb.disabled = Boolean(ex);
      tb.onclick = () => {
        state.modalMode = mId;
        renderModal();
      };
      modeTabs.appendChild(tb);
    }
    body.appendChild(modeTabs);

    const grid = document.createElement('div');
    grid.className = 'form-grid two-col';
    const nameVal = ex ? ex.name : '';
    const descVal = ex ? (ex.description || '') : '';
    const roVal = ex ? (ex.read_only_tools || []).join(', ') : '';

    if (isHttp) {
      const urlVal = ex ? (ex.url || '') : '';
      grid.innerHTML = `
        <label><span>Connector Name *</span><input type="text" id="cust-name" value="${esc(nameVal)}" ${ex ? 'readonly' : ''} placeholder="e.g. vercel, sentry, supabase" /></label><label><span>Description</span><input type="text" id="cust-desc" value="${esc(descVal)}" placeholder="Short summary" /></label><label style="grid-column:1 / -1"><span>MCP Endpoint URL *</span><input type="text" id="cust-url" value="${esc(urlVal)}" placeholder="https://mcp.example.com/mcp" /></label><label><span>Auth Header Name</span><input type="text" id="cust-auth-hdr" value="Authorization" /></label><label><span>Auth Prefix</span><input type="text" id="cust-auth-prefix" value="Bearer " /></label><label style="grid-column:1 / -1"><span>API Token (optional if using Browser OAuth)</span><input type="password" id="cust-auth-tok" autocomplete="new-password" placeholder="${ex ? 'Leave blank to keep existing token' : 'Paste API token or click Sign in via Browser below…'}" /></label><label style="grid-column:1 / -1"><span>Explicit Read-Only Tools (optional, comma-separated)</span><input type="text" id="cust-ro-tools" value="${esc(roVal)}" placeholder="e.g. list_items, get_status (server annotations.readOnlyHint is also respected)" /></label>
      `;
    } else {
      const cmdVal = ex ? (ex.command || '') : '/usr/bin/python3';
      const argsVal = ex ? (ex.args || []).join('\n') : '';
      const cwdVal = ex ? (ex.cwd || '') : '';
      grid.innerHTML = `
        <label><span>Connector Name *</span><input type="text" id="cust-name" value="${esc(nameVal)}" ${ex ? 'readonly' : ''} placeholder="e.g. my-tool" /></label><label><span>Description</span><input type="text" id="cust-desc" value="${esc(descVal)}" placeholder="Short summary" /></label><label><span>Command *</span><input type="text" id="cust-cmd" value="${esc(cmdVal)}" placeholder="/usr/bin/python3 or npx" /></label><label><span>Working Directory (optional)</span><input type="text" id="cust-cwd" value="${esc(cwdVal)}" placeholder="~/my-mcp" /></label><label style="grid-column:1 / -1"><span>Arguments (one per line)</span><textarea id="cust-args" rows="3" class="settings-textarea" placeholder="/path/to/server.py">${esc(argsVal)}</textarea></label><label style="grid-column:1 / -1"><span>Secret Env Vars (KEY=value, one per line — sealed in vault.enc)</span><textarea id="cust-secrets" rows="2" class="settings-textarea" placeholder="MY_API_KEY=sk_..."></textarea></label><label style="grid-column:1 / -1"><span>Explicit Read-Only Tools (optional, comma-separated)</span><input type="text" id="cust-ro-tools" value="${esc(roVal)}" placeholder="e.g. list_items, search" /></label>
      `;
    }
    body.appendChild(grid);
    body.appendChild(msgEl);

    let oauthBtn = null;
    if (isHttp) {
      oauthBtn = makeButton({
        className: 'btn-primary',
        text: 'Sign in via Browser ↗',
        onClick: () => {
          const name = (body.querySelector('#cust-name')?.value || '').trim();
          const url = (body.querySelector('#cust-url')?.value || '').trim();
          const description = (body.querySelector('#cust-desc')?.value || '').trim();
          if (!name || !url) {
            msgEl.className = 'conn-modal-msg err';
            msgEl.textContent = 'Enter a connector name and HTTPS MCP URL first.';
            return;
          }
          startBrowserOAuth(
            { connector_id: 'custom_http', name, mcp_url: url, description },
            msgEl,
            oauthBtn
          );
        },
      });
    }

    const saveBtn = makeButton({
      className: isHttp ? 'btn-ghost' : 'btn-primary',
      text: ex ? 'Save & Reconnect' : 'Install & Connect',
      onClick: () => saveCustomFromModal(isHttp, body, msgEl, saveBtn),
    });
    foot.appendChild(buildFootLeft(ex ? ex.name : null, msgEl));
    foot.appendChild(buildFootRight(oauthBtn, saveBtn));
  }

  async function saveTemplateFromModal(tpl, body, msgEl, btn) {
    const config = {};
    const secrets = {};
    for (const ctrl of body.querySelectorAll('[data-field-key]')) {
      const k = ctrl.dataset.fieldKey;
      const kind = ctrl.dataset.fieldKind;
      if (kind === 'secret') {
        if (ctrl.value.trim()) secrets[k] = ctrl.value.trim();
      } else {
        config[k] = ctrl.value.trim();
      }
    }
    await installAndConnect({
      connector_id: tpl.id,
      name: tpl.plugin_name || tpl.id,
      enabled: true,
      config,
      secrets,
    }, {
      msgEl,
      btn,
      busyText: 'Sealing credentials & connecting…',
      successPrefix: `${tpl.name} connected`,
    });
  }

  async function saveCustomFromModal(isHttp, body, msgEl, btn) {
    const name = (body.querySelector('#cust-name')?.value || '').trim();
    const description = (body.querySelector('#cust-desc')?.value || '').trim();
    const roRaw = (body.querySelector('#cust-ro-tools')?.value || '').trim();
    const read_only_tools = roRaw ? roRaw.split(',').map((s) => s.trim()).filter(Boolean) : [];
    const payload = {
      connector_id: isHttp ? 'custom_http' : 'custom_stdio',
      name,
      description,
      enabled: true,
      read_only_tools,
    };
    if (isHttp) {
      payload.url = (body.querySelector('#cust-url')?.value || '').trim();
      payload.auth_header = (body.querySelector('#cust-auth-hdr')?.value || 'Authorization').trim();
      payload.auth_prefix = body.querySelector('#cust-auth-prefix')?.value ?? 'Bearer ';
      const tok = (body.querySelector('#cust-auth-tok')?.value || '').trim();
      if (tok) payload.auth_token = tok;
    } else {
      payload.command = (body.querySelector('#cust-cmd')?.value || '').trim();
      payload.cwd = (body.querySelector('#cust-cwd')?.value || '').trim() || null;
      payload.args = (body.querySelector('#cust-args')?.value || '')
        .split('\n')
        .map((s) => s.trim())
        .filter(Boolean);
      const secrets = {};
      for (const line of (body.querySelector('#cust-secrets')?.value || '').split('\n')) {
        const idx = line.indexOf('=');
        if (idx > 0) {
          const k = line.slice(0, idx).trim();
          const v = line.slice(idx + 1).trim();
          if (k && v) secrets[k] = v;
        }
      }
      payload.secrets = secrets;
    }

    await installAndConnect(payload, {
      msgEl,
      btn,
      busyText: 'Installing & connecting…',
      successPrefix: `Connected ${name}`,
    });
  }

  async function deleteFromModal(name, msgEl) {
    const revoke = Boolean(document.getElementById('conn-revoke-secrets')?.checked);
    msgEl.textContent = 'Removing connector…';
    try {
      const r = await requestJson(
        api(),
        `/api/connectors/${encodeURIComponent(name)}?revoke_secrets=${revoke ? 'true' : 'false'}`,
        { method: 'DELETE' }
      );
      if (!r.ok) {
        msgEl.className = 'conn-modal-msg err';
        msgEl.textContent = `⚠ ${r.text || `HTTP ${r.status}`}`;
        return;
      }
      toast(`Removed connector ${name}.`, 'ok');
      closeModal();
      await refresh();
      afterConnectorChange();
    } catch (err) {
      msgEl.className = 'conn-modal-msg err';
      msgEl.textContent = `⚠ ${err.message}`;
    }
  }

  function bindStaticButtons() {
    const addCustom = document.getElementById('btn-add-custom-connector');
    if (addCustom) addCustom.onclick = () => openCustomModal('custom_http', null);

    const reloadAllBtn = document.getElementById('btn-reload-all-connectors');
    if (reloadAllBtn) reloadAllBtn.onclick = () => reloadAll(reloadAllBtn);

    const closeBtn = document.getElementById('connector-modal-close');
    if (closeBtn) closeBtn.onclick = closeModal;

    const bd = document.getElementById('connector-modal-backdrop');
    if (bd) {
      bd.addEventListener('click', (e) => {
        if (e.target === bd) closeModal();
      });
    }
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') closeModal();
    });
  }

  window.ModestyConnectors = {
    refresh,
    openTemplateModal,
    openCustomModal,
    closeModal,
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', bindStaticButtons);
  } else {
    bindStaticButtons();
  }
})();
