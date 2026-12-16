"use strict";

/**
 * Persistent Multi-Tab Chromium 134 + Native CDP 1.3 Agent Browser Daemon for Modesty.
 *
 * Runs inside Electron's Chromium 134 engine with zero external downloads:
 * - Persistent browser profile & cookie/storage partition (~/.modesty/browser-profile)
 * - True multi-tab session manager (t1, t2, ...) with history, console & network logs
 * - Native Chrome DevTools Protocol 1.3 attached per tab (webContents.debugger) for
 *   trusted mouse/keyboard input, full-page/annotated screenshots, & JS evaluation
 * - Interactive DOM Accessibility Snapshot with stable @e1..@e120 element refs
 * - Strict SSRF protection across all navigations, redirects, subrequests, and popups
 * - Clean CAPTCHA / anti-bot gate detection (reports block, never attempts bypass)
 *
 * Protocol (--daemon mode):
 *   Reads one JSON request per line on stdin:  {"id": 1, "action": "...", ...}
 *   Writes one JSON response per line on stdout: __MODESTY_BROWSER_RESP__:{...}
 */

const dns = require("dns");
const fs = require("fs");
const os = require("os");
const path = require("path");
const readline = require("readline");
const { app, BrowserWindow, session } = require("electron");

const RESULT_PREFIX = "__MODESTY_BROWSER_RESULT__:";
const DAEMON_PREFIX = "__MODESTY_BROWSER_RESP__:";
const NAV_TIMEOUT_MS = 25000;
const STDIN_TIMEOUT_MS = 5000;
const MAX_TABS = 12;
const MAX_CONSOLE_LOGS = 120;
const MAX_NET_ERRORS = 80;
const MAX_NETWORK_LOG = 80;
const MAX_DOWNLOADS = 50;
const MAX_FRAMES = 12;
const MAX_FRAME_DEPTH = 4;
const USER_AGENT =
  "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

const IS_DAEMON = process.argv.includes("--daemon");
const STEALTH = process.env.MODESTY_BROWSER_STEALTH !== "0";
const HUMAN_DEFAULT = process.env.MODESTY_BROWSER_HUMAN !== "0";
const PROFILE_DIR =
  process.env.MODESTY_BROWSER_PROFILE_DIR ||
  path.join(os.homedir(), ".modesty", "browser-profile");
const SCRATCH_DIR =
  process.env.MODESTY_SCRATCH_DIR || path.join(os.homedir(), ".modesty", "scratch");
const DOWNLOAD_DIR = path.join(SCRATCH_DIR, "browser-downloads");

try {
  fs.mkdirSync(PROFILE_DIR, { recursive: true, mode: 0o700 });
  try { fs.chmodSync(PROFILE_DIR, 0o700); } catch {}
  app.setPath("userData", PROFILE_DIR);
} catch {
  // fall back to default userData if profile dir cannot be created
}

app.disableHardwareAcceleration();
app.commandLine.appendSwitch("disable-gpu");
app.commandLine.appendSwitch("disable-dev-shm-usage");
app.commandLine.appendSwitch("mute-audio");
app.commandLine.appendSwitch("disable-background-timer-throttling");
app.commandLine.appendSwitch("disable-renderer-backgrounding");

function emitSingle(obj) {
  process.stdout.write(`${RESULT_PREFIX}${JSON.stringify(obj)}\n`);
}

function emitDaemon(id, obj) {
  process.stdout.write(`${DAEMON_PREFIX}${JSON.stringify({ id, ...obj })}\n`);
}

function sleep(ms) {
  const clamped = Math.max(0, Math.min(Number(ms) || 0, 20000));
  return new Promise((resolve) => setTimeout(resolve, clamped));
}

// ── Strict SSRF Validation ──────────────────────────────────────────────────

function checkIpv4Octets(octets, allowLocalhost, rawHost) {
  if (octets.length !== 4 || octets.some((n) => !Number.isInteger(n) || n < 0 || n > 255)) {
    return `Invalid IPv4 address: ${rawHost}`;
  }
  const [a, b] = octets;
  if (a === 127) {
    return allowLocalhost ? null : "Loopback IPv4 blocked (set allow_localhost=true to permit)";
  }
  if (a === 0) return "Unspecified IPv4 blocked";
  if (a === 10) return "Private RFC1918 IPv4 (10/8) blocked";
  if (a === 172 && b >= 16 && b <= 31) return "Private RFC1918 IPv4 (172.16/12) blocked";
  if (a === 192 && b === 168) return "Private RFC1918 IPv4 (192.168/16) blocked";
  if (a === 169 && b === 254) return "Link-local/metadata IPv4 (169.254/16) blocked";
  if (a === 100 && b >= 64 && b <= 127) return "CGNAT IPv4 (100.64/10) blocked";
  if (a >= 224) return "Multicast/reserved IPv4 blocked";
  return null;
}

function parseIpv6Groups(rawHost) {
  let s = rawHost.toLowerCase();
  const pct = s.indexOf("%");
  if (pct !== -1) s = s.slice(0, pct);

  const lastColon = s.lastIndexOf(":");
  if (lastColon !== -1 && s.slice(lastColon + 1).includes(".")) {
    const v4Part = s.slice(lastColon + 1);
    const m = v4Part.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
    if (!m) return null;
    const octs = m.slice(1).map((x) => Number(x));
    if (octs.some((n) => n < 0 || n > 255)) return null;
    const hi = ((octs[0] << 8) | octs[1]).toString(16);
    const lo = ((octs[2] << 8) | octs[3]).toString(16);
    s = `${s.slice(0, lastColon + 1)}${hi}:${lo}`;
  }

  const dblParts = s.split("::");
  if (dblParts.length > 2) return null;

  const parseSide = (part) => {
    if (!part) return [];
    const tokens = part.split(":");
    const out = [];
    for (const tok of tokens) {
      if (!/^[0-9a-f]{1,4}$/.test(tok)) return null;
      out.push(parseInt(tok, 16));
    }
    return out;
  };

  if (dblParts.length === 1) {
    const groups = parseSide(dblParts[0]);
    return groups && groups.length === 8 ? groups : null;
  }

  const left = parseSide(dblParts[0]);
  const right = parseSide(dblParts[1]);
  if (!left || !right) return null;
  const missing = 8 - (left.length + right.length);
  if (missing < 1) return null;
  return [...left, ...new Array(missing).fill(0), ...right];
}

function checkIpLiteral(ipStr, allowLocalhost) {
  const host = String(ipStr || "").toLowerCase().replace(/^\[|\]$/g, "");
  if (host.includes(":")) {
    const g = parseIpv6Groups(host);
    if (!g) return `Invalid IPv6 address blocked: ${host}`;
    const allZero6 = g[0] === 0 && g[1] === 0 && g[2] === 0 && g[3] === 0 && g[4] === 0 && g[5] === 0;
    const allZero5 = g[0] === 0 && g[1] === 0 && g[2] === 0 && g[3] === 0 && g[4] === 0;
    if (allZero6 && g[6] === 0 && g[7] === 0) return "Unspecified IPv6 address (::) blocked";
    if (allZero6 && g[6] === 0 && g[7] === 1) {
      return allowLocalhost ? null : "Loopback IPv6 (::1) blocked (set allow_localhost=true to permit)";
    }
    if (allZero5 && g[5] === 0xffff) {
      const octets = [(g[6] >> 8) & 0xff, g[6] & 0xff, (g[7] >> 8) & 0xff, g[7] & 0xff];
      return checkIpv4Octets(octets, allowLocalhost, host);
    }
    if (g[0] === 0x0064 && g[1] === 0xff9b && ((g[2] === 0 && g[3] === 0 && g[4] === 0 && g[5] === 0) || g[2] === 0x0001)) {
      return `NAT64 IPv6 address blocked: ${host}`;
    }
    if ((g[0] & 0xffc0) === 0xfe80) return `Link-local IPv6 blocked: ${host}`;
    if ((g[0] & 0xfe00) === 0xfc00) return `Private ULA IPv6 blocked: ${host}`;
    if ((g[0] & 0xffc0) === 0xfec0) return `Site-local IPv6 blocked: ${host}`;
    if ((g[0] & 0xff00) === 0xff00) return `Multicast IPv6 blocked: ${host}`;
    if (g[0] === 0x2002) {
      const octets = [(g[1] >> 8) & 0xff, g[1] & 0xff, (g[2] >> 8) & 0xff, g[2] & 0xff];
      return checkIpv4Octets(octets, allowLocalhost, host);
    }
    return null;
  }
  const ipv4Match = host.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (ipv4Match) {
    return checkIpv4Octets(ipv4Match.slice(1).map(Number), allowLocalhost, host);
  }
  return null;
}

function isLoopbackHost(rawUrl) {
  try {
    const u = new URL(rawUrl);
    const h = (u.hostname || "").toLowerCase().replace(/^\[|\]$/g, "").replace(/\.+$/, "");
    return h === "localhost" || h.endsWith(".localhost") || h === "127.0.0.1" || h === "::1" || h.startsWith("127.");
  } catch {
    return false;
  }
}

function isBlockedHostnameOrIp(rawUrl, allowLocalhost) {
  let parsed;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return "Invalid URL";
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return `Disallowed URL scheme: ${parsed.protocol}`;
  }

  let host = (parsed.hostname || "").toLowerCase().replace(/^\[|\]$/g, "").replace(/\.+$/, "");
  if (!host) return "Missing hostname";

  const metadataHosts = new Set([
    "metadata.google.internal",
    "metadata.goog",
    "instance-data",
    "host.docker.internal",
    "ip6-localhost",
    "ip6-loopback",
    "169.254.169.254",
    "fd00:ec2::254",
  ]);
  if (metadataHosts.has(host)) return `Blocked internal/metadata host: ${host}`;
  if (
    host.endsWith(".internal") ||
    host.endsWith(".local") ||
    host.endsWith(".cluster.local")
  ) {
    return `Blocked internal domain: ${host}`;
  }

  if (host === "localhost" || host.endsWith(".localhost")) {
    return allowLocalhost ? null : "Loopback host blocked (set allow_localhost=true to permit)";
  }

  return checkIpLiteral(host, allowLocalhost);
}

const dnsPublicCache = new Map(); // `${host}|${allowLocalhost}` -> expiresAtMs
const DNS_CACHE_TTL_MS = 30000;

async function checkUrlWithDns(rawUrl, allowLocalhost) {
  const staticReason = isBlockedHostnameOrIp(rawUrl, allowLocalhost);
  if (staticReason) return staticReason;

  let parsed;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return "Invalid URL";
  }
  const host = (parsed.hostname || "").toLowerCase().replace(/^\[|\]$/g, "").replace(/\.+$/, "");
  if (!host) return "Missing hostname";
  if (host === "localhost" || host.endsWith(".localhost")) {
    return allowLocalhost ? null : "Loopback host blocked (set allow_localhost=true to permit)";
  }
  if (host.includes(":") || /^\d{1,3}(\.\d{1,3}){3}$/.test(host)) {
    return checkIpLiteral(host, allowLocalhost);
  }

  const cacheKey = `${host}|${allowLocalhost ? 1 : 0}`;
  const cachedUntil = dnsPublicCache.get(cacheKey);
  if (cachedUntil && cachedUntil > Date.now()) {
    return null;
  }

  let addrs;
  try {
    addrs = await dns.promises.lookup(host, { all: true, verbatim: true });
  } catch (err) {
    return `DNS resolution failed for ${host}: ${err && err.message ? err.message : err}`;
  }
  if (!Array.isArray(addrs) || addrs.length === 0) {
    return `DNS resolution returned no addresses for ${host}`;
  }
  for (const entry of addrs) {
    const ipReason = checkIpLiteral(entry.address, allowLocalhost);
    if (ipReason) {
      return `DNS resolved ${host} -> ${entry.address}: ${ipReason}`;
    }
  }
  if (dnsPublicCache.size > 512) {
    dnsPublicCache.clear();
  }
  dnsPublicCache.set(cacheKey, Date.now() + DNS_CACHE_TTL_MS);
  return null;
}

