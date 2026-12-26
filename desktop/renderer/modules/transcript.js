/* The stored messages of an open chat, kept in step with the gateway by message id.
   The main chat and each split pane hold one. It loads the last page when a chat opens, only
   what is new after that, and older pages as the reader scrolls up. Pictures load one at a
   time, when they come near the screen. A gateway from before `view=chat` answers with its
   whole transcript, which is drawn as one page. */
(() => {
  'use strict';

  const PAGE_ROWS = 40;
  const OLDER_ROWS = 100;
  const MAX_ROWS = 200;
  const PICTURE_PATH = /^\/api\/sessions\/[^/]+\/messages\/\d+\/images\/\d+/;

  function wholeTranscript(list) {
    return {
      messages: list
        .map((m, i) => ({ ...m, id: i + 1 }))
        .filter((m) => m.role !== 'system' && m.role !== 'tool'),
      cursor: null,
      total: list.length,
      older: null,
      reset: true,
    };
  }

  function readAsDataUrl(blob) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(reader.result);
      reader.onerror = () => reject(reader.error);
      reader.readAsDataURL(blob);
    });
  }

  /* drawRow(message) returns { el, chars, prompt } or null for a message that shows nothing.
     isPinned() says whether the view follows the newest message. onOlder() runs after older
     messages were added. */
  function open({ sid, column, scroller, apiFetch, drawRow, isPinned, onOlder }) {
    const rows = new Map(); // message id -> { el, role, chars, prompt }
    let cursor = null;
    let total = 0;
    let older = null;
    let chars = 0;
    let charsKnown = false; // the gateway counted the messages that are not loaded as well
    let earlierPrompt = '';
    let loadingOlder = false;
    let olderFailed = false;
    let olderBtn = null;
    let page = 0; // goes up with every fresh start
    let closed = false;

    async function ask(params) {
      const qs = new URLSearchParams({ view: 'chat', summary: '1', ...params });
      try {
        const r = await apiFetch(`/api/sessions/${encodeURIComponent(sid)}/messages?${qs}`);
        if (!r.ok) return null;
        const reply = await r.json();
        if (Array.isArray(reply)) return wholeTranscript(reply);
        return Array.isArray(reply?.messages) ? reply : null;
      } catch {
        return null;
      }
    }

    /* The last page, or what is new since the page we have. Null if it did not arrive. A chat
       that is redrawn passes how many messages it shows now, so that as many come back. */
    function fetchNew(shown = 0) {
      const limit = Math.min(MAX_ROWS, Math.max(PAGE_ROWS, rows.size, shown));
      return ask(cursor ? { limit, after: cursor } : { limit });
    }

    const isStored = (el) => rows.get(Number(el.dataset.mid))?.el === el;
    const isFixture = (el) => el === olderBtn || el.matches('.empty-state, .split-empty-state');

    function ordered() {
      return [...rows.entries()].sort((a, b) => a[0] - b[0]).map(([, row]) => row);
    }

    function draw(m) {
      const row = drawRow(m);
      if (!row) return null;
      row.role = m.role;
      row.el.dataset.mid = String(m.id);
      return row;
    }

    /* Put a page on screen. Rows the view made itself while a turn ran give way to the stored
       ones. Returns false if the page holds nothing new. */
    function apply(reply) {
      cursor = reply.cursor;
      total = Number(reply.total) || 0;
      if (!reply.reset && reply.messages.length === 0) return false;
      if (reply.reset) {
        page += 1;
        rows.clear();
        older = reply.older ?? null;
        olderFailed = false;
        charsKnown = typeof reply.chars === 'number';
        chars = charsKnown ? reply.chars : 0;
        earlierPrompt = String(reply.last_prompt || '').trim();
      }
      for (const el of [...column.children]) {
        if (!isStored(el) && !isFixture(el)) el.remove();
      }
      const added = document.createDocumentFragment();
      for (const m of reply.messages) {
        const row = draw(m);
        const old = rows.get(m.id);
        if (!row) {
          old?.el.remove();
          rows.delete(m.id);
          continue;
        }
        if (old) old.el.replaceWith(row.el);
        else added.appendChild(row.el);
        rows.set(m.id, row);
        if (!reply.reset || !charsKnown) chars += row.chars - (old?.chars || 0);
      }
      column.appendChild(added);
      paintOlder();
      return true;
    }

    /* Where the reader is, by the message at the top edge. */
    function place() {
      if (isPinned()) return { pinned: true };
      const top = scroller.getBoundingClientRect().top;
      const spot = { scrollTop: scroller.scrollTop };
      for (const el of column.children) {
        if (!el.classList.contains('msg-row')) continue;
        const box = el.getBoundingClientRect();
        if (box.bottom <= top) continue;
        return { ...spot, el, id: Number(el.dataset.mid) || 0, offset: box.top - top };
      }
      return spot;
    }

    function putAt(el, offset) {
      const top = scroller.getBoundingClientRect().top;
      scroller.scrollTop += el.getBoundingClientRect().top - top - offset;
    }

    /* Messages that were just drawn get their real height over the next frames. Stops as soon
       as the reader scrolls. */
    function keepAt(el, offset, frames = 4) {
      const at = scroller.scrollTop;
      requestAnimationFrame(() => {
        if (closed || !el.isConnected || Math.abs(scroller.scrollTop - at) > 1) return;
        putAt(el, offset);
        if (frames > 1) keepAt(el, offset, frames - 1);
      });
    }

    async function restore(spot) {
      if (spot.pinned) {
        scroller.scrollTop = scroller.scrollHeight;
        return;
      }
      const el = spot.el?.isConnected ? spot.el : rows.get(spot.id)?.el;
      if (el) {
        putAt(el, spot.offset);
        if (el !== spot.el) keepAt(el, spot.offset);
      } else if (spot.id && older && spot.id < older && (await loadOlder(MAX_ROWS))) {
        await restore(spot);
      } else {
        scroller.scrollTop = spot.scrollTop;
      }
    }

    /* Change the page without moving what is being read. The browser's own anchoring would
       move it a second time. */
    function hold(change) {
      const spot = place();
      scroller.style.overflowAnchor = 'none';
      change();
      restore(spot);
      requestAnimationFrame(() => { scroller.style.overflowAnchor = ''; });
    }

    function paintOlder(label) {
      if (!older) {
        olderBtn?.remove();
        olderBtn = null;
        return;
      }
      if (!olderBtn) {
        olderBtn = document.createElement('button');
        olderBtn.type = 'button';
        olderBtn.className = 'transcript-older';
        olderBtn.onclick = () => loadOlder();
      }
      olderBtn.textContent = label || 'Show earlier messages';
      const first = column.querySelector(':scope > .msg-row');
      if (olderBtn.nextElementSibling !== first || !olderBtn.isConnected) column.insertBefore(olderBtn, first);
    }

    async function loadOlder(limit = OLDER_ROWS) {
      if (closed || !older || loadingOlder) return false;
      const forPage = page;
      loadingOlder = true;
      paintOlder('Loading earlier messages…');
      const reply = await ask({ limit, before: older });
      loadingOlder = false;
      if (closed) return false;
      if (forPage !== page) {
        paintOlder();
        requestAnimationFrame(nearTop);
        return false;
      }
      olderFailed = !reply || reply.reset;
      if (olderFailed) {
        paintOlder('Earlier messages did not load. Try again');
        return false;
      }
      hold(() => {
        const added = document.createDocumentFragment();
        for (const m of reply.messages) {
          const row = rows.has(m.id) ? null : draw(m);
          if (!row) continue;
          rows.set(m.id, row);
          added.appendChild(row.el);
          if (!charsKnown) chars += row.chars;
        }
        column.insertBefore(added, olderBtn.nextSibling);
        older = reply.older ?? null;
        paintOlder();
        onOlder?.();
      });
      requestAnimationFrame(nearTop);
      return true;
    }

    /* Load ahead of a reader who scrolls up, and until the first page fills the view. */
    function nearTop() {
      const height = scroller.clientHeight;
      if (closed || !older || olderFailed || !height) return;
      if (isPinned() && scroller.scrollHeight > height * 1.5) return;
      if (scroller.scrollTop < height * 1.5) loadOlder();
    }
    /* The view works out in the next frame whether a scroll let go of the bottom. */
    let checking = false;
    function checkTop() {
      if (checking) return;
      checking = true;
      requestAnimationFrame(() => requestAnimationFrame(() => {
        checking = false;
        nearTop();
      }));
    }
    scroller.addEventListener('scroll', checkTop, { passive: true });

    const loaders = new WeakMap();
    const watch = new IntersectionObserver((entries) => {
      for (const { target, isIntersecting } of entries) {
        if (!isIntersecting) continue;
        watch.unobserve(target);
        loaders.get(target)?.();
      }
    }, { root: scroller, rootMargin: '600px 0px' });

    /* A box that becomes the picture. The page cannot give an <img> the gateway token, so the
       picture is fetched like everything else. show(dataUrl) returns the finished element. */
    function picture(path, name, show) {
      const box = document.createElement('button');
      box.type = 'button';
      box.className = 'msg-att-wait';
      box.setAttribute('aria-label', `Loading ${name}`);
      let loading = false;
      const load = async () => {
        if (loading || closed) return;
        loading = true;
        box.textContent = '';
        try {
          const r = await apiFetch(path);
          if (!r.ok) throw new Error(`HTTP ${r.status}`);
          const el = show(await readAsDataUrl(await r.blob()));
          if (el instanceof HTMLImageElement && !el.complete) {
            // Its size is known once it loaded, so the page moves once and in one step.
            await new Promise((done) => { el.onload = done; el.onerror = done; });
          }
          if (box.isConnected) hold(() => box.replaceWith(el));
          else box.replaceWith(el);
        } catch {
          loading = false;
          box.textContent = 'Picture did not load. Try again';
          box.setAttribute('aria-label', `Load ${name} again`);
        }
      };
      box.onclick = load;
      loaders.set(box, load);
      watch.observe(box);
      return box;
    }

    return {
      sid,
      fetchNew,
      apply,
      place,
      restore,
      hold,
      checkTop,
      picture,
      size: () => rows.size,
      total: () => total,
      chars: () => chars,
      elements: () => ordered().map((row) => row.el),
      assistantRows: () => ordered().filter((row) => row.role === 'assistant').map((row) => row.el),
      lastPrompt: () => ordered().reduce((last, row) => row.prompt || last, earlierPrompt),
      close() {
        closed = true;
        scroller.removeEventListener('scroll', checkTop);
        watch.disconnect();
      },
    };
  }

  const isPicturePath = (url) => PICTURE_PATH.test(String(url || ''));

  window.ModestyTranscript = { open, isPicturePath };
})();
