// Adaptive Split-Canvas Inspector (Ctrl+\) — loaded before app.js.
/* ── Adaptive Split-Canvas Inspector (Ctrl+\) ───────────────────────────── */

const splitState = {
  open: false,
  tab: 'screen', // screen | steps | inside | provenance
  title: 'Inspector',
  subtitle: 'Diffs, previews, steps, and provenance',
  kind: 'empty', // empty | diff | compare | html | image | markdown | terminal | subagent | asset
  diff: '',
  html: '',
  image: '',
  markdown: '',
  screenText: '',
  compareA: null,
  compareB: null,
  steps: [],
  currentStep: 0,
  notes: [],
  tree: null,
  provenance: null,
  houseRules: [],
  onApplyDiff: null,
  terminalTaskId: null,
  terminalRunning: false,
  onRefreshTerminal: null,
};

function renderDiffLines(diffText) {
  const lines = String(diffText || '').replace(/\r\n/g, '\n').split('\n');
  return lines.map((line) => {
    let cls = 'diff-ctx';
    if (line.startsWith('+++') || line.startsWith('---')) cls = 'diff-file';
    else if (line.startsWith('@@')) cls = 'diff-hunk';
    else if (line.startsWith('+')) cls = 'diff-add';
    else if (line.startsWith('-')) cls = 'diff-del';
    return `<div class="diff-line ${cls}">${escHtml(line || ' ')}</div>`;
  }).join('');
}

