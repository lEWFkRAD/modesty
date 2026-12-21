// Theme Cartridge, Omarchy Exporter, Circadian Auto-Morph & Local Vibe Co-Pilot.
// Pure local utilities powering Theme Studio 3.0+.

(function () {
  'use strict';

  function parseHex(hex) {
    const clean = String(hex || '#FF000000').replace('#', '').trim();
    if (clean.length === 8) {
      return {
        a: parseInt(clean.slice(0, 2), 16) / 255,
        r: parseInt(clean.slice(2, 4), 16) / 255,
        g: parseInt(clean.slice(4, 6), 16) / 255,
        b: parseInt(clean.slice(6, 8), 16) / 255,
      };
    }
    if (clean.length === 6) {
      return {
        a: 1,
        r: parseInt(clean.slice(0, 2), 16) / 255,
        g: parseInt(clean.slice(2, 4), 16) / 255,
        b: parseInt(clean.slice(4, 6), 16) / 255,
      };
    }
    return { a: 1, r: 0.1, g: 0.12, b: 0.16 };
  }

  function toHex6(c) {
    const h = (v) => Math.max(0, Math.min(255, Math.round(v * 255))).toString(16).padStart(2, '0');
    return `#${h(c.r)}${h(c.g)}${h(c.b)}`;
  }

  function toAarrggbb(c) {
    const h = (v) => Math.max(0, Math.min(255, Math.round(v * 255))).toString(16).padStart(2, '0').toUpperCase();
    return `#${h(c.a)}${h(c.r)}${h(c.g)}${h(c.b)}`;
  }

  function mixColor(hexA, hexB, t) {
    const a = parseHex(hexA), b = parseHex(hexB);
    const k = Math.max(0, Math.min(1, t));
    return {
      a: a.a + (b.a - a.a) * k,
      r: a.r + (b.r - a.r) * k,
      g: a.g + (b.g - a.g) * k,
      b: a.b + (b.b - a.b) * k,
    };
  }

  function brighten(hex, amount) {
    const c = parseHex(hex);
    return toHex6({
      r: c.r + (1 - c.r) * amount,
      g: c.g + (1 - c.g) * amount,
      b: c.b + (1 - c.b) * amount,
    });
  }

  function darken(hex, amount) {
    const c = parseHex(hex);
    return toHex6({ r: c.r * (1 - amount), g: c.g * (1 - amount), b: c.b * (1 - amount) });
  }

  // ── 1. PNG Theme Cartridge Encoder / Decoder (Pico-8 Style tEXt Chunk) ─────
  const CRC_TABLE = (() => {
    const tbl = new Uint32Array(256);
    for (let n = 0; n < 256; n++) {
      let c = n;
      for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
      tbl[n] = c >>> 0;
    }
    return tbl;
  })();

  function crc32(bytes) {
    let c = 0xffffffff;
    for (let i = 0; i < bytes.length; i++) c = CRC_TABLE[(c ^ bytes[i]) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  }

  function injectPngTextChunk(pngBytes, keyword, text) {
    const enc = new TextEncoder();
    const keyBytes = enc.encode(keyword);
    const valBytes = enc.encode(text);
    const data = new Uint8Array(keyBytes.length + 1 + valBytes.length);
    data.set(keyBytes, 0);
    data[keyBytes.length] = 0; // null separator per PNG spec
    data.set(valBytes, keyBytes.length + 1);

    const typeBytes = enc.encode('tEXt');
    const crcBuf = new Uint8Array(4 + data.length);
    crcBuf.set(typeBytes, 0);
    crcBuf.set(data, 4);
    const crc = crc32(crcBuf);

    const chunk = new Uint8Array(12 + data.length);
    const dv = new DataView(chunk.buffer);
    dv.setUint32(0, data.length, false);
    chunk.set(typeBytes, 4);
    chunk.set(data, 8);
    dv.setUint32(8 + data.length, crc, false);

    // Insert right before the final IEND chunk (last 12 bytes of a valid PNG)
    const iendPos = Math.max(8, pngBytes.length - 12);
    const out = new Uint8Array(pngBytes.length + chunk.length);
    out.set(pngBytes.subarray(0, iendPos), 0);
    out.set(chunk, iendPos);
    out.set(pngBytes.subarray(iendPos), iendPos + chunk.length);
    return out;
  }

  function decodeCartridgePng(arrayBuffer) {
    const bytes = new Uint8Array(arrayBuffer);
    if (bytes.length < 24) return null;
    const sig = [137, 80, 78, 71, 13, 10, 26, 10];
    for (let i = 0; i < 8; i++) if (bytes[i] !== sig[i]) return null;

    const dv = new DataView(arrayBuffer);
    const dec = new TextDecoder();
    let off = 8;
    while (off + 12 <= bytes.length) {
      const len = dv.getUint32(off, false);
      const type = String.fromCharCode(bytes[off + 4], bytes[off + 5], bytes[off + 6], bytes[off + 7]);
      if (off + 12 + len > bytes.length) break;
      if (type === 'tEXt') {
        const payload = bytes.subarray(off + 8, off + 8 + len);
        const sep = payload.indexOf(0);
        if (sep > 0) {
          const kw = dec.decode(payload.subarray(0, sep));
          if (kw === 'ModestyTheme') {
            try {
              const parsed = JSON.parse(dec.decode(payload.subarray(sep + 1)));
              if (parsed && parsed.colors) return parsed;
            } catch {}
          }
        }
      }
      if (type === 'IEND') break;
      off += 12 + len;
    }
    return null;
  }

  function roundRectPath(ctx, x, y, w, h, r) {
    const rad = Math.min(r, w / 2, h / 2);
    ctx.beginPath();
    ctx.moveTo(x + rad, y);
    ctx.arcTo(x + w, y, x + w, y + h, rad);
    ctx.arcTo(x + w, y + h, x, y + h, rad);
    ctx.arcTo(x, y + h, x, y, rad);
    ctx.arcTo(x, y, x + w, y, rad);
    ctx.closePath();
  }

  async function buildCartridgePngBlob(doc, cleanJsonText) {
    const W = 800, H = 460;
    const cv = document.createElement('canvas');
    cv.width = W; cv.height = H;
    const ctx = cv.getContext('2d');
    const c = doc.colors;
    const bgHex = toHex6(parseHex(c.background));
    const deepHex = toHex6(parseHex(c.backgroundDeep));
    const surfHex = toHex6(parseHex(c.surface));
    const accHex = toHex6(parseHex(c.accent));
    const onAccHex = toHex6(parseHex(c.onAccent));
    const secHex = toHex6(parseHex(c.secondary));
    const txtHex = toHex6(parseHex(c.textPrimary));
    const mutHex = toHex6(parseHex(c.textSecondary));
    const mineHex = toHex6(parseHex(c.bubbleMine));
    const mineTxt = toHex6(parseHex(c.bubbleMineText));

    // Card background
    const grad = ctx.createLinearGradient(0, 0, W, H);
    grad.addColorStop(0, bgHex);
    grad.addColorStop(1, deepHex);
    ctx.fillStyle = grad;
    ctx.fillRect(0, 0, W, H);

    // Subtle ambient accent glow
    const halo = ctx.createRadialGradient(200, 230, 10, 200, 230, 280);
    const accRgb = parseHex(c.accent);
    halo.addColorStop(0, `rgba(${Math.round(accRgb.r * 255)},${Math.round(accRgb.g * 255)},${Math.round(accRgb.b * 255)},0.22)`);
    halo.addColorStop(1, 'rgba(0,0,0,0)');
    ctx.fillStyle = halo;
    ctx.fillRect(0, 0, W, H);

    // Miniature iPhone cartridge window on left
    const px = 42, py = 36, pw = 216, ph = 388;
    ctx.save();
    roundRectPath(ctx, px - 6, py - 6, pw + 12, ph + 12, 34);
    ctx.fillStyle = '#121316';
    ctx.fill();
    ctx.strokeStyle = 'rgba(255,255,255,0.18)';
    ctx.lineWidth = 1.5;
    ctx.stroke();

    roundRectPath(ctx, px, py, pw, ph, 28);
    ctx.clip();
    const phoneBg = document.createElement('canvas');
    phoneBg.width = pw * 2; phoneBg.height = ph * 2;
    if (window.ThemeBgEngine) window.ThemeBgEngine.renderFrame(phoneBg, doc, 1.4, 0.25);
    ctx.drawImage(phoneBg, px, py, pw, ph);

    // Dynamic island + header + mock bubbles inside phone
    roundRectPath(ctx, px + 76, py + 12, 64, 15, 8);
    ctx.fillStyle = '#09090b'; ctx.fill();

    roundRectPath(ctx, px + 14, py + 38, pw - 28, 30, 9);
    ctx.fillStyle = surfHex; ctx.fill();
    ctx.fillStyle = txtHex;
    ctx.font = '600 12px "Chakra Petch", sans-serif';
    ctx.fillText((doc.name || 'Custom').slice(0, 18), px + 26, py + 57);
    ctx.beginPath(); ctx.arc(px + pw - 28, py + 53, 4, 0, Math.PI * 2);
    ctx.fillStyle = accHex; ctx.fill();

    roundRectPath(ctx, px + 56, py + 190, pw - 70, 42, 10);
    ctx.fillStyle = mineHex; ctx.fill();
    ctx.fillStyle = mineTxt;
    ctx.font = '500 11px sans-serif';
    ctx.fillText('Drop this PNG into', px + 68, py + 209);
    ctx.fillText('Modesty to import!', px + 68, py + 224);

    roundRectPath(ctx, px + 14, py + 244, pw - 42, 74, 10);
    ctx.fillStyle = surfHex; ctx.fill();
    ctx.fillStyle = txtHex;
    ctx.font = '600 11.5px sans-serif';
    ctx.fillText('Theme Cartridge', px + 24, py + 264);
    ctx.fillStyle = mutHex;
    ctx.font = '400 10.5px sans-serif';
    ctx.fillText('Schema v1 · Embedded JSON', px + 24, py + 281);
    roundRectPath(ctx, px + 24, py + 290, pw - 62, 19, 5);
    ctx.fillStyle = toHex6(parseHex(c.codeBackground)); ctx.fill();
    ctx.fillStyle = toHex6(parseHex(c.codeForeground));
    ctx.font = '500 9.5px monospace';
    ctx.fillText('theme.install("png")', px + 31, py + 303);

    roundRectPath(ctx, px + 14, py + ph - 44, pw - 28, 30, 12);
    ctx.fillStyle = surfHex; ctx.fill();
    roundRectPath(ctx, px + pw - 44, py + ph - 39, 22, 20, 6);
    ctx.fillStyle = accHex; ctx.fill();
    ctx.fillStyle = onAccHex;
    ctx.font = '700 11px sans-serif';
    ctx.fillText('↑', px + pw - 36, py + ph - 25);
    ctx.restore();

    // Right side metadata & collectible cartridge typography
    const rx = 304;
    ctx.fillStyle = accHex;
    ctx.font = '600 12px "Chakra Petch", sans-serif';
    ctx.fillText('MODESTY THEME CARTRIDGE · SCHEMA V1', rx, 78);

    ctx.fillStyle = txtHex;
    ctx.font = `700 34px "${(doc.typography && doc.typography.headingFont) || 'Chakra Petch'}", sans-serif`;
    ctx.fillText((doc.name || 'Custom Theme').slice(0, 22), rx, 124);

    const bgInfo = doc.background && doc.background.shader
      ? `GPU Shader · ${doc.background.shader}`
      : doc.background && doc.background.pattern
        ? `Motif · ${doc.background.pattern}`
        : `Backdrop · ${(doc.background && doc.background.type) || 'solid'}`;
    ctx.fillStyle = mutHex;
    ctx.font = '500 14px sans-serif';
    ctx.fillText(`${bgInfo}   •   ${(doc.typography && doc.typography.bodyFont) || 'Chakra Petch'}   •   ${(doc.shape && doc.shape.corner) || 'soft'}`, rx, 156);

    // 6-Swatch palette showcase
    const swatches = [
      [bgHex, 'Canvas'],
      [surfHex, 'Surface'],
      [mineHex, 'Bubble'],
      [accHex, 'Accent'],
      [secHex, 'Second'],
      [txtHex, 'Ink'],
    ];
    swatches.forEach(([hex, lbl], idx) => {
      const sx = rx + idx * 74;
      const sy = 194;
      roundRectPath(ctx, sx, sy, 64, 64, 12);
      ctx.fillStyle = hex; ctx.fill();
      ctx.strokeStyle = 'rgba(128,128,128,0.35)'; ctx.lineWidth = 1; ctx.stroke();
      ctx.fillStyle = mutHex;
      ctx.font = '500 10.5px sans-serif';
      ctx.fillText(lbl, sx + 2, sy + 82);
      ctx.font = '500 10px monospace';
      ctx.fillText(hex.toUpperCase(), sx + 2, sy + 96);
    });

    // Bottom instruction badge
    roundRectPath(ctx, rx, 336, 444, 72, 14);
    ctx.fillStyle = surfHex; ctx.fill();
    ctx.strokeStyle = 'rgba(128,128,128,0.28)'; ctx.lineWidth = 1; ctx.stroke();
    ctx.fillStyle = txtHex;
    ctx.font = '600 13px sans-serif';
    ctx.fillText('Drag & drop this PNG onto Modesty Theme Studio', rx + 18, 366);
    ctx.fillStyle = mutHex;
    ctx.font = '400 12px sans-serif';
    ctx.fillText('Full .modesty-theme.json payload is embedded in PNG metadata.', rx + 18, 389);

    const rawBlob = await new Promise((resolve) => cv.toBlob(resolve, 'image/png'));
    const rawBuf = await rawBlob.arrayBuffer();
    const withChunk = injectPngTextChunk(new Uint8Array(rawBuf), 'ModestyTheme', cleanJsonText);
    return new Blob([withChunk], { type: 'image/png' });
  }

  // ── 2. Omarchy Desktop colors.toml Generator (28-Key Spec) ─────────────────
  function buildOmarchyColorsToml(doc) {
    const c = doc.colors;
    const isLight = Boolean(doc.flags && doc.flags.isLight);
    const bg = toHex6(parseHex(c.background));
    const darkBg = toHex6(parseHex(c.backgroundDeep));
    const darkerBg = isLight ? darken(darkBg, 0.08) : darken(darkBg, 0.35);
    const lighterBg = toHex6(parseHex(c.surface));
    const fg = toHex6(parseHex(c.textPrimary));
    const darkFg = toHex6(parseHex(c.textTertiary));
    const lightFg = toHex6(parseHex(c.textSecondary));
    const brightFg = isLight ? darken(fg, 0.15) : brighten(fg, 0.12);
    const accent = toHex6(parseHex(c.accent));
    const selection = toHex6(parseHex(c.bubbleMine));
    const muted = toHex6(parseHex(c.surfaceMuted));

    const red = toHex6(parseHex(c.error));
    const yellow = toHex6(parseHex(c.warning));
    const green = toHex6(parseHex(c.success));
    const cyan = toHex6(parseHex(c.tir));
    const blue = toHex6(parseHex(c.secondary));
    const orange = toHex6(mixColor(c.error, c.warning, 0.52));
    const magenta = toHex6(mixColor(c.error, c.secondary, 0.45));
    const brown = toHex6(mixColor(c.warning, c.background, 0.42));

    const lift = (hex) => (isLight ? darken(hex, 0.10) : brighten(hex, 0.18));

    return [
      `# Generated by Modesty Theme Studio (${doc.name || 'Custom Theme'})`,
      `mode = "${isLight ? 'light' : 'dark'}"`,
      '',
      `accent = "${accent}"`,
      `selection = "${selection}"`,
      `muted = "${muted}"`,
      '',
      `background = "${bg}"`,
      `dark_background = "${darkBg}"`,
      `darker_background = "${darkerBg}"`,
      `lighter_background = "${lighterBg}"`,
      '',
      `foreground = "${fg}"`,
      `dark_foreground = "${darkFg}"`,
      `light_foreground = "${lightFg}"`,
      `bright_foreground = "${brightFg}"`,
      '',
      `red = "${red}"`,
      `yellow = "${yellow}"`,
      `orange = "${orange}"`,
      `green = "${green}"`,
      `cyan = "${cyan}"`,
      `blue = "${blue}"`,
      `magenta = "${magenta}"`,
      `brown = "${brown}"`,
      '',
      `bright_red = "${lift(red)}"`,
      `bright_yellow = "${lift(yellow)}"`,
      `bright_green = "${lift(green)}"`,
      `bright_cyan = "${lift(cyan)}"`,
      `bright_blue = "${lift(blue)}"`,
      `bright_magenta = "${lift(magenta)}"`,
      '',
    ].join('\n');
  }

  // ── 3. Circadian Day ↔ Night Auto-Morph Engine ─────────────────────────────
  // Returns 0.0 (full night) .. 1.0 (full day) with smooth 2-hour twilight ramps.
  function computeCircadianFactor(hourFloat, sunriseHour = 7, sunsetHour = 19) {
    const h = ((Number(hourFloat) % 24) + 24) % 24;
    const ramp = 1.5;
    if (h < sunriseHour - ramp || h > sunsetHour + ramp) return 0;
    if (h > sunriseHour + ramp && h < sunsetHour - ramp) return 1;
    if (h <= sunriseHour + ramp) {
      const t = (h - (sunriseHour - ramp)) / (2 * ramp);
      return 0.5 - 0.5 * Math.cos(Math.PI * t);
    }
    const t = (h - (sunsetHour - ramp)) / (2 * ramp);
    return 0.5 + 0.5 * Math.cos(Math.PI * t);
  }

  function interpolateThemes(nightDoc, dayDoc, dayWeight) {
    const t = Math.max(0, Math.min(1, Number(dayWeight)));
    const base = JSON.parse(JSON.stringify(t >= 0.5 ? dayDoc : nightDoc));
    const outColors = {};
    for (const key of Object.keys(nightDoc.colors)) {
      const nHex = nightDoc.colors[key];
      const dHex = (dayDoc.colors && dayDoc.colors[key]) || nHex;
      outColors[key] = toAarrggbb(mixColor(nHex, dHex, t));
    }
    base.colors = outColors;
    base.flags = { ...(base.flags || {}), isLight: t >= 0.52 };

    if (base.background && base.background.type === 'solid') {
      base.background.color = outColors.background;
    } else if (base.background && (base.background.type === 'gradient' || base.background.type === 'pattern')) {
      const nStops = (nightDoc.background && nightDoc.background.colors) || [nightDoc.colors.background, nightDoc.colors.backgroundDeep];
      const dStops = (dayDoc.background && dayDoc.background.colors) || [dayDoc.colors.background, dayDoc.colors.backgroundDeep];
      base.background.colors = [
        toAarrggbb(mixColor(nStops[0], dStops[0], t)),
        toAarrggbb(mixColor(nStops[nStops.length - 1], dStops[dStops.length - 1], t)),
      ];
      if (base.background.type === 'pattern') {
        const nP = (nightDoc.background && nightDoc.background.patternColor) || nightDoc.colors.accent;
        const dP = (dayDoc.background && dayDoc.background.patternColor) || dayDoc.colors.accent;
        base.background.patternColor = toAarrggbb(mixColor(nP, dP, t));
      }
    }
    return base;
  }

  // ── 4. Local AI "Describe a Vibe" Co-Pilot (100% Local + Offline Fallback) ─
  const VIBE_KEYWORDS = [
    { re: /tokyo|ramen|cyber|neon|blade|night\s*city|vapor/i, r: { name: 'Tokyo Rain 2AM', x: 0.16, y: 0.12, hue: 332, vib: 0.92, harmony: 'complementary', mode: 'shader', kind: 'aurora', font: 'tech', corner: 'soft', glass: 0.25 } },
    { re: /nasa|apollo|mission|space|cosmos|galaxy|nebula|star/i, r: { name: 'Apollo Telemetry', x: 0.20, y: 0.08, hue: 205, vib: 0.84, harmony: 'analogous', mode: 'shader', kind: 'nebula', font: 'tech', corner: 'sharp', glass: 0.18 } },
    { re: /gundam|barbatos|mecha|iron|steel|hangar/i, r: { name: 'Iron Hangar', x: 0.22, y: 0.18, hue: 44, vib: 0.88, harmony: 'complementary', mode: 'fractal', kind: 'julia', font: 'tech', corner: 'soft', glass: 0.15 } },
    { re: /ocean|water|pool|glass|aqua|lagoon|reef|sea/i, r: { name: 'Liquid Lagoon', x: 0.12, y: 0.22, hue: 184, vib: 0.86, harmony: 'analogous', mode: 'shader', kind: 'caustics', font: 'native', corner: 'rounded', glass: 0.35 } },
    { re: /forest|moss|botanical|greenhouse|fern|sage|matcha|garden/i, r: { name: 'Mossy Greenhouse', x: 0.64, y: 0.78, hue: 132, vib: 0.62, harmony: 'analogous', mode: 'fractal', kind: 'barnsley', font: 'botanical', corner: 'rounded', glass: 0.12 } },
    { re: /sakura|cherry|blossom|rose|peach|blush|pastel/i, r: { name: 'Sakura Morning', x: 0.72, y: 0.84, hue: 342, vib: 0.68, harmony: 'analogous', mode: 'pattern', kind: 'petals', font: 'editorial', corner: 'rounded', glass: 0.15 } },
    { re: /coffee|espresso|library|autumn|amber|whiskey|wood|warm|cozy/i, r: { name: 'Espresso Study', x: 0.86, y: 0.22, hue: 28, vib: 0.76, harmony: 'analogous', mode: 'pattern', kind: 'contour', font: 'botanical', corner: 'soft', glass: 0.10 } },
    { re: /paper|parchment|journal|book|minimal|clean|daylight|sun/i, r: { name: 'Sunlit Folio', x: 0.68, y: 0.90, hue: 16, vib: 0.64, harmony: 'balanced', mode: 'pattern', kind: 'contour', font: 'editorial', corner: 'soft', glass: 0.0 } },
    { re: /matrix|hacker|terminal|circuit|pcb|chip|code/i, r: { name: 'Signal Matrix', x: 0.24, y: 0.05, hue: 148, vib: 0.90, harmony: 'monochrome', mode: 'pattern', kind: 'circuit', font: 'tech', corner: 'sharp', glass: 0.12 } },
    { re: /mercury|chrome|liquid|metal|silver|minimal\s*dark|oled/i, r: { name: 'Liquid Mercury', x: 0.35, y: 0.04, hue: 215, vib: 0.74, harmony: 'monochrome', mode: 'shader', kind: 'metaballs', font: 'native', corner: 'pill', glass: 0.30 } },
    { re: /sunset|desert|dune|mars|crimson|lava|fire|volcano/i, r: { name: 'Crimson Dune', x: 0.88, y: 0.18, hue: 14, vib: 0.90, harmony: 'analogous', mode: 'fractal', kind: 'burningShip', font: 'tech', corner: 'soft', glass: 0.15 } },
    { re: /arctic|ice|snow|crystal|winter|frost|nord/i, r: { name: 'Arctic Crystal', x: 0.08, y: 0.24, hue: 198, vib: 0.72, harmony: 'analogous', mode: 'fractal', kind: 'koch', font: 'accessible', corner: 'soft', glass: 0.28 } },
    { re: /aurora|northern|borealis|magic|dream|lavender|violet/i, r: { name: 'Borealis Dream', x: 0.18, y: 0.16, hue: 268, vib: 0.86, harmony: 'triadic', mode: 'shader', kind: 'aurora', font: 'editorial', corner: 'rounded', glass: 0.26 } },
  ];

  function interpretVibeOffline(prompt) {
    const clean = String(prompt || '').trim();
    for (const entry of VIBE_KEYWORDS) {
      if (entry.re.test(clean)) {
        const title = clean.length <= 24 ? clean.replace(/\b\w/g, (m) => m.toUpperCase()) : entry.r.name;
        return { ...entry.r, name: title, source: 'instant' };
      }
    }
    // Deterministic hash from prompt words so any custom prompt gives a unique, coherent vibe
    let h = 2166136261;
    for (let i = 0; i < clean.length; i++) { h ^= clean.charCodeAt(i); h = Math.imul(h, 16777619); }
    const u = (shift) => ((h >>> shift) & 255) / 255;
    const isLight = /\b(light|bright|day|white|paper|cream|morning|snow|pastel|soft)\b/i.test(clean);
    const modes = [
      ['shader', 'aurora'], ['shader', 'caustics'], ['shader', 'metaballs'], ['shader', 'nebula'],
      ['fractal', 'julia'], ['fractal', 'mandelbrot'], ['fractal', 'koch'], ['pattern', 'contour'],
    ];
    const pick = modes[Math.abs(h) % modes.length];
    return {
      name: clean ? clean.slice(0, 24).replace(/\b\w/g, (m) => m.toUpperCase()) : 'Custom Vibe',
      x: Number((0.12 + u(0) * 0.76).toFixed(2)),
      y: isLight ? Number((0.72 + u(8) * 0.22).toFixed(2)) : Number((0.06 + u(8) * 0.36).toFixed(2)),
      hue: Math.round(u(16) * 360),
      vib: Number((0.62 + u(24) * 0.30).toFixed(2)),
      harmony: ['balanced', 'analogous', 'complementary', 'triadic'][Math.abs(h >> 4) % 4],
      mode: pick[0],
      kind: pick[1],
      font: ['tech', 'editorial', 'botanical', 'accessible'][Math.abs(h >> 6) % 4],
      corner: ['sharp', 'soft', 'rounded'][Math.abs(h >> 9) % 3],
      glass: Number((0.12 + u(12) * 0.22).toFixed(2)),
      source: 'instant',
    };
  }

  async function generateVibeRecipe(prompt, gatewayFetch) {
    const fallback = interpretVibeOffline(prompt);
    if (!prompt || typeof gatewayFetch !== 'function') return fallback;
    try {
      const ctrl = new AbortController();
      const timer = setTimeout(() => ctrl.abort(), 5500);
      const sys = 'Output ONLY compact JSON (no markdown) for a UI theme vibe: {"name":"2-3 words","x":0..1 (0=cool,1=warm),"y":0..1 (0=OLED dark,0.3=charcoal,0.85=paper light),"hue":0..360,"vib":0.3..0.95,"harmony":"balanced|analogous|complementary|triadic|monochrome","mode":"shader|fractal|pattern","kind":"aurora|caustics|metaballs|nebula|julia|mandelbrot|burningShip|newton|koch|fractalTree|barnsley|contour|waves|hex|circuit|stars|petals","font":"tech|editorial|botanical|accessible|native","corner":"sharp|soft|rounded|pill","glass":0..0.45}';
      const res = await gatewayFetch('/v1/chat/completions', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        signal: ctrl.signal,
        body: JSON.stringify({
          model: 'auto',
          stream: false,
          temperature: 0.65,
          max_tokens: 180,
          messages: [
            { role: 'system', content: sys },
            { role: 'user', content: `Design a theme vibe for: ${prompt}` },
          ],
        }),
      });
      clearTimeout(timer);
      if (!res.ok) return fallback;
      const data = await res.json();
      const text = data && data.choices && data.choices[0] && data.choices[0].message && data.choices[0].message.content;
      if (!text) return fallback;
      const match = String(text).match(/\{[\s\S]*\}/);
      if (!match) return fallback;
      const parsed = JSON.parse(match[0]);
      return {
        ...fallback,
        ...parsed,
        x: Math.max(0, Math.min(1, Number(parsed.x ?? fallback.x))),
        y: Math.max(0, Math.min(1, Number(parsed.y ?? fallback.y))),
        hue: ((Number(parsed.hue ?? fallback.hue) % 360) + 360) % 360,
        vib: Math.max(0.25, Math.min(1, Number(parsed.vib ?? fallback.vib))),
        glass: Math.max(0, Math.min(0.6, Number(parsed.glass ?? fallback.glass))),
        source: 'local-ai',
      };
    } catch {
      return fallback;
    }
  }

  window.ThemeCartridge = {
    buildCartridgePngBlob,
    decodeCartridgePng,
    buildOmarchyColorsToml,
    computeCircadianFactor,
    interpolateThemes,
    interpretVibeOffline,
    generateVibeRecipe,
  };
})();
