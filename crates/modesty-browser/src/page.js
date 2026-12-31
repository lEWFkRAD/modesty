// Runs inside a page, in a world of its own: the page's scripts can neither see nor change it.
(() => {
  if (globalThis.__modesty) return;
  const M = (globalThis.__modesty = { refs: [] });
  const USABLE = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[contenteditable=""],[contenteditable=true],[onclick],'
    + ['button', 'link', 'checkbox', 'radio', 'tab', 'menuitem', 'option', 'switch', 'combobox', 'textbox', 'searchbox', 'slider'].map((r) => `[role=${r}]`).join(',');
  const SKIP = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'SVG', 'HEAD', 'META', 'LINK', 'OBJECT', 'EMBED']);
  const flat = (s) => String(s ?? '').replace(/\s+/g, ' ').trim();
  const cut = (s, n) => (s.length > n ? `${s.slice(0, n - 1)}…` : s);

  function shown(el) {
    const win = el.ownerDocument.defaultView;
    if (!win || !el.isConnected) return false;
    const css = win.getComputedStyle(el);
    if (css.display === 'none' || css.visibility !== 'visible' || css.opacity === '0') return false;
    const r = el.getBoundingClientRect();
    return r.width > 1 && r.height > 1;
  }

  // Inside a frame of the same site or an open shadow root, else the element's own children.
  function inside(el) {
    if (el.tagName === 'IFRAME' || el.tagName === 'FRAME') {
      try { return el.contentDocument?.body ? [el.contentDocument.body] : []; } catch { return []; }
    }
    if (el.tagName === 'SLOT') return el.assignedNodes().length ? el.assignedNodes() : el.childNodes;
    return el.shadowRoot ? el.shadowRoot.childNodes : el.childNodes;
  }

  const secret = (el) => el.tagName === 'INPUT'
    && (el.type === 'password' || /\b(cc-(number|csc|exp)|one-time-code|(current|new)-password)/.test(el.autocomplete || ''));

  function nameOf(el) {
    const by = flat((el.getAttribute('aria-labelledby') || '').split(/\s+/).filter(Boolean)
      .map((id) => el.getRootNode().getElementById?.(id)?.textContent).join(' '));
    // A label around a menu holds the menu's entries too; its own words are what name it.
    const own = (n) => (n.nodeType === 3 ? n.data : /^(SELECT|TEXTAREA|SCRIPT|STYLE)$/.test(n.tagName) ? '' : [...n.childNodes].map(own).join(' '));
    const label = el.labels?.length ? flat([...el.labels].map(own).join(' ')) : '';
    const field = /^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName);
    return cut(by || flat(el.getAttribute('aria-label')) || label
      || (field ? '' : flat(el.innerText || el.textContent))
      || flat(el.getAttribute('placeholder')) || flat(el.title) || flat(el.querySelector?.('img[alt]')?.alt)
      || (el.tagName === 'INPUT' && /^(submit|button|reset)$/.test(el.type) ? flat(el.value) || el.type : '')
      || flat(el.name) || flat(el.id), 90);
  }

  function kindOf(el) {
    const role = el.getAttribute('role');
    if (role) return role;
    const t = el.tagName;
    if (t === 'A') return 'link';
    if (t === 'SELECT') return 'menu';
    if (t === 'TEXTAREA' || el.isContentEditable) return 'text field';
    if (t !== 'INPUT') return 'button';
    if (/^(submit|button|reset|image)$/.test(el.type)) return 'button';
    if (/^(checkbox|radio|file|range|color)$/.test(el.type)) return el.type;
    return el.type === 'password' ? 'password field' : 'text field';
  }

  function describe(el, ref) {
    const out = { ref, kind: kindOf(el), name: nameOf(el) };
    if (el.disabled || el.getAttribute('aria-disabled') === 'true') out.state = 'cannot be used now';
    else if (el.checked || el.getAttribute('aria-checked') === 'true') out.state = 'ticked';
    else if (el.getAttribute('aria-expanded') === 'true') out.state = 'open';
    if (secret(el)) out.value = el.value ? '(filled in, hidden)' : '';
    else if (el.tagName === 'SELECT') {
      out.value = flat(el.selectedOptions[0]?.textContent);
      out.choices = [...el.options].slice(0, 25).map((o) => cut(flat(o.textContent), 40));
    } else if (out.kind === 'text field') out.value = cut(flat(el.value ?? el.innerText), 80);
    else if (el.tagName === 'A' && /^https?:/.test(el.href)) out.to = cut(el.href, 140);
    return out;
  }

  // The page as text, and everything on it that can be used, both in reading order.
  M.look = ({ from = '', maxText = 8000, maxItems = 80 } = {}) => {
    // With a dialog open, the page behind it cannot be used until the dialog is gone.
    const dialogs = from ? [] : [...document.querySelectorAll('[aria-modal="true"],dialog[open]')]
      .filter((d) => shown(d) && (d.tagName !== 'DIALOG' || d.matches(':modal')));
    const dialog = dialogs[dialogs.length - 1];
    const root = from ? M.get(from) : dialog || document.body;
    if (from && !root) return { missing: from };
    M.refs = [];
    const items = [];
    let text = '';
    let more = 0;
    let steps = 0;
    // The main part comes first, so that long menus do not use up the room. What lies around it
    // follows, and keeps some of the places in the list: the search field is often up there.
    const mains = from || dialog ? [] : [...document.querySelectorAll('main,[role="main"]')].filter(shown);
    const main = mains.length === 1 ? mains[0] : null;
    let places = main ? Math.round(maxItems * 0.75) : maxItems;
    let done = null;
    const add = (s) => { if (text.length <= maxText) text += s; };
    const line = (s = '') => { if (text && !text.endsWith('\n')) add('\n'); add(s); };
    const visit = (node) => {
      if (node === done || ++steps > 60000) return;
      if (node.nodeType === 3) {
        const s = node.data.replace(/\s+/g, ' ');
        if (s.trim() || (s && text && !/\s$/.test(text))) add(/\s$/.test(text) || !text ? s.trimStart() : s);
        return;
      }
      if (node.nodeType !== 1 || SKIP.has(node.tagName.toUpperCase()) || node.getAttribute('aria-hidden') === 'true') return;
      const css = node.ownerDocument.defaultView?.getComputedStyle(node);
      if (!css || css.display === 'none') return;
      if (node.matches(USABLE) && shown(node)) {
        if (items.length < places) {
          M.refs.push(new WeakRef(node));
          items.push(describe(node, `@e${M.refs.length}`));
        } else more += 1;
      }
      if (/^(INPUT|SELECT|TEXTAREA)$/.test(node.tagName)) return;
      const tag = node.tagName;
      const block = tag === 'BR' || tag === 'HR' || !/^(inline|contents|table-cell|ruby)/.test(css.display);
      if (/^H[1-6]$/.test(tag)) line(`${'#'.repeat(Number(tag[1]))} `);
      else if (tag === 'LI') line('- ');
      else if (tag === 'IMG') { const alt = flat(node.alt); if (alt) add(`[picture: ${cut(alt, 80)}] `); return; }
      else if (tag === 'TD' || tag === 'TH') add(text.endsWith('\n') ? '' : ' | ');
      else if (block) line();
      for (const child of inside(node)) visit(child);
      if (/^H[1-6]$/.test(tag) || block) line();
    };
    if (main) {
      visit(main);
      line('(Around it:)');
      done = main;
      places = maxItems;
    }
    if (root) visit(root);
    // Lists of links come out as bare dashes when their text sat in something that is not shown.
    text = text.replace(/^(- |#+ )$/gm, '').replace(/\n{2,}/g, '\n').trim();
    const page = document.scrollingElement || document.documentElement;
    return {
      url: location.href, title: document.title, text: cut(text, maxText), cut: text.length > maxText, items, more, dialog: Boolean(dialog),
      scroll: { at: Math.round(page.scrollTop), view: innerHeight, all: page.scrollHeight },
    };
  };

  M.get = (what) => {
    const n = /^@?e(\d+)$/.exec(what);
    if (n) { const el = M.refs[n[1] - 1]?.deref(); return el?.isConnected ? el : null; }
    try { return document.querySelector(what); } catch { return null; }
  };

  // Where to click, in the coordinates of the window, and whether something lies on top.
  M.spot = (what) => {
    const el = M.get(what);
    if (!el) return { missing: true };
    el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    if (!shown(el)) return { hidden: true };
    const r = [...el.getClientRects()].find((q) => q.width > 1 && q.height > 1) || el.getBoundingClientRect();
    let x = r.left + r.width / 2;
    let y = r.top + r.height / 2;
    const top = el.getRootNode().elementFromPoint?.(x, y);
    const covered = top && !el.contains(top) && !top.contains(el) && !(el.labels && [...el.labels].some((l) => l.contains(top)));
    for (let w = el.ownerDocument.defaultView; w && w !== w.top && w.frameElement; w = w.parent) {
      const f = w.frameElement.getBoundingClientRect();
      x += f.left + w.frameElement.clientLeft;
      y += f.top + w.frameElement.clientTop;
    }
    const opens = /^_blank$|^[^_]/.test(el.closest('a[target],form[target]')?.target || '');
    return { x, y, opens, name: nameOf(el), kind: kindOf(el), covered: covered ? cut(nameOf(top) || top.tagName.toLowerCase(), 60) : '' };
  };

  // Puts the cursor into a field. `clear` marks what is there, so that typing replaces it.
  M.enter = (what, clear) => {
    const el = M.get(what);
    if (!el) return { missing: true };
    if (secret(el)) return { secret: true, name: nameOf(el) };
    if (el.disabled || el.readOnly) return { locked: true, name: nameOf(el) };
    if (!(/^(INPUT|TEXTAREA)$/.test(el.tagName) || el.isContentEditable)) return { wrong: kindOf(el), name: nameOf(el) };
    el.scrollIntoView({ block: 'center', behavior: 'instant' });
    el.focus();
    const sel = el.ownerDocument.defaultView.getSelection();
    if (el.isContentEditable) { sel.selectAllChildren(el); if (!clear) sel.collapseToEnd(); }
    else if (clear) el.select();
    else { try { el.setSelectionRange(el.value.length, el.value.length); } catch {} }
    return { ok: true, empty: clear && !(el.value ?? el.innerText), name: nameOf(el) };
  };

  M.choose = (what, wanted) => {
    const el = M.get(what);
    if (!el) return { missing: true };
    if (el.tagName !== 'SELECT') return { wrong: kindOf(el), name: nameOf(el) };
    const w = flat(wanted).toLowerCase();
    const all = [...el.options];
    const hit = all.find((o) => o.value === wanted || flat(o.textContent).toLowerCase() === w)
      || all.find((o) => flat(o.textContent).toLowerCase().includes(w));
    if (!hit || !w) return { choices: all.slice(0, 40).map((o) => cut(flat(o.textContent), 40)) };
    el.value = hit.value;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return { ok: true, name: nameOf(el), chosen: flat(hit.textContent) };
  };

  M.scroll = (where, by) => {
    const page = document.scrollingElement || document.documentElement;
    const step = by > 0 ? by : Math.round(innerHeight * 0.85);
    const before = page.scrollTop;
    const to = { top: 0, bottom: page.scrollHeight, up: before - step, down: before + step }[where] ?? before + step;
    page.scrollTo({ top: to, behavior: 'instant' });
    return { moved: Math.round(page.scrollTop - before) };
  };

  M.has = (what, text) => (what ? Boolean(M.get(what)) : flat(document.body?.innerText).toLowerCase().includes(flat(text).toLowerCase()));
})();
