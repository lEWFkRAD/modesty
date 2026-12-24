import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DESKTOP = path.resolve(__dirname, '..');
const REPO = path.resolve(DESKTOP, '..');

function readDesktop(rel) {
  return fs.readFileSync(path.join(DESKTOP, rel), 'utf8');
}

function readRendererStyles() {
  const entry = readDesktop('renderer/styles.css');
  return entry.replace(/@import\s+["']([^"']+)["'];/g, (_, p) => readDesktop(path.join('renderer', p)));
}

function readRepo(rel) {
  return fs.readFileSync(path.join(REPO, rel), 'utf8');
}

function srgbToLin(c) {
  const v = Math.max(0, Math.min(1, c));
  return v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4);
}

function relLum([r, g, b]) {
  return 0.2126 * srgbToLin(r / 255) + 0.7152 * srgbToLin(g / 255) + 0.0722 * srgbToLin(b / 255);
}

function contrastRatio(rgb1, rgb2) {
  const l1 = relLum(rgb1);
  const l2 = relLum(rgb2);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

function alphaBlend([r, g, b, a], [br, bg, bb]) {
  return [r * a + br * (1 - a), g * a + bg * (1 - a), b * a + bb * (1 - a)];
}

function parseColor(val) {
  const v = val.trim().toLowerCase();
  const hm = v.match(/^#([0-9a-f]{3}|[0-9a-f]{6})$/);
  if (hm) {
    let h = hm[1];
    if (h.length === 3) h = h[0] + h[0] + h[1] + h[1] + h[2] + h[2];
    return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16), 1];
  }
  const rm = v.match(/^rgba?\(\s*([0-9.]+)\s*,\s*([0-9.]+)\s*,\s*([0-9.]+)(?:\s*,\s*([0-9.]+))?\s*\)$/);
  if (rm) {
    return [Number(rm[1]), Number(rm[2]), Number(rm[3]), rm[4] !== undefined ? Number(rm[4]) : 1];
  }
  return null;
}