// ── Persistent Multi-Tab + Native CDP Browser State ─────────────────────────

let sharedSession = null;
const tabs = new Map(); // tabId -> { id, win, allowLocalhost, consoleLogs, networkErrors, ... }
let activeTabId = null;
let tabSeq = 0;
const downloads = [];

// ── Realistic Fingerprint Normalization (page-visible only, no network tricks) ─

const STEALTH_JS = `(() => {
  try {
    Object.defineProperty(Navigator.prototype, "webdriver", { get: () => false, configurable: true });
    if (!window.chrome) {
      Object.defineProperty(window, "chrome", {
        value: {
          runtime: {},
          app: { isInstalled: false, InstallState: { DISABLED: "disabled", INSTALLED: "installed", NOT_INSTALLED: "not_installed" }, RunningState: { CANNOT_RUN: "cannot_run", READY_TO_RUN: "ready_to_run", RUNNING: "running" } },
          loadTimes: function () { return { requestTime: performance.now() / 1000, startLoadTime: performance.now() / 1000, commitLoadTime: performance.now() / 1000, finishDocumentLoadTime: 0, finishLoadTime: 0, firstPaintTime: 0, firstPaintAfterLoadTime: 0, navigationType: "Other", wasFetchedViaSpdy: true, wasNpnNegotiated: true, npnNegotiatedProtocol: "h2", wasAlternateProtocolAvailable: false, connectionInfo: "h2" }; },
          csi: function () { return { onloadT: performance.now(), pageT: performance.now(), startE: 0, tran: 15 }; },
        },
        configurable: true,
      });
    }
    for (const k of ["width", "height", "availWidth", "availHeight", "availLeft", "availTop", "colorDepth", "pixelDepth"]) {
      const fakeScreen = { width: 1920, height: 1080, availWidth: 1920, availHeight: 1040, availLeft: 0, availTop: 0, colorDepth: 24, pixelDepth: 24 };
      try {
        Object.defineProperty(Screen.prototype, k, { get: () => fakeScreen[k], configurable: true });
      } catch {}
    }
    const uaBrands = [
      { brand: "Not(A:Brand", version: "24" },
      { brand: "Chromium", version: "134" },
      { brand: "Google Chrome", version: "134" },
    ];
    const uaData = {
      brands: uaBrands,
      mobile: false,
      platform: "Linux",
      getHighEntropyValues: function (hints) {
        return Promise.resolve({
          architecture: "x86",
          bitness: "64",
          brands: uaBrands,
          fullVersionList: [
            { brand: "Not(A:Brand", version: "24.0.0.0" },
            { brand: "Chromium", version: "134.0.0.0" },
            { brand: "Google Chrome", version: "134.0.0.0" },
          ],
          mobile: false,
          model: "",
          platform: "Linux",
          platformVersion: "",
          uaFullVersion: "134.0.0.0",
          wow64: false,
        });
      },
      toJSON: function () {
        return { brands: uaBrands, mobile: false, platform: "Linux" };
      },
    };
    try {
      Object.defineProperty(Navigator.prototype, "userAgentData", { get: () => uaData, configurable: true });
    } catch {}
    const makePlugin = (name, filename, description) => {
      const p = Object.create(Plugin.prototype);
      Object.defineProperties(p, { name: { value: name }, filename: { value: filename }, description: { value: description }, length: { value: 0 } });
      return p;
    };
    const fakePlugins = [
      makePlugin("PDF Viewer", "internal-pdf-viewer", "Portable Document Format"),
      makePlugin("Chrome PDF Viewer", "internal-pdf-viewer", "Portable Document Format"),
      makePlugin("Chromium PDF Viewer", "internal-pdf-viewer", "Portable Document Format"),
      makePlugin("Microsoft Edge PDF Viewer", "internal-pdf-viewer", "Portable Document Format"),
      makePlugin("WebKit built-in PDF", "internal-pdf-viewer", "Portable Document Format"),
    ];
    fakePlugins.item = (i) => fakePlugins[i] || null;
    fakePlugins.namedItem = (n) => fakePlugins.find((p) => p.name === n) || null;
    fakePlugins.refresh = () => {};
    Object.defineProperty(Navigator.prototype, "plugins", { get: () => fakePlugins, configurable: true });
    Object.defineProperty(Navigator.prototype, "languages", { get: () => ["en-US", "en"], configurable: true });
    Object.defineProperty(Navigator.prototype, "language", { get: () => "en-US", configurable: true });
    for (const C of [window.WebGLRenderingContext, window.WebGL2RenderingContext]) {
      if (!C || !C.prototype || !C.prototype.getParameter) continue;
      const orig = C.prototype.getParameter;
      C.prototype.getParameter = function (param) {
        if (param === 37445) return "Google Inc. (NVIDIA)";
        if (param === 37446) return "ANGLE (NVIDIA, NVIDIA GeForce RTX 4070/PCIe/SSE2, OpenGL 4.5.0 NVIDIA 550.107.02)";
        return orig.call(this, param);
      };
    }
  } catch {}
})();`;

function ensureSession() {
  if (sharedSession) return sharedSession;
  const partition = IS_DAEMON
    ? "persist:modesty-browser"
    : `modesty-ephemeral-${Date.now()}-${Math.random().toString(16).slice(2)}`;
  sharedSession = session.fromPartition(partition, { cache: true });
  sharedSession.setUserAgent(USER_AGENT);
  sharedSession.setPermissionRequestHandler((_wc, _perm, callback) => callback(false));

  sharedSession.on("will-download", (_event, item, _wc) => {
    try {
      fs.mkdirSync(DOWNLOAD_DIR, { recursive: true, mode: 0o700 });
    } catch {}
    const rawName = String(item.getFilename() || "download.bin");
    const safeName = rawName.replace(/[^A-Za-z0-9._ -]/g, "_").replace(/^\.+/, "").slice(0, 140) || "download.bin";
    let target = path.join(DOWNLOAD_DIR, safeName);
    let n = 1;
    while (fs.existsSync(target)) {
      const ext = path.extname(safeName);
      const base = path.basename(safeName, ext);
      target = path.join(DOWNLOAD_DIR, `${base} (${n++})${ext}`);
    }
    item.setSavePath(target);
    const rec = {
      filename: path.basename(target),
      path: target,
      url: String(item.getURL() || ""),
      mime: String(item.getMimeType() || ""),
      total_bytes: Number(item.getTotalBytes() || 0),
      received_bytes: 0,
      state: "progressing",
      started_at: Date.now(),
    };
    downloads.unshift(rec);
    if (downloads.length > MAX_DOWNLOADS) downloads.length = MAX_DOWNLOADS;
    item.on("updated", (_e, state) => {
      rec.received_bytes = Number(item.getReceivedBytes() || 0);
      rec.total_bytes = Number(item.getTotalBytes() || rec.total_bytes || 0);
      rec.state = state === "interrupted" ? "interrupted" : state === "cancelled" ? "cancelled" : "progressing";
    });
    item.once("done", (_e, state) => {
      rec.received_bytes = Number(item.getReceivedBytes() || rec.received_bytes || 0);
      rec.total_bytes = Number(item.getTotalBytes() || rec.total_bytes || 0);
      rec.state = state === "completed" ? "completed" : state === "cancelled" ? "cancelled" : "interrupted";
      rec.finished_at = Date.now();
    });
  });

  sharedSession.webRequest.onBeforeRequest((details, callback) => {
    const reqUrl = details.url || "";
    if (
      reqUrl.startsWith("about:") ||
      reqUrl.startsWith("data:") ||
      reqUrl.startsWith("blob:")
    ) {
      callback({ cancel: false });
      return;
    }
    // Check per-tab allowLocalhost flag based on webContentsId
    let allowLocal = false;
    let ownerTab = null;
    for (const t of tabs.values()) {
      if (!t.win.isDestroyed() && t.win.webContents.id === details.webContentsId) {
        allowLocal = Boolean(t.allowLocalhost);
        ownerTab = t;
        break;
      }
    }
    const staticReason = isBlockedHostnameOrIp(reqUrl, allowLocal);
    if (staticReason) {
      if (ownerTab) {
        ownerTab.lastBlocked = `${staticReason} (${reqUrl})`;
        ownerTab.networkErrors.push({
          ts: Date.now(),
          url: reqUrl,
          error: `SSRF blocked: ${staticReason}`,
        });
        if (ownerTab.networkErrors.length > MAX_NET_ERRORS) {
          ownerTab.networkErrors.shift();
        }
      }
      callback({ cancel: true });
      return;
    }
    checkUrlWithDns(reqUrl, allowLocal)
      .then((dnsReason) => {
        if (dnsReason) {
          if (ownerTab) {
            ownerTab.lastBlocked = `${dnsReason} (${reqUrl})`;
            ownerTab.networkErrors.push({
              ts: Date.now(),
              url: reqUrl,
              error: `SSRF blocked: ${dnsReason}`,
            });
            if (ownerTab.networkErrors.length > MAX_NET_ERRORS) {
              ownerTab.networkErrors.shift();
            }
          }
          callback({ cancel: true });
          return;
        }
        callback({ cancel: false });
      })
      .catch(() => callback({ cancel: true }));
  });

  sharedSession.webRequest.onCompleted((details) => {
    if (details.statusCode >= 400) {
      for (const t of tabs.values()) {
        if (!t.win.isDestroyed() && t.win.webContents.id === details.webContentsId) {
          t.networkErrors.push({
            ts: Date.now(),
            url: details.url,
            status: details.statusCode,
            method: details.method,
          });
          if (t.networkErrors.length > MAX_NET_ERRORS) t.networkErrors.shift();
          break;
        }
      }
    }
  });

  return sharedSession;
}

function attachCdp(win) {
  const dbg = win.webContents.debugger;
  if (!dbg.isAttached()) {
    dbg.attach("1.3");
  }
  return dbg;
}

function pushNetworkRecord(tab, record) {
  tab.networkLog.push(record);
  if (tab.networkLog.length > MAX_NETWORK_LOG) tab.networkLog.shift();
}

