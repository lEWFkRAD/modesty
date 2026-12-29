// The confirm card. The shell passes in what is waiting; this page shows one item at a
// time and sends the owner's yes or no to the local Modesty.
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const bridge = window.modestyRequests;
  if (!bridge) return;

  let apiBase = '';
  let apiToken = '';
  let clientOrigin = '';
  let items = [];
  let shown = false;
  // Items already answered here; the next list from the server may still include them.
  const settled = new Map();

  const apiFetch = window.ModestyUtils.createApiFetch({
    getBase: () => apiBase,
    getToken: () => apiToken,
    getHeaders: () =>
      clientOrigin && /^[\x20-\x7e]+$/.test(clientOrigin) ? { 'X-Modesty-Client': clientOrigin } : {},
  });

  function toItems(payload) {
    const out = [];
    for (const a of (payload && payload.approvals) || []) {
      out.push({
        key: `a:${a.id}`,
        path: `/api/rooms/approvals/${encodeURIComponent(a.id)}/decide`,
        who: 'Your Modesty needs an OK',
        text: String(a.summary || ''),
        yes: 'Allow',
        no: "Don't",
      });
    }
    for (const r of (payload && payload.requests) || []) {
      const room = r.room ? ` · ${r.room}` : '';
      out.push({
        key: `r:${r.id}`,
        path: `/api/rooms/requests/${encodeURIComponent(r.id)}/decide`,
        who: `${r.from || 'Someone'} asks${room}`,
        text: [String(r.text || ''), ...(r.files || []).map((f) => `📎 ${f}`)].filter(Boolean).join('\n'),
        yes: 'Do it',
        no: 'Not now',
      });
    }
    return out;
  }

  function render() {
    const now = Date.now();
    for (const [key, at] of settled) if (now - at > 60000) settled.delete(key);
    const open = items.filter((it) => !settled.has(it.key));
    const card = $('card');
    if (!open.length) {
      card.hidden = true;
      if (shown) {
        shown = false;
        bridge.hide();
      }
      return;
    }
    const it = open[0];
    card.dataset.key = it.key;
    $('who').textContent = it.who;
    $('count').textContent = open.length > 1 ? `1 of ${open.length}` : '';
    $('text').textContent = it.text;
    $('text').title = it.text;
    $('yes').textContent = it.yes;
    $('no').textContent = it.no;
    $('yes').disabled = false;
    $('no').disabled = false;
    card.hidden = false;
    if (!shown) {
      shown = true;
      bridge.show();
    }
  }

  async function decide(approve) {
    const key = $('card').dataset.key;
    const it = items.find((x) => x.key === key);
    if (!it) return;
    $('yes').disabled = true;
    $('no').disabled = true;
    try {
      const res = await apiFetch(it.path, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ approve }),
      });
      // 404 means it was already answered somewhere else: drop it as well.
      if (res.ok || res.status === 404) settled.set(key, Date.now());
    } catch {
      // Left on the card; the buttons come back with the next list.
    }
    render();
  }

  $('yes').addEventListener('click', () => decide(true));
  $('no').addEventListener('click', () => decide(false));

  bridge.onUpdate((payload) => {
    items = toItems(payload);
    render();
  });

  bridge
    .getConfig()
    .then((cfg) => {
      apiBase = (cfg && cfg.apiBase) || '';
      apiToken = (cfg && cfg.apiToken) || '';
      clientOrigin = (cfg && cfg.clientOrigin) || '';
    })
    .catch(() => {});
})();
