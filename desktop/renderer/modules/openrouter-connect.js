/* "Connect OpenRouter": sign in through the browser and get a key on your own OpenRouter account.
 * Shown in first-run setup (engine step) and in Settings, Model providers. Both share one state,
 * so a sign-in started in one place shows as finished in the other.
 * The key never reaches this page: the gateway puts it straight into its vault.
 */
(() => {
  'use strict';

  const FREE_MODEL = 'openrouter/openrouter/free';
  const POLL_MS = 1200;

  const state = {
    phase: 'idle', // idle | starting | waiting | sending
    connected: false,
    mode: 'browser',
    flow: '',
    url: '',
    code: '',
    error: '',
    model: '',
    timer: null,
  };
  const targets = new Map();

  const esc = (v) => String(v ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
  const isOpenRouter = (model) => String(model || '').startsWith('openrouter/');

  function openInBrowser(url) {
    const desktop = window.modestyDesktop?.openPath;
    const inPage = () => window.open(url, '_blank', 'noopener,noreferrer');
    if (typeof desktop === 'function') desktop(url).then((ok) => { if (ok === false) inPage(); }, inPage);
    else inPage();
  }

  function stopPolling() {
    if (state.timer) clearTimeout(state.timer);
    state.timer = null;
  }

  function reset(error = '') {
    stopPolling();
    Object.assign(state, { phase: 'idle', flow: '', url: '', code: '', error });
    paintAll();
  }

  async function request(apiFetch, path, body) {
    const opts = body === undefined
      ? {}
      : { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) };
    const res = await apiFetch(path, opts);
    const text = await res.text().catch(() => '');
    let data = {};
    try { data = JSON.parse(text); } catch {}
    return { ok: res.ok, status: res.status, data: data || {}, text };
  }

  // A copy of the list: a screen may draw itself again and mount anew while it is told.
  function tellScreens() {
    for (const opts of [...targets.values()]) opts.onChange?.();
  }

  function finished() {
    state.connected = true;
    reset();
    tellScreens();
  }

  async function start(apiFetch) {
    if (state.phase !== 'idle') return;
    Object.assign(state, { phase: 'starting', error: '' });
    paintAll();
    let reply = null;
    try { reply = await request(apiFetch, '/api/routers/openrouter/connect', {}); } catch {}
    const d = reply?.data || {};
    if (!reply?.ok || !d.state || !String(d.authorize_url || '').startsWith('https://openrouter.ai/')) {
      // The window can be newer than the gateway behind it, which then doesn't know this address.
      reset(reply?.status === 404
        ? 'The Modesty gateway is an older version that cannot do this sign-in yet. Update it, or paste an API key in Settings.'
        : 'Modesty could not start the sign-in. Try again.');
      return;
    }
    Object.assign(state, { phase: 'waiting', mode: d.mode === 'code' ? 'code' : 'browser', flow: d.state, url: d.authorize_url });
    paintAll();
    openInBrowser(state.url);
    if (state.mode === 'browser') poll(apiFetch, d.state);
  }

  function poll(apiFetch, flow) {
    stopPolling();
    state.timer = setTimeout(async () => {
      let status = 'pending';
      let error = '';
      try {
        const r = await request(apiFetch, `/api/routers/openrouter/connect/${encodeURIComponent(flow)}`);
        if (r.ok) ({ status = 'pending', error = '' } = r.data);
      } catch {}
      if (state.flow !== flow) return;
      if (status === 'connected') finished();
      else if (status === 'error') reset(error || 'The sign-in did not work. Try again.');
      else if (status === 'expired') reset('The sign-in took too long. Try again.');
      else poll(apiFetch, flow);
    }, POLL_MS);
  }

  async function sendCode(apiFetch) {
    const { flow } = state;
    const code = state.code.trim();
    if (state.phase !== 'waiting' || !code) return;
    state.phase = 'sending';
    paintAll();
    let reply = null;
    try { reply = await request(apiFetch, '/api/routers/openrouter/finish', { state: flow, code }); } catch {}
    if (state.flow !== flow) return;
    if (reply?.ok && reply.data.ok) finished();
    else reset(reply?.data.error || 'The code could not be sent. Try again.');
  }

  async function useFreeModels(apiFetch) {
    state.error = '';
    let reply = null;
    try { reply = await request(apiFetch, '/api/model', { model: FREE_MODEL }); } catch {}
    if (reply?.ok) {
      state.model = reply.data.active_model || FREE_MODEL;
      window.StudioHost?.emit?.('model:changed', { active_model: state.model, thinking_level: reply.data.thinking_level });
      tellScreens();
    } else {
      state.error = 'Modesty could not switch to the free models. Try again.';
    }
    paintAll();
  }

  // `needed`: no model fits on this computer, so this is the way to start and not an extra.
  function markup({ style, needed = false }) {
    const main = style === 'setup' ? 'comm-key-primary' : 'btn-primary nocturne-sm';
    const quiet = style === 'setup' ? 'comm-key-ghost' : 'btn-ghost nocturne-sm';
    // Setup already has one main button, and connecting is optional there unless it is needed.
    const offer = style === 'setup' && !needed ? quiet : main;
    const button = (act, label, cls, off = false) => `<button type="button" class="${cls}" data-or="${act}"${off ? ' disabled' : ''}>${label}</button>`;
    const error = state.error ? `<p class="or-line or-error" role="alert">${esc(state.error)}</p>` : '';

    if (state.phase === 'waiting' || state.phase === 'sending') {
      const busy = state.phase === 'sending';
      const again = button('reopen', 'Open the page again', quiet, busy) + button('cancel', 'Cancel', quiet, busy);
      if (state.mode === 'code') {
        return `
          <p class="or-line" role="status">Sign in on the OpenRouter page, then paste the code it shows here.</p>
          <div class="or-acts">
            <input type="text" class="or-code" data-or-code aria-label="Code from OpenRouter" autocomplete="off" spellcheck="false" placeholder="Code from OpenRouter" value="${esc(state.code)}"${busy ? ' disabled' : ''} />
            ${button('send', busy ? 'Connecting...' : 'Connect', main, busy)}
          </div>
          <div class="or-acts">${again}</div>`;
      }
      return `
        <p class="or-line" role="status">Finish signing in on the OpenRouter page in your browser. This screen updates by itself.</p>
        <div class="or-acts">${again}</div>`;
    }

    const start = state.phase === 'starting';
    if (!state.connected) {
      return `
        <p class="or-line">Use larger models over the internet, with a key on your own OpenRouter account. You pay OpenRouter for what you use, and some models are free. What you send to these models leaves this computer.</p>
        ${error}
        <div class="or-acts">${button('start', start ? 'Opening...' : 'Connect OpenRouter', offer, start)}</div>`;
    }
    const inUse = state.model === FREE_MODEL
      ? 'OpenRouter is connected, and Modesty uses its free models.'
      : isOpenRouter(state.model)
        ? `OpenRouter is connected, and Modesty uses ${esc(state.model.slice('openrouter/'.length))}.`
        : 'OpenRouter is connected.';
    const free = state.model === FREE_MODEL ? '' : button('free', 'Use free models', offer);
    return `
      <p class="or-line" role="status"><strong>${inUse}</strong> ${needed && !isOpenRouter(state.model)
        ? 'One more step: use its free models, or pick one in the model menu later.'
        : 'You can switch in the model menu at any time.'}</p>
      <p class="or-line">A new account can make 50 free requests a day. Some free models may learn from what you send; you can turn that off in your OpenRouter settings.</p>
      ${error}
      <div class="or-acts">${free}${button('start', start ? 'Opening...' : 'Sign in again', quiet, start)}</div>`;
  }

  function paint(el, opts) {
    el.innerHTML = markup(opts);
    const on = (act, fn) => el.querySelector(`[data-or="${act}"]`)?.addEventListener('click', fn);
    on('start', () => start(opts.apiFetch));
    on('reopen', () => openInBrowser(state.url));
    on('cancel', () => reset());
    on('send', () => sendCode(opts.apiFetch));
    on('free', () => useFreeModels(opts.apiFetch));
    const code = el.querySelector('[data-or-code]');
    code?.addEventListener('input', () => { state.code = code.value; });
    code?.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); sendCode(opts.apiFetch); } });
  }

  function paintAll() {
    for (const [el, opts] of targets) {
      if (el.isConnected === false) targets.delete(el);
      else paint(el, opts);
    }
  }

  // `/api/models` says whether a key is stored and which model is in use.
  function setStatus(models) {
    if (!models || typeof models !== 'object') return;
    const connected = Boolean(models.routers?.openrouter);
    const model = String(models.active_model || '');
    if (connected === state.connected && model === state.model) return;
    // Connected another way since, for example with a pasted key: an old failure no longer matters.
    if (connected && !state.connected) state.error = '';
    Object.assign(state, { connected, model });
    paintAll();
  }

  function mount(el, opts) {
    if (!el || typeof opts?.apiFetch !== 'function') return;
    for (const old of targets.keys()) if (old.isConnected === false) targets.delete(old);
    targets.set(el, opts);
    paint(el, opts);
  }

  // One line for the setup summary, or '' when OpenRouter plays no part.
  function summary() {
    if (!state.connected) return '';
    if (state.model === FREE_MODEL) return 'OpenRouter free models';
    if (isOpenRouter(state.model)) return `OpenRouter: ${state.model.slice('openrouter/'.length)}`;
    return 'OpenRouter connected. Pick a model in the model menu.';
  }

  const inUse = () => state.connected && isOpenRouter(state.model);

  const api = { FREE_MODEL, mount, setStatus, summary, inUse, getState: () => ({ ...state }) };
  window.StudioModules = window.StudioModules || {};
  window.StudioModules.OpenRouterConnect = api;
})();