async function setupTabCdp(tab) {
  const dbg = attachCdp(tab.win);
  const safe = (p) => Promise.resolve(p).catch(() => {});
  dbg.on("message", (_event, method, params) => {
    try {
      if (method === "Runtime.executionContextCreated") {
        const c = params.context || {};
        if (c.auxData && c.auxData.isDefault && c.auxData.frameId) {
          tab.contexts.set(c.auxData.frameId, c.id);
        }
      } else if (method === "Runtime.executionContextDestroyed") {
        for (const [fid, cid] of tab.contexts) {
          if (cid === params.executionContextId) tab.contexts.delete(fid);
        }
      } else if (method === "Runtime.executionContextsCleared") {
        tab.contexts.clear();
      } else if (method === "Page.javascriptDialogOpening") {
        tab.dialogs.push({
          type: params.type,
          message: params.message || "",
          default_prompt: params.defaultPrompt || "",
          url: params.url || "",
          ts: Date.now(),
        });
        if (tab.dialogs.length > 20) tab.dialogs.shift();
        setTimeout(() => {
          safe(
            dbg.sendCommand("Page.handleJavaScriptDialog", {
              accept: true,
              promptText: params.defaultPrompt || "",
            })
          );
        }, 40);
      } else if (method === "Network.responseReceived") {
        const r = params.response || {};
        tab.netPending.set(params.requestId, {
          url: r.url || "",
          status: r.status || 0,
          mime: r.mimeType || "",
          type: params.type || "",
          ts: Date.now(),
        });
        if (tab.netPending.size > 400) {
          const first = tab.netPending.keys().next().value;
          tab.netPending.delete(first);
        }
      } else if (method === "Network.loadingFinished") {
        const meta = tab.netPending.get(params.requestId);
        if (!meta) return;
        tab.netPending.delete(params.requestId);
        if (!["XHR", "Fetch", "Document"].includes(meta.type)) return;
        const record = { ...meta, size: Number(params.encodedDataLength || 0) };
        const textual = !meta.mime || /json|text|xml|javascript|graphql/i.test(meta.mime);
        if (!textual || record.size > 300000) {
          pushNetworkRecord(tab, record);
          return;
        }
        safe(
          dbg
            .sendCommand("Network.getResponseBody", { requestId: params.requestId })
            .then((res) => {
              let body = String(res.body || "");
              if (res.base64Encoded) {
                try {
                  body = Buffer.from(body, "base64").toString("utf8");
                } catch {}
              }
              record.body = body.slice(0, 16000);
              record.body_truncated = body.length > 16000;
              pushNetworkRecord(tab, record);
            })
            .catch(() => pushNetworkRecord(tab, record))
        );
      }
    } catch {}
  });

  await safe(dbg.sendCommand("Page.enable"));
  await safe(dbg.sendCommand("Runtime.enable"));
  await safe(dbg.sendCommand("DOM.enable"));
  await safe(dbg.sendCommand("Network.enable"));
  if (process.env.MODESTY_BROWSER_TIMEZONE) {
    await safe(
      dbg.sendCommand("Emulation.setTimezoneOverride", {
        timezoneId: String(process.env.MODESTY_BROWSER_TIMEZONE),
      })
    );
  }
  if (process.env.MODESTY_BROWSER_LOCALE) {
    await safe(
      dbg.sendCommand("Emulation.setLocaleOverride", {
        locale: String(process.env.MODESTY_BROWSER_LOCALE),
      })
    );
  }
  if (STEALTH) {
    await safe(dbg.sendCommand("Page.addScriptToEvaluateOnNewDocument", { source: STEALTH_JS }));
  }
}

async function createTab({ allowLocalhost = false, width = 1280, height = 800 } = {}) {
  if (tabs.size >= MAX_TABS) {
    // Evict oldest non-active tab if cap reached
    for (const [tid, t] of tabs.entries()) {
      if (tid !== activeTabId) {
        try {
          if (!t.win.isDestroyed()) t.win.destroy();
        } catch {
          // ignore
        }
        tabs.delete(tid);
        break;
      }
    }
  }

  const sess = ensureSession();
  const id = `t${++tabSeq}`;
  const win = new BrowserWindow({
    width: Math.max(320, Math.min(Number(width) || 1280, 2560)),
    height: Math.max(240, Math.min(Number(height) || 800, 2000)),
    show: false,
    webPreferences: {
      session: sess,
      offscreen: true,
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      javascript: true,
      images: true,
      backgroundThrottling: false,
    },
  });
  win.webContents.setFrameRate(30);

  const tab = {
    id,
    win,
    allowLocalhost: Boolean(allowLocalhost),
    consoleLogs: [],
    networkErrors: [],
    networkLog: [],
    dialogs: [],
    navSeq: 0,
    lastLoadSeq: 0,
    mouse: null,
    lastBlocked: null,
    contexts: new Map(), // frameId -> default executionContextId
    netPending: new Map(), // requestId -> response meta
  };
  tabs.set(id, tab);
  activeTabId = id;

  const wc = win.webContents;
  try {
    await win.loadURL("about:blank");
  } catch {}
  await setupTabCdp(tab);

  wc.on("did-start-navigation", (_ev, _url, _isInPlace, isMainFrame) => {
    if (isMainFrame) tab.navSeq += 1;
  });

  wc.on("console-message", (_ev, level, message, line, sourceId) => {
    const levelNames = ["verbose", "info", "warn", "error"];
    tab.consoleLogs.push({
      ts: Date.now(),
      level: levelNames[level] || String(level),
      message: String(message || "").slice(0, 600),
      source: sourceId ? `${sourceId}:${line}` : "",
    });
    if (tab.consoleLogs.length > MAX_CONSOLE_LOGS) tab.consoleLogs.shift();
  });

  wc.on("will-navigate", (event, navUrl) => {
    if (tab.allowLocalhost && !isLoopbackHost(navUrl)) {
      tab.allowLocalhost = false;
    }
    const reason = isBlockedHostnameOrIp(navUrl, tab.allowLocalhost);
    if (reason) {
      tab.lastBlocked = `${reason} (${navUrl})`;
      event.preventDefault();
    }
  });

  wc.on("will-redirect", (event, navUrl) => {
    if (tab.allowLocalhost && !isLoopbackHost(navUrl)) {
      tab.allowLocalhost = false;
    }
    const reason = isBlockedHostnameOrIp(navUrl, tab.allowLocalhost);
    if (reason) {
      tab.lastBlocked = `${reason} (${navUrl})`;
      event.preventDefault();
    }
  });

  wc.setWindowOpenHandler(({ url }) => {
    const reason = isBlockedHostnameOrIp(url, tab.allowLocalhost);
    if (!reason && (url.startsWith("http://") || url.startsWith("https://"))) {
      // Open target=_blank links inside a new managed tab instead of an unmanaged popup
      createTab({ allowLocalhost: tab.allowLocalhost })
        .then((nt) => loadUrlWithTimeout(nt, url, NAV_TIMEOUT_MS).catch(() => {}))
        .catch(() => {});
    }
    return { action: "deny" };
  });

  win.on("closed", () => {
    tabs.delete(id);
    if (activeTabId === id) {
      const remaining = Array.from(tabs.keys());
      activeTabId = remaining.length ? remaining[remaining.length - 1] : null;
    }
  });

  return tab;
}

async function resolveTab(tabId, { createIfMissing = false, allowLocalhost = false } = {}) {
  const wanted = tabId || activeTabId;
  if (wanted && tabs.has(wanted)) {
    const t = tabs.get(wanted);
    if (!t.win.isDestroyed()) {
      if (allowLocalhost) t.allowLocalhost = true;
      return t;
    }
    tabs.delete(wanted);
  }
  if (createIfMissing) {
    return createTab({ allowLocalhost });
  }
  throw new Error(
    "No active browser tab. Call browser_open(url=...) first to open a page."
  );
}

function listTabsSummary() {
  const out = [];
  for (const [id, t] of tabs.entries()) {
    if (t.win.isDestroyed()) continue;
    const wc = t.win.webContents;
    out.push({
      tab_id: id,
      active: id === activeTabId,
      url: wc.getURL() || "about:blank",
      title: wc.getTitle() || "",
      can_go_back: wc.navigationHistory ? wc.navigationHistory.canGoBack() : wc.canGoBack(),
      can_go_forward: wc.navigationHistory ? wc.navigationHistory.canGoForward() : wc.canGoForward(),
    });
  }
  return out;
}

async function loadUrlWithTimeout(tab, targetUrl, timeoutMs = NAV_TIMEOUT_MS) {
  tab.lastBlocked = null;
  const win = tab.win;
  let timer = null;
  try {
    await Promise.race([
      win.loadURL(targetUrl, { userAgent: USER_AGENT }),
      new Promise((_, reject) => {
        timer = setTimeout(() => {
          try {
            if (!win.isDestroyed()) win.webContents.stop();
          } catch {
            // ignore
          }
          reject(new Error(`Navigation timed out after ${timeoutMs}ms: ${targetUrl}`));
        }, timeoutMs);
      }),
    ]);
  } catch (err) {
    // ERR_ABORTED (-3) frequently occurs on benign JS redirects or SPA history updates
    if (err && (err.code === "ERR_ABORTED" || err.errno === -3)) {
      if (tab.lastBlocked) {
        throw new Error(`Navigation blocked by SSRF guard: ${tab.lastBlocked}`);
      }
      await sleep(300);
      return;
    }
    throw err;
  } finally {
    if (timer) clearTimeout(timer);
  }
  if (tab.lastBlocked && (!win.webContents.getURL() || win.webContents.getURL() === "about:blank")) {
    throw new Error(`Navigation blocked by SSRF guard: ${tab.lastBlocked}`);
  }
}

// ── Frame-Aware CDP Plumbing ────────────────────────────────────────────────

async function listFrames(tab) {
  const dbg = attachCdp(tab.win);
  let tree;
  try {
    tree = await dbg.sendCommand("Page.getFrameTree");
  } catch {
    return [{ id: null, parentId: null, url: tab.win.webContents.getURL() || "", name: "", depth: 0 }];
  }
  const out = [];
  function walk(node, parentId, depth) {
    if (!node || !node.frame || out.length >= MAX_FRAMES || depth > MAX_FRAME_DEPTH) return;
    const fr = node.frame;
    out.push({ id: fr.id, parentId: parentId || null, url: fr.url || "", name: fr.name || "", depth });
    for (const child of node.childFrames || []) walk(child, fr.id, depth + 1);
  }
  walk(tree.frameTree, null, 0);
  return out;
}

async function frameContextId(tab, frameId) {
  if (!frameId) return null;
  if (tab.contexts.has(frameId)) return tab.contexts.get(frameId);
  try {
    const dbg = attachCdp(tab.win);
    const res = await dbg.sendCommand("Page.createIsolatedWorld", {
      frameId,
      worldName: "modesty-browser",
      grantUniveralAccess: false,
    });
    if (res && res.executionContextId) {
      tab.contexts.set(frameId, res.executionContextId);
      return res.executionContextId;
    }
  } catch {}
  return null;
}

async function evalFrame(tab, frameId, expression, { byValue = true, timeoutMs = 8000, awaitPromise = true } = {}) {
  const dbg = attachCdp(tab.win);
  const ctxId = frameId ? await frameContextId(tab, frameId) : null;
  const params = { expression, returnByValue: byValue, awaitPromise };
  if (ctxId) params.contextId = ctxId;
  const res = await Promise.race([
    dbg.sendCommand("Runtime.evaluate", params),
    sleep(timeoutMs).then(() => {
      throw new Error("Frame evaluation timed out");
    }),
  ]);
  if (res.exceptionDetails) {
    const msg =
      (res.exceptionDetails.exception && res.exceptionDetails.exception.description) ||
      res.exceptionDetails.text ||
      "JavaScript evaluation error";
    throw new Error(msg);
  }
  if (!res.result) return null;
  return byValue ? res.result.value : res.result;
}