test('settings-views.js mounts #legal-licenses-card on DOMContentLoaded with required legal links and notices', () => {
  const src = readDesktop('renderer/modules/settings-views.js');
  const html = readDesktop('renderer/index.html');
  assert.match(html, /id="view-about"[\s\S]*class="page-column/, 'index.html must expose #view-about .page-column');

  const appended = [];
  const listeners = new Map();
  const col = {
    appendChild(node) {
      appended.push(node);
    },
  };
  const fakeDoc = {
    getElementById(id) {
      return appended.find((n) => n.id === id) || null;
    },
    querySelector(sel) {
      return sel === '#view-about .page-column' ? col : null;
    },
    createElement(tag) {
      return {
        tagName: tag.toUpperCase(),
        className: '',
        id: '',
        innerHTML: '',
        attrs: {},
        setAttribute(k, v) {
          this.attrs[k] = v;
        },
        addEventListener() {},
      };
    },
    addEventListener(ev, fn) {
      if (!listeners.has(ev)) listeners.set(ev, []);
      listeners.get(ev).push(fn);
    },
  };

  const ctx = {
    document: fakeDoc,
    window: {},
    $: () => null,
    apiFetch: async () => ({ ok: false }),
    escHtml: (s) => String(s),
    showToast: () => {},
  };
  vm.runInNewContext(src, ctx);

  const domHandlers = listeners.get('DOMContentLoaded') || [];
  assert.ok(domHandlers.length >= 1, 'settings-views.js must register a DOMContentLoaded handler');
  for (const fn of domHandlers) fn();
  // Second call must stay idempotent
  for (const fn of domHandlers) fn();

  assert.equal(appended.length, 1, '#legal-licenses-card must mount once idempotently');
  const card = appended[0];
  assert.equal(card.id, 'legal-licenses-card');

  const body = card.innerHTML;
  for (const url of [
    'https://onyxisystems.com/terms',
    'https://onyxisystems.com/privacy',
    'https://onyxisystems.com/security',
  ]) {
    assert.ok(body.includes(url), `missing required URL ${url}`);
  }
  assert.ok(body.includes('security@onyxisystems.com'), 'missing security@onyxisystems.com');
  assert.match(body, /rel="noopener noreferrer"/, 'external links must set rel="noopener noreferrer"');
  assert.match(body, /AI Output Disclaimer/i, 'must display AI Output Disclaimer');
  assert.match(body, /481/, 'must reference 481 external crates');
  assert.match(body, /MPL-2\.0/, 'must reference MPL-2.0');

  for (const crate of ['cssparser', 'cssparser-macros', 'dtoa-short', 'option-ext', 'selectors', 'r-efi', 'ryu']) {
    assert.ok(body.includes(crate), `missing crate attribution for ${crate}`);
  }
  for (const font of ['ChakraPetch', 'Fraunces', 'Nunito', 'Lora', 'Karla', 'AtkinsonHyperlegible']) {
    assert.ok(body.includes(font), `missing font attribution for ${font}`);
  }
});

test('styles.css #legal-licenses-card enforces M-01 5px geometry, 3px .legal-led, and WCAG 2.1 AA contrast', () => {
  const css = readRendererStyles();
  const noComments = css.replace(/\/\*[\s\S]*?\*\//g, '');

  const legalStart = noComments.indexOf('#legal-licenses-card.legal-licenses-card');
  assert.ok(legalStart >= 0, 'styles.css must define #legal-licenses-card.legal-licenses-card');
  const legalSection = noComments.slice(legalStart);

  assert.match(legalSection, /#legal-licenses-card\.legal-licenses-card\s*\{[\s\S]*?border-radius:\s*5px/, 'card must use M-01 5px border-radius');
  assert.match(legalSection, /#legal-licenses-card\.legal-licenses-card\s*\{[\s\S]*?background:\s*var\(--bg-input\)/, 'card must sit on --bg-input');
  assert.match(legalSection, /\.legal-link-key\s*\{[\s\S]*?border-radius:\s*5px[\s\S]*?background:\s*var\(--bg-elevated\)[\s\S]*?color:\s*var\(--text\)/, 'link keys must use 5px radius and --text on --bg-elevated');
  assert.match(legalSection, /\.legal-led\s*\{[\s\S]*?width:\s*3px/, '.legal-led must be a 3px vertical tick');

  // Verify --accent is never used for text/link color in the Legal & Licenses rules
  const legalRules = [...noComments.matchAll(/([^{}]*legal-[^{}]*)\{([^{}]*)\}/g)].map((m) => m[2]);
  const colorDecls = legalRules.flatMap((body) => [...body.matchAll(/(?:^|[;\s])color\s*:\s*([^;]+)(?:;|$)/g)].map((m) => m[1].trim()));
  assert.ok(colorDecls.length >= 6, 'expected color declarations in Legal & Licenses CSS');
  for (const val of colorDecls) {
    assert.ok(!val.includes('--accent'), `Legal & Licenses text/links must never use var(--accent) (found ${val})`);
  }

  // Parse all theme blocks and verify mathematical WCAG 2.1 AA contrast (>= 4.5:1)
  const themes = new Map();
  const blockRe = /(?::root|body\[data-theme="([^"]+)"\]|html\[data-theme="([^"]+)"\]|\[data-theme="([^"]+)"\])\s*\{([^}]+)\}/g;
  let m;
  while ((m = blockRe.exec(noComments))) {
    const tname = m[1] || m[2] || m[3] || ':root';
    if (!themes.has(tname)) themes.set(tname, {});
    const vars = themes.get(tname);
    for (const vmMatch of m[4].matchAll(/(--[A-Za-z0-9_-]+)\s*:\s*([^;]+);/g)) {
      vars[vmMatch[1]] = vmMatch[2].trim();
    }
  }
  const root = themes.get(':root') || {};
  let checkedThemes = 0;
  for (const [tname, tvars] of themes.entries()) {
    if (tname === ':root') continue;
    const merged = { ...root, ...tvars };
    const bgInput = merged['--bg-input'] ? parseColor(merged['--bg-input']) : null;
    const bgElevated = merged['--bg-elevated'] ? parseColor(merged['--bg-elevated']) : null;
    if (!bgInput || !bgElevated) continue;
    checkedThemes++;

    const inputRgb = bgInput.slice(0, 3);
    for (const fgKey of ['--text', '--text-muted', '--text-dim']) {
      const c = merged[fgKey] ? parseColor(merged[fgKey]) : null;
      assert.ok(c, `Theme ${tname} must define ${fgKey}`);
      const fgRgb = c[3] < 1 ? alphaBlend(c, inputRgb) : c.slice(0, 3);
      const cr = contrastRatio(fgRgb, inputRgb);
      assert.ok(cr >= 4.5, `Theme ${tname} ${fgKey} on --bg-input failed WCAG AA: ${cr.toFixed(2)}:1`);
    }

    const elevRgb = bgElevated.slice(0, 3);
    const textCol = parseColor(merged['--text']);
    assert.ok(textCol, `Theme ${tname} must define --text`);
    const textRgb = textCol[3] < 1 ? alphaBlend(textCol, elevRgb) : textCol.slice(0, 3);
    const linkCr = contrastRatio(textRgb, elevRgb);
    assert.ok(linkCr >= 4.5, `Theme ${tname} --text on --bg-elevated (.legal-link-key) failed WCAG AA: ${linkCr.toFixed(2)}:1`);
  }
  assert.ok(checkedThemes >= 9, `Expected >= 9 desktop themes checked, got ${checkedThemes}`);
});

test('Compliance docs and UI files contain zero em dashes and SECURITY.md reflects native tao/wry', () => {
  const files = [
    'THIRD_PARTY_LICENSES.md',
    'NOTICE',
    'SECURITY.md',
    'desktop/renderer/modules/settings-views.js',
    'desktop/tests/legal-licenses.test.mjs',
  ];
  for (const rel of files) {
    const content = readRepo(rel);
    assert.ok(!content.includes('\u2014'), `${rel} must contain zero em dashes`);
  }

  const security = readRepo('SECURITY.md');
  assert.doesNotMatch(security, /electron|contextIsolation|nodeIntegration/i, 'SECURITY.md must remove stale Electron claims');
  for (const term of ['tao', 'wry', 'modesty-relay', 'modesty-secrets', 'modesty-effects', 'security@onyxisystems.com']) {
    assert.ok(security.includes(term), `SECURITY.md must document ${term}`);
  }
});
