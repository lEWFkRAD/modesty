// Chat Composer Hairline/Ink Prism, Attachments, ReasoningPanel & TIR Bar — loaded before app.js.
/* ── Reactive Synthwave Hairline & Liquid-Ink DOM Prism Helpers ──────────── */

let hairlineRippleTimer = null;
let cachedMsgWidth = 680;
let cachedHairlineEl = null;
let activeHairlineAnim = null;
let lastRippleAt = 0;
function getHairlineEl() {
  if (!cachedHairlineEl || !cachedHairlineEl.isConnected) {
    cachedHairlineEl = $('#composer-hairline');
  }
  return cachedHairlineEl;
}
function triggerHairlineRipple(ta) {
  const activeView = document.body?.dataset?.activeView;
  if (activeView && activeView !== 'chat') return;
  const now = performance.now();
  if (now - lastRippleAt < 45) return;
  const hl = getHairlineEl();
  if (!hl) return;
  lastRippleAt = now;
  const pos = ta?.selectionStart ?? 0;
  const lineStart = (ta?.value || '').lastIndexOf('\n', Math.max(0, pos - 1)) + 1;
  const col = Math.max(0, pos - lineStart);
  const estCols = Math.max(24, Math.floor((cachedMsgWidth - 16) / 8.2));
  const pct = Math.max(4, Math.min(96, (col / estCols) * 100));
  hl.style.setProperty('--ripple-x', `${pct.toFixed(1)}%`);
  if (typeof hl.animate === 'function') {
    if (activeHairlineAnim) activeHairlineAnim.cancel();
    activeHairlineAnim = hl.animate([{ opacity: 1 }, { opacity: 0.35 }], { duration: 420, easing: 'ease-out' });
  } else {
    hl.classList.add('ripple');
    clearTimeout(hairlineRippleTimer);
    hairlineRippleTimer = setTimeout(() => hl.classList.remove('ripple'), 440);
  }
}

let hairlineSweepTimer = null;
function triggerHairlineSweep() {
  const hl = $('#composer-hairline');
  if (!hl || hl.offsetParent === null) return;
  hl.classList.remove('done-breath', 'send-sweep');
  void hl.offsetWidth;
  hl.classList.add('send-sweep');
  clearTimeout(hairlineSweepTimer);
  hairlineSweepTimer = setTimeout(() => hl.classList.remove('send-sweep'), 500);
}

let hairlineDoneTimer = null;
function triggerHairlineDone() {
  const hl = $('#composer-hairline');
  if (!hl || hl.offsetParent === null) return;
  hl.classList.remove('send-sweep', 'done-breath');
  void hl.offsetWidth;
  hl.classList.add('done-breath');
  clearTimeout(hairlineDoneTimer);
  hairlineDoneTimer = setTimeout(() => hl.classList.remove('done-breath'), 680);
}

