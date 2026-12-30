(() => {
  'use strict';
  if (window.__modestyBridgeInstalled) return;
  window.__modestyBridgeInstalled = true;

  // Set by the shell at startup. Only this script, which runs in the window's own
  // page and never in a frame inside it, can sign a command.
  const KEY = '__MODESTY_BRIDGE_KEY__';
  let seq = 0;
  const pending = new Map();
  const listeners = new Map();

  window.__modestyIpcResolve = (id, ok, value) => {
    const entry = pending.get(id);
    if (!entry) return;
    pending.delete(id);
    if (ok) entry.resolve(value);
    else entry.reject(new Error(String(value || 'IPC error')));
  };

  window.__modestyIpcEmit = (channel, payload) => {
    const set = listeners.get(channel);
    if (!set) return;
    for (const cb of Array.from(set)) {
      try { cb(payload); } catch {}
    }
  };

  function invoke(cmd, args = {}) {
    const id = ++seq;
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      try {
        window.ipc.postMessage(JSON.stringify({ id, cmd, args, key: KEY }));
      } catch (err) {
        pending.delete(id);
        reject(err);
      }
    });
  }

  function on(channel, cb) {
    if (typeof cb !== 'function') return () => {};
    let set = listeners.get(channel);
    if (!set) {
      set = new Set();
      listeners.set(channel, set);
    }
    set.add(cb);
    return () => set.delete(cb);
  }

  window.modestyDesktop = {
    getConfig: () => invoke('desktop:get-config'),
    readHtmlFile: (p) => invoke('desktop:read-html-file', { path: String(p || '') }),
    // Keeps a page in the shell and gives back the path to load it from, so its own script can run.
    stagePiece: (html) => invoke('desktop:stage-piece', { html: String(html || '') }),
    openPath: (p) => invoke('desktop:open-path', { path: String(p || '') }),
    setWallpaper: (title, data) => invoke('desktop:set-wallpaper', { title: String(title || ''), data: String(data || '') }),
    // Puts a copy into the Downloads folder. `data` is base64. A download by link is refused by the shell.
    saveFile: (name, data) => invoke('desktop:save-file', { name: String(name || ''), data: String(data || '') }),
    setGlassWindow: (enabled) => invoke('desktop:set-glass-window', { enabled: Boolean(enabled) }),
    focusWebview: () => invoke('focus_webview'),
    setUiScale: (scale) => invoke('desktop:set-ui-scale', { scale: Number(scale) }),
    getPermissions: () => invoke('desktop:get-permissions'),
    setPermission: (kind, granted) =>
      invoke('desktop:set-permission', { kind: String(kind || ''), granted: Boolean(granted) }),
    onPermissionDenied: (cb) => on('modesty:permission-denied', cb),
    launchDesktopHologram: () => invoke('desktop:launch-hologram'),
    // 'status', 'start' or 'stop' → { installed, running }
    companion: (does) => invoke('desktop:companion', { does: String(does || 'status') }),
    launchWidget: () => invoke('desktop:launch-widget'),
    relaunch: () => invoke('desktop:relaunch'),
    installUpdate: (opts) => invoke('desktop:install-update', opts || {}),
    onUpdateProgress: (cb) => on('modesty:update-progress', cb),
    logError: (source, message, detail) =>
      invoke('desktop:log-error', { source: String(source || ''), message: String(message || ''), detail: String(detail || '') }),
    minimize: () => invoke('window:minimize'),
    maximize: () => invoke('window:maximize'),
    isMaximized: () => invoke('window:is-maximized'),
    startDrag: () => invoke('window:start-drag'),
    startResize: (dir) => invoke('window:start-resize', { dir: String(dir || '') }),
    close: () => invoke('window:close'),
    setAlwaysOnTop: (onTop) => invoke('window:set-always-on-top', { enabled: Boolean(onTop) }),
    setSize: (width, height) => invoke('window:set-size', { width: Number(width), height: Number(height) }),
  };

  window.modestyRequests = {
    getConfig: () => invoke('widget:get-config'),
    show: () => invoke('requests:show'),
    hide: () => invoke('requests:hide'),
    onUpdate: (cb) => on('requests:update', cb),
  };

  window.modestyWidget = {
    getConfig: () => invoke('widget:get-config'),
    setPrefs: (patch) => invoke('widget:set-prefs', patch || {}),
    hide: () => invoke('widget:hide'),
    snap: (corner) => invoke('widget:snap', { corner: String(corner || 'bottom-right') }),
    openFullApp: () => invoke('widget:open-full-app'),
    launchHologram: () => invoke('desktop:launch-hologram'),
    quit: () => invoke('widget:quit'),
    logError: (source, message, detail) =>
      invoke('widget:log-error', { source: String(source || ''), message: String(message || ''), detail: String(detail || '') }),
    onPrefs: (cb) => on('widget:prefs', cb),
    onShown: (cb) => on('widget:shown', cb),
    onHidden: (cb) => on('widget:hidden', cb),
  };
})();
