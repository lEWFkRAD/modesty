import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DESKTOP = path.resolve(__dirname, '..');
const REPO = path.resolve(DESKTOP, '..');

function read(rel) {
  // Git may check files out with Windows line endings.
  return fs.readFileSync(path.join(DESKTOP, rel), 'utf8').replaceAll('\r\n', '\n');
}

// MOD-786 Wave 5: styles.css is now an @import entry point; expand it in
// cascade order so assertions see the same CSS the WebView does.
function readStyles() {
  const entry = read('renderer/styles.css');
  let out = '';
  for (const line of entry.split('\n')) {
    const m = line.match(/@import\s+"([^"]+)"/);
    out += m ? read('renderer/' + m[1]) + '\n' : line + '\n';
  }
  return out;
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

test('a copy goes through the shell where there is one, and only a plain browser takes a link', async () => {
  const load = (desktop) => {
    const clicked = [];
    const context = {
      window: { modestyDesktop: desktop }, Blob, setTimeout: () => 0,
      URL: { createObjectURL: () => 'blob:mock', revokeObjectURL() {} },
      FileReader: class { readAsDataURL(b) { b.arrayBuffer().then((d) => { this.result = `data:x;base64,${Buffer.from(d).toString('base64')}`; this.onload(); }); } },
      document: { body: { appendChild() {} }, createElement: () => ({ click() { clicked.push(this.download); }, remove() {} }) },
    };
    vm.runInNewContext(fs.readFileSync(path.join(REPO, 'desktop/renderer/modules/utils.js'), 'utf8'), context);
    return { save: context.window.ModestyUtils.saveFile, clicked };
  };
  const sent = [];
  const shell = load({ saveFile: async (name, data) => { sent.push([name, Buffer.from(data, 'base64').toString()]); return { ok: true, name: 'plan (2).txt' }; } });
  assert.equal(await shell.save('plan.txt', new Blob(['hello'])), 'plan (2).txt');
  assert.deepEqual(sent, [['plan.txt', 'hello']]);
  assert.deepEqual(shell.clicked, []);

  const full = load({ saveFile: async () => ({ ok: false, error: 'No room left.' }) });
  await assert.rejects(full.save('plan.txt', new Blob(['hello'])), /No room left/);

  const browser = load(undefined);
  assert.equal(await browser.save('plan.txt', new Blob(['hello'])), 'plan.txt');
  assert.deepEqual(browser.clicked, ['plan.txt']);

  // A link made anywhere else would do nothing in the shell, without a word.
  const dir = path.join(REPO, 'desktop/renderer/modules');
  const others = fs.readdirSync(dir).filter((f) => f.endsWith('.js') && f !== 'utils.js' && /\.download\s*=|download:/.test(fs.readFileSync(path.join(dir, f), 'utf8')));
  assert.deepEqual(others, []);
});

