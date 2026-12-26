/* Modesty Desktop — Shared Panel Shell Helpers (Zero-Build)
 * Common surface for side-panel modules: formatting, safe URL/clipboard,
 * JSON API wrappers, banners, busy guards, sidebar nav mounting, hotkeys,
 * polling timers, modal glue and DOM ref helpers.
 * Depends on window.ModestyUtils and window.StudioModules.ModalManager.
 */
(() => {
  'use strict';
  const HTML_MAP = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
  const escHtml = (s) => (window.ModestyUtils?.escHtml
    ? window.ModestyUtils.escHtml(s)
    : String(s ?? '').replace(/[&<>"']/g, (c) => HTML_MAP[c]));
  function formatBytes(n) {
    const num = Number(n || 0);
    if (!Number.isFinite(num) || num <= 0) return '';
    if (num >= 1024 * 1024) return `${(num / (1024 * 1024)).toFixed(1)} MB`;
    if (num >= 1024) return `${(num / 1024).toFixed(0)} KB`;
    return `${num} B`;
  }
  function formatMs(ms) {
    const n = Number(ms || 0);
    if (n < 1000) return `${Math.round(n)}ms`;
    const s = Math.floor(n / 1000);
    if (s < 60) return `${s}s`;
    const m = Math.floor(s / 60);
    return m < 60 ? `${m}m ${s % 60}s` : `${Math.floor(m / 60)}h ${m % 60}m`;
  }
  function formatElapsed(ms) {
    const n = Number(ms);
    if (!Number.isFinite(n) || n <= 0) return '0.0s';
    const sec = n / 1000;
    if (sec < 60) return `${sec.toFixed(1)}s`;
    return `${Math.floor(sec / 60)}m${String(Math.floor(sec % 60)).padStart(2, '0')}s`;
  }
  function formatTime(ts) {
    if (!ts) return '';
    try {
      return new Date(ts * 1000).toLocaleString([], { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
    } catch (_) { return ''; }
  }
  function isSafeHttpUrl(raw) {
    try {
      const u = new URL(String(raw || '').trim());
      return u.protocol === 'https:' || u.protocol === 'http:';
    } catch (_) { return false; }
  }
  function openExternalUrl(url) {
    if (!isSafeHttpUrl(url)) return;
    if (window.modestyDesktop?.openPath) window.modestyDesktop.openPath(url).catch(() => {});
    else window.open(url, '_blank', 'noopener,noreferrer');
  }
  async function copyText(text) {
    try {
      if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
        await navigator.clipboard.writeText(text);
        return true;
      }
    } catch (_) {}
    try {
      const ta = document.createElement('textarea');
      ta.value = text;
      ta.style.cssText = 'position:fixed;opacity:0';
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      ta.remove();
      return true;
    } catch (_) { return false; }
  }
  const resolveApiFetch = () => (typeof window.apiFetch === 'function'
    ? window.apiFetch
    : (url, opts) => fetch(url, opts));
  const toast = (msg, kind) => {
    if (typeof window.showToast === 'function') window.showToast(msg, kind || 'ok');
  };
  async function requestJson(apiFetchFn, path, opts) {
    const res = await apiFetchFn(path, opts);
    const text = await res.text().catch(() => '');
    let data = {};
    if (text) {
      try { data = JSON.parse(text); } catch { data = { error: text }; }
    }
    return { ok: res.ok, status: res.status, data: data ?? {}, text };
  }
  function createApiJson({
    apiFetch, showError, networkError = 'Network error contacting gateway', errorKeys = ['error', 'message'],
  } = {}) {
    return async function apiJson(path, opts, { silent = false } = {}) {
      let resp;
      try {
        resp = await apiFetch(path, opts);
      } catch (err) {
        const msg = err?.message || networkError;
        if (!silent) showError(msg);
        throw new Error(msg);
      }
      const text = await resp.text();
      let data = null;
      if (text) {
        try { data = JSON.parse(text); } catch {}
      }
      if (!resp.ok || (data && data.ok === false)) {
        let msg = '';
        if (data) {
          for (const key of errorKeys) {
            if (data[key]) { msg = data[key]; break; }
          }
        }
        // A JSON body with no message in it ("{}") says nothing to a person:
        // show plain text bodies, otherwise name the status.
        if (!msg) msg = !data && text && text.length < 240 ? text : `The gateway refused this request (HTTP ${resp.status}).`;
        if (!silent) showError(msg);
        throw new Error(msg);
      }
      return data || {};
    };
  }
  async function postJson(apiFetchFn, path, body, opts = {}) {
    const res = await apiFetchFn(path, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      ...opts,
      body: JSON.stringify(body || {}),
    });
    const data = await res.json().catch(() => ({}));
    return { ok: res.ok, status: res.status, data: data || {} };
  }
  function createBanners({
    errorBox, errorText, infoBox, infoText, autoHideMs = 3500, scrollOnError = false,
  } = {}) {
    let infoTimer = null;
    return {
      showError(msg) {
        if (!errorBox || !errorText) return;
        errorText.textContent = String(msg || 'Request failed');
        errorBox.classList.remove('hidden');
        if (scrollOnError) errorBox.scrollIntoView?.({ behavior: 'smooth', block: 'nearest' });
      },
      clearError() {
        if (!errorBox || !errorText) return;
        errorBox.classList.add('hidden');
        errorText.textContent = '';
      },
      showInfo(msg) {
        if (!infoBox || !infoText) return;
        infoText.textContent = String(msg || '');
        infoBox.classList.remove('hidden');
        if (infoTimer) clearTimeout(infoTimer);
        infoTimer = setTimeout(() => {
          infoBox.classList.add('hidden');
          infoTimer = null;
        }, autoHideMs);
      },
    };
  }
  async function withBusy(buttons, fn) {
    const list = (Array.isArray(buttons) ? buttons : [buttons]).filter(Boolean);
    if (list.some((b) => b.disabled)) return;
    list.forEach((b) => { b.disabled = true; });
    try { return await fn(); } finally { list.forEach((b) => { b.disabled = false; }); }
  }
  function button({
    text = '', html = '', className = 'btn-ghost conn-sm', onClick, title, dataset, disabled = false, type = 'button',
  } = {}) {
    const el = document.createElement('button');
    el.type = type;
    el.className = className;
    if (text) el.textContent = text;
    if (html) el.innerHTML = html;
    if (title) el.title = title;
    if (dataset) Object.assign(el.dataset, dataset);
    if (disabled) el.disabled = true;
    if (onClick) el.onclick = onClick;
    return el;
  }
  const refs = (root, ids) => ids.map((id) => root.querySelector(`#${id}`));
  function mountSidebarNavButton({ id, title, html, afterId } = {}) {
    const navBtn = document.createElement('button');
    navBtn.type = 'button';
    navBtn.className = 'peers-nav-btn';
    navBtn.id = id;
    navBtn.title = title || '';
    navBtn.innerHTML = html || '';
    const sidebarBottom = document.querySelector('.sidebar-bottom .nav')?.parentElement
      || document.querySelector('.sidebar-bottom');
    if (sidebarBottom) {
      const after = afterId ? document.getElementById(afterId) : null;
      if (after && after.parentElement === sidebarBottom) {
        sidebarBottom.insertBefore(navBtn, after.nextSibling);
      } else {
        sidebarBottom.insertBefore(navBtn, sidebarBottom.firstChild);
      }
    }
    return navBtn;
  }
  function wireBackdropClose(backdrop, onClose) {
    if (!backdrop) return;
    backdrop.addEventListener('click', (e) => { if (e.target === backdrop) onClose(); });
  }
  function openModal(backdrop, onClose, opts) {
    if (!backdrop) return;
    backdrop.classList.remove('hidden');
    window.StudioModules?.ModalManager?.open?.(backdrop, onClose, opts);
  }
  function closeModal(backdrop) {
    if (!backdrop) return;
    backdrop.classList.add('hidden');
    window.StudioModules?.ModalManager?.close?.(backdrop);
  }
  function bindHotkey(key, handler, { stop = false, target = document } = {}) {
    const want = String(key || '').toLowerCase();
    target.addEventListener('keydown', (e) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === want) {
        e.preventDefault();
        if (stop) e.stopImmediatePropagation();
        handler(e);
      }
    });
  }
  function createInterval(fn, ms) {
    let timer = null;
    return {
      start() { if (!timer) timer = setInterval(fn, ms); },
      restart() { if (timer) clearInterval(timer); timer = setInterval(fn, ms); },
      stop() { if (timer) { clearInterval(timer); timer = null; } },
      get active() { return Boolean(timer); },
    };
  }
  function createTimeoutLoop(fn, delayFn) {
    let timer = null;
    return {
      schedule() {
        if (timer) clearTimeout(timer);
        const ms = typeof delayFn === 'function' ? delayFn() : delayFn;
        timer = setTimeout(() => { timer = null; fn(); }, ms);
      },
      cancel() { if (timer) { clearTimeout(timer); timer = null; } },
      get scheduled() { return Boolean(timer); },
    };
  }
  window.PanelShell = {
    escHtml, escAttr: escHtml, formatBytes, formatMs, formatElapsed, formatTime,
    isSafeHttpUrl, openExternalUrl, copyText, resolveApiFetch, toast,
    requestJson, createApiJson, postJson, createBanners, withBusy, button, refs,
    mountSidebarNavButton, wireBackdropClose, openModal, closeModal, bindHotkey,
    createInterval, createTimeoutLoop,
  };
})();