function decorateInkTip(bub, cooling = false) {
  if (!bub) return;
  // Walk backwards from the trailing DOM edge so large streaming tails (code
  // blocks, tables, long paragraphs) locate the tip in O(depth) instead of
  // traversing every preceding text node.
  let lastInlineText = null;
  let lastAnyText = null;
  const stack = [bub];
  while (stack.length) {
    const cur = stack.pop();
    if (cur.nodeType === 3) {
      if (cur.nodeValue && cur.nodeValue.trim()) {
        lastAnyText = cur;
        const parent = cur.parentElement;
        if (parent && !parent.closest('pre, code, button, .html-card, .code-wrap, script, style')) {
          lastInlineText = cur;
        }
        break;
      }
      continue;
    }
    if (cur.nodeType === 1) {
      for (let child = cur.firstChild; child; child = child.nextSibling) {
        stack.push(child);
      }
    }
  }

  if (lastInlineText && lastInlineText === lastAnyText) {
    const val = lastInlineText.nodeValue;
    const trailLen = Math.min(18, val.length);
    const splitAt = val.length - trailLen;
    const frag = document.createDocumentFragment();
    if (splitAt > 0) {
      frag.appendChild(document.createTextNode(val.slice(0, splitAt)));
    }
    const wake = document.createElement('span');
    wake.className = cooling ? 'ink-wake cooling' : 'ink-wake';
    wake.textContent = val.slice(splitAt);
    frag.appendChild(wake);
    if (cooling) {
      // Once dry, the letters are ordinary text again; the colour behind them would show at their edges.
      wake.addEventListener('animationend', () => {
        const parent = wake.parentNode;
        if (!parent) return;
        wake.replaceWith(wake.textContent);
        parent.normalize();
      }, { once: true });
    }
    if (!cooling) {
      const cur = document.createElement('span');
      cur.className = 'ink-cursor';
      frag.appendChild(cur);
    }
    lastInlineText.parentNode.replaceChild(frag, lastInlineText);
  } else if (!cooling && lastAnyText && lastAnyText.parentElement) {
    const cur = document.createElement('span');
    cur.className = 'ink-cursor';
    lastAnyText.parentElement.appendChild(cur);
  }
}