async function frameOffsets(tab, frames) {
  const dbg = attachCdp(tab.win);
  const map = new Map();
  for (const fr of frames) {
    let off = { x: 0, y: 0 };
    if (fr.parentId) {
      try {
        const owner = await dbg.sendCommand("DOM.getFrameOwner", { frameId: fr.id });
        const box = await dbg.sendCommand("DOM.getBoxModel", { backendNodeId: owner.backendNodeId });
        const q = box.model.content;
        off = { x: Number(q[0]) || 0, y: Number(q[1]) || 0 };
      } catch (err) {
        off = { x: 0, y: 0, error: String((err && err.message) || err) };
      }
    }
    map.set(fr.id, off);
  }
  return map;
}

// ── Interactive DOM Snapshot + @eN Element Ref Assignment ───────────────────

// Shared Shadow-DOM-aware helpers injected into page scripts
const SHADOW_DOM_HELPERS_JS = `
  function findDeep(root, css) {
    if (!root) return null;
    try {
      const hit = root.querySelector(css);
      if (hit) return hit;
    } catch {}
    for (const el of root.querySelectorAll("*")) {
      if (el.shadowRoot) {
        const hit = findDeep(el.shadowRoot, css);
        if (hit) return hit;
      }
    }
    return null;
  }
  function queryAllDeep(root, css, out) {
    if (!root) return out;
    try {
      for (const el of root.querySelectorAll(css)) out.push(el);
    } catch {}
    for (const el of root.querySelectorAll("*")) {
      if (el.shadowRoot) queryAllDeep(el.shadowRoot, css, out);
    }
    return out;
  }
`;

function buildSnapshotScript(selector, maxEl, startIdx, frameDepth) {
  const selJson = JSON.stringify(selector || "body");
  return `(() => {
      const sel = ${selJson};
      const maxEl = ${maxEl};
      const startIdx = ${startIdx};
      ${SHADOW_DOM_HELPERS_JS}

      // Clear stale refs across both light DOM and shadow roots in this document
      for (const old of queryAllDeep(document, "[data-modesty-ref]", [])) {
        old.removeAttribute("data-modesty-ref");
      }

      const INTERACTIVE_TAGS = new Set(["A", "BUTTON", "INPUT", "TEXTAREA", "SELECT", "SUMMARY", "OPTION"]);
      const INTERACTIVE_ROLES = new Set([
        "button", "link", "textbox", "searchbox", "combobox", "checkbox",
        "radio", "switch", "tab", "menuitem", "option", "slider"
      ]);

      function isVisible(el) {
        if (!el || el.nodeType !== 1) return false;
        const st = window.getComputedStyle(el);
        if (!st || st.display === "none" || st.visibility === "hidden" || parseFloat(st.opacity) === 0) {
          return false;
        }
        const rect = el.getBoundingClientRect();
        if (rect.width < 2 || rect.height < 2) return false;
        return true;
      }

      function isInteractive(el) {
        if (INTERACTIVE_TAGS.has(el.tagName)) {
          if (el.tagName === "INPUT" && (el.type || "").toLowerCase() === "hidden") return false;
          if (el.tagName === "OPTION") return false;
          return true;
        }
        const role = (el.getAttribute("role") || "").toLowerCase();
        if (INTERACTIVE_ROLES.has(role)) return true;
        if (el.isContentEditable) return true;
        const ti = el.getAttribute("tabindex");
        if (ti !== null && ti !== "-1" && el.onclick) return true;
        return false;
      }

      function collectNodes(root, out) {
        if (!root) return;
        const children = root.children || [];
        for (const el of children) {
          if (out.length >= maxEl) return;
          if (isInteractive(el) && isVisible(el)) {
            out.push(el);
          }
          if (el.shadowRoot) collectNodes(el.shadowRoot, out);
          collectNodes(el, out);
        }
      }

      const foundEls = [];
      collectNodes(document.body || document.documentElement, foundEls);

      const elements = [];
      let idx = startIdx;
      for (const el of foundEls) {
        idx += 1;
        const ref = "e" + idx;
        el.setAttribute("data-modesty-ref", ref);
        const rect = el.getBoundingClientRect();
        const tag = el.tagName.toLowerCase();
        const role = (el.getAttribute("role") || "").toLowerCase();
        const type = tag === "input" ? (el.type || "text").toLowerCase() : "";
        const ariaLabel = (el.getAttribute("aria-label") || "").trim();
        const placeholder = (el.getAttribute("placeholder") || "").trim();
        const rawText = (el.innerText || el.textContent || "").replace(/\\s+/g, " ").trim();
        const label = (ariaLabel || rawText || placeholder || el.getAttribute("title") || el.getAttribute("name") || "").slice(0, 100);
        const item = {
          ref: "@" + ref,
          tag: type ? (tag + ":" + type) : (role ? (tag + "[" + role + "]") : tag),
          label,
          in_viewport: rect.bottom > 0 && rect.top < window.innerHeight && rect.right > 0 && rect.left < window.innerWidth,
          rect: {
            x: Math.round(rect.left),
            y: Math.round(rect.top),
            w: Math.round(rect.width),
            h: Math.round(rect.height),
          },
        };
        if (tag === "a" && el.href) item.href = el.href.slice(0, 220);
        if (tag === "input" || tag === "textarea") {
          if (type === "password") {
            item.value = el.value ? "***" : "";
          } else if (type === "checkbox" || type === "radio") {
            item.checked = Boolean(el.checked);
          } else if (el.value) {
            item.value = String(el.value).slice(0, 120);
          }
          if (placeholder) item.placeholder = placeholder.slice(0, 80);
        }
        if (tag === "select") {
          item.value = el.value;
          item.options = Array.from(el.options).slice(0, 20).map((o) => ({
            value: o.value,
            label: (o.textContent || "").trim().slice(0, 60),
            selected: o.selected,
          }));
        }
        if (el.disabled) item.disabled = true;
        elements.push(item);
      }

      // Detect CAPTCHA / anti-bot challenge gates cleanly (never bypass!)
      const bodyTextSample = ((document.body && document.body.innerText) || "").slice(0, 4000).toLowerCase();
      const titleLower = (document.title || "").toLowerCase();
      const hasCaptchaIframe = Boolean(
        document.querySelector(
          'iframe[src*="recaptcha"], iframe[src*="hcaptcha"], iframe[src*="challenges.cloudflare.com"], .cf-turnstile, #cf-challenge-running'
        )
      );
      const captchaDetected =
        hasCaptchaIframe ||
        titleLower.includes("just a moment") ||
        titleLower.includes("attention required") ||
        bodyTextSample.includes("verify you are human") ||
        bodyTextSample.includes("checking your browser before accessing");

      // Resolve extraction target (supports @eN or CSS selector, including inside Shadow DOM)
      let target = null;
      if (sel === "body") {
        target = document.body || document.documentElement;
      } else if (sel.startsWith("@e")) {
        target = findDeep(document, '[data-modesty-ref="' + sel.slice(1) + '"]');
      } else {
        target = findDeep(document, sel);
      }

      const seenLinks = new Set();
      const links = [];
      for (const a of Array.from(document.querySelectorAll("a[href]"))) {
        const href = a.href || "";
        if (!href.startsWith("http://") && !href.startsWith("https://")) continue;
        if (seenLinks.has(href)) continue;
        seenLinks.add(href);
        const text = (a.innerText || a.textContent || "").replace(/\\s+/g, " ").trim().slice(0, 140);
        links.push({ text: text || href, href });
        if (links.length >= 15) break;
      }

      const docEl = document.documentElement;
      let html = target ? (target.outerHTML || "") : "";
      if (html.length > 400000) html = html.slice(0, 400000);
      let textOut = target ? ((target.innerText || target.textContent || "").trim()) : "";
      let shadowText = "";
      try {
        const shadowBits = [];
        for (const sEl of queryAllDeep(document.body || document.documentElement, "*", [])) {
          if (sEl.shadowRoot) {
            const t = (sEl.shadowRoot.textContent || "").replace(/\\s+/g, " ").trim();
            if (t) shadowBits.push(t.slice(0, 1500));
          }
        }
        if (shadowBits.length) shadowText = shadowBits.join("\\n");
      } catch {}
      return {
        found: Boolean(target),
        title: document.title || "",
        url: location.href,
        scroll: {
          x: Math.round(window.scrollX || 0),
          y: Math.round(window.scrollY || 0),
          viewport_w: window.innerWidth,
          viewport_h: window.innerHeight,
          scroll_h: Math.max(docEl ? docEl.scrollHeight : 0, document.body ? document.body.scrollHeight : 0),
        },
        captcha_detected: captchaDetected,
        has_password_field: Boolean(document.querySelector('input[type="password"]')),
        elements,
        html,
        text: textOut,
        shadow_text: shadowText,
        links_top_15: links,
      };
    })()`;
}

async function extractDomSnapshot(tab, { selector = "body", maxElements = 100 } = {}) {
  const frames = await listFrames(tab);
  const maxEl = Math.max(10, Math.min(Number(maxElements) || 100, 250));
  const sel = String(selector || "body");
  const allElements = [];
  const frameTexts = [];
  const frameSummaries = [];
  let mainRes = null;
  let targetRes = null;
  let captcha = false;
  let nextIdx = 0;
  for (const fr of frames) {
    let res = null;
    try {
      res = await evalFrame(tab, fr.id, buildSnapshotScript(sel, maxEl, nextIdx, fr.depth), {
        timeoutMs: 6000,
      });
    } catch (err) {
      frameSummaries.push({
        frame_id: fr.id,
        url: fr.url,
        name: fr.name,
        depth: fr.depth,
        error: String((err && err.message) || err).slice(0, 160),
      });
      continue;
    }
    if (!res) continue;
    frameSummaries.push({ frame_id: fr.id, url: res.url || fr.url, name: fr.name, depth: fr.depth });
    const els = Array.isArray(res.elements) ? res.elements : [];
    nextIdx += els.length;
    for (const el of els) {
      if (fr.depth > 0) {
        el.frame_url = res.url || fr.url;
        el.frame_id = fr.id;
      }
      allElements.push(el);
    }
    if (res.captcha_detected) captcha = true;
    if (fr.depth === 0) {
      mainRes = res;
    } else {
      const t = String(res.text || "").trim();
      if (t) frameTexts.push({ url: res.url || fr.url, text: t.slice(0, 4000) });
    }
    if (sel !== "body" && !targetRes && res.found) targetRes = res;
  }
  if (!mainRes) {
    mainRes = {
      found: false,
      title: tab.win.webContents.getTitle() || "",
      url: tab.win.webContents.getURL() || "",
      scroll: null,
      elements: [],
      html: "",
      text: "",
      links_top_15: [],
    };
  }
  if (sel === "body") targetRes = mainRes;
  if (!targetRes) targetRes = mainRes;
  const mergedFrameText = frameTexts
    .map((t) => `[iframe ${t.url}]\n${t.text}`)
    .join("\n\n");
  return {
    found: Boolean(targetRes && targetRes.found),
    title: mainRes.title || tab.win.webContents.getTitle() || "",
    url: mainRes.url || tab.win.webContents.getURL() || "",
    scroll: mainRes.scroll,
    captcha_detected: captcha || Boolean(mainRes.captcha_detected),
    has_password_field: Boolean(mainRes.has_password_field),
    elements: allElements,
    frames: frameSummaries,
    frame_text: mergedFrameText || undefined,
    html: String(targetRes.html || ""),
    text: String(targetRes.text || ""),
    shadow_text: String(targetRes.shadow_text || ""),
    links_top_15: mainRes.links_top_15 || [],
    dialogs: tab.dialogs.length ? tab.dialogs.slice(-5) : undefined,
  };
}

