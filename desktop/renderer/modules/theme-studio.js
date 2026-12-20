/* Modesty Theme Studio — Schema v1 (*.modesty-theme.json) compatible with Modesty iOS & Android.
 * Features:
 *   - 27 color tokens across 7 human groups + WCAG 2.1 AA 16-pair contrast validator & auto-nudge
 *   - 4 background types: solid, gradient, pattern (17 classic + 10 fractal motifs), image (cover/contain/tile + dim)
 *   - Shape (corner + buttonStyle), Typography (6 bundled fonts, scale, line spacing), Effects (glass, shadow, animation, density)
 *   - Live Phone & Desktop miniature preview rendered from draft tokens at 60fps
 *   - My Themes library (create, save, apply live to desktop, rename, duplicate, delete, revert, import/export)
 *   - Send to Phone (gateway /api/themes sync + scannable QR code + direct .modesty-theme.json download)
 */
(() => {
  'use strict';

  const LIB_KEY = 'modesty_custom_themes_v1';
  const ACTIVE_KEY = 'modesty_active_custom_theme_id';
  const PREV_KEY = 'modesty_prev_theme_snapshot';
  const IMG_STORE_KEY = 'modesty_custom_theme_imgs_v1';

  const BUNDLED_FONTS = [
    'Chakra Petch',
    'Fraunces',
    'Nunito',
    'Lora',
    'Karla',
    'Atkinson Hyperlegible',
  ];

  const FONT_CSS_MAP = {
    'Chakra Petch': '"Chakra Petch", "Inter", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif',
    'Fraunces': '"Fraunces", Georgia, "Times New Roman", serif',
    'Nunito': '"Nunito", "Chakra Petch", -apple-system, sans-serif',
    'Lora': '"Lora", Georgia, "Times New Roman", serif',
    'Karla': '"Karla", "Chakra Petch", -apple-system, sans-serif',
    'Atkinson Hyperlegible': '"Atkinson Hyperlegible", "Chakra Petch", -apple-system, sans-serif',
    'System Monospaced': 'var(--font-mono)',
  };

  const COLOR_GROUPS = [
    {
      title: 'Backgrounds',
      tokens: [
        ['background', 'Background'],
        ['backgroundDeep', 'Background (deep)'],
        ['surface', 'Surface'],
        ['surfaceMuted', 'Surface (muted)'],
      ],
    },
    {
      title: 'Chat Bubbles',
      tokens: [
        ['bubbleMine', 'My bubble'],
        ['bubbleMineText', 'My bubble text'],
        ['bubbleTheirs', 'Their bubble'],
        ['bubbleAgent', 'Agent bubble'],
      ],
    },
    {
      title: 'Text',
      tokens: [
        ['textPrimary', 'Primary text'],
        ['textSecondary', 'Secondary text'],
        ['textTertiary', 'Muted text'],
      ],
    },
    {
      title: 'Accents & Lines',
      tokens: [
        ['accent', 'Accent'],
        ['onAccent', 'Text on accent'],
        ['secondary', 'Secondary accent'],
        ['tir', 'Live activity'],
        ['border', 'Border'],
        ['borderStrong', 'Border (strong)'],
      ],
    },
    {
      title: 'Code & Status',
      tokens: [
        ['codeBackground', 'Code background'],
        ['codeForeground', 'Code accent'],
        ['codeText', 'Code text'],
        ['link', 'Links'],
        ['success', 'Success'],
        ['warning', 'Warning'],
        ['error', 'Error'],
      ],
    },
    {
      title: 'Stop Button & Overlay',
      tokens: [
        ['stopFill', 'Stop button'],
        ['stopGlyph', 'Stop symbol'],
        ['scrim', 'Overlay scrim'],
      ],
    },
  ];

  const CLASSIC_MOTIFS = [
    ['contour', 'Contour'], ['spiral', 'Spiral'], ['stars', 'Stars'], ['waves', 'Waves'],
    ['diamonds', 'Diamonds'], ['rings', 'Rings'], ['sparkle', 'Sparkle'], ['dots', 'Dots'],
    ['petals', 'Petals'], ['circuit', 'Circuit'], ['grid', 'Grid'], ['blueprint', 'Blueprint'],
    ['stripes', 'Stripes'], ['scanlines', 'Scanlines'], ['leaves', 'Leaves'], ['rays', 'Rays'],
    ['hex', 'Hex'],
  ];

  const FRACTAL_MOTIFS = [
    ['mandelbrot', 'Mandelbrot'], ['julia', 'Julia Set'], ['burningShip', 'Burning Ship'],
    ['tricorn', 'Tricorn'], ['newton', 'Newton Fractal'], ['barnsley', 'Barnsley Fern'],
    ['sierpinski', 'Sierpinski'], ['koch', 'Koch Snowflake'], ['fractalTree', 'Fractal Tree'],
    ['apollonian', 'Apollonian'],
  ];

  const BUILTIN_BASES = [
    {
      schemaVersion: 1, id: 'builtin-dark', name: 'Nocturne', baseTheme: 'dark',
      colors: {
        background: '#FF2A2827', backgroundDeep: '#FF1E1C1B', surface: '#FF34312F', surfaceMuted: '#FF3F3C3A',
        bubbleMine: '#FF2B2A2B', bubbleMineText: '#FFF2EEE6', bubbleTheirs: '#FF34312F', bubbleAgent: '#FF3F3C3A',
        textPrimary: '#FFECE8E0', textSecondary: '#FFBCB8B1', textTertiary: '#FFA29E98',
        border: '#1CECE8E0', borderStrong: '#38ECE8E0',
        accent: '#FFFF7260', onAccent: '#FF181514', secondary: '#FF6CF2EA', tir: '#FF6CF2EA', link: '#FF6CF2EA',
        codeBackground: '#FF161514', codeForeground: '#FF6CF2EA', codeText: '#FFE8E4DB',
        success: '#FF6CF2EA', warning: '#FFEAB367', error: '#FFFF7260',
        stopFill: '#FFFF7260', stopGlyph: '#FF181514', scrim: '#80000000',
      },
      background: { type: 'gradient', colors: ['#FF2D2B29', '#FF2A2827', '#FF242221'], direction: 'vertical' },
      shape: { corner: 'soft', buttonStyle: 'filled' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: false, isInstrument: false, isNative: false, emblem: 'mouse' },
    },
    {
      schemaVersion: 1, id: 'builtin-light', name: 'Paper', baseTheme: 'light',
      colors: {
        background: '#FFEDE9DF', backgroundDeep: '#FFE2DDD1', surface: '#FFF6F3EC', surfaceMuted: '#FFE7E2D6',
        bubbleMine: '#FF22201E', bubbleMineText: '#FFF6F3EC', bubbleTheirs: '#FFF6F3EC', bubbleAgent: '#FFE7E2D6',
        textPrimary: '#FF1C1A17', textSecondary: '#FF544F47', textTertiary: '#FF6E685E',
        border: '#1F1C1A17', borderStrong: '#381C1A17',
        accent: '#FFBA3022', onAccent: '#FFFFFFFF', secondary: '#FF0F766E', tir: '#FF0F766E', link: '#FFBA3022',
        codeBackground: '#FFE4DFD3', codeForeground: '#FF0F766E', codeText: '#FF1C1A17',
        success: '#FF157347', warning: '#FF9A5B00', error: '#FFBA3022',
        stopFill: '#FFBA3022', stopGlyph: '#FFFFFFFF', scrim: '#59000000',
      },
      background: { type: 'solid', color: '#FFEDE9DF' },
      shape: { corner: 'soft', buttonStyle: 'filled' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'none', animation: 'full', density: 'cozy' },
      flags: { isLight: true, isInstrument: false, isNative: false, emblem: 'mouse' },
    },
    {
      schemaVersion: 1, id: 'builtin-instrument', name: 'Instrument', baseTheme: 'instrument',
      colors: {
        background: '#FFDFDED9', backgroundDeep: '#FFD3D2CC', surface: '#FFEEEDE8', surfaceMuted: '#FFE5E4DE',
        bubbleMine: '#FF1E1E1C', bubbleMineText: '#FFF4F3EE', bubbleTheirs: '#FFEEEDE8', bubbleAgent: '#FFE5E4DE',
        textPrimary: '#FF161614', textSecondary: '#FF4B4A46', textTertiary: '#FF666560',
        border: '#24161614', borderStrong: '#40161614',
        accent: '#FFB0320E', onAccent: '#FFFFFFFF', secondary: '#FF0E7C7B', tir: '#FF0E7C7B', link: '#FFB0320E',
        codeBackground: '#FFD5D4CE', codeForeground: '#FF0E7C7B', codeText: '#FF161614',
        success: '#FF0E7C7B', warning: '#FF8F5D00', error: '#FFB0320E',
        stopFill: '#FFB0320E', stopGlyph: '#FFFFFFFF', scrim: '#59000000',
      },
      background: { type: 'solid', color: '#FFDFDED9' },
      shape: { corner: 'sharp', buttonStyle: 'keycap' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: true, isInstrument: true, isNative: false, emblem: 'mouse' },
    },
    {
      schemaVersion: 1, id: 'builtin-rose', name: 'Rose', baseTheme: 'rose',
      colors: {
        background: '#FFFAF3EC', backgroundDeep: '#FFF1E2D8', surface: '#FFFFF9F4', surfaceMuted: '#FFF7E9E1',
        bubbleMine: '#FFB03060', bubbleMineText: '#FFFFFFFF', bubbleTheirs: '#FFFFF9F4', bubbleAgent: '#FFF7E9E1',
        textPrimary: '#FF4A2C36', textSecondary: '#FF7A5560', textTertiary: '#FF7D5A66',
        border: '#1A4A2C36', borderStrong: '#334A2C36',
        accent: '#FFB03060', onAccent: '#FFFFFFFF', secondary: '#FFA34A68', tir: '#FF9C3D66', link: '#FFB03060',
        codeBackground: '#FFF4E5DC', codeForeground: '#FF9C3D66', codeText: '#FF4A2C36',
        success: '#FF2D7A56', warning: '#FF9C5E14', error: '#FFB03060',
        stopFill: '#FFB03060', stopGlyph: '#FFFFFFFF', scrim: '#59000000',
      },
      background: { type: 'solid', color: '#FFFAF3EC' },
      shape: { corner: 'rounded', buttonStyle: 'filled' },
      typography: { headingFont: 'Fraunces', bodyFont: 'Nunito', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'relaxed' },
      effects: { glass: 0.0, shadow: 'none', animation: 'full', density: 'cozy' },
      flags: { isLight: true, isInstrument: false, isNative: false, emblem: 'mouse' },
    },
    {
      schemaVersion: 1, id: 'builtin-sage', name: 'Sage', baseTheme: 'sage',
      colors: {
        background: '#FFF6F5EC', backgroundDeep: '#FFEAE8DC', surface: '#FFFCFBF4', surfaceMuted: '#FFEFECE0',
        bubbleMine: '#FF43703F', bubbleMineText: '#FFFFFFFF', bubbleTheirs: '#FFFCFBF4', bubbleAgent: '#FFEFECE0',
        textPrimary: '#FF2E3B2C', textSecondary: '#FF546350', textTertiary: '#FF5D6C59',
        border: '#1A2E3B2C', borderStrong: '#332E3B2C',
        accent: '#FF43703F', onAccent: '#FFFFFFFF', secondary: '#FF4F7B4B', tir: '#FF43703F', link: '#FF43703F',
        codeBackground: '#FFECEAE0', codeForeground: '#FF43703F', codeText: '#FF2E3B2C',
        success: '#FF2F7040', warning: '#FF8A5D10', error: '#FFA9352B',
        stopFill: '#FFA9352B', stopGlyph: '#FFFFFFFF', scrim: '#59000000',
      },
      background: { type: 'solid', color: '#FFF6F5EC' },
      shape: { corner: 'rounded', buttonStyle: 'filled' },
      typography: { headingFont: 'Lora', bodyFont: 'Karla', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'relaxed' },
      effects: { glass: 0.0, shadow: 'none', animation: 'full', density: 'cozy' },
      flags: { isLight: true, isInstrument: false, isNative: false, emblem: 'mouse' },
    },
    {
      schemaVersion: 1, id: 'builtin-classicLight', name: 'Classic Light', baseTheme: 'classicLight',
      colors: {
        background: '#FFFFFFFF', backgroundDeep: '#FFF2F5FA', surface: '#FFF7F9FC', surfaceMuted: '#FFEDF1F7',
        bubbleMine: '#FF123F73', bubbleMineText: '#FFFFFFFF', bubbleTheirs: '#FFF7F9FC', bubbleAgent: '#FFEDF1F7',
        textPrimary: '#FF0F2447', textSecondary: '#FF364E70', textTertiary: '#FF4A607D',
        border: '#210F2447', borderStrong: '#3D0F2447',
        accent: '#FF123F73', onAccent: '#FFFFFFFF', secondary: '#FF1E5AA8', tir: '#FF123F73', link: '#FF123F73',
        codeBackground: '#FFEEF2F8', codeForeground: '#FF123F73', codeText: '#FF0F2447',
        success: '#FF116B3E', warning: '#FF8D5500', error: '#FFB42318',
        stopFill: '#FFB42318', stopGlyph: '#FFFFFFFF', scrim: '#59000000',
      },
      background: { type: 'solid', color: '#FFFFFFFF' },
      shape: { corner: 'soft', buttonStyle: 'filled' },
      typography: { headingFont: 'Atkinson Hyperlegible', bodyFont: 'Atkinson Hyperlegible', monoFont: 'System Monospaced', sizeScale: 'xl', lineSpacing: 'relaxed' },
      effects: { glass: 0.0, shadow: 'none', animation: 'reduced', density: 'spacious' },
      flags: { isLight: true, isInstrument: false, isNative: false, emblem: 'mouse' },
    },
    {
      schemaVersion: 1, id: 'builtin-native', name: 'Native OLED', baseTheme: 'native',
      colors: {
        background: '#FF000000', backgroundDeep: '#FF000000', surface: '#FF121214', surfaceMuted: '#FF1C1C1F',
        bubbleMine: '#FF1B2B44', bubbleMineText: '#FFFFFFFF', bubbleTheirs: '#FF121214', bubbleAgent: '#FF1C1C1F',
        textPrimary: '#FFFFFFFF', textSecondary: '#FFB3B3BC', textTertiary: '#FF8E8E98',
        border: '#24FFFFFF', borderStrong: '#40FFFFFF',
        accent: '#FF409CFF', onAccent: '#FF000000', secondary: '#FF64D2FF', tir: '#FF64D2FF', link: '#FF64D2FF',
        codeBackground: '#FF0D0D10', codeForeground: '#FF64D2FF', codeText: '#FFF2F2F7',
        success: '#FF30D158', warning: '#FFFFD60A', error: '#FFFF453A',
        stopFill: '#FFFF453A', stopGlyph: '#FFFFFFFF', scrim: '#A6000000',
      },
      background: { type: 'solid', color: '#FF000000' },
      shape: { corner: 'soft', buttonStyle: 'filled' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'none', animation: 'full', density: 'cozy' },
      flags: { isLight: false, isInstrument: false, isNative: true, emblem: 'mouse' },
    },
    {
      schemaVersion: 1, id: 'builtin-barbatos', name: 'Barbatos', baseTheme: 'barbatos',
      colors: {
        background: '#FF13161D', backgroundDeep: '#FF0C0E14', surface: '#FF1B1F29', surfaceMuted: '#FF232836',
        bubbleMine: '#FF262B3A', bubbleMineText: '#FFF3F1EA', bubbleTheirs: '#FF1B1F29', bubbleAgent: '#FF232836',
        textPrimary: '#FFF0EDE4', textSecondary: '#FFB5BAC7', textTertiary: '#FF8D94A6',
        border: '#21F0EDE4', borderStrong: '#3DF0EDE4',
        accent: '#FFE8B931', onAccent: '#FF111318', secondary: '#FF5CB8FF', tir: '#FF5CB8FF', link: '#FFE8B931',
        codeBackground: '#FF0E1016', codeForeground: '#FF5CB8FF', codeText: '#FFEAE6DC',
        success: '#FF4ADE80', warning: '#FFE8B931', error: '#FFFF5C5C',
        stopFill: '#FFFF5C5C', stopGlyph: '#FF111318', scrim: '#80000000',
      },
      background: { type: 'gradient', colors: ['#FF181C26', '#FF13161D', '#FF0C0E14'], direction: 'diagonal' },
      shape: { corner: 'sharp', buttonStyle: 'outlined' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'deep', animation: 'full', density: 'cozy' },
      flags: { isLight: false, isInstrument: false, isNative: false, emblem: 'barbatos' },
    },
    {
      schemaVersion: 1, id: 'builtin-tekkadan', name: 'Tekkadan', baseTheme: 'tekkadan',
      colors: {
        background: '#FF171211', backgroundDeep: '#FF0F0B0A', surface: '#FF221A18', surfaceMuted: '#FF2D221F',
        bubbleMine: '#FF36211D', bubbleMineText: '#FFF5EFEA', bubbleTheirs: '#FF221A18', bubbleAgent: '#FF2D221F',
        textPrimary: '#FFF2ECE6', textSecondary: '#FFC4B5AC', textTertiary: '#FFA29086',
        border: '#24F2ECE6', borderStrong: '#40F2ECE6',
        accent: '#FFF46252', onAccent: '#FF140D0C', secondary: '#FFEAB367', tir: '#FFEAB367', link: '#FFF46252',
        codeBackground: '#FF100C0B', codeForeground: '#FFEAB367', codeText: '#FFEDE6DF',
        success: '#FF5AD49A', warning: '#FFEAB367', error: '#FFF46252',
        stopFill: '#FFF46252', stopGlyph: '#FF140D0C', scrim: '#80000000',
      },
      background: { type: 'gradient', colors: ['#FF201614', '#FF171211', '#FF100B0A'], direction: 'vertical' },
      shape: { corner: 'sharp', buttonStyle: 'filled' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: false, isInstrument: false, isNative: false, emblem: 'tekkadan' },
    },
  ];

  // ── Color & WCAG 2.1 AA Engine (mirrors CustomThemeCore.swift) ──────────

  function parseHex(hex) {
    let s = String(hex || '').trim();
    if (!s.startsWith('#')) return null;
    s = s.slice(1);
    if (s.length === 6) s = 'FF' + s;
    if (s.length !== 8 || !/^[0-9a-fA-F]{8}$/.test(s)) return null;
    const v = parseInt(s, 16);
    return {
      a: ((v >>> 24) & 255) / 255,
      r: ((v >>> 16) & 255) / 255,
      g: ((v >>> 8) & 255) / 255,
      b: (v & 255) / 255,
    };
  }

  function toHex8(c) {
    const b = (x) => Math.max(0, Math.min(255, Math.round(x * 255))).toString(16).padStart(2, '0').toUpperCase();
    return `#${b(c.a ?? 1)}${b(c.r)}${b(c.g)}${b(c.b)}`;
  }

  function toHex6(hex) {
    const c = parseHex(hex);
    if (!c) return '#000000';
    const b = (x) => Math.max(0, Math.min(255, Math.round(x * 255))).toString(16).padStart(2, '0');
    return `#${b(c.r)}${b(c.g)}${b(c.b)}`;
  }

  function toCssRgba(hex) {
    const c = parseHex(hex);
    if (!c) return 'transparent';
    const r = Math.round(c.r * 255), g = Math.round(c.g * 255), b = Math.round(c.b * 255);
    return c.a >= 0.996 ? `rgb(${r}, ${g}, ${b})` : `rgba(${r}, ${g}, ${b}, ${c.a.toFixed(3)})`;
  }

  function withAlpha(hex6or8, alpha01) {
    const c = parseHex(hex6or8) || { r: 0.5, g: 0.5, b: 0.5, a: 1 };
    return toHex8({ ...c, a: Math.max(0, Math.min(1, alpha01)) });
  }

  function luminance(c) {
    const lin = (x) => (x <= 0.03928 ? x / 12.92 : Math.pow((x + 0.055) / 1.055, 2.4));
    return 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b);
  }

  function composite(fg, bg) {
    return {
      r: fg.r * fg.a + bg.r * (1 - fg.a),
      g: fg.g * fg.a + bg.g * (1 - fg.a),
      b: fg.b * fg.a + bg.b * (1 - fg.a),
      a: 1,
    };
  }

  function contrastRatio(fg, bg) {
    const l1 = luminance(fg), l2 = luminance(bg);
    return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
  }

  function blend(a, b, t) {
    return { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: a.a };
  }

  function nudgeContrast(fg, bg, minRatio = 4.5) {
    if (contrastRatio(fg, bg) >= minRatio) return fg;
    const white = { r: 1, g: 1, b: 1, a: 1 };
    const black = { r: 0, g: 0, b: 0, a: 1 };
    const target = contrastRatio(white, bg) > contrastRatio(black, bg) ? white : black;
    let lo = 0, hi = 1;
    for (let i = 0; i < 24; i++) {
      const mid = (lo + hi) / 2;
      if (contrastRatio(blend(fg, target, mid), bg) >= minRatio) hi = mid;
      else lo = mid;
    }
    return { ...blend(fg, target, hi), a: fg.a };
  }

  const CONTRAST_PAIRS = [
    ['textPrimary', 'background'], ['textPrimary', 'surface'],
    ['textSecondary', 'background'], ['textSecondary', 'surface'],
    ['textTertiary', 'background'], ['bubbleMineText', 'bubbleMine'],
    ['textPrimary', 'bubbleTheirs'], ['textPrimary', 'bubbleAgent'],
    ['onAccent', 'accent'], ['stopGlyph', 'stopFill'],
    ['codeText', 'codeBackground'], ['codeForeground', 'codeBackground'],
    ['link', 'background'], ['success', 'background'],
    ['error', 'background'], ['warning', 'background'],
  ];

  function validateTheme(input) {
    const doc = JSON.parse(JSON.stringify(input));
    const adjustments = [];
    const warnings = [];
    const baseBg = parseHex(doc.colors.background) || { r: 0.12, g: 0.12, b: 0.12, a: 1 };

    const bgCandidates = () => {
      if (doc.background.type === 'pattern' && Array.isArray(doc.background.colors) && doc.background.colors.length >= 2) {
        const motif = parseHex(doc.background.patternColor);
        const out = [];
        for (const h of doc.background.colors) {
          const s = parseHex(h);
          if (!s) continue;
          out.push(s);
          if (motif) out.push(composite(motif, s));
        }
        if (out.length) return out;
      }
      return [baseBg];
    };

    for (const [fgKey, bgKey] of CONTRAST_PAIRS) {
      const fgRaw = parseHex(doc.colors[fgKey]);
      if (!fgRaw) continue;
      let cands;
      if (bgKey === 'background') {
        cands = bgCandidates();
      } else {
        const rawBg = parseHex(doc.colors[bgKey]) || baseBg;
        cands = [rawBg.a < 1 ? composite(rawBg, baseBg) : rawBg];
      }
      let worstBg = cands[0];
      let worstFg = fgRaw.a < 1 ? composite(fgRaw, worstBg) : fgRaw;
      let worstRatio = contrastRatio(worstFg, worstBg);
      for (let i = 1; i < cands.length; i++) {
        const f = fgRaw.a < 1 ? composite(fgRaw, cands[i]) : fgRaw;
        const r = contrastRatio(f, cands[i]);
        if (r < worstRatio) { worstRatio = r; worstBg = cands[i]; worstFg = f; }
      }
      if (worstRatio < 4.5) {
        const fixed = nudgeContrast(worstFg, worstBg, 4.5);
        const outHex = toHex8(fgRaw.a < 1 ? { ...fixed, a: fgRaw.a } : fixed);
        adjustments.push({
          token: fgKey,
          from: doc.colors[fgKey],
          to: outHex,
          reason: `${fgKey} on ${bgKey} was ${worstRatio.toFixed(2)}:1 (< 4.5:1)`,
        });
        doc.colors[fgKey] = outHex;
      }
    }

    if (!BUNDLED_FONTS.includes(doc.typography.headingFont)) {
      warnings.push(`Heading font "${doc.typography.headingFont}" resolved to Chakra Petch`);
      doc.typography.headingFont = 'Chakra Petch';
    }
    if (!BUNDLED_FONTS.includes(doc.typography.bodyFont)) {
      warnings.push(`Body font "${doc.typography.bodyFont}" resolved to Chakra Petch`);
      doc.typography.bodyFont = 'Chakra Petch';
    }
    doc.effects.glass = Math.max(0, Math.min(1, Number(doc.effects.glass) || 0));
    return { document: doc, adjustments, warnings };
  }

  // ── Storage & Image Store ───────────────────────────────────────────────

  function loadLibrary() {
    try {
      const raw = JSON.parse(localStorage.getItem(LIB_KEY) || '[]');
      return Array.isArray(raw) ? raw.filter((d) => d && d.schemaVersion === 1 && d.id && d.colors) : [];
    } catch { return []; }
  }

  function saveLibrary(list) {
    try { localStorage.setItem(LIB_KEY, JSON.stringify(list)); } catch {}
  }

  function loadImgStore() {
    try { return JSON.parse(localStorage.getItem(IMG_STORE_KEY) || '{}') || {}; } catch { return {}; }
  }

  function saveImgAsset(ref, dataUrl) {
    const store = loadImgStore();
    store[ref] = dataUrl;
    try { localStorage.setItem(IMG_STORE_KEY, JSON.stringify(store)); } catch {}
  }

  function getImgAsset(ref) {
    return ref ? loadImgStore()[ref] || null : null;
  }

  // ── Procedural Canvas Background Engine (17 classic + 10 fractal motifs) ──

  const fractalCache = new Map();

  function renderFractalToCanvas(ctx, w, h, motif, colorHex) {
    const c = parseHex(colorHex) || { r: 0.4, g: 0.9, b: 0.85, a: 0.16 };
    const key = `${motif}:${w}x${h}:${toHex8(c)}`;
    let cached = fractalCache.get(key);
    if (!cached) {
      const off = document.createElement('canvas');
      off.width = Math.min(w, 220);
      off.height = Math.min(h, 220);
      const octx = off.getContext('2d');
      const ow = off.width, oh = off.height;
      const r8 = Math.round(c.r * 255), g8 = Math.round(c.g * 255), b8 = Math.round(c.b * 255);
      const baseAlpha = Math.max(0.06, Math.min(0.65, c.a || 0.18));

      if (['mandelbrot', 'julia', 'burningShip', 'tricorn', 'newton'].includes(motif)) {
        const img = octx.createImageData(ow, oh);
        const d = img.data;
        const maxIter = 28;
        for (let py = 0; py < oh; py++) {
          for (let px = 0; px < ow; px++) {
            const nx = (px / ow - 0.5) * 3.0;
            const ny = (py / oh - 0.5) * 3.0 * (oh / ow);
            let iter = 0;
            if (motif === 'newton') {
              let zr = nx, zi = ny;
              for (let k = 0; k < 18; k++) {
                const r2 = zr * zr, i2 = zi * zi;
                const d2 = (r2 + i2) * (r2 + i2) + 1e-6;
                const fr = zr * (r2 - 3 * i2) - 1;
                const fi = zi * (3 * r2 - i2);
                const dr = 3 * (r2 - i2);
                const di = 6 * zr * zi;
                const den = dr * dr + di * di + 1e-6;
                zr -= (fr * dr + fi * di) / den;
                zi -= (fi * dr - fr * di) / den;
                iter = k;
                if (fr * fr + fi * fi < 1e-3) break;
              }
              const v = (iter / 18);
              const idx = (py * ow + px) * 4;
              d[idx] = r8; d[idx + 1] = g8; d[idx + 2] = b8;
              d[idx + 3] = Math.round(v * baseAlpha * 255);
              continue;
            }
            let zr = motif === 'julia' ? nx * 0.85 : 0;
            let zi = motif === 'julia' ? ny * 0.85 : 0;
            const cr = motif === 'julia' ? -0.7269 : (nx - 0.5);
            const ci = motif === 'julia' ? 0.1889 : ny;
            while (zr * zr + zi * zi <= 4 && iter < maxIter) {
              let nr, ni;
              if (motif === 'burningShip') {
                const azr = Math.abs(zr), azi = Math.abs(zi);
                nr = azr * azr - azi * azi + cr;
                ni = 2 * azr * azi + ci;
              } else if (motif === 'tricorn') {
                nr = zr * zr - zi * zi + cr;
                ni = -2 * zr * zi + ci;
              } else {
                nr = zr * zr - zi * zi + cr;
                ni = 2 * zr * zi + ci;
              }
              zr = nr; zi = ni; iter++;
            }
            if (iter < maxIter) {
              const v = Math.pow(iter / maxIter, 0.7);
              const idx = (py * ow + px) * 4;
              d[idx] = r8; d[idx + 1] = g8; d[idx + 2] = b8;
              d[idx + 3] = Math.round(v * baseAlpha * 255);
            }
          }
        }
        octx.putImageData(img, 0, 0);
      } else if (motif === 'barnsley') {
        octx.fillStyle = `rgba(${r8},${g8},${b8},${baseAlpha})`;
        let x = 0, y = 0;
        let seed = 42;
        const rnd = () => { seed = (seed * 1664525 + 1013904223) >>> 0; return seed / 4294967296; };
        for (let i = 0; i < 6500; i++) {
          const p = rnd();
          let nx, ny;
          if (p < 0.01) { nx = 0; ny = 0.16 * y; }
          else if (p < 0.86) { nx = 0.85 * x + 0.04 * y; ny = -0.04 * x + 0.85 * y + 1.6; }
          else if (p < 0.93) { nx = 0.2 * x - 0.26 * y; ny = 0.23 * x + 0.22 * y + 1.6; }
          else { nx = -0.15 * x + 0.28 * y; ny = 0.26 * x + 0.24 * y + 0.44; }
          x = nx; y = ny;
          octx.fillRect(ow * 0.5 + x * ow * 0.14, oh - y * oh * 0.095, 1.3, 1.3);
        }
      } else if (motif === 'sierpinski') {
        octx.fillStyle = `rgba(${r8},${g8},${b8},${baseAlpha})`;
        const pts = [[ow * 0.5, oh * 0.08], [ow * 0.08, oh * 0.92], [ow * 0.92, oh * 0.92]];
        let x = ow * 0.5, y = oh * 0.5, seed = 7;
        for (let i = 0; i < 5000; i++) {
          seed = (seed * 1103515245 + 12345) >>> 0;
          const p = pts[seed % 3];
          x = (x + p[0]) * 0.5; y = (y + p[1]) * 0.5;
          octx.fillRect(x, y, 1.4, 1.4);
        }
      } else if (motif === 'koch') {
        octx.strokeStyle = `rgba(${r8},${g8},${b8},${baseAlpha})`;
        octx.lineWidth = 1.2;
        const seg = (x1, y1, x2, y2, depth) => {
          if (depth === 0) { octx.beginPath(); octx.moveTo(x1, y1); octx.lineTo(x2, y2); octx.stroke(); return; }
          const dx = (x2 - x1) / 3, dy = (y2 - y1) / 3;
          const ax = x1 + dx, ay = y1 + dy, bx = x1 + 2 * dx, by = y1 + 2 * dy;
          const px = ax + dx * 0.5 - dy * 0.866, py = ay + dy * 0.5 + dx * 0.866;
          seg(x1, y1, ax, ay, depth - 1); seg(ax, ay, px, py, depth - 1);
          seg(px, py, bx, by, depth - 1); seg(bx, by, x2, y2, depth - 1);
        };
        const cx = ow * 0.5, cy = oh * 0.52, r = Math.min(ow, oh) * 0.38;
        const v = [0, 1, 2].map((k) => [cx + Math.cos(k * 2.094 - 1.57) * r, cy + Math.sin(k * 2.094 - 1.57) * r]);
        seg(v[0][0], v[0][1], v[1][0], v[1][1], 3);
        seg(v[1][0], v[1][1], v[2][0], v[2][1], 3);
        seg(v[2][0], v[2][1], v[0][0], v[0][1], 3);
      } else if (motif === 'fractalTree') {
        octx.strokeStyle = `rgba(${r8},${g8},${b8},${baseAlpha})`;
        const branch = (x, y, len, ang, d) => {
          if (d <= 0 || len < 2) return;
          const nx = x + Math.cos(ang) * len, ny = y + Math.sin(ang) * len;
          octx.lineWidth = Math.max(0.7, d * 0.35);
          octx.beginPath(); octx.moveTo(x, y); octx.lineTo(nx, ny); octx.stroke();
          branch(nx, ny, len * 0.72, ang - 0.44, d - 1);
          branch(nx, ny, len * 0.72, ang + 0.38, d - 1);
        };
        branch(ow * 0.5, oh * 0.96, oh * 0.25, -Math.PI / 2, 8);
      } else {
        // apollonian nested tangent circles
        octx.strokeStyle = `rgba(${r8},${g8},${b8},${baseAlpha})`;
        octx.lineWidth = 1.1;
        const drawRing = (cx, cy, r, depth) => {
          if (depth <= 0 || r < 3) return;
          octx.beginPath(); octx.arc(cx, cy, r, 0, Math.PI * 2); octx.stroke();
          const sr = r * 0.464;
          for (let k = 0; k < 3; k++) {
            const a = k * 2.094 - 0.52;
            drawRing(cx + Math.cos(a) * (r - sr), cy + Math.sin(a) * (r - sr), sr, depth - 1);
          }
        };
        drawRing(ow * 0.5, oh * 0.5, Math.min(ow, oh) * 0.44, 4);
      }

      if (fractalCache.size > 24) fractalCache.clear();
      fractalCache.set(key, off);
      cached = off;
    }
    ctx.drawImage(cached, 0, 0, w, h);
  }

  function drawThemeBackground(canvas, doc) {
    if (!canvas || !doc) return;
    const w = canvas.width, h = canvas.height;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    ctx.clearRect(0, 0, w, h);

    const bg = doc.background || { type: 'solid', color: doc.colors.background };
    // 1. Base solid or gradient
    if ((bg.type === 'gradient' || bg.type === 'pattern' || bg.type === 'image') && Array.isArray(bg.colors) && bg.colors.length >= 2) {
      const grad = bg.direction === 'diagonal'
        ? ctx.createLinearGradient(0, 0, w, h)
        : ctx.createLinearGradient(0, 0, 0, h);
      bg.colors.forEach((col, i) => grad.addColorStop(i / (bg.colors.length - 1), toCssRgba(col)));
      ctx.fillStyle = grad;
      ctx.fillRect(0, 0, w, h);
    } else {
      ctx.fillStyle = toCssRgba(bg.color || doc.colors.background);
      ctx.fillRect(0, 0, w, h);
    }

    // 2. Pattern / Fractal overlay
    if (bg.type === 'pattern' && bg.pattern) {
      const motif = bg.pattern;
      const pc = bg.patternColor || withAlpha(doc.colors.accent, 0.14);
      const scale = Math.max(0.5, Math.min(2.5, Number(bg.patternScale) || 1));
      if (FRACTAL_MOTIFS.some(([id]) => id === motif)) {
        renderFractalToCanvas(ctx, w, h, motif, pc);
        return;
      }
      ctx.save();
      ctx.strokeStyle = toCssRgba(pc);
      ctx.fillStyle = toCssRgba(pc);
      ctx.lineWidth = Math.max(1, scale * 1.1);
      const step = Math.round(28 * scale);

      if (motif === 'grid' || motif === 'blueprint') {
        for (let x = 0; x <= w; x += step) { ctx.beginPath(); ctx.moveTo(x, 0); ctx.lineTo(x, h); ctx.stroke(); }
        for (let y = 0; y <= h; y += step) { ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(w, y); ctx.stroke(); }
        if (motif === 'blueprint') {
          ctx.lineWidth *= 0.5;
          const sub = step / 2;
          for (let x = sub; x <= w; x += step) { ctx.beginPath(); ctx.moveTo(x, 0); ctx.lineTo(x, h); ctx.stroke(); }
          for (let y = sub; y <= h; y += step) { ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(w, y); ctx.stroke(); }
        }
      } else if (motif === 'dots' || motif === 'stars' || motif === 'sparkle') {
        for (let y = step / 2; y < h; y += step) {
          for (let x = step / 2; x < w; x += step) {
            const jx = motif === 'dots' ? 0 : (((x * 13 + y * 7) % 17) - 8) * 0.7;
            const jy = motif === 'dots' ? 0 : (((x * 11 + y * 19) % 17) - 8) * 0.7;
            const cx = x + jx, cy = y + jy;
            if (motif === 'dots') {
              ctx.beginPath(); ctx.arc(cx, cy, 1.8 * scale, 0, Math.PI * 2); ctx.fill();
            } else {
              const r = (motif === 'sparkle' ? 4.2 : 2.6) * scale;
              ctx.beginPath();
              ctx.moveTo(cx - r, cy); ctx.lineTo(cx + r, cy);
              ctx.moveTo(cx, cy - r); ctx.lineTo(cx, cy + r);
              ctx.stroke();
            }
          }
        }
      } else if (motif === 'stripes' || motif === 'scanlines') {
        const gap = motif === 'scanlines' ? Math.max(4, Math.round(5 * scale)) : step;
        for (let y = 0; y < h + w; y += gap) {
          ctx.beginPath();
          if (motif === 'scanlines') { ctx.moveTo(0, y); ctx.lineTo(w, y); }
          else { ctx.moveTo(0, y); ctx.lineTo(y, 0); }
          ctx.stroke();
        }
      } else if (motif === 'waves' || motif === 'contour') {
        for (let y = step * 0.5; y < h + step; y += step * 0.85) {
          ctx.beginPath();
          for (let x = 0; x <= w; x += 6) {
            const amp = motif === 'contour' ? 9 * scale : 5.5 * scale;
            const py = y + Math.sin(x / (18 * scale) + y * 0.04) * amp + (motif === 'contour' ? Math.cos(x / (31 * scale) - y * 0.02) * 5 * scale : 0);
            if (x === 0) ctx.moveTo(x, py); else ctx.lineTo(x, py);
          }
          ctx.stroke();
        }
      } else if (motif === 'hex') {
        const r = 16 * scale, dx = r * 1.5, dy = r * Math.sqrt(3);
        for (let col = -1; col * dx < w + r; col++) {
          for (let row = -1; row * dy < h + r; row++) {
            const cx = col * dx, cy = row * dy + (col % 2 ? dy / 2 : 0);
            ctx.beginPath();
            for (let k = 0; k < 6; k++) {
              const a = (Math.PI / 3) * k;
              const px = cx + r * Math.cos(a), py = cy + r * Math.sin(a);
              if (k === 0) ctx.moveTo(px, py); else ctx.lineTo(px, py);
            }
            ctx.closePath(); ctx.stroke();
          }
        }
      } else if (motif === 'diamonds') {
        const s = step * 0.5;
        for (let y = 0; y < h + step; y += step) {
          for (let x = 0; x < w + step; x += step) {
            ctx.beginPath();
            ctx.moveTo(x, y - s); ctx.lineTo(x + s, y); ctx.lineTo(x, y + s); ctx.lineTo(x - s, y);
            ctx.closePath(); ctx.stroke();
          }
        }
      } else if (motif === 'rings' || motif === 'spiral' || motif === 'rays') {
        const cx = w * 0.5, cy = h * 0.5;
        const maxR = Math.hypot(w, h) * 0.65;
        if (motif === 'rings') {
          for (let r = step * 0.7; r < maxR; r += step * 0.85) {
            ctx.beginPath(); ctx.arc(cx, cy, r, 0, Math.PI * 2); ctx.stroke();
          }
        } else if (motif === 'spiral') {
          ctx.beginPath();
          for (let a = 0; a < 42; a += 0.14) {
            const r = a * 4.5 * scale;
            const px = cx + Math.cos(a) * r, py = cy + Math.sin(a) * r;
            if (a === 0) ctx.moveTo(px, py); else ctx.lineTo(px, py);
          }
          ctx.stroke();
        } else {
          for (let k = 0; k < 24; k++) {
            const a = (k / 24) * Math.PI * 2;
            ctx.beginPath(); ctx.moveTo(cx, cy); ctx.lineTo(cx + Math.cos(a) * maxR, cy + Math.sin(a) * maxR); ctx.stroke();
          }
        }
      } else if (motif === 'circuit') {
        for (let y = step / 2; y < h; y += step) {
          for (let x = step / 2; x < w; x += step) {
            const h1 = (x * 7 + y * 13) % 4;
            ctx.beginPath();
            ctx.moveTo(x, y);
            if (h1 === 0) { ctx.lineTo(x + step * 0.6, y); ctx.lineTo(x + step * 0.8, y + step * 0.4); }
            else if (h1 === 1) { ctx.lineTo(x, y + step * 0.7); }
            else if (h1 === 2) { ctx.lineTo(x + step * 0.5, y + step * 0.5); }
            ctx.stroke();
            ctx.beginPath(); ctx.arc(x, y, 2 * scale, 0, Math.PI * 2); ctx.fill();
          }
        }
      } else {
        // petals / leaves organic tile
        for (let y = step / 2; y < h; y += step) {
          for (let x = step / 2; x < w; x += step) {
            const rot = ((x + y) % 2 === 0 ? 0.5 : -0.5);
            ctx.save();
            ctx.translate(x, y); ctx.rotate(rot);
            ctx.beginPath();
            ctx.ellipse(0, 0, 7 * scale, 3 * scale, 0, 0, Math.PI * 2);
            ctx.stroke();
            ctx.restore();
          }
        }
      }
      ctx.restore();
    }

    // 3. Image overlay
    if (bg.type === 'image' && bg.imageRef) {
      const dataUrl = getImgAsset(bg.imageRef);
      if (dataUrl) {
        const img = new Image();
        img.onload = () => {
          ctx.save();
          const fill = bg.imageFill || 'cover';
          if (fill === 'tile') {
            const pat = ctx.createPattern(img, 'repeat');
            if (pat) { ctx.fillStyle = pat; ctx.fillRect(0, 0, w, h); }
          } else {
            const ir = img.width / Math.max(1, img.height);
            const cr = w / Math.max(1, h);
            let dw = w, dh = h, dx = 0, dy = 0;
            if ((fill === 'cover' && ir > cr) || (fill === 'contain' && ir < cr)) {
              dh = h; dw = h * ir; dx = (w - dw) / 2;
            } else {
              dw = w; dh = w / ir; dy = (h - dh) / 2;
            }
            ctx.drawImage(img, dx, dy, dw, dh);
          }
          const dim = Math.max(0, Math.min(0.8, Number(bg.imageDim ?? 0.25)));
          if (dim > 0) {
            ctx.fillStyle = `rgba(0, 0, 0, ${dim})`;
            ctx.fillRect(0, 0, w, h);
          }
          ctx.restore();
        };
        img.src = dataUrl;
      }
    }
  }

  // ── Apply Custom Theme Document Live to Desktop GUI ─────────────────────

  const APPLIED_VARS = [
    '--bg', '--bg-sidebar', '--bg-card', '--bg-elevated', '--bg-input', '--bg-hover', '--bg-active',
    '--user-bubble', '--tool-bg', '--code-bg', '--border', '--border-strong',
    '--text', '--text-muted', '--text-dim', '--accent', '--accent-fg', '--accent-soft', '--accent-dim', '--accent-border',
    '--secondary', '--tir', '--green', '--amber', '--red', '--stop', '--stop-fg',
    '--font-sans', '--font-display', '--radius-xs', '--radius-sm', '--radius-md', '--radius-lg',
    '--theme-line-height', '--theme-density-gap',
  ];

  function clearDesktopCustomTheme() {
    const root = document.documentElement.style;
    const body = document.body.style;
    APPLIED_VARS.forEach((v) => { root.removeProperty(v); body.removeProperty(v); });
    document.body.removeAttribute('data-custom-theme');
    document.body.removeAttribute('data-button-style');
    document.body.removeAttribute('data-shadow-depth');
    document.body.removeAttribute('data-anim-level');
    document.body.removeAttribute('data-density');
    const bgLayer = document.getElementById('custom-theme-bg-canvas');
    if (bgLayer) bgLayer.remove();
    try { localStorage.removeItem(ACTIVE_KEY); } catch {}
  }

  function applyDesktopCustomTheme(rawDoc, persist = true) {
    const { document: doc } = validateTheme(rawDoc);
    const c = doc.colors;
    const root = document.documentElement.style;
    const body = document.body.style;

    // Pick closest light/dark base theme for logo/wordmark & glass tint parity
    const baseName = doc.flags?.isLight ? 'daylight' : (doc.flags?.isNative ? 'oled' : 'nocturne');
    document.documentElement.dataset.theme = baseName;
    document.body.dataset.theme = baseName;
    document.body.dataset.customTheme = doc.id;
    document.body.dataset.buttonStyle = doc.shape?.buttonStyle || 'filled';
    document.body.dataset.shadowDepth = doc.effects?.shadow || 'standard';
    document.body.dataset.animLevel = doc.effects?.animation || 'full';
    document.body.dataset.density = doc.effects?.density || 'cozy';

    const corners = { sharp: [2, 4, 6, 8], soft: [6, 8, 10, 12], rounded: [8, 11, 14, 18], pill: [12, 16, 20, 26] }[doc.shape?.corner || 'soft'] || [6, 8, 10, 12];
    const lineH = { compact: '1.46', normal: '1.62', relaxed: '1.78' }[doc.typography?.lineSpacing || 'normal'] || '1.62';
    const densGap = { compact: '7px', cozy: '12px', spacious: '17px' }[doc.effects?.density || 'cozy'] || '12px';

    const vars = {
      '--bg': toCssRgba(c.background),
      '--bg-sidebar': toCssRgba(c.backgroundDeep),
      '--bg-card': toCssRgba(c.surface),
      '--bg-elevated': toCssRgba(c.surface),
      '--bg-input': toCssRgba(c.surfaceMuted),
      '--bg-hover': toCssRgba(withAlpha(c.textPrimary, doc.flags?.isLight ? 0.06 : 0.07)),
      '--bg-active': toCssRgba(withAlpha(c.accent, 0.14)),
      '--user-bubble': toCssRgba(c.bubbleMine),
      '--tool-bg': toCssRgba(c.surfaceMuted),
      '--code-bg': toCssRgba(c.codeBackground),
      '--border': toCssRgba(c.border),
      '--border-strong': toCssRgba(c.borderStrong),
      '--text': toCssRgba(c.textPrimary),
      '--text-muted': toCssRgba(c.textSecondary),
      '--text-dim': toCssRgba(c.textTertiary),
      '--accent': toCssRgba(c.accent),
      '--accent-fg': toCssRgba(c.onAccent),
      '--accent-soft': toCssRgba(withAlpha(c.accent, 0.14)),
      '--accent-dim': toCssRgba(withAlpha(c.accent, 0.14)),
      '--accent-border': toCssRgba(withAlpha(c.accent, 0.42)),
      '--secondary': toCssRgba(c.secondary),
      '--tir': toCssRgba(c.tir),
      '--green': toCssRgba(c.success),
      '--amber': toCssRgba(c.warning),
      '--red': toCssRgba(c.error),
      '--stop': toCssRgba(c.stopFill),
      '--stop-fg': toCssRgba(c.stopGlyph),
      '--font-sans': FONT_CSS_MAP[doc.typography?.bodyFont] || FONT_CSS_MAP['Chakra Petch'],
      '--font-display': FONT_CSS_MAP[doc.typography?.headingFont] || FONT_CSS_MAP['Chakra Petch'],
      '--radius-xs': `${corners[0]}px`,
      '--radius-sm': `${corners[1]}px`,
      '--radius-md': `${corners[2]}px`,
      '--radius-lg': `${corners[3]}px`,
      '--theme-line-height': lineH,
      '--theme-density-gap': densGap,
    };

    Object.entries(vars).forEach(([k, v]) => {
      root.setProperty(k, v);
      body.setProperty(k, v);
    });

    // Apply custom background canvas onto #chat-pane for gradient/pattern/image themes
    let bgCanvas = document.getElementById('custom-theme-bg-canvas');
    if (doc.background && doc.background.type !== 'solid') {
      const chatPane = document.getElementById('chat-pane');
      if (chatPane) {
        if (!bgCanvas) {
          bgCanvas = document.createElement('canvas');
          bgCanvas.id = 'custom-theme-bg-canvas';
          bgCanvas.className = 'custom-theme-bg-canvas';
          bgCanvas.setAttribute('aria-hidden', 'true');
          chatPane.insertBefore(bgCanvas, chatPane.firstChild);
        }
        bgCanvas.width = 640;
        bgCanvas.height = 480;
        drawThemeBackground(bgCanvas, doc);
      }
    } else if (bgCanvas) {
      bgCanvas.remove();
    }

    // Apply glass opacity if > 0
    if (doc.effects?.glass > 0) {
      const alpha = Math.max(0.25, 1 - doc.effects.glass * 0.65);
      root.setProperty('--glass-alpha', alpha.toFixed(2));
    }

    if (persist) {
      try { localStorage.setItem(ACTIVE_KEY, doc.id); } catch {}
    }
  }

  // ── UI Controller inside #view-appearance ───────────────────────────────

  function esc(s) {
    return String(s ?? '').replace(/[&<>"']/g, (ch) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[ch]));
  }

  function cloneDoc(doc) {
    return JSON.parse(JSON.stringify(doc));
  }

  function newCustomFromBase(base) {
    const d = cloneDoc(base);
    d.id = `custom-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
    d.name = `${base.name} Custom`;
    return d;
  }

  function initThemeStudio() {
    const host = document.getElementById('theme-studio-root');
    if (!host || host.dataset.mounted) return;
    host.dataset.mounted = '1';

    let library = loadLibrary();
    let activeCustomId = localStorage.getItem(ACTIVE_KEY) || '';
    let draft = cloneDoc(library.find((t) => t.id === activeCustomId) || BUILTIN_BASES[0]);
    let previewMode = 'phone'; // 'phone' | 'desktop'
    let editorTab = 'colors'; // 'colors' | 'background' | 'shape' | 'type' | 'effects'
    let openColorGroup = 'Backgrounds';
    let lastValidation = validateTheme(draft);

    // Restore active custom theme on boot if present
    const savedActive = library.find((t) => t.id === activeCustomId);
    if (savedActive) {
      applyDesktopCustomTheme(savedActive, false);
    }

    // Picking a built-in preset card clears custom theme overrides cleanly
    document.addEventListener('click', (e) => {
      const pick = e.target.closest('[data-pick-theme]');
      if (!pick) return;
      clearDesktopCustomTheme();
      activeCustomId = '';
      renderLibraryList();
    }, true);

    host.innerHTML = `
      <div class="ts-shell">
        <div class="ts-top-bar">
          <div class="ts-top-left">
            <input type="text" class="ts-name-input" id="ts-name" value="${esc(draft.name)}" aria-label="Theme name" placeholder="Theme name…" />
            <select class="ts-base-select" id="ts-base-select" aria-label="Start from base theme" title="Load starting palette">
              <option value="">Start from preset…</option>
              ${BUILTIN_BASES.map((b) => `<option value="${esc(b.id)}">${esc(b.name)}</option>`).join('')}
            </select>
          </div>
          <div class="ts-top-actions">
            <button type="button" class="btn-ghost btn-xs" id="ts-import-btn" title="Import .modesty-theme.json">Import</button>
            <input type="file" id="ts-import-file" accept=".json,.modesty-theme.json" class="hidden" />
            <button type="button" class="btn-ghost btn-xs" id="ts-send-phone-btn" title="Send theme to your phone via QR or download">Send to Phone</button>
            <button type="button" class="btn-ghost btn-xs" id="ts-save-btn">Save</button>
            <button type="button" class="btn-primary btn-xs" id="ts-apply-btn">Apply Theme</button>
          </div>
        </div>

        <div class="ts-workspace">
          <!-- Left: Pinned Live Preview (Phone / Desktop toggle) -->
          <div class="ts-preview-col">
            <div class="ts-preview-head">
              <span class="ts-preview-lbl">Live Preview</span>
              <div class="ts-seg" role="group" aria-label="Preview device">
                <button type="button" class="ts-seg-btn active" data-ts-preview="phone">Phone</button>
                <button type="button" class="ts-seg-btn" data-ts-preview="desktop">Desktop</button>
              </div>
            </div>
            <div class="ts-preview-stage" id="ts-preview-stage"></div>
            <div class="ts-nudge-note hidden" id="ts-nudge-note"></div>
          </div>

          <!-- Right: Builder Tabs & Controls -->
          <div class="ts-controls-col">
            <div class="ts-tabs" role="tablist" aria-label="Theme builder sections">
              <button type="button" class="ts-tab active" data-ts-tab="colors" role="tab">Colors</button>
              <button type="button" class="ts-tab" data-ts-tab="background" role="tab">Background</button>
              <button type="button" class="ts-tab" data-ts-tab="shape" role="tab">Shape</button>
              <button type="button" class="ts-tab" data-ts-tab="type" role="tab">Type</button>
              <button type="button" class="ts-tab" data-ts-tab="effects" role="tab">Effects</button>
            </div>
            <div class="ts-tab-body" id="ts-tab-body"></div>
          </div>
        </div>

        <!-- Saved Custom Themes Library -->
        <div class="ts-library-wrap">
          <div class="ts-library-head">
            <span class="ts-library-title">My Themes</span>
            <div class="ts-library-acts">
              <button type="button" class="btn-ghost btn-xs" id="ts-new-btn">+ New Theme</button>
              <button type="button" class="btn-ghost btn-xs hidden" id="ts-revert-btn">Reset to Built-in</button>
            </div>
          </div>
          <div class="ts-library-grid" id="ts-library-grid"></div>
        </div>

        <!-- Send to Phone Drawer (hidden until clicked) -->
        <div class="ts-phone-drawer hidden" id="ts-phone-drawer"></div>
      </div>
    `;

    const nameEl = host.querySelector('#ts-name');
    const baseSel = host.querySelector('#ts-base-select');
    const previewStage = host.querySelector('#ts-preview-stage');
    const nudgeNote = host.querySelector('#ts-nudge-note');
    const tabBody = host.querySelector('#ts-tab-body');
    const libGrid = host.querySelector('#ts-library-grid');
    const revertBtn = host.querySelector('#ts-revert-btn');
    const phoneDrawer = host.querySelector('#ts-phone-drawer');

    function renderPreview() {
      lastValidation = validateTheme(draft);
      const d = lastValidation.document;
      const c = d.colors;
      const cornerPx = { sharp: 3, soft: 10, rounded: 16, pill: 22 }[d.shape.corner] || 10;
      const btnPx = { sharp: 3, soft: 8, rounded: 12, pill: 99 }[d.shape.corner] || 8;
      const headFont = FONT_CSS_MAP[d.typography.headingFont] || FONT_CSS_MAP['Chakra Petch'];
      const bodyFont = FONT_CSS_MAP[d.typography.bodyFont] || FONT_CSS_MAP['Chakra Petch'];
      const scaleMult = { s: 0.92, m: 1.0, l: 1.08, xl: 1.16 }[d.typography.sizeScale] || 1.0;
      const lineH = { compact: 1.35, normal: 1.5, relaxed: 1.65 }[d.typography.lineSpacing] || 1.5;
      const padGap = { compact: 6, cozy: 9, spacious: 13 }[d.effects.density] || 9;
      const btnStyle = d.shape.buttonStyle || 'filled';
      const sendBg = btnStyle === 'filled' || btnStyle === 'keycap' ? toCssRgba(c.accent) : 'transparent';
      const sendFg = btnStyle === 'filled' || btnStyle === 'keycap' ? toCssRgba(c.onAccent) : toCssRgba(c.accent);
      const sendBorder = btnStyle === 'outlined' ? `1.5px solid ${toCssRgba(c.accent)}` : (btnStyle === 'keycap' ? `1px solid ${toCssRgba(c.borderStrong)}` : '1px solid transparent');
      const cardShadow = d.effects.shadow === 'deep' ? '0 8px 20px rgba(0,0,0,0.38)' : (d.effects.shadow === 'standard' ? '0 3px 10px rgba(0,0,0,0.18)' : 'none');

      const isPhone = previewMode === 'phone';
      const cw = isPhone ? 248 : 340;
      const ch = isPhone ? 430 : 285;

      previewStage.innerHTML = `
        <div class="ts-device-frame ${isPhone ? 'is-phone' : 'is-desktop'}" style="font-family:${bodyFont};color:${toCssRgba(c.textPrimary)};font-size:${(11.5 * scaleMult).toFixed(1)}px;line-height:${lineH}">
          <canvas class="ts-preview-canvas" width="${cw}" height="${ch}"></canvas>
          <div class="ts-device-inner" style="gap:${padGap}px">
            ${isPhone ? `
              <div class="ts-phone-status" style="color:${toCssRgba(c.textSecondary)}">
                <span>9:41</span>
                <span class="ts-phone-island"></span>
                <span>5G 100%</span>
              </div>
            ` : ''}
            <div class="ts-mock-bar" style="background:${toCssRgba(c.surface)};border-color:${toCssRgba(c.border)}">
              <span class="ts-mock-title" style="font-family:${headFont};color:${toCssRgba(c.textPrimary)}">${esc(d.name || 'Modesty')}</span>
              <span class="ts-mock-dot" style="background:${toCssRgba(c.tir)}" title="Live activity"></span>
            </div>
            <div class="ts-mock-msgs" style="gap:${padGap}px">
              <div class="ts-mock-msg is-mine" style="background:${toCssRgba(c.bubbleMine)};color:${toCssRgba(c.bubbleMineText)};border-radius:${cornerPx}px ${cornerPx}px 4px ${cornerPx}px;box-shadow:${cardShadow}">
                Preview this theme on my phone
              </div>
              <div class="ts-mock-msg is-theirs" style="background:${toCssRgba(c.bubbleTheirs)};color:${toCssRgba(c.textPrimary)};border:1px solid ${toCssRgba(c.border)};border-radius:${cornerPx}px;box-shadow:${cardShadow}">
                <div style="font-family:${headFont};font-weight:600;margin-bottom:3px;color:${toCssRgba(c.textPrimary)}">Ready to sync</div>
                <div style="color:${toCssRgba(c.textSecondary)}">Contrast verified at <span style="color:${toCssRgba(c.success)};font-weight:600">4.5:1+</span>.</div>
                <div class="ts-mock-code" style="background:${toCssRgba(c.codeBackground)};color:${toCssRgba(c.codeText)};border-color:${toCssRgba(c.border)};border-radius:${Math.max(4, cornerPx - 4)}px">
                  <span style="color:${toCssRgba(c.codeForeground)}">theme</span>.sync(<span style="color:${toCssRgba(c.link)}">"phone"</span>)
                </div>
              </div>
            </div>
            <div class="ts-mock-composer" style="background:${toCssRgba(c.surface)};border:1px solid ${toCssRgba(c.borderStrong)};border-radius:${Math.min(22, cornerPx + 2)}px">
              <span style="color:${toCssRgba(c.textTertiary)};flex:1">Ask Modesty…</span>
              <span class="ts-mock-stop" style="background:${toCssRgba(c.stopFill)};color:${toCssRgba(c.stopGlyph)};border-radius:${btnPx}px">■</span>
              <span class="ts-mock-send" style="background:${sendBg};color:${sendFg};border:${sendBorder};border-radius:${btnPx}px">↑</span>
            </div>
          </div>
        </div>
      `;

      const cv = previewStage.querySelector('.ts-preview-canvas');
      if (cv) drawThemeBackground(cv, d);

      if (lastValidation.adjustments.length > 0) {
        nudgeNote.classList.remove('hidden');
        nudgeNote.textContent = `Contrast guard auto-adjusted ${lastValidation.adjustments.length} token${lastValidation.adjustments.length === 1 ? '' : 's'} for 4.5:1 readability.`;
      } else {
        nudgeNote.classList.add('hidden');
      }
    }

    function renderControls() {
      if (editorTab === 'colors') {
        tabBody.innerHTML = `
          <div class="ts-color-groups">
            ${COLOR_GROUPS.map((grp) => {
              const isOpen = openColorGroup === grp.title;
              return `
                <div class="ts-cgroup${isOpen ? ' is-open' : ''}">
                  <button type="button" class="ts-cgroup-head" data-ts-cgroup="${esc(grp.title)}">
                    <span>${esc(grp.title)}</span>
                    <span class="ts-cgroup-swatches">
                      ${grp.tokens.slice(0, 4).map(([tok]) => `<i style="background:${toCssRgba(draft.colors[tok])}"></i>`).join('')}
                    </span>
                  </button>
                  ${isOpen ? `
                    <div class="ts-cgroup-grid">
                      ${grp.tokens.map(([tok, lbl]) => {
                        const raw = draft.colors[tok] || '#FF000000';
                        const c = parseHex(raw) || { a: 1 };
                        return `
                          <label class="ts-color-row">
                            <span class="ts-color-meta">
                              <span class="ts-color-lbl">${esc(lbl)}</span>
                              <code class="ts-color-hex">${esc(raw)}</code>
                            </span>
                            <span class="ts-color-pickers">
                              <input type="color" value="${toHex6(raw)}" data-ts-color="${tok}" data-ts-alpha="${c.a.toFixed(3)}" />
                            </span>
                          </label>
                        `;
                      }).join('')}
                    </div>
                  ` : ''}
                </div>
              `;
            }).join('')}
          </div>
        `;
      } else if (editorTab === 'background') {
        const bg = draft.background || { type: 'solid', color: draft.colors.background };
        const cols = Array.isArray(bg.colors) && bg.colors.length >= 2
          ? bg.colors
          : [draft.colors.background, draft.colors.backgroundDeep];
        const pCol = parseHex(bg.patternColor || withAlpha(draft.colors.accent, 0.16)) || { r: 0.4, g: 0.9, b: 0.85, a: 0.16 };
        const pAlphaPct = Math.round(pCol.a * 100);
        const pScale = Number(bg.patternScale || 1);
        const imgDimPct = Math.round((bg.imageDim ?? 0.25) * 100);
        tabBody.innerHTML = `
          <div class="ts-ctrl-stack">
            <div class="ts-field">
              <span class="ts-field-lbl">Background Type</span>
              <div class="ts-seg">
                ${[['solid', 'Solid'], ['gradient', 'Gradient'], ['pattern', 'Pattern / Fractal'], ['image', 'Image']].map(([id, lbl]) =>
                  `<button type="button" class="ts-seg-btn${bg.type === id ? ' active' : ''}" data-ts-bgtype="${id}">${lbl}</button>`
                ).join('')}
              </div>
            </div>

            ${bg.type === 'solid' ? `
              <label class="ts-color-row">
                <span class="ts-color-meta"><span class="ts-color-lbl">Canvas Color</span><code class="ts-color-hex">${esc(bg.color || draft.colors.background)}</code></span>
                <input type="color" value="${toHex6(bg.color || draft.colors.background)}" data-ts-bgsolid="1" />
              </label>
            ` : ''}

            ${(bg.type === 'gradient' || bg.type === 'pattern' || bg.type === 'image') ? `
              <div class="ts-field-row">
                <label class="ts-color-row">
                  <span class="ts-color-meta"><span class="ts-color-lbl">Stop 1 (Top)</span><code class="ts-color-hex">${esc(cols[0])}</code></span>
                  <input type="color" value="${toHex6(cols[0])}" data-ts-gradstop="0" />
                </label>
                <label class="ts-color-row">
                  <span class="ts-color-meta"><span class="ts-color-lbl">Stop 2 (Bottom)</span><code class="ts-color-hex">${esc(cols[cols.length - 1])}</code></span>
                  <input type="color" value="${toHex6(cols[cols.length - 1])}" data-ts-gradstop="1" />
                </label>
              </div>
              <div class="ts-field">
                <span class="ts-field-lbl">Direction</span>
                <div class="ts-seg">
                  <button type="button" class="ts-seg-btn${(bg.direction || 'vertical') === 'vertical' ? ' active' : ''}" data-ts-graddir="vertical">Vertical</button>
                  <button type="button" class="ts-seg-btn${bg.direction === 'diagonal' ? ' active' : ''}" data-ts-graddir="diagonal">Diagonal</button>
                </div>
              </div>
            ` : ''}

            ${bg.type === 'pattern' ? `
              <div class="ts-field">
                <span class="ts-field-lbl">Classic Motifs</span>
                <div class="ts-motif-grid">
                  ${CLASSIC_MOTIFS.map(([id, lbl]) =>
                    `<button type="button" class="ts-chip${bg.pattern === id ? ' active' : ''}" data-ts-motif="${id}">${lbl}</button>`
                  ).join('')}
                </div>
              </div>
              <div class="ts-field">
                <span class="ts-field-lbl">Fractal Motifs</span>
                <div class="ts-motif-grid">
                  ${FRACTAL_MOTIFS.map(([id, lbl]) =>
                    `<button type="button" class="ts-chip${bg.pattern === id ? ' active' : ''}" data-ts-motif="${id}">${lbl}</button>`
                  ).join('')}
                </div>
              </div>
              <div class="ts-field-row">
                <label class="ts-color-row">
                  <span class="ts-color-meta"><span class="ts-color-lbl">Motif Color</span><code class="ts-color-hex">${esc(bg.patternColor || '')}</code></span>
                  <input type="color" value="${toHex6(bg.patternColor || draft.colors.accent)}" data-ts-patcol="1" />
                </label>
                <label class="ts-slider-field">
                  <span class="ts-slider-head"><span>Opacity</span><strong>${pAlphaPct}%</strong></span>
                  <input type="range" min="4" max="60" value="${pAlphaPct}" data-ts-patalpha="1" />
                </label>
              </div>
              <label class="ts-slider-field">
                <span class="ts-slider-head"><span>Scale</span><strong>${pScale.toFixed(1)}×</strong></span>
                <input type="range" min="5" max="22" value="${Math.round(pScale * 10)}" data-ts-patscale="1" />
              </label>
            ` : ''}

            ${bg.type === 'image' ? `
              <div class="ts-field">
                <span class="ts-field-lbl">Wallpaper Image</span>
                <div class="ts-img-row">
                  <button type="button" class="btn-ghost btn-xs" id="ts-pick-img-btn">Choose Image…</button>
                  <input type="file" id="ts-img-file" accept="image/*" class="hidden" />
                  <span class="card-sub">${bg.imageRef ? esc(bg.imageRef) : 'No image selected (falls back to gradient)'}</span>
                </div>
              </div>
              <div class="ts-field">
                <span class="ts-field-lbl">Fill Mode</span>
                <div class="ts-seg">
                  ${[['cover', 'Cover'], ['contain', 'Contain'], ['tile', 'Tile']].map(([id, lbl]) =>
                    `<button type="button" class="ts-seg-btn${(bg.imageFill || 'cover') === id ? ' active' : ''}" data-ts-imgfill="${id}">${lbl}</button>`
                  ).join('')}
                </div>
              </div>
              <label class="ts-slider-field">
                <span class="ts-slider-head"><span>Dim Scrim</span><strong>${imgDimPct}%</strong></span>
                <input type="range" min="0" max="80" value="${imgDimPct}" data-ts-imgdim="1" />
              </label>
            ` : ''}
          </div>
        `;
      } else if (editorTab === 'shape') {
        tabBody.innerHTML = `
          <div class="ts-ctrl-stack">
            <div class="ts-field">
              <span class="ts-field-lbl">Corner Radius</span>
              <div class="ts-seg">
                ${[['sharp', 'Sharp'], ['soft', 'Soft'], ['rounded', 'Rounded'], ['pill', 'Pill']].map(([id, lbl]) =>
                  `<button type="button" class="ts-seg-btn${draft.shape.corner === id ? ' active' : ''}" data-ts-corner="${id}">${lbl}</button>`
                ).join('')}
              </div>
            </div>
            <div class="ts-field">
              <span class="ts-field-lbl">Button Style</span>
              <div class="ts-seg">
                ${[['filled', 'Filled'], ['outlined', 'Outlined'], ['ghost', 'Ghost'], ['keycap', 'Keycap']].map(([id, lbl]) =>
                  `<button type="button" class="ts-seg-btn${draft.shape.buttonStyle === id ? ' active' : ''}" data-ts-btnstyle="${id}">${lbl}</button>`
                ).join('')}
              </div>
            </div>
            <div class="ts-field">
              <span class="ts-field-lbl">Header Emblem</span>
              <div class="ts-seg">
                ${[['mouse', 'Modesty'], ['barbatos', 'Barbatos'], ['tekkadan', 'Tekkadan']].map(([id, lbl]) =>
                  `<button type="button" class="ts-seg-btn${(draft.flags?.emblem || 'mouse') === id ? ' active' : ''}" data-ts-emblem="${id}">${lbl}</button>`
                ).join('')}
              </div>
            </div>
            <label class="toggle-row">
              <div>
                <div class="toggle-title">Light appearance mode</div>
                <div class="toggle-sub">Switches wordmark and status bar contrast for light palettes.</div>
              </div>
              <input type="checkbox" data-ts-islight="1" ${draft.flags?.isLight ? 'checked' : ''} />
            </label>
          </div>
        `;
      } else if (editorTab === 'type') {
        tabBody.innerHTML = `
          <div class="ts-ctrl-stack">
            <div class="form-grid two-col">
              <label>
                <span>Heading Font</span>
                <select data-ts-font="headingFont">
                  ${BUNDLED_FONTS.map((f) => `<option value="${esc(f)}"${draft.typography.headingFont === f ? ' selected' : ''}>${esc(f)}</option>`).join('')}
                </select>
              </label>
              <label>
                <span>Body Font</span>
                <select data-ts-font="bodyFont">
                  ${BUNDLED_FONTS.map((f) => `<option value="${esc(f)}"${draft.typography.bodyFont === f ? ' selected' : ''}>${esc(f)}</option>`).join('')}
                </select>
              </label>
            </div>
            <div class="ts-field">
              <span class="ts-field-lbl">Type Scale</span>
              <div class="ts-seg">
                ${[['s', 'Small (92%)'], ['m', 'Default (100%)'], ['l', 'Large (109%)'], ['xl', 'XL (118%)']].map(([id, lbl]) =>
                  `<button type="button" class="ts-seg-btn${draft.typography.sizeScale === id ? ' active' : ''}" data-ts-scale="${id}">${lbl}</button>`
                ).join('')}
              </div>
            </div>
            <div class="ts-field">
              <span class="ts-field-lbl">Line Spacing</span>
              <div class="ts-seg">
                ${[['compact', 'Compact'], ['normal', 'Normal'], ['relaxed', 'Relaxed']].map(([id, lbl]) =>
                  `<button type="button" class="ts-seg-btn${draft.typography.lineSpacing === id ? ' active' : ''}" data-ts-linespacing="${id}">${lbl}</button>`
                ).join('')}
              </div>
            </div>
          </div>
        `;
      } else if (editorTab === 'effects') {
        const glassPct = Math.round((Number(draft.effects.glass) || 0) * 100);
        tabBody.innerHTML = `
          <div class="ts-ctrl-stack">
            <label class="ts-slider-field">
              <span class="ts-slider-head"><span>Glass Translucency</span><strong>${glassPct}%</strong></span>
              <input type="range" min="0" max="100" value="${glassPct}" data-ts-glass="1" />
            </label>
            <div class="ts-field">
              <span class="ts-field-lbl">Shadow Depth</span>
              <div class="ts-seg">
                ${[['none', 'None'], ['standard', 'Standard'], ['deep', 'Deep']].map(([id, lbl]) =>
                  `<button type="button" class="ts-seg-btn${draft.effects.shadow === id ? ' active' : ''}" data-ts-shadow="${id}">${lbl}</button>`
                ).join('')}
              </div>
            </div>
            <div class="ts-field">
              <span class="ts-field-lbl">Motion Level</span>
              <div class="ts-seg">
                ${[['full', 'Full'], ['reduced', 'Reduced'], ['off', 'Off']].map(([id, lbl]) =>
                  `<button type="button" class="ts-seg-btn${draft.effects.animation === id ? ' active' : ''}" data-ts-anim="${id}">${lbl}</button>`
                ).join('')}
              </div>
            </div>
            <div class="ts-field">
              <span class="ts-field-lbl">Spacing Density</span>
              <div class="ts-seg">
                ${[['compact', 'Compact'], ['cozy', 'Cozy'], ['spacious', 'Spacious']].map(([id, lbl]) =>
                  `<button type="button" class="ts-seg-btn${draft.effects.density === id ? ' active' : ''}" data-ts-density="${id}">${lbl}</button>`
                ).join('')}
              </div>
            </div>
          </div>
        `;
      }
    }

    function renderLibraryList() {
      revertBtn.classList.toggle('hidden', !activeCustomId);
      if (!library.length) {
        libGrid.innerHTML = '<div class="card-sub">No saved custom themes yet — tweak any setting above and click Save or Apply Theme.</div>';
        return;
      }
      libGrid.innerHTML = library.map((doc) => {
        const isAct = doc.id === activeCustomId;
        const c = doc.colors;
        return `
          <div class="ts-lib-card${isAct ? ' is-active' : ''}" data-ts-lib-id="${esc(doc.id)}">
            <div class="ts-lib-swatch" style="background:${toCssRgba(c.background)};border-color:${toCssRgba(c.border)}">
              <i style="background:${toCssRgba(c.bubbleTheirs)}"></i>
              <i style="background:${toCssRgba(c.bubbleMine)}"></i>
              <i class="is-dot" style="background:${toCssRgba(c.accent)}"></i>
            </div>
            <div class="ts-lib-meta">
              <div class="ts-lib-name">${esc(doc.name)}</div>
              <div class="ts-lib-sub">${esc(doc.background?.type || 'solid')} · ${esc(doc.typography?.bodyFont || 'Chakra Petch')}</div>
            </div>
            <div class="ts-lib-btns">
              <button type="button" class="btn-ghost btn-xs" data-ts-lib-act="apply">${isAct ? 'Active' : 'Apply'}</button>
              <button type="button" class="btn-ghost btn-xs" data-ts-lib-act="edit">Edit</button>
              <button type="button" class="btn-ghost btn-xs" data-ts-lib-act="dup" title="Duplicate">Copy</button>
              <button type="button" class="btn-ghost btn-xs" data-ts-lib-act="del" title="Delete">×</button>
            </div>
          </div>
        `;
      }).join('');
    }

    function saveDraft(applyAfter = false) {
      draft.name = (nameEl.value || '').trim() || 'Untitled Theme';
      if (!draft.id || draft.id.startsWith('builtin-')) {
        draft.id = `custom-${Date.now().toString(36)}`;
      }
      const res = validateTheme(draft);
      draft = res.document;
      const idx = library.findIndex((t) => t.id === draft.id);
      if (idx >= 0) library[idx] = cloneDoc(draft);
      else library.unshift(cloneDoc(draft));
      saveLibrary(library);
      if (applyAfter) {
        activeCustomId = draft.id;
        applyDesktopCustomTheme(draft, true);
      }
      renderPreview();
      renderLibraryList();
      if (typeof window.showToast === 'function') {
        window.showToast(applyAfter ? `Applied "${draft.name}".` : `Saved "${draft.name}".`, 'ok');
      }
    }

    async function openSendToPhone() {
      const validated = validateTheme(draft).document;
      const slug = (validated.name || 'custom-theme').toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'custom-theme';
      const jsonStr = JSON.stringify(validated, null, 2);

      phoneDrawer.classList.remove('hidden');
      phoneDrawer.innerHTML = `
        <div class="ts-phone-drawer-head">
          <div>
            <h4>Send “${esc(validated.name)}” to Phone</h4>
            <div class="card-sub">Portable <code>.modesty-theme.json</code> (schema v1) — native for Modesty iOS &amp; Android.</div>
          </div>
          <button type="button" class="btn-ghost btn-xs" id="ts-phone-close">Close</button>
        </div>
        <div class="ts-phone-drawer-body">
          <div class="ts-phone-qr-box" id="ts-phone-qr-box">
            <div class="card-sub">Publishing to gateway…</div>
          </div>
          <div class="ts-phone-actions">
            <p class="card-sub" id="ts-phone-status">Syncing theme to your local Modesty gateway so your phone can scan &amp; import it in one tap.</p>
            <div class="btn-row">
              <button type="button" class="btn-primary btn-xs" id="ts-download-json">Download .modesty-theme.json</button>
              <button type="button" class="btn-ghost btn-xs" id="ts-copy-json">Copy JSON</button>
            </div>
          </div>
        </div>
      `;

      phoneDrawer.querySelector('#ts-phone-close').onclick = () => phoneDrawer.classList.add('hidden');
      phoneDrawer.querySelector('#ts-download-json').onclick = () => {
        const blob = new Blob([jsonStr], { type: 'application/json' });
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url;
        a.download = `${slug}.modesty-theme.json`;
        a.click();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
      };
      phoneDrawer.querySelector('#ts-copy-json').onclick = async () => {
        try {
          await navigator.clipboard.writeText(jsonStr);
          if (typeof window.showToast === 'function') window.showToast('Theme JSON copied to clipboard.', 'ok');
        } catch {}
      };

      const qrBox = phoneDrawer.querySelector('#ts-phone-qr-box');
      const statusEl = phoneDrawer.querySelector('#ts-phone-status');
      try {
        const apiFn = window.StudioHost?.apiFetch || window.apiFetch || fetch;
        const r = await apiFn('/api/themes', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: jsonStr,
        });
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        const d = await r.json();
        const qrRes = await apiFn(d.qr_path || `/api/themes/${encodeURIComponent(d.id)}/qr.svg`);
        if (qrRes.ok) {
          const svg = await qrRes.text();
          qrBox.innerHTML = `<div class="ts-qr-svg">${svg}</div>`;
          statusEl.innerHTML = `Scan with your phone camera to open &amp; import <code>${esc(d.filename || `${slug}.modesty-theme.json`)}</code> directly into Modesty iOS or Android.`;
        } else {
          throw new Error('QR unavailable');
        }
      } catch {
        qrBox.innerHTML = '<div class="card-sub">Gateway sync unavailable — use Download or Copy JSON to share to your phone.</div>';
        statusEl.textContent = 'Download the .modesty-theme.json file and AirDrop / share it to Modesty on iOS or Android (Settings → Appearance → My Themes → Import).';
      }
    }

    // Event wiring
    nameEl.addEventListener('input', () => { draft.name = nameEl.value; renderPreview(); });
    baseSel.addEventListener('change', () => {
      const pick = BUILTIN_BASES.find((b) => b.id === baseSel.value);
      if (!pick) return;
      draft = newCustomFromBase(pick);
      nameEl.value = draft.name;
      baseSel.value = '';
      renderControls();
      renderPreview();
    });

    host.querySelectorAll('[data-ts-preview]').forEach((btn) => {
      btn.addEventListener('click', () => {
        previewMode = btn.dataset.tsPreview;
        host.querySelectorAll('[data-ts-preview]').forEach((b) => b.classList.toggle('active', b === btn));
        renderPreview();
      });
    });

    host.querySelectorAll('[data-ts-tab]').forEach((btn) => {
      btn.addEventListener('click', () => {
        editorTab = btn.dataset.tsTab;
        host.querySelectorAll('[data-ts-tab]').forEach((b) => b.classList.toggle('active', b === btn));
        renderControls();
      });
    });

    tabBody.addEventListener('click', (e) => {
      const grpBtn = e.target.closest('[data-ts-cgroup]');
      if (grpBtn) {
        openColorGroup = openColorGroup === grpBtn.dataset.tsCgroup ? '' : grpBtn.dataset.tsCgroup;
        renderControls();
        return;
      }
      const bgType = e.target.closest('[data-ts-bgtype]');
      if (bgType) {
        const nextType = bgType.dataset.tsBgtype;
        draft.background = draft.background || {};
        draft.background.type = nextType;
        if (nextType === 'solid') draft.background.color = draft.background.color || draft.colors.background;
        if (nextType === 'gradient' || nextType === 'pattern' || nextType === 'image') {
          if (!Array.isArray(draft.background.colors) || draft.background.colors.length < 2) {
            draft.background.colors = [draft.colors.background, draft.colors.backgroundDeep];
          }
          draft.background.direction = draft.background.direction || 'vertical';
        }
        if (nextType === 'pattern') {
          draft.background.pattern = draft.background.pattern || 'contour';
          draft.background.patternColor = draft.background.patternColor || withAlpha(draft.colors.accent, 0.16);
          draft.background.patternScale = draft.background.patternScale || 1;
        }
        if (nextType === 'image') {
          draft.background.imageFill = draft.background.imageFill || 'cover';
          if (draft.background.imageDim == null) draft.background.imageDim = 0.25;
        }
        renderControls(); renderPreview(); return;
      }
      const dir = e.target.closest('[data-ts-graddir]');
      if (dir) { draft.background.direction = dir.dataset.tsGraddir; renderControls(); renderPreview(); return; }
      const motif = e.target.closest('[data-ts-motif]');
      if (motif) { draft.background.pattern = motif.dataset.tsMotif; renderControls(); renderPreview(); return; }
      const imgFill = e.target.closest('[data-ts-imgfill]');
      if (imgFill) { draft.background.imageFill = imgFill.dataset.tsImgfill; renderControls(); renderPreview(); return; }
      if (e.target.closest('#ts-pick-img-btn')) { tabBody.querySelector('#ts-img-file')?.click(); return; }
      const corner = e.target.closest('[data-ts-corner]');
      if (corner) { draft.shape.corner = corner.dataset.tsCorner; renderControls(); renderPreview(); return; }
      const btnStyle = e.target.closest('[data-ts-btnstyle]');
      if (btnStyle) { draft.shape.buttonStyle = btnStyle.dataset.tsBtnstyle; renderControls(); renderPreview(); return; }
      const emblem = e.target.closest('[data-ts-emblem]');
      if (emblem) { draft.flags.emblem = emblem.dataset.tsEmblem; renderControls(); renderPreview(); return; }
      const scale = e.target.closest('[data-ts-scale]');
      if (scale) { draft.typography.sizeScale = scale.dataset.tsScale; renderControls(); renderPreview(); return; }
      const ls = e.target.closest('[data-ts-linespacing]');
      if (ls) { draft.typography.lineSpacing = ls.dataset.tsLinespacing; renderControls(); renderPreview(); return; }
      const sh = e.target.closest('[data-ts-shadow]');
      if (sh) { draft.effects.shadow = sh.dataset.tsShadow; renderControls(); renderPreview(); return; }
      const an = e.target.closest('[data-ts-anim]');
      if (an) { draft.effects.animation = an.dataset.tsAnim; renderControls(); renderPreview(); return; }
      const dn = e.target.closest('[data-ts-density]');
      if (dn) { draft.effects.density = dn.dataset.tsDensity; renderControls(); renderPreview(); return; }
    });

    tabBody.addEventListener('input', (e) => {
      const t = e.target;
      if (t.dataset.tsColor) {
        const a = parseFloat(t.dataset.tsAlpha || '1');
        draft.colors[t.dataset.tsColor] = withAlpha(t.value, Number.isFinite(a) ? a : 1);
        const hexLbl = t.closest('.ts-color-row')?.querySelector('.ts-color-hex');
        if (hexLbl) hexLbl.textContent = draft.colors[t.dataset.tsColor];
        renderPreview();
      } else if (t.dataset.tsBgsolid) {
        draft.background.color = withAlpha(t.value, 1);
        renderPreview();
      } else if (t.dataset.tsGradstop != null) {
        const idx = Number(t.dataset.tsGradstop);
        if (!Array.isArray(draft.background.colors) || draft.background.colors.length < 2) {
          draft.background.colors = [draft.colors.background, draft.colors.backgroundDeep];
        }
        if (idx === 0) draft.background.colors[0] = withAlpha(t.value, 1);
        else draft.background.colors[draft.background.colors.length - 1] = withAlpha(t.value, 1);
        renderPreview();
      } else if (t.dataset.tsPatcol) {
        const cur = parseHex(draft.background.patternColor) || { a: 0.16 };
        draft.background.patternColor = withAlpha(t.value, cur.a);
        renderPreview();
      } else if (t.dataset.tsPatalpha) {
        const cur = draft.background.patternColor || draft.colors.accent;
        draft.background.patternColor = withAlpha(cur, Number(t.value) / 100);
        const s = t.closest('.ts-slider-field')?.querySelector('strong');
        if (s) s.textContent = `${t.value}%`;
        renderPreview();
      } else if (t.dataset.tsPatscale) {
        draft.background.patternScale = Number(t.value) / 10;
        const s = t.closest('.ts-slider-field')?.querySelector('strong');
        if (s) s.textContent = `${draft.background.patternScale.toFixed(1)}×`;
        renderPreview();
      } else if (t.dataset.tsImgdim) {
        draft.background.imageDim = Number(t.value) / 100;
        const s = t.closest('.ts-slider-field')?.querySelector('strong');
        if (s) s.textContent = `${t.value}%`;
        renderPreview();
      } else if (t.dataset.tsGlass) {
        draft.effects.glass = Number(t.value) / 100;
        const s = t.closest('.ts-slider-field')?.querySelector('strong');
        if (s) s.textContent = `${t.value}%`;
        renderPreview();
      }
    });

    tabBody.addEventListener('change', (e) => {
      const t = e.target;
      if (t.dataset.tsFont) {
        draft.typography[t.dataset.tsFont] = t.value;
        renderPreview();
      } else if (t.dataset.tsIslight) {
        draft.flags.isLight = Boolean(t.checked);
        renderPreview();
      } else if (t.id === 'ts-img-file' && t.files?.[0]) {
        const file = t.files[0];
        const reader = new FileReader();
        reader.onload = () => {
          const ref = `bg-${Date.now().toString(36)}-${file.name.replace(/[^a-zA-Z0-9._-]/g, '_')}`;
          saveImgAsset(ref, String(reader.result || ''));
          draft.background.imageRef = ref;
          renderControls();
          renderPreview();
        };
        reader.readAsDataURL(file);
      }
    });

    host.querySelector('#ts-save-btn').addEventListener('click', () => saveDraft(false));
    host.querySelector('#ts-apply-btn').addEventListener('click', () => saveDraft(true));
    host.querySelector('#ts-send-phone-btn').addEventListener('click', openSendToPhone);
    host.querySelector('#ts-new-btn').addEventListener('click', () => {
      draft = newCustomFromBase(BUILTIN_BASES[0]);
      nameEl.value = draft.name;
      renderControls();
      renderPreview();
    });
    revertBtn.addEventListener('click', () => {
      clearDesktopCustomTheme();
      activeCustomId = '';
      renderLibraryList();
      if (typeof window.showToast === 'function') window.showToast('Reset to built-in theme.', 'ok');
    });

    const importFile = host.querySelector('#ts-import-file');
    host.querySelector('#ts-import-btn').addEventListener('click', () => importFile.click());
    importFile.addEventListener('change', async () => {
      const file = importFile.files?.[0];
      if (!file) return;
      try {
        const parsed = JSON.parse(await file.text());
        if (parsed.schemaVersion !== 1 || !parsed.colors || !parsed.name) {
          throw new Error('Invalid .modesty-theme.json (expected schema v1)');
        }
        draft = validateTheme(parsed).document;
        nameEl.value = draft.name;
        saveDraft(false);
        renderControls();
        renderPreview();
        if (typeof window.showToast === 'function') window.showToast(`Imported "${draft.name}".`, 'ok');
      } catch (err) {
        if (typeof window.showToast === 'function') window.showToast(`Import failed: ${err.message}`, 'err');
      }
      importFile.value = '';
    });

    libGrid.addEventListener('click', (e) => {
      const btn = e.target.closest('[data-ts-lib-act]');
      const card = e.target.closest('[data-ts-lib-id]');
      if (!btn || !card) return;
      const id = card.dataset.tsLibId;
      const doc = library.find((t) => t.id === id);
      if (!doc) return;
      const act = btn.dataset.tsLibAct;
      if (act === 'apply') {
        activeCustomId = doc.id;
        applyDesktopCustomTheme(doc, true);
        renderLibraryList();
      } else if (act === 'edit') {
        draft = cloneDoc(doc);
        nameEl.value = draft.name;
        renderControls();
        renderPreview();
      } else if (act === 'dup') {
        const copy = cloneDoc(doc);
        copy.id = `custom-${Date.now().toString(36)}`;
        copy.name = `${doc.name} Copy`;
        library.unshift(copy);
        saveLibrary(library);
        renderLibraryList();
      } else if (act === 'del') {
        library = library.filter((t) => t.id !== id);
        saveLibrary(library);
        if (activeCustomId === id) {
          clearDesktopCustomTheme();
          activeCustomId = '';
        }
        renderLibraryList();
      }
    });

    renderControls();
    renderPreview();
    renderLibraryList();
  }

  window.ModestyThemeStudio = {
    init: initThemeStudio,
    validateTheme,
    applyDesktopCustomTheme,
    clearDesktopCustomTheme,
    BUILTIN_BASES,
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initThemeStudio);
  } else {
    initThemeStudio();
  }
})();
