/* ==========================================================================
   Modesty Updates Panel — Launch Auto-Check Banner + Settings Updater
   Zero-build classic script (works on Electron file:// & gateway http://)
   ========================================================================== */
(function () {
  'use strict';

  const DISMISS_KEY = 'modesty_dismissed_update_sig';
  const CHANNEL_KEY = 'modesty_update_channel';

  const state = {
    host: null,
    desktopVersion: '0.1.0',
    desktopPlatform: 'desktop',
    serverPlatform: 'server',
    serverVersion: '—',
    channel: 'stable',
    checking: false,
    installing: false,
    desktopCheck: null,
    serverCheck: null,
    release: null,
    lastError: '',
    lastCheckedAt: null,
  };

  const { $, escHtml: esc } = window.ModestyUtils;
  const { formatBytes, copyText, openExternalUrl } = window.PanelShell;
  const LOOK_AGAIN_MS = 6 * 60 * 60 * 1000;

  // A public release this computer can install by hand. A computer with its own source of
  // versions gets those instead.
  function newRelease() {
    return state.desktopCheck?.update_available || state.serverCheck?.update_available
      ? null
      : state.release?.new_version || null;
  }

  // The steps differ with how this copy came onto the computer.
  function releaseSteps(release) {
    switch (release.how) {
      case 'mac_app': return 'Open the downloaded file. Then close Modesty and drag the new one to Applications, over the old one.';
      case 'debian_package': return 'Download the package. Then open a terminal in the download folder and type:';
      default: return 'Open a terminal and type:';
    }
  }

  // Only the Modesty on this computer can say how this computer gets a new version.
  function onThisComputer() {
    try {
      return ['127.0.0.1', 'localhost', '[::1]'].includes(new URL(state.host?.getApi?.()).hostname);
    } catch { return false; }
  }

  function activeUpdates() {
    const out = [];
    if (state.desktopCheck?.update_available && state.desktopCheck?.latest) {
      out.push({ kind: 'desktop', label: 'Desktop', latest: state.desktopCheck.latest });
    }
    if (state.serverCheck?.update_available && state.serverCheck?.latest) {
      out.push({ kind: 'server', label: 'Server', latest: state.serverCheck.latest });
    }
    return out;
  }

  function updateSignature(items) {
    return items.map((i) => `${i.kind}:${i.latest.version}:${i.latest.channel || 'stable'}`).join('|');
  }

  function renderBanner() {
    const banner = $('#update-available-banner');
    const badge = $('#sidebar-update-badge');
    const items = activeUpdates();
    const release = newRelease();

    if (badge) {
      badge.textContent = String(items.length || 1);
      badge.classList.toggle('hidden', items.length === 0 && !release);
    }

    if (!banner) return;
    if (release) {
      renderReleaseBanner(banner, release);
      return;
    }
    banner.classList.remove('calm');
    const sig = updateSignature(items);
    const dismissed = localStorage.getItem(DISMISS_KEY) || '';
    if (items.length === 0 || (sig && sig === dismissed)) {
      banner.classList.add('hidden');
      banner.innerHTML = '';
      return;
    }

    const primary = items[0];
    const summary = items.map((i) => `${i.label} v${i.latest.version}`).join(' · ');
    const notes = primary.latest.release_notes
      ? ` — ${primary.latest.release_notes.split('\n')[0].slice(0, 120)}`
      : '';

    banner.innerHTML = `
      <span class="upd-banner-dot" aria-hidden="true"></span><span class="upd-banner-text"><strong>Update available:</strong> ${esc(summary)}${esc(notes)}</span><button type="button" class="btn-primary upd-banner-btn" id="upd-banner-install">Install Update</button><button type="button" class="btn-ghost upd-banner-btn" id="upd-banner-details">Details</button><button type="button" class="icon-btn upd-banner-dismiss" id="upd-banner-dismiss" title="Dismiss" aria-label="Dismiss update banner">✕</button>
    `;
    banner.classList.remove('hidden');

    $('#upd-banner-install')?.addEventListener('click', () => installUpdate(primary.kind, primary.latest));
    $('#upd-banner-details')?.addEventListener('click', showDetails);
    $('#upd-banner-dismiss')?.addEventListener('click', () => dismissBanner(banner, sig));
  }

  function showDetails() {
    state.host?.switchView?.('about');
    document.getElementById('updates-settings-card')?.scrollIntoView({ behavior: 'smooth', block: 'center' });
  }

  function dismissBanner(banner, sig) {
    try { localStorage.setItem(DISMISS_KEY, sig); } catch {}
    banner.classList.add('hidden');
  }

  function renderReleaseBanner(banner, release) {
    const sig = `release:${release.version}`;
    if (localStorage.getItem(DISMISS_KEY) === sig) {
      banner.classList.add('hidden');
      banner.innerHTML = '';
      return;
    }
    banner.innerHTML = `
      <span class="upd-banner-dot" aria-hidden="true"></span><span class="upd-banner-text"><strong>Modesty ${esc(release.version)} is out.</strong> You have ${esc(state.release.current_version)}.</span><button type="button" class="btn-primary upd-banner-btn" id="upd-banner-how">How to update</button><button type="button" class="icon-btn upd-banner-dismiss" id="upd-banner-dismiss" title="Dismiss" aria-label="Dismiss update banner">✕</button>
    `;
    banner.classList.add('calm');
    banner.classList.remove('hidden');
    // The steps are in view then, so the line has done its work.
    $('#upd-banner-how')?.addEventListener('click', () => {
      banner.classList.add('hidden');
      showDetails();
    });
    $('#upd-banner-dismiss')?.addEventListener('click', () => dismissBanner(banner, sig));
  }

  function renderReleaseSteps(detail, release) {
    detail.innerHTML = `
      <div class="upd-release-row calm"><div class="upd-release-head"><strong>Modesty ${esc(release.version)}</strong><span class="updates-head-actions"><button type="button" class="btn-ghost" id="upd-release-page">What is new</button>${release.download_url ? '<button type="button" class="btn-primary" id="upd-release-download">Download</button>' : ''}</span></div>
        <div class="upd-release-notes">${esc(releaseSteps(release))}</div>
        ${release.command ? `<div class="upd-command"><code>${esc(release.command)}</code><button type="button" class="btn-ghost" id="upd-release-copy">Copy</button></div>` : ''}
        <div class="upd-ok-note">Your chats and settings stay.${release.how === 'mac_app' ? '' : ' Close Modesty afterwards and open it again.'}</div>
      </div>
    `;
    detail.classList.remove('hidden');
    $('#upd-release-page')?.addEventListener('click', () => openExternalUrl(release.page_url));
    $('#upd-release-download')?.addEventListener('click', () => openExternalUrl(release.download_url));
    $('#upd-release-copy')?.addEventListener('click', async () => {
      state.host?.showToast?.(await copyText(release.command) ? 'Copied.' : 'Copying did not work.');
    });
  }

  function renderSettingsCard() {
    const dVer = $('#upd-desktop-ver');
    const sVer = $('#upd-server-ver');
    const pill = $('#upd-status-pill');
    const detail = $('#upd-detail-box');
    const checkBtn = $('#upd-check-btn');
    const desktopBtn = $('#upd-install-desktop-btn');
    const serverBtn = $('#upd-install-server-btn');

    if (dVer) dVer.textContent = `v${state.desktopVersion}`;
    if (sVer) sVer.textContent = state.serverVersion.startsWith('v') || state.serverVersion === '—'
      ? state.serverVersion
      : `v${state.serverVersion}`;
    if (checkBtn) {
      checkBtn.disabled = state.checking || state.installing;
      checkBtn.textContent = state.checking ? 'Checking…' : 'Check for updates';
    }

    const lookRow = $('#upd-look-row');
    const look = $('#upd-look');
    if (lookRow) lookRow.classList.toggle('hidden', !state.release || state.release.managed);
    if (look && state.release) look.checked = state.release.enabled;

    const items = activeUpdates();
    const release = newRelease();
    if (pill) {
      pill.className = 'updates-status-pill';
      if (state.checking) {
        pill.textContent = 'Checking…';
      } else if (state.lastError) {
        pill.textContent = 'Check failed';
        pill.classList.add('err');
      } else if (items.length > 0) {
        pill.textContent = `${items.length} update${items.length > 1 ? 's' : ''} available`;
        pill.classList.add('avail');
      } else if (release) {
        pill.textContent = `${release.version} is out`;
        pill.classList.add('avail');
      } else if (state.release && !state.release.managed && !state.release.checked_at) {
        pill.textContent = 'Not checked';
      } else if (state.lastCheckedAt) {
        pill.textContent = 'Up to date';
        pill.classList.add('ok');
      } else {
        pill.textContent = 'Not checked';
      }
    }

    if (desktopBtn) {
      const hasDesk = Boolean(state.desktopCheck?.update_available && state.desktopCheck?.latest);
      desktopBtn.classList.toggle('hidden', !hasDesk);
      desktopBtn.disabled = state.installing;
      if (hasDesk) {
        desktopBtn.textContent = `Install Desktop v${state.desktopCheck.latest.version}`;
      }
    }
    if (serverBtn) {
      const hasSrv = Boolean(state.serverCheck?.update_available && state.serverCheck?.latest);
      serverBtn.classList.toggle('hidden', !hasSrv);
      serverBtn.disabled = state.installing;
      if (hasSrv) {
        serverBtn.textContent = `Install Server v${state.serverCheck.latest.version}`;
      }
    }

    if (detail) {
      if (state.lastError) {
        detail.innerHTML = `<div class="upd-err">${esc(state.lastError)}</div>`;
        detail.classList.remove('hidden');
      } else if (items.length > 0) {
        detail.innerHTML = items.map(({ label, latest }) => {
          const sizeStr = formatBytes(latest.bytes);
          const shaShort = latest.sha256 ? `SHA-256 ${latest.sha256.slice(0, 12)}…` : '';
          const meta = [latest.channel, sizeStr, shaShort].filter(Boolean).join(' · ');
          return `
            <div class="upd-release-row"><div class="upd-release-head"><strong>${esc(label)} v${esc(latest.version)}</strong><span class="upd-release-meta">${esc(meta)}</span></div>
              ${latest.release_notes ? `<div class="upd-release-notes">${esc(latest.release_notes)}</div>` : ''}
            </div>
          `;
        }).join('');
        detail.classList.remove('hidden');
      } else if (release) {
        renderReleaseSteps(detail, release);
      } else {
        detail.classList.add('hidden');
        detail.innerHTML = '';
      }
    }
  }

  async function checkForUpdates(opts = {}) {
    if (state.checking) return;
    state.checking = true;
    state.lastError = '';
    renderSettingsCard();
    try {
      const apiFetch = state.host?.apiFetch;
      if (!apiFetch) throw new Error('Gateway API not ready');
      const api = async (path) => {
        const res = await apiFetch(path);
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        return res.json();
      };
      const ch = encodeURIComponent(state.channel);

      const deskParams = new URLSearchParams({
        platform: state.desktopPlatform,
        current_version: state.desktopVersion,
        channel: state.channel,
      });
      const deskRes = await api(`/api/updates/check?${deskParams.toString()}`);
      state.desktopCheck = deskRes;
      if (deskRes?.server_version) {
        state.serverVersion = String(deskRes.server_version);
      }

      const srvParams = new URLSearchParams({
        platform: state.serverPlatform,
        current_version: state.serverVersion === '—' ? '0.1.0' : state.serverVersion,
        channel: state.channel,
      });
      const srvRes = await api(`/api/updates/check?${srvParams.toString()}`);
      state.serverCheck = srvRes;
      if (onThisComputer()) {
        // An older server does not know this question.
        const res = await apiFetch(`/api/updates/release?now=${Boolean(opts.manual)}`);
        state.release = res.ok ? await res.json() : null;
        if (opts.manual && state.release?.error) throw new Error(state.release.error);
      }
      state.lastCheckedAt = new Date();

      if (opts.manual) {
        const items = activeUpdates();
        const release = newRelease();
        if (items.length > 0 || release) {
          try { localStorage.removeItem(DISMISS_KEY); } catch {}
        }
        if (release) {
          state.host?.showToast?.(`Modesty ${release.version} is out.`);
        } else if (items.length > 0) {
          state.host?.showToast?.(`Update available: ${items.map((i) => `${i.label} v${i.latest.version}`).join(', ')}`);
        } else {
          state.host?.showToast?.('Modesty is up to date.');
        }
      }
    } catch (err) {
      state.lastError = err?.message || String(err);
      if (opts.manual) {
        state.host?.showToast?.(`Update check failed: ${state.lastError}`, 'error');
      }
    } finally {
      state.checking = false;
      renderBanner();
      renderSettingsCard();
    }
  }

  async function installUpdate(kind, latest) {
    if (state.installing || !latest) return;
    const progressWrap = $('#upd-progress-wrap');
    const progressFill = $('#upd-progress-fill');
    const progressLbl = $('#upd-progress-lbl');
    const relaunchBtn = $('#upd-relaunch-btn');

    if (!window.modestyDesktop?.installUpdate) {
      // Browser fallback (non-Electron web UI)
      const targetUrl = latest.download_path || latest.install_url;
      if (targetUrl) {
        window.open(targetUrl, '_blank', 'noopener,noreferrer');
        state.host?.showToast?.(`Started download for v${latest.version}`);
      }
      return;
    }

    state.installing = true;
    renderSettingsCard();
    if (progressWrap) progressWrap.classList.remove('hidden');
    if (progressFill) progressFill.style.width = '8%';
    if (progressLbl) progressLbl.textContent = `Downloading ${kind} v${latest.version}…`;

    try {
      const res = await window.modestyDesktop.installUpdate({
        kind,
        version: latest.version,
        channel: latest.channel || state.channel,
        downloadPath: latest.download_path || '',
        installUrl: latest.install_url || '',
        sha256: latest.sha256 || '',
        filename: latest.filename || '',
      });
      if (!res?.ok) {
        throw new Error(res?.error || 'Update installation failed');
      }
      if (progressFill) progressFill.style.width = '100%';
      if (progressLbl) progressLbl.textContent = res.message || `Updated to v${latest.version}`;
      if (relaunchBtn && res.needsRelaunch) {
        relaunchBtn.classList.remove('hidden');
      }
      state.host?.showToast?.(res.message || `Updated to v${latest.version}`);
    } catch (err) {
      const msg = err?.message || String(err);
      state.lastError = msg;
      if (progressWrap) progressWrap.classList.add('hidden');
      state.host?.showToast?.(`Update failed: ${msg}`, 'error');
    } finally {
      state.installing = false;
      renderSettingsCard();
    }
  }

  async function setLook(on) {
    try {
      const res = await state.host.apiFetch('/api/settings', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ look_for_updates: on }),
      });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      state.release = { ...state.release, enabled: on };
      if (on) await checkForUpdates();
    } catch (err) {
      state.host?.showToast?.(`This was not saved: ${err?.message || err}`, 'error');
    }
    renderSettingsCard();
  }

  async function init(host) {
    state.host = host;
    const savedCh = localStorage.getItem(CHANNEL_KEY);
    if (savedCh === 'canary' || savedCh === 'stable') {
      state.channel = savedCh;
    }

    if (window.modestyDesktop?.getConfig) {
      try {
        const cfg = await window.modestyDesktop.getConfig();
        if (cfg?.appVersion) state.desktopVersion = String(cfg.appVersion);
        if (cfg?.desktopPlatform) state.desktopPlatform = String(cfg.desktopPlatform);
        if (cfg?.serverPlatform) state.serverPlatform = String(cfg.serverPlatform);
      } catch {}
    }

    if (window.modestyDesktop?.onUpdateProgress) {
      window.modestyDesktop.onUpdateProgress((p) => {
        const fill = $('#upd-progress-fill');
        const lbl = $('#upd-progress-lbl');
        if (!p) return;
        const pct = p.totalBytes > 0 ? Math.min(100, Math.round((p.receivedBytes / p.totalBytes) * 100)) : 50;
        if (fill) fill.style.width = `${pct}%`;
        if (lbl) {
          lbl.textContent = p.totalBytes > 0
            ? `Downloading v${p.version}… ${pct}% (${formatBytes(p.receivedBytes)} / ${formatBytes(p.totalBytes)})`
            : `Downloading v${p.version}… ${formatBytes(p.receivedBytes)}`;
        }
      });
    }

    const chSel = $('#upd-channel');
    if (chSel) {
      chSel.value = state.channel;
      chSel.addEventListener('change', () => {
        state.channel = chSel.value === 'canary' ? 'canary' : 'stable';
        try { localStorage.setItem(CHANNEL_KEY, state.channel); } catch {}
        checkForUpdates({ manual: false });
      });
    }

    $('#upd-look')?.addEventListener('change', (e) => setLook(e.target.checked));
    $('#upd-check-btn')?.addEventListener('click', () => checkForUpdates({ manual: true }));
    $('#upd-install-desktop-btn')?.addEventListener('click', () => {
      if (state.desktopCheck?.latest) installUpdate('desktop', state.desktopCheck.latest);
    });
    $('#upd-install-server-btn')?.addEventListener('click', () => {
      if (state.serverCheck?.latest) installUpdate('server', state.serverCheck.latest);
    });
    $('#upd-relaunch-btn')?.addEventListener('click', () => {
      window.modestyDesktop?.relaunch?.();
    });

    renderSettingsCard();
    setTimeout(() => { checkForUpdates({ manual: false }); }, 1500);
    setInterval(() => { checkForUpdates({ manual: false }); }, LOOK_AGAIN_MS);
  }

  window.StudioModules = window.StudioModules || {};
  window.StudioModules.UpdatesPanel = {
    init,
    checkForUpdates,
    getState: () => ({ ...state }),
  };
})();