// ── Element Locator + Real CDP Input Actions ────────────────────────────────

function buildLocateScript(refOrSelector) {
  return `(() => {
      const q = ${JSON.stringify(String(refOrSelector || "").trim())};
      if (!q) return { ok: false, error: "Empty ref_or_selector" };
      ${SHADOW_DOM_HELPERS_JS}
      const css = q.startsWith("@e") ? ('[data-modesty-ref="' + q.slice(1) + '"]') : q;
      const el = findDeep(document, css);
      if (!el) return { ok: false, notFound: true, error: "Element not found: " + q };
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
      const rect = el.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) {
        return { ok: false, error: "Element is hidden / zero-size: " + q };
      }
      return {
        ok: true,
        tag: el.tagName.toLowerCase(),
        type: (el.type || "").toLowerCase(),
        x: rect.left + rect.width / 2,
        y: rect.top + rect.height / 2,
        text: (el.innerText || el.textContent || el.getAttribute("aria-label") || "").trim().replace(/\\s+/g, " ").slice(0, 80),
      };
    })()`;
}

async function locateAndScrollElement(tab, refOrSelector) {
  const frames = await listFrames(tab);
  let offsets = await frameOffsets(tab, frames);
  let hiddenErr = null;
  for (const fr of frames) {
    let res = null;
    try {
      res = await evalFrame(tab, fr.id, buildLocateScript(refOrSelector), { timeoutMs: 5000 });
    } catch {
      continue;
    }
    if (!res || !res.ok) {
      if (res && res.error && !res.notFound && !hiddenErr) hiddenErr = res.error;
      continue;
    }
    let off = offsets.get(fr.id) || { x: 0, y: 0 };
    if (fr.depth > 0) {
      // scrollIntoView inside a frame can also scroll ancestor frames, so refresh offsets now
      offsets = await frameOffsets(tab, frames);
      off = offsets.get(fr.id) || off;
    }
    let gx = off.x + res.x;
    let gy = off.y + res.y;
    if (fr.depth > 0) {
      try {
        const vp = await evalFrame(tab, null, "({w: window.innerWidth, h: window.innerHeight})", {
          timeoutMs: 2500,
        });
        if (vp && (gy < 4 || gy > vp.h - 4 || gx < 0 || gx > vp.w)) {
          const dy = gy - vp.h / 2;
          await evalFrame(tab, null, `window.scrollBy(0, ${Math.round(dy)})`, { timeoutMs: 2500 });
          await sleep(140);
          offsets = await frameOffsets(tab, frames);
          const off2 = offsets.get(fr.id) || { x: 0, y: 0 };
          gx = off2.x + res.x;
          gy = off2.y + res.y;
        }
      } catch {}
    }
    return {
      ok: true,
      tag: res.tag,
      type: res.type,
      x: gx,
      y: gy,
      localX: res.x,
      localY: res.y,
      text: res.text,
      frame_id: fr.id,
      frame_url: fr.url,
      frame_depth: fr.depth,
    };
  }
  if (hiddenErr) return { ok: false, error: hiddenErr };
  return { ok: false, error: "Element not found: " + String(refOrSelector || "").trim() };
}

function randBetween(a, b) {
  return a + Math.random() * (b - a);
}
function randInt(a, b) {
  return Math.round(randBetween(a, b));
}
function buttonMask(button) {
  return button === "right" ? 2 : button === "middle" ? 4 : 1;
}

async function humanMove(tab, x, y, { steps = null, jitter = true, buttons = 0, button = "none" } = {}) {
  const dbg = attachCdp(tab.win);
  const targetX = Math.max(1, Math.round(x));
  const targetY = Math.max(1, Math.round(y));
  const start = tab.mouse || {
    x: Math.round(targetX + randBetween(-45, 45)),
    y: Math.round(targetY + randBetween(-30, 30)),
  };
  const sx = Math.max(1, start.x);
  const sy = Math.max(1, start.y);
  const dx = targetX - sx;
  const dy = targetY - sy;
  const dist = Math.hypot(dx, dy);
  const n = steps || Math.max(4, Math.min(24, Math.round(dist / 28)));
  const cx = sx + dx * 0.5 + randBetween(-1, 1) * Math.min(40, dist * 0.25);
  const cy = sy + dy * 0.5 + randBetween(-1, 1) * Math.min(30, dist * 0.25);
  for (let i = 1; i <= n; i++) {
    const t = i / n;
    const mt = 1 - t;
    let px = mt * mt * sx + 2 * mt * t * cx + t * t * targetX;
    let py = mt * mt * sy + 2 * mt * t * cy + t * t * targetY;
    if (jitter && i < n) {
      px += randBetween(-1.2, 1.2);
      py += randBetween(-1.2, 1.2);
    }
    await dbg.sendCommand("Input.dispatchMouseEvent", {
      type: "mouseMoved",
      x: Math.max(1, Math.round(px)),
      y: Math.max(1, Math.round(py)),
      button,
      buttons,
    });
    await sleep(randInt(6, 20));
  }
  tab.mouse = { x: targetX, y: targetY };
}

async function cdpClickPoint(tab, x, y, opts = {}) {
  const o = typeof opts === "boolean" ? { doubleClick: opts } : opts || {};
  const dbg = attachCdp(tab.win);
  const cx = Math.max(1, Math.round(x));
  const cy = Math.max(1, Math.round(y));
  const button = ["left", "right", "middle"].includes(o.button) ? o.button : "left";
  const human = o.human !== undefined ? Boolean(o.human) : HUMAN_DEFAULT;
  const clickCount = Math.max(1, Math.min(Number(o.clickCount) || (o.doubleClick ? 2 : 1), 3));
  if (human) {
    await humanMove(tab, cx, cy);
    await sleep(randInt(25, 90));
  } else {
    await dbg.sendCommand("Input.dispatchMouseEvent", { type: "mouseMoved", x: cx, y: cy });
  }
  for (let c = 1; c <= clickCount; c++) {
    if (c > 1) await sleep(randInt(55, 130));
    await dbg.sendCommand("Input.dispatchMouseEvent", {
      type: "mousePressed",
      x: cx,
      y: cy,
      button,
      buttons: buttonMask(button),
      clickCount: c,
    });
    await sleep(randInt(35, 95));
    await dbg.sendCommand("Input.dispatchMouseEvent", {
      type: "mouseReleased",
      x: cx,
      y: cy,
      button,
      buttons: 0,
      clickCount: c,
    });
  }
}

const KEY_MAP = {
  Enter: { key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, text: "\r" },
  Tab: { key: "Tab", code: "Tab", windowsVirtualKeyCode: 9 },
  Escape: { key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 },
  Backspace: { key: "Backspace", code: "Backspace", windowsVirtualKeyCode: 8 },
  Delete: { key: "Delete", code: "Delete", windowsVirtualKeyCode: 46 },
  Space: { key: " ", code: "Space", windowsVirtualKeyCode: 32, text: " " },
  ArrowUp: { key: "ArrowUp", code: "ArrowUp", windowsVirtualKeyCode: 38 },
  ArrowDown: { key: "ArrowDown", code: "ArrowDown", windowsVirtualKeyCode: 40 },
  ArrowLeft: { key: "ArrowLeft", code: "ArrowLeft", windowsVirtualKeyCode: 37 },
  ArrowRight: { key: "ArrowRight", code: "ArrowRight", windowsVirtualKeyCode: 39 },
  PageUp: { key: "PageUp", code: "PageUp", windowsVirtualKeyCode: 33 },
  PageDown: { key: "PageDown", code: "PageDown", windowsVirtualKeyCode: 34 },
  Home: { key: "Home", code: "Home", windowsVirtualKeyCode: 36 },
  End: { key: "End", code: "End", windowsVirtualKeyCode: 35 },
};

async function cdpPressKey(tab, keyName, modifiers = []) {
  const dbg = attachCdp(tab.win);
  let modBits = 0;
  for (const m of modifiers || []) {
    const ml = String(m).toLowerCase();
    if (ml === "alt") modBits |= 1;
    if (ml === "ctrl" || ml === "control") modBits |= 2;
    if (ml === "meta" || ml === "cmd" || ml === "command") modBits |= 4;
    if (ml === "shift") modBits |= 8;
  }
  const spec = KEY_MAP[keyName] || {
    key: String(keyName),
    code: String(keyName).length === 1 ? `Key${String(keyName).toUpperCase()}` : String(keyName),
    windowsVirtualKeyCode: String(keyName).length === 1 ? String(keyName).toUpperCase().charCodeAt(0) : 0,
    text: String(keyName).length === 1 && modBits === 0 ? String(keyName) : undefined,
  };
  await dbg.sendCommand("Input.dispatchKeyEvent", {
    type: spec.text ? "keyDown" : "rawKeyDown",
    modifiers: modBits,
    key: spec.key,
    code: spec.code,
    windowsVirtualKeyCode: spec.windowsVirtualKeyCode,
    text: spec.text,
    unmodifiedText: spec.text,
  });
  await dbg.sendCommand("Input.dispatchKeyEvent", {
    type: "keyUp",
    modifiers: modBits,
    key: spec.key,
    code: spec.code,
    windowsVirtualKeyCode: spec.windowsVirtualKeyCode,
  });
}

const PUNCT_KEY = {
  "-": { code: "Minus", vk: 189 }, "=": { code: "Equal", vk: 187 },
  "[": { code: "BracketLeft", vk: 219 }, "]": { code: "BracketRight", vk: 221 },
  "\\": { code: "Backslash", vk: 220 }, ";": { code: "Semicolon", vk: 186 },
  "'": { code: "Quote", vk: 222 }, ",": { code: "Comma", vk: 188 },
  ".": { code: "Period", vk: 190 }, "/": { code: "Slash", vk: 191 },
  "`": { code: "Backquote", vk: 192 },
  "!": { code: "Digit1", vk: 49, shift: true }, "@": { code: "Digit2", vk: 50, shift: true },
  "#": { code: "Digit3", vk: 51, shift: true }, "$": { code: "Digit4", vk: 52, shift: true },
  "%": { code: "Digit5", vk: 53, shift: true }, "^": { code: "Digit6", vk: 54, shift: true },
  "&": { code: "Digit7", vk: 55, shift: true }, "*": { code: "Digit8", vk: 56, shift: true },
  "(": { code: "Digit9", vk: 57, shift: true }, ")": { code: "Digit0", vk: 48, shift: true },
  "_": { code: "Minus", vk: 189, shift: true }, "+": { code: "Equal", vk: 187, shift: true },
  "{": { code: "BracketLeft", vk: 219, shift: true }, "}": { code: "BracketRight", vk: 221, shift: true },
  "|": { code: "Backslash", vk: 220, shift: true }, ":": { code: "Semicolon", vk: 186, shift: true },
  '"': { code: "Quote", vk: 222, shift: true }, "<": { code: "Comma", vk: 188, shift: true },
  ">": { code: "Period", vk: 190, shift: true }, "?": { code: "Slash", vk: 191, shift: true },
  "~": { code: "Backquote", vk: 192, shift: true },
  " ": { code: "Space", vk: 32 },
  "\n": { code: "Enter", vk: 13 },
};

