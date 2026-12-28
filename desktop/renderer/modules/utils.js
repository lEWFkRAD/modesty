'use strict';
(() => {
  const HTML_MAP = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
  function escHtml(s) {
    return String(s ?? '').replace(/[&<>"']/g, (c) => HTML_MAP[c]);
  }
  const $ = (sel, root = document) => (root || document).querySelector(sel);
  const $$ = (sel, root = document) => Array.from((root || document).querySelectorAll(sel));

  function createApiFetch({ getBase, getToken, getHeaders } = {}) {
    return function apiFetch(path, opts = {}) {
      const base = String((typeof getBase === 'function' ? getBase() : '') || '').replace(/\/+$/, '');
      const url = /^https?:\/\//i.test(path) ? path : `${base}${path}`;
      const headers = new Headers(opts.headers || {});
      const token = typeof getToken === 'function' ? getToken() : '';
      if (token && !headers.has('Authorization')) {
        headers.set('Authorization', `Bearer ${token}`);
      }
      if (typeof getHeaders === 'function') {
        const extra = getHeaders(path, opts) || {};
        for (const [k, v] of Object.entries(extra)) {
          if (v != null && !headers.has(k)) headers.set(k, String(v));
        }
      }
      return fetch(url, { ...opts, headers });
    };
  }

  async function fetchJson(apiFetchFn, path, opts = {}) {
    const res = await apiFetchFn(path, opts);
    const data = await res.json().catch(() => null);
    return { ok: res.ok, status: res.status, data, res };
  }

  /** A blob as base64 text, the form in which bytes reach the shell. */
  function blobToBase64(blob) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result || '').replace(/^data:[^,]*,/, ''));
      reader.onerror = () => reject(reader.error || new Error('read failed'));
      reader.readAsDataURL(blob);
    });
  }

  /**
   * Puts a copy of `blob` into the Downloads folder and gives back the name it got there.
   * The desktop shell refuses downloads by link, because nothing but the app's own page may
   * load in its window. It writes the file itself. A plain browser takes the link.
   */
  async function saveFile(name, blob) {
    const save = window.modestyDesktop?.saveFile;
    if (typeof save === 'function') {
      const res = await save(name, await blobToBase64(blob));
      if (!res?.ok) throw new Error(res?.error || 'The file could not be saved.');
      return res.name || name;
    }
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = name;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 4000);
    return name;
  }

  window.ModestyUtils = {
    blobToBase64,
    saveFile,
    escHtml,
    escapeHtml: escHtml,
    $,
    $$,
    createApiFetch,
    fetchJson,
  };
})();