let pendingAttachments = [];
function fmtAttachSize(n) {
  if (n < 1024) return `${n} B`;
  if (n < 1048576) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1048576).toFixed(1)} MB`;
}
function readFileDataUrl(file) {
  return new Promise((resolve, reject) => {
    const r = new FileReader();
    r.onload = () => resolve(String(r.result || ''));
    r.onerror = () => reject(r.error);
    r.readAsDataURL(file);
  });
}
async function compressImageAttachment(file, dataUrl) {
  if (file.size <= 1200000 || file.type === 'image/gif') {
    return { dataUrl, mime: file.type || 'image/png' };
  }
  try {
    const img = await new Promise((resolve, reject) => {
      const el = new Image();
      el.onload = () => resolve(el);
      el.onerror = reject;
      el.src = dataUrl;
    });
    const maxDim = 1600;
    const scale = Math.min(1, maxDim / Math.max(img.width, img.height));
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, Math.round(img.width * scale));
    canvas.height = Math.max(1, Math.round(img.height * scale));
    canvas.getContext('2d').drawImage(img, 0, 0, canvas.width, canvas.height);
    return { dataUrl: canvas.toDataURL('image/jpeg', 0.86), mime: 'image/jpeg' };
  } catch {
    return { dataUrl, mime: file.type || 'image/png' };
  }
}
function renderAttachTray() {
  syncSendButton();
  const tray = $('#attach-tray');
  if (!tray) return;
  tray.innerHTML = '';
  tray.classList.toggle('hidden', pendingAttachments.length === 0);
  pendingAttachments.forEach((a, idx) => {
    const remove = () => { pendingAttachments.splice(idx, 1); renderAttachTray(); };
    if (a.kind === 'image') {
      const box = document.createElement('div');
      box.className = 'att-thumb';
      const img = document.createElement('img');
      img.src = a.dataUrl;
      img.alt = a.name;
      img.onclick = () => openLightbox?.(a.dataUrl, a.name);
      const x = document.createElement('button');
      x.className = 'att-x';
      x.type = 'button';
      x.textContent = '×';
      x.onclick = remove;
      box.appendChild(img);
      box.appendChild(x);
      tray.appendChild(box);
    } else {
      const chip = document.createElement('div');
      chip.className = 'att-file';
      chip.innerHTML = `<span>📎</span><span class="att-name">${escHtml(a.name)}</span><span class="att-size">${escHtml(a.sizeLabel)}</span>`;
      const x = document.createElement('button');
      x.className = 'att-x';
      x.type = 'button';
      x.textContent = '×';
      x.onclick = remove;
      chip.appendChild(x);
      tray.appendChild(chip);
    }
  });
}
async function ingestDroppedOrPickedFiles(fileList) {
  const list = Array.from(fileList || []);
  for (const file of list) {
    if (pendingAttachments.length >= 8) break;
    if (file.size > 100 * 1024 * 1024) continue;
    try {
      const rawUrl = await readFileDataUrl(file);
      const isImg = (file.type || '').startsWith('image/') || /\.(png|jpe?g|webp|gif|bmp)$/i.test(file.name);
      if (isImg) {
        const { dataUrl, mime } = await compressImageAttachment(file, rawUrl);
        pendingAttachments.push({ kind: 'image', name: file.name || 'image.png', mime, dataUrl, sizeLabel: fmtAttachSize(file.size) });
      } else {
        pendingAttachments.push({ kind: 'file', name: file.name || 'file.bin', mime: file.type || 'application/octet-stream', dataUrl: rawUrl, sizeLabel: fmtAttachSize(file.size) });
      }
    } catch {}
  }
  renderAttachTray();
}


/* ── ReasoningPanel, TIR Activity Bar & File Attachments ───────────────── */

function createReasoningPanel(autoOpen) {
  const getMode = () => window.ModestyOutputMode?.getOutputMode?.() || 'standard';
  const el = document.createElement('div');
  el.className = 'reasoning-panel thinking' + (autoOpen ? ' open' : '');
  const head = document.createElement('button');
  head.className = 'reasoning-head';
  head.type = 'button';
  head.innerHTML = `<span class="reason-pulse"></span><span class="reason-label">Thinking…</span><span class="reason-chev">▸</span>`;
  const body = document.createElement('div');
  body.className = 'reasoning-body';
  let userToggled = false;
  head.onclick = () => {
    userToggled = true;
    const isOpen = el.classList.toggle('open');
    el.classList.toggle('user-opened', isOpen);
  };
  el.appendChild(head);
  el.appendChild(body);
  const labelEl = head.querySelector('.reason-label');
  let pendingChunks = [];
  let reasonRaf = null;

  const flushPending = () => {
    reasonRaf = null;
    if (!pendingChunks.length) return;
    const text = pendingChunks.join('');
    pendingChunks = [];
    body.appendChild(document.createTextNode(text));
    if (el.classList.contains('open')) {
      body.scrollTop = body.scrollHeight;
    }
  };

  return {
    el,
    append(chunk) {
      if (!chunk) return;
      pendingChunks.push(chunk);
      if (!reasonRaf) {
        reasonRaf = requestAnimationFrame(flushPending);
      }
    },
    setLabel(text, whisper = '') {
      if (whisper) {
        labelEl.innerHTML = `${escHtml(text)}<span class="reason-whisper">— ${escHtml(whisper)}</span>`;
      } else {
        labelEl.textContent = text;
      }
    },
    setComplete(fullText, hopCount, elapsedSec) {
      if (reasonRaf) {
        cancelAnimationFrame(reasonRaf);
        reasonRaf = null;
      }
      el.classList.remove('thinking');
      if (fullText != null) {
        pendingChunks = [];
        body.textContent = fullText;
      } else {
        flushPending();
      }
      const parts = [];
      if (elapsedSec != null) parts.push(`Thought for ${elapsedSec}s`);
      else parts.push('Reasoning');
      if (hopCount > 0) parts.push(`${hopCount} step${hopCount === 1 ? '' : 's'}`);
      labelEl.textContent = parts.join(' · ');
      if (!userToggled && getMode() !== 'technical') el.classList.remove('open');
    },
  };
}

function ensureTirBar(row) {
  let wrap = row.querySelector('.tir-activity');
  if (!wrap) {
    wrap = document.createElement('div');
    wrap.className = 'tir-activity';
    wrap._stats = {
      hops: 0,
      hopMs: 0,
      tools: 0,
      rollbacks: 0,
      folds: 0,
      batches: new Map(),
      plainCounts: Object.create(null),
    };

    const headRow = document.createElement('div');
    headRow.className = 'tir-activity-head';

    const summaryBtn = document.createElement('button');
    summaryBtn.type = 'button';
    summaryBtn.className = 'tir-summary-pill';
    summaryBtn.setAttribute('aria-expanded', 'false');
    summaryBtn.innerHTML = '<span class="tir-sum-text">⚡ Activity</span><span class="tir-sum-chev">▸</span>';
    summaryBtn.onclick = () => {
      wrap.dataset.userToggled = '1';
      const open = wrap.classList.toggle('expanded');
      summaryBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
    };

    const splitBtn = document.createElement('button');
    splitBtn.type = 'button';
    splitBtn.className = 'tir-split-link';
    splitBtn.textContent = 'Inspector';
    splitBtn.title = 'Inspect steps in Inspector';
    splitBtn.onclick = () => openSplitCanvas({ tab: 'inside', title: 'TIR & Tool Trace', subtitle: 'Inner-loop hops and outer effects' });

    headRow.appendChild(summaryBtn);
    headRow.appendChild(splitBtn);

    const tray = document.createElement('div');
    tray.className = 'tir-chips-tray';

    wrap.appendChild(headRow);
    wrap.appendChild(tray);
    row.insertBefore(wrap, row.querySelector('.turn-live-bar') || row.querySelector('.bubble'));

    wrap._recordPlainTool = (toolName) => {
      const om = window.ModestyOutputMode;
      if (om?.classifyToolPlainCategory) {
        const cat = om.classifyToolPlainCategory(toolName);
        wrap._stats.plainCounts[cat] = (wrap._stats.plainCounts[cat] || 0) + 1;
      }
    };

    wrap._refreshSummary = () => {
      const s = wrap._stats;
      const om = window.ModestyOutputMode;
      const mode = om?.getOutputMode?.() || 'standard';
      if (wrap.dataset.userToggled !== '1') {
        const shouldExpand = mode === 'technical';
        wrap.classList.toggle('expanded', shouldExpand);
        summaryBtn.setAttribute('aria-expanded', shouldExpand ? 'true' : 'false');
      }
      const label = summaryBtn.querySelector('.tir-sum-text');
      if (mode === 'plain' && om?.narrateToolActivitySummary) {
        const plainSum = om.narrateToolActivitySummary(s.plainCounts);
        if (label) label.textContent = plainSum || 'Activity';
        return;
      }
      const parts = [];
      const batchCount = s.batches ? s.batches.size : 0;
      if (s.hops > 0) {
        if (batchCount > 0) {
          parts.push(
            `⚡ ${s.hops} step${s.hops === 1 ? '' : 's'} (${batchCount} batch${batchCount === 1 ? '' : 'es'}) · ${s.hopMs.toFixed(0)}ms`
          );
        } else {
          parts.push(`⚡ ${s.hops} step${s.hops === 1 ? '' : 's'} · ${s.hopMs.toFixed(0)}ms`);
        }
      }
      if (s.tools > 0) parts.push(`${s.tools} change${s.tools === 1 ? '' : 's'}`);
      if (s.rollbacks > 0) parts.push(`${s.rollbacks} rollback${s.rollbacks === 1 ? '' : 's'}`);
      if (s.folds > 0) parts.push(`${s.folds} compacted`);
      if (label) label.textContent = parts.join(' · ') || '⚡ Activity';
    };
    wrap._refreshSummary();
  }
  return wrap;
}

function renderTirHopChip(act, ev) {
  const ms = Number(ev.latency_ms || 0);
  const ok = ev.ok !== false;
  const tool = ev.tool || 'tir';
  const summary = ev.summary || '';
  const tray = act.querySelector('.tir-chips-tray');
  if (!tray) return;

  act._stats.hops += 1;
  act._stats.hopMs += ms;
  act._recordPlainTool?.(tool);

  const batchId = ev.batch_id ? String(ev.batch_id).trim() : '';
  if (batchId) {
    let group = act._stats.batches.get(batchId);
    if (!group) {
      const details = document.createElement('details');
      details.className = 'tir-batch-group';
      details.dataset.batchId = batchId;

      const sum = document.createElement('summary');
      sum.className = 'tir-chip tir-batch-summary ok';

      const list = document.createElement('div');
      list.className = 'tir-batch-calls';

      details.appendChild(sum);
      details.appendChild(list);
      tray.appendChild(details);

      group = {
        id: batchId,
        count: 0,
        parallel: 0,
        serialized: 0,
        errCount: 0,
        sumMs: 0,
        maxMs: 0,
        wallMs: null,
        details,
        sum,
        list,
      };
      act._stats.batches.set(batchId, group);
    }

    group.count += 1;
    group.sumMs += ms;
    if (ms > group.maxMs) group.maxMs = ms;
    if (!ok) group.errCount += 1;
    if (ev.execution_mode === 'parallel') group.parallel += 1;
    else if (ev.execution_mode === 'serialized') group.serialized += 1;
    if (ev.batch_wall_ms != null && Number.isFinite(Number(ev.batch_wall_ms))) {
      group.wallMs = Number(ev.batch_wall_ms);
    }

    const callItem = document.createElement('div');
    callItem.className = 'tir-batch-call ' + (ok ? 'ok' : 'err');
    const modeTag = ev.execution_mode
      ? `<span class="tir-batch-mode ${escHtml(ev.execution_mode)}">${escHtml(ev.execution_mode)}</span>`
      : '';
    const callTag = ev.call_id
      ? `<span class="tir-batch-call-id">${escHtml(ev.call_id)}</span>`
      : '';
    callItem.innerHTML =
      `<span class="tir-batch-call-tool">${ok ? '✓' : '✗'} ${escHtml(tool)}</span>` +
      modeTag +
      callTag +
      `<span class="tir-chip-ms">${ms.toFixed(1)}ms</span>` +
      (summary ? `<span class="tir-chip-sum">${escHtml(summary)}</span>` : '');
    callItem.title = `${tool}${ev.call_id ? ` [${ev.call_id}]` : ''}: ${summary}`;
    group.list.appendChild(callItem);

    const displayMs = group.wallMs != null ? group.wallMs : group.maxMs;
    const modeSummary = [];
    if (group.parallel > 0) modeSummary.push(`${group.parallel} parallel`);
    if (group.serialized > 0) modeSummary.push(`${group.serialized} serial`);
    if (group.errCount > 0) modeSummary.push(`${group.errCount} err`);
    const metaStr = modeSummary.length ? ` · ${modeSummary.join(', ')}` : '';
    group.sum.className = 'tir-chip tir-batch-summary ' + (group.errCount > 0 ? 'err' : 'ok');
    group.sum.innerHTML =
      `<span>⚡ Batch (${group.count} call${group.count === 1 ? '' : 's'}${escHtml(metaStr)})</span>` +
      `<span class="tir-chip-ms">${displayMs.toFixed(1)}ms</span>`;
  } else {
    const chip = document.createElement('span');
    chip.className = 'tir-chip ' + (ok ? 'ok' : 'err');
    chip.title = `${tool}: ${summary}`;
    chip.innerHTML = `<span>⚡ ${escHtml(tool)}</span><span class="tir-chip-ms">${ms.toFixed(1)}ms</span>${summary ? `<span class="tir-chip-sum">${escHtml(summary)}</span>` : ''}`;
    tray.appendChild(chip);
  }
  act._refreshSummary();
}

function ensureFileAttachBar(row) {
  let bar = row.querySelector('.file-attach-bar');
  if (!bar) {
    bar = document.createElement('div');
    bar.className = 'file-attach-bar';
    row.insertBefore(bar, row.querySelector('.turn-live-bar') || row.querySelector('.bubble'));
  }
  return bar;
}