function renderSplitCanvas() {
  const stage = $('#chat-stage');
  const pane = $('#split-inspector');
  const toggleBtn = $('#split-toggle-btn');
  if (!stage || !pane) return;

  stage.classList.toggle('split-open', splitState.open);
  pane.classList.toggle('hidden', !splitState.open);
  toggleBtn?.classList.toggle('active', splitState.open);
  toggleBtn?.setAttribute('aria-pressed', splitState.open ? 'true' : 'false');
  if (!splitState.open) return;

  if ($('#split-title')) $('#split-title').textContent = splitState.title || 'Inspector';
  if ($('#split-subtitle')) $('#split-subtitle').textContent = splitState.subtitle || '';

  $$('#split-tabs .split-tab').forEach((btn) => {
    const isAct = btn.dataset.splitTab === splitState.tab;
    btn.classList.toggle('active', isAct);
    btn.setAttribute('aria-selected', isAct ? 'true' : 'false');
  });

  const body = $('#split-inspector-body');
  if (!body) return;

  const onStage = splitState.tab === 'screen' && splitState.kind === 'asset';
  body.classList.toggle('split-body--flush', splitState.tab === 'build-watch' || onStage);
  pane.classList.toggle('split-mode-preview', splitState.tab === 'build-watch');
  pane.classList.toggle('split-mode-stage', onStage);

  if (splitState.tab === 'screen') {
    if (splitState.kind === 'diff' && splitState.diff) {
      body.innerHTML = `
        <div class="split-toolbar">
          <span class="split-kind-pill">Unified Diff</span>
          <div class="split-toolbar-btns">
            <button type="button" class="btn-ghost btn-xs" id="split-copy-diff">Copy Diff</button>
            ${splitState.onApplyDiff ? '<button type="button" class="btn-primary btn-xs" id="split-apply-diff">Apply Verified Diff</button>' : ''}
          </div>
        </div>
        <div class="split-diff-view">${renderDiffLines(splitState.diff)}</div>
      `;
      $('#split-copy-diff').onclick = () => {
        copyToClipboard(splitState.diff, () => showToast('Diff copied to clipboard.', 'ok'));
      };
      if (splitState.onApplyDiff && $('#split-apply-diff')) {
        $('#split-apply-diff').onclick = () => splitState.onApplyDiff();
      }
    } else if (splitState.kind === 'compare' && splitState.compareA && splitState.compareB) {
      const a = splitState.compareA;
      const b = splitState.compareB;
      body.innerHTML = `
        <div class="split-toolbar">
          <span class="split-kind-pill">Side-by-Side Ghost Comparison</span>
          <div class="split-toolbar-btns">
            ${splitState.onApplyDiff ? '<button type="button" class="btn-primary btn-xs" id="split-apply-diff">Apply Winner Diff</button>' : ''}
          </div>
        </div>
        <div class="split-compare-grid">
          <div class="split-compare-col ${a.passed ? 'passed' : 'folded'}">
            <div class="split-compare-head"><strong>${escHtml(a.label)}</strong><span>${escHtml(a.summary || '')}</span></div>
            <div class="split-diff-view">${renderDiffLines(a.diff)}</div>
          </div>
          <div class="split-compare-col ${b.passed ? 'passed' : 'folded'}">
            <div class="split-compare-head"><strong>${escHtml(b.label)}</strong><span>${escHtml(b.summary || '')}</span></div>
            <div class="split-diff-view">${renderDiffLines(b.diff)}</div>
          </div>
        </div>
      `;
      if (splitState.onApplyDiff && $('#split-apply-diff')) {
        $('#split-apply-diff').onclick = () => splitState.onApplyDiff();
      }
    } else if (splitState.kind === 'html' && splitState.html) {
      const fid = 'split_html_' + (++frameSeq);
      const srcdoc = buildSandboxedSrcdoc(splitState.html, fid, /^\s*<svg/i.test(splitState.html));
      body.innerHTML = `
        <div class="split-toolbar">
          <span class="split-kind-pill">Sandboxed Preview</span>
          <button type="button" class="btn-ghost btn-xs" id="split-copy-html">Copy Source</button>
        </div>
        <iframe class="split-html-frame" id="frame_${fid}" sandbox="allow-scripts" srcdoc="${escAttr(srcdoc)}"></iframe>
      `;
      $('#split-copy-html').onclick = () => {
        copyToClipboard(splitState.html, () => showToast('Preview source copied.', 'ok'));
      };
    } else if (splitState.kind === 'image' && splitState.image) {
      body.innerHTML = `
        <div class="split-toolbar"><span class="split-kind-pill">Image Preview</span></div>
        <div class="split-img-wrap"><img src="${escAttr(resolveAssetSrc(splitState.image))}" alt="${escAttr(splitState.title)}" /></div>
      `;
    } else if (splitState.kind === 'terminal') {
      const prevPre = $('#split-terminal-log');
      const wasNearBottom = !prevPre || (prevPre.scrollHeight - prevPre.scrollTop - prevPre.clientHeight < 48);
      body.innerHTML = `
        <div class="split-toolbar">
          <span class="split-kind-pill">${splitState.terminalRunning ? 'Live Task Output' : 'Task Output'}</span>
          <div class="split-toolbar-btns">
            ${splitState.onRefreshTerminal ? '<button type="button" class="btn-ghost btn-xs" id="split-refresh-term">Refresh</button>' : ''}
            <button type="button" class="btn-ghost btn-xs" id="split-copy-term">Copy Log</button>
          </div>
        </div>
        <pre class="split-terminal-log" id="split-terminal-log">${escHtml(splitState.screenText || '(No output emitted yet)')}</pre>
      `;
      const termPre = $('#split-terminal-log');
      if (termPre && wasNearBottom) {
        termPre.scrollTop = termPre.scrollHeight;
      }
      if ($('#split-copy-term')) {
        $('#split-copy-term').onclick = () => {
          copyToClipboard(splitState.screenText || '', () => showToast('Task log copied to clipboard.', 'ok'));
        };
      }
      if (splitState.onRefreshTerminal && $('#split-refresh-term')) {
        $('#split-refresh-term').onclick = () => splitState.onRefreshTerminal();
      }
    } else if (splitState.kind === 'asset') {
      window.StudioModules?.AssetStage?.renderInto?.(body);
    } else if (splitState.kind === 'subagent') {
      window.StudioModules?.SubagentsPanel?.renderSideWatcher?.(body);
    } else if (splitState.kind === 'markdown' && splitState.markdown) {
      body.innerHTML = `<div class="split-md md">${renderMarkdown(splitState.markdown, false)}</div>`;
    } else {
      body.innerHTML = `
        <div class="split-empty">
          <div class="split-empty-title">Nothing open yet</div>
          <p>Code changes, <code>/preview</code> pages and tool steps open here, beside the chat.</p>
        </div>
      `;
    }
  } else if (splitState.tab === 'build-watch') {
    window.StudioModules?.BuildWatchPanel?.renderInto?.(body);
  } else if (splitState.tab === 'steps') {
    const steps = splitState.steps.length ? splitState.steps : lastTurnSteps;
    if (!steps.length) {
      body.innerHTML = '<div class="split-empty"><p>No steps recorded in this view yet. Run a turn to inspect live step traces.</p></div>';
    } else {
      const notesByStep = new Map();
      for (const n of splitState.notes || []) {
        const k = Number(n.at_event || n.step || 0);
        if (!notesByStep.has(k)) notesByStep.set(k, []);
        notesByStep.get(k).push(n.text);
      }
      body.innerHTML = `<div class="split-steps-list">${steps.map((s, idx) => {
        const stepNum = s.index ?? idx + 1;
        const isCurrent = stepNum === splitState.currentStep;
        const stepNotes = notesByStep.get(stepNum) || [];
        return `
          <div class="split-step-row ${isCurrent ? 'current' : ''}">
            <div class="split-step-head">
              <span class="split-step-num">Step ${escHtml(stepNum)}</span>
              <span class="split-step-kind">${escHtml(s.kind || s.tool || 'step')}</span>
              ${s.ms != null ? `<span class="split-step-ms">${Number(s.ms).toFixed(1)}ms</span>` : ''}
            </div>
            <div class="split-step-desc">${escHtml(s.summary || s.label || '')}</div>
            ${stepNotes.map((nt) => `<div class="split-step-note">📝 ${escHtml(nt)}</div>`).join('')}
          </div>
        `;
      }).join('')}</div>`;
    }
  } else if (splitState.tab === 'inside') {
    const hops = lastTurnSteps;
    if (splitState.tree) {
      body.innerHTML = `<pre class="split-terminal-log">${escHtml(JSON.stringify(splitState.tree, null, 2))}</pre>`;
    } else if (hops.length) {
      body.innerHTML = `
        <div class="split-toolbar"><span class="split-kind-pill">TIR &amp; Tool Hop Tree</span></div>
        <div class="split-steps-list">${hops.map((h, i) => `
          <div class="split-step-row">
            <div class="split-step-head">
              <span class="split-step-num">#${i + 1}</span>
              <span class="split-step-kind">${escHtml(h.tool || h.kind || 'hop')}</span>
              <span class="split-step-ms">${h.ok === false ? 'err' : 'ok'}${h.ms != null ? ` · ${Number(h.ms).toFixed(1)}ms` : ''}</span>
            </div>
            <div class="split-step-desc">${escHtml(h.summary || '')}</div>
          </div>
        `).join('')}</div>
      `;
    } else {
      body.innerHTML = '<div class="split-empty"><p>Look inside shows live step traces once a turn runs.</p></div>';
    }
  } else if (splitState.tab === 'provenance') {
    const prov = splitState.provenance;
    const rules = splitState.houseRules || [];
    body.innerHTML = `
      <div class="split-prov-card">
        <div class="split-prov-k">Where did this come from?</div>
        ${prov
          ? `<div class="split-prov-sentence">${escHtml(prov.sentence || '')}</div>
             ${prov.snippet ? `<div class="split-prov-snip">Selected: <code>${escHtml(prov.snippet)}</code></div>` : ''}`
          : '<div class="muted">Select any audited turn or step to inspect provenance details here.</div>'}
      </div>
      <div class="split-prov-card">
        <div class="split-prov-k">House rules</div>
        ${rules.length
          ? rules.map((r) => {
              const broken = r.status === 'broken' || r.ok === false;
              const holding = r.status === 'holding' || r.ok === true;
              const badge = broken
                ? `<span class="rule-chip bad">Broken${r.broken_at != null ? ` at step ${escHtml(r.broken_at)}` : ''}</span>`
                : holding
                  ? '<span class="rule-chip ok">Holding ✓</span>'
                  : '<span class="rule-chip">Not checked</span>';
              return `<div class="mel-rule-row"><span>${escHtml(r.text || r.statement || r.rule || 'Rule')}</span>${badge}</div>`;
            }).join('')
          : '<div class="muted">No House rules loaded for this recording.</div>'}
      </div>
    `;
  }
}