function charKeySpec(ch) {
  if (ch >= "a" && ch <= "z") {
    return { key: ch, code: "Key" + ch.toUpperCase(), vk: ch.toUpperCase().charCodeAt(0), text: ch, shift: false };
  }
  if (ch >= "A" && ch <= "Z") {
    return { key: ch, code: "Key" + ch, vk: ch.charCodeAt(0), text: ch, shift: true };
  }
  if (ch >= "0" && ch <= "9") {
    return { key: ch, code: "Digit" + ch, vk: ch.charCodeAt(0), text: ch, shift: false };
  }
  const p = PUNCT_KEY[ch];
  if (p) {
    return { key: ch === "\n" ? "Enter" : ch, code: p.code, vk: p.vk, text: ch === "\n" ? "\r" : ch, shift: Boolean(p.shift) };
  }
  return null;
}

async function humanType(tab, text, { human = HUMAN_DEFAULT } = {}) {
  const dbg = attachCdp(tab.win);
  const s = String(text ?? "");
  if (!human || !s) {
    if (s) await dbg.sendCommand("Input.insertText", { text: s });
    return;
  }
  if (s.length > 600) {
    for (let i = 0; i < s.length; i += 80) {
      await dbg.sendCommand("Input.insertText", { text: s.slice(i, i + 80) });
      await sleep(randInt(10, 30));
    }
    return;
  }
  let sincePause = 0;
  let pauseAt = randInt(9, 16);
  for (const ch of Array.from(s)) {
    const spec = charKeySpec(ch);
    if (!spec) {
      await dbg.sendCommand("Input.insertText", { text: ch });
      await sleep(randInt(25, 70));
      continue;
    }
    const modifiers = spec.shift ? 8 : 0;
    if (spec.text === "\r") {
      await dbg.sendCommand("Input.dispatchKeyEvent", {
        type: "keyDown",
        modifiers,
        key: "Enter",
        code: "Enter",
        windowsVirtualKeyCode: 13,
        text: "\r",
      });
      await dbg.sendCommand("Input.dispatchKeyEvent", {
        type: "keyUp",
        modifiers,
        key: "Enter",
        code: "Enter",
        windowsVirtualKeyCode: 13,
      });
      await sleep(randInt(80, 200));
      continue;
    }
    await dbg.sendCommand("Input.dispatchKeyEvent", {
      type: "keyDown",
      modifiers,
      key: spec.key,
      code: spec.code,
      windowsVirtualKeyCode: spec.vk,
      text: spec.text,
      unmodifiedText: spec.text,
    });
    await sleep(randInt(8, 30));
    await dbg.sendCommand("Input.dispatchKeyEvent", {
      type: "keyUp",
      modifiers,
      key: spec.key,
      code: spec.code,
      windowsVirtualKeyCode: spec.vk,
    });
    let delay = randInt(38, 115);
    sincePause += 1;
    if (/[.,!?;:\s]/.test(ch)) delay += randInt(60, 180);
    if (sincePause >= pauseAt) {
      sincePause = 0;
      pauseAt = randInt(9, 16);
      delay += randInt(120, 320);
    }
    await sleep(delay);
  }
}

async function setRefOverlays(tab, visible) {
  await tab.win.webContents.executeJavaScript(
    `(() => {
      const existing = document.getElementById("__modesty_som_overlay__");
      if (existing) existing.remove();
      if (!${Boolean(visible)}) return;
      const box = document.createElement("div");
      box.id = "__modesty_som_overlay__";
      box.style.cssText = "position:fixed;inset:0;pointer-events:none;z-index:2147483647;";
      ${SHADOW_DOM_HELPERS_JS}
      for (const el of queryAllDeep(document, "[data-modesty-ref]", [])) {
        const ref = el.getAttribute("data-modesty-ref");
        const r = el.getBoundingClientRect();
        if (r.width < 2 || r.height < 2 || r.bottom < 0 || r.top > window.innerHeight) continue;
        const outline = document.createElement("div");
        outline.style.cssText =
          "position:fixed;left:" + r.left + "px;top:" + r.top + "px;width:" + r.width + "px;height:" + r.height +
          "px;border:1.5px solid #ff6556;background:rgba(255,101,86,0.08);box-sizing:border-box;";
        const badge = document.createElement("span");
        badge.textContent = "@" + ref;
        badge.style.cssText =
          "position:absolute;top:-1px;left:-1px;background:#ff6556;color:#fff;font:700 10px/1.1 monospace;padding:1px 3px;border-radius:2px;";
        outline.appendChild(badge);
        box.appendChild(outline);
      }
      document.documentElement.appendChild(box);
    })()`,
    true
  );
}

// ── Command Dispatcher ──────────────────────────────────────────────────────

async function settleAfterAction(tab, beforeSeq, maxMs = 8000) {
  if (tab.navSeq === beforeSeq) return false;
  const deadline = Date.now() + maxMs;
  while (Date.now() < deadline) {
    if (!tab.win.isDestroyed() && !tab.win.webContents.isLoading()) {
      const seq = tab.navSeq;
      await sleep(250);
      if (tab.navSeq === seq && !tab.win.webContents.isLoading()) return true;
    }
    await sleep(120);
  }
  return true;
}

