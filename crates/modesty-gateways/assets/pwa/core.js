const $ = s => document.querySelector(s);
const $$ = s => Array.from(document.querySelectorAll(s));
let currentSession = null;
let activeModel = null;
let activeThink = 'high';
let activeScope = 'default';
let activeAbort = null;
let isBusy = false;
let authPromptOpen = false;
let autoSpeak = localStorage.getItem('modesty_mob_autospeak') === '1';
let autoSendVoice = localStorage.getItem('modesty_mob_autosend_voice') !== '0';
let activeTtsVoice = localStorage.getItem('modesty_mob_tts_voice') || 'af_heart';
const API_PREFIX = location.pathname.startsWith('/modesty') ? '/modesty' : '';
const IS_TOUCH = ('ontouchstart' in window) || navigator.maxTouchPoints > 0;
const SILENT_WAV_URL = 'data:audio/wav;base64,UklGRigAAABXQVZFZm10IBIAAAABAAEARKwAAIhYAQACABAAAABkYXRhAgAAAAEA';

if ('serviceWorker' in navigator) {
  const swUrl = API_PREFIX ? (API_PREFIX + '/sw.js') : './sw.js';
  const swScope = API_PREFIX ? (API_PREFIX + '/') : './';
  navigator.serviceWorker.register(swUrl, { scope: swScope }).catch(() => {});
}

function haptic(ms) {
  try { navigator.vibrate && navigator.vibrate(ms || 10); } catch (e) {}
}

function showAuthModal(msg) {
  const modal = $('#auth-modal');
  const err = $('#auth-err');
  if (err) err.textContent = msg || '';
  if (!modal) return;
  authPromptOpen = true;
  modal.classList.add('show');
  setTimeout(() => { $('#auth-token-input')?.focus(); }, 60);
}

function hideAuthModal() {
  authPromptOpen = false;
  $('#auth-modal')?.classList.remove('show');
}

async function apiFetch(path, opts) {
  const res = await fetch(API_PREFIX + path, opts);
  if (res.status === 401 && !path.startsWith('/api/auth/')) {
    if (!authPromptOpen) showAuthModal('Authentication required. Enter your gateway access token.');
  }
  return res;
}

$('#auth-form')?.addEventListener('submit', async e => {
  e.preventDefault();
  const inp = $('#auth-token-input');
  const btn = $('#auth-submit');
  const err = $('#auth-err');
  const token = (inp?.value || '').trim();
  if (!token) { if (err) err.textContent = 'Please enter a token.'; return; }
  if (btn) btn.disabled = true;
  if (err) err.textContent = '';
  try {
    const r = await fetch(API_PREFIX + '/api/auth/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ token })
    });
    if (r.ok) {
      if (inp) inp.value = '';
      hideAuthModal();
      // Strip any ?token= from URL cleanly without leaving token in history
      if (location.search && location.search.includes('token=')) {
        try { history.replaceState(null, '', location.pathname); } catch (_) {}
      }
      location.reload();
      return;
    }
    const d = await r.json().catch(() => ({}));
    if (err) err.textContent = d.error || ('Sign-in failed (HTTP ' + r.status + ')');
  } catch (ex) {
    if (err) err.textContent = 'Network error: ' + (ex.message || ex);
  } finally {
    if (btn) btn.disabled = false;
  }
});

const THEME_COLORS = {
  'glassos': '#0a0f1a',
  'glassos-light': '#e8eff8',
  'fireside': '#1a1614',
  'daylight': '#fdfcfa',
  'synthwave': '#080612'
};

function applyTheme(t) {
  const valid = Object.keys(THEME_COLORS);
  const name = valid.includes(t) ? t : 'glassos';
  document.documentElement.dataset.theme = name;
  localStorage.setItem('modesty_mob_theme', name);
  const meta = document.querySelector('meta[name="theme-color"]');
  if (meta) meta.setAttribute('content', THEME_COLORS[name] || '#0a0f1a');
  $$('#sheet-theme .seg-btn').forEach(b => b.classList.toggle('active', b.dataset.theme === name));
}
applyTheme(localStorage.getItem('modesty_mob_theme') || 'glassos');