test('Native Rust modesty-desktop security, bridge, and widget invariants', () => {
  const rustMain = fs.readFileSync(path.join(REPO, 'crates/modesty-desktop/src/main.rs'), 'utf8');
  const bridge = fs.readFileSync(path.join(REPO, 'crates/modesty-desktop/src/bridge.js'), 'utf8');

  assert.match(rustMain, /ALLOWED_OPEN_EXTS/, 'Rust shell must enforce safe file extension allowlist');
  assert.match(rustMain, /is_sensitive_home_path/, 'Rust shell must block sensitive credential dirs');
  assert.match(rustMain, /with_custom_protocol\("modesty"/, 'Rust shell must serve assets over modesty:// protocol');
  assert.match(rustMain, /"--widget"/, 'Rust shell must support --widget mode');
  assert.match(rustMain, /hostname_str/, 'Rust shell must expose clientOrigin hostname');
  assert.match(bridge, /window\.modestyDesktop\s*=/, 'Bridge must expose window.modestyDesktop');
  assert.match(bridge, /focusWebview\s*:\s*\(\)\s*=>\s*invoke\('focus_webview'\)/, 'Bridge must expose focusWebview() for Wayland/WebKitGTK keyboard focus recovery');
  assert.match(rustMain, /"focus_webview"/, 'Rust shell must handle focus_webview IPC');
  assert.match(rustMain, /UserEvent::FocusWebView/, 'Rust shell must focus WebView after page load');
  assert.match(bridge, /window\.modestyWidget\s*=/, 'Bridge must expose window.modestyWidget');
});

test('Renderer HTML CSP, Build Watch sandbox, and Split-Chat scope', () => {
  const html = read('renderer/index.html');
  assert.match(html, /http-equiv="Content-Security-Policy"/, 'index.html must declare a CSP');
  assert.doesNotMatch(html, /wasm-unsafe-eval/, 'CSP must not allow wasm-unsafe-eval after Glassen removal');
  assert.match(html, /id="btn-launch-desktop-hologram"/, 'Settings must keep native hologram launcher button');

  const bw = read('renderer/modules/build-watch-panel.js');
  assert.match(bw, /<iframe[^>]*id="bw-preview-iframe"[^>]*sandbox=/, 'Build Watch iframe must be sandboxed');
  assert.match(bw, /noopener,noreferrer/, 'External popout must set noopener,noreferrer');

  const sc = read('renderer/modules/split-chat.js');
  assert.match(sc, /scope\s*:/, 'Split-Chat must propagate active workspace scope');

  const app = read('renderer/app.js');
  assert.match(app, /e\.deltaY\s*!==\s*0\s*\?\s*e\.deltaY\s*:\s*e\.deltaX/, 'Shift+scroll must support both deltaY and Shift-remapped deltaX');
  assert.match(app, /commitUiScale\(activeUiScale/, 'Shift+scroll must live-scale UI');
  assert.match(app, /hasHorizontalScrollAncestor/, 'Shift+scroll must not hijack horizontal scrolling over wide code/tables');
  const wallSrc = read('renderer/modules/work-wall.js');
  assert.match(wallSrc, /stageSrcdoc\(data, false\)/, 'Work wall page thumbnails must apply the no-network CSP via stageSrcdoc');
});

test('The guide names the Subagent Fleet shortcut that the panel binds', () => {
  const guide = read('renderer/modules/onboarding-guide.js');
  assert.match(guide, /Subagent Fleet \(Ctrl\+Shift\+U/, 'guide says Ctrl+Shift+U');
  assert.doesNotMatch(guide, /Subagent Fleet \(Ctrl\+Shift\+A/, 'Ctrl+Shift+A opens the Artifact Library');
});

test('The guide names the Subagent Fleet shortcut that the panel binds', () => {
  const guide = read('renderer/modules/onboarding-guide.js');
  assert.match(guide, /Subagent Fleet \(Ctrl\+Shift\+U/, 'guide says Ctrl+Shift+U');
  assert.doesNotMatch(guide, /Subagent Fleet \(Ctrl\+Shift\+A/, 'Ctrl+Shift+A opens the Artifact Library');
});

test('No Ctrl+Shift+A collision between Subagents and Artifacts', () => {
  const sa = read('renderer/modules/subagents-panel.js');
  const nu = read('renderer/modules/nocturne-upgrades.js');
  assert.match(nu, /k\s*===\s*'a'|key\.toLowerCase\(\)\s*===\s*'a'/, 'Artifacts keeps Ctrl+Shift+A');
  assert.doesNotMatch(sa, /shiftKey[^;\n]*key\.toLowerCase\(\)\s*===\s*'a'/, 'Subagents must not collide on Ctrl+Shift+A');
});

test('Document Reader placement, native theme framing, composer target, and shortcut hygiene', () => {
  const dr = read('renderer/modules/document-reader.js');
  const wp = read('renderer/modules/word-peek.js');
  const omni = read('renderer/modules/omnibox.js');

  assert.doesNotMatch(dr, /querySelector\(\s*['"]nav\.nav-sleek['"]\s*\)/, 'Document Reader must not pollute 2-column nav.nav-sleek');
  assert.match(dr, /querySelector\(\s*['"]\.composer-left['"]\s*\)/, 'Document Reader trigger mounts in .composer-left next to Attach');
  assert.match(dr, /nocturne-modal-backdrop/, 'Document Reader must use native .nocturne-modal-backdrop');
  assert.match(dr, /nocturne-modal wide doc-reader-modal/, 'Document Reader must use native .nocturne-modal frame');
  assert.match(dr, /getElementById\(\s*['"]msg['"]\s*\)/, 'Insert into chat must target #msg composer textarea');
  assert.doesNotMatch(dr, /shiftKey[^;\n]*key\.toLowerCase\(\)\s*===\s*'d'/, 'Document Reader must not collide with Split Chat on Ctrl+Shift+D');
  assert.match(dr, /shiftKey[^;\n]*key\.toLowerCase\(\)\s*===\s*'o'/, 'Document Reader binds Ctrl+Shift+O');
  assert.match(omni, /DocumentReader/, 'Omnibox must register Document Reader action');
  assert.doesNotMatch(dr, /--bg-panel|--bg-elev\b|#5b8def/, 'Document Reader must not use nonexistent theme tokens or hardcoded blue');
  assert.doesNotMatch(wp, /--bg-panel|--bg-elev\b|#5b8def/, 'Word Peek must not use nonexistent theme tokens or hardcoded blue');
  assert.doesNotMatch(wp, /createElement\(\s*['"]style['"]\s*\)/, 'Word Peek styles must live in styles.css, not runtime <style> injection');
});

test('UX audit invariants: utils.js, ModalManager, drop-veil guard, curated themes parity, typography, z-index', () => {
  const html = read('renderer/index.html');
  const css = readStyles();
  const app = read('renderer/app.js');
  const nu = read('renderer/modules/nocturne-upgrades.js');
  const mm = read('renderer/modules/modal-manager.js');

  assert.match(html, /<script src="modules\/utils\.js"><\/script>/, 'index.html must load shared utils.js');
  assert.match(html, /<script src="modules\/modal-manager\.js"><\/script>/, 'index.html must load modal-manager.js');
  assert.match(mm, /aria-modal/, 'ModalManager must enforce aria-modal');
  assert.match(mm, /e\.key === 'Tab'/, 'ModalManager must trap Tab focus inside active modal');
  assert.match(mm, /e\.key === 'Escape'/, 'ModalManager must close top modal on Escape');

  assert.match(nu, /nocturne-slash-modal[\s\S]{0,240}aria-modal/, 'Slash modal must set aria-modal');
  assert.match(nu, /nocturne-model-modal[\s\S]{0,240}aria-modal/, 'Model modal must set aria-modal');

  assert.match(app, /hasActiveModalForDrop/, 'Global drag/drop must skip when a modal is open');

  const expectedThemes = ['rack', 'nocturne', 'nocturne-paper', 'instrument', 'daylight', 'rose', 'sage', 'classic-light', 'oled'];
  const dots = [...html.matchAll(/class="theme-dot"[^>]*data-pick-theme="([^"]+)"/g)].map((m) => m[1]);
  const cards = [...html.matchAll(/class="theme-card"[^>]*data-pick-theme="([^"]+)"/g)].map((m) => m[1]);
  assert.deepEqual(dots, expectedThemes, 'Sidebar theme dots should expose the curated themes (m01-pill is an alias of nocturne)');
  assert.deepEqual(cards, expectedThemes, 'Settings theme cards should expose the curated themes (m01-pill is an alias of nocturne)');
  assert.match(html, /<script src="modules\/m01-pill-theme\.js"><\/script>/, 'index.html must load m01-pill-theme.js');
  // A new install starts with a look the page knows, every installer notes the same one, and a picked theme wins.
  const startLook = read('../crates/modesty-desktop/src/main.rs').match(/NEW_INSTALL_THEME: &str = "([^"]+)"/)[1];
  assert.ok(expectedThemes.includes(startLook), `${startLook} must be one of the themes`);
  for (const installer of ['../install.sh', '../deploy/windows/ModestyDesktop.psm1']) {
    assert.equal(read(installer).match(/"startTheme": "([^"]+)"/)[1], startLook, `${installer} must note the same look`);
  }
  assert.match(app, /localStorage\.getItem\('modesty_theme'\) \|\| desktopCfg\?\.startTheme \|\| 'rack'/);

  assert.doesNotMatch(css, /font-weight:\s*(550|620|650)\b/, 'Must not use phantom font-weights');
  assert.doesNotMatch(css, /font-family:\s*ui-monospace, SFMono-Regular, Menlo, monospace;/, 'Monospace rules must use var(--font-mono)');
  assert.match(css, /--ui-font-size\s*:/, '--ui-font-size must be defined in :root');
  assert.match(css, /--z-drop-veil\s*:\s*850/, '--z-drop-veil must sit below --z-modal (900)');
  assert.match(css, /--z-lightbox\s*:/, '--z-lightbox token must be defined');
  assert.doesNotMatch(css, /z-index:\s*(950|999)\b/, 'Drop veil and lightbox must use z-index tokens, not raw 950/999');
  assert.match(css, /ChakraPetch-Regular\.woff2/, 'styles.css must load WOFF2 fonts');
});

test('Desktop styles.css WCAG 2.1 AA contrast (>= 4.5:1) across curated themes, balanced braces & focus', () => {
  const css = readStyles();
  const noComments = css.replace(/\/\*[\s\S]*?\*\//g, '');

  let depth = 0;
  for (const ch of noComments) {
    if (ch === '{') depth++;
    else if (ch === '}') depth--;
    assert.ok(depth >= 0, 'Unbalanced closing brace in styles.css');
  }
  assert.equal(depth, 0, 'Unclosed brace in styles.css');

  assert.match(noComments, /--z-omnibox\s*:\s*960/, 'Omnibox z-index token must be > modal (900)');
  assert.match(noComments, /:focus-visible/, 'Global :focus-visible rule must exist');
  assert.match(noComments, /--ink-emboss-body/, 'Embossed typewriter typography tokens must exist');

  const themes = new Map();
  const blockRe = /(?::root|body\[data-theme="([^"]+)"\]|html\[data-theme="([^"]+)"\]|\[data-theme="([^"]+)"\])\s*\{([^}]+)\}/g;
  let m;
  while ((m = blockRe.exec(noComments))) {
    const tname = m[1] || m[2] || m[3] || ':root';
    if (!themes.has(tname)) themes.set(tname, {});
    const vars = themes.get(tname);
    for (const vm of m[4].matchAll(/(--[A-Za-z0-9_-]+)\s*:\s*([^;]+);/g)) {
      vars[vm[1]] = vm[2].trim();
    }
  }
  const root = themes.get(':root') || {};
  let checkedThemes = 0;
  for (const [tname, tvars] of themes.entries()) {
    if (tname === ':root') continue;
    const merged = { ...root, ...tvars };
    const bg = merged['--bg'] ? parseColor(merged['--bg']) : null;
    if (!bg) continue;
    checkedThemes++;
    const bgRgb = bg.slice(0, 3);
    for (const key of ['--text', '--text-muted', '--text-dim', '--accent']) {
      const c = merged[key] ? parseColor(merged[key]) : null;
      if (!c) continue;
      const fg = c[3] < 1 ? alphaBlend(c, bgRgb) : c.slice(0, 3);
      const cr = contrastRatio(fg, bgRgb);
      assert.ok(cr >= 4.5, `Theme ${tname} ${key} on --bg failed WCAG AA: ${cr.toFixed(2)}:1 (< 4.5)`);
    }
  }
  assert.ok(checkedThemes >= 5, `Expected >= 5 desktop themes checked, got ${checkedThemes}`);
});

// Splits a selector list at its commas, but not at those inside :is(…).
const selectorList = (selectors) => selectors.split(/,(?![^()]*\))/).map((one) => one.trim());

// The value that wins for a selector: the last plain rule (outside @media) that names it and sets the property.
function lastValue(css, selector, property) {
  let plain = css.replace(/\/\*[\s\S]*?\*\//g, '');
  for (let at = plain.search(/@(media|supports|keyframes)/); at >= 0; at = plain.search(/@(media|supports|keyframes)/)) {
    let end = plain.indexOf('{', at) + 1;
    for (let depth = 1; depth > 0; end++) depth += plain[end] === '{' ? 1 : plain[end] === '}' ? -1 : 0;
    plain = plain.slice(0, at) + plain.slice(end);
  }
  let value = null;
  for (const [, selectors, body] of plain.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    if (!selectorList(selectors).includes(selector)) continue;
    const found = [...body.matchAll(new RegExp(`(?:^|;)\\s*${property}\\s*:\\s*([^;]+)`, 'g'))].pop();
    if (found) value = found[1].trim();
  }
  return value;
}

test('Typewriter lettering and fresh ink are in use, not just defined', () => {
  const css = readStyles();
  for (const selector of ['.msg-row.assistant .bubble', '.msg-row.assistant .bubble p', '.msg-row.assistant .bubble li', '.msg-row.user .bubble', '#msg', '#composer-card textarea', '.m01-ek-label']) {
    assert.equal(lastValue(css, selector, 'text-shadow'), 'var(--ink-emboss-body)', `${selector} lost its raised letters`);
  }
  for (const selector of ['.msg-row.assistant .bubble h1', '.msg-row.assistant .bubble h2', '.brand-name', '.empty-heading', '.page-intro h2']) {
    assert.equal(lastValue(css, selector, 'text-shadow'), 'var(--ink-emboss-display)', `${selector} lost its raised letters`);
  }
  assert.equal(lastValue(css, '.msg-row .bubble code', 'text-shadow'), 'none', 'code must stay crisp');
  assert.equal(lastValue(css, '.ink-wake', 'background-clip'), 'text', 'new letters must be typed in colour');
  assert.match(lastValue(css, '.ink-wake.cooling', 'animation') || '', /inkPhosphorCool/, 'new letters must cool down');
  for (const [selector, property] of [['.ink-wake', 'background'], ['.ink-cursor', 'background'], ['.ink-cursor', 'box-shadow']]) {
    // The text of .ink-wake is transparent, so one undefined colour would make the newest letters invisible.
    assert.doesNotMatch(lastValue(css, selector, property) || '', /var\(--(?!text\)|accent\)|ink-tip\))[\w-]+\)/, `${selector} ${property} needs a fallback for colours a theme may leave out`);
  }
  for (const theme of ['instrument', 'daylight', 'rose', 'sage', 'classic-light']) {
    const selector = `body[data-theme="${theme}"]`;
    assert.equal(lastValue(css, selector, '--ink-tip'), 'var(--accent)', `white ink would vanish in ${theme}`);
    assert.match(lastValue(css, selector, '--ink-emboss-body') || '', /rgba\(255, 255, 255, 0\.84\)/, `${theme} needs the light-paper lettering`);
  }
  assert.equal(lastValue(read('widget/widget.css'), '.msg-body', 'text-shadow'), 'var(--w-ink-emboss)', 'widget lost its raised letters');
  const phone = fs.readFileSync(path.join(REPO, 'crates/modesty-gateways/assets/pwa/styles.css'), 'utf8');
  assert.equal(lastValue(phone, '.msg.assistant .body', 'text-shadow'), 'var(--ink-emboss-body)', 'phone page lost its raised letters');
});

// A page with just <html> and <body>: enough for Theme Studio to put a theme on and take it off again.
function themeStudioPage(look) {
  const element = () => {
    const vars = new Map();
    const dataset = { theme: look };
    const key = (name) => name.replace(/^data-/, '').replace(/-(\w)/g, (_, letter) => letter.toUpperCase());
    return {
      vars,
      dataset,
      style: { setProperty: (name, value) => vars.set(name, value), removeProperty: (name) => vars.delete(name) },
      setAttribute: (name, value) => { dataset[key(name)] = value; },
      removeAttribute: (name) => { delete dataset[key(name)]; },
      hasAttribute: (name) => key(name) in dataset,
    };
  };
  const html = element();
  const body = element();
  const events = [];
  const page = vm.createContext({
    document: { readyState: 'loading', documentElement: html, body, addEventListener() {}, getElementById: () => null },
    localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    studioEmit: (name) => events.push(name),
    VALID_THEMES: ['rack', 'nocturne', 'daylight', 'sage'],
    applyReadingPrefs() {},
    $$: () => [],
  });
  page.window = page;
  vm.runInContext(read('renderer/modules/theme-studio.js'), page, { filename: 'theme-studio.js' });
  const appSrc = read('renderer/app.js');
  const start = appSrc.indexOf('const THEME_TYPE_SCALE');
  const end = appSrc.indexOf('\nfunction applyReadingPrefs(', start);
  assert.ok(start > 0 && end > start, 'applyTheme must exist in app.js');
  vm.runInContext(appSrc.slice(start, end) + '\nthis.applyTheme = applyTheme;', page);
  const preset = (name) => ({ ...JSON.parse(JSON.stringify(page.ThemeStudio.PHONE_PRESETS[name])), id: `custom-${name}`, background: { type: 'solid' } });
  return { html, body, events, preset, studio: page.ThemeStudio, applyTheme: page.applyTheme };
}

test('A custom theme wins over the built-in look underneath and leaves nothing behind', () => {
  const { html, body, events, preset, studio } = themeStudioPage('nocturne');
  const theme = preset('instrument');
  theme.colors.accent = '#FFB0320E';
  studio.applyCustomTheme(theme, false);
  // body[data-theme] sets the look's colours on <body>, so the theme's colours have to be there too.
  for (const [where, el] of [['<body>', body], ['<html>', html]]) {
    assert.equal(el.vars.get('--accent'), 'rgb(176, 50, 14)', `${where} must carry the theme's own accent`);
    assert.equal(el.vars.get('--user-bubble'), 'rgb(46, 45, 42)', `${where} must carry the theme's own bubble`);
  }
  assert.equal(body.dataset.ownBubble, 'dark', 'a dark own bubble needs the dark-paper lettering');
  assert.notEqual(body.vars.get('--bg-active'), body.vars.get('--user-bubble'), 'dark text on selected items would vanish on a dark own-bubble colour');

  studio.clearCustomTheme(false);
  assert.deepEqual([...html.vars.keys(), ...body.vars.keys()], [], 'taking the theme off must remove every colour it set');
  assert.deepEqual({ ...body.dataset }, { theme: 'nocturne' }, 'the chosen built-in look must come back');
  assert.deepEqual(events, ['theme:changed', 'theme:changed'], 'panels that mirror the colours must hear about both');
});

test('The saved built-in look does not displace a custom theme that is already on', () => {
  // In the real app the settings arrive a moment after the page, so applyTheme runs after Theme Studio.
  const { html, body, preset, studio, applyTheme } = themeStudioPage('rack');
  studio.applyCustomTheme(preset('instrument'), false);
  applyTheme('nocturne');
  assert.equal(body.dataset.theme, 'daylight', 'a light custom theme needs a light look underneath');
  assert.equal(html.dataset.theme, 'nocturne', 'the saved look must be remembered');
  studio.clearCustomTheme(false);
  assert.equal(body.dataset.theme, 'nocturne');
  applyTheme('sage');
  assert.equal(body.dataset.theme, 'sage', 'without a custom theme the picked look applies at once');
});

test('A theme that leaves colours out takes them from the preset it is based on', () => {
  const { body, preset, studio } = themeStudioPage('nocturne');
  const theme = preset('instrument');
  delete theme.colors.scrim;
  delete theme.colors.bubbleMineText;
  studio.applyCustomTheme(theme, false);
  assert.equal(body.vars.get('--backdrop-scrim'), 'rgba(0, 0, 0, 0.502)', 'the backdrop behind dialogs must stay see-through');
  assert.equal(body.vars.get('--user-bubble-text'), 'rgb(244, 243, 238)');
});

test('Native ticks, sliders and progress bars use the accent of the look', () => {
  const depth = read('renderer/styles/depth.css');
  assert.match(depth, /html body\[data-theme\] :is\(input\[type="checkbox"\], input\[type="radio"\], input\[type="range"\], progress\) \{ accent-color: var\(--accent\); \}/);
});

test('Buttons and fields take the main typeface of the look at zero priority', () => {
  const depth = read('renderer/styles/depth.css');
  assert.match(depth, /^:where\(button, input, select, textarea, optgroup\) \{ font-family: var\(--font-sans\); \}/m);
});

test('A panel request that fails with an empty JSON body shows the status, not "{}"', async () => {
  const page = vm.createContext({ window: {}, document: { addEventListener() {} }, setTimeout, clearTimeout, console });
  vm.runInContext(read('renderer/modules/panel-shell.js'), page, { filename: 'panel-shell.js' });
  const shown = [];
  const reply = (status, body) => async () => ({ ok: status < 400, status, text: async () => body });
  const call = (status, body) => page.window.PanelShell.createApiJson({ apiFetch: reply(status, body), showError: (m) => shown.push(m) })('/api/x').catch(() => {});
  await call(404, '{}');
  await call(500, '{"error":"disk full"}');
  await call(502, 'Bad gateway');
  await call(503, '');
  assert.deepEqual(shown, ['The gateway refused this request (HTTP 404).', 'disk full', 'Bad gateway', 'The gateway refused this request (HTTP 503).']);
});

test('Muted text, the Instrument amber and Settings group labels stay readable on paper', () => {
  const tokens = read('renderer/styles/tokens.css');
  const depth = read('renderer/styles/depth.css');
  const block = (name) => tokens.slice(tokens.indexOf(`body[data-theme="${name}"]`));
  assert.match(block('nocturne-paper').slice(0, 2400), /--text-muted: #625b50;/, 'Paper muted text reaches 4.5:1 on raised surfaces');
  assert.match(block('instrument').slice(0, 2400), /--amber: #96500a;/, 'Instrument amber text reaches 4.5:1');
  assert.doesNotMatch(tokens, /--text-dim: rgba\(236, 232, 224, 0\.56\)/, 'dark dim text is not below 0.6');
  assert.match(depth, /\[data-theme="classic-light"\]\) \.subnav-group \{ opacity: 1; \}/);
});

test('Depth lighting loads last, covers every light look and keeps scrolling shadows small', () => {
  const entry = read('renderer/styles.css');
  const imports = [...entry.matchAll(/@import\s+"([^"]+)"/g)].map((found) => found[1]);
  assert.equal(imports.at(-1), 'styles/depth.css', 'depth.css must be the last import, so it only adds light and shadow');
  const css = read('renderer/styles/depth.css').replace(/\/\*[\s\S]*?\*\//g, '');
  const lightLooks = [...read('renderer/styles/tokens.css').matchAll(/body\[data-theme="([^"]+)"\][^{]*\{\s*color-scheme:\s*light/g)].map((found) => found[1]);
  assert.ok(lightLooks.length >= 4, 'expected the light looks in tokens.css');
  for (const look of lightLooks) {
    assert.match(css, new RegExp(`body\\[data-theme="${look}"\\]`), `${look} needs the light depth values, or its shadows turn black`);
  }
  assert.match(css, /prefers-reduced-motion/, 'depth.css must respect prefers-reduced-motion');
  assert.doesNotMatch(css, /backdrop-filter/, 'depth.css must not blur what is behind a surface: it is slow in the WebView');
  assert.doesNotMatch(css, /infinite/, 'depth.css must not add animations that never stop');
});

test('Custom themes cover every colour of the built-in looks they lie on', () => {
  const css = readStyles().replace(/\/\*[\s\S]*?\*\//g, '');
  const used = new Set([...css.matchAll(/var\((--[\w-]+)/g)].map((found) => found[1]));
  const derived = new Set([...css.matchAll(/(?:^|\})\s*body\[data-custom-theme\]\s*\{([^}]*)\}/g)].flatMap(([, rule]) => [...rule.matchAll(/(--[\w-]+)\s*:/g)].map((found) => found[1])));
  // Shadows, highlights and textures are black, white or built from the colours above in every look.
  // --accent-ink only stands in when --accent-fg is missing, and --led-cyan belongs to the Nocturne reader button.
  const shared = /^--(shadow|depth-[\w-]+|m01-composer-shadow|m01-grain|ink-emboss-(body|display|live)|ink-tip|ink-face|hw-well-(top|bot|inset)|accent-ink|led-cyan)$/;
  for (const [look, base] of [['daylight', 'light'], ['nocturne', 'dark']]) {
    const { body, preset, studio } = themeStudioPage('rack');
    studio.applyCustomTheme(preset(base), false);
    assert.equal(body.dataset.theme, look);
    const missing = new Set();
    for (const [, selectors, rule] of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
      if (!selectorList(selectors).includes(`body[data-theme="${look}"]`)) continue;
      for (const [, name] of rule.matchAll(/(--[\w-]+)\s*:/g)) {
        if (used.has(name) && !shared.test(name) && !body.vars.has(name) && !derived.has(name)) missing.add(name);
      }
    }
    assert.deepEqual([...missing], [], `${look} would show through a custom theme here`);
  }
});

test('Widget widget.css WCAG 2.1 AA contrast, WOFF2 fonts, focus-visible, reduced-motion, and emboss', () => {
  const css = read('widget/widget.css');
  assert.match(css, /ChakraPetch-Regular\.woff2/, 'widget.css must load WOFF2 fonts');
  assert.match(css, /:focus-visible/, 'widget.css must define :focus-visible');
  assert.match(css, /prefers-reduced-motion/, 'widget.css must respect prefers-reduced-motion');
  assert.match(css, /--w-ink-emboss/, 'widget.css must define embossed typewriter tokens');
});

test('Embedded PWA assets exist, pass JS syntax & WCAG tokens', () => {
  const pwaDir = path.join(REPO, 'crates/modesty-gateways/assets/pwa');
  const template = fs.readFileSync(path.join(pwaDir, 'template.html'), 'utf8');
  const css = fs.readFileSync(path.join(pwaDir, 'styles.css'), 'utf8');
  const core = fs.readFileSync(path.join(pwaDir, 'core.js'), 'utf8');
  assert.match(template, /\/\*__PWA_STYLES__\*\//, 'PWA template must include styles placeholder');
  assert.match(template, /\/\*__PWA_SCRIPTS__\*\//, 'PWA template must include scripts placeholder');
  assert.match(css, /--ink-emboss-body/, 'PWA must include embossed typewriter typography');
  assert.match(core, /Content-Security-Policy/, 'PWA srcdoc previews must inject CSP');
  for (const mod of ['core.js', 'sdoc.js', 'sheets.js', 'voice-sight.js', 'chat.js']) {
    const src = fs.readFileSync(path.join(pwaDir, mod), 'utf8');
    assert.ok(src.trim().length > 0, `PWA module ${mod} must be non-empty`);
  }
});

test('Renderer inlineMd and widget renderSimpleMarkdown preserve sentinels and restore inline code', () => {
  const utilsSrc = read('renderer/modules/utils.js');
  const uCtx = { window: {}, document: { querySelector: () => null, querySelectorAll: () => [] } };
  vm.runInNewContext(utilsSrc, uCtx);
  const escHtml = uCtx.window.ModestyUtils.escHtml;

  const appSrc = read('renderer/app.js');
  const start = appSrc.indexOf('const INLINE_HTML_TAGS = new Set');
  const end = appSrc.indexOf('\n/* ── Global Event Delegation', start);
  assert.ok(start > 0 && end > start, 'Could not locate inlineMd block in app.js');

  const ctx = {
    escHtml,
    escAttr: escHtml,
    unescapeBasicEntities: (s) =>
      String(s || '')
        .replace(/&quot;/g, '"')
        .replace(/&#39;/g, "'")
        .replace(/&amp;/g, '&'),
    resolveAssetSrc: (s) => String(s || ''),
  };
  vm.runInNewContext(appSrc.slice(start, end) + '\nthis.inlineMd = inlineMd;', ctx);

  const rendered = ctx.inlineMd(
    'Job (`daily-theme`, id `e648077ee4d6`) writes `daily-<date>.yaml` with <span class="badge">ok</span>'
  );
  assert.doesNotMatch(rendered, /CODE\d+/, 'inlineMd must never leak CODE0/CODE1 placeholders');
  assert.match(rendered, /<code>daily-theme<\/code>/);
  assert.match(rendered, /<code>e648077ee4d6<\/code>/);
  assert.match(rendered, /<code>daily-&lt;date&gt;\.yaml<\/code>/);
  assert.match(rendered, /<span class="badge">ok<\/span>/);

  const spoofed = ctx.inlineMd('hello \u0000CODE0\u0000 \u0001HTML0\u0001 `real` <b>bold</b>');
  assert.match(spoofed, /<code>real<\/code>/);
  assert.match(spoofed, /<b>bold<\/b>/);
  assert.ok(!spoofed.includes('\u0000') && !spoofed.includes('\u0001'), 'Control sentinels must not remain in output');

  const widgetSrc = read('widget/widget.js');
  const wStart = widgetSrc.indexOf('  function formatInline(raw)');
  const wEnd = widgetSrc.indexOf('\n  function parseSseDataPayload', wStart);
  assert.ok(wStart > 0 && wEnd > wStart, 'Could not locate widget markdown helpers');
  const wCtx = { escHtml };
  vm.runInNewContext(widgetSrc.slice(wStart, wEnd) + '\nthis.renderSimpleMarkdown = renderSimpleMarkdown;', wCtx);

  const wHtml = wCtx.renderSimpleMarkdown('Before `inline_ok`\n```js\nconst x = 1;\n```\nAfter `also_ok`');
  assert.doesNotMatch(wHtml, /CODE_\d+|BLOCK_\d+/, 'widget markdown must never leak CODE_ or BLOCK_ placeholders');
  assert.match(wHtml, /<code>inline_ok<\/code>/);
  assert.match(wHtml, /<pre><code>const x = 1;<\/code><\/pre>/);
  assert.match(wHtml, /<code>also_ok<\/code>/);
  assert.doesNotMatch(wHtml, /<p>[^<]*<pre>/, 'fenced block must not nest <pre> inside <p>');
});

test('splitStableMarkdownBlocks never loses or duplicates list items across partial streaming tokens', () => {
  const appSrc = read('renderer/app.js');
  const sIdx = appSrc.indexOf('function splitStableMarkdownBlocks(raw)');
  const eIdx = appSrc.indexOf('\n/* ── Sandboxed HTML/SVG Preview', sIdx);
  assert.ok(sIdx > 0 && eIdx > sIdx, 'Could not locate splitStableMarkdownBlocks');
  const ctx = {};
  vm.runInNewContext(appSrc.slice(sIdx, eIdx) + '\nthis.splitStableMarkdownBlocks = splitStableMarkdownBlocks;', ctx);

  const step1 = ctx.splitStableMarkdownBlocks('Hello\n\n-');
  const step2 = ctx.splitStableMarkdownBlocks('Hello\n\n- item');
  const step3 = ctx.splitStableMarkdownBlocks('Hello\n\n- item\n\nNext');
  assert.deepEqual([...step1.stable], [], 'Partial list marker "-" must not prematurely commit preceding paragraph');
  assert.deepEqual([...step2.stable], []);
  assert.deepEqual([...step3.stable], ['Hello\n\n- item']);
  assert.equal(step3.tail, 'Next');
});

test('Session origin (MOD-41): safe header/body propagation and muted panel sub-label', () => {
  const app = read('renderer/app.js');
  const sc = read('renderer/modules/split-chat.js');
  const widget = read('widget/widget.js');
  const css = readStyles();

  assert.match(app, /isAsciiHeaderValue\(CLIENT_ORIGIN\)[\s\S]{0,80}X-Modesty-Client/, 'app.js must guard X-Modesty-Client to printable ASCII');
  assert.match(app, /JSON\.stringify\(\{\s*origin:\s*CLIENT_ORIGIN\s*\}\)/, 'app.js must send UTF-8 origin in POST /api/sessions body');
  assert.match(app, /if\s*\(\s*!streamSessionId\s*&&\s*CLIENT_ORIGIN\s*\)/, 'app.js must include origin on auto-created /api/chat sessions');
  assert.match(app, /s\.origin\s*\|\|\s*''/, 'refreshSessions signature must include s.origin');
  assert.match(app, /originSpan\.className\s*=\s*'session-origin'/, 'refreshSessions must render .session-origin when origin is set');
  assert.match(app, /originSpan\.textContent\s*=\s*origin/, 'refreshSessions must assign origin via textContent (no innerHTML)');
  assert.match(sc, /JSON\.stringify\(\{\s*origin:\s*clientOrigin\s*\}\)/, 'split-chat must send origin when creating pane session');
  assert.match(widget, /X-Modesty-Client/, 'widget.js must attach X-Modesty-Client when ASCII-safe');
  assert.match(widget, /JSON\.stringify\(\{\s*origin:\s*clientOrigin\s*\}\)/, 'widget.js must send origin in POST /api/sessions body');

  assert.match(css, /\.session-origin\s*\{[\s\S]*?color:\s*var\(--text-dim\)/, '.session-origin must use WCAG-checked --text-dim token');
  assert.match(css, /\.session-origin\s*\{[\s\S]*?font-weight:\s*400/, '.session-origin must stay unbolded on active session items');
});

test('Spiral idle spinner removed from empty state and topbar', () => {
  const html = read('renderer/index.html');
  assert.ok(!html.includes('spiral-topbar-orb'), 'topbar spiral orb must stay removed');
  assert.ok(!html.includes('spiral-empty-vessel'), 'empty-state spiral vessel must stay removed');
  assert.ok(!html.includes('spiral-idle-icon.js'), 'spiral idle icon module must stay unmounted');
  assert.ok(!fs.existsSync(path.join(DESKTOP, 'renderer/modules/spiral-idle-icon.js')), 'spiral idle icon module file must stay deleted');
});


test('Glass chat tints the pane without fading its text or composer', () => {
  const css = readStyles();
  // MOD-553: glass rules are unconditional (Linux WebKitGTK never matched the
  // old media wrapper); a reduced-transparency fallback must still exist.
  const start = css.indexOf('body.glass-window:is([data-active-view="chat"], [data-active-view="appearance"])');
  assert.ok(start >= 0, 'unconditional glass-window rules present');
  const fallback = css.indexOf('@media (prefers-reduced-transparency: reduce)', start);
  assert.ok(fallback > start, 'reduced-transparency fallback present');
  const glass = css.slice(start, fallback);
  assert.match(glass, /body\.glass-window\[data-active-view="chat"\] #chat-pane,\s*body\.glass-window\[data-active-view="appearance"\] #view-appearance\s*\{[^}]*var\(--glass-tint\)/);
  assert.match(glass, /#chat-pane > \.composer-dock \{\s*background: transparent/);
  assert.doesNotMatch(glass, /(?:^|\s)(?:opacity|filter)\s*:|[.#]composer-card|\.bubble/m);
});


test('Every selectable theme has a translucent chat tint', () => {
  const themes = [...read('renderer/index.html').matchAll(/class="theme-dot" data-pick-theme="([^"]+)"/g)].map(m => m[1]);
  assert.ok(themes.length > 0);
  const css = readStyles();
  for (const theme of themes) {
    const rule = css.split('body.glass-window[data-theme="' + theme + '"] {')[1]?.split('}')[0];
    assert.ok(rule && rule.includes('--glass-tint:'), theme);
    // MOD-553: tint alpha is user-tunable via --glass-alpha (postfx Glass
    // Opacity slider, default 0.78) or a literal percent in (0, 100).
    const literal = Number(rule.match(/--glass-tint: rgb\([^/]+\/ (\d+)%\)/)?.[1]);
    const tunable = rule.includes('var(--glass-alpha');
    assert.ok(tunable || (literal > 0 && literal < 100), theme);
  }
});

test('Turn liveness bar and output mode UI pass M-01 structure and WCAG AA contrast on --bg-input', () => {
  const html = read('renderer/index.html');
  const css = readStyles();
  const noComments = css.replace(/\/\*[\s\S]*?\*\//g, '');

  const livenessIdx = html.indexOf('<script src="modules/turn-liveness.js"></script>');
  const outputModeIdx = html.indexOf('<script src="modules/output-mode.js"></script>');
  const appIdx = html.indexOf('<script src="app.js"></script>');
  assert.ok(livenessIdx > 0 && outputModeIdx > 0 && appIdx > 0, 'turn-liveness.js, output-mode.js, and app.js must be loaded');
  assert.ok(livenessIdx < appIdx && outputModeIdx < appIdx, 'turn-liveness.js and output-mode.js must load before app.js');
  const strip = read('renderer/modules/side-strip.js');
  assert.match(strip, /id="m01-output-mode-seg"/, 'The Tools list must include #m01-output-mode-seg');
  assert.match(strip, /id="m01-plain-reply-style"/, 'The Tools list must include #m01-plain-reply-style');
  assert.doesNotMatch(html, /id="composer-output-mode-seg"/, 'Composer must not include #composer-output-mode-seg');
  assert.doesNotMatch(html, /id="topbar-output-mode-pill"/, 'Topbar must not add an extra output mode pill outside Settings');
  assert.match(html, /id="set-output-mode"/, 'Settings Appearance must include #set-output-mode');
  assert.match(html, /id="set-plain-reply-style"/, 'Settings Appearance must include #set-plain-reply-style');

  assert.match(css, /#condition-pill:not\(\[data-live="1"\]\)/, 'Resting #condition-pill must hide only when not live');
  assert.match(css, /\.composer-left > :not\(#attach-btn\)/, '.composer-left must stay minimal without output mode controls');
  assert.match(css, /\.m01-output-seg \.m01-ef-btn\s*\{[\s\S]*?border-radius:\s*5px/, '.m01-output-seg keys must use M-01 5px radius');
  assert.match(css, /\.turn-live-bar\s*\{[\s\S]*?border-radius:\s*5px[\s\S]*?background:\s*var\(--bg-input\)/, '.turn-live-bar must use M-01 5px radius and --bg-input');
  assert.match(css, /\.turn-live-led\s*\{[\s\S]*?width:\s*3px/, '.turn-live-led must use 3px vertical left tick');
  assert.match(css, /body\[data-output-mode="plain"\] \.reasoning-panel:not\(\.user-opened\)\s*\{\s*display:\s*none;/, 'Plain mode must hide reasoning panel unless user-opened');

  const themes = new Map();
  const blockRe = /(?::root|body\[data-theme="([^"]+)"\]|html\[data-theme="([^"]+)"\]|\[data-theme="([^"]+)"\])\s*\{([^}]+)\}/g;
  let m;
  while ((m = blockRe.exec(noComments))) {
    const tname = m[1] || m[2] || m[3] || ':root';
    if (!themes.has(tname)) themes.set(tname, {});
    const vars = themes.get(tname);
    for (const vm of m[4].matchAll(/(--[A-Za-z0-9_-]+)\s*:\s*([^;]+);/g)) {
      vars[vm[1]] = vm[2].trim();
    }
  }
  const root = themes.get(':root') || {};
  let checkedThemes = 0;
  for (const [tname, tvars] of themes.entries()) {
    if (tname === ':root') continue;
    const merged = { ...root, ...tvars };
    const bgInput = merged['--bg-input'] ? parseColor(merged['--bg-input']) : null;
    if (!bgInput) continue;
    checkedThemes++;
    const bgRgb = bgInput.slice(0, 3);
    for (const key of ['--text', '--text-dim']) {
      const c = merged[key] ? parseColor(merged[key]) : null;
      assert.ok(c, `Theme ${tname} must define ${key}`);
      const fg = c[3] < 1 ? alphaBlend(c, bgRgb) : c.slice(0, 3);
      const cr = contrastRatio(fg, bgRgb);
      assert.ok(cr >= 4.5, `Theme ${tname} ${key} on --bg-input (.turn-live-bar) failed WCAG AA: ${cr.toFixed(2)}:1 (< 4.5)`);
    }
  }
  assert.ok(checkedThemes >= 9, `Expected >= 9 desktop themes checked for --bg-input contrast, got ${checkedThemes}`);
});

test('Resting "Ready" status never lights the tool-activity edge glow', () => {
  const src = read('renderer/modules/postfx.js');
  const body = src.slice(src.indexOf('function anySessionRunning'), src.indexOf('function syncHarnessState'));
  const stateFor = (text) => new Function('document', `${body}; return detectHarnessState();`)({
    getElementById: (id) => (id === 'condition-pill' ? { dataset: {}, textContent: text } : null),
    querySelector: () => null,
  });
  assert.equal(stateFor('Ready'), 'idle');
  assert.equal(stateFor('Reading file'), 'tools');
  assert.equal(stateFor('Running shell'), 'tools');
  assert.equal(stateFor('Thinking'), 'streaming');
  assert.equal(stateFor('Waiting for approval'), 'approval');
});

test('Output mode keys are fully styled and show the selected mode', () => {
  const css = readStyles();
  const base = css.match(/\.m01-output-seg \.m01-ef-btn\s*\{([^}]+)\}/)[1];
  for (const prop of ['background', 'border', 'color', 'font-family']) assert.match(base, new RegExp(`(^|\\s)${prop}:`));
  assert.match(css, /\.m01-output-seg \.m01-ef-btn\.is-active\s*\{[^}]*border-color/);
});

test('SetupWizard preserves keyboard focus on pack card selection and contains zero em dashes', async () => {
  const src = read('renderer/modules/setup-wizard.js');
  assert.doesNotMatch(src, /\u2014/, 'setup-wizard.js must contain zero em dashes');
  assert.match(src, /ModalManager/, 'setup-wizard.js must integrate with ModalManager');
  assert.match(src, /aria-modal/, 'setup-wizard.js must set aria-modal');

  const elements = new Map();
  let focusedPack = null;

  function makeButton(packId) {
    const handlers = {};
    const btn = {
      dataset: { setupPack: packId },
      closest(sel) { return sel === '[data-setup-pack]' ? btn : null; },
      addEventListener(ev, fn) { handlers[ev] = fn; },
      click() { handlers.click?.({ target: btn }); },
      focus() { focusedPack = packId; ctx.document.activeElement = btn; },
    };
    return btn;
  }

  let bodyButtons = [];
  const bodyEl = {
    _html: '',
    contains(node) { return bodyButtons.includes(node); },
    set innerHTML(val) {
      this._html = val;
      const matches = [...val.matchAll(/data-setup-pack="([^"]+)"/g)].map((m) => m[1]);
      bodyButtons = matches.map(makeButton);
    },
    get innerHTML() { return this._html; },
    querySelectorAll(sel) {
      if (sel === '[data-setup-pack]') return bodyButtons;
      return [];
    },
  };
  const footEl = { innerHTML: '' };
  const subEl = { textContent: '' };
  const backdropEl = {
    id: 'setup-wizard-backdrop',
    classList: {
      classes: new Set(['nocturne-modal-backdrop', 'hidden']),
      add(c) { this.classes.add(c); },
      remove(c) { this.classes.delete(c); },
      contains(c) { return this.classes.has(c); },
    },
    setAttribute() {},
    addEventListener() {},
  };
  elements.set('setup-wizard-backdrop', backdropEl);
  elements.set('setup-wizard-body', bodyEl);
  elements.set('setup-wizard-foot', footEl);
  elements.set('setup-wizard-sub', subEl);

  const ctx = {
    window: {
      StudioModules: {
        ModalManager: { open() {}, close() {} },
      },
      ModestyUtils: {
        escHtml: (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])),
      },
    },
    document: {
      activeElement: null,
      body: { appendChild() {} },
      getElementById(id) { return elements.get(id) || null; },
      createElement() { return backdropEl; },
    },
    localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    URL: { revokeObjectURL() {}, createObjectURL: () => '' },
    setTimeout,
    clearTimeout,
  };
  ctx.window.window = ctx.window;
  vm.runInNewContext(src, ctx);

  await ctx.window.StudioModules.SetupWizard.init({
    apiFetch: async (path) => {
      if (path === '/api/setup/status') {
        return { ok: true, json: async () => ({ first_run_needed: false }) };
      }
      if (path.startsWith('/api/setup/recommendations')) {
        return {
          ok: true,
          json: async () => ({
            dataset_version: '2026.12.21.1',
            hardware: { gpus: [], ram: { total_mib: 32768 }, cpu: { model: 'CPU', logical_cores: 8 }, disk: { free_bytes: 100e9 } },
            packs: [
              {
                compatible: true,
                recommended: true,
                fit_reason: 'Fits',
                tradeoffs: { speed: 'Fast', quality: 'High', size_gib: 17, note: 'Note 1' },
                pack: { pack_id: 'pack-a', display_name: 'Pack A' },
              },
              {
                compatible: true,
                recommended: false,
                fit_reason: 'Fits',
                tradeoffs: { speed: 'Very Fast', quality: 'High', size_gib: 16, note: 'Note 2' },
                pack: { pack_id: 'pack-b', display_name: 'Pack B' },
              },
            ],
          }),
        };
      }
      return { ok: false, status: 404 };
    },
  });

  await ctx.window.StudioModules.SetupWizard.open({ step: 'select' });
  assert.equal(bodyButtons.length, 2);
  // Simulate keyboard focus on Pack B, then activating click
  ctx.document.activeElement = bodyButtons[1];
  bodyButtons[1].click();

  assert.equal(focusedPack, 'pack-b', 'Focus must be restored onto newly rendered Pack B button');
  assert.equal(ctx.document.activeElement.dataset.setupPack, 'pack-b');
});

test('Incremental streaming markdown blocks and code highlighting match full pass', () => {
  const utilsSrc = read('renderer/modules/utils.js');
  const mdBlocksSrc = read('renderer/modules/markdown-blocks.js');
  const appSrc = read('renderer/app.js');

  const ctx = {
    window: {},
    document: { querySelector: () => null, querySelectorAll: () => [], documentElement: {} },
    frameSeq: 0,
    API: 'http://127.0.0.1:8790',
    HOME_DIR: '/home/tester',
  };
  vm.runInNewContext(utilsSrc, ctx);
  ctx.escHtml = ctx.window.ModestyUtils.escHtml;
  ctx.escAttr = ctx.escHtml;
  ctx.unescapeBasicEntities = (s) =>
    String(s || '').replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&amp;/g, '&');
  ctx.resolveAssetSrc = (s) => String(s || '');

  const sSplit = appSrc.indexOf('function splitStableMarkdownBlocks(raw)');
  const eSplit = appSrc.indexOf('\n/* ── Sandboxed HTML/SVG Preview', sSplit);
  vm.runInNewContext(appSrc.slice(sSplit, eSplit), ctx);

  const sInline = appSrc.indexOf('const INLINE_HTML_TAGS = new Set');
  const eInline = appSrc.indexOf('\n/* ── Global Event Delegation', sInline);
  vm.runInNewContext(appSrc.slice(sInline, eInline), ctx);
  vm.runInNewContext(mdBlocksSrc, ctx);

  const sampleDoc = [
    '# Heading',
    '',
    'Intro paragraph with `code`.',
    '',
    '- item 1',
    '- item 2',
    '',
    '```rust',
    'pub fn demo(x: usize) -> usize { // comment',
    '    let msg = "hello world";',
    '    if x > 0 { x + 1 } else { 0 }',
    '}',
    '```',
    '',
    'Closing paragraph.',
  ].join('\n');

  let committed = [];
  let frozenCount = 0;
  let frozenOffset = 0;
  for (let len = 1; len <= sampleDoc.length; len += 3) {
    const slice = sampleDoc.slice(0, len);
    const scanSlice = frozenOffset > 0 ? slice.slice(frozenOffset) : slice;
    const { stable, blockNextStarts, tail } = ctx.splitStableMarkdownBlocksWithOffsets(scanSlice);
    const totalStable = frozenCount + stable.length;
    let d = frozenCount;
    while (d < committed.length && d < totalStable && committed[d] === stable[d - frozenCount]) d++;
    committed.length = d;
    for (let i = d; i < totalStable; i++) {
      committed.push(stable[i - frozenCount]);
    }
    if (stable.length >= 2) {
      const newlyFrozen = stable.length - 1;
      frozenOffset += blockNextStarts[newlyFrozen - 1];
      frozenCount += newlyFrozen;
    }
    const ref = ctx.splitStableMarkdownBlocks(slice);
    assert.deepEqual(committed, [...ref.stable], `stable mismatch at len=${len}`);
    assert.equal(tail, ref.tail, `tail mismatch at len=${len}`);
  }

  const bigCode = Array.from({ length: 40 }, (_, i) => `const line_${i} = "val_${i}"; // num ${i}`).join('\n');
  let streamedHtml = '';
  for (let cut = 50; cut <= bigCode.length; cut += 77) {
    streamedHtml = ctx.highlightCodeStreaming(bigCode.slice(0, cut), 'js');
    assert.equal(streamedHtml, ctx.highlightCode(bigCode.slice(0, cut), 'js'), `highlight mismatch at cut=${cut}`);
  }
  assert.equal(ctx.highlightCodeStreaming(bigCode, 'js'), ctx.highlightCode(bigCode, 'js'));
  const blockCommentCode = '/* multi\nline */\nconst a = 1;\n'.repeat(15);
  assert.equal(ctx.highlightCodeStreaming(blockCommentCode, 'js'), ctx.highlightCode(blockCommentCode, 'js'));
});

test('Streaming does not rewrite unchanged status text or animate a full-window layer', () => {
  const appJs = read('renderer/app.js');
  const pick = (name) => {
    const start = appJs.indexOf(`function ${name}(`);
    assert.ok(start >= 0, `${name} must exist`);
    return appJs.slice(start, appJs.indexOf('\n}\n', start) + 2);
  };
  const { setTextIfChanged, setDataIfChanged } = new Function(
    `${pick('setTextIfChanged')}${pick('setDataIfChanged')}return { setTextIfChanged, setDataIfChanged };`
  )();
  let writes = 0;
  let text = 'Writing';
  const el = {
    get textContent() { return text; },
    set textContent(v) { writes += 1; text = v; },
    dataset: new Proxy({ phase: 'writing' }, { set(t, k, v) { writes += 1; t[k] = v; return true; } }),
  };
  setTextIfChanged(el, 'Writing');
  setDataIfChanged(el, 'phase', 'writing');
  assert.equal(writes, 0, 'the same value must not touch the DOM');
  setTextIfChanged(el, 'Ready');
  setDataIfChanged(el, 'phase', 'ready');
  assert.equal(writes, 2);
  assert.equal(el.textContent, 'Ready');
  assert.equal(el.dataset.phase, 'ready');
  setTextIfChanged(null, 'x');
  setDataIfChanged(null, 'phase', 'x');

  // Both run on every streamed token.
  for (const name of ['renderTurnLiveBar', 'updateSysState']) {
    assert.doesNotMatch(pick(name), /\.textContent = |\.dataset\.\w+ = /, `${name} must write through the IfChanged helpers`);
  }

  const css = read('renderer/styles/overlays.css');
  const glow = css.match(/\.pp-state-glow \{[^}]*\}/g) || [];
  assert.ok(glow.every((rule) => !/animation:\s*m01StateBreath|will-change|box-shadow/.test(rule)), 'the state glow must stay in the thin edge strips');
  assert.match(css, /\.pp-glow-edge \{[^}]*animation: m01StateBreath/);
});

test('A new split pane shows one wordmark, matched to the theme', () => {
  const css = read('renderer/styles/overlays.css');
  const pane = read('renderer/modules/split-chat.js');
  assert.match(pane, /class="empty-wordmark wm-dark-bg" src="assets\/wordmark-light-on-transparent\.png"/);
  assert.match(pane, /class="empty-wordmark wm-light-bg" src="assets\/wordmark-dark-on-transparent\.png"/);
  assert.match(css, /^\.empty-wordmark\.wm-light-bg \{ display: none; \}$/m, 'dark themes hide the light-surface art');
  const hidden = css.match(/^:is\(([^)]*)\) \.empty-wordmark\.wm-dark-bg \{ display: none; \}$/m);
  const shown = css.match(/^:is\(([^)]*)\) \.empty-wordmark\.wm-light-bg \{ display: block; \}$/m);
  assert.ok(hidden && shown, 'light themes swap the art');
  assert.equal(hidden[1], shown[1], 'both rules must cover the same themes');
  for (const theme of ['daylight', 'nocturne-paper', 'instrument']) {
    assert.ok(shown[1].includes(`body[data-theme="${theme}"]`), `${theme} uses the light-surface art`);
  }
});

test('Build Watch syncs the preview again after it finishes loading', () => {
  const src = read('renderer/modules/build-watch-panel.js');
  const onLoad = src.match(/frame\.addEventListener\('load', \(\) => \{([\s\S]*?)\n        \}\);/)?.[1] || '';
  assert.match(
    onLoad,
    /setTimeout\(\(\) => \{ if \(state\.iframeEl === frame\) syncIframe\(\); \}, 600\);/,
    'the late sync must be timed from load, and only reach the frame that loaded',
  );
});

test('The empty screen has no extra buttons; the Guide and setup stay in Settings and the command menu', () => {
  const html = read('renderer/index.html');
  const empty = html.slice(html.indexOf('id="empty-state"'), html.indexOf('FLOATING COMPOSER'));
  assert.doesNotMatch(empty, /<button/, 'the start screen is the heading and the composer only');
  assert.match(html, /id="set-open-onboarding-guide"/);
  assert.match(read('renderer/modules/omnibox.js'), /title: 'Open Modesty Guide/);
  assert.doesNotMatch(empty, /Setup &amp; Personalize/);
  assert.match(html, /id="set-open-welcome-tour"/);
  assert.match(read('renderer/modules/omnibox.js'), /title: 'Setup & Personalize/);
});

test('Desktop GUI performance invariants: lazy Theme Studio, postfx layer culling, and gated m01 observers', () => {
  const ts = read('renderer/modules/theme-studio.js');
  const pfx = read('renderer/modules/postfx.js');
  const pill = read('renderer/modules/m01-pill-theme.js');
  const bg = read('renderer/modules/theme-bg-engine.js');

  assert.match(ts, /function bootThemeStudio\(/, 'Theme Studio must lazy-boot without rendering hidden DOM on startup');
  assert.match(pfx, /grainVisible/, 'postfx must cull near-invisible grain overlay to avoid full-screen mix-blend-mode cost');
  assert.match(pill, /syncSubtreeObserver/, 'm01-pill-theme must gate subtree MutationObservers to when m01-pill is active');
  assert.match(bg, /canvasSizeCache/, 'ThemeBgEngine must cache canvas CSS size instead of calling getBoundingClientRect every frame');
});

test('Multi-hop streaming inserts paragraph breaks between tool rounds instead of gluing sentences', () => {
  const appSrc = read('renderer/app.js');
  const start = appSrc.indexOf('function hopParagraphSeparator(');
  const end = appSrc.indexOf('\nfunction createStreamMarkdownPainter(', start);
  assert.ok(start > 0 && end > start, 'hopParagraphSeparator must exist in app.js');

  const ctx = {};
  vm.runInNewContext(appSrc.slice(start, end) + '\nthis.hopParagraphSeparator = hopParagraphSeparator;', ctx);

  assert.equal(ctx.hopParagraphSeparator('Checking free space.', 'Pre-flight is clean.', false), '\n\n');
  assert.equal(ctx.hopParagraphSeparator('Checking free space.\n', 'Pre-flight is clean.', false), '\n');
  assert.equal(ctx.hopParagraphSeparator('Checking free space.\n\n', 'Pre-flight is clean.', false), '');
  assert.equal(ctx.hopParagraphSeparator('Checking free space.', '\n\nPre-flight is clean.', false), '');
  assert.equal(ctx.hopParagraphSeparator('let x = 1;', 'let y = 2;', true), '');

  assert.match(appSrc, /markHopBoundary\(\)/, 'createStreamMarkdownPainter must expose markHopBoundary()');
  assert.match(appSrc, /needsHopBreak\s*=\s*true/, 'consumeSseStream must mark hop boundaries');
  assert.match(read('renderer/modules/split-chat.js'), /painter\.markHopBoundary\?\.\(\)/, 'split-chat must separate multi-hop paragraphs');
  assert.match(read('widget/widget.js'), /needsHopBreak/, 'widget must separate multi-hop paragraphs');
});

test('Turn liveness bar and output mode UI pass M-01 structure and WCAG AA contrast on --bg-input', () => {
  const html = read('renderer/index.html');
  const css = readStyles();
  const noComments = css.replace(/\/\*[\s\S]*?\*\//g, '');

  const livenessIdx = html.indexOf('<script src="modules/turn-liveness.js"></script>');
  const outputModeIdx = html.indexOf('<script src="modules/output-mode.js"></script>');
  const appIdx = html.indexOf('<script src="app.js"></script>');
  assert.ok(livenessIdx > 0 && outputModeIdx > 0 && appIdx > 0, 'turn-liveness.js, output-mode.js, and app.js must be loaded');
  assert.ok(livenessIdx < appIdx && outputModeIdx < appIdx, 'turn-liveness.js and output-mode.js must load before app.js');
  const strip = read('renderer/modules/side-strip.js');
  assert.match(strip, /id="m01-output-mode-seg"/, 'The Tools list must include #m01-output-mode-seg');
  assert.match(strip, /id="m01-plain-reply-style"/, 'The Tools list must include #m01-plain-reply-style');
  assert.doesNotMatch(html, /id="composer-output-mode-seg"/, 'Composer must not include #composer-output-mode-seg');
  assert.doesNotMatch(html, /id="topbar-output-mode-pill"/, 'Topbar must not add an extra output mode pill outside Settings');
  assert.match(html, /id="set-output-mode"/, 'Settings Appearance must include #set-output-mode');
  assert.match(html, /id="set-plain-reply-style"/, 'Settings Appearance must include #set-plain-reply-style');

  assert.match(css, /#condition-pill:not\(\[data-live="1"\]\)/, 'Resting #condition-pill must hide only when not live');
  assert.match(css, /\.composer-left > :not\(#attach-btn\)/, '.composer-left must stay minimal without output mode controls');
  assert.match(css, /\.m01-output-seg \.m01-ef-btn\s*\{[\s\S]*?border-radius:\s*5px/, '.m01-output-seg keys must use M-01 5px radius');
  assert.match(css, /\.turn-live-bar\s*\{[\s\S]*?border-radius:\s*5px[\s\S]*?background:\s*var\(--bg-input\)/, '.turn-live-bar must use M-01 5px radius and --bg-input');
  assert.match(css, /\.turn-live-led\s*\{[\s\S]*?width:\s*3px/, '.turn-live-led must use 3px vertical left tick');
  assert.match(css, /body\[data-output-mode="plain"\] \.reasoning-panel:not\(\.user-opened\)\s*\{\s*display:\s*none;/, 'Plain mode must hide reasoning panel unless user-opened');

  const themes = new Map();
  const blockRe = /(?::root|body\[data-theme="([^"]+)"\]|html\[data-theme="([^"]+)"\]|\[data-theme="([^"]+)"\])\s*\{([^}]+)\}/g;
  let m;
  while ((m = blockRe.exec(noComments))) {
    const tname = m[1] || m[2] || m[3] || ':root';
    if (!themes.has(tname)) themes.set(tname, {});
    const vars = themes.get(tname);
    for (const vm of m[4].matchAll(/(--[A-Za-z0-9_-]+)\s*:\s*([^;]+);/g)) {
      vars[vm[1]] = vm[2].trim();
    }
  }
  const root = themes.get(':root') || {};
  let checkedThemes = 0;
  for (const [tname, tvars] of themes.entries()) {
    if (tname === ':root') continue;
    const merged = { ...root, ...tvars };
    const bgInput = merged['--bg-input'] ? parseColor(merged['--bg-input']) : null;
    if (!bgInput) continue;
    checkedThemes++;
    const bgRgb = bgInput.slice(0, 3);
    for (const key of ['--text', '--text-dim']) {
      const c = merged[key] ? parseColor(merged[key]) : null;
      assert.ok(c, `Theme ${tname} must define ${key}`);
      const fg = c[3] < 1 ? alphaBlend(c, bgRgb) : c.slice(0, 3);
      const cr = contrastRatio(fg, bgRgb);
      assert.ok(cr >= 4.5, `Theme ${tname} ${key} on --bg-input (.turn-live-bar) failed WCAG AA: ${cr.toFixed(2)}:1 (< 4.5)`);
    }
  }
  assert.ok(checkedThemes >= 9, `Expected >= 9 desktop themes checked for --bg-input contrast, got ${checkedThemes}`);
});

test('WelcomeExperience integrates cleanly with Instrument theme, index.html, Omnibox, and ModalManager', () => {
  const html = read('renderer/index.html');
  const css = readStyles();
  const omniboxSrc = read('renderer/modules/omnibox.js');
  const welcomeSrc = read('renderer/modules/welcome-experience.js');

  const welcomeIdx = html.indexOf('<script src="modules/welcome-experience.js"></script>');
  const appIdx = html.indexOf('<script src="app.js"></script>');
  assert.ok(welcomeIdx > 0 && appIdx > 0, 'Commissioning modules must be included in index.html');
  assert.ok(welcomeIdx < appIdx, 'Commissioning modules must load in order before app.js');

  assert.doesNotMatch(html, /obsidian-mouse/, 'The 3D figure is gone from the welcome screen and must not be loaded');
  assert.doesNotMatch(html, /id="empty-mouse-stage"/, 'Normal empty chat must stay clean without a centered mouse');
  assert.match(html, /id="set-open-welcome-tour"/, 'Settings must include #set-open-welcome-tour');
  assert.match(omniboxSrc, /WelcomeExperience\?\.open/, 'Omnibox must include Commissioning action');
  assert.match(welcomeSrc, /ModalManager\?\.open/, 'WelcomeExperience must integrate with ModalManager');
  assert.match(welcomeSrc, /aria-modal/, 'WelcomeExperience dialog must set aria-modal');
  assert.match(css, /\.comm-chassis\s*\{/, 'styles must define .comm-chassis');
  assert.match(css, /body\[data-theme="instrument"\] \.comm-chassis/, 'styles must include native Instrument theme chassis overrides');
  assert.match(css, /\.comm-choice-key\s*\{[\s\S]*?border-radius:\s*5px/, 'commissioning keys must follow M-01 5px radius');
});

test('Desktop renderer CSP blocks unsafe-inline scripts, external frames, and object/base injection', () => {
  const html = read('renderer/index.html');
  const m = html.match(/http-equiv="Content-Security-Policy"\s+content="([^"]+)"/);
  assert.ok(m, 'index.html must declare a Content-Security-Policy meta tag');
  const csp = m[1];
  const scriptSrc = csp.match(/script-src\s+([^;]+)/)?.[1] || '';
  const frameSrc = csp.match(/frame-src\s+([^;]+)/)?.[1] || '';
  assert.ok(!scriptSrc.includes("'unsafe-inline'"), `script-src must not allow unsafe-inline: ${scriptSrc}`);
  assert.ok(!frameSrc.includes('https:'), `frame-src must not allow arbitrary https framing: ${frameSrc}`);
  assert.ok(csp.includes("object-src 'none'"), 'CSP must set object-src none');
  assert.ok(csp.includes("base-uri 'none'"), 'CSP must set base-uri none');
});

test('Custom theme tokens are written on body, where the base themes declare theirs', () => {
  const ts = read('renderer/modules/theme-studio.js');
  const start = ts.indexOf('const themeVars = {');
  const end = ts.indexOf('\n  };', start) + 5;
  assert.ok(start > 0 && end > start);
  const el = () => { const m = new Map(); return { m, style: { setProperty: (k, v) => m.set(k, v), removeProperty: (k) => m.delete(k) } }; };
  const ctx = { document: { documentElement: el(), body: el() } };
  vm.runInNewContext(ts.slice(start, end) + '\nthis.themeVars = themeVars;', ctx);
  ctx.themeVars.setProperty('--bg', 'red');
  assert.equal(ctx.document.body.m.get('--bg'), 'red');
  assert.equal(ctx.document.documentElement.m.get('--bg'), 'red');
  ctx.themeVars.removeProperty('--bg');
  assert.equal(ctx.document.body.m.size + ctx.document.documentElement.m.size, 0);
  // Every token the studio sets must also be cleared, or it leaks into built-ins.
  const listed = new Set(ts.slice(ts.indexOf('const CUSTOM_CSS_VARS'), start).match(/--[a-z0-9-]+/g));
  const fn = ts.slice(ts.indexOf('function applyCustomThemeToDesktop'), ts.indexOf('function reapplyActiveTheme'));
  for (const [, v] of fn.matchAll(/root\.setProperty\('(--[a-z0-9-]+)'/g)) assert.ok(listed.has(v), `${v} is never cleared`);
});

test('OnboardingGuide covers First-Timer, TIR, RSI, Local vs Cloud, prefills composer safely, and has zero em dashes', () => {
  const guideSrc = read('renderer/modules/onboarding-guide.js');
  const wizardSrc = read('renderer/modules/setup-wizard.js');
  assert.doesNotMatch(guideSrc, /\u2014/, 'onboarding-guide.js must contain zero em dashes');
  assert.doesNotMatch(guideSrc, /\bbonsai\b/i, 'onboarding-guide.js must not reference retired Bonsai');
  assert.doesNotMatch(wizardSrc, /\bbonsai\b/i, 'setup-wizard.js must not reference retired Bonsai');
  assert.match(guideSrc, /ModalManager/, 'onboarding-guide.js must integrate with ModalManager');
  assert.match(guideSrc, /aria-modal/, 'onboarding-guide.js must set aria-modal');

  const elements = new Map();
  let focusedMsg = false;
  let inputDispatched = false;
  let switchedView = '';

  const msgEl = {
    value: '',
    focus() { focusedMsg = true; },
    dispatchEvent(ev) { if (ev?.type === 'input') inputDispatched = true; },
    setSelectionRange() {},
  };

  function makeContainer() {
    let html = '';
    const listeners = new Map();
    return {
      set innerHTML(v) {
        html = v;
        listeners.clear();
      },
      get innerHTML() { return html; },
      querySelectorAll(sel) {
        if (sel === '[data-starter-prompt]') {
          return [...html.matchAll(/data-starter-prompt="([^"]+)"/g)].map((m) => ({
            dataset: { starterPrompt: m[1] },
            addEventListener(ev, fn) { listeners.set(`starter:${m[1]}:${ev}`, fn); },
          }));
        }
        if (sel === '[data-guide-track]') {
          return [...html.matchAll(/data-guide-track="([^"]+)"/g)].map((m) => ({
            dataset: { guideTrack: m[1] },
            addEventListener(ev, fn) { listeners.set(`track:${m[1]}:${ev}`, fn); },
          }));
        }
        if (sel === '[data-guide-section]') {
          return [...html.matchAll(/data-guide-section="([^"]+)"/g)].map((m) => ({
            dataset: { guideSection: m[1] },
            addEventListener(ev, fn) { listeners.set(`sec:${m[1]}:${ev}`, fn); },
          }));
        }
        if (sel === '[data-tour-track]') {
          return [...html.matchAll(/data-tour-track="([^"]+)"/g)].map((m) => ({
            dataset: { tourTrack: m[1] },
            addEventListener(ev, fn) { listeners.set(`tour:${m[1]}:${ev}`, fn); },
          }));
        }
        return [];
      },
      _trigger(key) { listeners.get(key)?.(); },
    };
  }

  const guideBody = makeContainer();
  const guideFoot = { innerHTML: '' };
  const guideSub = { textContent: '' };
  const guideBackdrop = {
    id: 'onboarding-guide-backdrop',
    classList: {
      classes: new Set(['nocturne-modal-backdrop', 'hidden']),
      add(c) { this.classes.add(c); },
      remove(c) { this.classes.delete(c); },
      contains(c) { return this.classes.has(c); },
    },
    setAttribute() {},
    addEventListener() {},
  };
  elements.set('onboarding-guide-backdrop', guideBackdrop);
  elements.set('onboarding-guide-body', guideBody);
  elements.set('onboarding-guide-foot', guideFoot);
  elements.set('onboarding-guide-sub', guideSub);
  elements.set('msg', msgEl);

  const ctx = {
    window: {
      StudioModules: {
        ModalManager: { open() {}, close() {} },
      },
      ModestyUtils: {
        escHtml: (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])),
      },
    },
    document: {
      activeElement: null,
      body: { appendChild() {} },
      getElementById(id) { return elements.get(id) || null; },
      createElement() { return guideBackdrop; },
    },
    Event: class { constructor(type) { this.type = type; } },
    localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
  };
  ctx.window.window = ctx.window;
  vm.runInNewContext(guideSrc, ctx);

  const OG = ctx.window.StudioModules.OnboardingGuide;
  OG.init({ switchView(v) { switchedView = v; } });

  // Open on experienced track and confirm TIR & RSI coverage
  OG.open({ track: 'experienced', section: 'overview' });
  assert.equal(OG.isOpen(), true);
  assert.match(guideBody.innerHTML, /Tool-Integrated Reasoning \(TIR\)/);
  assert.match(guideBody.innerHTML, /Recursive Self-Improvement \(RSI\)/);
  assert.match(guideBody.innerHTML, /kernel_merge/);
  assert.match(guideBody.innerHTML, /no_rsi_export/);

  // Switch to Local vs Cloud comparison
  guideBody._trigger('sec:compare:click');
  assert.match(guideBody.innerHTML, /How Local Modesty Differs From Cloud AI Providers/);
  assert.match(guideBody.innerHTML, /XChaCha20-Poly1305/);

  // Switch to Starter Prompts and click one -> prefills #msg, focuses, closes guide
  guideBody._trigger('sec:starters:click');
  assert.match(guideBody.innerHTML, /Inspect Your Current Scope/);
  guideBody._trigger('starter:explore-scope:click');
  assert.equal(OG.isOpen(), false);
  assert.equal(switchedView, 'chat');
  assert.equal(focusedMsg, true);
  assert.equal(inputDispatched, true);
  assert.match(msgEl.value, /workspace scope/);

  // A message the user has already started is kept above the prompt
  msgEl.value = 'half typed';
  OG.open({ track: 'first-timer', section: 'starters' });
  guideBody._trigger('starter:explore-scope:click');
  assert.match(msgEl.value, /^half typed\n\n[\s\S]*workspace scope/);

  // app.js starts these modules, so their scripts must load before it
  const indexHtml = read('renderer/index.html');
  const appAt = indexHtml.indexOf('<script src="app.js">');
  for (const name of ['onboarding-guide', 'setup-wizard']) {
    const at = indexHtml.indexOf(`<script src="modules/${name}.js">`);
    assert.ok(at > 0 && at < appAt, `${name}.js must load before app.js`);
  }

  // Wait briefing renders both tracks cleanly
  const waitFirst = OG.renderWaitBriefing('first-timer');
  const waitExp = OG.renderWaitBriefing('experienced');
  assert.match(waitFirst, /Private by default/);
  assert.match(waitExp, /In-loop TIR/);
});

test("A finished turn keeps the time until the answer started as its thinking time", () => {
  const app = read("renderer/app.js");
  assert.match(app, /thoughtSec = sec;/);
  assert.match(app, /reasoning\.setComplete\(null, hopCount, thoughtSec \?\? partSec\(\)\)/);
});

test("A live reply row arrives with the entering marker, so its arrival motion plays", () => {
  const app = read("renderer/app.js");
  assert.match(app, /streamEntry\.row = addMessage\('assistant', '', !detached,/);
  assert.match(read("renderer/styles/depth.css"), /\.msg-row\.assistant\.entering \{ animation: depthArrive/);
});

test("Button style is a choice in Appearance: flat by default, gloss is opt-in", () => {
  const html = read("renderer/index.html");
  assert.match(html, /<select id="set-button-style">\s*<option value="flat">Flat<\/option>\s*<option value="gloss">Gloss<\/option>/);
  const app = read("renderer/app.js");
  assert.match(app, /document\.body\.dataset\.buttonStyle = style === 'gloss' \? 'gloss' : 'flat'/);
  assert.match(app, /localStorage\.setItem\('modesty_button_style'/);
  assert.match(read("renderer/styles/depth.css"), /body\[data-button-style="flat"\] \{ --depth-gloss: none; \}/);
});

test('Dark looks put dark text on the bright accent, and switch knobs stay light', () => {
  const tokens = read('renderer/styles/tokens.css');
  for (const look of ['rack', 'nocturne', 'oled']) {
    const block = tokens.match(new RegExp(`body\\[data-theme="${look}"\\][^{]*\\{([^}]*)\\}`));
    assert.ok(block, `tokens for ${look}`);
    assert.match(block[1], /--accent-fg:\s*#1c0b07;/, `${look} must use dark text on accent`);
  }
  assert.match(read('renderer/styles/depth.css'), /\[data-theme="oled"\]\) \.toggle-row input\[type="checkbox"\]:checked::after \{\s*background: #fff9f7;/);
});
