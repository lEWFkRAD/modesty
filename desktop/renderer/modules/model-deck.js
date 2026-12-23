// Model selector deck, thinking-level sync, and KV-cache context meter.
// Loaded before app.js in index.html.

let lastModelOptionsSig = '';
let lastRenderedModel = null;
let lastRenderedThinking = null;

function renderModelAndThinking() {
  const sel = $('#composer-model-select');
  let optionsChanged = false;
  if (sel) {
    const list = availableModels.length
      ? availableModels
      : [{ id: activeModel, loaded: true }];
    const hasActive = list.some((m) => m.id === activeModel);
    const items = hasActive ? list : [{ id: activeModel, loaded: false }, ...list];
    const sig = items.map((m) => `${m.id}:${m.loaded ? 1 : 0}:${m.provider || ''}`).join('|');
    if (sig !== lastModelOptionsSig) {
      lastModelOptionsSig = sig;
      optionsChanged = true;
      sel.innerHTML = '';
      const groups = { local: [], nous: [], openrouter: [], gemini: [], other: [] };
      for (const m of items) {
        const p = (m.provider || (m.id.startsWith('nous/') ? 'nous' : m.id.startsWith('openrouter/') ? 'openrouter' : m.id.startsWith('gemini/') ? 'gemini' : 'local')).toLowerCase();
        (groups[p] || groups.other).push(m);
      }
      const labels = [
        ['local', 'Local GPU'],
        ['nous', 'Nous Portal'],
        ['openrouter', 'OpenRouter'],
        ['gemini', 'Google Gemini'],
        ['other', 'Other'],
      ];
      const multiGroup = labels.filter(([k]) => groups[k].length > 0).length > 1;
      for (const [k, lbl] of labels) {
        if (!groups[k].length) continue;
        const container = multiGroup ? document.createElement('optgroup') : sel;
        if (multiGroup) container.label = lbl;
        for (const m of groups[k]) {
          const opt = document.createElement('option');
          opt.value = m.id;
          const shortName = m.id.includes('/') ? m.id.split('/').slice(-1)[0] : m.id;
          opt.textContent = m.loaded ? `${shortName} ●` : shortName;
          container.appendChild(opt);
        }
        if (multiGroup) sel.appendChild(container);
      }
    }
    if ((document.activeElement !== sel || sel.value !== activeModel) && sel.value !== activeModel) {
      sel.value = activeModel;
    }
  }
  if (!optionsChanged && lastRenderedModel === activeModel && lastRenderedThinking === activeThinkingLevel) {
    return;
  }
  const thinkingChanged = lastRenderedThinking !== activeThinkingLevel;
  const modelChanged = lastRenderedModel !== activeModel;
  lastRenderedModel = activeModel;
  lastRenderedThinking = activeThinkingLevel;

  if (thinkingChanged) {
    $$('#composer-think-seg .think-opt').forEach((btn) => {
      btn.classList.toggle('active', btn.dataset.think === activeThinkingLevel);
    });
    syncEffortPillUi();
    const setThink = $('#set-thinking-level');
    if (setThink && setThink.value !== activeThinkingLevel) {
      setThink.value = activeThinkingLevel;
    }
  }
  if (modelChanged) {
    const modelLbl = $('#model-label');
    if (modelLbl && modelLbl.textContent !== activeModel) modelLbl.textContent = activeModel;
    const setModel = $('#set-model');
    if (setModel && document.activeElement !== setModel && setModel.value !== activeModel) {
      setModel.value = activeModel;
    }
  }
}

let loadModelsInFlight = false;
window.loadModels = loadModels;
async function loadModels(force = false) {
  if (!force && document.hidden) return true;
  if (loadModelsInFlight) return true;
  loadModelsInFlight = true;
  try {
    const r = await apiFetch('/api/models');
    if (!r.ok) return false;
    const d = await r.json();
    lastModelsData = d;
    if (d.active_model) activeModel = d.active_model;
    if (d.thinking_level) activeThinkingLevel = d.thinking_level;
    if (Array.isArray(d.models)) availableModels = d.models;
    renderModelAndThinking();
    studioEmit('models:updated', d);
    return true;
  } catch {
    return false;
  } finally {
    loadModelsInFlight = false;
  }
}

async function selectModelOrThinking(model, thinkingLevel) {
  const payload = {};
  if (model) {
    activeModel = model;
    payload.model = model;
  }
  if (thinkingLevel) {
    activeThinkingLevel = thinkingLevel;
    payload.thinking_level = thinkingLevel;
  }
  renderModelAndThinking();
  studioEmit('model:changed', { active_model: activeModel, thinking_level: activeThinkingLevel });
  try {
    const r = await apiFetch('/api/model', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    });
    if (r.ok) {
      const d = await r.json();
      if (d.active_model) activeModel = d.active_model;
      if (d.thinking_level) activeThinkingLevel = d.thinking_level;
      renderModelAndThinking();
      studioEmit('model:changed', { active_model: activeModel, thinking_level: activeThinkingLevel });
    }
  } catch {}
}

let activeCtxTokens = 262144;
let activeKvTokens = 0;
let activeKvHitPct = null;
let kvPulseTimer = null;

function formatCompactTokens(n) {
  const v = Math.max(0, Math.round(Number(n || 0)));
  if (v === 0) return '0%';
  if (v >= 10240) return `${Math.round(v / 1024)}K`;
  if (v >= 1024) return `${(v / 1024).toFixed(1)}K`;
  return `${v}`;
}

function updateKvMeter(opts = {}) {
  if (typeof opts.ctx === 'number' && opts.ctx > 0) activeCtxTokens = opts.ctx;
  if (typeof opts.tokens === 'number') activeKvTokens = Math.max(0, Math.round(opts.tokens));
  if (typeof opts.delta === 'number') activeKvTokens = Math.max(0, Math.round(activeKvTokens + opts.delta));
  if (typeof opts.hitPct === 'number' && !Number.isNaN(opts.hitPct)) activeKvHitPct = opts.hitPct;

  const fill = $('#kv-fill');
  const lbl = $('#kv-label');
  const row = $('#kv-meter-row');
  if (!fill) return;

  const rawPct = activeCtxTokens > 0 ? (activeKvTokens / activeCtxTokens) * 100 : 0;
  const clamped = Math.min(100, Math.max(0, rawPct));
  const nextWidth = `${clamped.toFixed(2)}%`;
  if (fill.style.width !== nextWidth) fill.style.width = nextWidth;
  fill.classList.toggle('warn', clamped >= 75 && clamped < 90);
  fill.classList.toggle('hot', clamped >= 90);

  if (opts.pulse) {
    fill.classList.add('pulse');
    clearTimeout(kvPulseTimer);
    kvPulseTimer = setTimeout(() => fill.classList.remove('pulse'), 1400);
  }

  if (lbl) {
    const nextLbl = activeKvTokens > 0 ? formatCompactTokens(activeKvTokens) : '0%';
    if (lbl.textContent !== nextLbl) lbl.textContent = nextLbl;
  }
  if (row) {
    const ctxK = Math.round(activeCtxTokens / 1024);
    const hitStr = activeKvHitPct != null ? ` · ${Math.round(activeKvHitPct)}% cache hit` : '';
    const nextTitle = `KV Cache: ${activeKvTokens.toLocaleString()} / ${ctxK}K ctx (${clamped.toFixed(1)}%)${hitStr}`;
    if (row.title !== nextTitle) row.title = nextTitle;
  }
}