function openSplitCanvas(opts) {
  if (window.StudioModules?.SplitChat?.isOpen?.()) {
    window.StudioModules.SplitChat.close();
  }
  splitState.open = true;
  if (opts && typeof opts === 'object') {
    if (opts.tab) splitState.tab = opts.tab;
    if (opts.title !== undefined) splitState.title = opts.title;
    if (opts.subtitle !== undefined) splitState.subtitle = opts.subtitle;
    if (opts.kind !== undefined) splitState.kind = opts.kind;
    if (opts.diff !== undefined) splitState.diff = opts.diff;
    if (opts.html !== undefined) splitState.html = opts.html;
    if (opts.image !== undefined) splitState.image = opts.image;
    if (opts.markdown !== undefined) splitState.markdown = opts.markdown;
    if (opts.screenText !== undefined) splitState.screenText = opts.screenText;
    if (opts.compareA !== undefined) splitState.compareA = opts.compareA;
    if (opts.compareB !== undefined) splitState.compareB = opts.compareB;
    if (opts.steps !== undefined) splitState.steps = opts.steps;
    if (opts.currentStep !== undefined) splitState.currentStep = opts.currentStep;
    if (opts.notes !== undefined) splitState.notes = opts.notes;
    if (opts.tree !== undefined) splitState.tree = opts.tree;
    if (opts.provenance !== undefined) splitState.provenance = opts.provenance;
    if (opts.houseRules !== undefined) splitState.houseRules = opts.houseRules;
    if (opts.onApplyDiff !== undefined) splitState.onApplyDiff = opts.onApplyDiff;
    if (opts.terminalTaskId !== undefined) splitState.terminalTaskId = opts.terminalTaskId;
    if (opts.terminalRunning !== undefined) splitState.terminalRunning = opts.terminalRunning;
    if (opts.onRefreshTerminal !== undefined) splitState.onRefreshTerminal = opts.onRefreshTerminal;
  }
  renderSplitCanvas();
  studioEmit('split:opened', splitState);
}