async function handleAction(spec) {
  const action = String(spec.action || "open");
  const allowLocalhost = Boolean(spec.allow_localhost);
  const waitMs = Math.max(0, Math.min(Number(spec.wait_ms ?? 900), 15000));

  if (action === "ping") {
    return { ok: true, pong: true, tabs: listTabsSummary() };
  }

  if (action === "tabs") {
    const sub = String(spec.sub_action || "list");
    if (sub === "list") {
      return { ok: true, active_tab: activeTabId, tabs: listTabsSummary() };
    }
    if (sub === "new") {
      const tab = await createTab({ allowLocalhost });
      if (spec.url) {
        const blocked = isBlockedHostnameOrIp(spec.url, allowLocalhost);
        if (blocked) throw new Error(blocked);
        await loadUrlWithTimeout(tab, spec.url, NAV_TIMEOUT_MS);
        await sleep(waitMs);
      }
      const snap = await extractDomSnapshot(tab, { maxElements: 100 });
      return { ok: true, tab_id: tab.id, active_tab: activeTabId, tabs: listTabsSummary(), ...snap };
    }
    if (sub === "switch") {
      const tid = String(spec.tab_id || "");
      if (!tabs.has(tid)) throw new Error(`Tab not found: ${tid}`);
      activeTabId = tid;
      const tab = tabs.get(tid);
      const snap = await extractDomSnapshot(tab, { maxElements: 100 });
      return { ok: true, tab_id: tid, active_tab: activeTabId, tabs: listTabsSummary(), ...snap };
    }
    if (sub === "close") {
      const tid = String(spec.tab_id || activeTabId || "");
      if (!tid || !tabs.has(tid)) throw new Error(`Tab not found: ${tid}`);
      const tab = tabs.get(tid);
      tabs.delete(tid);
      if (!tab.win.isDestroyed()) tab.win.destroy();
      if (activeTabId === tid) {
        const rem = Array.from(tabs.keys());
        activeTabId = rem.length ? rem[rem.length - 1] : null;
      }
      return { ok: true, closed_tab: tid, active_tab: activeTabId, tabs: listTabsSummary() };
    }
    throw new Error(`Unknown tabs sub_action: ${sub}`);
  }

  if (action === "open") {
    const url = String(spec.url || "");
    const blocked = isBlockedHostnameOrIp(url, allowLocalhost);
    if (blocked) throw new Error(blocked);
    const tab = spec.new_tab
      ? await createTab({ allowLocalhost })
      : await resolveTab(spec.tab_id, { createIfMissing: true, allowLocalhost });
    tab.allowLocalhost = Boolean(allowLocalhost);
    activeTabId = tab.id;
    await loadUrlWithTimeout(tab, url, NAV_TIMEOUT_MS);
    await sleep(waitMs);
    const snap = await extractDomSnapshot(tab, {
      selector: spec.selector || "body",
      maxElements: spec.max_elements || 100,
    });
    return { ok: true, tab_id: tab.id, tabs: listTabsSummary(), ...snap };
  }

  if (action === "snapshot" || action === "extract") {
    let tab;
    if (spec.url) {
      const blocked = isBlockedHostnameOrIp(spec.url, allowLocalhost);
      if (blocked) throw new Error(blocked);
      tab = await resolveTab(spec.tab_id, { createIfMissing: true, allowLocalhost });
      tab.allowLocalhost = Boolean(allowLocalhost);
      activeTabId = tab.id;
      await loadUrlWithTimeout(tab, spec.url, NAV_TIMEOUT_MS);
      await sleep(waitMs);
    } else {
      tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    }
    const snap = await extractDomSnapshot(tab, {
      selector: spec.selector || "body",
      maxElements: spec.max_elements || 100,
    });
    return {
      ok: true,
      tab_id: tab.id,
      tabs: listTabsSummary(),
      console_error_count: tab.consoleLogs.filter((l) => l.level === "error").length,
      network_error_count: tab.networkErrors.length,
      ...snap,
    };
  }

  if (action === "click") {
    let tab;
    if (spec.url) {
      const blocked = isBlockedHostnameOrIp(spec.url, allowLocalhost);
      if (blocked) throw new Error(blocked);
      tab = await resolveTab(spec.tab_id, { createIfMissing: true, allowLocalhost });
      tab.allowLocalhost = Boolean(allowLocalhost);
      activeTabId = tab.id;
      await loadUrlWithTimeout(tab, spec.url, NAV_TIMEOUT_MS);
      await sleep(Math.min(waitMs, 600));
    } else {
      tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    }
    const hasCoords = Number.isFinite(Number(spec.x)) && Number.isFinite(Number(spec.y)) && spec.x !== undefined && spec.y !== undefined;
    let loc = null;
    let point = null;
    if (hasCoords) {
      point = { x: Number(spec.x), y: Number(spec.y) };
      loc = { ok: true, text: `(${Math.round(point.x)}, ${Math.round(point.y)})` };
    } else {
      const target = spec.ref_or_selector || spec.selector;
      loc = await locateAndScrollElement(tab, target);
      if (!loc || !loc.ok) throw new Error((loc && loc.error) || `Element not found: ${target}`);
      point = { x: loc.x, y: loc.y };
    }
    const before = tab.navSeq;
    await cdpClickPoint(tab, point.x, point.y, {
      doubleClick: Boolean(spec.double_click),
      button: String(spec.button || "left"),
      clickCount: spec.click_count ? Number(spec.click_count) : undefined,
      human: spec.human,
    });
    await sleep(waitMs);
    const navigated = await settleAfterAction(tab, before);
    if (navigated) await sleep(250);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return {
      ok: true,
      tab_id: tab.id,
      clicked: hasCoords ? `xy:${Math.round(point.x)},${Math.round(point.y)}` : spec.ref_or_selector || spec.selector,
      clicked_text: loc.text || "",
      clicked_x: Math.round(point.x),
      clicked_y: Math.round(point.y),
      navigated,
      tabs: listTabsSummary(),
      ...snap,
    };
  }

  if (action === "type") {
    let tab;
    if (spec.url) {
      const blocked = isBlockedHostnameOrIp(spec.url, allowLocalhost);
      if (blocked) throw new Error(blocked);
      tab = await resolveTab(spec.tab_id, { createIfMissing: true, allowLocalhost });
      tab.allowLocalhost = Boolean(allowLocalhost);
      activeTabId = tab.id;
      await loadUrlWithTimeout(tab, spec.url, NAV_TIMEOUT_MS);
      await sleep(Math.min(waitMs, 600));
    } else {
      tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    }
    const target = spec.ref_or_selector || spec.selector;
    const loc = await locateAndScrollElement(tab, target);
    if (!loc || !loc.ok) throw new Error((loc && loc.error) || `Element not found: ${target}`);
    const before = tab.navSeq;
    await cdpClickPoint(tab, loc.x, loc.y, { human: spec.human });
    if (spec.clear !== false) {
      const qJson = JSON.stringify(String(target));
      await evalFrame(
        tab,
        loc.frame_id,
        `(() => {
          ${SHADOW_DOM_HELPERS_JS}
          const q = ${qJson};
          const css = q.startsWith("@e") ? ('[data-modesty-ref="' + q.slice(1) + '"]') : q;
          const el = findDeep(document, css);
          if (el) {
            el.focus();
            if ("value" in el) {
              const proto = el.tagName === "TEXTAREA" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
              const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
              if (setter) setter.call(el, "");
              else el.value = "";
              el.dispatchEvent(new Event("input", { bubbles: true }));
            } else if (el.isContentEditable) {
              el.textContent = "";
            }
          }
          return true;
        })()`,
        { timeoutMs: 4000 }
      );
    }
    await humanType(tab, String(spec.text ?? ""), { human: spec.human });
    if (spec.submit) {
      await cdpPressKey(tab, "Enter", []);
    }
    await sleep(waitMs);
    const navigated = await settleAfterAction(tab, before);
    if (navigated) await sleep(250);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return {
      ok: true,
      tab_id: tab.id,
      typed_into: target,
      submitted: Boolean(spec.submit),
      typed_chars: Array.from(String(spec.text ?? "")).length,
      navigated,
      tabs: listTabsSummary(),
      ...snap,
    };
  }

  if (action === "press") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const before = tab.navSeq;
    await cdpPressKey(tab, String(spec.key || "Enter"), spec.modifiers || []);
    await sleep(waitMs);
    const navigated = await settleAfterAction(tab, before);
    if (navigated) await sleep(250);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return { ok: true, tab_id: tab.id, pressed: spec.key, navigated, tabs: listTabsSummary(), ...snap };
  }

  if (action === "hover") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const target = spec.ref_or_selector || spec.selector;
    const loc = await locateAndScrollElement(tab, target);
    if (!loc || !loc.ok) throw new Error((loc && loc.error) || `Element not found: ${target}`);
    const human = spec.human !== undefined ? Boolean(spec.human) : HUMAN_DEFAULT;
    const dbg = attachCdp(tab.win);
    if (human) {
      await humanMove(tab, loc.x, loc.y);
    } else {
      await dbg.sendCommand("Input.dispatchMouseEvent", {
        type: "mouseMoved",
        x: Math.max(1, Math.round(loc.x)),
        y: Math.max(1, Math.round(loc.y)),
      });
    }
    await sleep(Math.max(250, waitMs));
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return {
      ok: true,
      tab_id: tab.id,
      hovered: target,
      hovered_x: Math.round(loc.x),
      hovered_y: Math.round(loc.y),
      hovered_text: loc.text || "",
      tabs: listTabsSummary(),
      ...snap,
    };
  }

  if (action === "drag") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const dbg = attachCdp(tab.win);
    let fromPt = null;
    let toPt = null;
    if (spec.from_x !== undefined && spec.from_y !== undefined) {
      fromPt = { x: Number(spec.from_x), y: Number(spec.from_y) };
    } else {
      const loc = await locateAndScrollElement(tab, spec.from_selector || spec.selector);
      if (!loc || !loc.ok) throw new Error((loc && loc.error) || `Drag source not found: ${spec.from_selector || spec.selector}`);
      fromPt = { x: loc.x, y: loc.y };
    }
    if (spec.to_x !== undefined && spec.to_y !== undefined) {
      toPt = { x: Number(spec.to_x), y: Number(spec.to_y) };
    } else {
      const loc = await locateAndScrollElement(tab, spec.to_selector);
      if (!loc || !loc.ok) throw new Error((loc && loc.error) || `Drag target not found: ${spec.to_selector}`);
      toPt = { x: loc.x, y: loc.y };
    }
    const human = spec.human !== undefined ? Boolean(spec.human) : HUMAN_DEFAULT;
    if (human) await humanMove(tab, fromPt.x, fromPt.y);
    else await dbg.sendCommand("Input.dispatchMouseEvent", { type: "mouseMoved", x: Math.round(fromPt.x), y: Math.round(fromPt.y) });
    await sleep(randInt(30, 90));
    await dbg.sendCommand("Input.dispatchMouseEvent", {
      type: "mousePressed",
      x: Math.max(1, Math.round(fromPt.x)),
      y: Math.max(1, Math.round(fromPt.y)),
      button: "left",
      buttons: 1,
      clickCount: 1,
    });
    await sleep(randInt(40, 100));
    if (human) {
      await humanMove(tab, toPt.x, toPt.y, { buttons: 1, button: "left", steps: 16 });
    } else {
      await dbg.sendCommand("Input.dispatchMouseEvent", { type: "mouseMoved", x: Math.round(toPt.x), y: Math.round(toPt.y), buttons: 1, button: "left" });
    }
    await sleep(randInt(60, 140));
    await dbg.sendCommand("Input.dispatchMouseEvent", {
      type: "mouseReleased",
      x: Math.max(1, Math.round(toPt.x)),
      y: Math.max(1, Math.round(toPt.y)),
      button: "left",
      buttons: 0,
      clickCount: 1,
    });
    await sleep(waitMs);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return {
      ok: true,
      tab_id: tab.id,
      drag_from: { x: Math.round(fromPt.x), y: Math.round(fromPt.y) },
      drag_to: { x: Math.round(toPt.x), y: Math.round(toPt.y) },
      tabs: listTabsSummary(),
      ...snap,
    };
  }

  if (action === "upload") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const files = Array.isArray(spec.paths) ? spec.paths.map(String) : [];
    if (!files.length) throw new Error("upload requires non-empty 'paths'");
    const target = spec.ref_or_selector || spec.selector;
    const loc = await locateAndScrollElement(tab, target);
    if (!loc || !loc.ok) throw new Error((loc && loc.error) || `Element not found: ${target}`);
    const qJson = JSON.stringify(String(target));
    const objRes = await evalFrame(
      tab,
      loc.frame_id,
      `(() => {
        ${SHADOW_DOM_HELPERS_JS}
        const q = ${qJson};
        const css = q.startsWith("@e") ? ('[data-modesty-ref="' + q.slice(1) + '"]') : q;
        let el = findDeep(document, css);
        if (!el) return null;
        if (el.tagName === "INPUT" && (el.type || "").toLowerCase() === "file") return el;
        if (el.querySelector) el = el.querySelector('input[type="file"]') || el;
        if (el.tagName !== "INPUT" || (el.type || "").toLowerCase() !== "file") {
          const label = el.closest ? el.closest("label") : null;
          if (label) {
            const inp = label.querySelector('input[type="file"]');
            if (inp) return inp;
          }
          return null;
        }
        return el;
      })()`,
      { byValue: false, timeoutMs: 4000 }
    );
    if (!objRes || !objRes.objectId) {
      throw new Error(`No <input type=file> found for: ${target}`);
    }
    const dbg = attachCdp(tab.win);
    await dbg.sendCommand("DOM.setFileInputFiles", { files, objectId: objRes.objectId });
    await dbg.sendCommand("Runtime.releaseObject", { objectId: objRes.objectId }).catch(() => {});
    await sleep(waitMs);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return {
      ok: true,
      tab_id: tab.id,
      uploaded_into: target,
      files: files.map((f) => path.basename(f)),
      tabs: listTabsSummary(),
      ...snap,
    };
  }

  if (action === "select") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const frames = await listFrames(tab);
    const target = spec.ref_or_selector || spec.selector;
    const qJson = JSON.stringify(String(target || ""));
    const valJson = JSON.stringify(String(spec.value ?? ""));
    let res = null;
    let lastErr = null;
    for (const fr of frames) {
      try {
        res = await evalFrame(
          tab,
          fr.id,
          `(() => {
            ${SHADOW_DOM_HELPERS_JS}
            const q = ${qJson};
            const wanted = ${valJson};
            const css = q.startsWith("@e") ? ('[data-modesty-ref="' + q.slice(1) + '"]') : q;
            const el = findDeep(document, css);
            if (!el) return { notFound: true };
            if (el.tagName !== "SELECT") return { ok: false, error: "Select element not found: " + q };
            let matched = null;
            for (const opt of Array.from(el.options)) {
              if (opt.value === wanted || (opt.textContent || "").trim() === wanted) {
                matched = opt.value;
                break;
              }
            }
            if (matched === null) return { ok: false, error: "Option not found in select: " + wanted };
            el.value = matched;
            el.dispatchEvent(new Event("input", { bubbles: true }));
            el.dispatchEvent(new Event("change", { bubbles: true }));
            return { ok: true, selected: matched };
          })()`,
          { timeoutMs: 4000 }
        );
      } catch (err) {
        lastErr = err;
        continue;
      }
      if (res && (res.ok || (!res.notFound && res.error))) break;
    }
    if (!res || !res.ok) throw new Error((res && res.error) || (lastErr && lastErr.message) || "Select failed");
    await sleep(waitMs);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return { ok: true, tab_id: tab.id, selected: res.selected, tabs: listTabsSummary(), ...snap };
  }

  if (action === "scroll") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const dir = String(spec.direction || "down").toLowerCase();
    const amt = Math.max(50, Math.min(Number(spec.amount) || 650, 5000));
    const q = String(spec.ref_or_selector || "");
    const human = spec.human !== undefined ? Boolean(spec.human) : HUMAN_DEFAULT;
    if (!q && human && (dir === "down" || dir === "up")) {
      const dbg = attachCdp(tab.win);
      let vp = { w: 1280, h: 800 };
      try {
        vp = (await evalFrame(tab, null, "({w: window.innerWidth, h: window.innerHeight})", { timeoutMs: 2500 })) || vp;
      } catch {}
      const cx = Math.max(10, Math.round(vp.w / 2 + randInt(-60, 60)));
      const cy = Math.max(10, Math.round(vp.h / 2 + randInt(-40, 40)));
      const tabMouse = tab.mouse;
      if (tabMouse) await humanMove(tab, cx, cy, { steps: 5 }).catch(() => {});
      let remaining = amt;
      while (remaining > 0) {
        const step = Math.min(remaining, randInt(80, 170));
        await dbg.sendCommand("Input.dispatchMouseEvent", {
          type: "mouseWheel",
          x: cx,
          y: cy,
          deltaX: 0,
          deltaY: dir === "down" ? step : -step,
          modifiers: 0,
        });
        remaining -= step;
        await sleep(randInt(35, 110));
      }
    } else {
      const targetJson = JSON.stringify(q);
      await evalFrame(
        tab,
        null,
        `(() => {
          ${SHADOW_DOM_HELPERS_JS}
          const q = ${targetJson};
          const dir = ${JSON.stringify(dir)};
          const amt = ${amt};
          let scroller = null;
          if (q) {
            const css = q.startsWith("@e") ? ('[data-modesty-ref="' + q.slice(1) + '"]') : q;
            scroller = findDeep(document, css);
          }
          if (scroller) {
            if (dir === "top") scroller.scrollTop = 0;
            else if (dir === "bottom") scroller.scrollTop = scroller.scrollHeight;
            else if (dir === "up") scroller.scrollTop -= amt;
            else scroller.scrollTop += amt;
          } else {
            if (dir === "top") window.scrollTo(0, 0);
            else if (dir === "bottom") window.scrollTo(0, document.documentElement.scrollHeight);
            else if (dir === "up") window.scrollBy(0, -amt);
            else window.scrollBy(0, amt);
          }
          return true;
        })()`,
        { timeoutMs: 4000 }
      );
    }
    await sleep(waitMs);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return { ok: true, tab_id: tab.id, direction: dir, tabs: listTabsSummary(), ...snap };
  }

  if (action === "wait") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const timeout = Math.max(200, Math.min(Number(spec.timeout_ms) || 10000, 25000));
    const sel = spec.selector ? String(spec.selector) : null;
    const text = spec.text ? String(spec.text) : null;
    const deadline = Date.now() + timeout;
    let matched = false;
    while (Date.now() < deadline) {
      const frames = await listFrames(tab);
      for (const fr of frames) {
        try {
          const ok = await evalFrame(
            tab,
            fr.id,
            `(() => {
              ${SHADOW_DOM_HELPERS_JS}
              const sel = ${JSON.stringify(sel)};
              const txt = ${JSON.stringify(text)};
              let ok = true;
              if (sel) {
                const css = sel.startsWith("@e") ? ('[data-modesty-ref="' + sel.slice(1) + '"]') : sel;
                ok = ok && Boolean(findDeep(document, css));
              }
              if (txt) {
                const body = (document.body && (document.body.innerText || document.body.textContent)) || "";
                ok = ok && body.toLowerCase().includes(txt.toLowerCase());
              }
              return ok;
            })()`,
            { timeoutMs: 3000 }
          );
          if (ok) {
            matched = fr.id;
            break;
          }
        } catch {}
      }
      if (matched) break;
      await sleep(200);
    }
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return { ok: Boolean(matched), matched: Boolean(matched), tab_id: tab.id, tabs: listTabsSummary(), ...snap };
  }

  if (action === "navigate") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const nav = String(spec.nav_action || "reload");
    const wc = tab.win.webContents;
    const before = tab.navSeq;
    if (nav === "back") {
      if (wc.navigationHistory ? wc.navigationHistory.canGoBack() : wc.canGoBack()) {
        wc.navigationHistory ? wc.navigationHistory.goBack() : wc.goBack();
      }
    } else if (nav === "forward") {
      if (wc.navigationHistory ? wc.navigationHistory.canGoForward() : wc.canGoForward()) {
        wc.navigationHistory ? wc.navigationHistory.goForward() : wc.goForward();
      }
    } else if (nav === "reload") {
      wc.reload();
    } else {
      throw new Error(`Unknown navigate action: ${nav}`);
    }
    await sleep(waitMs);
    await settleAfterAction(tab, before, 6000).catch(() => {});
    await sleep(200);
    const snap = await extractDomSnapshot(tab, { maxElements: 100 });
    return { ok: true, tab_id: tab.id, nav_action: nav, tabs: listTabsSummary(), ...snap };
  }

  if (action === "network") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    let recs = tab.networkLog.slice();
    if (spec.filter) {
      const f = String(spec.filter).toLowerCase();
      recs = recs.filter((r) => String(r.url || "").toLowerCase().includes(f));
    }
    const limit = Math.max(1, Math.min(Number(spec.limit) || 40, MAX_NETWORK_LOG));
    recs = recs.slice(-limit);
    if (spec.include_body === false) {
      recs = recs.map(({ body, ...rest }) => rest);
    }
    if (spec.clear) tab.networkLog.length = 0;
    return {
      ok: true,
      tab_id: tab.id,
      url: tab.win.webContents.getURL() || "",
      count: recs.length,
      requests: recs,
    };
  }

  if (action === "downloads") {
    const sub = String(spec.sub_action || "list");
    if (sub === "clear") {
      downloads.length = 0;
      return { ok: true, cleared: true, downloads: [] };
    }
    if (sub !== "list") throw new Error(`Unknown downloads sub_action: ${sub}`);
    return { ok: true, count: downloads.length, downloads: downloads.slice(0, 30) };
  }

  if (action === "screenshot") {
    let tab;
    if (spec.url) {
      const blocked = isBlockedHostnameOrIp(spec.url, allowLocalhost);
      if (blocked) throw new Error(blocked);
      tab = await resolveTab(spec.tab_id, { createIfMissing: true, allowLocalhost });
      tab.allowLocalhost = Boolean(allowLocalhost);
      activeTabId = tab.id;
      await loadUrlWithTimeout(tab, spec.url, NAV_TIMEOUT_MS);
      await sleep(waitMs);
    } else {
      tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    }
    const width = Math.max(320, Math.min(Number(spec.width) || 1280, 2560));
    const height = Math.max(240, Math.min(Number(spec.height) || 800, 2000));
    tab.win.setContentSize(width, height);
    await sleep(150);

    let elements = [];
    if (spec.annotate_refs) {
      const snap = await extractDomSnapshot(tab, { maxElements: 100 });
      elements = snap.elements || [];
      await setRefOverlays(tab, true);
      await sleep(80);
    }

    const dbg = attachCdp(tab.win);
    let pngBuf;
    try {
      if (spec.full_page) {
        const shot = await Promise.race([
          dbg.sendCommand("Page.captureScreenshot", {
            format: "png",
            captureBeyondViewport: true,
            fromSurface: true,
          }),
          sleep(8000).then(() => {
            throw new Error("CDP full_page screenshot timed out");
          }),
        ]);
        pngBuf = Buffer.from(shot.data, "base64");
      } else {
        const img = await tab.win.webContents.capturePage();
        pngBuf = img.toPNG();
      }
    } finally {
      if (spec.annotate_refs) {
        await setRefOverlays(tab, false).catch(() => {});
      }
    }
    const outPath = String(spec.output_path || "");
    if (!outPath) throw new Error("screenshot action requires output_path");
    fs.mkdirSync(path.dirname(outPath), { recursive: true });
    fs.writeFileSync(outPath, pngBuf);
    return {
      ok: true,
      tab_id: tab.id,
      path: outPath,
      title: tab.win.webContents.getTitle() || "",
      url: tab.win.webContents.getURL() || "",
      full_page: Boolean(spec.full_page),
      annotated: Boolean(spec.annotate_refs),
      elements: spec.annotate_refs ? elements : undefined,
      tabs: listTabsSummary(),
    };
  }

  if (action === "eval") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const expr = String(spec.expression || "");
    if (!expr.trim()) throw new Error("eval requires a non-empty expression");
    const dbg = attachCdp(tab.win);
    const evaluated = await dbg.sendCommand("Runtime.evaluate", {
      expression: expr,
      returnByValue: true,
      awaitPromise: true,
    });
    if (evaluated.exceptionDetails) {
      const msg =
        (evaluated.exceptionDetails.exception && evaluated.exceptionDetails.exception.description) ||
        evaluated.exceptionDetails.text ||
        "JavaScript evaluation error";
      throw new Error(msg);
    }
    return {
      ok: true,
      tab_id: tab.id,
      url: tab.win.webContents.getURL() || "",
      result: evaluated.result ? evaluated.result.value : null,
    };
  }

  if (action === "cookies") {
    const sess = ensureSession();
    const sub = String(spec.sub_action || "list");
    if (sub === "list") {
      const filter = spec.domain ? { domain: String(spec.domain) } : {};
      const cookies = await sess.cookies.get(filter);
      return {
        ok: true,
        count: cookies.length,
        cookies: cookies.slice(0, 100).map((c) => ({
          name: c.name,
          domain: c.domain,
          path: c.path,
          secure: Boolean(c.secure),
          httpOnly: Boolean(c.httpOnly),
          session: Boolean(c.session),
          expirationDate: c.expirationDate || null,
          value_len: (c.value || "").length,
        })),
      };
    }
    if (sub === "clear") {
      if (spec.domain) {
        const cookies = await sess.cookies.get({ domain: String(spec.domain) });
        for (const c of cookies) {
          const proto = c.secure ? "https" : "http";
          const dom = (c.domain || "").replace(/^\./, "");
          if (dom) {
            await sess.cookies.remove(`${proto}://${dom}${c.path || "/"}`, c.name).catch(() => {});
          }
        }
        return { ok: true, cleared_domain: spec.domain, removed: cookies.length };
      }
      await sess.clearStorageData({
        storages: ["cookies", "localstorage", "sessionstorage", "indexdb", "cachestorage"],
      });
      return { ok: true, cleared: "all_storage_and_cookies" };
    }
    throw new Error(`Unknown cookies sub_action: ${sub}`);
  }

  if (action === "console") {
    const tab = await resolveTab(spec.tab_id, { createIfMissing: false, allowLocalhost });
    const logs = tab.consoleLogs.slice();
    const netErrors = tab.networkErrors.slice();
    if (spec.clear) {
      tab.consoleLogs.length = 0;
      tab.networkErrors.length = 0;
    }
    return {
      ok: true,
      tab_id: tab.id,
      url: tab.win.webContents.getURL() || "",
      console_logs: logs,
      network_errors: netErrors,
    };
  }

  throw new Error(`Unknown browser action: ${action}`);
}

