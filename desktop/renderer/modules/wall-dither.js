/* Dithered wall and vignette.
 *
 * The workspace wall of the rack, nocturne and m01-pill themes is a very quiet fade: about 8
 * brightness levels from top to bottom, plus a faint highlight and a faint teal glow. The
 * vignette then darkens it by a few more levels toward the window edges. Drawn as CSS
 * gradients, every layer is rounded to 8 bits with no dithering, so each level shows as a
 * wide flat stripe or ring. This module computes the same pictures in floating point, adds
 * about one level of triangular noise before rounding, and hands them to CSS as
 * --m01-wall-dithered and --fx-vignette-dithered. The bands become grain too fine to see.
 *
 * The fade colours come from --m01-wall-top, --m01-wall-mid and --m01-wall-bot on .workspace
 * in styles/m01.css. The highlight, glow and vignette shapes below mirror the gradients in
 * styles/m01.css and styles/overlays.css. The CSS versions remain as the fallback until the
 * first render and wherever these pictures do not apply (other themes, custom themes, glass).
 *
 * The pictures are handed over as uncompressed bitmaps. Noise does not compress, so encoding
 * them as PNG took about two seconds for a full window and held the page still for all of it. */
(function () {
  'use strict';

  const MAX_PIXELS = 4e6;
  const REDRAW_DELAY_MS = 150;
  // radial-gradient(110% 70% at 22% 0%, rgba(255, 255, 255, 0.025) 0%, transparent 55%) on .workspace
  const LIFT = { rx: 1.10, ry: 0.70, cx: 0.22, cy: 0, alpha: 0.025, end: 0.55, rgb: [255, 255, 255] };
  // radial-gradient(90% 55% at 50% 0%, rgba(108, 242, 234, 0.018) 0%, transparent 65%) on #chat-stage
  const GLOW = { rx: 0.90, ry: 0.55, cx: 0.50, cy: 0, alpha: 0.018, end: 0.65, rgb: [108, 242, 234] };

  // radial-gradient(ellipse at center, transparent 54%, rgba(0, 0, 0, calc(var(--fx-vignette) * 0.45)) 100%)
  const VIGNETTE = { start: 0.54, gain: 0.45 };
  // The vignette multiplies what is under it, so its noise is in alpha. One sixteenth moves a
  // surface at level 16 by one level, which covers every dark surface in these themes.
  const VIGNETTE_NOISE = 1 / 16;

  function hexRgb(text) {
    const m = /^#([0-9a-f]{6})$/i.exec(String(text || '').trim());
    if (!m) return null;
    const n = parseInt(m[1], 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
  }

  function makeRand() {
    let seed = 0x9E3779B9;
    return () => { seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5; return (seed >>> 0) / 4294967296; };
  }

  // One published picture: the element that carries the CSS variable, and the blob behind it.
  function slot(varName, flag) {
    return { varName, flag, el: null, url: '', key: '', pending: '', job: 0 };
  }
  const wall = slot('--m01-wall-dithered', 'data-wall-dither');
  const vignette = slot('--fx-vignette-dithered', '');
  let timer = 0;

  function clear(s) {
    s.job++;
    s.key = '';
    s.pending = '';
    if (s.el) s.el.style.removeProperty(s.varName);
    if (s.flag) document.body.removeAttribute(s.flag);
    if (s.url) { URL.revokeObjectURL(s.url); s.url = ''; }
  }

  // Wraps RGBA pixels, top row first, in a 32-bit bitmap file. The header names the channel
  // order the pixels already have, so the pixel data goes in untouched and nothing is encoded.
  function bitmapBlob(pic) {
    const HEADER_BYTES = 14 + 108;
    const head = new DataView(new ArrayBuffer(HEADER_BYTES));
    head.setUint16(0, 0x4D42, true);                          // "BM"
    head.setUint32(2, HEADER_BYTES + pic.px.byteLength, true); // file size
    head.setUint32(10, HEADER_BYTES, true);                   // where the pixels start
    head.setUint32(14, 108, true);                            // BITMAPV4HEADER
    head.setInt32(18, pic.w, true);
    head.setInt32(22, -pic.h, true);                          // negative height: top row first
    head.setUint16(26, 1, true);                              // planes
    head.setUint16(28, 32, true);                             // bits per pixel
    head.setUint32(30, 3, true);                              // BI_BITFIELDS: the masks below apply
    head.setUint32(34, pic.px.byteLength, true);
    head.setInt32(38, 2835, true);                            // 72 dpi
    head.setInt32(42, 2835, true);
    head.setUint32(54, 0x000000FF, true);                     // red
    head.setUint32(58, 0x0000FF00, true);                     // green
    head.setUint32(62, 0x00FF0000, true);                     // blue
    head.setUint32(66, 0xFF000000, true);                     // alpha
    head.setUint32(70, 0x73524742, true);                     // sRGB
    return new Blob([head.buffer, pic.px], { type: 'image/bmp' });
  }

  function publish(s, el, key, pic) {
    const mine = ++s.job;
    s.pending = key;
    const drop = () => { if (mine === s.job) s.pending = ''; };
    const url = URL.createObjectURL(bitmapBlob(pic));
    const probe = new Image();
    // Swap only once the picture is decoded, so the surface never blinks to its fallback.
    probe.onload = () => {
      if (mine !== s.job) { URL.revokeObjectURL(url); return; }
      const old = s.url;
      if (s.el && s.el !== el) s.el.style.removeProperty(s.varName);
      s.el = el; s.url = url; s.key = key; s.pending = '';
      el.style.setProperty(s.varName, `url("${url}")`);
      if (s.flag) document.body.setAttribute(s.flag, '1');
      if (old) setTimeout(() => URL.revokeObjectURL(old), 1000);
    };
    probe.onerror = () => { URL.revokeObjectURL(url); drop(); };
    probe.src = url;
  }

  function sizeFor(box) {
    const scale = Math.min(window.devicePixelRatio || 1, Math.sqrt(MAX_PIXELS / (box.width * box.height)));
    return { scale, w: Math.max(2, Math.round(box.width * scale)), h: Math.max(2, Math.round(box.height * scale)) };
  }

  // Strength of one radial layer at pixel centre (x, y), for a box at (bx, by) sized bw by bh.
  function radial(spec, x, y, bx, by, bw, bh) {
    const dx = (x - bx - spec.cx * bw) / (spec.rx * bw);
    const dy = (y - by - spec.cy * bh) / (spec.ry * bh);
    const d = Math.sqrt(dx * dx + dy * dy) / spec.end;
    return d >= 1 ? 0 : spec.alpha * (1 - d);
  }

  function paintWall(w, h, stops, stage) {
    const px = new Uint8ClampedArray(w * h * 4);
    const rand = makeRand();
    const [top, mid, bot] = stops;
    let i = 0;
    for (let y = 0; y < h; y++) {
      const t = (y + 0.5) / h;
      const a = t < 0.55 ? top : mid;
      const b = t < 0.55 ? mid : bot;
      const f = t < 0.55 ? t / 0.55 : (t - 0.55) / 0.45;
      const r0 = a[0] + (b[0] - a[0]) * f, g0 = a[1] + (b[1] - a[1]) * f, b0 = a[2] + (b[2] - a[2]) * f;
      for (let x = 0; x < w; x++) {
        const lift = radial(LIFT, x + 0.5, y + 0.5, 0, 0, w, h);
        let r = r0 + (LIFT.rgb[0] - r0) * lift;
        let g = g0 + (LIFT.rgb[1] - g0) * lift;
        let bl = b0 + (LIFT.rgb[2] - b0) * lift;
        if (stage) {
          const glow = radial(GLOW, x + 0.5, y + 0.5, stage.x, stage.y, stage.w, stage.h);
          if (glow > 0 && x >= stage.x && x < stage.x + stage.w && y >= stage.y && y < stage.y + stage.h) {
            r += (GLOW.rgb[0] - r) * glow; g += (GLOW.rgb[1] - g) * glow; bl += (GLOW.rgb[2] - bl) * glow;
          }
        }
        const n = rand() + rand() - 1;
        px[i++] = Math.round(r + n);
        px[i++] = Math.round(g + n);
        px[i++] = Math.round(bl + n);
        px[i++] = 255;
      }
    }
    return { w, h, px };
  }

  // Black with a dithered alpha. "ellipse at center" reaches the corners, so its radii are
  // the half size times the square root of two.
  function paintVignette(w, h, strength) {
    const px = new Uint8ClampedArray(w * h * 4);
    const rand = makeRand();
    const rx = w / Math.SQRT2, ry = h / Math.SQRT2;
    const peak = strength * VIGNETTE.gain;
    let i = 3;
    for (let y = 0; y < h; y++) {
      const dy = (y + 0.5 - h / 2) / ry;
      for (let x = 0; x < w; x++, i += 4) {
        const dx = (x + 0.5 - w / 2) / rx;
        const d = Math.sqrt(dx * dx + dy * dy);
        if (d <= VIGNETTE.start) continue;
        const a = peak * Math.min(1, (d - VIGNETTE.start) / (1 - VIGNETTE.start));
        const n = (rand() + rand() - 1) * Math.min(VIGNETTE_NOISE, a);
        px[i] = Math.round((a + n) * 255);
      }
    }
    return { w, h, px };
  }

  function renderWall() {
    const ws = document.querySelector('.workspace');
    if (!ws) return;
    const body = document.body;
    const cs = getComputedStyle(ws);
    const stops = ['--m01-wall-top', '--m01-wall-mid', '--m01-wall-bot'].map((v) => hexRgb(cs.getPropertyValue(v)));
    if (stops.some((s) => !s) || body.hasAttribute('data-custom-theme') || body.classList.contains('glass-window')) {
      clear(wall);
      return;
    }
    const box = ws.getBoundingClientRect();
    if (box.width < 2 || box.height < 2) return;
    const { scale, w, h } = sizeFor(box);
    const stageEl = document.getElementById('chat-stage');
    const sb = stageEl ? stageEl.getBoundingClientRect() : null;
    const stage = sb && sb.width >= 2 && sb.height >= 2
      ? { x: Math.round((sb.left - box.left) * scale), y: Math.round((sb.top - box.top) * scale), w: Math.round(sb.width * scale), h: Math.round(sb.height * scale) }
      : null;
    const key = JSON.stringify([w, h, stops, stage]);
    // A render that is still being encoded counts, or frequent triggers would restart it forever.
    if (key === wall.key || key === wall.pending) return;
    publish(wall, ws, key, paintWall(w, h, stops, stage));
  }

  function renderVignette() {
    const layer = document.querySelector('.m01-postfx-stack .pp-vignette');
    if (!layer) return;
    const cs = getComputedStyle(layer);
    const strength = parseFloat(cs.getPropertyValue('--fx-vignette')) || 0;
    if (cs.getPropertyValue('--fx-vignette-dither').trim() !== '1' || strength <= 0) {
      clear(vignette);
      return;
    }
    const box = layer.getBoundingClientRect();
    if (box.width < 2 || box.height < 2) return;
    const { w, h } = sizeFor(box);
    const key = JSON.stringify([w, h, strength]);
    if ((key === vignette.key && vignette.el === layer) || key === vignette.pending) return;
    publish(vignette, layer, key, paintVignette(w, h, strength));
  }

  function render() {
    timer = 0;
    renderWall();
    renderVignette();
  }

  // Not a debounce: the root style changes many times a second while effects animate, and a
  // timer that restarts on every change would never fire.
  function schedule() {
    if (!timer) timer = setTimeout(render, REDRAW_DELAY_MS);
  }

  function start() {
    if (typeof ResizeObserver === 'function') {
      const ro = new ResizeObserver(schedule);
      const ws = document.querySelector('.workspace');
      const stageEl = document.getElementById('chat-stage');
      if (ws) ro.observe(ws);
      if (stageEl) ro.observe(stageEl);
    }
    // Theme, glass and view changes arrive on body. The vignette strength is a custom
    // property that postfx.js writes on the root element.
    new MutationObserver(schedule).observe(document.body, { attributes: true, attributeFilter: ['data-theme', 'data-custom-theme', 'data-active-view', 'class'] });
    new MutationObserver(schedule).observe(document.documentElement, { attributes: true, attributeFilter: ['style'] });
    window.addEventListener('resize', schedule);
    render();
    // postfx.js builds its layers after load; pick the vignette up once it exists.
    setTimeout(render, 600);
  }

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start);
  else start();
})();