function closeSplitCanvas() {
  if (splitState.open && splitState.kind === 'asset') {
    window.StudioModules?.AssetStage?.onSplitClosed?.();
  }
  splitState.open = false;
  renderSplitCanvas();
  studioEmit('split:closed', null);
}

function toggleSplitCanvas() {
  if (splitState.open) closeSplitCanvas();
  else openSplitCanvas({});
}

function setSplitTab(tab) {
  splitState.tab = tab;
  if (tab === 'build-watch') {
    splitState.title = 'Preview Pane';
    splitState.subtitle = 'Live preview, code & diffs';
  }
  renderSplitCanvas();
  studioEmit('split:tab', tab);
}

function initSplitInspectorResizer() {
  const resizer = $('#split-inspector-resizer');
  const pane = $('#split-inspector');
  const stage = $('#chat-stage');
  if (!resizer || !pane || !stage || resizer.dataset.wired === '1') return;
  resizer.dataset.wired = '1';

  const saved = Number(localStorage.getItem('modesty_inspector_width_pct'));
  if (Number.isFinite(saved) && saved >= 24 && saved <= 78) {
    pane.style.width = `${saved}%`;
  }

  let drag = null;
  resizer.addEventListener('pointerdown', (e) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const rect = stage.getBoundingClientRect();
    drag = { stageRight: rect.right, stageW: rect.width };
    resizer.classList.add('dragging');
    document.body.classList.add('is-resizing-split');
    resizer.setPointerCapture?.(e.pointerId);
  });

  resizer.addEventListener('pointermove', (e) => {
    if (!drag || !drag.stageW) return;
    const px = drag.stageRight - e.clientX;
    const pct = Math.max(24, Math.min(78, (px / drag.stageW) * 100));
    pane.style.width = `${pct.toFixed(2)}%`;
  });

  const endDrag = () => {
    if (!drag) return;
    drag = null;
    resizer.classList.remove('dragging');
    document.body.classList.remove('is-resizing-split');
    const cur = parseFloat(pane.style.width);
    if (Number.isFinite(cur)) {
      try { localStorage.setItem('modesty_inspector_width_pct', cur.toFixed(2)); } catch {}
    }
  };
  resizer.addEventListener('pointerup', endDrag);
  resizer.addEventListener('pointercancel', endDrag);
  resizer.addEventListener('dblclick', () => {
    pane.style.width = '50%';
    try { localStorage.removeItem('modesty_inspector_width_pct'); } catch {}
  });
}

function getSplitState() {
  return {
    open: splitState.open,
    tab: splitState.tab,
    kind: splitState.kind,
    terminalTaskId: splitState.terminalTaskId,
    terminalRunning: splitState.terminalRunning,
  };
}

function updateTerminalOutput(taskId, text, subtitle, running) {
  if (!splitState.open || splitState.kind !== 'terminal' || splitState.terminalTaskId !== taskId) {
    return false;
  }
  splitState.screenText = text || '(No output emitted yet)';
  if (subtitle !== undefined) splitState.subtitle = subtitle;
  if (running !== undefined) splitState.terminalRunning = Boolean(running);

  if ($('#split-subtitle') && subtitle !== undefined) {
    $('#split-subtitle').textContent = splitState.subtitle;
  }
  if (splitState.tab === 'screen') {
    const pre = $('#split-terminal-log');
    if (pre) {
      const wasNearBottom = pre.scrollHeight - pre.scrollTop - pre.clientHeight < 48;
      pre.textContent = splitState.screenText;
      if (wasNearBottom) pre.scrollTop = pre.scrollHeight;
    }
    const pill = $('#split-inspector-body .split-kind-pill');
    if (pill) {
      pill.textContent = splitState.terminalRunning ? 'Live Task Output' : 'Task Output';
    }
  }
  return true;
}

