// Theme Studio 2.0 — Ground-up desktop & mobile theme workbench for Modesty.
// Full *.modesty-theme.json (schemaVersion 1) parity with Modesty iOS & Android:
//  - All 10 authentic phone built-in presets
//  - Authentic iOS FractalRenderer port (linear-RGB 3-stop FractalRamp + smooth coloring)
//  - Live Canvas thumbnail grids for all 17 classic motifs + all 10 mathematical fractals
//  - Local Palette Alchemy (Accent + Mood + Harmony generator, Shuffle, Image Palette Extractor)
//  - Click-to-Inspect interactive Phone / Desktop / Both preview stage + Clean Canvas toggle
//  - Interactive WCAG 2.1 AA Contrast Inspector + Auto-Fix Guard
//  - 40-step Undo/Redo, Live-on-App preview toggle, drag-and-drop JSON import
//  - My Themes visual gallery + Send to Phone QR / Gateway sync / Download / Copy JSON

(function () {
  'use strict';

  const STORAGE_LIBRARY_KEY = 'modesty_custom_themes_v1';
  const STORAGE_ACTIVE_KEY = 'modesty_active_custom_theme_id';

  const CLASSIC_MOTIFS = [
    { id: 'contour', label: 'Contour' },
    { id: 'spiral', label: 'Spiral' },
    { id: 'stars', label: 'Stars' },
    { id: 'waves', label: 'Waves' },
    { id: 'diamonds', label: 'Diamonds' },
    { id: 'rings', label: 'Rings' },
    { id: 'sparkle', label: 'Sparkle' },
    { id: 'dots', label: 'Dots' },
    { id: 'petals', label: 'Petals' },
    { id: 'circuit', label: 'Circuit' },
    { id: 'grid', label: 'Grid' },
    { id: 'blueprint', label: 'Blueprint' },
    { id: 'stripes', label: 'Stripes' },
    { id: 'scanlines', label: 'Scanlines' },
    { id: 'leaves', label: 'Leaves' },
    { id: 'rays', label: 'Rays' },
    { id: 'hex', label: 'Hex' },
  ];

  const FRACTAL_MOTIFS = [
    { id: 'mandelbrot', label: 'Mandelbrot' },
    { id: 'julia', label: 'Julia Set' },
    { id: 'burningShip', label: 'Burning Ship' },
    { id: 'tricorn', label: 'Tricorn' },
    { id: 'newton', label: 'Newton' },
    { id: 'barnsley', label: 'Barnsley Fern' },
    { id: 'sierpinski', label: 'Sierpinski' },
    { id: 'koch', label: 'Koch Snowflake' },
    { id: 'fractalTree', label: 'Fractal Tree' },
    { id: 'apollonian', label: 'Apollonian' },
  ];

  const FRACTAL_IDS = new Set(FRACTAL_MOTIFS.map((m) => m.id));

  const FONT_CHOICES = [
    { id: 'Chakra Petch', label: 'Chakra Petch', sample: 'Technical precision', stack: "'Chakra Petch', 'Inter', sans-serif" },
    { id: 'Atkinson Hyperlegible', label: 'Atkinson', sample: 'High legibility', stack: "'Atkinson Hyperlegible', 'Inter', sans-serif" },
    { id: 'Fraunces', label: 'Fraunces', sample: 'Editorial serif', stack: "'Fraunces', Georgia, serif" },
    { id: 'Lora', label: 'Lora', sample: 'Warm book serif', stack: "'Lora', Georgia, serif" },
    { id: 'Karla', label: 'Karla', sample: 'Clean grotesque', stack: "'Karla', 'Inter', sans-serif" },
    { id: 'Nunito', label: 'Nunito', sample: 'Friendly rounded', stack: "'Nunito', 'Inter', sans-serif" },
    { id: 'System', label: 'System UI', sample: 'Native platform', stack: "system-ui, -apple-system, 'Inter', sans-serif" },
  ];

  const FONT_PAIRINGS = [
    { id: 'tech', label: 'Technical', heading: 'Chakra Petch', body: 'Chakra Petch' },
    { id: 'editorial', label: 'Editorial', heading: 'Fraunces', body: 'Nunito' },
    { id: 'botanical', label: 'Botanical', heading: 'Lora', body: 'Karla' },
    { id: 'accessible', label: 'Hyperlegible', heading: 'Atkinson Hyperlegible', body: 'Atkinson Hyperlegible' },
    { id: 'native', label: 'System Clean', heading: 'System', body: 'System' },
  ];

  const QUICK_ACCENTS = [
    '#FF7260', '#E8B931', '#409CFF', '#2DD4BF', '#A78BFA', '#F46252',
    '#34D399', '#F472B6', '#FB923C', '#43703F', '#B03060', '#123F73',
  ];

  const MOODS = [
    { id: 'deep-dark', label: 'Deep Dark', light: false },
    { id: 'warm-dark', label: 'Warm Obsidian', light: false },
    { id: 'oled', label: 'OLED Black', light: false },
    { id: 'paper', label: 'Warm Paper', light: true },
    { id: 'daylight', label: 'Crisp Light', light: true },
    { id: 'pastel', label: 'Soft Tint', light: true },
  ];

  const HARMONIES = [
    { id: 'balanced', label: 'Balanced' },
    { id: 'analogous', label: 'Analogous' },
    { id: 'complementary', label: 'Complementary' },
    { id: 'triadic', label: 'Triadic' },
    { id: 'monochrome', label: 'Mono' },
  ];

  const COLOR_GROUPS = [
    {
      id: 'surfaces',
      title: 'Surfaces',
      tokens: [
        ['background', 'Background'],
        ['backgroundDeep', 'Deep Canvas'],
        ['surface', 'Card Surface'],
        ['surfaceMuted', 'Muted Surface'],
      ],
    },
    {
      id: 'bubbles',
      title: 'Chat Bubbles',
      tokens: [
        ['bubbleMine', 'Your Bubble'],
        ['bubbleMineText', 'Your Text'],
        ['bubbleTheirs', 'Assistant Bubble'],
        ['bubbleAgent', 'Agent Bubble'],
      ],
    },
    {
      id: 'text',
      title: 'Text Hierarchy',
      tokens: [
        ['textPrimary', 'Primary Text'],
        ['textSecondary', 'Secondary Text'],
        ['textTertiary', 'Muted Text'],
      ],
    },
    {
      id: 'accents',
      title: 'Accents & Borders',
      tokens: [
        ['accent', 'Primary Accent'],
        ['onAccent', 'Text on Accent'],
        ['secondary', 'Secondary Accent'],
        ['link', 'Links'],
        ['border', 'Border', true],
        ['borderStrong', 'Strong Border', true],
      ],
    },
    {
      id: 'code',
      title: 'Code & Status',
      tokens: [
        ['codeBackground', 'Code Block'],
        ['codeForeground', 'Code Accent'],
        ['codeText', 'Code Text'],
        ['tir', 'Tool & Thinking'],
        ['success', 'Success'],
        ['warning', 'Warning'],
        ['error', 'Error'],
      ],
    },
    {
      id: 'stop',
      title: 'Stop Button & Scrim',
      tokens: [
        ['stopFill', 'Stop Fill'],
        ['stopGlyph', 'Stop Icon'],
        ['scrim', 'Modal Scrim', true],
      ],
    },
  ];

  const TOKEN_TO_GROUP = {};
  for (const g of COLOR_GROUPS) {
    for (const [key] of g.tokens) TOKEN_TO_GROUP[key] = g.id;
  }

  // Exact 10 built-in themes from modesty-ios/Modesty/BuiltinThemes/*.modesty-theme.json
  const PHONE_PRESETS = {
    dark: {
      schemaVersion: 1, id: 'builtin-dark', name: 'Nocturne', baseTheme: 'dark',
      colors: {
        background: '#FF2A2827', backgroundDeep: '#FF1E1C1B', surface: '#FF34312F', surfaceMuted: '#FF3F3C3A',
        bubbleMine: '#FF2B2A2B', bubbleMineText: '#FFF2EEE6', bubbleTheirs: '#FF34312F', bubbleAgent: '#FF3F3C3A',
        textPrimary: '#FFECE8E0', textSecondary: '#FFBCB8B1', textTertiary: '#FFA29E98',
        border: '#1CECE8E0', borderStrong: '#38ECE8E0', accent: '#FFFF7260', onAccent: '#FF181514',
        secondary: '#FF6CF2EA', tir: '#FF6CF2EA', link: '#FF6CF2EA',
        codeBackground: '#FF161514', codeForeground: '#FF6CF2EA', codeText: '#FFE8E4DB',
        success: '#FF6CF2EA', warning: '#FFEAB367', error: '#FFFF7260',
        stopFill: '#FFFF7260', stopGlyph: '#FF181514', scrim: '#80000000',
      },
      background: { type: 'gradient', colors: ['#FF2D2B29', '#FF2A2827', '#FF242221'], direction: 'vertical' },
      shape: { corner: 'soft', buttonStyle: 'keycap' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: false, isInstrument: false, isNative: false, emblem: 'mouse' },
    },
    barbatos: {
      schemaVersion: 1, id: 'builtin-barbatos', name: 'Barbatos', baseTheme: 'barbatos',
      colors: {
        background: '#FF13161D', backgroundDeep: '#FF0D1016', surface: '#FF1B202B', surfaceMuted: '#FF222938',
        bubbleMine: '#FF1E2C47', bubbleMineText: '#FFF1F4FA', bubbleTheirs: '#FF1B202B', bubbleAgent: '#FF222938',
        textPrimary: '#FFF1F4FA', textSecondary: '#FFA4B0C6', textTertiary: '#FF8896AE',
        border: '#1AE2EAF8', borderStrong: '#4DE8B931', accent: '#FFE8B931', onAccent: '#FF0D1016',
        secondary: '#FF3B82F6', tir: '#FF2DD4BF', link: '#FF3B82F6',
        codeBackground: '#FF0A0D12', codeForeground: '#FF2DD4BF', codeText: '#FFE5EBF5',
        success: '#FF34D399', warning: '#FFF59E0B', error: '#FFFA626C',
        stopFill: '#FFE8B931', stopGlyph: '#FF0D1016', scrim: '#80000000',
      },
      background: { type: 'solid', color: '#FF13161D' },
      shape: { corner: 'soft', buttonStyle: 'keycap' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: false, isInstrument: false, isNative: false, emblem: 'barbatos' },
    },
    tekkadan: {
      schemaVersion: 1, id: 'builtin-tekkadan', name: 'Tekkadan', baseTheme: 'tekkadan',
      colors: {
        background: '#FF171211', backgroundDeep: '#FF100C0B', surface: '#FF221A18', surfaceMuted: '#FF2D221F',
        bubbleMine: '#FF3B1D1B', bubbleMineText: '#FFF2E7D8', bubbleTheirs: '#FF221A18', bubbleAgent: '#FF2D221F',
        textPrimary: '#FFF2E7D8', textSecondary: '#FFBCA897', textTertiary: '#FF9C8A7C',
        border: '#1AF2E7D8', borderStrong: '#57DC3A2B', accent: '#FFF46252', onAccent: '#FF160D0C',
        secondary: '#FFD4A13B', tir: '#FFD4A13B', link: '#FFD4A13B',
        codeBackground: '#FF0E0A09', codeForeground: '#FFD4A13B', codeText: '#FFEEE3D6',
        success: '#FF6FA872', warning: '#FFE59A38', error: '#FFF86460',
        stopFill: '#FFF46252', stopGlyph: '#FF160D0C', scrim: '#80000000',
      },
      background: { type: 'solid', color: '#FF171211' },
      shape: { corner: 'soft', buttonStyle: 'keycap' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: false, isInstrument: false, isNative: false, emblem: 'tekkadan' },
    },
    native: {
      schemaVersion: 1, id: 'builtin-native', name: 'Native OLED', baseTheme: 'native',
      colors: {
        background: '#FF000000', backgroundDeep: '#FF000000', surface: '#FF1C1C1E', surfaceMuted: '#FF2C2C2E',
        bubbleMine: '#FF0068DA', bubbleMineText: '#FFFFFFFF', bubbleTheirs: '#FF1C1C1E', bubbleAgent: '#FF2C2C2E',
        textPrimary: '#FFFFFFFF', textSecondary: '#FFAEAEB2', textTertiary: '#FF929298',
        border: '#1CFFFFFF', borderStrong: '#2EFFFFFF', accent: '#FF409CFF', onAccent: '#FF060C16',
        secondary: '#FF5E5CE6', tir: '#FF64D2FF', link: '#FF64D2FF',
        codeBackground: '#FF141416', codeForeground: '#FF64D2FF', codeText: '#FFEBEBF5',
        success: '#FF30D158', warning: '#FFFFA618', error: '#FFFF584E',
        stopFill: '#FF409CFF', stopGlyph: '#FF060C16', scrim: '#80000000',
      },
      background: { type: 'solid', color: '#FF000000' },
      shape: { corner: 'soft', buttonStyle: 'filled' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: false, isInstrument: false, isNative: true, emblem: 'mouse' },
    },
    instrument: {
      schemaVersion: 1, id: 'builtin-instrument', name: 'Instrument', baseTheme: 'instrument',
      colors: {
        background: '#FFDFDED9', backgroundDeep: '#FFD2D1CB', surface: '#FFEEEDE8', surfaceMuted: '#FFD8D7D1',
        bubbleMine: '#FF2E2D2A', bubbleMineText: '#FFF4F3EE', bubbleTheirs: '#FFEEEDE8', bubbleAgent: '#FFD8D7D1',
        textPrimary: '#FF161614', textSecondary: '#FF4A4944', textTertiary: '#FF5E5C56',
        border: '#33141412', borderStrong: '#52141412', accent: '#FFB0320E', onAccent: '#FFFFFFFF',
        secondary: '#FF191918', tir: '#FF2563EB', link: '#FF191918',
        codeBackground: '#FFD3D2CC', codeForeground: '#FFA62C18', codeText: '#FF161614',
        success: '#FF0E6842', warning: '#FF845206', error: '#FFAE221C',
        stopFill: '#FFB0320E', stopGlyph: '#FFFFFFFF', scrim: '#80000000',
      },
      background: { type: 'gradient', colors: ['#FFE7E6E1', '#FFDFDED9', '#FFD5D4CE'], direction: 'vertical' },
      shape: { corner: 'soft', buttonStyle: 'keycap' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: true, isInstrument: true, isNative: false, emblem: 'mouse' },
    },
    light: {
      schemaVersion: 1, id: 'builtin-light', name: 'Paper', baseTheme: 'light',
      colors: {
        background: '#FFEDE9DF', backgroundDeep: '#FFDDD9CE', surface: '#FFF7F4EC', surfaceMuted: '#FFE3DED2',
        bubbleMine: '#FFDDD9CE', bubbleMineText: '#FF2B2825', bubbleTheirs: '#FFF7F4EC', bubbleAgent: '#FFE3DED2',
        textPrimary: '#FF2B2825', textSecondary: '#FF605C56', textTertiary: '#FF666460',
        border: '#14000000', borderStrong: '#26000000', accent: '#FFBA3022', onAccent: '#FFFFFFFF',
        secondary: '#FF1F7A75', tir: '#FF1F7A75', link: '#FFBA3022',
        codeBackground: '#FFF0EDE6', codeForeground: '#FFAC2C1E', codeText: '#FF24221E',
        success: '#FF167042', warning: '#FF92520A', error: '#FFB62A2A',
        stopFill: '#FFBA3022', stopGlyph: '#FFFFFFFF', scrim: '#80000000',
      },
      background: { type: 'solid', color: '#FFEDE9DF' },
      shape: { corner: 'soft', buttonStyle: 'keycap' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: true, isInstrument: false, isNative: false, emblem: 'mouse' },
    },
    classicLight: {
      schemaVersion: 1, id: 'builtin-classicLight', name: 'Classic Light', baseTheme: 'classicLight',
      colors: {
        background: '#FFFFFFFF', backgroundDeep: '#FFE8ECF1', surface: '#FFF7F9FC', surfaceMuted: '#FFE3E9F2',
        bubbleMine: '#FF14467F', bubbleMineText: '#FFFFFFFF', bubbleTheirs: '#FFF7F9FC', bubbleAgent: '#FFE3E9F2',
        textPrimary: '#FF0F2447', textSecondary: '#FF33486B', textTertiary: '#FF40557A',
        border: '#29102A54', borderStrong: '#4D102A54', accent: '#FF123F73', onAccent: '#FFFFFFFF',
        secondary: '#FF175E9E', tir: '#FF123F73', link: '#FF175E9E',
        codeBackground: '#FFEEF2F7', codeForeground: '#FF123F73', codeText: '#FF0F2447',
        success: '#FF14632D', warning: '#FF8A5A00', error: '#FFB3261E',
        stopFill: '#FF123F73', stopGlyph: '#FFFFFFFF', scrim: '#80000000',
      },
      background: { type: 'solid', color: '#FFFFFFFF' },
      shape: { corner: 'soft', buttonStyle: 'keycap' },
      typography: { headingFont: 'Atkinson Hyperlegible', bodyFont: 'Atkinson Hyperlegible', monoFont: 'System Monospaced', sizeScale: 'xl', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: true, isInstrument: false, isNative: false, emblem: 'mouse' },
    },
    rose: {
      schemaVersion: 1, id: 'builtin-rose', name: 'Rose', baseTheme: 'rose',
      colors: {
        background: '#FFFAF3EC', backgroundDeep: '#FFF1E2D8', surface: '#FFFFF9F4', surfaceMuted: '#FFF6E3DA',
        bubbleMine: '#FFF2D7CE', bubbleMineText: '#FF4A2C36', bubbleTheirs: '#FFFFF9F4', bubbleAgent: '#FFF6E3DA',
        textPrimary: '#FF4A2C36', textSecondary: '#FF7A5560', textTertiary: '#FF7D5A66',
        border: '#1A4A2C36', borderStrong: '#334A2C36', accent: '#FFB03060', onAccent: '#FFFFFFFF',
        secondary: '#FFA34A68', tir: '#FF9C3D66', link: '#FFA34A68',
        codeBackground: '#FFF7E9E1', codeForeground: '#FFA02854', codeText: '#FF4A2C36',
        success: '#FF2E7D4F', warning: '#FF9A6206', error: '#FFB3261E',
        stopFill: '#FFB03060', stopGlyph: '#FFFFFFFF', scrim: '#80000000',
      },
      background: { type: 'solid', color: '#FFFAF3EC' },
      shape: { corner: 'rounded', buttonStyle: 'keycap' },
      typography: { headingFont: 'Fraunces', bodyFont: 'Nunito', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: true, isInstrument: false, isNative: false, emblem: 'mouse' },
    },
    sage: {
      schemaVersion: 1, id: 'builtin-sage', name: 'Sage', baseTheme: 'sage',
      colors: {
        background: '#FFF6F5EC', backgroundDeep: '#FFE3E7D3', surface: '#FFFCFBF4', surfaceMuted: '#FFE7EBD8',
        bubbleMine: '#FFDDE5CB', bubbleMineText: '#FF2E3B2C', bubbleTheirs: '#FFFCFBF4', bubbleAgent: '#FFE7EBD8',
        textPrimary: '#FF2E3B2C', textSecondary: '#FF55654F', textTertiary: '#FF5F7059',
        border: '#1A2E3B2C', borderStrong: '#332E3B2C', accent: '#FF43703F', onAccent: '#FFFFFFFF',
        secondary: '#FFA05228', tir: '#FF43703F', link: '#FFA05228',
        codeBackground: '#FFEFF0E2', codeForeground: '#FF3E6038', codeText: '#FF2E3B2C',
        success: '#FF2F6B33', warning: '#FF8F5E06', error: '#FFB3261E',
        stopFill: '#FF43703F', stopGlyph: '#FFFFFFFF', scrim: '#80000000',
      },
      background: { type: 'solid', color: '#FFF6F5EC' },
      shape: { corner: 'rounded', buttonStyle: 'keycap' },
      typography: { headingFont: 'Lora', bodyFont: 'Karla', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: true, isInstrument: false, isNative: false, emblem: 'mouse' },
    },
    system: {
      schemaVersion: 1, id: 'builtin-system', name: 'System', baseTheme: 'system',
      colors: {
        background: '#FF2A2827', backgroundDeep: '#FF1E1C1B', surface: '#FF34312F', surfaceMuted: '#FF3F3C3A',
        bubbleMine: '#FF2B2A2B', bubbleMineText: '#FFF2EEE6', bubbleTheirs: '#FF34312F', bubbleAgent: '#FF3F3C3A',
        textPrimary: '#FFECE8E0', textSecondary: '#FFBCB8B1', textTertiary: '#FFA29E98',
        border: '#1CECE8E0', borderStrong: '#38ECE8E0', accent: '#FFFF7260', onAccent: '#FF181514',
        secondary: '#FF6CF2EA', tir: '#FF6CF2EA', link: '#FF6CF2EA',
        codeBackground: '#FF161514', codeForeground: '#FF6CF2EA', codeText: '#FFE8E4DB',
        success: '#FF6CF2EA', warning: '#FFEAB367', error: '#FFFF7260',
        stopFill: '#FFFF7260', stopGlyph: '#FF181514', scrim: '#80000000',
      },
      background: { type: 'gradient', colors: ['#FF2D2B29', '#FF2A2827', '#FF242221'], direction: 'vertical' },
      shape: { corner: 'soft', buttonStyle: 'keycap' },
      typography: { headingFont: 'Chakra Petch', bodyFont: 'Chakra Petch', monoFont: 'System Monospaced', sizeScale: 'm', lineSpacing: 'normal' },
      effects: { glass: 0.0, shadow: 'standard', animation: 'full', density: 'cozy' },
      flags: { isLight: false, isInstrument: false, isNative: false, emblem: 'mouse' },
    },
  };

  // ── Color & WCAG 2.1 AA Helpers ────────────────────────────────────────────
  function clone(obj) { return JSON.parse(JSON.stringify(obj)); }

  function slugify(name) {
    return String(name || 'custom-theme')
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-+|-+$/g, '')
      .slice(0, 48) || 'custom-theme';
  }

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
    return { a: 1, r: 0.15, g: 0.15, b: 0.15 };
  }

  function isValidHex(str) {
    const s = String(str || '').trim().replace(/^#/, '');
    return /^[0-9a-fA-F]{6}$/.test(s) || /^[0-9a-fA-F]{8}$/.test(s);
  }

  function normalizeAarrggbb(str, fallbackAlphaHex) {
    const s = String(str || '').trim().replace(/^#/, '').toUpperCase();
    if (/^[0-9A-F]{8}$/.test(s)) return '#' + s;
    if (/^[0-9A-F]{6}$/.test(s)) return '#' + (fallbackAlphaHex || 'FF') + s;
    return null;
  }

  function toAarrggbb(c) {
    const h = (v) => Math.max(0, Math.min(255, Math.round(v * 255))).toString(16).padStart(2, '0').toUpperCase();
    return `#${h(c.a)}${h(c.r)}${h(c.g)}${h(c.b)}`;
  }

  function toRgb6(hex) {
    const c = parseHex(hex);
    const h = (v) => Math.max(0, Math.min(255, Math.round(v * 255))).toString(16).padStart(2, '0');
    return `#${h(c.r)}${h(c.g)}${h(c.b)}`;
  }

  function toCssColor(hex) {
    const c = parseHex(hex);
    const r = Math.round(c.r * 255);
    const g = Math.round(c.g * 255);
    const b = Math.round(c.b * 255);
    if (c.a >= 0.996) return `rgb(${r}, ${g}, ${b})`;
    return `rgba(${r}, ${g}, ${b}, ${Number(c.a.toFixed(3))})`;
  }

  function setRgbPreserveAlpha(existingHex, newRgb6) {
    const prev = parseHex(existingHex);
    const next = parseHex(newRgb6);
    return toAarrggbb({ a: prev.a, r: next.r, g: next.g, b: next.b });
  }

  function setAlphaPreserveRgb(existingHex, alpha01) {
    const prev = parseHex(existingHex);
    return toAarrggbb({ a: Math.max(0, Math.min(1, alpha01)), r: prev.r, g: prev.g, b: prev.b });
  }

  function rgbToHsl(r, g, b) {
    const max = Math.max(r, g, b), min = Math.min(r, g, b);
    let h = 0, s = 0;
    const l = (max + min) / 2;
    if (max !== min) {
      const d = max - min;
      s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
      switch (max) {
        case r: h = ((g - b) / d + (g < b ? 6 : 0)) / 6; break;
        case g: h = ((b - r) / d + 2) / 6; break;
        case b: h = ((r - g) / d + 4) / 6; break;
      }
    }
    return { h: h * 360, s, l };
  }

  function hslToHex(h, s, l, a = 1) {
    h = ((h % 360) + 360) % 360;
    s = Math.max(0, Math.min(1, s));
    l = Math.max(0, Math.min(1, l));
    const c = (1 - Math.abs(2 * l - 1)) * s;
    const x = c * (1 - Math.abs(((h / 60) % 2) - 1));
    const m = l - c / 2;
    let r = 0, g = 0, b = 0;
    if (h < 60) { r = c; g = x; }
    else if (h < 120) { r = x; g = c; }
    else if (h < 180) { g = c; b = x; }
    else if (h < 240) { g = x; b = c; }
    else if (h < 300) { r = x; b = c; }
    else { r = c; b = x; }
    return toAarrggbb({ a, r: r + m, g: g + m, b: b + m });
  }

  function composite(fg, bg) {
    const a = fg.a;
    return {
      a: 1,
      r: fg.r * a + bg.r * (1 - a),
      g: fg.g * a + bg.g * (1 - a),
      b: fg.b * a + bg.b * (1 - a),
    };
  }

  function srgbToLin(c) { return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4); }
  function linToSrgb(x) {
    const v = Math.max(0, x);
    return v <= 0.0031308 ? v * 12.92 : 1.055 * Math.pow(v, 1 / 2.4) - 0.055;
  }

  function relLum(c) {
    return 0.2126 * srgbToLin(c.r) + 0.7152 * srgbToLin(c.g) + 0.0722 * srgbToLin(c.b);
  }

  function contrastRatio(fgHex, bgHex) {
    const bg = parseHex(bgHex);
    const fg = composite(parseHex(fgHex), bg);
    const l1 = relLum(fg), l2 = relLum(bg);
    return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
  }

  function nudgeTowardContrast(fgHex, bgHex, target) {
    if (contrastRatio(fgHex, bgHex) >= target) return fgHex;
    const fg = parseHex(fgHex);
    const bg = parseHex(bgHex);
    const bgLum = relLum(bg);
    const towardWhite = bgLum < 0.179;
    const goal = towardWhite ? { r: 1, g: 1, b: 1 } : { r: 0, g: 0, b: 0 };
    let lo = 0, hi = 1;
    for (let i = 0; i < 14; i++) {
      const mid = (lo + hi) / 2;
      const cand = toAarrggbb({
        a: fg.a,
        r: fg.r + (goal.r - fg.r) * mid,
        g: fg.g + (goal.g - fg.g) * mid,
        b: fg.b + (goal.b - fg.b) * mid,
      });
      if (contrastRatio(cand, bgHex) >= target) hi = mid;
      else lo = mid;
    }
    return toAarrggbb({
      a: fg.a,
      r: fg.r + (goal.r - fg.r) * hi,
      g: fg.g + (goal.g - fg.g) * hi,
      b: fg.b + (goal.b - fg.b) * hi,
    });
  }

  const WCAG_PAIRS = [
    ['textPrimary', 'background', 4.5, 'Body / Canvas'],
    ['textPrimary', 'surface', 4.5, 'Body / Surface'],
    ['textSecondary', 'background', 4.5, 'Secondary / Canvas'],
    ['textSecondary', 'surface', 4.5, 'Secondary / Surface'],
    ['textTertiary', 'surface', 4.5, 'Muted / Surface'],
    ['bubbleMineText', 'bubbleMine', 4.5, 'Your Bubble'],
    ['textPrimary', 'bubbleTheirs', 4.5, 'Assistant Bubble'],
    ['onAccent', 'accent', 4.5, 'Button Label'],
    ['codeText', 'codeBackground', 4.5, 'Code Text'],
    ['codeForeground', 'codeBackground', 4.5, 'Code Accent'],
    ['stopGlyph', 'stopFill', 4.5, 'Stop Button'],
    ['link', 'surface', 4.5, 'Link / Surface'],
    ['success', 'surface', 3.0, 'Success Badge'],
    ['warning', 'surface', 3.0, 'Warning Badge'],
    ['error', 'surface', 3.0, 'Error Badge'],
    ['tir', 'surface', 3.0, 'Tool Accent'],
  ];

  function evaluateContrast(doc) {
    const c = doc.colors;
    return WCAG_PAIRS.map(([fgKey, bgKey, minRatio, label]) => {
      const ratio = contrastRatio(c[fgKey], c[bgKey]);
      return { fgKey, bgKey, minRatio, label, ratio, pass: ratio >= minRatio };
    });
  }

  function validateAndRepairTheme(doc, autoFix) {
    const out = clone(doc);
    const nudged = [];
    if (autoFix !== false) {
      const c = out.colors;
      for (const [fgKey, bgKey, minRatio, label] of WCAG_PAIRS) {
        if (!c[fgKey] || !c[bgKey]) continue;
        const fixed = nudgeTowardContrast(c[fgKey], c[bgKey], minRatio);
        if (fixed !== c[fgKey]) {
          c[fgKey] = fixed;
          nudged.push({ fgKey, label });
        }
      }
    }
    const checks = evaluateContrast(out);
    const passCount = checks.filter((x) => x.pass).length;
    return { doc: out, nudged, checks, passCount, total: checks.length };
  }

  // ── Local Palette Alchemy Generator ────────────────────────────────────────
  function generateHarmoniousPalette(accentHex, moodId, harmonyId) {
    const rgb = parseHex(accentHex);
    const baseHsl = rgbToHsl(rgb.r, rgb.g, rgb.b);
    const h = baseHsl.h;
    const s = Math.max(0.42, Math.min(0.92, baseHsl.s || 0.72));

    let secH = (h + 185) % 360;
    let tirH = (h + 165) % 360;
    if (harmonyId === 'analogous') { secH = (h + 32) % 360; tirH = (h - 32 + 360) % 360; }
    else if (harmonyId === 'complementary') { secH = (h + 180) % 360; tirH = (h + 195) % 360; }
    else if (harmonyId === 'triadic') { secH = (h + 120) % 360; tirH = (h + 240) % 360; }
    else if (harmonyId === 'monochrome') { secH = h; tirH = h; }

    const isLight = moodId === 'paper' || moodId === 'daylight' || moodId === 'pastel';
    let bg, bgDeep, surface, surfaceMuted, bubbleMine, bubbleMineText, textP, textS, textT;
    let accent, onAccent, secondary, tir, codeBg, codeFg, codeText, border, borderStrong;
    let gradStops;

    if (moodId === 'oled') {
      bg = '#FF000000';
      bgDeep = '#FF000000';
      surface = hslToHex(h, 0.08, 0.10);
      surfaceMuted = hslToHex(h, 0.10, 0.16);
      bubbleMine = hslToHex(h, Math.min(0.75, s), 0.36);
      bubbleMineText = '#FFFFFFFF';
      textP = '#FFFFFFFF';
      textS = '#FFB4B8C0';
      textT = '#FF8D929C';
      accent = hslToHex(h, Math.min(0.92, s), 0.62);
      onAccent = '#FF090B10';
      secondary = hslToHex(secH, 0.72, 0.65);
      tir = hslToHex(tirH, 0.68, 0.64);
      codeBg = '#FF0C0D10';
      codeFg = secondary;
      codeText = '#FFEAECEF';
      border = '#1EFFFFFF';
      borderStrong = hslToHex(h, 0.65, 0.62, 0.36);
      gradStops = ['#FF0A0B0E', '#FF000000'];
    } else if (moodId === 'warm-dark') {
      const warmH = (h * 0.25 + 24 * 0.75) % 360;
      bg = hslToHex(warmH, 0.11, 0.13);
      bgDeep = hslToHex(warmH, 0.13, 0.09);
      surface = hslToHex(warmH, 0.11, 0.18);
      surfaceMuted = hslToHex(warmH, 0.11, 0.23);
      bubbleMine = hslToHex(h, Math.min(0.45, s * 0.6), 0.24);
      bubbleMineText = '#FFF3ECE2';
      textP = '#FFEFE9DF';
      textS = '#FFC0B6AA';
      textT = '#FF9C9389';
      accent = hslToHex(h, Math.min(0.88, s), 0.64);
      onAccent = '#FF171311';
      secondary = hslToHex(secH, 0.68, 0.66);
      tir = hslToHex(tirH, 0.64, 0.64);
      codeBg = hslToHex(warmH, 0.14, 0.08);
      codeFg = secondary;
      codeText = '#FFECE5DA';
      border = '#1CEFE9DF';
      borderStrong = hslToHex(h, 0.58, 0.60, 0.38);
      gradStops = [hslToHex(warmH, 0.12, 0.15), bg, bgDeep];
    } else if (!isLight) {
      // deep-dark
      bg = hslToHex(h, 0.20, 0.10);
      bgDeep = hslToHex(h, 0.22, 0.07);
      surface = hslToHex(h, 0.19, 0.15);
      surfaceMuted = hslToHex(h, 0.18, 0.20);
      bubbleMine = hslToHex(h, Math.min(0.50, s * 0.68), 0.25);
      bubbleMineText = '#FFF2F5FA';
      textP = '#FFF0F3F9';
      textS = '#FFAAB4C8';
      textT = '#FF8A96AC';
      accent = hslToHex(h, Math.min(0.90, s), 0.62);
      onAccent = '#FF0D1016';
      secondary = hslToHex(secH, 0.72, 0.66);
      tir = hslToHex(tirH, 0.68, 0.64);
      codeBg = hslToHex(h, 0.24, 0.06);
      codeFg = secondary;
      codeText = '#FFE6ECF5';
      border = '#1CE2EAF8';
      borderStrong = hslToHex(h, 0.64, 0.60, 0.40);
      gradStops = [hslToHex(h, 0.22, 0.13), bg, bgDeep];
    } else if (moodId === 'paper') {
      bg = hslToHex(38, 0.24, 0.91);
      bgDeep = hslToHex(36, 0.20, 0.85);
      surface = hslToHex(40, 0.34, 0.96);
      surfaceMuted = hslToHex(38, 0.22, 0.87);
      bubbleMine = hslToHex(h, Math.min(0.32, s * 0.45), 0.85);
      bubbleMineText = hslToHex(h, 0.24, 0.18);
      textP = '#FF272420';
      textS = '#FF5C564E';
      textT = '#FF69635B';
      accent = hslToHex(h, Math.min(0.78, s), 0.40);
      onAccent = '#FFFFFFFF';
      secondary = hslToHex(secH, 0.58, 0.36);
      tir = hslToHex(tirH, 0.56, 0.36);
      codeBg = hslToHex(38, 0.22, 0.89);
      codeFg = accent;
      codeText = '#FF24211D';
      border = '#1A272420';
      borderStrong = hslToHex(h, 0.45, 0.35, 0.32);
      gradStops = ['#FFF4F0E7', bg];
    } else if (moodId === 'pastel') {
      bg = hslToHex(h, 0.36, 0.95);
      bgDeep = hslToHex(h, 0.32, 0.89);
      surface = hslToHex(h, 0.40, 0.985);
      surfaceMuted = hslToHex(h, 0.30, 0.91);
      bubbleMine = hslToHex(h, 0.42, 0.86);
      bubbleMineText = hslToHex(h, 0.32, 0.20);
      textP = hslToHex(h, 0.30, 0.18);
      textS = hslToHex(h, 0.20, 0.36);
      textT = hslToHex(h, 0.18, 0.42);
      accent = hslToHex(h, Math.min(0.75, s), 0.40);
      onAccent = '#FFFFFFFF';
      secondary = hslToHex(secH, 0.56, 0.38);
      tir = hslToHex(tirH, 0.52, 0.38);
      codeBg = hslToHex(h, 0.30, 0.92);
      codeFg = accent;
      codeText = textP;
      border = hslToHex(h, 0.30, 0.20, 0.12);
      borderStrong = hslToHex(h, 0.45, 0.38, 0.30);
      gradStops = [surface, bg];
    } else {
      // daylight
      bg = '#FFFBFCFD';
      bgDeep = hslToHex(h, 0.14, 0.92);
      surface = '#FFFFFFFF';
      surfaceMuted = hslToHex(h, 0.14, 0.94);
      bubbleMine = hslToHex(h, Math.min(0.72, s), 0.34);
      bubbleMineText = '#FFFFFFFF';
      textP = '#FF131924';
      textS = '#FF434E60';
      textT = '#FF556073';
      accent = hslToHex(h, Math.min(0.82, s), 0.38);
      onAccent = '#FFFFFFFF';
      secondary = hslToHex(secH, 0.62, 0.36);
      tir = hslToHex(tirH, 0.60, 0.36);
      codeBg = hslToHex(h, 0.14, 0.95);
      codeFg = accent;
      codeText = '#FF131924';
      border = '#1A131924';
      borderStrong = hslToHex(h, 0.50, 0.38, 0.34);
      gradStops = ['#FFFFFFFF', '#FFF2F5F9'];
    }

    return {
      isLight,
      gradStops,
      colors: {
        background: bg,
        backgroundDeep: bgDeep,
        surface,
        surfaceMuted,
        bubbleMine,
        bubbleMineText,
        bubbleTheirs: surface,
        bubbleAgent: surfaceMuted,
        textPrimary: textP,
        textSecondary: textS,
        textTertiary: textT,
        border,
        borderStrong,
        accent,
        onAccent,
        secondary,
        tir,
        link: secondary,
        codeBackground: codeBg,
        codeForeground: codeFg,
        codeText,
        success: isLight ? '#FF166F42' : '#FF34D399',
        warning: isLight ? '#FF8F5806' : '#FFF59E0B',
        error: isLight ? '#FFB3261E' : '#FFFA626C',
        stopFill: accent,
        stopGlyph: onAccent,
        scrim: '#80000000',
      },
    };
  }

  function synthesizeFromXY(x, y, hue, vibrancy, harmonyId) {
    const cx = Math.max(0, Math.min(1, Number(x)));
    const cy = Math.max(0, Math.min(1, Number(y)));
    const h = ((Number(hue) || 0) % 360 + 360) % 360;
    const vib = Math.max(0.25, Math.min(1, Number(vibrancy) || 0.78));

    let secH = (h + 185) % 360;
    let tirH = (h + 165) % 360;
    if (harmonyId === 'analogous') { secH = (h + 32) % 360; tirH = (h - 32 + 360) % 360; }
    else if (harmonyId === 'complementary') { secH = (h + 180) % 360; tirH = (h + 195) % 360; }
    else if (harmonyId === 'triadic') { secH = (h + 120) % 360; tirH = (h + 240) % 360; }
    else if (harmonyId === 'monochrome') { secH = h; tirH = h; }

    // X maps Cool Slate (218deg) <-> Neutral <-> Warm Amber/Espresso (32deg)
    const tempBias = (cx - 0.5) * 2; // -1 cool .. +1 warm
    const baseHue = tempBias < 0 ? 216 + tempBias * 14 : 30 + (1 - tempBias) * 10;
    const baseSat = Math.abs(tempBias) * 0.24 + 0.03;
    const isLight = cy > 0.56;
    const isOled = cy < 0.09;

    let bg, bgDeep, surface, surfaceMuted, bubbleMine, bubbleMineText, textP, textS, textT;
    let accent, onAccent, secondary, tir, codeBg, codeFg, codeText, border, borderStrong, gradStops;

    if (!isLight) {
      const darkT = Math.min(1, cy / 0.56); // 0 = OLED, 1 = studio charcoal
      const bgL = isOled ? 0.0 : 0.055 + darkT * 0.115;
      const deepL = isOled ? 0.0 : Math.max(0.025, bgL - 0.035);
      const surfL = isOled ? 0.095 : bgL + 0.048;
      const mutedL = isOled ? 0.15 : bgL + 0.092;
      bg = isOled ? '#FF000000' : hslToHex(baseHue, baseSat, bgL);
      bgDeep = isOled ? '#FF000000' : hslToHex(baseHue, baseSat * 1.1, deepL);
      surface = hslToHex(baseHue, baseSat * 0.92, surfL);
      surfaceMuted = hslToHex(baseHue, baseSat * 0.85, mutedL);
      bubbleMine = hslToHex(h, Math.min(0.65, vib * 0.62), isOled ? 0.34 : 0.24 + darkT * 0.04);
      bubbleMineText = '#FFF3F5FA';
      textP = tempBias > 0.15 ? '#FFF2ECE3' : '#FFF1F4FA';
      textS = hslToHex(baseHue, baseSat * 0.55, 0.72);
      textT = hslToHex(baseHue, baseSat * 0.45, 0.59);
      accent = hslToHex(h, Math.min(0.95, vib), 0.60);
      onAccent = '#FF0D1016';
      secondary = hslToHex(secH, Math.min(0.85, vib * 0.85), 0.65);
      tir = hslToHex(tirH, Math.min(0.82, vib * 0.82), 0.63);
      codeBg = isOled ? '#FF0A0B0E' : hslToHex(baseHue, baseSat * 1.15, Math.max(0.03, bgL - 0.045));
      codeFg = secondary;
      codeText = '#FFEAEFF7';
      border = '#1CEAEFF7';
      borderStrong = hslToHex(h, Math.min(0.75, vib * 0.75), 0.58, 0.42);
      gradStops = [hslToHex(baseHue, baseSat * 1.05, Math.min(0.22, bgL + 0.025)), bg, bgDeep];
    } else {
      const lightT = Math.min(1, (cy - 0.56) / 0.44); // 0 = warm paper, 1 = crisp white
      const bgL = 0.895 + lightT * 0.09;
      const surfL = Math.min(0.995, bgL + 0.04);
      const mutedL = Math.max(0.82, bgL - 0.045);
      const lSat = baseSat * (1.2 - lightT * 0.55);
      bg = hslToHex(baseHue, lSat, bgL);
      bgDeep = hslToHex(baseHue, lSat * 1.05, Math.max(0.80, bgL - 0.065));
      surface = hslToHex(baseHue, lSat * 0.75, surfL);
      surfaceMuted = hslToHex(baseHue, lSat * 0.95, mutedL);
      const darkBubble = lightT > 0.58;
      bubbleMine = darkBubble
        ? hslToHex(h, Math.min(0.76, vib * 0.8), 0.32)
        : hslToHex(h, Math.min(0.45, vib * 0.52), 0.84);
      bubbleMineText = darkBubble ? '#FFFFFFFF' : hslToHex(baseHue, 0.25, 0.16);
      textP = hslToHex(baseHue, Math.min(0.28, lSat * 1.2), 0.14);
      textS = hslToHex(baseHue, Math.min(0.22, lSat), 0.34);
      textT = hslToHex(baseHue, Math.min(0.20, lSat), 0.41);
      accent = hslToHex(h, Math.min(0.88, vib * 0.92), 0.39);
      onAccent = '#FFFFFFFF';
      secondary = hslToHex(secH, Math.min(0.72, vib * 0.78), 0.36);
      tir = hslToHex(tirH, Math.min(0.70, vib * 0.75), 0.36);
      codeBg = hslToHex(baseHue, lSat * 0.9, Math.max(0.86, bgL - 0.03));
      codeFg = accent;
      codeText = textP;
      border = hslToHex(baseHue, 0.25, 0.16, 0.14);
      borderStrong = hslToHex(h, Math.min(0.60, vib * 0.65), 0.38, 0.34);
      gradStops = [surface, bg];
    }

    return {
      isLight,
      isOled,
      gradStops,
      colors: {
        background: bg, backgroundDeep: bgDeep, surface, surfaceMuted,
        bubbleMine, bubbleMineText, bubbleTheirs: surface, bubbleAgent: surfaceMuted,
        textPrimary: textP, textSecondary: textS, textTertiary: textT,
        border, borderStrong, accent, onAccent, secondary, tir, link: secondary,
        codeBackground: codeBg, codeForeground: codeFg, codeText,
        success: isLight ? '#FF166F42' : '#FF34D399',
        warning: isLight ? '#FF8F5806' : '#FFF59E0B',
        error: isLight ? '#FFB3261E' : '#FFFA626C',
        stopFill: accent, stopGlyph: onAccent, scrim: '#80000000',
      },
    };
  }

  function extractPaletteFromImageDataUrl(dataUrl, cb) {
    const img = new Image();
    img.onload = () => {
      const sz = 56;
      const c = document.createElement('canvas');
      c.width = sz; c.height = sz;
      const ctx = c.getContext('2d');
      ctx.drawImage(img, 0, 0, sz, sz);
      const data = ctx.getImageData(0, 0, sz, sz).data;
      let lumSum = 0, count = 0;
      const buckets = new Array(12).fill(null).map(() => ({ score: 0, r: 0, g: 0, b: 0, w: 0 }));
      for (let i = 0; i < data.length; i += 4) {
        if (data[i + 3] < 128) continue;
        const r = data[i] / 255, g = data[i + 1] / 255, b = data[i + 2] / 255;
        const hsl = rgbToHsl(r, g, b);
        lumSum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
        count++;
        const midBonus = Math.max(0.12, 1 - Math.abs(hsl.l - 0.52) * 1.55);
        const weight = hsl.s * hsl.s * midBonus;
        if (weight > 0.04) {
          const bi = Math.floor(((hsl.h % 360) / 360) * 12) % 12;
          const bk = buckets[bi];
          bk.score += weight;
          bk.r += r * weight;
          bk.g += g * weight;
          bk.b += b * weight;
          bk.w += weight;
        }
      }
      const ranked = buckets
        .filter((b) => b.w > 0)
        .sort((a, b) => b.score - a.score)
        .slice(0, 4)
        .map((b) => toAarrggbb({ a: 1, r: b.r / b.w, g: b.g / b.w, b: b.b / b.w }));
      const avgLum = count ? lumSum / count : 0.25;
      const moodId = avgLum > 0.62 ? 'paper' : avgLum < 0.14 ? 'oled' : 'deep-dark';
      const xyY = avgLum > 0.62 ? 0.78 : avgLum < 0.14 ? 0.05 : 0.26;
      cb({ accentHex: ranked[0] || '#FF409CFF', accents: ranked.length ? ranked : ['#FF409CFF'], moodId, xyY });
    };
    img.onerror = () => cb(null);
    img.src = dataUrl;
  }

  // ── Authentic iOS FractalRenderer + Classic Canvas Motifs ──────────────────
  const FRACTAL_CACHE = new Map();
  const FRACTAL_CACHE_MAX = 64;

  function det(seed) {
    const x = Math.sin(seed * 12.9898) * 43758.5453;
    return x - Math.floor(x);
  }

  function buildFractalRamp(motifHex, stopHexes) {
    const motifSRGB = parseHex(motifHex);
    const stops = (stopHexes && stopHexes.length >= 2 ? stopHexes : [motifHex, motifHex]).map(parseHex);
    const toLin = (c) => ({ r: srgbToLin(c.r), g: srgbToLin(c.g), b: srgbToLin(c.b) });
    const linLum = (c) => 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
    const mixLin = (a, b, t) => ({ r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t });
    const scaleLin = (c, k) => ({ r: c.r * k, g: c.g * k, b: c.b * k });

    const motifLin = toLin({ r: motifSRGB.r, g: motifSRGB.g, b: motifSRGB.b });
    let darkest = stops[0];
    for (const s of stops) {
      if (relLum(s) < relLum(darkest)) darkest = s;
    }
    const baseLin = toLin(darkest);
    const hi = mixLin(motifLin, { r: 1, g: 1, b: 1 }, 0.42);
    const floorLum = relLum(darkest);
    const capLum = Math.max(linLum(hi), linLum(motifLin), floorLum + 0.08);
    const mid = mixLin(baseLin, motifLin, 0.48);
    const rampStops = [
      [0.0, baseLin],
      [0.26, mid],
      [0.56, motifLin],
      [0.84, hi],
      [1.0, motifLin],
    ];

    function colorAt(t) {
      const x = Math.min(Math.max(t, 0), 1);
      for (let i = 1; i < rampStops.length; i++) {
        if (x <= rampStops[i][0]) {
          const [p0, c0] = rampStops[i - 1];
          const [p1, c1] = rampStops[i];
          return mixLin(c0, c1, (x - p0) / Math.max(p1 - p0, 1e-9));
        }
      }
      return rampStops[rampStops.length - 1][1];
    }

    function clamped(c) {
      const l = linLum(c);
      if (l > capLum && l > 0) return scaleLin(c, capLum / l);
      if (l < floorLum && floorLum > 0) {
        let lo = 0, hiT = 1;
        for (let i = 0; i < 10; i++) {
          const m = (lo + hiT) / 2;
          if (linLum(mixLin(c, baseLin, m)) < floorLum) lo = m; else hiT = m;
        }
        return mixLin(c, baseLin, hiT);
      }
      return c;
    }

    return { base: baseLin, motif: motifLin, highlight: hi, colorAt, clamped, mixLin, scaleLin };
  }

  function putLinPixel(data, idx, c) {
    data[idx] = Math.min(255, Math.max(0, Math.round(linToSrgb(c.r) * 255)));
    data[idx + 1] = Math.min(255, Math.max(0, Math.round(linToSrgb(c.g) * 255)));
    data[idx + 2] = Math.min(255, Math.max(0, Math.round(linToSrgb(c.b) * 255)));
    data[idx + 3] = 255;
  }

  function renderFractalBitmap(kind, motifHex, stopHexes, scale, targetW, targetH) {
    // Cap pixel compute at 320px long edge (crisp 2x for thumbnails and fast 60fps on previews)
    const maxEdge = Math.min(320, Math.max(72, Math.max(targetW, targetH)));
    const aspect = targetW / Math.max(1, targetH);
    const w = aspect >= 1 ? Math.round(maxEdge / 4) * 4 : Math.max(48, Math.round((maxEdge * aspect) / 4) * 4);
    const h = aspect >= 1 ? Math.max(48, Math.round((maxEdge / aspect) / 4) * 4) : Math.round(maxEdge / 4) * 4;
    const sBucket = Math.round(Math.max(0.4, scale) * 20) / 20;
    const key = `${kind}|${motifHex}|${(stopHexes || []).join(',')}|${sBucket}|${w}x${h}`;

    if (FRACTAL_CACHE.has(key)) {
      const hit = FRACTAL_CACHE.get(key);
      // Touch LRU
      FRACTAL_CACHE.delete(key);
      FRACTAL_CACHE.set(key, hit);
      return hit;
    }

    const off = document.createElement('canvas');
    off.width = w;
    off.height = h;
    const ctx = off.getContext('2d');
    const ramp = buildFractalRamp(motifHex, stopHexes);
    const zoom = sBucket * sBucket;

    if (kind === 'mandelbrot' || kind === 'julia' || kind === 'burningShip' || kind === 'tricorn') {
      const img = ctx.createImageData(w, h);
      const data = img.data;
      let cx = 0, cy = 0, baseW = 3.1, maxIter = 96;
      if (kind === 'mandelbrot') { cx = -0.745; cy = 0.113; baseW = 0.24; maxIter = 120; }
      else if (kind === 'burningShip') { cx = -1.770; cy = -0.015; baseW = 0.22; maxIter = 120; }
      else if (kind === 'tricorn') { cx = -0.2; cy = 0; baseW = 3.3; maxIter = 96; }
      const viewW = baseW / zoom;
      const viewH = viewW * h / w;
      const invLog2 = 1 / Math.log(2);

      for (let py = 0; py < h; py++) {
        const im0 = cy + (0.5 - py / Math.max(1, h - 1)) * viewH;
        for (let px = 0; px < w; px++) {
          const re0 = cx + (px / Math.max(1, w - 1) - 0.5) * viewW;
          let zr = 0, zi = 0, cr = re0, ci = im0;
          if (kind === 'julia') { zr = re0; zi = im0; cr = -0.7; ci = 0.27015; }
          const idx = (py * w + px) * 4;
          if (kind === 'mandelbrot') {
            const q = (cr - 0.25) * (cr - 0.25) + ci * ci;
            if (q * (q + (cr - 0.25)) < 0.25 * ci * ci || (cr + 1) * (cr + 1) + ci * ci < 0.0625) {
              putLinPixel(data, idx, ramp.base);
              continue;
            }
          }
          let iter = 0, mag2 = zr * zr + zi * zi;
          while (iter < maxIter && mag2 <= 65536) {
            if (kind === 'burningShip') { zr = Math.abs(zr); zi = Math.abs(zi); }
            if (kind === 'tricorn') zi = -zi;
            const nr = zr * zr - zi * zi + cr;
            zi = 2 * zr * zi + ci;
            zr = nr;
            mag2 = zr * zr + zi * zi;
            iter++;
          }
          if (iter >= maxIter) {
            putLinPixel(data, idx, ramp.base);
          } else {
            const mu = iter + 1 - Math.log(Math.log(Math.sqrt(mag2))) * invLog2;
            const t = 1 - Math.exp(-Math.max(mu, 0) * 0.036);
            const band = 0.93 + 0.07 * Math.sin(mu * 1.35);
            putLinPixel(data, idx, ramp.clamped(ramp.scaleLin(ramp.colorAt(t), band)));
          }
        }
      }
      ctx.putImageData(img, 0, 0);
    } else if (kind === 'newton') {
      const img = ctx.createImageData(w, h);
      const data = img.data;
      const maxIter = 42;
      const viewW = 3.2 / zoom;
      const viewH = viewW * h / w;
      const roots = [0, 1, 2].map((k) => [Math.cos((2 * Math.PI * k) / 3), Math.sin((2 * Math.PI * k) / 3)]);
      const basins = [ramp.motif, ramp.highlight, ramp.mixLin(ramp.base, ramp.motif, 0.55)];
      for (let py = 0; py < h; py++) {
        const y0 = (0.5 - py / Math.max(1, h - 1)) * viewH;
        for (let px = 0; px < w; px++) {
          let zr = (px / Math.max(1, w - 1) - 0.5) * viewW;
          let zi = y0;
          let iter = 0, rootIdx = 0;
          for (; iter < maxIter; iter++) {
            const zr2 = zr * zr, zi2 = zi * zi;
            const dRe = 3 * (zr2 - zi2), dIm = 6 * zr * zi;
            const denom = dRe * dRe + dIm * dIm;
            if (denom < 1e-12) break;
            const fRe = zr * (zr2 - 3 * zi2) - 1;
            const fIm = zi * (3 * zr2 - zi2);
            zr -= (fRe * dRe + fIm * dIm) / denom;
            zi -= (fIm * dRe - fRe * dIm) / denom;
            let hit = -1;
            for (let k = 0; k < 3; k++) {
              const dr = zr - roots[k][0], di = zi - roots[k][1];
              if (dr * dr + di * di < 1e-5) { hit = k; break; }
            }
            if (hit >= 0) { rootIdx = hit; break; }
          }
          const shade = Math.max(0.22, 1 - iter / maxIter);
          const col = ramp.clamped(ramp.mixLin(ramp.base, basins[rootIdx], shade));
          putLinPixel(data, (py * w + px) * 4, col);
        }
      }
      ctx.putImageData(img, 0, 0);
    } else {
      // Geometric & IFS fractals with authentic ramp tones
      const linToCss = (c, a = 1) => {
        const r = Math.min(255, Math.max(0, Math.round(linToSrgb(c.r) * 255)));
        const g = Math.min(255, Math.max(0, Math.round(linToSrgb(c.g) * 255)));
        const b = Math.min(255, Math.max(0, Math.round(linToSrgb(c.b) * 255)));
        return `rgba(${r},${g},${b},${a})`;
      };
      ctx.fillStyle = linToCss(ramp.base, 1);
      ctx.fillRect(0, 0, w, h);

      if (kind === 'barnsley') {
        let x = 0, y = 0;
        const pts = Math.min(24000, Math.max(8000, w * h * 0.45));
        const sc = Math.min(w, h) * 0.088 * sBucket;
        for (let i = 0; i < pts; i++) {
          const r = det(i + 17);
          let nx, ny;
          if (r < 0.01) { nx = 0; ny = 0.16 * y; }
          else if (r < 0.86) { nx = 0.85 * x + 0.04 * y; ny = -0.04 * x + 0.85 * y + 1.6; }
          else if (r < 0.93) { nx = 0.20 * x - 0.26 * y; ny = 0.23 * x + 0.22 * y + 1.6; }
          else { nx = -0.15 * x + 0.28 * y; ny = 0.26 * x + 0.24 * y + 0.44; }
          x = nx; y = ny;
          const px = w * 0.52 + x * sc;
          const py = h * 0.94 - y * sc;
          const t = Math.min(1, Math.max(0, y / 10));
          ctx.fillStyle = linToCss(ramp.colorAt(0.35 + t * 0.65), 0.78);
          ctx.fillRect(px, py, 1.35, 1.35);
        }
      } else if (kind === 'sierpinski') {
        const size = Math.min(w, h) * 0.84 * sBucket;
        const cx = w / 2, cy = h * 0.56;
        const triH = size * 0.866;
        const drawTri = (x1, y1, x2, y2, x3, y3, depth) => {
          if (depth <= 0) {
            ctx.beginPath();
            ctx.moveTo(x1, y1); ctx.lineTo(x2, y2); ctx.lineTo(x3, y3); ctx.closePath();
            ctx.fill();
            ctx.stroke();
            return;
          }
          const mx12 = (x1 + x2) / 2, my12 = (y1 + y2) / 2;
          const mx23 = (x2 + x3) / 2, my23 = (y2 + y3) / 2;
          const mx31 = (x3 + x1) / 2, my31 = (y3 + y1) / 2;
          drawTri(x1, y1, mx12, my12, mx31, my31, depth - 1);
          drawTri(mx12, my12, x2, y2, mx23, my23, depth - 1);
          drawTri(mx31, my31, mx23, my23, x3, y3, depth - 1);
        };
        ctx.fillStyle = linToCss(ramp.motif, 0.55);
        ctx.strokeStyle = linToCss(ramp.highlight, 0.85);
        ctx.lineWidth = 0.8;
        drawTri(cx, cy - triH * 0.58, cx - size / 2, cy + triH * 0.42, cx + size / 2, cy + triH * 0.42, 5);
      } else if (kind === 'koch') {
        const rad = Math.min(w, h) * 0.38 * sBucket;
        const cx = w / 2, cy = h / 2;
        let pts = [0, 1, 2].map((i) => {
          const a = (i * 2 * Math.PI) / 3 - Math.PI / 2;
          return [cx + Math.cos(a) * rad, cy + Math.sin(a) * rad];
        });
        for (let iter = 0; iter < 4; iter++) {
          const next = [];
          for (let i = 0; i < pts.length; i++) {
            const p1 = pts[i], p2 = pts[(i + 1) % pts.length];
            const dx = (p2[0] - p1[0]) / 3, dy = (p2[1] - p1[1]) / 3;
            const a = [p1[0] + dx, p1[1] + dy];
            const b = [p1[0] + dx * 2, p1[1] + dy * 2];
            const peak = [a[0] + dx * 0.5 + dy * 0.866, a[1] + dy * 0.5 - dx * 0.866];
            next.push(p1, a, peak, b);
          }
          pts = next;
        }
        ctx.beginPath();
        pts.forEach((p, idx) => (idx === 0 ? ctx.moveTo(p[0], p[1]) : ctx.lineTo(p[0], p[1])));
        ctx.closePath();
        ctx.fillStyle = linToCss(ramp.colorAt(0.45), 0.48);
        ctx.fill();
        ctx.strokeStyle = linToCss(ramp.highlight, 0.92);
        ctx.lineWidth = 1.2;
        ctx.stroke();
      } else if (kind === 'fractalTree') {
        const branch = (x, y, len, ang, depth) => {
          if (depth <= 0 || len < 1.5) return;
          const x2 = x + Math.cos(ang) * len;
          const y2 = y + Math.sin(ang) * len;
          const t = 1 - depth / 9;
          ctx.beginPath();
          ctx.moveTo(x, y); ctx.lineTo(x2, y2);
          ctx.strokeStyle = linToCss(ramp.colorAt(0.32 + t * 0.68), 0.88);
          ctx.lineWidth = Math.max(0.7, depth * 0.55);
          ctx.stroke();
          branch(x2, y2, len * 0.72, ang - 0.40, depth - 1);
          branch(x2, y2, len * 0.72, ang + 0.36, depth - 1);
        };
        branch(w / 2, h * 0.95, Math.min(w, h) * 0.25 * sBucket, -Math.PI / 2, 9);
      } else if (kind === 'apollonian') {
        const drawGasket = (cx, cy, r, depth) => {
          if (depth <= 0 || r < 2.2) return;
          const t = 1 - depth / 5;
          ctx.beginPath();
          ctx.arc(cx, cy, r, 0, Math.PI * 2);
          ctx.fillStyle = linToCss(ramp.colorAt(0.28 + t * 0.55), 0.24);
          ctx.fill();
          ctx.strokeStyle = linToCss(ramp.colorAt(0.45 + t * 0.55), 0.85);
          ctx.lineWidth = Math.max(0.7, depth * 0.35);
          ctx.stroke();
          const subR = r * 0.4641;
          const dist = r - subR;
          for (let i = 0; i < 3; i++) {
            const a = (i * 2 * Math.PI) / 3 - Math.PI / 2;
            drawGasket(cx + Math.cos(a) * dist, cy + Math.sin(a) * dist, subR, depth - 1);
          }
          drawGasket(cx, cy, r * 0.1547, depth - 1);
        };
        drawGasket(w / 2, h / 2, Math.min(w, h) * 0.43 * sBucket, 4);
      }
    }

    if (FRACTAL_CACHE.size >= FRACTAL_CACHE_MAX) {
      const oldest = FRACTAL_CACHE.keys().next().value;
      FRACTAL_CACHE.delete(oldest);
    }
    FRACTAL_CACHE.set(key, off);
    return off;
  }

  function drawClassicMotif(ctx, kind, w, h, colorCss, scale) {
    const s = Math.max(0.5, Math.min(2.0, Number(scale) || 1));
    ctx.save();
    ctx.strokeStyle = colorCss;
    ctx.fillStyle = colorCss;
    ctx.lineWidth = Math.max(1, 1.15 * Math.sqrt(s));

    if (kind === 'grid' || kind === 'blueprint') {
      const step = 24 * s;
      ctx.beginPath();
      for (let x = 0; x <= w; x += step) { ctx.moveTo(x, 0); ctx.lineTo(x, h); }
      for (let y = 0; y <= h; y += step) { ctx.moveTo(0, y); ctx.lineTo(w, y); }
      ctx.stroke();
      if (kind === 'blueprint') {
        ctx.lineWidth *= 1.7;
        ctx.beginPath();
        for (let x = 0; x <= w; x += step * 4) { ctx.moveTo(x, 0); ctx.lineTo(x, h); }
        for (let y = 0; y <= h; y += step * 4) { ctx.moveTo(0, y); ctx.lineTo(w, y); }
        ctx.stroke();
      }
    } else if (kind === 'dots') {
      const step = 18 * s;
      const rad = Math.max(1.1, 1.55 * s);
      for (let y = step / 2; y < h; y += step) {
        for (let x = step / 2; x < w; x += step) {
          ctx.beginPath();
          ctx.arc(x, y, rad, 0, Math.PI * 2);
          ctx.fill();
        }
      }
    } else if (kind === 'stripes') {
      const step = 16 * s;
      ctx.beginPath();
      for (let x = -h; x < w + h; x += step) { ctx.moveTo(x, 0); ctx.lineTo(x + h, h); }
      ctx.stroke();
    } else if (kind === 'scanlines') {
      const step = Math.max(3, 5 * s);
      ctx.beginPath();
      for (let y = 0; y < h; y += step) { ctx.moveTo(0, y); ctx.lineTo(w, y); }
      ctx.stroke();
    } else if (kind === 'waves' || kind === 'contour') {
      const rows = kind === 'contour' ? 16 : 12;
      const stepY = h / rows;
      const amp = (kind === 'contour' ? 14 : 9) * s;
      for (let r = -1; r <= rows + 1; r++) {
        const y0 = r * stepY;
        ctx.beginPath();
        for (let x = 0; x <= w; x += 6) {
          const k = kind === 'contour'
            ? Math.sin(x * 0.017 / s + r * 0.65) * amp + Math.cos(x * 0.008 / s - r * 0.4) * amp * 0.55
            : Math.sin(x * 0.032 / s + r * 0.9) * amp;
          if (x === 0) ctx.moveTo(x, y0 + k); else ctx.lineTo(x, y0 + k);
        }
        ctx.stroke();
      }
    } else if (kind === 'hex') {
      const rad = 18 * s;
      const dx = rad * 1.5;
      const dy = rad * Math.sqrt(3);
      for (let col = -1; col * dx < w + rad; col++) {
        for (let row = -1; row * dy < h + rad; row++) {
          const cx = col * dx;
          const cy = row * dy + (col % 2 ? dy / 2 : 0);
          ctx.beginPath();
          for (let i = 0; i < 6; i++) {
            const a = (Math.PI / 3) * i;
            const px = cx + rad * Math.cos(a), py = cy + rad * Math.sin(a);
            if (i === 0) ctx.moveTo(px, py); else ctx.lineTo(px, py);
          }
          ctx.closePath();
          ctx.stroke();
        }
      }
    } else if (kind === 'diamonds') {
      const step = 28 * s;
      for (let y = 0; y < h + step; y += step) {
        for (let x = 0; x < w + step; x += step) {
          const cx = x + ((Math.round(y / step) % 2) * step) / 2;
          ctx.beginPath();
          ctx.moveTo(cx, y - step * 0.42);
          ctx.lineTo(cx + step * 0.42, y);
          ctx.lineTo(cx, y + step * 0.42);
          ctx.lineTo(cx - step * 0.42, y);
          ctx.closePath();
          ctx.stroke();
        }
      }
    } else if (kind === 'rings') {
      const step = 22 * s;
      const maxR = Math.hypot(w, h) * 0.85;
      for (let r = step; r < maxR; r += step) {
        ctx.beginPath();
        ctx.arc(w * 0.5, h * 0.45, r, 0, Math.PI * 2);
        ctx.stroke();
      }
    } else if (kind === 'spiral') {
      ctx.beginPath();
      const cx = w * 0.5, cy = h * 0.5;
      const maxA = 36;
      for (let a = 0; a < maxA; a += 0.08) {
        const r = a * 4.5 * s;
        const x = cx + Math.cos(a) * r, y = cy + Math.sin(a) * r;
        if (a === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
      }
      ctx.stroke();
    } else if (kind === 'rays') {
      const cx = w * 0.5, cy = h * 0.12;
      const count = 24;
      const maxR = Math.hypot(w, h) * 1.1;
      for (let i = 0; i < count; i++) {
        const a = (i / count) * Math.PI * 2;
        ctx.beginPath();
        ctx.moveTo(cx, cy);
        ctx.lineTo(cx + Math.cos(a) * maxR, cy + Math.sin(a) * maxR);
        ctx.stroke();
      }
    } else if (kind === 'circuit') {
      const step = 30 * s;
      for (let i = 0; i < 38; i++) {
        const gx = Math.floor(det(i * 3 + 1) * (w / step)) * step;
        const gy = Math.floor(det(i * 3 + 2) * (h / step)) * step;
        const dir = det(i * 3 + 3) > 0.5 ? 1 : -1;
        ctx.beginPath();
        ctx.moveTo(gx, gy);
        ctx.lineTo(gx + step * dir, gy);
        ctx.lineTo(gx + step * dir * 1.4, gy + step * 0.6);
        ctx.stroke();
        ctx.beginPath();
        ctx.arc(gx, gy, 2.2 * Math.sqrt(s), 0, Math.PI * 2);
        ctx.fill();
      }
    } else if (kind === 'stars' || kind === 'sparkle') {
      const count = kind === 'stars' ? 56 : 26;
      for (let i = 0; i < count; i++) {
        const x = det(i * 7 + 1) * w;
        const y = det(i * 7 + 2) * h;
        const sz = (kind === 'stars' ? 1.4 + det(i * 7 + 3) * 1.8 : 5 + det(i * 7 + 3) * 6) * s;
        if (kind === 'stars') {
          ctx.beginPath(); ctx.arc(x, y, sz * 0.6, 0, Math.PI * 2); ctx.fill();
        } else {
          ctx.beginPath();
          ctx.moveTo(x - sz, y); ctx.lineTo(x + sz, y);
          ctx.moveTo(x, y - sz); ctx.lineTo(x, y + sz);
          ctx.stroke();
        }
      }
    } else if (kind === 'petals' || kind === 'leaves') {
      const count = 24;
      for (let i = 0; i < count; i++) {
        const x = det(i * 5 + 1) * w;
        const y = det(i * 5 + 2) * h;
        const ang = det(i * 5 + 3) * Math.PI * 2;
        const r = (kind === 'petals' ? 10 : 13) * s;
        ctx.save();
        ctx.translate(x, y);
        ctx.rotate(ang);
        ctx.beginPath();
        ctx.ellipse(0, 0, r, r * 0.42, 0, 0, Math.PI * 2);
        ctx.stroke();
        if (kind === 'leaves') {
          ctx.beginPath(); ctx.moveTo(-r, 0); ctx.lineTo(r, 0); ctx.stroke();
        }
        ctx.restore();
      }
    }
    ctx.restore();
  }

  const loadedImages = new Map();

  function renderThemeBackground(canvas, doc) {
    if (!canvas || !doc) return;
    const rect = canvas.getBoundingClientRect();
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const w = Math.max(64, Math.round((rect.width || canvas.width || 240) * dpr));
    const h = Math.max(48, Math.round((rect.height || canvas.height || 180) * dpr));
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
    }
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const bg = doc.background || { type: 'solid', color: doc.colors.background };
    const fillBase = () => {
      if (bg.type === 'gradient' || bg.type === 'pattern') {
        const stops = (bg.colors && bg.colors.length >= 2) ? bg.colors : [doc.colors.background, doc.colors.backgroundDeep];
        const grad = bg.direction === 'diagonal'
          ? ctx.createLinearGradient(0, 0, w, h)
          : ctx.createLinearGradient(0, 0, 0, h);
        stops.forEach((hex, idx) => grad.addColorStop(idx / Math.max(1, stops.length - 1), toCssColor(hex)));
        ctx.fillStyle = grad;
        ctx.fillRect(0, 0, w, h);
      } else {
        ctx.fillStyle = toCssColor(bg.color || doc.colors.background);
        ctx.fillRect(0, 0, w, h);
      }
    };

    fillBase();

    if (bg.type === 'pattern' && bg.pattern) {
      const pHex = bg.patternColor || '#28FFFFFF';
      const pRgba = parseHex(pHex);
      if (FRACTAL_IDS.has(bg.pattern)) {
        const stops = (bg.colors && bg.colors.length >= 2) ? bg.colors : [doc.colors.background, doc.colors.backgroundDeep];
        const bmp = renderFractalBitmap(bg.pattern, pHex, stops, bg.patternScale || 1, w, h);
        ctx.save();
        ctx.globalAlpha = Math.max(0.14, Math.min(1, pRgba.a > 0.02 ? Math.min(1, pRgba.a * 2.4) : 0.48));
        ctx.drawImage(bmp, 0, 0, w, h);
        ctx.restore();
      } else {
        ctx.save();
        ctx.scale(dpr, dpr);
        drawClassicMotif(ctx, bg.pattern, w / dpr, h / dpr, toCssColor(pHex), bg.patternScale || 1);
        ctx.restore();
      }
    } else if (bg.type === 'image' && bg._dataUrl) {
      const drawImg = (img) => {
        fillBase();
        const mode = bg.imageFill || 'cover';
        if (mode === 'tile') {
          const pat = ctx.createPattern(img, 'repeat');
          if (pat) { ctx.fillStyle = pat; ctx.fillRect(0, 0, w, h); }
        } else {
          const scale = mode === 'contain'
            ? Math.min(w / img.width, h / img.height)
            : Math.max(w / img.width, h / img.height);
          const dw = img.width * scale, dh = img.height * scale;
          ctx.drawImage(img, (w - dw) / 2, (h - dh) / 2, dw, dh);
        }
        const dim = Number(bg.imageDim || 0);
        if (dim > 0) {
          ctx.fillStyle = `rgba(0,0,0,${Math.min(0.85, dim)})`;
          ctx.fillRect(0, 0, w, h);
        }
      };
      const cached = loadedImages.get(bg._dataUrl);
      if (cached && cached.complete) {
        drawImg(cached);
      } else {
        const img = new Image();
        img.onload = () => { loadedImages.set(bg._dataUrl, img); drawImg(img); };
        img.src = bg._dataUrl;
      }
    }
  }

  // ── Apply Custom Theme Live to Desktop GUI ─────────────────────────────────
  const CUSTOM_CSS_VARS = [
    '--bg', '--bg-deep', '--bg-elevated', '--bg-input', '--bg-hover', '--bg-active', '--bg-panel',
    '--text', '--text-muted', '--text-dim', '--border', '--border-strong',
    '--accent', '--accent-fg', '--accent-soft', '--accent-border', '--secondary', '--link',
    '--code-bg', '--code-fg', '--code-text', '--green', '--amber', '--red',
    '--font-display', '--font-sans', '--radius', '--radius-sm', '--radius-lg',
    '--theme-line-height', '--theme-density-gap',
  ];

  function fontStackFor(name) {
    const hit = FONT_CHOICES.find((f) => f.id === name);
    return hit ? hit.stack : '"Chakra Petch", "Inter", sans-serif';
  }

  function cornerRadii(corner) {
    if (corner === 'sharp') return { sm: 2, md: 3, lg: 4 };
    if (corner === 'rounded') return { sm: 10, md: 14, lg: 18 };
    if (corner === 'pill') return { sm: 18, md: 24, lg: 28 };
    return { sm: 6, md: 10, lg: 14 };
  }

  let liveDesktopCanvas = null;
  let activeAppliedDoc = null;

  function ensureDesktopBgCanvas() {
    const pane = document.getElementById('chat-pane');
    if (!pane) return null;
    if (liveDesktopCanvas && liveDesktopCanvas.isConnected) return liveDesktopCanvas;
    const c = document.createElement('canvas');
    c.id = 'custom-theme-bg-canvas';
    c.className = 'custom-theme-bg-canvas';
    c.setAttribute('aria-hidden', 'true');
    pane.insertBefore(c, pane.firstChild);
    liveDesktopCanvas = c;
    return c;
  }

  function clearCustomThemeFromDesktop(keepStorage) {
    activeAppliedDoc = null;
    const root = document.documentElement.style;
    for (const v of CUSTOM_CSS_VARS) root.removeProperty(v);
    document.body.removeAttribute('data-custom-theme');
    document.body.removeAttribute('data-anim-level');
    if (liveDesktopCanvas && liveDesktopCanvas.parentNode) {
      liveDesktopCanvas.parentNode.removeChild(liveDesktopCanvas);
      liveDesktopCanvas = null;
    }
    if (!keepStorage) {
      try { localStorage.removeItem(STORAGE_ACTIVE_KEY); } catch {}
    }
  }

  function applyCustomThemeToDesktop(doc, persist) {
    if (!doc || !doc.colors) return;
    const { doc: safe } = validateAndRepairTheme(doc, true);
    activeAppliedDoc = safe;
    const c = safe.colors;
    const root = document.documentElement.style;

    document.body.dataset.theme = safe.flags && safe.flags.isLight ? 'daylight' : 'nocturne';
    document.body.setAttribute('data-custom-theme', safe.id || 'custom');
    document.body.setAttribute('data-anim-level', (safe.effects && safe.effects.animation) || 'full');

    root.setProperty('--bg', toCssColor(c.background));
    root.setProperty('--bg-deep', toCssColor(c.backgroundDeep));
    root.setProperty('--bg-elevated', toCssColor(c.surface));
    root.setProperty('--bg-panel', toCssColor(c.surface));
    root.setProperty('--bg-input', toCssColor(c.surfaceMuted));
    root.setProperty('--bg-hover', toCssColor(c.surfaceMuted));
    root.setProperty('--bg-active', toCssColor(c.bubbleMine));
    root.setProperty('--text', toCssColor(c.textPrimary));
    root.setProperty('--text-muted', toCssColor(c.textSecondary));
    root.setProperty('--text-dim', toCssColor(c.textTertiary));
    root.setProperty('--border', toCssColor(c.border));
    root.setProperty('--border-strong', toCssColor(c.borderStrong));
    root.setProperty('--accent', toCssColor(c.accent));
    root.setProperty('--accent-fg', toCssColor(c.onAccent));
    root.setProperty('--accent-soft', `color-mix(in srgb, ${toCssColor(c.accent)} 14%, transparent)`);
    root.setProperty('--accent-border', `color-mix(in srgb, ${toCssColor(c.accent)} 42%, transparent)`);
    root.setProperty('--secondary', toCssColor(c.secondary));
    root.setProperty('--link', toCssColor(c.link));
    root.setProperty('--code-bg', toCssColor(c.codeBackground));
    root.setProperty('--code-fg', toCssColor(c.codeForeground));
    root.setProperty('--code-text', toCssColor(c.codeText));
    root.setProperty('--green', toCssColor(c.success));
    root.setProperty('--amber', toCssColor(c.warning));
    root.setProperty('--red', toCssColor(c.error));

    if (safe.typography) {
      root.setProperty('--font-display', fontStackFor(safe.typography.headingFont));
      root.setProperty('--font-sans', fontStackFor(safe.typography.bodyFont));
      const lh = safe.typography.lineSpacing === 'compact' ? '1.42' : safe.typography.lineSpacing === 'relaxed' ? '1.8' : '1.6';
      root.setProperty('--theme-line-height', lh);
    }
    if (safe.shape) {
      const r = cornerRadii(safe.shape.corner);
      root.setProperty('--radius-sm', `${r.sm}px`);
      root.setProperty('--radius', `${r.md}px`);
      root.setProperty('--radius-lg', `${r.lg}px`);
    }
    if (safe.effects) {
      const gap = safe.effects.density === 'compact' ? '8px' : safe.effects.density === 'spacious' ? '18px' : '12px';
      root.setProperty('--theme-density-gap', gap);
    }

    const bg = safe.background || { type: 'solid' };
    if (bg.type !== 'solid') {
      const cv = ensureDesktopBgCanvas();
      if (cv) requestAnimationFrame(() => renderThemeBackground(cv, safe));
    } else if (liveDesktopCanvas && liveDesktopCanvas.parentNode) {
      liveDesktopCanvas.parentNode.removeChild(liveDesktopCanvas);
      liveDesktopCanvas = null;
    }

    if (persist) {
      try { localStorage.setItem(STORAGE_ACTIVE_KEY, safe.id); } catch {}
    }
  }

  // ── Persistence ────────────────────────────────────────────────────────────
  function loadLibrary() {
    try {
      const raw = localStorage.getItem(STORAGE_LIBRARY_KEY);
      const parsed = raw ? JSON.parse(raw) : [];
      return Array.isArray(parsed) ? parsed : [];
    } catch { return []; }
  }

  function saveLibrary(list) {
    try { localStorage.setItem(STORAGE_LIBRARY_KEY, JSON.stringify(list)); } catch {}
  }

  function exportCleanDocument(doc) {
    const out = clone(doc);
    if (out.background && '_dataUrl' in out.background) delete out.background._dataUrl;
    out.schemaVersion = 1;
    out.id = out.id || slugify(out.name);
    return out;
  }

  function escapeHtml(s) {
    return String(s || '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  }

  // ── Theme Studio 2.0 Interactive UI ────────────────────────────────────────
  function mountThemeStudio() {
    const rootEl = document.getElementById('theme-studio-root');
    if (!rootEl || rootEl.dataset.mounted === '2') return;
    rootEl.dataset.mounted = '2';

    let library = loadLibrary();
    let activeId = '';
    try { activeId = localStorage.getItem(STORAGE_ACTIVE_KEY) || ''; } catch {}

    let draft = clone(PHONE_PRESETS.barbatos);
    draft.id = 'custom-barbatos';
    draft.name = 'Barbatos Custom';
    draft.background = {
      type: 'pattern',
      colors: ['#FF181E2B', '#FF0D1016'],
      direction: 'diagonal',
      pattern: 'julia',
      patternColor: '#2EE8B931',
      patternScale: 1.0,
    };

    if (activeId) {
      const found = library.find((t) => t.id === activeId);
      if (found) {
        draft = clone(found);
        applyCustomThemeToDesktop(draft, false);
      }
    }

    let previewMode = 'phone'; // 'phone' | 'desktop' | 'both'
    let canvasOnly = false;
    let compareMode = false;
    let comparePct = 50;
    let baselineDoc = clone(PHONE_PRESETS.dark);
    let activeTab = 'palette'; // 'palette' | 'background' | 'type' | 'shape'
    let bgSubMode = 'fractal'; // 'solid' | 'gradient' | 'pattern' | 'fractal' | 'image'
    let openColorGroup = 'surfaces';
    let highlightedToken = null;
    let quickPaintToken = null;
    let autoFixContrast = true;
    let contrastDrawerOpen = false;
    let liveOnApp = false;
    let preLiveTheme = null;
    let preLiveCustomDoc = null;
    let phoneDrawerOpen = false;
    let phoneGatewayOverride = '';
    try { phoneGatewayOverride = localStorage.getItem('modesty_phone_gateway_url') || ''; } catch {}
    let phoneSyncState = { status: 'idle', url: '', downloadUrl: '', qrSvg: '', isLoopback: false, error: '' };
    let xyX = 0.24; // 0 cool .. 1 warm
    let xyY = 0.22; // 0 OLED .. 1 crisp light
    let xyHue = 45; // 0..360 accent hue
    let xyVib = 0.80; // 0.25..1.0 vibrancy
    let genAccent = '#E8B931';
    let genMood = 'deep-dark';
    let genHarmony = 'balanced';
    let photoGems = [];
    let photoDataUrl = '';
    let photoFileName = '';
    let mockMessages = [];
    let isDirty = false;
    let undoStack = [];
    let redoStack = [];
    let thumbRenderToken = 0;

    function gatewayFetch(path, opts) {
      const override = (phoneGatewayOverride || '').trim().replace(/\/+$/, '');
      if (override && /^https?:\/\//i.test(override)) {
        return fetch(`${override}${path}`, opts);
      }
      if (typeof window.apiFetch === 'function') return window.apiFetch(path, opts);
      return fetch(path, opts);
    }

    const TOKEN_LABELS = {};
    for (const g of COLOR_GROUPS) {
      for (const [k, lbl] of g.tokens) TOKEN_LABELS[k] = lbl;
    }

    function syncBgSubModeFromDraft() {
      const t = (draft.background && draft.background.type) || 'solid';
      if (t === 'pattern') {
        bgSubMode = FRACTAL_IDS.has(draft.background.pattern) ? 'fractal' : 'pattern';
      } else {
        bgSubMode = t;
      }
    }
    syncBgSubModeFromDraft();

    function pushUndo() {
      undoStack.push(clone(draft));
      if (undoStack.length > 40) undoStack.shift();
      redoStack = [];
      isDirty = true;
    }

    function performUndo() {
      if (!undoStack.length) return;
      redoStack.push(clone(draft));
      draft = undoStack.pop();
      syncBgSubModeFromDraft();
      if (liveOnApp) applyCustomThemeToDesktop(draft, false);
      render();
    }

    function performRedo() {
      if (!redoStack.length) return;
      undoStack.push(clone(draft));
      draft = redoStack.pop();
      syncBgSubModeFromDraft();
      if (liveOnApp) applyCustomThemeToDesktop(draft, false);
      render();
    }

    function mutateDraft(fn, skipFullRender) {
      pushUndo();
      fn(draft);
      if (liveOnApp) applyCustomThemeToDesktop(draft, false);
      if (skipFullRender) updateLivePreviewOnly();
      else render();
    }

    function toast(msg, isErr) {
      if (typeof window.showToast === 'function') window.showToast(msg, isErr ? 'error' : 'info');
    }

    function emblemSvg(emblem, color) {
      if (emblem === 'barbatos') {
        return `<svg viewBox="0 0 18 18" width="13" height="13" fill="none" stroke="${color}" stroke-width="1.6" stroke-linejoin="round"><path d="M9 2L14 6.5L12 15H6L4 6.5L9 2Z"/><path d="M6.5 8.5L9 11L11.5 8.5"/></svg>`;
      }
      if (emblem === 'tekkadan') {
        return `<svg viewBox="0 0 18 18" width="13" height="13" fill="none" stroke="${color}" stroke-width="1.6" stroke-linejoin="round"><path d="M9 2L15 14H3L9 2Z"/><path d="M9 6.5V11.5"/></svg>`;
      }
      return `<svg viewBox="0 0 18 18" width="13" height="13" fill="none" stroke="${color}" stroke-width="1.5"><circle cx="5.5" cy="5.5" r="2.2"/><circle cx="12.5" cy="5.5" r="2.2"/><circle cx="9" cy="10.5" r="4"/></svg>`;
    }

    function btnStyleCss(style, accent, onAccent, borderStrong) {
      if (style === 'outlined') return `background:transparent;color:${accent};border:1.5px solid ${accent};box-shadow:none;`;
      if (style === 'ghost') return `background:color-mix(in srgb,${accent} 16%,transparent);color:${accent};border:1px solid transparent;box-shadow:none;`;
      if (style === 'keycap') return `background:${accent};color:${onAccent};border:1px solid ${borderStrong};box-shadow:inset 0 1px 0 rgba(255,255,255,0.22),0 2px 0 rgba(0,0,0,0.32);`;
      return `background:${accent};color:${onAccent};border:1px solid transparent;box-shadow:none;`;
    }

    function buildMockupInner(mode, safe, radii, hFont, bFont, scaleMult, lineH, gapPx, shadowCss) {
      const c = safe.colors;
      const surfaceBg = safe.effects && safe.effects.glass > 0.05
        ? `color-mix(in srgb, ${toCssColor(c.surface)} ${Math.round((1 - safe.effects.glass * 0.45) * 100)}%, transparent)`
        : toCssColor(c.surface);
      const sendStyle = btnStyleCss(safe.shape.buttonStyle, toCssColor(c.accent), toCssColor(c.onAccent), toCssColor(c.borderStrong));
      const stopStyle = btnStyleCss(safe.shape.buttonStyle === 'ghost' ? 'ghost' : 'filled', toCssColor(c.stopFill), toCssColor(c.stopGlyph), toCssColor(c.borderStrong));
      const emb = emblemSvg(safe.flags && safe.flags.emblem, toCssColor(c.accent));
      const isPhone = mode === 'phone';
      const hideChat = canvasOnly ? 'style="opacity:0;pointer-events:none;"' : '';

      const statusBar = isPhone ? `
        <div class="ts2-phone-status" style="color:${toCssColor(c.textPrimary)}">
          <span>9:41</span>
          <span class="ts2-phone-island"></span>
          <span>5G 100%</span>
        </div>` : `
        <div class="ts2-desk-top" data-ts-inspect="surface" style="background:${surfaceBg};border-bottom:1px solid ${toCssColor(c.border)};color:${toCssColor(c.textPrimary)};font-family:${hFont}">
          <div class="ts2-desk-pills">
            <span class="ts2-desk-pill" style="background:${toCssColor(c.surfaceMuted)};color:${toCssColor(c.textPrimary)}">${emb}<span>Chats</span></span>
            <span class="ts2-desk-pill" style="color:${toCssColor(c.textSecondary)}">Tools</span>
          </div>
          <span class="ts2-desk-badge" style="color:${toCssColor(c.accent)}">${escapeHtml(safe.name)}</span>
        </div>`;

      const phoneHeader = isPhone ? `
        <div class="ts2-mock-bar" data-ts-inspect="surface" title="Click to edit Card Surface" style="background:${surfaceBg};border:1px solid ${toCssColor(c.border)};border-radius:${Math.min(radii.md, 14)}px;box-shadow:${shadowCss};backdrop-filter:${safe.effects.glass > 0.05 ? `blur(${Math.round(safe.effects.glass * 12)}px)` : 'none'}">
          <span class="ts2-mock-head-left" style="color:${toCssColor(c.textPrimary)};font-family:${hFont}">${emb}<span class="ts2-mock-title">${escapeHtml(safe.name)}</span></span>
          <span class="ts2-mock-dot" data-ts-inspect="tir" title="Click to edit Tool Accent" style="background:${toCssColor(c.tir)}"></span>
        </div>` : '';

      const extraMsgsHtml = mockMessages.map((m) => (
        m.role === 'user'
          ? `<div class="ts2-mock-msg is-mine" data-ts-inspect="bubbleMine" style="background:${toCssColor(c.bubbleMine)};color:${toCssColor(c.bubbleMineText)};border-radius:${radii.md}px;box-shadow:${shadowCss}">${escapeHtml(m.text)}</div>`
          : `<div class="ts2-mock-msg is-theirs" data-ts-inspect="bubbleTheirs" style="background:${surfaceBg};color:${toCssColor(c.textPrimary)};border:1px solid ${toCssColor(c.border)};border-radius:${radii.md}px;box-shadow:${shadowCss}">${escapeHtml(m.text)}</div>`
      )).join('');

      return `
        ${statusBar}
        ${phoneHeader}
        <div class="ts2-mock-msgs" ${hideChat} style="gap:${gapPx}px;font-family:${bFont};line-height:${lineH};font-size:${(11 * scaleMult).toFixed(1)}px">
          <div class="ts2-mock-msg is-mine" data-ts-inspect="bubbleMine" title="Click to paint Your Bubble" style="background:${toCssColor(c.bubbleMine)};color:${toCssColor(c.bubbleMineText)};border-radius:${radii.md}px;box-shadow:${shadowCss}">
            Show me how this theme looks on my phone
          </div>
          <div class="ts2-mock-msg is-theirs" data-ts-inspect="bubbleTheirs" title="Click to paint Assistant Bubble" style="background:${surfaceBg};color:${toCssColor(c.textPrimary)};border:1px solid ${toCssColor(c.border)};border-radius:${radii.md}px;box-shadow:${shadowCss};backdrop-filter:${safe.effects.glass > 0.05 ? `blur(${Math.round(safe.effects.glass * 12)}px)` : 'none'}">
            <div class="ts2-mock-h" data-ts-inspect="textPrimary" title="Click to paint Primary Text" style="font-family:${hFont};color:${toCssColor(c.textPrimary)}">Ready to sync</div>
            <div class="ts2-mock-p" style="color:${toCssColor(c.textSecondary)}">
              Schema v1 verified · <span style="color:${toCssColor(c.success)};font-weight:600">WCAG AA</span> · <span style="color:${toCssColor(c.link)};text-decoration:underline">preview</span>
            </div>
            <div class="ts2-mock-code" data-ts-inspect="codeBackground" title="Click to paint Code Block" style="background:${toCssColor(c.codeBackground)};color:${toCssColor(c.codeText)};border:1px solid ${toCssColor(c.border)};border-radius:${radii.sm}px">
              <span style="color:${toCssColor(c.codeForeground)}">theme</span>.sync(<span style="color:${toCssColor(c.warning)}">"phone"</span>)
            </div>
          </div>
          ${extraMsgsHtml}
        </div>
        <form class="ts2-mock-composer" ${hideChat} data-ts-mock-form="1" style="background:${surfaceBg};border:1px solid ${toCssColor(c.borderStrong)};border-radius:${radii.lg}px;box-shadow:${shadowCss};backdrop-filter:${safe.effects.glass > 0.05 ? `blur(${Math.round(safe.effects.glass * 12)}px)` : 'none'}">
          <input type="text" class="ts2-mock-input" placeholder="Type to test theme…" style="color:${toCssColor(c.textPrimary)};font-family:${bFont}" aria-label="Test chat inside theme preview" />
          <span class="ts2-mock-btn" data-ts-inspect="stopFill" title="Click to paint Stop Button" style="border-radius:${radii.sm}px;${stopStyle}">■</span>
          <button type="submit" class="ts2-mock-btn" data-ts-inspect="accent" title="Send test message or Shift+click to paint Accent" style="border-radius:${radii.sm}px;${sendStyle}">↑</button>
        </form>
      `;
    }

    function computeRenderMetrics(doc) {
      return {
        radii: cornerRadii(doc.shape.corner),
        hFont: fontStackFor(doc.typography.headingFont),
        bFont: fontStackFor(doc.typography.bodyFont),
        scaleMult: doc.typography.sizeScale === 's' ? 0.92 : doc.typography.sizeScale === 'l' ? 1.07 : doc.typography.sizeScale === 'xl' ? 1.14 : 1.0,
        lineH: doc.typography.lineSpacing === 'compact' ? 1.32 : doc.typography.lineSpacing === 'relaxed' ? 1.65 : 1.48,
        gapPx: doc.effects.density === 'compact' ? 5 : doc.effects.density === 'spacious' ? 11 : 8,
        shadowCss: doc.effects.shadow === 'none' ? 'none' : doc.effects.shadow === 'deep' ? '0 8px 20px rgba(0,0,0,0.42)' : '0 3px 10px rgba(0,0,0,0.22)',
      };
    }

    function renderQuickPaintBar() {
      const wrap = rootEl.querySelector('#ts2-quick-paint-wrap');
      if (!wrap) return;
      if (!quickPaintToken || !draft.colors[quickPaintToken]) {
        wrap.innerHTML = '';
        return;
      }
      const k = quickPaintToken;
      const lbl = TOKEN_LABELS[k] || k;
      const hex = draft.colors[k];
      const baseH = rgbToHsl(parseHex(draft.colors.accent).r, parseHex(draft.colors.accent).g, parseHex(draft.colors.accent).b).h;
      const suggestions = [
        toRgb6(draft.colors.accent),
        toRgb6(draft.colors.secondary),
        toRgb6(hslToHex((baseH + 45) % 360, 0.72, 0.56)),
        toRgb6(hslToHex((baseH + 180) % 360, 0.65, 0.48)),
        draft.flags.isLight ? '#FFFFFF' : '#13161D',
        draft.flags.isLight ? '#1C2230' : '#F1F4FA',
      ];
      wrap.innerHTML = `
        <div class="ts2-qpaint-bar">
          <div class="ts2-qpaint-head">
            <span class="ts2-qpaint-title">Painting <strong>${escapeHtml(lbl)}</strong></span>
            <div class="ts2-qpaint-acts">
              <button type="button" class="btn-ghost btn-xs" id="ts2-qp-jump">All 27 tokens →</button>
              <button type="button" class="ts2-mini-x" id="ts2-qp-close" title="Close">×</button>
            </div>
          </div>
          <div class="ts2-qpaint-body">
            <label class="ts2-swatch-wrap">
              <span class="ts2-swatch-dot" style="background:${toCssColor(hex)}"></span>
              <input type="color" id="ts2-qp-color" value="${toRgb6(hex)}" />
            </label>
            <input type="text" class="ts2-qp-hex" id="ts2-qp-hex" value="${hex}" maxlength="9" spellcheck="false" />
            <div class="ts2-qpaint-dots">
              ${suggestions.map((s) => `<button type="button" class="ts2-qpaint-dot" data-ts-qp-swatch="${s}" style="background:${s}" title="${s}"></button>`).join('')}
            </div>
          </div>
        </div>
      `;
    }

    function updateLivePreviewOnly() {
      const { doc: safe, nudged, checks, passCount, total } = validateAndRepairTheme(draft, autoFixContrast);
      const mAfter = computeRenderMetrics(safe);

      const stage = rootEl.querySelector('#ts2-preview-stage');
      if (stage) {
        const frames = previewMode === 'both' ? ['phone', 'desktop'] : [previewMode];
        stage.className = `ts2-preview-stage is-${previewMode}`;
        stage.style.setProperty('--ts2-ambient', toCssColor(safe.colors.accent));
        stage.style.setProperty('--ts2-ambient-bg', toCssColor(safe.colors.background));

        if (compareMode && previewMode !== 'both') {
          const { doc: baseSafe } = validateAndRepairTheme(baselineDoc, true);
          const mBefore = computeRenderMetrics(baseSafe);
          const fm = frames[0];
          stage.innerHTML = `
            <div class="ts2-device-frame is-${fm} is-comparing">
              <div class="ts2-compare-layer is-before">
                <canvas class="ts2-preview-canvas" data-preview-layer="before"></canvas>
                <div class="ts2-device-inner">${buildMockupInner(fm, baseSafe, mBefore.radii, mBefore.hFont, mBefore.bFont, mBefore.scaleMult, mBefore.lineH, mBefore.gapPx, mBefore.shadowCss)}</div>
              </div>
              <div class="ts2-compare-layer is-after" id="ts2-compare-after" style="clip-path:inset(0 0 0 ${comparePct}%)">
                <canvas class="ts2-preview-canvas" data-preview-layer="after"></canvas>
                <div class="ts2-device-inner">${buildMockupInner(fm, safe, mAfter.radii, mAfter.hFont, mAfter.bFont, mAfter.scaleMult, mAfter.lineH, mAfter.gapPx, mAfter.shadowCss)}</div>
              </div>
              <div class="ts2-compare-divider" id="ts2-compare-divider" style="left:${comparePct}%">
                <span class="ts2-compare-knob" title="Drag left/right to compare">↔</span>
              </div>
              <span class="ts2-compare-tag is-left">Before</span>
              <span class="ts2-compare-tag is-right">After</span>
            </div>
          `;
          requestAnimationFrame(() => {
            const bCv = stage.querySelector('canvas[data-preview-layer="before"]');
            const aCv = stage.querySelector('canvas[data-preview-layer="after"]');
            if (bCv) renderThemeBackground(bCv, baseSafe);
            if (aCv) renderThemeBackground(aCv, safe);
          });
        } else {
          stage.innerHTML = frames.map((m) => `
            <div class="ts2-device-frame is-${m}" data-ts-inspect="background">
              <canvas class="ts2-preview-canvas" data-preview-role="${m}"></canvas>
              <div class="ts2-device-inner">${buildMockupInner(m, safe, mAfter.radii, mAfter.hFont, mAfter.bFont, mAfter.scaleMult, mAfter.lineH, mAfter.gapPx, mAfter.shadowCss)}</div>
            </div>
          `).join('');
          requestAnimationFrame(() => {
            stage.querySelectorAll('canvas.ts2-preview-canvas').forEach((cv) => renderThemeBackground(cv, safe));
          });
        }
      }

      renderQuickPaintBar();

      const wcagWrap = rootEl.querySelector('#ts2-wcag-wrap');
      if (wcagWrap) {
        const allPass = passCount === total;
        const badgeCls = nudged.length ? 'is-fixed' : allPass ? 'is-ok' : 'is-warn';
        const badgeText = nudged.length
          ? `Contrast guard auto-adjusted ${nudged.length} token${nudged.length > 1 ? 's' : ''} → ${passCount}/${total} AA`
          : allPass
            ? `WCAG 2.1 AA Verified · ${passCount}/${total} pairs`
            : `${passCount}/${total} pairs meet WCAG AA`;
        wcagWrap.innerHTML = `
          <div class="ts2-wcag-bar ${badgeCls}">
            <button type="button" class="ts2-wcag-toggle" id="ts2-wcag-toggle">
              <span>${badgeText}</span>
              <span class="ts2-wcag-chev">${contrastDrawerOpen ? '▴' : '▾'}</span>
            </button>
            <label class="ts2-wcag-auto" title="Automatically adjust text/accent luminance for 4.5:1 readability">
              <input type="checkbox" id="ts2-autofix-chk" ${autoFixContrast ? 'checked' : ''} />
              <span>Auto-fix</span>
            </label>
          </div>
          ${contrastDrawerOpen ? `
            <div class="ts2-wcag-grid">
              ${checks.slice(0, 12).map((ch) => `
                <button type="button" class="ts2-wcag-row ${ch.pass ? 'pass' : 'fail'}" data-ts-jump-token="${ch.fgKey}">
                  <span>${ch.label}</span>
                  <strong>${ch.ratio.toFixed(1)}:1 ${ch.ratio >= 7 ? 'AAA' : ch.pass ? 'AA' : 'LOW'}</strong>
                </button>
              `).join('')}
            </div>` : ''}
        `;
      }
    }

    function renderPaletteTab() {
      const presetsHtml = Object.entries(PHONE_PRESETS).map(([key, p]) => {
        const c = p.colors;
        const isCurrent = draft.baseTheme === key && draft.name.toLowerCase().startsWith(p.name.toLowerCase());
        return `
          <button type="button" class="ts2-preset-tile ${isCurrent ? 'active' : ''}" data-ts-preset="${key}" title="Start from ${escapeHtml(p.name)}">
            <span class="ts2-preset-mini" style="background:${toCssColor(c.background)};border-color:${toCssColor(c.borderStrong)}">
              <i class="b1" style="background:${toCssColor(c.bubbleMine)}"></i>
              <i class="b2" style="background:${toCssColor(c.surface)}"></i>
              <i class="dot" style="background:${toCssColor(c.accent)}"></i>
            </span>
            <span class="ts2-preset-name">${escapeHtml(p.name)}</span>
          </button>`;
      }).join('');

      const groupsHtml = COLOR_GROUPS.map((g) => {
        const open = openColorGroup === g.id;
        const swatches = g.tokens.slice(0, 5).map(([k]) => `<i style="background:${toCssColor(draft.colors[k])}"></i>`).join('');
        const rows = open ? `<div class="ts2-cgroup-grid">${g.tokens.map(([k, lbl, hasAlpha]) => {
          const hex = draft.colors[k] || '#FF888888';
          const rgb6 = toRgb6(hex);
          const alphaPct = Math.round(parseHex(hex).a * 100);
          const focused = highlightedToken === k ? 'is-focused' : '';
          return `
            <div class="ts2-color-card ${focused}" data-ts-token-card="${k}">
              <div class="ts2-color-top">
                <label class="ts2-swatch-wrap" title="Pick color for ${lbl}">
                  <span class="ts2-swatch-dot" style="background:${toCssColor(hex)}"></span>
                  <input type="color" data-ts-color="${k}" value="${rgb6}" />
                </label>
                <div class="ts2-color-meta">
                  <span class="ts2-color-lbl">${lbl}</span>
                  <input type="text" class="ts2-hex-input" data-ts-hex="${k}" value="${hex}" maxlength="9" spellcheck="false" aria-label="${lbl} hex" />
                </div>
              </div>
              ${hasAlpha ? `
                <div class="ts2-alpha-row">
                  <span>Opacity</span>
                  <input type="range" min="4" max="100" value="${alphaPct}" data-ts-alpha="${k}" />
                  <strong>${alphaPct}%</strong>
                </div>` : ''}
            </div>`;
        }).join('')}</div>` : '';
        return `
          <div class="ts2-cgroup ${open ? 'is-open' : ''}">
            <button type="button" class="ts2-cgroup-head" data-ts-group="${g.id}">
              <span>${g.title}</span>
              <span class="ts2-cgroup-swatches">${swatches}</span>
            </button>
            ${rows}
          </div>`;
      }).join('');

      const photoRowHtml = photoGems.length ? `
        <div class="ts2-photo-gems">
          <span class="ts2-sec-sub">Photo seeds:</span>
          ${photoGems.map((hex) => `
            <button type="button" class="ts2-accent-dot" data-ts-photo-gem="${toRgb6(hex)}" style="background:${toRgb6(hex)}" title="Build palette from photo color ${toRgb6(hex)}"></button>
          `).join('')}
          ${photoDataUrl ? `<button type="button" class="btn-ghost btn-xs" id="ts2-photo-use-bg">Use as Wallpaper</button>` : ''}
        </div>` : '';

      const curAccentRgb = toRgb6(draft.colors.accent);
      const puckLeft = `${(xyX * 100).toFixed(1)}%`;
      const puckTop = `${((1 - xyY) * 100).toFixed(1)}%`;
      const hueLeft = `${((xyHue / 360) * 100).toFixed(1)}%`;

      return `
        <div class="ts2-section ts2-vibe-pad-card">
          <div class="ts2-sec-head">
            <div>
              <span class="ts2-sec-title">Atmosphere &amp; Vibe Pad</span>
              <span class="ts2-sec-sub" style="margin-left:6px;">Drag anywhere — all 27 tokens morph live at WCAG AA</span>
            </div>
            <div class="ts2-vibe-acts">
              <label class="btn-ghost btn-xs" style="cursor:pointer;" title="Extract a 4-color palette from any photo or screenshot">✦ From Photo<input type="file" id="ts2-photo-inspire" accept="image/*" hidden /></label>
              <button type="button" class="btn-ghost btn-xs" id="ts2-shuffle-btn">✦ Shuffle</button>
            </div>
          </div>

          <div class="ts2-xy-wrap">
            <div class="ts2-xy-pad" id="ts2-xy-pad" role="slider" aria-label="Theme atmosphere XY pad" tabindex="0">
              <span class="ts2-xy-corner tl">Crisp Cool</span>
              <span class="ts2-xy-corner tr">Warm Paper</span>
              <span class="ts2-xy-corner bl">OLED Cool</span>
              <span class="ts2-xy-corner br">Obsidian Warm</span>
              <div class="ts2-xy-puck" id="ts2-xy-puck" style="left:${puckLeft};top:${puckTop};--puck-accent:${curAccentRgb}"></div>
            </div>
            <div class="ts2-hue-stack">
              <div class="ts2-hue-ribbon" id="ts2-hue-ribbon" title="Drag to sweep Accent hue across 360°">
                <div class="ts2-hue-thumb" id="ts2-hue-thumb" style="left:${hueLeft};background:${curAccentRgb}"></div>
              </div>
              <div class="ts2-vib-row">
                <span>Vibrancy</span>
                <input type="range" id="ts2-vib-slider" min="25" max="100" value="${Math.round(xyVib * 100)}" />
                <div class="ts2-pill-row">
                  ${HARMONIES.map((hm) => `<button type="button" class="ts2-chip ${genHarmony === hm.id ? 'active' : ''}" data-ts-gen-harmony="${hm.id}">${hm.label}</button>`).join('')}
                </div>
              </div>
              ${photoRowHtml}
            </div>
          </div>
        </div>

        <div class="ts2-section">
          <div class="ts2-sec-head">
            <span class="ts2-sec-title">Phone Starter Templates</span>
            <span class="ts2-sec-sub">10 native iOS &amp; Android presets</span>
          </div>
          <div class="ts2-preset-strip">${presetsHtml}</div>
        </div>

        <div class="ts2-section">
          <div class="ts2-sec-head">
            <span class="ts2-sec-title">Fine-Tune All 27 Tokens</span>
            <span class="ts2-sec-sub">Or tap any element on the phone preview to paint directly</span>
          </div>
          <div class="ts2-color-groups">${groupsHtml}</div>
        </div>
      `;
    }

    function renderBackgroundTab() {
      const bg = draft.background || { type: 'solid', color: draft.colors.background };
      const stops = (bg.colors && bg.colors.length >= 2) ? bg.colors : [draft.colors.background, draft.colors.backgroundDeep];
      const pHex = bg.patternColor || '#28FFFFFF';
      const pAlphaPct = Math.round(parseHex(pHex).a * 100);
      const pScale = Number(bg.patternScale || 1);

      const modeSeg = `
        <div class="ts2-bg-modes" role="tablist">
          ${[
            ['solid', 'Solid'],
            ['gradient', 'Gradient'],
            ['pattern', 'Pattern (17)'],
            ['fractal', 'Fractal (10)'],
            ['image', 'Image'],
          ].map(([id, lbl]) => `
            <button type="button" class="ts2-seg-btn ${bgSubMode === id ? 'active' : ''}" data-ts-bg-mode="${id}">${lbl}</button>
          `).join('')}
        </div>`;

      const stopsEditor = () => `
        <div class="ts2-stops-row">
          ${stops.map((hex, i) => `
            <div class="ts2-color-card">
              <div class="ts2-color-top">
                <label class="ts2-swatch-wrap">
                  <span class="ts2-swatch-dot" style="background:${toCssColor(hex)}"></span>
                  <input type="color" data-ts-grad="${i}" value="${toRgb6(hex)}" />
                </label>
                <div class="ts2-color-meta">
                  <span class="ts2-color-lbl">Stop ${i + 1}</span>
                  <input type="text" class="ts2-hex-input" data-ts-grad-hex="${i}" value="${hex}" maxlength="9" spellcheck="false" />
                </div>
                ${stops.length > 2 && i === 1 ? `<button type="button" class="ts2-mini-x" id="ts2-grad-rm-mid" title="Remove middle stop">×</button>` : ''}
              </div>
            </div>
          `).join('')}
        </div>
        <div class="ts2-grad-tools">
          <div class="ts2-seg">
            <button type="button" class="ts2-seg-btn ${(bg.direction || 'vertical') === 'vertical' ? 'active' : ''}" data-ts-grad-dir="vertical">↓ Vertical</button>
            <button type="button" class="ts2-seg-btn ${bg.direction === 'diagonal' ? 'active' : ''}" data-ts-grad-dir="diagonal">↘ Diagonal</button>
          </div>
          <div class="ts2-grad-btns">
            <button type="button" class="btn-ghost btn-xs" id="ts2-grad-swap">⇄ Swap</button>
            ${stops.length < 3 ? `<button type="button" class="btn-ghost btn-xs" id="ts2-grad-add-mid">+ Mid Stop</button>` : ''}
          </div>
        </div>`;

      let body = '';
      if (bgSubMode === 'solid') {
        const sHex = bg.color || draft.colors.background;
        body = `
          <div class="ts2-color-card">
            <div class="ts2-color-top">
              <label class="ts2-swatch-wrap">
                <span class="ts2-swatch-dot" style="background:${toCssColor(sHex)}"></span>
                <input type="color" id="ts2-bg-solid" value="${toRgb6(sHex)}" />
              </label>
              <div class="ts2-color-meta">
                <span class="ts2-color-lbl">Canvas Fill Color</span>
                <input type="text" class="ts2-hex-input" id="ts2-bg-solid-hex" value="${sHex}" maxlength="9" spellcheck="false" />
              </div>
              <button type="button" class="btn-ghost btn-xs" id="ts2-bg-sync-base">Match Surface</button>
            </div>
          </div>`;
      } else if (bgSubMode === 'gradient') {
        body = stopsEditor();
      } else if (bgSubMode === 'pattern' || bgSubMode === 'fractal') {
        const list = bgSubMode === 'fractal' ? FRACTAL_MOTIFS : CLASSIC_MOTIFS;
        body = `
          <div class="ts2-motif-thumb-grid ${bgSubMode === 'fractal' ? 'is-fractal' : ''}" id="ts2-motif-thumb-grid">
            ${list.map((m) => `
              <button type="button" class="ts2-motif-tile ${bg.pattern === m.id ? 'active' : ''}" data-ts-motif="${m.id}">
                <canvas class="ts2-motif-canvas" data-motif-thumb="${m.id}" width="112" height="72"></canvas>
                <span class="ts2-motif-lbl">${m.label}</span>
              </button>
            `).join('')}
          </div>
          <div class="ts2-field-row">
            <div class="ts2-color-card">
              <div class="ts2-color-top">
                <label class="ts2-swatch-wrap">
                  <span class="ts2-swatch-dot" style="background:${toCssColor(pHex)}"></span>
                  <input type="color" id="ts2-motif-color" value="${toRgb6(pHex)}" />
                </label>
                <div class="ts2-color-meta">
                  <span class="ts2-color-lbl">Motif Ink</span>
                  <input type="text" class="ts2-hex-input" id="ts2-motif-hex" value="${pHex}" maxlength="9" spellcheck="false" />
                </div>
              </div>
              <div class="ts2-motif-quick">
                ${[
                  ['Accent', toRgb6(draft.colors.accent)],
                  ['Secondary', toRgb6(draft.colors.secondary)],
                  ['TIR', toRgb6(draft.colors.tir)],
                  ['Light', '#FFFFFF'],
                  ['Dark', '#0D1016'],
                ].map(([lbl, rgb]) => `
                  <button type="button" class="ts2-motif-qbtn" data-ts-motif-quick="${rgb}" title="Use ${lbl} ink">
                    <i style="background:${rgb}"></i><span>${lbl}</span>
                  </button>
                `).join('')}
              </div>
            </div>
            <div class="ts2-slider-box">
              <div class="ts2-slider-head"><span>Intensity</span><strong id="ts2-motif-alpha-val">${pAlphaPct}%</strong></div>
              <input type="range" id="ts2-motif-alpha" min="4" max="65" value="${Math.max(4, Math.min(65, pAlphaPct))}" />
              <div class="ts2-slider-head" style="margin-top:6px;"><span>${bgSubMode === 'fractal' ? 'Zoom' : 'Scale'}</span><strong id="ts2-motif-scale-val">${pScale.toFixed(2)}×</strong></div>
              <input type="range" id="ts2-motif-scale" min="0.5" max="2.0" step="0.05" value="${pScale}" />
            </div>
          </div>
          <details class="ts2-sub-disclosure">
            <summary>Base Gradient Underlay <span>▾</span></summary>
            <div style="margin-top:8px;">${stopsEditor()}</div>
          </details>`;
      } else if (bgSubMode === 'image') {
        const dimPct = Math.round((bg.imageDim || 0) * 100);
        body = `
          <div class="ts2-img-drop">
            <div class="ts2-img-info">
              <span class="ts2-sec-title">${bg.imageRef ? escapeHtml(bg.imageRef) : 'Upload a wallpaper or texture'}</span>
              <span class="ts2-sec-sub">PNG, JPG, or WebP · Stays 100% local on your machine</span>
            </div>
            <div class="ts2-img-btns">
              <label class="btn-primary btn-xs" style="cursor:pointer;">Choose Image<input type="file" id="ts2-bg-img-file" accept="image/*" hidden /></label>
              ${bg._dataUrl ? `<button type="button" class="btn-ghost btn-xs" id="ts2-extract-palette-btn">✦ Extract Colors</button>` : ''}
              ${bg._dataUrl ? `<button type="button" class="btn-ghost btn-xs" id="ts2-bg-img-clear">Remove</button>` : ''}
            </div>
          </div>
          <div class="ts2-field-row">
            <div class="ts2-field">
              <span class="ts2-field-lbl">Fit Mode</span>
              <div class="ts2-seg">
                ${['cover', 'contain', 'tile'].map((m) => `
                  <button type="button" class="ts2-seg-btn ${(bg.imageFill || 'cover') === m ? 'active' : ''}" data-ts-img-fill="${m}">${m[0].toUpperCase() + m.slice(1)}</button>
                `).join('')}
              </div>
            </div>
            <div class="ts2-slider-box">
              <div class="ts2-slider-head"><span>Readability Dim</span><strong id="ts2-img-dim-val">${dimPct}%</strong></div>
              <input type="range" id="ts2-img-dim" min="0" max="80" value="${dimPct}" />
            </div>
          </div>`;
      }

      return `<div class="ts2-ctrl-stack">${modeSeg}${body}</div>`;
    }

    function renderTypeTab() {
      const t = draft.typography;
      return `
        <div class="ts2-ctrl-stack">
          <div class="ts2-section">
            <div class="ts2-sec-head"><span class="ts2-sec-title">Curated Font Pairings</span></div>
            <div class="ts2-pill-row">
              ${FONT_PAIRINGS.map((p) => `
                <button type="button" class="ts2-chip ${t.headingFont === p.heading && t.bodyFont === p.body ? 'active' : ''}" data-ts-font-pair="${p.id}">
                  ${p.label} <span class="ts2-chip-dim">${p.heading === p.body ? p.heading.split(' ')[0] : `${p.heading.split(' ')[0]} + ${p.body.split(' ')[0]}`}</span>
                </button>
              `).join('')}
            </div>
          </div>

          <div class="ts2-section">
            <div class="ts2-sec-head"><span class="ts2-sec-title">Heading Typeface</span></div>
            <div class="ts2-font-grid">
              ${FONT_CHOICES.map((f) => `
                <button type="button" class="ts2-font-card ${t.headingFont === f.id ? 'active' : ''}" data-ts-hfont="${f.id}">
                  <span class="ts2-font-aa" style="font-family:${f.stack}">Aa</span>
                  <span class="ts2-font-name">${f.label}</span>
                  <span class="ts2-font-sub">${f.sample}</span>
                </button>
              `).join('')}
            </div>
          </div>

          <div class="ts2-section">
            <div class="ts2-sec-head"><span class="ts2-sec-title">Body Typeface</span></div>
            <div class="ts2-font-grid">
              ${FONT_CHOICES.map((f) => `
                <button type="button" class="ts2-font-card ${t.bodyFont === f.id ? 'active' : ''}" data-ts-bfont="${f.id}">
                  <span class="ts2-font-aa" style="font-family:${f.stack}">Ag</span>
                  <span class="ts2-font-name">${f.label}</span>
                  <span class="ts2-font-sub">${f.sample}</span>
                </button>
              `).join('')}
            </div>
          </div>

          <div class="ts2-field-row">
            <div class="ts2-field">
              <span class="ts2-field-lbl">Text Scale</span>
              <div class="ts2-seg">
                ${[['s', 'S'], ['m', 'M'], ['l', 'L'], ['xl', 'XL']].map(([id, lbl]) => `
                  <button type="button" class="ts2-seg-btn ${t.sizeScale === id ? 'active' : ''}" data-ts-scale="${id}">${lbl}</button>
                `).join('')}
              </div>
            </div>
            <div class="ts2-field">
              <span class="ts2-field-lbl">Line Spacing</span>
              <div class="ts2-seg">
                ${[['compact', 'Compact'], ['normal', 'Normal'], ['relaxed', 'Relaxed']].map(([id, lbl]) => `
                  <button type="button" class="ts2-seg-btn ${t.lineSpacing === id ? 'active' : ''}" data-ts-lh="${id}">${lbl}</button>
                `).join('')}
              </div>
            </div>
          </div>
        </div>`;
    }

    function renderShapeTab() {
      const sh = draft.shape;
      const fx = draft.effects;
      const fl = draft.flags;
      const acc = toCssColor(draft.colors.accent);
      const onAcc = toCssColor(draft.colors.onAccent);
      const bStr = toCssColor(draft.colors.borderStrong);
      const glassPct = Math.round((fx.glass || 0) * 100);

      return `
        <div class="ts2-ctrl-stack">
          <div class="ts2-section">
            <div class="ts2-sec-head"><span class="ts2-sec-title">Corner Geometry</span></div>
            <div class="ts2-visual-4">
              ${[
                ['sharp', 'Sharp', '2px'],
                ['soft', 'Soft', '8px'],
                ['rounded', 'Rounded', '14px'],
                ['pill', 'Pill', '22px'],
              ].map(([id, lbl, rad]) => `
                <button type="button" class="ts2-vis-card ${sh.corner === id ? 'active' : ''}" data-ts-corner="${id}">
                  <span class="ts2-corner-glyph" style="border-radius:${rad}"></span>
                  <span>${lbl}</span>
                </button>
              `).join('')}
            </div>
          </div>

          <div class="ts2-section">
            <div class="ts2-sec-head"><span class="ts2-sec-title">Button Style</span></div>
            <div class="ts2-visual-4">
              ${[
                ['filled', 'Filled'],
                ['outlined', 'Outlined'],
                ['ghost', 'Ghost'],
                ['keycap', 'Keycap'],
              ].map(([id, lbl]) => `
                <button type="button" class="ts2-vis-card ${sh.buttonStyle === id ? 'active' : ''}" data-ts-btnstyle="${id}">
                  <span class="ts2-btn-sample" style="${btnStyleCss(id, acc, onAcc, bStr)}">Send</span>
                  <span>${lbl}</span>
                </button>
              `).join('')}
            </div>
          </div>

          <div class="ts2-field-row">
            <div class="ts2-field">
              <span class="ts2-field-lbl">Emblem Badge</span>
              <div class="ts2-visual-3">
                ${[['mouse', 'Mouse'], ['barbatos', 'Barbatos'], ['tekkadan', 'Tekkadan']].map(([id, lbl]) => `
                  <button type="button" class="ts2-vis-card ${fl.emblem === id ? 'active' : ''}" data-ts-emblem="${id}">
                    <span class="ts2-emblem-ico">${emblemSvg(id, 'currentColor')}</span>
                    <span>${lbl}</span>
                  </button>
                `).join('')}
              </div>
            </div>
            <div class="ts2-field">
              <span class="ts2-field-lbl">Appearance Flag</span>
              <div class="ts2-seg">
                <button type="button" class="ts2-seg-btn ${!fl.isLight ? 'active' : ''}" data-ts-light="0">Dark Mode</button>
                <button type="button" class="ts2-seg-btn ${fl.isLight ? 'active' : ''}" data-ts-light="1">Light Mode</button>
              </div>
              <span class="ts2-sec-sub" style="margin-top:4px;">Tells iOS &amp; Android status bars whether to use light or dark glyphs.</span>
            </div>
          </div>

          <div class="ts2-slider-box">
            <div class="ts2-slider-head"><span>Frosted Glass Surfaces</span><strong id="ts2-glass-val">${glassPct}%</strong></div>
            <input type="range" id="ts2-glass" min="0" max="100" value="${glassPct}" />
          </div>

          <div class="ts2-field-row three">
            <div class="ts2-field">
              <span class="ts2-field-lbl">Shadow Depth</span>
              <div class="ts2-seg">
                ${[['none', 'None'], ['standard', 'Std'], ['deep', 'Deep']].map(([id, lbl]) => `
                  <button type="button" class="ts2-seg-btn ${fx.shadow === id ? 'active' : ''}" data-ts-shadow="${id}">${lbl}</button>
                `).join('')}
              </div>
            </div>
            <div class="ts2-field">
              <span class="ts2-field-lbl">Motion</span>
              <div class="ts2-seg">
                ${[['full', 'Full'], ['reduced', 'Calm'], ['off', 'Off']].map(([id, lbl]) => `
                  <button type="button" class="ts2-seg-btn ${fx.animation === id ? 'active' : ''}" data-ts-anim="${id}">${lbl}</button>
                `).join('')}
              </div>
            </div>
            <div class="ts2-field">
              <span class="ts2-field-lbl">Density</span>
              <div class="ts2-seg">
                ${[['compact', 'Tight'], ['cozy', 'Cozy'], ['spacious', 'Airy']].map(([id, lbl]) => `
                  <button type="button" class="ts2-seg-btn ${fx.density === id ? 'active' : ''}" data-ts-density="${id}">${lbl}</button>
                `).join('')}
              </div>
            </div>
          </div>
        </div>`;
    }

    function renderLibrary() {
      const cards = library.length ? library.map((t) => {
        const isAct = activeId && t.id === activeId;
        const c = t.colors;
        const motifTag = t.background && t.background.type === 'pattern' && t.background.pattern
          ? t.background.pattern
          : (t.background && t.background.type) || 'solid';
        return `
          <div class="ts2-lib-card ${isAct ? 'is-active' : ''}">
            <canvas class="ts2-lib-canvas" data-lib-thumb="${escapeHtml(t.id)}" width="88" height="54"></canvas>
            <div class="ts2-lib-meta">
              <div class="ts2-lib-name">${escapeHtml(t.name)} ${isAct ? '<span class="ts2-active-pill">Active</span>' : ''}</div>
              <div class="ts2-lib-sub">${escapeHtml(motifTag)} · ${escapeHtml((t.typography && t.typography.bodyFont) || 'Chakra Petch')}</div>
              <div class="ts2-lib-dots">
                <i style="background:${toCssColor(c.background)}"></i>
                <i style="background:${toCssColor(c.bubbleMine)}"></i>
                <i style="background:${toCssColor(c.accent)}"></i>
                <i style="background:${toCssColor(c.secondary)}"></i>
              </div>
            </div>
            <div class="ts2-lib-btns">
              <button type="button" class="btn-ghost btn-xs" data-ts-lib-apply="${escapeHtml(t.id)}">Apply</button>
              <button type="button" class="btn-ghost btn-xs" data-ts-lib-edit="${escapeHtml(t.id)}">Edit</button>
              <button type="button" class="btn-ghost btn-xs" data-ts-lib-phone="${escapeHtml(t.id)}" title="Send to Phone">Phone</button>
              <button type="button" class="btn-ghost btn-xs" data-ts-lib-del="${escapeHtml(t.id)}" title="Delete">×</button>
            </div>
          </div>`;
      }).join('') : `<div class="muted" style="font-size:12px;">No saved themes yet — tweak any preset or click ✦ Shuffle, then hit <strong>Save</strong> or <strong>Apply Theme</strong>.</div>`;

      return `
        <div class="ts2-library-wrap">
          <div class="ts2-library-head">
            <div>
              <span class="ts2-library-title">My Themes</span>
              <span class="ts2-sec-sub" style="margin-left:8px;">Saved locally &amp; synced with gateway</span>
            </div>
            <div class="ts2-library-acts">
              ${activeId ? `<button type="button" class="btn-ghost btn-xs" id="ts2-reset-builtin">Reset to Built-in</button>` : ''}
              <button type="button" class="btn-ghost btn-xs" id="ts2-new-theme">+ New Theme</button>
            </div>
          </div>
          <div class="ts2-library-grid">${cards}</div>
        </div>`;
    }

    function renderPhoneDrawer() {
      if (!phoneDrawerOpen) return '';
      const clean = exportCleanDocument(draft);
      const filename = `${slugify(clean.name)}.modesty-theme.json`;
      const sizeKb = (JSON.stringify(clean).length / 1024).toFixed(1);
      let qrHtml = '';
      if (phoneSyncState.status === 'loading') {
        qrHtml = `<div class="muted" style="font-size:12px;">Publishing to gateway…</div>`;
      } else if (phoneSyncState.status === 'ready' && phoneSyncState.qrSvg) {
        qrHtml = `<div class="ts2-qr-svg">${phoneSyncState.qrSvg}</div>`;
      } else {
        qrHtml = `<div class="muted" style="font-size:11.5px;line-height:1.45;">${escapeHtml(phoneSyncState.error || 'Rebuild or point to your paired gateway (e.g. Onyx) for live QR transfer — direct file download works offline right now.')}</div>`;
      }

      const reachPill = phoneSyncState.status === 'ready'
        ? (phoneSyncState.isLoopback
          ? `<span class="ts2-reach-pill is-warn">⚠ Localhost only — enter your Tailscale/Onyx URL below for phone scan</span>`
          : `<span class="ts2-reach-pill is-ok">✓ Phone-reachable share link (15m signed token)</span>`)
        : '';

      return `
        <div class="ts2-phone-drawer" id="ts2-phone-drawer">
          <div class="ts2-phone-drawer-head">
            <div>
              <h4>Send “${escapeHtml(clean.name)}” to Phone</h4>
              <div class="card-sub">Portable <code>${escapeHtml(filename)}</code> · schema v1 · ${sizeKb} KB · iOS &amp; Android</div>
            </div>
            <button type="button" class="btn-ghost btn-xs" id="ts2-close-phone">Close</button>
          </div>
          <div class="ts2-phone-drawer-body">
            <div class="ts2-phone-qr-box">${qrHtml}</div>
            <div class="ts2-phone-actions">
              ${reachPill}
              <p class="card-sub" style="margin:0;">
                ${phoneSyncState.status === 'ready'
                  ? `Scan with your iPhone or Android camera to open a themed 1-tap install page right on your phone.`
                  : `Transfer <code>${escapeHtml(filename)}</code> via AirDrop, Taildrop, or Files — or enter your paired Onyx gateway URL below to publish a scannable QR.`}
              </p>
              ${phoneSyncState.url ? `
                <div class="ts2-url-row">
                  <code class="ts2-sync-url">${escapeHtml(phoneSyncState.url)}</code>
                  <button type="button" class="btn-ghost btn-xs" id="ts2-copy-link">Copy Link</button>
                </div>` : ''}
              <div class="ts2-gw-override">
                <input type="text" class="ts2-gw-input" id="ts2-phone-gw-url" value="${escapeHtml(phoneGatewayOverride)}" placeholder="Optional paired gateway URL (e.g. https://onyx.tailnet.ts.net or http://100.x.y.z:8790)" />
                <button type="button" class="btn-ghost btn-xs" id="ts2-retry-sync">Push &amp; Refresh QR</button>
              </div>
              <div class="btn-row">
                <button type="button" class="btn-primary btn-xs" id="ts2-download-json">Download .modesty-theme.json</button>
                <button type="button" class="btn-ghost btn-xs" id="ts2-copy-json">Copy JSON</button>
              </div>
            </div>
          </div>
        </div>`;
    }

    function paintThumbnailsAsync() {
      const token = ++thumbRenderToken;
      // Paint motif thumbnails progressively so tab switching is instant (0ms jank)
      const motifCanvases = Array.from(rootEl.querySelectorAll('canvas[data-motif-thumb]'));
      let idx = 0;
      function paintBatch() {
        if (token !== thumbRenderToken) return;
        const start = performance.now();
        while (idx < motifCanvases.length) {
          const cv = motifCanvases[idx++];
          const kind = cv.dataset.motifThumb;
          const previewDoc = {
            colors: draft.colors,
            background: {
              type: 'pattern',
              colors: (draft.background && draft.background.colors && draft.background.colors.length >= 2)
                ? draft.background.colors
                : [draft.colors.background, draft.colors.backgroundDeep],
              direction: (draft.background && draft.background.direction) || 'diagonal',
              pattern: kind,
              patternColor: (draft.background && draft.background.patternColor) || setAlphaPreserveRgb(draft.colors.accent, 0.24),
              patternScale: (draft.background && draft.background.patternScale) || 1.0,
            },
          };
          renderThemeBackground(cv, previewDoc);
          // Yield to browser paint after 10ms per frame so UI stays 60fps
          if (performance.now() - start > 10 && idx < motifCanvases.length) {
            requestAnimationFrame(paintBatch);
            return;
          }
        }
      }
      if (motifCanvases.length) requestAnimationFrame(paintBatch);

      // Paint saved library thumbnails
      rootEl.querySelectorAll('canvas[data-lib-thumb]').forEach((cv) => {
        const t = library.find((item) => item.id === cv.dataset.libThumb);
        if (t) renderThemeBackground(cv, t);
      });
    }

    function render() {
      const tabContent = activeTab === 'palette' ? renderPaletteTab()
        : activeTab === 'background' ? renderBackgroundTab()
        : activeTab === 'type' ? renderTypeTab()
        : renderShapeTab();

      rootEl.innerHTML = `
        <div class="ts2-shell" id="ts2-drop-zone">
          <div class="ts2-top-bar">
            <div class="ts2-top-left">
              <input type="text" class="ts2-name-input" id="ts2-name" value="${escapeHtml(draft.name)}" placeholder="Theme name…" aria-label="Theme name" />
              <div class="ts2-undo-grp">
                <button type="button" class="btn-ghost btn-xs" id="ts2-undo" ${undoStack.length ? '' : 'disabled'} title="Undo (Ctrl+Z)">↶</button>
                <button type="button" class="btn-ghost btn-xs" id="ts2-redo" ${redoStack.length ? '' : 'disabled'} title="Redo (Ctrl+Shift+Z)">↷</button>
              </div>
              <button type="button" class="ts2-live-pill ${liveOnApp ? 'active' : ''}" id="ts2-live-toggle" title="Preview your edits live across the Modesty Desktop window">
                <span class="ts2-live-dot"></span><span>Live on App</span>
              </button>
            </div>
            <div class="ts2-top-actions">
              <label class="btn-ghost btn-xs" style="cursor:pointer;" title="Import or drag-and-drop a .modesty-theme.json file">Import<input type="file" id="ts2-import-file" accept=".json,.modesty-theme.json" hidden /></label>
              <button type="button" class="btn-ghost btn-xs" id="ts2-send-phone">Send to Phone</button>
              <button type="button" class="btn-ghost btn-xs" id="ts2-save">Save${isDirty ? ' •' : ''}</button>
              <button type="button" class="btn-primary btn-xs" id="ts2-apply">Apply Theme</button>
            </div>
          </div>

          <div class="ts2-workspace ${previewMode === 'both' ? 'is-wide-preview' : ''}">
            <div class="ts2-preview-col">
              <div class="ts2-preview-head">
                <div class="ts2-seg" role="tablist" aria-label="Preview device">
                  <button type="button" class="ts2-seg-btn ${previewMode === 'phone' ? 'active' : ''}" data-ts-preview="phone">Phone</button>
                  <button type="button" class="ts2-seg-btn ${previewMode === 'desktop' ? 'active' : ''}" data-ts-preview="desktop">Desktop</button>
                  <button type="button" class="ts2-seg-btn ${previewMode === 'both' ? 'active' : ''}" data-ts-preview="both">Both</button>
                </div>
                <div class="ts2-preview-toggles">
                  <button type="button" class="ts2-chip ${compareMode ? 'active' : ''}" id="ts2-compare-toggle" title="Drag curtain left/right to compare Before vs After">Compare</button>
                  <button type="button" class="ts2-chip ${canvasOnly ? 'active' : ''}" id="ts2-canvas-only" title="Hide sample chat to inspect background">${canvasOnly ? 'Chat' : 'Canvas'}</button>
                </div>
              </div>
              <div class="ts2-preview-stage is-${previewMode}" id="ts2-preview-stage"></div>
              <div class="ts2-preview-hint">${compareMode ? 'Drag the ↔ handle across the screen to compare Before vs After' : 'Tap any element to paint it · Type in the phone composer to test live chat'}</div>
              <div id="ts2-quick-paint-wrap"></div>
              <div id="ts2-wcag-wrap"></div>
            </div>

            <div class="ts2-controls-col">
              <div class="ts2-tabs" role="tablist">
                ${[
                  ['palette', 'Palette'],
                  ['background', 'Background'],
                  ['type', 'Typography'],
                  ['shape', 'Shape & FX'],
                ].map(([id, lbl]) => `
                  <button type="button" class="ts2-tab ${activeTab === id ? 'active' : ''}" data-ts-tab="${id}">${lbl}</button>
                `).join('')}
              </div>
              <div class="ts2-tab-body">${tabContent}</div>
            </div>
          </div>

          ${renderPhoneDrawer()}
          ${renderLibrary()}
        </div>
      `;

      updateLivePreviewOnly();
      paintThumbnailsAsync();
      bindEvents();
    }

    function saveDraftToLibrary(applyNow) {
      const { doc: safe } = validateAndRepairTheme(draft, autoFixContrast);
      safe.name = (safe.name || 'Custom Theme').trim();
      if (!safe.id || safe.id.startsWith('builtin-')) safe.id = `custom-${slugify(safe.name)}-${Date.now().toString(36).slice(-4)}`;
      draft = clone(safe);
      const idx = library.findIndex((t) => t.id === safe.id);
      if (idx >= 0) library[idx] = clone(safe);
      else library.unshift(clone(safe));
      saveLibrary(library);
      isDirty = false;
      if (applyNow) {
        activeId = safe.id;
        liveOnApp = false;
        applyCustomThemeToDesktop(safe, true);
        toast(`Applied “${safe.name}”`);
      } else {
        toast(`Saved “${safe.name}”`);
      }
      render();
    }

    async function publishAndShowPhoneQr(docToSend) {
      if (docToSend) { draft = clone(docToSend); syncBgSubModeFromDraft(); }
      phoneDrawerOpen = true;
      phoneSyncState = { status: 'loading', url: '', downloadUrl: '', qrSvg: '', isLoopback: false, error: '' };
      render();
      const { doc: safe } = validateAndRepairTheme(draft, autoFixContrast);
      const payload = exportCleanDocument(safe);
      try {
        const res = await gatewayFetch('/api/themes', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(payload),
        });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const data = await res.json();
        const id = data.id || payload.id;
        const qrPath = data.qr_path || `/api/themes/${encodeURIComponent(id)}/qr.svg`;
        const qrRes = await gatewayFetch(qrPath);
        const qrSvg = qrRes.ok ? await qrRes.text() : '';
        const shareUrl = data.share_url || data.download_url || '';
        phoneSyncState = {
          status: qrSvg ? 'ready' : 'error',
          url: shareUrl,
          downloadUrl: data.download_url || shareUrl,
          qrSvg,
          isLoopback: Boolean(data.is_loopback) || /^https?:\/\/(127\.0\.0\.1|localhost)(:|\/|$)/i.test(shareUrl),
          error: qrSvg ? '' : 'Gateway did not return QR SVG.',
        };
      } catch (err) {
        phoneSyncState = {
          status: 'error',
          url: '',
          downloadUrl: '',
          qrSvg: '',
          isLoopback: false,
          error: `Could not reach /api/themes on gateway (${err && err.message ? err.message : 'offline'}) — rebuild the gateway binary or enter your Onyx URL below, or use Download .modesty-theme.json.`,
        };
      }
      render();
      requestAnimationFrame(() => {
        rootEl.querySelector('#ts2-phone-drawer')?.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
      });
    }

    function importThemeJsonText(text) {
      try {
        const parsed = JSON.parse(text);
        if (!parsed || !parsed.colors || typeof parsed.colors !== 'object') throw new Error('Invalid theme file');
        pushUndo();
        const base = clone(PHONE_PRESETS[parsed.baseTheme] || PHONE_PRESETS.dark);
        draft = {
          ...base,
          ...parsed,
          colors: { ...base.colors, ...parsed.colors },
          background: { ...base.background, ...(parsed.background || {}) },
          shape: { ...base.shape, ...(parsed.shape || {}) },
          typography: { ...base.typography, ...(parsed.typography || {}) },
          effects: { ...base.effects, ...(parsed.effects || {}) },
          flags: { ...base.flags, ...(parsed.flags || {}) },
        };
        if (!draft.id || draft.id.startsWith('builtin-')) draft.id = `imported-${slugify(draft.name)}-${Date.now().toString(36).slice(-3)}`;
        syncBgSubModeFromDraft();
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        toast(`Imported “${draft.name || 'Custom Theme'}”`);
        render();
      } catch {
        toast('Could not parse .modesty-theme.json file.', true);
      }
    }

    function jumpToToken(tokenKey) {
      if (tokenKey === 'background') {
        activeTab = 'background';
        render();
        return;
      }
      activeTab = 'palette';
      openColorGroup = TOKEN_TO_GROUP[tokenKey] || 'surfaces';
      highlightedToken = tokenKey;
      render();
      requestAnimationFrame(() => {
        const card = rootEl.querySelector(`[data-ts-token-card="${tokenKey}"]`);
        if (card) card.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
      });
      setTimeout(() => {
        if (highlightedToken === tokenKey) {
          highlightedToken = null;
          const card = rootEl.querySelector(`[data-ts-token-card="${tokenKey}"]`);
          if (card) card.classList.remove('is-focused');
        }
      }, 1800);
    }

    function bindEvents() {
      // Name input
      const nameInput = rootEl.querySelector('#ts2-name');
      if (nameInput) {
        nameInput.addEventListener('input', () => {
          draft.name = nameInput.value;
          isDirty = true;
          updateLivePreviewOnly();
        });
      }

      // Undo / Redo
      rootEl.querySelector('#ts2-undo')?.addEventListener('click', performUndo);
      rootEl.querySelector('#ts2-redo')?.addEventListener('click', performRedo);

      // Live on App toggle
      rootEl.querySelector('#ts2-live-toggle')?.addEventListener('click', () => {
        liveOnApp = !liveOnApp;
        if (liveOnApp) {
          preLiveTheme = document.body.dataset.theme || 'nocturne';
          preLiveCustomDoc = activeAppliedDoc ? clone(activeAppliedDoc) : null;
          applyCustomThemeToDesktop(draft, false);
        } else {
          if (preLiveCustomDoc) {
            applyCustomThemeToDesktop(preLiveCustomDoc, false);
          } else {
            clearCustomThemeFromDesktop(true);
            if (preLiveTheme) document.body.dataset.theme = preLiveTheme;
          }
        }
        render();
      });

      // Import file + drag & drop
      rootEl.querySelector('#ts2-import-file')?.addEventListener('change', (e) => {
        const file = e.target.files && e.target.files[0];
        if (!file) return;
        const reader = new FileReader();
        reader.onload = () => importThemeJsonText(String(reader.result || ''));
        reader.readAsText(file);
      });

      const dropZone = rootEl.querySelector('#ts2-drop-zone');
      if (dropZone) {
        dropZone.addEventListener('dragover', (e) => {
          e.preventDefault();
          dropZone.classList.add('is-drag-over');
        });
        dropZone.addEventListener('dragleave', () => dropZone.classList.remove('is-drag-over'));
        dropZone.addEventListener('drop', (e) => {
          e.preventDefault();
          dropZone.classList.remove('is-drag-over');
          const file = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
          if (!file) return;
          const reader = new FileReader();
          reader.onload = () => importThemeJsonText(String(reader.result || ''));
          reader.readAsText(file);
        });
      }

      // Top actions
      rootEl.querySelector('#ts2-save')?.addEventListener('click', () => saveDraftToLibrary(false));
      rootEl.querySelector('#ts2-apply')?.addEventListener('click', () => saveDraftToLibrary(true));
      rootEl.querySelector('#ts2-send-phone')?.addEventListener('click', () => publishAndShowPhoneQr());

      // Preview controls
      rootEl.querySelectorAll('[data-ts-preview]').forEach((btn) => {
        btn.addEventListener('click', () => {
          previewMode = btn.dataset.tsPreview;
          if (previewMode === 'both') compareMode = false;
          render();
        });
      });
      rootEl.querySelector('#ts2-compare-toggle')?.addEventListener('click', () => {
        if (previewMode === 'both') previewMode = 'phone';
        compareMode = !compareMode;
        if (compareMode) {
          baselineDoc = activeAppliedDoc ? clone(activeAppliedDoc) : clone(PHONE_PRESETS.dark);
        }
        render();
      });
      rootEl.querySelector('#ts2-canvas-only')?.addEventListener('click', () => {
        canvasOnly = !canvasOnly;
        render();
      });

      // Preview stage: interactive mock chat, compare curtain drag, and click-to-paint
      const previewStage = rootEl.querySelector('#ts2-preview-stage');
      if (previewStage) {
        previewStage.addEventListener('submit', (e) => {
          const form = e.target.closest('[data-ts-mock-form]');
          if (!form) return;
          e.preventDefault();
          const inp = form.querySelector('.ts2-mock-input');
          const txt = inp ? inp.value.trim() : '';
          if (!txt) return;
          mockMessages.push({ role: 'user', text: txt });
          if (mockMessages.length > 4) mockMessages = mockMessages.slice(-4);
          updateLivePreviewOnly();
          setTimeout(() => {
            mockMessages.push({ role: 'assistant', text: `Live preview in ${draft.typography.bodyFont} · ${draft.shape.corner} corners.` });
            if (mockMessages.length > 4) mockMessages = mockMessages.slice(-4);
            updateLivePreviewOnly();
          }, 260);
        });

        previewStage.addEventListener('pointerdown', (e) => {
          const div = e.target.closest('#ts2-compare-divider');
          if (!div) return;
          e.preventDefault();
          const frame = div.closest('.ts2-device-frame');
          if (!frame) return;
          div.setPointerCapture(e.pointerId);
          const onMove = (ev) => {
            const rect = frame.getBoundingClientRect();
            comparePct = Math.max(8, Math.min(92, ((ev.clientX - rect.left) / Math.max(1, rect.width)) * 100));
            const afterEl = frame.querySelector('#ts2-compare-after');
            if (afterEl) afterEl.style.clipPath = `inset(0 0 0 ${comparePct.toFixed(1)}%)`;
            div.style.left = `${comparePct.toFixed(1)}%`;
          };
          const onUp = () => {
            div.removeEventListener('pointermove', onMove);
            div.removeEventListener('pointerup', onUp);
          };
          div.addEventListener('pointermove', onMove);
          div.addEventListener('pointerup', onUp);
        });

        previewStage.addEventListener('click', (e) => {
          if (compareMode) return;
          if (e.target.closest('.ts2-mock-input')) return;
          if (e.target.closest('button[type="submit"]') && !e.shiftKey) return;
          const target = e.target.closest('[data-ts-inspect]');
          if (!target) return;
          const key = target.dataset.tsInspect;
          if (key === 'background') {
            activeTab = 'background';
            quickPaintToken = null;
            render();
            return;
          }
          quickPaintToken = key;
          renderQuickPaintBar();
        });
      }

      // Inline Quick-Paint bar events
      const qpWrap = rootEl.querySelector('#ts2-quick-paint-wrap');
      if (qpWrap) {
        qpWrap.addEventListener('click', (e) => {
          if (e.target.closest('#ts2-qp-close')) { quickPaintToken = null; renderQuickPaintBar(); return; }
          if (e.target.closest('#ts2-qp-jump')) { const k = quickPaintToken; quickPaintToken = null; jumpToToken(k); return; }
          const sw = e.target.closest('[data-ts-qp-swatch]');
          if (sw && quickPaintToken) {
            mutateDraft((d) => {
              d.colors[quickPaintToken] = setRgbPreserveAlpha(d.colors[quickPaintToken], sw.dataset.tsQpSwatch);
            }, true);
          }
        });
        qpWrap.addEventListener('input', (e) => {
          if (e.target.id === 'ts2-qp-color' && quickPaintToken) {
            draft.colors[quickPaintToken] = setRgbPreserveAlpha(draft.colors[quickPaintToken], e.target.value);
            isDirty = true;
            if (liveOnApp) applyCustomThemeToDesktop(draft, false);
            updateLivePreviewOnly();
          }
        });
        qpWrap.addEventListener('change', (e) => {
          if (e.target.id === 'ts2-qp-color' && quickPaintToken) { pushUndo(); return; }
          if (e.target.id === 'ts2-qp-hex' && quickPaintToken) {
            const norm = normalizeAarrggbb(e.target.value, (draft.colors[quickPaintToken] || '#FF000000').slice(1, 3));
            if (norm) mutateDraft((d) => { d.colors[quickPaintToken] = norm; }, true);
          }
        });
      }

      // WCAG bar
      rootEl.querySelector('#ts2-wcag-wrap')?.addEventListener('click', (e) => {
        if (e.target.closest('#ts2-wcag-toggle')) {
          contrastDrawerOpen = !contrastDrawerOpen;
          updateLivePreviewOnly();
          return;
        }
        const jump = e.target.closest('[data-ts-jump-token]');
        if (jump) jumpToToken(jump.dataset.tsJumpToken);
      });
      rootEl.querySelector('#ts2-wcag-wrap')?.addEventListener('change', (e) => {
        if (e.target.id === 'ts2-autofix-chk') {
          autoFixContrast = e.target.checked;
          if (liveOnApp) applyCustomThemeToDesktop(draft, false);
          updateLivePreviewOnly();
        }
      });

      // Main tabs
      rootEl.querySelectorAll('[data-ts-tab]').forEach((btn) => {
        btn.addEventListener('click', () => { activeTab = btn.dataset.tsTab; render(); });
      });

      // Palette tab — 2D Atmosphere XY Pad + Spectrum Hue Ribbon + Photo Inspiration
      let xyRaf = 0;
      const applyXYRealtime = (commitUndo) => {
        const res = synthesizeFromXY(xyX, xyY, xyHue, xyVib, genHarmony);
        const applyFn = (d) => {
          d.colors = res.colors;
          d.flags.isLight = res.isLight;
          d.flags.isNative = res.isOled;
          if (d.background.type === 'solid') d.background.color = res.colors.background;
          else if (d.background.type === 'gradient' || d.background.type === 'pattern') {
            d.background.colors = res.gradStops;
            if (d.background.type === 'pattern') {
              d.background.patternColor = setAlphaPreserveRgb(res.colors.accent, parseHex(d.background.patternColor || '#2EFFFFFF').a || 0.20);
            }
          }
        };
        if (commitUndo) {
          mutateDraft(applyFn);
          return;
        }
        applyFn(draft);
        isDirty = true;
        if (!xyRaf) {
          xyRaf = requestAnimationFrame(() => {
            xyRaf = 0;
            const puck = rootEl.querySelector('#ts2-xy-puck');
            const thumb = rootEl.querySelector('#ts2-hue-thumb');
            const accRgb = toRgb6(draft.colors.accent);
            if (puck) {
              puck.style.left = `${(xyX * 100).toFixed(1)}%`;
              puck.style.top = `${((1 - xyY) * 100).toFixed(1)}%`;
              puck.style.setProperty('--puck-accent', accRgb);
            }
            if (thumb) {
              thumb.style.left = `${((xyHue / 360) * 100).toFixed(1)}%`;
              thumb.style.background = accRgb;
            }
            if (liveOnApp) applyCustomThemeToDesktop(draft, false);
            updateLivePreviewOnly();
          });
        }
      };

      const xyPad = rootEl.querySelector('#ts2-xy-pad');
      if (xyPad) {
        const setFromPointer = (ev, finalCommit) => {
          const rect = xyPad.getBoundingClientRect();
          xyX = Math.max(0, Math.min(1, (ev.clientX - rect.left) / Math.max(1, rect.width)));
          xyY = Math.max(0, Math.min(1, 1 - (ev.clientY - rect.top) / Math.max(1, rect.height)));
          applyXYRealtime(finalCommit);
        };
        xyPad.addEventListener('pointerdown', (e) => {
          e.preventDefault();
          pushUndo();
          xyPad.setPointerCapture(e.pointerId);
          setFromPointer(e, false);
          const onMove = (ev) => setFromPointer(ev, false);
          const onUp = (ev) => {
            xyPad.removeEventListener('pointermove', onMove);
            xyPad.removeEventListener('pointerup', onUp);
            setFromPointer(ev, false);
            render();
          };
          xyPad.addEventListener('pointermove', onMove);
          xyPad.addEventListener('pointerup', onUp);
        });
      }

      const hueRibbon = rootEl.querySelector('#ts2-hue-ribbon');
      if (hueRibbon) {
        const setHueFromPointer = (ev) => {
          const rect = hueRibbon.getBoundingClientRect();
          const t = Math.max(0, Math.min(1, (ev.clientX - rect.left) / Math.max(1, rect.width)));
          xyHue = Math.round(t * 360);
          genAccent = toRgb6(hslToHex(xyHue, xyVib, 0.56));
          applyXYRealtime(false);
        };
        hueRibbon.addEventListener('pointerdown', (e) => {
          e.preventDefault();
          pushUndo();
          hueRibbon.setPointerCapture(e.pointerId);
          setHueFromPointer(e);
          const onMove = (ev) => setHueFromPointer(ev);
          const onUp = () => {
            hueRibbon.removeEventListener('pointermove', onMove);
            hueRibbon.removeEventListener('pointerup', onUp);
            render();
          };
          hueRibbon.addEventListener('pointermove', onMove);
          hueRibbon.addEventListener('pointerup', onUp);
        });
      }

      rootEl.querySelector('#ts2-vib-slider')?.addEventListener('input', (e) => {
        xyVib = Number(e.target.value) / 100;
        applyXYRealtime(false);
      });
      rootEl.querySelector('#ts2-vib-slider')?.addEventListener('change', () => { pushUndo(); render(); });

      rootEl.querySelectorAll('[data-ts-gen-harmony]').forEach((btn) => {
        btn.addEventListener('click', () => { genHarmony = btn.dataset.tsGenHarmony; applyXYRealtime(true); });
      });

      rootEl.querySelector('#ts2-photo-inspire')?.addEventListener('change', (e) => {
        const file = e.target.files && e.target.files[0];
        if (!file) return;
        const reader = new FileReader();
        reader.onload = () => {
          photoDataUrl = String(reader.result || '');
          photoFileName = file.name;
          extractPaletteFromImageDataUrl(photoDataUrl, (res) => {
            if (!res) { toast('Could not sample photo colors.', true); return; }
            photoGems = res.accents || [res.accentHex];
            const hsl = rgbToHsl(parseHex(res.accentHex).r, parseHex(res.accentHex).g, parseHex(res.accentHex).b);
            xyHue = Math.round(hsl.h);
            xyY = res.xyY;
            xyVib = Math.max(0.55, Math.min(0.95, hsl.s || 0.78));
            applyXYRealtime(true);
            toast(`Extracted ${photoGems.length} color seeds from ${file.name}`);
          });
        };
        reader.readAsDataURL(file);
      });

      rootEl.querySelectorAll('[data-ts-photo-gem]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const c = parseHex(btn.dataset.tsPhotoGem);
          const hsl = rgbToHsl(c.r, c.g, c.b);
          xyHue = Math.round(hsl.h);
          xyVib = Math.max(0.5, Math.min(0.95, hsl.s || 0.78));
          applyXYRealtime(true);
        });
      });

      rootEl.querySelector('#ts2-photo-use-bg')?.addEventListener('click', () => {
        if (!photoDataUrl) return;
        mutateDraft((d) => {
          d.background = { type: 'image', imageRef: photoFileName || 'wallpaper.jpg', imageFill: 'cover', imageDim: 0.35, _dataUrl: photoDataUrl };
          bgSubMode = 'image';
        });
        toast('Applied photo as background wallpaper');
      });

      // Starter templates
      rootEl.querySelectorAll('[data-ts-preset]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const base = PHONE_PRESETS[btn.dataset.tsPreset];
          if (!base) return;
          mutateDraft(() => {
            draft = clone(base);
            draft.id = `custom-${slugify(base.name)}-${Date.now().toString(36).slice(-3)}`;
            draft.name = `${base.name} Custom`;
            const acc = parseHex(base.colors.accent);
            xyHue = Math.round(rgbToHsl(acc.r, acc.g, acc.b).h);
            xyY = base.flags.isLight ? 0.80 : base.flags.isNative ? 0.04 : 0.24;
            genAccent = toRgb6(base.colors.accent);
            genMood = base.flags.isLight ? 'paper' : base.flags.isNative ? 'oled' : 'deep-dark';
            syncBgSubModeFromDraft();
          });
        });
      });

      rootEl.querySelector('#ts2-shuffle-btn')?.addEventListener('click', () => {
        xyHue = Math.floor(Math.random() * 360);
        xyX = Number((0.1 + Math.random() * 0.8).toFixed(2));
        xyY = Math.random() > 0.35 ? Number((0.04 + Math.random() * 0.44).toFixed(2)) : Number((0.66 + Math.random() * 0.30).toFixed(2));
        xyVib = Number((0.58 + Math.random() * 0.36).toFixed(2));
        genHarmony = HARMONIES[Math.floor(Math.random() * HARMONIES.length)].id;
        const allMotifs = [...CLASSIC_MOTIFS, ...FRACTAL_MOTIFS];
        const pickMotif = Math.random() > 0.3 ? allMotifs[Math.floor(Math.random() * allMotifs.length)].id : null;
        const res = synthesizeFromXY(xyX, xyY, xyHue, xyVib, genHarmony);
        mutateDraft((d) => {
          d.colors = res.colors;
          d.flags.isLight = res.isLight;
          d.flags.isNative = res.isOled;
          if (pickMotif) {
            d.background = {
              type: 'pattern',
              colors: res.gradStops,
              direction: Math.random() > 0.5 ? 'diagonal' : 'vertical',
              pattern: pickMotif,
              patternColor: setAlphaPreserveRgb(res.colors.accent, FRACTAL_IDS.has(pickMotif) ? 0.22 : 0.14),
              patternScale: 1.0,
            };
          } else {
            d.background = { type: 'gradient', colors: res.gradStops, direction: 'vertical' };
          }
          syncBgSubModeFromDraft();
        });
      });

      // Color groups + fine-tune pickers + hex inputs + alpha sliders
      rootEl.querySelectorAll('[data-ts-group]').forEach((btn) => {
        btn.addEventListener('click', () => {
          openColorGroup = openColorGroup === btn.dataset.tsGroup ? '' : btn.dataset.tsGroup;
          render();
        });
      });
      rootEl.querySelectorAll('[data-ts-color]').forEach((inp) => {
        inp.addEventListener('input', () => {
          const k = inp.dataset.tsColor;
          draft.colors[k] = setRgbPreserveAlpha(draft.colors[k], inp.value);
          if (k === 'background' && draft.background.type === 'solid') draft.background.color = draft.colors[k];
          isDirty = true;
          const card = inp.closest('.ts2-color-card');
          if (card) {
            const dot = card.querySelector('.ts2-swatch-dot');
            const hexIn = card.querySelector('.ts2-hex-input');
            if (dot) dot.style.background = toCssColor(draft.colors[k]);
            if (hexIn) hexIn.value = draft.colors[k];
          }
          if (liveOnApp) applyCustomThemeToDesktop(draft, false);
          updateLivePreviewOnly();
        });
        inp.addEventListener('change', () => pushUndo());
      });
      rootEl.querySelectorAll('[data-ts-hex]').forEach((inp) => {
        inp.addEventListener('change', () => {
          const k = inp.dataset.tsHex;
          const prevAlpha = (draft.colors[k] || '#FF000000').slice(1, 3);
          const norm = normalizeAarrggbb(inp.value, prevAlpha);
          if (!norm) { inp.value = draft.colors[k]; return; }
          mutateDraft((d) => {
            d.colors[k] = norm;
            if (k === 'background' && d.background.type === 'solid') d.background.color = norm;
          });
        });
      });
      rootEl.querySelectorAll('[data-ts-alpha]').forEach((inp) => {
        inp.addEventListener('input', () => {
          const k = inp.dataset.tsAlpha;
          const pct = Number(inp.value);
          draft.colors[k] = setAlphaPreserveRgb(draft.colors[k], pct / 100);
          isDirty = true;
          const card = inp.closest('.ts2-color-card');
          if (card) {
            const dot = card.querySelector('.ts2-swatch-dot');
            const hexIn = card.querySelector('.ts2-hex-input');
            const strong = card.querySelector('.ts2-alpha-row strong');
            if (dot) dot.style.background = toCssColor(draft.colors[k]);
            if (hexIn) hexIn.value = draft.colors[k];
            if (strong) strong.textContent = `${pct}%`;
          }
          if (liveOnApp) applyCustomThemeToDesktop(draft, false);
          updateLivePreviewOnly();
        });
      });

      // Background tab
      rootEl.querySelectorAll('[data-ts-bg-mode]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const mode = btn.dataset.tsBgMode;
          bgSubMode = mode;
          mutateDraft((d) => {
            const existingStops = (d.background && d.background.colors && d.background.colors.length >= 2)
              ? d.background.colors
              : [d.colors.background, d.colors.backgroundDeep];
            if (mode === 'solid') {
              d.background = { type: 'solid', color: d.colors.background };
            } else if (mode === 'gradient') {
              d.background = { type: 'gradient', colors: existingStops, direction: (d.background && d.background.direction) || 'vertical' };
            } else if (mode === 'pattern') {
              const curPat = d.background && d.background.pattern && !FRACTAL_IDS.has(d.background.pattern) ? d.background.pattern : 'contour';
              d.background = {
                type: 'pattern',
                colors: existingStops,
                direction: (d.background && d.background.direction) || 'diagonal',
                pattern: curPat,
                patternColor: (d.background && d.background.patternColor) || setAlphaPreserveRgb(d.colors.accent, 0.16),
                patternScale: (d.background && d.background.patternScale) || 1.0,
              };
            } else if (mode === 'fractal') {
              const curFrac = d.background && d.background.pattern && FRACTAL_IDS.has(d.background.pattern) ? d.background.pattern : 'julia';
              d.background = {
                type: 'pattern',
                colors: existingStops,
                direction: (d.background && d.background.direction) || 'diagonal',
                pattern: curFrac,
                patternColor: (d.background && d.background.patternColor) || setAlphaPreserveRgb(d.colors.accent, 0.22),
                patternScale: (d.background && d.background.patternScale) || 1.0,
              };
            } else if (mode === 'image') {
              d.background = {
                type: 'image',
                imageRef: (d.background && d.background.imageRef) || '',
                imageFill: (d.background && d.background.imageFill) || 'cover',
                imageDim: Number((d.background && d.background.imageDim) || 0.25),
                _dataUrl: (d.background && d.background._dataUrl) || '',
              };
            }
          });
        });
      });

      rootEl.querySelector('#ts2-bg-solid')?.addEventListener('input', (e) => {
        draft.background.color = setRgbPreserveAlpha('#FF000000', e.target.value);
        draft.colors.background = draft.background.color;
        const hexIn = rootEl.querySelector('#ts2-bg-solid-hex');
        if (hexIn) hexIn.value = draft.background.color;
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        updateLivePreviewOnly();
      });
      rootEl.querySelector('#ts2-bg-solid-hex')?.addEventListener('change', (e) => {
        const norm = normalizeAarrggbb(e.target.value, 'FF');
        if (!norm) return;
        mutateDraft((d) => { d.background.color = norm; d.colors.background = norm; });
      });
      rootEl.querySelector('#ts2-bg-sync-base')?.addEventListener('click', () => {
        mutateDraft((d) => { d.background.color = d.colors.background; });
      });

      rootEl.querySelectorAll('[data-ts-grad]').forEach((inp) => {
        inp.addEventListener('input', () => {
          const idx = Number(inp.dataset.tsGrad);
          if (!Array.isArray(draft.background.colors)) draft.background.colors = [draft.colors.background, draft.colors.backgroundDeep];
          draft.background.colors[idx] = setRgbPreserveAlpha('#FF000000', inp.value);
          const hexIn = rootEl.querySelector(`[data-ts-grad-hex="${idx}"]`);
          const dot = inp.closest('.ts2-color-card')?.querySelector('.ts2-swatch-dot');
          if (hexIn) hexIn.value = draft.background.colors[idx];
          if (dot) dot.style.background = toCssColor(draft.background.colors[idx]);
          if (liveOnApp) applyCustomThemeToDesktop(draft, false);
          updateLivePreviewOnly();
        });
        inp.addEventListener('change', () => paintThumbnailsAsync());
      });
      rootEl.querySelectorAll('[data-ts-grad-hex]').forEach((inp) => {
        inp.addEventListener('change', () => {
          const idx = Number(inp.dataset.tsGradHex);
          const norm = normalizeAarrggbb(inp.value, 'FF');
          if (!norm) return;
          mutateDraft((d) => {
            if (!Array.isArray(d.background.colors)) d.background.colors = [d.colors.background, d.colors.backgroundDeep];
            d.background.colors[idx] = norm;
          });
        });
      });
      rootEl.querySelectorAll('[data-ts-grad-dir]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.background.direction = btn.dataset.tsGradDir; }));
      });
      rootEl.querySelector('#ts2-grad-swap')?.addEventListener('click', () => {
        mutateDraft((d) => {
          if (Array.isArray(d.background.colors) && d.background.colors.length >= 2) {
            d.background.colors = d.background.colors.slice().reverse();
          }
        });
      });
      rootEl.querySelector('#ts2-grad-add-mid')?.addEventListener('click', () => {
        mutateDraft((d) => {
          const s = d.background.colors || [d.colors.background, d.colors.backgroundDeep];
          const a = parseHex(s[0]), b = parseHex(s[s.length - 1]);
          const mid = toAarrggbb({ a: 1, r: (a.r + b.r) / 2, g: (a.g + b.g) / 2, b: (a.b + b.b) / 2 });
          d.background.colors = [s[0], mid, s[s.length - 1]];
        });
      });
      rootEl.querySelector('#ts2-grad-rm-mid')?.addEventListener('click', () => {
        mutateDraft((d) => {
          if (Array.isArray(d.background.colors) && d.background.colors.length > 2) {
            d.background.colors = [d.background.colors[0], d.background.colors[d.background.colors.length - 1]];
          }
        });
      });

      rootEl.querySelectorAll('[data-ts-motif]').forEach((btn) => {
        btn.addEventListener('click', () => {
          mutateDraft((d) => { d.background.type = 'pattern'; d.background.pattern = btn.dataset.tsMotif; });
        });
      });
      rootEl.querySelector('#ts2-motif-color')?.addEventListener('input', (e) => {
        draft.background.patternColor = setRgbPreserveAlpha(draft.background.patternColor || '#26FFFFFF', e.target.value);
        const hexIn = rootEl.querySelector('#ts2-motif-hex');
        const dot = e.target.closest('.ts2-color-card')?.querySelector('.ts2-swatch-dot');
        if (hexIn) hexIn.value = draft.background.patternColor;
        if (dot) dot.style.background = toCssColor(draft.background.patternColor);
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        updateLivePreviewOnly();
      });
      rootEl.querySelector('#ts2-motif-color')?.addEventListener('change', () => paintThumbnailsAsync());
      rootEl.querySelector('#ts2-motif-hex')?.addEventListener('change', (e) => {
        const norm = normalizeAarrggbb(e.target.value, (draft.background.patternColor || '#26FFFFFF').slice(1, 3));
        if (!norm) return;
        mutateDraft((d) => { d.background.patternColor = norm; });
      });
      rootEl.querySelectorAll('[data-ts-motif-quick]').forEach((btn) => {
        btn.addEventListener('click', () => {
          mutateDraft((d) => {
            d.background.patternColor = setRgbPreserveAlpha(d.background.patternColor || '#2EFFFFFF', btn.dataset.tsMotifQuick);
          });
        });
      });
      rootEl.querySelector('#ts2-motif-alpha')?.addEventListener('input', (e) => {
        const pct = Number(e.target.value);
        draft.background.patternColor = setAlphaPreserveRgb(draft.background.patternColor || '#26FFFFFF', pct / 100);
        const val = rootEl.querySelector('#ts2-motif-alpha-val');
        const hexIn = rootEl.querySelector('#ts2-motif-hex');
        if (val) val.textContent = `${pct}%`;
        if (hexIn) hexIn.value = draft.background.patternColor;
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        updateLivePreviewOnly();
      });
      rootEl.querySelector('#ts2-motif-scale')?.addEventListener('input', (e) => {
        draft.background.patternScale = Number(e.target.value);
        const val = rootEl.querySelector('#ts2-motif-scale-val');
        if (val) val.textContent = `${draft.background.patternScale.toFixed(2)}×`;
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        updateLivePreviewOnly();
      });

      // Image upload & palette extraction
      rootEl.querySelector('#ts2-bg-img-file')?.addEventListener('change', (e) => {
        const file = e.target.files && e.target.files[0];
        if (!file) return;
        const reader = new FileReader();
        reader.onload = () => {
          mutateDraft((d) => {
            d.background = {
              type: 'image',
              imageRef: file.name,
              imageFill: (d.background && d.background.imageFill) || 'cover',
              imageDim: Number((d.background && d.background.imageDim) ?? 0.25),
              _dataUrl: String(reader.result || ''),
            };
          });
        };
        reader.readAsDataURL(file);
      });
      rootEl.querySelector('#ts2-extract-palette-btn')?.addEventListener('click', () => {
        const url = draft.background && draft.background._dataUrl;
        if (!url) return;
        extractPaletteFromImageDataUrl(url, (res) => {
          if (!res) { toast('Could not sample image colors.', true); return; }
          genAccent = toRgb6(res.accentHex);
          genMood = res.moodId;
          const pal = generateHarmoniousPalette(genAccent, genMood, 'balanced');
          mutateDraft((d) => {
            d.colors = pal.colors;
            d.flags.isLight = pal.isLight;
          });
          toast('Extracted WCAG-verified palette from image');
        });
      });
      rootEl.querySelector('#ts2-bg-img-clear')?.addEventListener('click', () => {
        mutateDraft((d) => { d.background = { type: 'solid', color: d.colors.background }; bgSubMode = 'solid'; });
      });
      rootEl.querySelectorAll('[data-ts-img-fill]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.background.imageFill = btn.dataset.tsImgFill; }));
      });
      rootEl.querySelector('#ts2-img-dim')?.addEventListener('input', (e) => {
        const pct = Number(e.target.value);
        draft.background.imageDim = pct / 100;
        const val = rootEl.querySelector('#ts2-img-dim-val');
        if (val) val.textContent = `${pct}%`;
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        updateLivePreviewOnly();
      });

      // Typography tab
      rootEl.querySelectorAll('[data-ts-font-pair]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const pair = FONT_PAIRINGS.find((p) => p.id === btn.dataset.tsFontPair);
          if (!pair) return;
          mutateDraft((d) => { d.typography.headingFont = pair.heading; d.typography.bodyFont = pair.body; });
        });
      });
      rootEl.querySelectorAll('[data-ts-hfont]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.typography.headingFont = btn.dataset.tsHfont; }));
      });
      rootEl.querySelectorAll('[data-ts-bfont]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.typography.bodyFont = btn.dataset.tsBfont; }));
      });
      rootEl.querySelectorAll('[data-ts-scale]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.typography.sizeScale = btn.dataset.tsScale; }));
      });
      rootEl.querySelectorAll('[data-ts-lh]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.typography.lineSpacing = btn.dataset.tsLh; }));
      });

      // Shape & FX tab
      rootEl.querySelectorAll('[data-ts-corner]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.shape.corner = btn.dataset.tsCorner; }));
      });
      rootEl.querySelectorAll('[data-ts-btnstyle]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.shape.buttonStyle = btn.dataset.tsBtnstyle; }));
      });
      rootEl.querySelectorAll('[data-ts-emblem]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.flags.emblem = btn.dataset.tsEmblem; }));
      });
      rootEl.querySelectorAll('[data-ts-light]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.flags.isLight = btn.dataset.tsLight === '1'; }));
      });
      rootEl.querySelector('#ts2-glass')?.addEventListener('input', (e) => {
        const pct = Number(e.target.value);
        draft.effects.glass = pct / 100;
        const val = rootEl.querySelector('#ts2-glass-val');
        if (val) val.textContent = `${pct}%`;
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        updateLivePreviewOnly();
      });
      rootEl.querySelectorAll('[data-ts-shadow]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.effects.shadow = btn.dataset.tsShadow; }));
      });
      rootEl.querySelectorAll('[data-ts-anim]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.effects.animation = btn.dataset.tsAnim; }));
      });
      rootEl.querySelectorAll('[data-ts-density]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.effects.density = btn.dataset.tsDensity; }));
      });

      // Phone drawer actions
      rootEl.querySelector('#ts2-close-phone')?.addEventListener('click', () => { phoneDrawerOpen = false; render(); });
      rootEl.querySelector('#ts2-phone-gw-url')?.addEventListener('change', (e) => {
        phoneGatewayOverride = String(e.target.value || '').trim();
        try { localStorage.setItem('modesty_phone_gateway_url', phoneGatewayOverride); } catch {}
      });
      rootEl.querySelector('#ts2-copy-link')?.addEventListener('click', async () => {
        if (!phoneSyncState.url) return;
        try {
          await navigator.clipboard.writeText(phoneSyncState.url);
          toast('Phone share link copied');
        } catch {
          toast('Clipboard copy blocked', true);
        }
      });
      rootEl.querySelector('#ts2-retry-sync')?.addEventListener('click', () => {
        const gwIn = rootEl.querySelector('#ts2-phone-gw-url');
        if (gwIn) {
          phoneGatewayOverride = gwIn.value.trim();
          try { localStorage.setItem('modesty_phone_gateway_url', phoneGatewayOverride); } catch {}
        }
        publishAndShowPhoneQr();
      });
      rootEl.querySelector('#ts2-download-json')?.addEventListener('click', () => {
        const { doc: safe } = validateAndRepairTheme(draft, autoFixContrast);
        const clean = exportCleanDocument(safe);
        const blob = new Blob([JSON.stringify(clean, null, 2)], { type: 'application/json' });
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url;
        a.download = `${slugify(clean.name)}.modesty-theme.json`;
        document.body.appendChild(a);
        a.click();
        a.remove();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
        toast(`Downloaded ${slugify(clean.name)}.modesty-theme.json`);
      });
      rootEl.querySelector('#ts2-copy-json')?.addEventListener('click', async () => {
        const { doc: safe } = validateAndRepairTheme(draft, autoFixContrast);
        const text = JSON.stringify(exportCleanDocument(safe), null, 2);
        try {
          await navigator.clipboard.writeText(text);
          toast('Theme JSON copied to clipboard');
        } catch {
          toast('Clipboard copy blocked', true);
        }
      });

      // Library actions
      rootEl.querySelector('#ts2-new-theme')?.addEventListener('click', () => {
        mutateDraft(() => {
          draft = clone(PHONE_PRESETS.dark);
          draft.id = `custom-${Date.now().toString(36)}`;
          draft.name = 'Untitled Theme';
          syncBgSubModeFromDraft();
        });
      });
      rootEl.querySelector('#ts2-reset-builtin')?.addEventListener('click', () => {
        activeId = '';
        liveOnApp = false;
        clearCustomThemeFromDesktop(false);
        toast('Restored built-in theme');
        render();
      });
      rootEl.querySelectorAll('[data-ts-lib-apply]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const found = library.find((t) => t.id === btn.dataset.tsLibApply);
          if (!found) return;
          draft = clone(found);
          syncBgSubModeFromDraft();
          activeId = found.id;
          liveOnApp = false;
          applyCustomThemeToDesktop(found, true);
          toast(`Applied “${found.name}”`);
          render();
        });
      });
      rootEl.querySelectorAll('[data-ts-lib-edit]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const found = library.find((t) => t.id === btn.dataset.tsLibEdit);
          if (!found) return;
          pushUndo();
          draft = clone(found);
          syncBgSubModeFromDraft();
          render();
        });
      });
      rootEl.querySelectorAll('[data-ts-lib-phone]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const found = library.find((t) => t.id === btn.dataset.tsLibPhone);
          if (found) publishAndShowPhoneQr(found);
        });
      });
      rootEl.querySelectorAll('[data-ts-lib-del]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const id = btn.dataset.tsLibDel;
          library = library.filter((t) => t.id !== id);
          saveLibrary(library);
          if (activeId === id) {
            activeId = '';
            clearCustomThemeFromDesktop(false);
          }
          gatewayFetch(`/api/themes/${encodeURIComponent(id)}`, { method: 'DELETE' }).catch(() => {});
          render();
        });
      });
    }

    // Keyboard shortcuts (Ctrl+Z / Ctrl+Shift+Z) while Appearance view is active
    document.addEventListener('keydown', (e) => {
      if (document.body.dataset.activeView !== 'appearance') return;
      if (e.target && (e.target.tagName === 'INPUT' || e.target.tagName === 'TEXTAREA')) return;
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'z') {
        e.preventDefault();
        if (e.shiftKey) performRedo(); else performUndo();
      }
    });

    // Clear custom override when user clicks any built-in desktop theme preset
    document.addEventListener('click', (e) => {
      if (e.target.closest('[data-pick-theme]')) {
        if (activeId || liveOnApp) {
          activeId = '';
          liveOnApp = false;
          clearCustomThemeFromDesktop(false);
          render();
        }
      }
    }, true);

    // Sync any gateway-persisted themes into My Themes on mount
    gatewayFetch('/api/themes').then((r) => (r.ok ? r.json() : null)).then((data) => {
      if (!data || !Array.isArray(data.themes) || !data.themes.length) return;
      let changed = false;
      for (const item of data.themes) {
        if (item.document && item.document.colors && !library.some((t) => t.id === item.id)) {
          library.push({ ...item.document, id: item.id });
          changed = true;
        }
      }
      if (changed) { saveLibrary(library); render(); }
    }).catch(() => {});

    // Keep live chat canvas crisp on resize
    window.addEventListener('resize', () => {
      if (liveDesktopCanvas && activeAppliedDoc) renderThemeBackground(liveDesktopCanvas, activeAppliedDoc);
    });

    render();
  }

  window.ThemeStudio = {
    mount: mountThemeStudio,
    applyCustomTheme: applyCustomThemeToDesktop,
    clearCustomTheme: clearCustomThemeFromDesktop,
    validateAndRepairTheme,
    renderThemeBackground,
    PHONE_PRESETS,
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', mountThemeStudio);
  } else {
    mountThemeStudio();
  }
})();