// ── Entrypoints: Persistent Daemon vs Single-Shot ───────────────────────────

async function runDaemon() {
  ensureSession();
  emitDaemon(0, { ok: true, ready: true, profile_dir: PROFILE_DIR });

  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  let chain = Promise.resolve();

  rl.on("line", (line) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    let req;
    try {
      req = JSON.parse(trimmed);
    } catch (err) {
      emitDaemon(null, { ok: false, error: `Invalid request JSON: ${err.message}` });
      return;
    }
    const reqId = req.id ?? null;
    if (req.action === "shutdown") {
      emitDaemon(reqId, { ok: true, shutting_down: true });
      app.exit(0);
      return;
    }
    chain = chain.then(async () => {
      try {
        const res = await handleAction(req);
        emitDaemon(reqId, res);
      } catch (err) {
        emitDaemon(reqId, {
          ok: false,
          error: err && err.message ? err.message : String(err),
        });
      }
    });
  });

  rl.on("close", () => {
    app.exit(0);
  });
}

function readSingleSpecFromStdin(timeoutMs = STDIN_TIMEOUT_MS) {
  return new Promise((resolve, reject) => {
    let data = "";
    let settled = false;
    const finish = (err, val) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (err) reject(err);
      else resolve(val);
    };
    const timer = setTimeout(() => finish(new Error("Timed out reading task JSON from stdin")), timeoutMs);
    process.stdin.setEncoding("utf8");
    process.stdin.on("data", (c) => (data += c));
    process.stdin.on("end", () => finish(null, data.trim()));
    process.stdin.on("error", (e) => finish(e));
    process.stdin.resume();
  });
}

async function runSingleShot() {
  try {
    const raw = await readSingleSpecFromStdin();
    const spec = JSON.parse(raw);
    const res = await handleAction(spec);
    emitSingle(res);
    app.exit(res.ok ? 0 : 1);
  } catch (err) {
    emitSingle({ ok: false, error: err && err.message ? err.message : String(err) });
    app.exit(1);
  }
}

app.on("window-all-closed", (e) => {
  if (IS_DAEMON) {
    e.preventDefault();
  }
});

app.whenReady().then(IS_DAEMON ? runDaemon : runSingleShot);
