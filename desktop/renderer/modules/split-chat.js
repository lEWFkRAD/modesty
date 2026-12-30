/* Modesty Desktop — Multi-Pane Split Chat (Up to 4 Identical Live Chats)
 * - Zero dropdowns, zero floating pills: every pane is a pure identical chat canvas
 * - Click any pane to focus it; clicking a sidebar thread opens in the focused pane
 * - Click ▥ on any sidebar thread, drag to the right edge, or press Ctrl+Shift+D to add panes (up to 4)
 * - Right-click any pane to Close that pane, Add a split pane, New chat here, or Equalize widths
 * - Zero-line quiet drag gaps between every adjacent pair of panes (faint hairline on hover/drag)
 */
(function () {
  'use strict';

  window.StudioModules = window.StudioModules || {};

  const DRAG_MIME = 'application/x-modesty-session';
  const MAX_EXTRA_PANES = 3; // Primary + up to 3 extra = 4 live chats side-by-side

  function init(host) {
    const esc = (s) => host.escHtml(String(s ?? ''));
    const escA = (s) => (host.escAttr ? host.escAttr(String(s ?? '')) : esc(s).replace(/"/g, '&quot;').replace(/'/g, '&#39;'));

    const panes = []; // Extra panes: [{ uid, el, dividerEl, sessionId, title, lastUserPrompt, busy, abort, pinnedToBottom, lastScrollTop }]
    const activePaneStreams = new Map(); // Map<sessionId, { sessionId, abort, pane, row, extraNodes, extraHost }>
    let weights = [1]; // Relative flex weights for [primary, ...panes]
    let focusedUid = null; // null => primary (#chat-pane), string => secondary pane.uid
    let paneSeq = 0;

    let dropOverlayEl = null;
    let ctxMenuEl = null;
    let draggingSession = false;
    let primaryWired = false;

    function getStage() { return document.getElementById('chat-stage'); }
    function getPrimaryPane() { return document.getElementById('chat-pane'); }

    function shortModel(m) {
      const s = String(m || 'qwen4-35b-a3b');
      return s.includes('/') ? s.split('/').pop() : s;
    }

    function effortLabel(lvl) {
      return ({ off: 'Off', low: 'Low', medium: 'Med', high: 'High', max: 'Max' })[lvl] || String(lvl || 'High');
    }

    function setFocusedPane(uid) {
      focusedUid = uid;
      const primary = getPrimaryPane();
      const multi = panes.length > 0;
      if (primary) {
        primary.classList.toggle('split-pane-focused', multi && focusedUid === null);
      }
      for (const p of panes) {
        p.el.classList.toggle('split-pane-focused', multi && focusedUid === p.uid);
      }
    }

    function applyWeights() {
      const primary = getPrimaryPane();
      if (!primary) return;
      const stage = getStage();
      const multi = panes.length > 0;
      stage?.classList.toggle('split-chat-open', multi);

      if (!multi) {
        primary.style.flex = '';
        weights = [1];
        setFocusedPane(null);
        return;
      }

      if (weights.length !== panes.length + 1) {
        weights = Array(panes.length + 1).fill(1);
      }
      const total = weights.reduce((a, b) => a + b, 0) || 1;
      const rawPcts = weights.map((w) => (w / total) * 100);
      const pcts = rawPcts.map((p) => Math.floor(p));
      let rem = 100 - pcts.reduce((a, b) => a + b, 0);
      const order = rawPcts.map((p, i) => ({ i, frac: p - pcts[i] })).sort((a, b) => b.frac - a.frac);
      for (let k = 0; k < rem && k < order.length; k++) {
        pcts[order[k].i] += 1;
      }
      primary.style.flex = `${weights[0]} 1 0`;
      panes.forEach((p, idx) => {
        p.el.style.flex = `${weights[idx + 1]} 1 0`;
        const pill = p.dividerEl?.querySelector('.split-ratio-pill');
        if (pill) {
          pill.textContent = `${pcts[idx]} · ${pcts[idx + 1]}`;
        }
      });
      setFocusedPane(focusedUid && panes.some((p) => p.uid === focusedUid) ? focusedUid : null);
    }

    function equalizeWidths() {
      weights = Array(panes.length + 1).fill(1);
      applyWeights();
    }

    function syncAllSecondaryMeta() {
      const m = shortModel(host.getModel?.());
      const e = effortLabel(host.getThinkingLevel?.());
      for (const p of panes) {
        const mEl = p.el.querySelector('.split-model-label');
        const eEl = p.el.querySelector('.split-effort-label');
        const empM = p.el.querySelector('.split-empty-model');
        if (mEl) mEl.textContent = m;
        if (empM) empM.textContent = m;
        if (eEl) eEl.textContent = e;
        const barTitle = p.el.querySelector('.split-pane-title');
        if (barTitle) barTitle.textContent = p.title || 'New chat';
      }
      const primaryTitle = document.querySelector('#chat-pane > .split-pane-bar .split-pane-title');
      if (primaryTitle) {
        const curSid = host.getSessionId?.();
        const sess = (host.getSessions?.() || []).find((s) => s.id === curSid);
        primaryTitle.textContent = (sess?.title || '').trim() || 'Chat 1';
      }
    }

    function syncPaneEmptyLayout(pane) {
      const col = pane.el.querySelector('.split-chat-messages');
      const empty = pane.el.querySelector('.split-empty-state');
      const hasMsgs = Boolean(col?.querySelector('.msg-row'));
      pane.el.classList.toggle('is-empty', !hasMsgs);
      if (empty) empty.classList.toggle('hidden', hasMsgs);
    }

    function scrollPaneBottom(pane, force = false) {
      const sc = pane.el.querySelector('.split-chat-scroll');
      if (!sc) return;
      if (force || pane.pinnedToBottom) {
        pane.pinnedToBottom = true;
        sc.scrollTop = sc.scrollHeight;
        pane.lastScrollTop = sc.scrollTop;
      }
    }

    function setPaneStreamingUi(pane, isBusy) {
      pane.busy = isBusy;
      syncPaneSendButton(pane);
    }

    function paneText(pane) {
      return (pane.el.querySelector('.split-msg-input')?.value || '').trim();
    }

    /* While a turn runs, the button stops it only when there is nothing to send. */
    function syncPaneSendButton(pane) {
      const stops = pane.busy && !paneText(pane);
      pane.el.querySelector('.split-send-ico')?.classList.toggle('hidden', stops);
      pane.el.querySelector('.split-stop-ico')?.classList.toggle('hidden', !stops);
      const btn = pane.el.querySelector('.split-send-btn');
      if (btn) {
        btn.classList.toggle('streaming', stops);
        btn.title = stops ? 'Stop' : pane.busy ? 'Send without stopping the work (Enter)' : 'Send (Enter)';
        btn.setAttribute('aria-label', stops ? 'Stop' : 'Send message');
      }
    }

    function hideCtxMenu() {
      ctxMenuEl?.classList.add('hidden');
    }

    function openCtxMenu(targetUid, x, y) {
      if (panes.length === 0) return;
      if (!ctxMenuEl) {
        ctxMenuEl = document.createElement('div');
        ctxMenuEl.id = 'split-pane-ctx-menu';
        ctxMenuEl.className = 'split-ctx-menu hidden';
        ctxMenuEl.setAttribute('role', 'menu');
        document.body.appendChild(ctxMenuEl);
        document.addEventListener('click', () => hideCtxMenu());
        document.addEventListener('keydown', (e) => {
          if (e.key === 'Escape' && ctxMenuEl && !ctxMenuEl.classList.contains('hidden')) {
            e.preventDefault();
            e.stopPropagation();
            e.stopImmediatePropagation();
            hideCtxMenu();
          }
        });
      }

      const canAdd = panes.length < MAX_EXTRA_PANES;
      const paneNum = targetUid === null ? 1 : panes.findIndex((p) => p.uid === targetUid) + 2;

      ctxMenuEl.innerHTML = `
        <button type="button" class="split-ctx-item danger" data-ctx="close" role="menuitem">
          <span>Close chat ${paneNum}</span>
          <span class="split-ctx-hint">Keep others</span>
        </button>
        ${panes.length > 1 ? `
        <button type="button" class="split-ctx-item danger" data-ctx="close-all" role="menuitem">
          <span>Close all splits</span>
          <span class="split-ctx-hint">Keep chat 1</span>
        </button>` : ''}
        <div class="split-ctx-sep"></div>
        <button type="button" class="split-ctx-item" data-ctx="new" role="menuitem">
          <span>New chat here</span>
        </button>
        ${canAdd ? `
        <button type="button" class="split-ctx-item" data-ctx="add" role="menuitem">
          <span>Add split chat</span>
          <span class="split-ctx-hint">${panes.length + 2} panes</span>
        </button>` : ''}
        <button type="button" class="split-ctx-item" data-ctx="equalize" role="menuitem">
          <span>Equalize widths</span>
        </button>
      `;

      ctxMenuEl.querySelector('[data-ctx="close"]').onclick = () => {
        hideCtxMenu();
        closePane(targetUid);
      };
      ctxMenuEl.querySelector('[data-ctx="close-all"]')?.addEventListener('click', () => {
        hideCtxMenu();
        close();
      });
      ctxMenuEl.querySelector('[data-ctx="new"]').onclick = () => {
        hideCtxMenu();
        if (targetUid === null) {
          setFocusedPane(null);
          host.createNewChat?.();
        } else {
          const p = panes.find((x) => x.uid === targetUid);
          if (p) createPaneSession(p);
        }
      };
      ctxMenuEl.querySelector('[data-ctx="add"]')?.addEventListener('click', () => {
        hideCtxMenu();
        open();
      });
      ctxMenuEl.querySelector('[data-ctx="equalize"]').onclick = () => {
        hideCtxMenu();
        equalizeWidths();
      };

      ctxMenuEl.classList.remove('hidden');
      const mw = ctxMenuEl.offsetWidth || 215;
      const mh = ctxMenuEl.offsetHeight || 170;
      ctxMenuEl.style.left = `${Math.min(window.innerWidth - mw - 12, Math.max(8, x))}px`;
      ctxMenuEl.style.top = `${Math.min(window.innerHeight - mh - 12, Math.max(8, y))}px`;
    }

    function wirePaneInteractions(el, getUid) {
      el.addEventListener('mousedown', () => {
        if (panes.length > 0) setFocusedPane(getUid());
      });
      el.addEventListener('contextmenu', (e) => {
        if (panes.length === 0) return;
        if (e.target.closest('textarea, input, select')) return;
        const selText = window.getSelection?.()?.toString?.() || '';
        if (selText.trim().length > 0) return;
        e.preventDefault();
        openCtxMenu(getUid(), e.clientX, e.clientY);
      });
    }

    function createDivider(pane) {
      const divider = document.createElement('div');
      divider.className = 'split-chat-divider';
      divider.title = 'Drag to resize · Double-click to equalize widths';
      divider.setAttribute('role', 'separator');
      divider.setAttribute('aria-orientation', 'vertical');
      divider.innerHTML = `
        <div class="split-seam-line"></div>
        <div class="split-ratio-pill" aria-hidden="true">50 · 50</div>
      `;

      const updateSeamY = (clientY) => {
        const r = divider.getBoundingClientRect();
        if (r.height > 0) {
          const pct = Math.max(4, Math.min(96, ((clientY - r.top) / r.height) * 100));
          divider.style.setProperty('--seam-y', `${pct.toFixed(1)}%`);
        }
      };

      divider.addEventListener('mousemove', (e) => updateSeamY(e.clientY));
      divider.addEventListener('dblclick', equalizeWidths);

      divider.addEventListener('mousedown', (e) => {
        e.preventDefault();
        const rightIdx = panes.indexOf(pane) + 1;
        if (rightIdx < 1) return;
        const leftIdx = rightIdx - 1;
        const stage = getStage();
        if (!stage) return;

        const stageWidth = stage.getBoundingClientRect().width;
        const startX = e.clientX;
        const totalWeight = weights.reduce((a, b) => a + b, 0) || 1;
        const startLeft = weights[leftIdx];
        const startRight = weights[rightIdx];
        const pairSum = startLeft + startRight;
        const minWeight = Math.min(pairSum * 0.35, totalWeight * 0.16);

        document.body.classList.add('is-resizing-split');
        divider.classList.add('dragging');
        updateSeamY(e.clientY);

        const onMove = (mv) => {
          if (!stageWidth) return;
          updateSeamY(mv.clientY);
          const dxWeight = ((mv.clientX - startX) / stageWidth) * totalWeight;
          let nextLeft = Math.max(minWeight, Math.min(pairSum - minWeight, startLeft + dxWeight));
          const half = pairSum / 2;
          if (Math.abs(nextLeft - half) < totalWeight * 0.012) nextLeft = half;
          weights[leftIdx] = nextLeft;
          weights[rightIdx] = pairSum - nextLeft;
          applyWeights();
        };
        const onUp = () => {
          document.body.classList.remove('is-resizing-split');
          divider.classList.remove('dragging');
          window.removeEventListener('mousemove', onMove);
          window.removeEventListener('mouseup', onUp);
        };
        window.addEventListener('mousemove', onMove);
        window.addEventListener('mouseup', onUp);
      });

      return divider;
    }

    function buildPaneMessage(pane, role, content, reasoningText) {
      const row = document.createElement('div');
      row.className = `msg-row ${role}`;

      if (role === 'assistant' && reasoningText) {
        const rp = document.createElement('div');
        rp.className = 'reasoning-panel';
        const head = document.createElement('button');
        head.type = 'button';
        head.className = 'reasoning-head';
        head.innerHTML = '<span class="reason-pulse"></span><span class="reason-label">Reasoning</span><span class="reason-chev">▸</span>';
        const body = document.createElement('div');
        body.className = 'reasoning-body';
        body.textContent = reasoningText;
        head.onclick = () => rp.classList.toggle('open');
        rp.appendChild(head);
        rp.appendChild(body);
        row.appendChild(rp);
      }

      const bubble = document.createElement('div');
      bubble.className = 'bubble' + (role === 'assistant' ? ' md' : '');
      if (role === 'assistant') {
        if (!content) bubble.classList.add('hidden');
        else bubble.innerHTML = host.renderMarkdown(content, false);
      } else {
        const txt = document.createElement('div');
        txt.textContent = content || '';
        bubble.appendChild(txt);
      }
      row.appendChild(bubble);

      if (role === 'user' && content && content.trim()) {
        const actions = document.createElement('div');
        actions.className = 'user-actions';
        const copyBtn = document.createElement('button');
        copyBtn.type = 'button';
        copyBtn.className = 'fb-btn';
        copyBtn.textContent = 'Copy';
        copyBtn.onclick = () => {
          navigator.clipboard?.writeText(content);
          copyBtn.textContent = 'Copied';
          setTimeout(() => { copyBtn.textContent = 'Copy'; }, 1200);
        };
        const editBtn = document.createElement('button');
        editBtn.type = 'button';
        editBtn.className = 'fb-btn';
        editBtn.textContent = 'Edit';
        editBtn.onclick = () => {
          const ta = pane.el.querySelector('.split-msg-input');
          if (!ta) return;
          ta.value = content;
          ta.dispatchEvent(new Event('input', { bubbles: true }));
          ta.focus();
        };
        actions.appendChild(copyBtn);
        actions.appendChild(editBtn);
        row.appendChild(actions);
      }

      return row;
    }

    function appendPaneMessage(pane, role, content, reasoningText) {
      const col = pane.el.querySelector('.split-chat-messages');
      if (!col) return null;
      const row = buildPaneMessage(pane, role, content, reasoningText);
      col.appendChild(row);
      syncPaneEmptyLayout(pane);
      scrollPaneBottom(pane, role === 'user');
      return row;
    }

    function openPaneTranscript(pane, sid) {
      return window.ModestyTranscript.open({
        sid,
        column: pane.el.querySelector('.split-chat-messages'),
        scroller: pane.el.querySelector('.split-chat-scroll'),
        apiFetch: (path) => host.apiFetch(path),
        drawRow: (m) => {
          const text = typeof m.content === 'string'
            ? m.content
            : (Array.isArray(m.content) ? m.content : []).map((p) => (typeof p === 'string' ? p : (p?.text || ''))).filter(Boolean).join('\n');
          const reasoning = (m.reasoning_content || '').trim();
          const isUser = m.role === 'user';
          if (m.role === 'assistant' && !text.trim() && !reasoning) return null;
          return {
            el: buildPaneMessage(pane, isUser ? 'user' : 'assistant', text, reasoning),
            chars: text.length + reasoning.length,
            prompt: isUser ? text.trim() : '',
          };
        },
        isPinned: () => pane.pinnedToBottom,
      });
    }

    function resetPaneView(pane) {
      const col = pane.el.querySelector('.split-chat-messages');
      const empty = pane.el.querySelector('.split-empty-state');
      if (!col) return;
      pane.transcript?.close();
      pane.transcript = null;
      col.innerHTML = '';
      if (empty) {
        empty.classList.remove('hidden');
        col.appendChild(empty);
      }
      pane.lastUserPrompt = '';
      syncPaneEmptyLayout(pane);
    }

    function findDuplicatePane(sessionId, excludeUid) {
      if (!sessionId) return null;
      if (excludeUid !== null && host.getSessionId?.() === sessionId) {
        return { isPrimary: true, pane: null };
      }
      const other = panes.find((p) => p.uid !== excludeUid && p.sessionId === sessionId);
      if (other) return { isPrimary: false, pane: other };
      return null;
    }

    function detachPaneStream(pane) {
      if (!pane || !pane.sessionId) return;
      const entry = activePaneStreams.get(pane.sessionId);
      if (entry && entry.pane === pane) {
        entry.pane = null;
      }
      pane.abort = null;
      setPaneStreamingUi(pane, false);
    }

    function syncPaneStreamUi(pane) {
      if (!pane) return;
      const entry = pane.sessionId ? activePaneStreams.get(pane.sessionId) : null;
      if (entry) {
        entry.pane = pane;
        pane.abort = entry.abort;
        setPaneStreamingUi(pane, true);
      } else {
        pane.abort = null;
        const backendRunning = Boolean(pane.sessionId && host.isBackendSessionActive?.(pane.sessionId));
        setPaneStreamingUi(pane, backendRunning);
      }
    }

    function onBackendActiveSessionsChanged(_activeIds, finishedIds = []) {
      const finishedSet = new Set(Array.isArray(finishedIds) ? finishedIds : []);
      for (const pane of panes) {
        syncPaneStreamUi(pane);
        if (pane.sessionId && finishedSet.has(pane.sessionId) && !activePaneStreams.has(pane.sessionId)) {
          loadPaneSession(pane, pane.sessionId, pane.title || 'Chat');
        }
      }
    }

    async function loadPaneSession(pane, id, title) {
      if (id) {
        const dup = findDuplicatePane(id, pane.uid);
        if (dup) {
          setFocusedPane(dup.isPrimary ? null : dup.pane.uid);
          host.showToast?.('This thread is already open in another pane — focused existing pane.', 'info');
          return false;
        }
      }
      if (pane.sessionId && pane.sessionId !== id) {
        detachPaneStream(pane);
      } else if (pane.sessionId === id && activePaneStreams.has(id)) {
        syncPaneStreamUi(pane);
        scrollPaneBottom(pane, true);
        return true;
      }
      const hadLiveStreamBeforeFetch = Boolean(id && activePaneStreams.has(id));
      pane.sessionId = id;
      pane.title = title || 'New chat';
      syncPaneStreamUi(pane);

      const col = pane.el.querySelector('.split-chat-messages');
      const empty = pane.el.querySelector('.split-empty-state');
      if (!col) return;
      const known = pane.transcript?.sid === id ? pane.transcript : null;
      const tx = known || openPaneTranscript(pane, id);
      if (!known) {
        pane.transcript?.close();
        pane.transcript = tx;
        col.innerHTML = '';
        if (empty) {
          empty.classList.add('hidden');
          col.appendChild(empty);
        }
      }

      let page = await tx.fetchNew();
      if (pane.sessionId !== id || pane.transcript !== tx) return;
      let liveEntry = activePaneStreams.get(id) || null;
      if (hadLiveStreamBeforeFetch && !liveEntry) {
        page = (await tx.fetchNew()) || page;
        if (pane.sessionId !== id || pane.transcript !== tx) return;
        liveEntry = activePaneStreams.get(id) || null;
      }
      // Without an answer, or without news, what is on screen stays.
      const place = known ? tx.place() : null;
      if (known && (!page || !tx.apply(page))) return;
      if (!known && page) tx.apply(page);
      pane.lastUserPrompt = tx.lastPrompt();
      let count = tx.size();
      const settle = () => {
        if (place) {
          tx.restore(place);
        } else {
          scrollPaneBottom(pane, true);
          requestAnimationFrame(() => scrollPaneBottom(pane, true));
        }
        tx.checkTop();
      };
      liveEntry = activePaneStreams.get(id) || null;
      if (liveEntry) {
        liveEntry.pane = pane;
        if (empty) empty.classList.add('hidden');
        if (liveEntry.row) {
          col.appendChild(liveEntry.row);
          count++;
        }
        if (Array.isArray(liveEntry.extraNodes)) {
          for (const node of liveEntry.extraNodes) {
            if (node && !node.dataset?.dismissed) {
              col.appendChild(node);
            }
          }
        }
        for (const unread of addedMessages()?.rows(id) || []) col.appendChild(unread);
        syncPaneEmptyLayout(pane);
        settle();
        syncPaneStreamUi(pane);
      } else if (count === 0) {
        resetPaneView(pane);
      } else {
        syncPaneEmptyLayout(pane);
        settle();
      }
    }

    async function createPaneSession(pane) {
      try {
        const clientOrigin = String(host.getClientOrigin?.() || '').trim();
        const init = clientOrigin
          ? {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify({ origin: clientOrigin }),
            }
          : { method: 'POST' };
        const r = await host.apiFetch('/api/sessions', init);
        if (r.ok) {
          const d = await r.json();
          pane.sessionId = d.id;
          pane.title = 'New chat';
          resetPaneView(pane);
          await host.refreshSessions?.();
          pane.el.querySelector('.split-msg-input')?.focus();
        }
      } catch {}
    }

    function ensurePaneFileAttachBar(row) {
      let bar = row?.querySelector('.file-attach-bar');
      if (!bar && row) {
        bar = document.createElement('div');
        bar.className = 'file-attach-bar';
        const bub = row.querySelector('.bubble');
        if (bub) row.insertBefore(bar, bub);
        else row.appendChild(bar);
      }
      return bar;
    }

    function finalizePaneStream(streamEntry, targetSid, myAbort, streamResult, streamFailed) {
      if (targetSid && activePaneStreams.get(targetSid) === streamEntry) activePaneStreams.delete(targetSid);
      if (streamEntry.sessionId && activePaneStreams.get(streamEntry.sessionId) === streamEntry) activePaneStreams.delete(streamEntry.sessionId);
      const runCleanup = async () => {
        const finalSid = streamEntry.sessionId || targetSid;
        // Messages the turn did not read are stored in the chat now. Show them from there.
        const hadUnread = Boolean(addedMessages()?.rows(finalSid).length);
        addedMessages()?.forget(finalSid);
        if (!streamResult?.sawDone || streamFailed) await host.pollStatus?.();
        const attachedPane = streamEntry.pane && streamEntry.pane.sessionId === finalSid ? streamEntry.pane : null;
        if (attachedPane) {
          syncPaneStreamUi(attachedPane);
        } else if (streamEntry.pane && streamEntry.pane.abort === myAbort) {
          streamEntry.pane.abort = null;
          setPaneStreamingUi(streamEntry.pane, false);
        }
        host.refreshSessions?.();
        const cutOff = !myAbort.signal.aborted && (!streamResult?.sawDone || streamFailed);
        if (attachedPane && finalSid && (cutOff || hadUnread)) {
          if (!host.isBackendSessionActive?.(finalSid)) {
            await loadPaneSession(attachedPane, finalSid, attachedPane.title || 'Chat');
          }
        }
      };
      return runCleanup();
    }

    function renderPaneApprovalCard(pane, ap, container) {
      if (!ap || !container) return;
      const decide = async (approved, card) => {
        const targetSid = ap.session_id || pane.sessionId;
        if ((targetSid && activePaneStreams.has(targetSid)) || pane.busy) {
          host.showToast?.('Wait for the current turn in this pane to finish first.', 'warn');
          return;
        }
        card.querySelectorAll('button').forEach((b) => { b.disabled = true; });
        const myAbort = new AbortController();
        const streamEntry = {
          sessionId: targetSid,
          abort: myAbort,
          pane,
          row: null,
          extraNodes: [],
          extraHost: document.createElement('div'),
        };
        if (targetSid) activePaneStreams.set(targetSid, streamEntry);
        host.noteTurnStarted?.(targetSid);
        pane.abort = myAbort;
        setPaneStreamingUi(pane, true);
        let streamResult = null;
        let streamFailed = false;
        try {
          const streamFetch = host.apiStreamFetch || host.apiFetch;
          const res = await streamFetch(`/api/approvals/${encodeURIComponent(ap.id)}/decide-stream`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            signal: myAbort.signal,
            body: JSON.stringify({ approve: Boolean(approved) }),
          });
          if (!res.ok) {
            const detail = await res.text().catch(() => '');
            card.querySelectorAll('button').forEach((b) => { b.disabled = false; });
            host.showToast?.(`Approval failed (${res.status})${detail ? ': ' + detail.slice(0, 120) : ''}`, 'warn');
            return;
          }
          card.classList.add('decided');
          card.dataset.dismissed = '1';
          const status = document.createElement('div');
          status.className = 'muted';
          if (ap.delete) status.textContent = approved ? 'You said yes.' : 'Kept. Nothing was deleted.';
          else status.textContent = approved ? 'Approved — continuing…' : 'Denied.';
          card.querySelector('.approval-actions')?.replaceWith(status);
          if (res.body) {
            streamResult = await consumePaneStream(streamEntry, res, performance.now());
          }
        } catch (err) {
          streamFailed = true;
          if (err.name !== 'AbortError') {
            card.querySelectorAll('button').forEach((b) => { b.disabled = false; });
            host.showToast?.(`Approval failed: ${err.message}`, 'warn');
          }
        } finally {
          await finalizePaneStream(streamEntry, targetSid, myAbort, streamResult, streamFailed);
        }
      };
      const card = host.buildApprovalCardDom(ap, decide);
      dropOlderQuestion(container, card, ap);
      container.appendChild(card);
      if (pane && pane.el?.contains(container)) {
        scrollPaneBottom(pane, true);
      }
      return card;
    }

    const addedMessages = () => window.StudioModules?.AddedMessages;

    async function consumePaneStream(streamEntry, res, startedAt) {
      const getAttachedPane = () => {
        const p = streamEntry?.pane || null;
        return p && p.sessionId === streamEntry.sessionId ? p : null;
      };
      // The part of the answer being written. A message read on the way starts a new part below it.
      let row;
      let rp;
      let rpLabel;
      let rpBody;
      let painter;
      let rawReason = '';
      let pendingReason = '';
      let reasonRaf = null;
      let hopCount = 0;
      let partStartedAt = startedAt;
      let sawDone = false;
      let sawError = false;

      const startPart = () => {
        const attached = getAttachedPane();
        if (attached) {
          row = appendPaneMessage(attached, 'assistant', '', '');
        } else {
          row = document.createElement('div');
          row.className = 'msg-row assistant';
          const b = document.createElement('div');
          b.className = 'bubble md';
          row.appendChild(b);
        }
        streamEntry.row = row;
        const bub = row?.querySelector('.bubble');
        rp = document.createElement('div');
        rp.className = 'reasoning-panel thinking';
        rp.innerHTML = `<button type="button" class="reasoning-head"><span class="reason-pulse"></span><span class="reason-label">Thinking…</span><span class="reason-chev">▸</span></button><div class="reasoning-body"></div>`;
        const panel = rp;
        rp.querySelector('.reasoning-head').onclick = () => panel.classList.toggle('open');
        rpLabel = rp.querySelector('.reason-label');
        rpBody = rp.querySelector('.reasoning-body');
        row?.insertBefore(rp, bub);
        painter = host.createStreamMarkdownPainter(bub, () => {
          const attachedPane = getAttachedPane();
          if (attachedPane) scrollPaneBottom(attachedPane, false);
        });
        rawReason = '';
        hopCount = 0;
      };

      const finishPart = () => {
        const sec = ((performance.now() - partStartedAt) / 1000).toFixed(1);
        if (!rawReason.trim() && hopCount === 0) {
          rp.remove();
        } else {
          rp.classList.remove('thinking');
          rpLabel.textContent = `Thought for ${sec}s${hopCount ? ` · ${hopCount} steps` : ''}`;
        }
        flushPendingReason();
        painter.flush();
      };

      /* The turn has read a message of the user. What it says from here on stands below it. */
      const continueBelow = (text) => {
        const sid = streamEntry.sessionId;
        const attached = getAttachedPane();
        const known = addedMessages()?.read(sid, text);
        if (rawReason.trim() || hopCount > 0 || painter.getText().trim()) {
          finishPart();
          partStartedAt = performance.now();
          startPart();
        }
        if (!attached) return;
        attached.lastUserPrompt = text;
        const col = attached.el.querySelector('.split-chat-messages');
        const next = addedMessages()?.rows(sid)[0] || null;
        col?.insertBefore(known || buildPaneMessage(attached, 'user', text, ''), next);
        col?.insertBefore(row, next);
        scrollPaneBottom(attached, false);
      };

      const flushPendingReason = () => {
        reasonRaf = null;
        if (!pendingReason) return;
        rpBody.appendChild(document.createTextNode(pendingReason));
        pendingReason = '';
      };
      const queueReasonDelta = (chunk) => {
        rawReason += chunk;
        pendingReason += chunk;
        if (!reasonRaf) reasonRaf = requestAnimationFrame(flushPendingReason);
      };
      startPart();

      try {
        await host.readSseEvents(res.body.getReader(), (ev) => {
          const kind = ev.event || ev.type;
          if (kind === 'reasoning_delta' && ev.text) {
            painter.markHopBoundary?.();
            queueReasonDelta(ev.text);
          } else if (kind === 'content_delta' && ev.text) {
            rp.classList.remove('thinking');
            painter.append(ev.text);
          } else if (kind === 'user_message') {
            continueBelow(ev.text || '');
          } else if (kind === 'tir_hop') {
            painter.markHopBoundary?.();
            hopCount += 1;
            rpLabel.textContent = `Working · ${hopCount} step${hopCount === 1 ? '' : 's'}…`;
          } else if (kind === 'tool_call_progress' || kind === 'tool_executed') {
            painter.markHopBoundary?.();
          } else if (kind === 'file_attached') {
            const fp = String(ev.path || '');
            const fileRow = row;
            const bar = ensurePaneFileAttachBar(fileRow);
            if (bar && fp) {
              const chip = document.createElement('a');
              chip.className = 'tir-chip ok';
              chip.href = `${host.getApi?.() || ''}/api/file?path=${encodeURIComponent(fp)}`;
              chip.target = '_blank';
              chip.rel = 'noopener noreferrer';
              chip.textContent = '📎 ' + (ev.label || ev.name || 'file');
              chip.title = fp;
              bar.appendChild(chip);
            }
            if (/\.(html?|svg)$/i.test(fp)) {
              const ext = /\.svg$/i.test(fp) ? 'svg' : 'html';
              host.apiFetch(`/api/file?path=${encodeURIComponent(fp)}`)
                .then((r) => (r.ok ? r.text() : ''))
                .then((h) => {
                  if (!h || !h.trim()) return;
                  const slot = document.createElement('div');
                  slot.className = 'inline-attached-artifact';
                  const backtickRuns = h.match(/`+/g);
                  const maxTicks = backtickRuns ? Math.max(...backtickRuns.map((m) => m.length)) : 0;
                  const fence = '`'.repeat(Math.max(3, maxTicks + 1));
                  slot.innerHTML = host.renderMarkdown(`${fence}${ext}\n${h}\n${fence}`, false);
                  fileRow?.appendChild(slot);
                  const attachedPane = getAttachedPane();
                  if (attachedPane) scrollPaneBottom(attachedPane, false);
                }).catch(() => {});
            }
          } else if (kind === 'tool_call_pending' && ev.approval) {
            painter.markHopBoundary?.();
            rpLabel.textContent = `Waiting for approval (${ev.approval.request?.kind || 'effect'})`;
            const attachedPane = getAttachedPane();
            const targetCol = attachedPane ? attachedPane.el.querySelector('.split-chat-messages') : streamEntry.extraHost;
            if (targetCol) {
              const apCard = renderPaneApprovalCard(attachedPane || streamEntry.pane, ev.approval, targetCol);
              if (apCard) streamEntry.extraNodes.push(apCard);
            }
          } else if (kind === 'ask_user') {
            painter.markHopBoundary?.();
            rpLabel.textContent = 'Waiting for your clarification…';
            const attachedPane = getAttachedPane();
            const targetCol = attachedPane ? attachedPane.el.querySelector('.split-chat-messages') : streamEntry.extraHost;
            if (targetCol) {
              const askCard = window.StudioModules?.HarnessErgonomics?.handleAskUser?.(ev, targetCol);
              if (askCard) streamEntry.extraNodes.push(askCard);
            }
          } else if (kind === 'subagent_start') {
            painter.markHopBoundary?.();
            window.StudioModules?.SubagentsPanel?.handleSubagentStart?.({ ...ev, parent_session_id: ev.parent_session_id || streamEntry.sessionId });
          } else if (kind === 'subagent_progress') {
            window.StudioModules?.SubagentsPanel?.handleSubagentProgress?.({ ...ev, parent_session_id: ev.parent_session_id || streamEntry.sessionId });
          } else if (kind === 'subagent_done') {
            painter.markHopBoundary?.();
            window.StudioModules?.SubagentsPanel?.handleSubagentDone?.({ ...ev, parent_session_id: ev.parent_session_id || streamEntry.sessionId });
          } else if (kind === 'error') {
            sawError = true;
            painter.append(`\n\n> **Error:** ${ev.message || 'unknown'}`);
            painter.flush();
          } else if (kind === 'done') {
            sawDone = true;
            host.noteTurnEnded?.(ev.trace?.session_id || streamEntry.sessionId);
            if (ev.trace?.session_id) {
              const prevSid = streamEntry.sessionId;
              streamEntry.sessionId = ev.trace.session_id;
              if (prevSid !== ev.trace.session_id && activePaneStreams.get(prevSid) === streamEntry) {
                activePaneStreams.delete(prevSid);
                activePaneStreams.set(ev.trace.session_id, streamEntry);
              }
              const attachedPane = getAttachedPane();
              if (attachedPane) attachedPane.sessionId = ev.trace.session_id;
            }
            const sec = ((performance.now() - startedAt) / 1000).toFixed(1);
            finishPart();

            const foot = document.createElement('div');
            foot.className = 'msg-footer';
            const meta = document.createElement('span');
            meta.className = 'meta-txt';
            const stepCount = Number(ev.trace?.tir_hops?.length || 0) + Number(ev.trace?.client_tool_calls || 0);
            meta.textContent = `${stepCount} step${stepCount === 1 ? '' : 's'} · ${Number(ev.trace?.decode_tok_s || 0).toFixed(0)} tok/s · ${sec}s`;
            foot.appendChild(meta);
            const finalMd = painter.getText();
            if (finalMd.trim()) {
              const cp = document.createElement('button');
              cp.type = 'button';
              cp.className = 'fb-btn';
              cp.textContent = 'Copy';
              cp.onclick = () => {
                const onCopied = () => {
                  cp.textContent = 'Copied';
                  setTimeout(() => { cp.textContent = 'Copy'; }, 1200);
                };
                if (typeof host.copyToClipboard === 'function') host.copyToClipboard(finalMd, onCopied);
                else navigator.clipboard?.writeText(finalMd).then(onCopied, () => {});
              };
              foot.appendChild(cp);
            }
            row?.appendChild(foot);
          }
        });
      } catch (err) {
        if (err.name !== 'AbortError') {
          sawError = true;
          rp.remove();
          painter.append(`\n\n> **Error:** ${err.message}`);
          painter.flush();
        } else {
          rp.classList.remove('thinking');
          rpLabel.textContent = 'Stopped';
        }
      } finally {
        painter.cancel();
        if (reasonRaf) { cancelAnimationFrame(reasonRaf); reasonRaf = null; }
        flushPendingReason();
        if (!painter.isFinalized() && painter.getText()) painter.flush();
      }
      return { sawDone, sawError };
    }

    function stopPane(pane) {
      if (pane.sessionId) {
        host.apiFetch(`/api/sessions/${encodeURIComponent(pane.sessionId)}/cancel`, { method: 'POST' }).catch(() => {});
        host.noteTurnEnded?.(pane.sessionId);
      }
      if (pane.abort) {
        pane.abort.abort();
      } else {
        setPaneStreamingUi(pane, false);
      }
    }

    /* A second click on the button that just sent a message must not stop the work. */
    function onPaneButton(pane) {
      if (!pane.busy || paneText(pane)) sendInPane(pane);
      else if (performance.now() - (pane.lastSentAt || 0) > 600) stopPane(pane);
    }

    /* Hand a message to the turn that runs in this pane. False when it has just ended, so that
       the message needs a turn of its own. */
    async function joinPaneTurn(pane, text) {
      const sid = pane.sessionId;
      const added = addedMessages();
      const row = added.show(sid, text, appendPaneMessage(pane, 'user', text, ''));
      const { went, error } = await added.send(host.apiFetch, sid, { message: text });
      if (went === 'turn' || !added.withdraw(sid, row)) return true;
      if (went === 'answer') {
        window.StudioModules?.HarnessErgonomics?.answeredInChat?.(pane.el.querySelector('.split-chat-messages'), text);
        return true;
      }
      if (went === 'none') {
        for (let i = 0; i < 60 && activePaneStreams.has(sid); i++) await new Promise((r) => setTimeout(r, 50));
        if (!activePaneStreams.has(sid) && pane.sessionId === sid) return false;
      }
      const ta = pane.el.querySelector('.split-msg-input');
      if (ta && pane.sessionId === sid) {
        ta.value = [text, ta.value].filter((t) => t.trim()).join('\n\n');
        ta.dispatchEvent(new Event('input', { bubbles: true }));
      }
      host.showToast?.(`Not sent: ${error || 'The last turn is still ending. Send it again in a moment.'}`, 'warn');
      return true;
    }

    async function sendInPane(pane) {
      const ta = pane.el.querySelector('.split-msg-input');
      const text = paneText(pane);
      if (!text) return;
      ta.value = '';
      ta.style.height = 'auto';
      pane.lastUserPrompt = text;
      pane.lastSentAt = performance.now();
      syncPaneSendButton(pane);
      if (pane.busy && pane.sessionId && (await joinPaneTurn(pane, text))) return;

      if (!pane.sessionId) {
        await createPaneSession(pane);
      }
      const targetSid = pane.sessionId;
      appendPaneMessage(pane, 'user', text, '');

      const myAbort = new AbortController();
      const streamEntry = {
        sessionId: targetSid,
        abort: myAbort,
        pane,
        row: null,
        extraNodes: [],
        extraHost: document.createElement('div'),
      };
      if (targetSid) activePaneStreams.set(targetSid, streamEntry);
      host.noteTurnStarted?.(targetSid);
      pane.abort = myAbort;
      setPaneStreamingUi(pane, true);
      const startedAt = performance.now();

      let streamResult = null;
      let streamFailed = false;
      try {
        const activeScope = window.StudioModules?.ScopeFrame?.getActive?.()?.name
          || host.getActiveScope?.()?.name
          || 'code';
        const streamFetch = host.apiStreamFetch || host.apiFetch;
        const res = await streamFetch('/api/chat', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            session_id: targetSid,
            message: text,
            model: host.getModel?.(),
            thinking_level: host.getThinkingLevel?.(),
            scope: activeScope,
          }),
          signal: myAbort.signal,
        });
        if (!res.ok || !res.body) throw new Error(`HTTP ${res.status}`);
        streamResult = await consumePaneStream(streamEntry, res, startedAt);
      } catch (err) {
        streamFailed = true;
        if (err.name !== 'AbortError') {
          const attachedPane = streamEntry.pane && streamEntry.pane.sessionId === streamEntry.sessionId ? streamEntry.pane : null;
          if (attachedPane) {
            appendPaneMessage(attachedPane, 'assistant', `> **Error:** ${err.message}`, '');
          }
        }
      } finally {
        await finalizePaneStream(streamEntry, targetSid, myAbort, streamResult, streamFailed);
      }
    }

    function createPane() {
      const stage = getStage();
      if (!stage) return null;

      const uid = 'sp_' + (++paneSeq);
      const GRIP_SVG = '<svg viewBox="0 0 12 12" width="11" height="11" fill="currentColor" aria-hidden="true"><circle cx="4" cy="2.5" r="1"/><circle cx="8" cy="2.5" r="1"/><circle cx="4" cy="6" r="1"/><circle cx="8" cy="6" r="1"/><circle cx="4" cy="9.5" r="1"/><circle cx="8" cy="9.5" r="1"/></svg>';
      const el = document.createElement('div');
      el.className = 'chat-pane split-chat-pane is-empty';
      el.dataset.paneUid = uid;
      el.setAttribute('aria-label', 'Split chat pane');
      el.innerHTML = `
        <div class="split-pane-bar" title="Drag to move or swap chat pane">
          <span class="split-pane-grip">${GRIP_SVG}</span>
          <span class="split-pane-title">New chat</span>
          <button type="button" class="split-pane-close" title="Close pane" aria-label="Close pane">×</button>
        </div>
        <div class="chat-scroll split-chat-scroll">
          <div class="chat-column split-chat-messages">
            <div class="empty-state split-empty-state">
              <img class="empty-wordmark wm-dark-bg" src="assets/wordmark-light-on-transparent.png" alt="Modesty" />
              <img class="empty-wordmark wm-light-bg" src="assets/wordmark-dark-on-transparent.png" alt="Modesty" />
              <h1 class="empty-heading">What shall we build?</h1>
              <p class="empty-sub">
                Running <strong class="split-empty-model">qwen4-35b-a3b</strong> · drag any thread here or start typing.
              </p>
            </div>
          </div>
        </div>
        <div class="composer-dock">
          <div class="composer-card">
            <div class="composer-hairline" aria-hidden="true"></div>
            <textarea class="split-msg-input" rows="1" placeholder="Ask Modesty anything…"></textarea>
            <div class="composer-bar">
              <div class="composer-left">
                <button type="button" class="composer-effort-pill split-meta-chip split-model-chip" title="Uses active model (click to switch)">
                  <span class="pill-spark">✦</span>
                  <span class="split-model-label">qwen4-35b-a3b</span>
                </button>
                <button type="button" class="composer-effort-pill split-meta-chip split-effort-chip" title="Click to cycle thinking effort">
                  <span class="effort-prefix">Thinking:</span>
                  <span class="split-effort-label">High</span>
                  <span class="effort-caret" aria-hidden="true">▾</span>
                </button>
              </div>
              <div class="composer-right">
                <button type="button" class="send-btn split-send-btn" title="Send (Enter)" aria-label="Send message">
                  <svg class="split-send-ico" viewBox="0 0 16 16" width="15" height="15"><path d="M8 13V3.5M4 7.2L8 3.2l4 4" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>
                  <svg class="split-stop-ico hidden" viewBox="0 0 16 16" width="13" height="13"><rect x="3.5" y="3.5" width="9" height="9" rx="1.8" fill="currentColor"/></svg>
                </button>
              </div>
            </div>
          </div>
          <div class="composer-foot">Enter to send · Right-click pane to close or add split</div>
        </div>
      `;

      const pane = {
        uid,
        el,
        dividerEl: null,
        sessionId: null,
        title: 'New chat',
        lastUserPrompt: '',
        busy: false,
        abort: null,
        pinnedToBottom: true,
        lastScrollTop: 0,
        resizeObserver: null,
      };
      pane.dividerEl = createDivider(pane);

      const paneBar = el.querySelector('.split-pane-bar');
      wirePaneBarDrag(paneBar, () => pane.uid, () => pane.title || 'New chat');
      el.querySelector('.split-pane-close')?.addEventListener('click', (e) => {
        e.stopPropagation();
        closePane(pane.uid);
      });

      const inspector = document.getElementById('split-inspector');
      if (inspector) {
        stage.insertBefore(pane.dividerEl, inspector);
        stage.insertBefore(el, inspector);
      } else {
        stage.appendChild(pane.dividerEl);
        stage.appendChild(el);
      }

      wirePaneInteractions(el, () => uid);

      el.querySelector('.split-model-chip')?.addEventListener('click', () => {
        document.getElementById('nocturne-model-trigger')?.click();
      });
      el.querySelector('.split-effort-chip')?.addEventListener('click', () => {
        host.cycleThinkingEffort?.();
        setTimeout(syncAllSecondaryMeta, 40);
      });

      const ta = el.querySelector('.split-msg-input');
      ta?.addEventListener('focus', () => setFocusedPane(uid));
      ta?.addEventListener('input', () => {
        ta.style.height = 'auto';
        ta.style.height = Math.min(ta.scrollHeight, 180) + 'px';
      });
      ta?.addEventListener('keydown', (e) => {
        if (e.key === 'Enter' && !e.shiftKey) {
          e.preventDefault();
          sendInPane(pane);
        } else if (e.key === 'ArrowUp' && !ta.value.trim() && pane.lastUserPrompt) {
          e.preventDefault();
          ta.value = pane.lastUserPrompt;
          ta.dispatchEvent(new Event('input', { bubbles: true }));
          ta.setSelectionRange(ta.value.length, ta.value.length);
        }
      });
      ta?.addEventListener('input', () => syncPaneSendButton(pane));
      el.querySelector('.split-send-btn')?.addEventListener('click', () => onPaneButton(pane));

      const sc = el.querySelector('.split-chat-scroll');
      const col = el.querySelector('.split-chat-messages');
      sc?.addEventListener('scroll', () => {
        const dist = sc.scrollHeight - sc.scrollTop - sc.clientHeight;
        if (dist <= 36) pane.pinnedToBottom = true;
        else if (sc.scrollTop < pane.lastScrollTop - 4) pane.pinnedToBottom = false;
        pane.lastScrollTop = sc.scrollTop;
      }, { passive: true });
      sc?.addEventListener('wheel', (e) => {
        if (e.deltaY < 0) pane.pinnedToBottom = false;
      }, { passive: true });
      if (typeof ResizeObserver !== 'undefined' && col) {
        const ro = new ResizeObserver(() => {
          if (pane.pinnedToBottom) scrollPaneBottom(pane, false);
        });
        ro.observe(col);
        pane.resizeObserver = ro;
      }

      panes.push(pane);
      weights = Array(panes.length + 1).fill(1);
      applyWeights();
      syncAllSecondaryMeta();
      setFocusedPane(uid);
      return pane;
    }

    async function closePane(targetUid) {
      if (panes.length === 0) return;
      hideCtxMenu();

      if (targetUid === null) {
        // Closing primary pane 1: promote pane 2 into primary cleanly, then remove pane 2
        const firstExtra = panes.shift();
        if (!firstExtra) return;
        const keepId = firstExtra.sessionId;
        const keepTitle = firstExtra.title || 'Chat';
        detachPaneStream(firstExtra);
        firstExtra.transcript?.close();
        firstExtra.resizeObserver?.disconnect();
        firstExtra.resizeObserver = null;
        firstExtra.dividerEl?.remove();
        firstExtra.el?.remove();
        weights = Array(panes.length + 1).fill(1);
        applyWeights();
        if (keepId) {
          await host.selectSession?.(keepId, keepTitle);
        } else {
          await host.createNewChat?.();
        }
        setFocusedPane(null);
        return;
      }

      const idx = panes.findIndex((p) => p.uid === targetUid);
      if (idx === -1) return;
      const [removed] = panes.splice(idx, 1);
      detachPaneStream(removed);
      removed.transcript?.close();
      removed.resizeObserver?.disconnect();
      removed.resizeObserver = null;
      removed.dividerEl?.remove();
      removed.el?.remove();
      if (focusedUid === targetUid) focusedUid = panes.length ? panes[Math.max(0, idx - 1)].uid : null;
      weights = Array(panes.length + 1).fill(1);
      applyWeights();
    }

    function ensureBaseWiring() {
      const stage = getStage();
      const primary = getPrimaryPane();
      if (!stage || !primary) return false;

      if (!primaryWired) {
        primaryWired = true;
        if (!primary.querySelector(':scope > .split-pane-bar')) {
          const bar = document.createElement('div');
          bar.className = 'split-pane-bar';
          bar.title = 'Drag to move or swap chat pane';
          bar.innerHTML = '<span class="split-pane-grip"><svg viewBox="0 0 12 12" width="11" height="11" fill="currentColor" aria-hidden="true"><circle cx="4" cy="2.5" r="1"/><circle cx="8" cy="2.5" r="1"/><circle cx="4" cy="6" r="1"/><circle cx="8" cy="6" r="1"/><circle cx="4" cy="9.5" r="1"/><circle cx="8" cy="9.5" r="1"/></svg></span><span class="split-pane-title">Chat 1</span><button type="button" class="split-pane-close" title="Close pane" aria-label="Close pane">×</button>';
          primary.insertBefore(bar, primary.firstChild);
          wirePaneBarDrag(bar, () => null, () => bar.querySelector('.split-pane-title')?.textContent || 'Chat 1');
          bar.querySelector('.split-pane-close')?.addEventListener('click', (e) => {
            e.stopPropagation();
            closePane(null);
          });
        }
        wirePaneInteractions(primary, () => null);
        document.getElementById('msg')?.addEventListener('focus', () => {
          if (panes.length > 0) setFocusedPane(null);
        });
      }

      if (!dropOverlayEl) {
        dropOverlayEl = document.createElement('div');
        dropOverlayEl.id = 'split-drop-overlay';
        dropOverlayEl.className = 'split-drop-overlay hidden';
        stage.appendChild(dropOverlayEl);
        wireDropOverlay(stage);
      }
      return true;
    }

    function rebuildDropZones(mode = 'session', sourceUid = undefined) {
      if (!dropOverlayEl) return [];
      const targets = [];
      if (mode === 'pane') {
        targets.push({
          key: 'primary',
          label: sourceUid === null ? 'Keep in Chat 1' : 'Move to Chat 1',
          ico: sourceUid === null ? '●' : '⇄',
        });
        panes.forEach((p, idx) => {
          const same = sourceUid === p.uid;
          targets.push({
            key: p.uid,
            label: same ? `Keep in Chat ${idx + 2}` : `Move to Chat ${idx + 2}`,
            ico: same ? '●' : '⇄',
          });
        });
      } else if (panes.length === 0) {
        targets.push({ key: 'split-left', label: 'Split Left', ico: '◧' });
        targets.push({ key: 'primary', label: 'Open Here', ico: '▢' });
        targets.push({ key: 'add', label: 'Split Right', ico: '◨' });
      } else {
        targets.push({ key: 'primary', label: 'Open in Chat 1', ico: '◧' });
        panes.forEach((p, idx) => {
          targets.push({ key: p.uid, label: `Open in Chat ${idx + 2}`, ico: '▭' });
        });
        if (panes.length < MAX_EXTRA_PANES) {
          targets.push({ key: 'add', label: `Add Chat ${panes.length + 2}`, ico: '＋' });
        }
      }
      dropOverlayEl.innerHTML = targets.map((t) => `
        <div class="split-drop-zone" data-drop-target="${escA(t.key)}">
          <span class="split-drop-ico">${t.ico}</span>
          <strong>${esc(t.label)}</strong>
        </div>
      `).join('');
      return targets;
    }

    async function swapPanes(sourceUid, targetKey) {
      const targetUid = targetKey === 'primary' ? null : targetKey;
      if (sourceUid === targetUid) return;

      // Secondary <-> Secondary: swap DOM positions and panes array order cleanly in place
      if (sourceUid !== null && targetUid !== null) {
        const idxA = panes.findIndex((p) => p.uid === sourceUid);
        const idxB = panes.findIndex((p) => p.uid === targetUid);
        if (idxA === -1 || idxB === -1) return;
        const tmp = panes[idxA];
        panes[idxA] = panes[idxB];
        panes[idxB] = tmp;
        const stage = getStage();
        const inspector = document.getElementById('split-inspector');
        for (const p of panes) {
          if (inspector && inspector.parentNode === stage) {
            stage.insertBefore(p.dividerEl, inspector);
            stage.insertBefore(p.el, inspector);
          } else if (stage) {
            stage.appendChild(p.dividerEl);
            stage.appendChild(p.el);
          }
        }
        applyWeights();
        syncAllSecondaryMeta();
        setFocusedPane(sourceUid);
        return;
      }

      // Primary <-> Secondary: swap sessions cleanly between primary and target secondary pane
      const secUid = sourceUid === null ? targetUid : sourceUid;
      const secPane = panes.find((p) => p.uid === secUid);
      if (!secPane) return;
      const primId = host.getSessionId?.() || null;
      const primSess = (host.getSessions?.() || []).find((s) => s.id === primId);
      const primTitle = (primSess?.title || '').trim() || 'New chat';
      const secId = secPane.sessionId || null;
      const secTitle = secPane.title || 'New chat';

      // Clear secondary sessionId briefly to avoid duplicate-pane guard blocking the swap
      secPane.sessionId = null;
      if (secId) {
        await host.selectSession?.(secId, secTitle);
      } else {
        await host.createNewChat?.();
      }
      if (primId) {
        await loadPaneSession(secPane, primId, primTitle);
      } else {
        resetPaneView(secPane);
      }
      setFocusedPane(targetUid);
      syncAllSecondaryMeta();
    }

    async function handleSessionDrop(payload, target) {
      if (!payload || !payload.id) return;
      if (target === 'split-left') {
        const prevId = host.getSessionId?.() || null;
        const prevSess = (host.getSessions?.() || []).find((s) => s.id === prevId);
        const prevTitle = (prevSess?.title || '').trim() || 'New chat';
        await host.selectSession?.(payload.id, payload.title || 'Chat');
        if (prevId && prevId !== payload.id) {
          await open(prevId, prevTitle);
        } else {
          await open();
        }
        setFocusedPane(null);
        syncAllSecondaryMeta();
        return;
      }
      if (target === 'primary') {
        const dup = findDuplicatePane(payload.id, null);
        if (dup && !dup.isPrimary) {
          await swapPanes(dup.pane.uid, 'primary');
          return;
        }
        setFocusedPane(null);
        await host.selectSession?.(payload.id, payload.title || 'Chat');
        syncAllSecondaryMeta();
      } else if (target === 'add') {
        await open(payload.id, payload.title || 'New chat');
      } else {
        const pane = panes.find((p) => p.uid === target);
        if (pane) {
          const dup = findDuplicatePane(payload.id, pane.uid);
          if (dup) {
            await swapPanes(dup.isPrimary ? null : dup.pane.uid, pane.uid);
            return;
          }
          setFocusedPane(pane.uid);
          await loadPaneSession(pane, payload.id, payload.title || 'New chat');
          syncAllSecondaryMeta();
        }
      }
    }

    let activePointerDrag = null;

    function startPointerDrag(opts) {
      if (!opts || !ensureBaseWiring()) return;
      const stage = getStage();
      if (!stage || !dropOverlayEl) return;
      if (activePointerDrag) activePointerDrag.cleanup(false);

      const mode = opts.kind === 'pane' ? 'pane' : 'session';
      if (mode === 'session') host.switchView?.('chat');
      const targets = rebuildDropZones(mode, opts.sourceUid);
      dropOverlayEl.classList.remove('hidden');
      document.body.classList.add('is-dragging-chat');

      const ghost = document.createElement('div');
      ghost.className = 'split-drag-ghost';
      ghost.innerHTML = '<svg viewBox="0 0 12 12" width="11" height="11" fill="currentColor" aria-hidden="true"><circle cx="4" cy="2.5" r="1"/><circle cx="8" cy="2.5" r="1"/><circle cx="4" cy="6" r="1"/><circle cx="8" cy="6" r="1"/><circle cx="4" cy="9.5" r="1"/><circle cx="8" cy="9.5" r="1"/></svg><span></span>';
      ghost.querySelector('span').textContent = (opts.title || 'Chat').trim();
      document.body.appendChild(ghost);

      let chosenKey = targets[0]?.key || null;
      const updateAt = (cx, cy) => {
        ghost.style.transform = `translate3d(${Math.round(cx + 12)}px, ${Math.round(cy - 16)}px, 0)`;
        const rect = stage.getBoundingClientRect();
        const inside = cx >= rect.left && cx <= rect.right && cy >= rect.top && cy <= rect.bottom;
        if (!inside) {
          chosenKey = null;
          dropOverlayEl.querySelectorAll('.split-drop-zone').forEach((z) => z.classList.remove('active'));
          return;
        }
        const rel = Math.max(0, Math.min(0.9999, (cx - rect.left) / Math.max(1, rect.width)));
        const idx = Math.floor(rel * Math.max(1, targets.length));
        chosenKey = targets[idx]?.key || null;
        dropOverlayEl.querySelectorAll('.split-drop-zone').forEach((z) => {
          z.classList.toggle('active', z.dataset.dropTarget === chosenKey);
        });
      };
      updateAt(opts.clientX || 0, opts.clientY || 0);

      const onMove = (ev) => {
        ev.preventDefault();
        updateAt(ev.clientX, ev.clientY);
      };
      const onKey = (ev) => {
        if (ev.key === 'Escape') {
          ev.preventDefault();
          cleanup(false);
        }
      };
      const onUp = (ev) => {
        updateAt(ev.clientX, ev.clientY);
        const dropKey = chosenKey;
        cleanup(true, dropKey);
      };
      const cleanup = (commit, dropKey = null) => {
        window.removeEventListener('pointermove', onMove, true);
        window.removeEventListener('pointerup', onUp, true);
        window.removeEventListener('pointercancel', onUp, true);
        window.removeEventListener('keydown', onKey, true);
        ghost.remove();
        dropOverlayEl?.classList.add('hidden');
        document.body.classList.remove('is-dragging-chat');
        activePointerDrag = null;
        if (commit && dropKey) {
          if (mode === 'pane') {
            swapPanes(opts.sourceUid, dropKey);
          } else {
            handleSessionDrop({ id: opts.id, title: opts.title }, dropKey);
          }
        }
      };

      activePointerDrag = { cleanup };
      window.addEventListener('pointermove', onMove, true);
      window.addEventListener('pointerup', onUp, true);
      window.addEventListener('pointercancel', onUp, true);
      window.addEventListener('keydown', onKey, true);
    }

    function wirePaneBarDrag(bar, getUid, getTitle) {
      if (!bar) return;
      bar.addEventListener('pointerdown', (e) => {
        if (e.button !== 0 || e.target.closest('button')) return;
        if (panes.length === 0) return;
        const startX = e.clientX;
        const startY = e.clientY;
        const onMove = (ev) => {
          if (Math.hypot(ev.clientX - startX, ev.clientY - startY) < 6) return;
          stopWatch();
          startPointerDrag({
            kind: 'pane',
            sourceUid: getUid(),
            title: getTitle(),
            clientX: ev.clientX,
            clientY: ev.clientY,
          });
        };
        const stopWatch = () => {
          window.removeEventListener('pointermove', onMove, true);
          window.removeEventListener('pointerup', stopWatch, true);
          window.removeEventListener('pointercancel', stopWatch, true);
        };
        window.addEventListener('pointermove', onMove, true);
        window.addEventListener('pointerup', stopWatch, true);
        window.addEventListener('pointercancel', stopWatch, true);
      });
    }

    function wireDropOverlay(stage) {
      let dragDepth = 0;
      let currentTargets = [];

      const isSessionDrag = (e) => {
        if (draggingSession) return true;
        const types = Array.from(e.dataTransfer?.types || []);
        return types.includes(DRAG_MIME);
      };

      const setActiveTarget = (clientX) => {
        const rect = stage.getBoundingClientRect();
        const count = Math.max(1, currentTargets.length);
        const rel = Math.max(0, Math.min(0.9999, (clientX - rect.left) / Math.max(1, rect.width)));
        const idx = Math.floor(rel * count);
        const chosen = currentTargets[idx]?.key || 'add';
        dropOverlayEl.querySelectorAll('.split-drop-zone').forEach((z) => {
          z.classList.toggle('active', z.dataset.dropTarget === chosen);
        });
        return chosen;
      };

      stage.addEventListener('dragenter', (e) => {
        if (!isSessionDrag(e)) return;
        e.preventDefault();
        if (dragDepth === 0) currentTargets = rebuildDropZones();
        dragDepth++;
        dropOverlayEl.classList.remove('hidden');
        setActiveTarget(e.clientX);
      });

      stage.addEventListener('dragover', (e) => {
        if (!isSessionDrag(e)) return;
        e.preventDefault();
        if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
        if (!currentTargets.length) currentTargets = rebuildDropZones();
        dropOverlayEl.classList.remove('hidden');
        setActiveTarget(e.clientX);
      });

      stage.addEventListener('dragleave', (e) => {
        if (!isSessionDrag(e)) return;
        dragDepth = Math.max(0, dragDepth - 1);
        if (dragDepth === 0) dropOverlayEl.classList.add('hidden');
      });

      stage.addEventListener('drop', (e) => {
        if (!isSessionDrag(e)) return;
        e.preventDefault();
        dragDepth = 0;
        draggingSession = false;
        dropOverlayEl.classList.add('hidden');
        let payload = null;
        try {
          payload = JSON.parse(e.dataTransfer.getData(DRAG_MIME) || '{}');
        } catch {}
        if (!payload || !payload.id) return;
        const target = setActiveTarget(e.clientX);
        handleSessionDrop(payload, target);
      });

      window.addEventListener('dragend', () => {
        dragDepth = 0;
        draggingSession = false;
        dropOverlayEl?.classList.add('hidden');
      });
    }

    async function open(sessionId, title) {
      if (!ensureBaseWiring()) return;
      if (host.isSplitOpen?.()) host.closeSplitCanvas?.();
      host.switchView?.('chat');

      if (sessionId) {
        const existing = findDuplicatePane(sessionId, '__new__');
        if (existing) {
          setFocusedPane(existing.isPrimary ? null : existing.pane.uid);
          host.showToast?.('This thread is already open in another pane — focused existing pane.', 'info');
          return;
        }
      }

      let pane = null;
      if (panes.length < MAX_EXTRA_PANES) {
        pane = createPane();
      } else {
        // Already at max (4 panes): load into focused secondary pane (or last pane)
        pane = panes.find((p) => p.uid === focusedUid) || panes[panes.length - 1];
        host.showToast?.('Max 4 split chats open — loaded into active split pane.', 'info');
      }
      if (!pane) return;

      if (sessionId) {
        await loadPaneSession(pane, sessionId, title);
      } else {
        const usedIds = new Set([host.getSessionId?.(), ...panes.map((p) => p.sessionId)].filter(Boolean));
        const list = host.getSessions?.() || [];
        const other = list.find((s) => !usedIds.has(s.id));
        if (other) {
          await loadPaneSession(pane, other.id, (other.title || '').trim() || 'New chat');
        } else {
          await createPaneSession(pane);
        }
      }
      pane.el.querySelector('.split-msg-input')?.focus();
    }

    function close() {
      hideCtxMenu();
      while (panes.length) {
        const p = panes.pop();
        detachPaneStream(p);
        p.transcript?.close();
        p.resizeObserver?.disconnect();
        p.resizeObserver = null;
        p.dividerEl?.remove();
        p.el?.remove();
      }
      focusedUid = null;
      weights = [1];
      applyWeights();
    }

    function toggle() {
      if (panes.length < MAX_EXTRA_PANES) {
        open();
      } else {
        close();
      }
    }

    function routeSessionClick(id, label) {
      if (panes.length === 0 || focusedUid === null) return false;
      const pane = panes.find((p) => p.uid === focusedUid);
      if (!pane) return false;
      loadPaneSession(pane, id, label || 'New chat');
      return true;
    }

    function onSessionDeleted(id) {
      if (!id) return;
      const running = activePaneStreams.get(id);
      if (running) {
        activePaneStreams.delete(id);
        running.abort.abort();
      }
      for (const p of panes) {
        if (p.sessionId === id) {
          p.abort?.abort();
          p.abort = null;
          setPaneStreamingUi(p, false);
          p.sessionId = null;
          p.title = 'New chat';
          resetPaneView(p);
        }
      }
    }

    function attachDragToSessionItem(item, sessionId, label) {
      item.setAttribute('draggable', 'true');
      item.addEventListener('dragstart', (e) => {
        draggingSession = true;
        item.classList.add('dragging');
        if (e.dataTransfer) {
          e.dataTransfer.effectAllowed = 'move';
          e.dataTransfer.setData(DRAG_MIME, JSON.stringify({ id: sessionId, title: label }));
          e.dataTransfer.setData('text/plain', label);
        }
      });
      item.addEventListener('dragend', () => {
        draggingSession = false;
        item.classList.remove('dragging');
        dropOverlayEl?.classList.add('hidden');
      });
    }

    document.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === 'd') {
        e.preventDefault();
        open();
      }
    });

    ensureBaseWiring();
    host.on?.('session:changed', () => syncAllSecondaryMeta());
    host.on?.('model:changed', () => syncAllSecondaryMeta());
    host.on?.('models:updated', () => syncAllSecondaryMeta());
    document.getElementById('composer-model-select')?.addEventListener('change', () => {
      setTimeout(syncAllSecondaryMeta, 30);
    });
    document.getElementById('composer-effort-popover')?.addEventListener('click', () => {
      setTimeout(syncAllSecondaryMeta, 30);
    });
    document.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && e.key.toLowerCase() === 't') {
        setTimeout(syncAllSecondaryMeta, 60);
      }
    });

    return {
      open,
      close,
      closePane,
      toggle,
      routeSessionClick,
      onSessionDeleted,
      isOpen: () => panes.length > 0,
      openIds: () => panes.map((p) => p.sessionId).filter(Boolean),
      count: () => panes.length + 1,
      isStreaming: () => panes.some((p) => p.busy),
      isSessionRunning: (id) => Boolean(id && activePaneStreams.has(id)),
      abort: () => {
        const target = panes.find((p) => p.uid === focusedUid && p.busy) || panes.find((p) => p.busy);
        if (!target) return;
        if (target.sessionId) {
          host.apiFetch(`/api/sessions/${encodeURIComponent(target.sessionId)}/cancel`, { method: 'POST' }).catch(() => {});
          host.noteTurnEnded?.(target.sessionId);
        }
        target.abort?.abort();
      },
      attachDragToSessionItem,
      startPointerDrag,
      refreshSessions: () => syncAllSecondaryMeta(),
      onBackendActiveSessionsChanged,
    };
  }

  window.StudioModules.SplitChat = {
    _api: null,
    init(host) {
      this._api = init(host);
      return this._api;
    },
    open(id, title) { return this._api?.open?.(id, title); },
    close() { this._api?.close?.(); },
    closePane(uid) { return this._api?.closePane?.(uid); },
    toggle() { this._api?.toggle?.(); },
    routeSessionClick(id, label) { return Boolean(this._api?.routeSessionClick?.(id, label)); },
    onSessionDeleted(id) { this._api?.onSessionDeleted?.(id); },
    isOpen() { return Boolean(this._api?.isOpen?.()); },
    openIds() { return this._api?.openIds?.() || []; },
    count() { return this._api?.count?.() || 1; },
    isStreaming() { return Boolean(this._api?.isStreaming?.()); },
    isSessionRunning(id) { return Boolean(this._api?.isSessionRunning?.(id)); },
    abort() { this._api?.abort?.(); },
    attachDragToSessionItem(el, id, label) { this._api?.attachDragToSessionItem?.(el, id, label); },
    startPointerDrag(opts) { this._api?.startPointerDrag?.(opts); },
    refreshSessions() { this._api?.refreshSessions?.(); },
    onBackendActiveSessionsChanged(activeIds, finishedIds) {
      this._api?.onBackendActiveSessionsChanged?.(activeIds, finishedIds);
    },
  };
})();