const EMPTY_HTML = `<div class="empty-hint">
  <div class="empty-title">modesty</div>
  <div class="synth-horizon"><span>◈</span></div>
  <div class="empty-sub">type, speak, or drop a file to begin</div>
</div>`;

function esc(s) {
  return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;');
}

let livePaint = false;

function escAttr(s) {
  return String(s).replace(/&/g,'&amp;').replace(/"/g,'&quot;').replace(/'/g,'&#39;').replace(/</g,'&lt;').replace(/>/g,'&gt;');
}

function safeHref(raw) {
  const s = String(raw || '').replace(/&amp;/g, '&').trim();
  if (!s) return null;
  if (s.startsWith('/') && !s.startsWith('//')) return escAttr(s);
  try {
    const u = new URL(s, location.origin);
    if (u.protocol === 'http:' || u.protocol === 'https:' || u.protocol === 'mailto:') {
      return escAttr(u.href);
    }
  } catch (e) {}
  return null;
}

function extractMsgContent(raw) {
  if (typeof raw === 'string') return { text: raw, images: [] };
  if (Array.isArray(raw)) {
    const texts = [], images = [];
    for (const part of raw) {
      if (!part) continue;
      if (typeof part === 'string') { texts.push(part); continue; }
      if (part.type === 'text' && typeof part.text === 'string') {
        texts.push(part.text);
      } else if (part.type === 'image_url') {
        const u = typeof part.image_url === 'string'
          ? part.image_url
          : (part.image_url && typeof part.image_url.url === 'string' ? part.image_url.url : '');
        if (u) images.push(u);
      }
    }
    return { text: texts.join('\n'), images };
  }
  return { text: raw == null ? '' : String(raw), images: [] };
}

const SRCDOC_CSP_META = '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; script-src \'unsafe-inline\'; style-src \'unsafe-inline\'; img-src data: blob:; font-src data:;">';

function wrapSandboxedSrcdoc(code) {
  const s = String(code || '');
  // Parse via DOMParser when available so `<!-- <head> -->` comments can never hijack CSP injection.
  try {
    if (typeof DOMParser === 'function') {
      const doc = new DOMParser().parseFromString(s, 'text/html');
      if (doc && doc.documentElement) {
        let head = doc.head;
        if (!head) {
          head = doc.createElement('head');
          doc.documentElement.insertBefore(head, doc.documentElement.firstChild);
        }
        const meta = doc.createElement('meta');
        meta.setAttribute('http-equiv', 'Content-Security-Policy');
        meta.setAttribute('content', "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:;");
        head.insertBefore(meta, head.firstChild);
        return '<!DOCTYPE html>' + doc.documentElement.outerHTML;
      }
    }
  } catch {}
  return '<!DOCTYPE html><html><head>' + SRCDOC_CSP_META + '</head><body>' + s + '</body></html>';
}

function safeImageSrc(raw) {
  const s = String(raw || '').trim();
  if (!s) return null;
  if (/^data:image\//i.test(s)) return s;
  if (s.startsWith('blob:')) return s;
  if (s.startsWith('/api/') || s.startsWith('./api/')) return s;
  if (API_PREFIX && s.startsWith(API_PREFIX + '/api/')) return s;
  return null;
}

function encodeRawPath(p) {
  const s = String(p || '').trim();
  if (!s.startsWith('/')) {
    return API_PREFIX + '/api/file?path=' + encodeURIComponent(s);
  }
  const norm = s.replace(/^\/+/, '');
  return API_PREFIX + '/api/raw/' + norm.split('/').map(seg => encodeURIComponent(seg)).join('/');
}

function copyTextSafe(text, onOk) {
  const val = String(text ?? '');
  if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
    navigator.clipboard.writeText(val).then(() => { if (onOk) onOk(); }, () => fallbackCopy(val, onOk));
    return;
  }
  fallbackCopy(val, onOk);
}
function fallbackCopy(val, onOk) {
  try {
    const ta = document.createElement('textarea');
    ta.value = val;
    ta.style.cssText = 'position:fixed;left:-9999px;top:-9999px;opacity:0';
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand('copy');
    document.body.removeChild(ta);
    if (ok && onOk) onOk();
  } catch {}
}


/* Structured Document (.sdoc / structdoc v0.2) Parser & Renderer */
