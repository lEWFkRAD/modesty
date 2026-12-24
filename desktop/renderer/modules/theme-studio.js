// Theme Studio 3.0 — Direct-Manipulation Theme Workbench for Modesty Desktop & Phone.
// Built around tactile instruments + live WebGL 60fps fractals & full-retina patterns:
//  - Vibe: 2D Atmosphere XY Pad + 360° Accent Spectrum Ribbon + Vibrancy + Photo 4-Gem Extractor + 10 Phone Presets
//  - Backdrop: Hardware-accelerated 60fps WebGL Fractals (10) & Retina Patterns (17) + Solid/Gradient/Photo + Motion controls
//  - Craft: Bundled WOFF2 Font Specimens, Corner Geometry, Live-Accent Button Styles, Emblems, Glass, Shadow, Density
//  - Tokens: All 27 schema v1 tokens + alpha sliders + interactive WCAG 2.1 AA contrast inspector
//  - Hero Stage: Phone | Desktop | Both + Before/After Split-Curtain Compare + Canvas Only + Live Play/Pause + Tap-to-Paint + Live Mock Chat
//  - Send to Phone: gatewayFetch + 15m signed /api/themes/{id}/share mobile page + QR + Target Gateway override + Download/Copy JSON

(function () {
  'use strict';

  const STORAGE_LIBRARY_KEY = 'modesty_custom_themes_v1';
  const STORAGE_ACTIVE_KEY = 'modesty_active_custom_theme_id';

  const CLASSIC_MOTIFS = [
    { id: 'contour', label: 'Contour' },
    { id: 'waves', label: 'Waves' },
    { id: 'hex', label: 'Hex' },
    { id: 'circuit', label: 'Circuit' },
    { id: 'stars', label: 'Stars' },
    { id: 'sparkle', label: 'Sparkle' },
    { id: 'rings', label: 'Rings' },
    { id: 'spiral', label: 'Spiral' },
    { id: 'rays', label: 'Rays' },
    { id: 'diamonds', label: 'Diamonds' },
    { id: 'dots', label: 'Dots' },
    { id: 'blueprint', label: 'Blueprint' },
    { id: 'grid', label: 'Grid' },
    { id: 'stripes', label: 'Stripes' },
    { id: 'scanlines', label: 'Scanlines' },
    { id: 'petals', label: 'Petals' },
    { id: 'leaves', label: 'Leaves' },
  ];

  const FRACTAL_MOTIFS = [
    { id: 'julia', label: 'Julia Set', live: true },
    { id: 'mandelbrot', label: 'Mandelbrot', live: true },
    { id: 'burningShip', label: 'Burning Ship', live: true },
    { id: 'newton', label: 'Newton Basins', live: true },
    { id: 'tricorn', label: 'Tricorn', live: true },
    { id: 'koch', label: 'Koch Crystal', live: true },
    { id: 'apollonian', label: 'Apollonian', live: true },
    { id: 'fractalTree', label: 'Fractal Tree', live: true },
    { id: 'barnsley', label: 'Barnsley Fern', live: true },
    { id: 'sierpinski', label: 'Sierpinski', live: true },
  ];

  const FRACTAL_IDS = new Set(FRACTAL_MOTIFS.map((m) => m.id));

  // Burning Ship framing presets. Centers and heights match the engine shader.
  const BURNING_SHIP_PRESETS = {
    full: { label: 'Full Ship', center: [-0.85, -0.40], baseH: 1.9 },
    hull: { label: 'Hull', center: [-0.70, -0.30], baseH: 1.05 },
    flame: { label: 'Flame Tip', center: [0.08, 0.05], baseH: 0.60 },
  };

  const SHADER_MOTIFS = [
    { id: 'aurora', label: 'Aurora Silk', fallback: 'waves' },
    { id: 'caustics', label: 'Liquid Caustics', fallback: 'waves' },
    { id: 'metaballs', label: 'Orbital Mercury', fallback: 'rings' },
    { id: 'nebula', label: 'Starlight Nebula', fallback: 'stars' },
  ];
  // The phone apps have no shaders and only animate fractals. Draw phone previews
  // the way the phone will, so the preview never promises more than it can do.
  function docForPhone(doc) {
    const bg = doc.background;
    if (!bg || bg.type !== 'pattern' || (!bg.shader && FRACTAL_IDS.has(bg.pattern))) return doc;
    const { shader, ...rest } = bg;
    return { ...doc, background: rest, effects: FRACTAL_IDS.has(bg.pattern) ? doc.effects : { ...doc.effects, animation: 'off' } };
  }
  function docForCanvas(cv, doc) {
    return cv.closest('.ts2-device-frame.is-phone') ? docForPhone(doc) : doc;
  }
  function phoneSupportNote(mode, bg) {
    if (mode === 'fractal') return 'Animated on phone too.';
    if (mode === 'pattern') return 'Animated here, still on phone.';
    if (mode === 'shader') {
      const m = SHADER_MOTIFS.find((s) => s.id === (bg && bg.shader));
      const fb = m && CLASSIC_MOTIFS.find((c) => c.id === ((bg && bg.pattern) || m.fallback));
      return `Desktop only. The phone shows ${fb ? `a still ${fb.label} pattern` : 'a still pattern'} instead.`;
    }
    if (mode === 'image') return 'Photos stay on this computer and are not sent to the phone.';
    return 'Looks the same on phone.';
  }

  const SHADER_IDS = new Set(SHADER_MOTIFS.map((m) => m.id));
  const SCULPTABLE_FRACTALS = new Set(['julia', 'mandelbrot', 'burningShip', 'tricorn', 'newton']);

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
  const TOKEN_LABELS = {};
  for (const g of COLOR_GROUPS) {
    for (const [key, lbl] of g.tokens) {
      TOKEN_TO_GROUP[key] = g.id;
      TOKEN_LABELS[key] = lbl;
    }
  }

  // Exact 10 native built-in themes from modesty-ios/Modesty/BuiltinThemes/*.modesty-theme.json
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
    const r = Math.round(c.r * 255), g = Math.round(c.g * 255), b = Math.round(c.b * 255);
    if (c.a >= 0.996) return `rgb(${r}, ${g}, ${b})`;
    return `rgba(${r}, ${g}, ${b}, ${Number(c.a.toFixed(3))})`;
  }

  function setRgbPreserveAlpha(existingHex, newRgb6) {
    const prev = parseHex(existingHex), next = parseHex(newRgb6);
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
    return { a: 1, r: fg.r * a + bg.r * (1 - a), g: fg.g * a + bg.g * (1 - a), b: fg.b * a + bg.b * (1 - a) };
  }

  function srgbToLin(c) { return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4); }
  function relLum(c) { return 0.2126 * srgbToLin(c.r) + 0.7152 * srgbToLin(c.g) + 0.0722 * srgbToLin(c.b); }

  function contrastRatio(fgHex, bgHex) {
    const bg = parseHex(bgHex);
    const fg = composite(parseHex(fgHex), bg);
    const l1 = relLum(fg), l2 = relLum(bg);
    return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
  }

  function nudgeTowardContrast(fgHex, bgHex, target) {
    if (contrastRatio(fgHex, bgHex) >= target) return fgHex;
    const fg = parseHex(fgHex), bg = parseHex(bgHex);
    const goal = relLum(bg) < 0.179 ? { r: 1, g: 1, b: 1 } : { r: 0, g: 0, b: 0 };
    let lo = 0, hi = 1;
    for (let i = 0; i < 14; i++) {
      const mid = (lo + hi) / 2;
      const cand = toAarrggbb({ a: fg.a, r: fg.r + (goal.r - fg.r) * mid, g: fg.g + (goal.g - fg.g) * mid, b: fg.b + (goal.b - fg.b) * mid });
      if (contrastRatio(cand, bgHex) >= target) hi = mid; else lo = mid;
    }
    return toAarrggbb({ a: fg.a, r: fg.r + (goal.r - fg.r) * hi, g: fg.g + (goal.g - fg.g) * hi, b: fg.b + (goal.b - fg.b) * hi });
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
        if (fixed !== c[fgKey]) { c[fgKey] = fixed; nudged.push({ fgKey, label }); }
      }
    }
    const checks = evaluateContrast(out);
    const passCount = checks.filter((x) => x.pass).length;
    return { doc: out, nudged, checks, passCount, total: checks.length };
  }

  // ── 2D Atmosphere XY Pad Synthesizer + Photo 4-Gem Extractor ───────────────
  function synthesizeFromXY(x, y, hue, vibrancy, harmonyId) {
    const cx = Math.max(0, Math.min(1, Number(x)));
    const cy = Math.max(0, Math.min(1, Number(y)));
    const h = ((Number(hue) || 0) % 360 + 360) % 360;
    const vib = Math.max(0.25, Math.min(1, Number(vibrancy) || 0.78));

    let secH = (h + 185) % 360, tirH = (h + 165) % 360;
    if (harmonyId === 'analogous') { secH = (h + 32) % 360; tirH = (h - 32 + 360) % 360; }
    else if (harmonyId === 'complementary') { secH = (h + 180) % 360; tirH = (h + 195) % 360; }
    else if (harmonyId === 'triadic') { secH = (h + 120) % 360; tirH = (h + 240) % 360; }
    else if (harmonyId === 'monochrome') { secH = h; tirH = h; }

    const tempBias = (cx - 0.5) * 2;
    const baseHue = tempBias < 0 ? 216 + tempBias * 14 : 30 + (1 - tempBias) * 10;
    const baseSat = Math.abs(tempBias) * 0.24 + 0.03;
    const isLight = cy > 0.56;
    const isOled = cy < 0.09;

    let bg, bgDeep, surface, surfaceMuted, bubbleMine, bubbleMineText, textP, textS, textT;
    let accent, onAccent, secondary, tir, codeBg, codeFg, codeText, border, borderStrong, gradStops;

    if (!isLight) {
      const darkT = Math.min(1, cy / 0.56);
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
      const lightT = Math.min(1, (cy - 0.56) / 0.44);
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
      isLight, isOled, gradStops,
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
          bk.score += weight; bk.r += r * weight; bk.g += g * weight; bk.b += b * weight; bk.w += weight;
        }
      }
      const ranked = buckets
        .filter((b) => b.w > 0)
        .sort((a, b) => b.score - a.score)
        .slice(0, 4)
        .map((b) => toAarrggbb({ a: 1, r: b.r / b.w, g: b.g / b.w, b: b.b / b.w }));
      const avgLum = count ? lumSum / count : 0.25;
      const xyY = avgLum > 0.62 ? 0.78 : avgLum < 0.14 ? 0.05 : 0.26;
      cb({ accentHex: ranked[0] || '#FF409CFF', accents: ranked.length ? ranked : ['#FF409CFF'], xyY });
    };
    img.onerror = () => cb(null);
    img.src = dataUrl;
  }

  function renderBgFrame(canvas, doc, timeSec) {
    if (window.ThemeBgEngine && typeof window.ThemeBgEngine.renderFrame === 'function') {
      window.ThemeBgEngine.renderFrame(canvas, doc, timeSec || 0);
    }
  }

  // ── Apply Custom Theme Live to Desktop GUI (with Live 60fps Animated Backdrop)
  const CUSTOM_CSS_VARS = [
    '--bg', '--bg-deep', '--bg-elevated', '--bg-input', '--bg-hover', '--bg-active', '--bg-panel',
    '--text', '--text-muted', '--text-dim', '--border', '--border-strong',
    '--accent', '--accent-fg', '--accent-soft', '--accent-border', '--secondary', '--link',
    '--code-bg', '--code-fg', '--code-text', '--green', '--amber', '--red',
    '--font-display', '--font-sans', '--font-typewriter', '--radius', '--radius-sm', '--radius-lg',
    '--theme-line-height', '--theme-density-gap', '--theme-font-scale',
    '--theme-glass-blur', '--theme-surface-glass', '--theme-card-shadow', '--glass-tint',
    '--bg-sidebar', '--bg-card', '--user-bubble', '--user-bubble-text', '--tool-bg',
    '--accent-dim', '--accent-ink', '--stop', '--stop-fg', '--tir', '--backdrop-scrim',
    '--green-dim', '--red-dim', '--scroll-thumb',
    '--led-cyan', '--led-cyan-glow', '--led-coral', '--led-coral-glow',
  ];

  // Base themes declare their tokens on html[data-theme] AND body[data-theme], so
  // a value set only on <html> is shadowed by the body rule. Write inline on both.
  const themeVars = {
    setProperty(k, v) {
      document.documentElement.style.setProperty(k, v);
      document.body.style.setProperty(k, v);
    },
    removeProperty(k) {
      document.documentElement.style.removeProperty(k);
      document.body.style.removeProperty(k);
    },
  };

  // Panels that mirror the app's colours (Build Watch) listen for this.
  function announceThemeChange() {
    if (typeof studioEmit === 'function') studioEmit('theme:changed', document.body.dataset.theme);
  }

  // Saved themes first, then the bundled presets (ids 'builtin-*').
  function findThemeDoc(list, id) {
    if (!id) return null;
    return list.find((t) => t.id === id) || Object.values(PHONE_PRESETS).find((p) => p.id === id) || null;
  }

  // Exactly one theme is "active": the custom one when applied, else the built-in.
  function syncActiveThemeCards() {
    if (!document.body || typeof document.body.getAttribute !== 'function' || typeof document.querySelectorAll !== 'function') return;
    const customId = document.body.getAttribute('data-custom-theme') || '';
    const builtin = document.body.dataset.theme || '';
    const mark = (el, on) => {
      el.classList.toggle('active', on);
      el.setAttribute('aria-pressed', on ? 'true' : 'false');
    };
    document.querySelectorAll('[data-pick-theme]').forEach((el) => mark(el, !customId && el.dataset.pickTheme === builtin));
    document.querySelectorAll('[data-pick-custom]').forEach((el) => mark(el, Boolean(customId) && el.dataset.pickCustom === customId));
  }

  function fontStackFor(name) {
    const hit = FONT_CHOICES.find((f) => f.id === name);
    return hit ? hit.stack : "'Chakra Petch', 'Inter', sans-serif";
  }

  function cornerRadii(corner) {
    if (corner === 'sharp') return { sm: 2, md: 3, lg: 4 };
    if (corner === 'rounded') return { sm: 10, md: 14, lg: 18 };
    if (corner === 'pill') return { sm: 18, md: 24, lg: 28 };
    return { sm: 6, md: 10, lg: 14 };
  }

  let liveDesktopCanvas = null;
  let activeAppliedDoc = null;
  let desktopBgAnimator = null;

  function ensureDesktopBgCanvas() {
    const stage = document.getElementById('chat-stage') || document.getElementById('chat-pane');
    if (!stage) return null;
    if (liveDesktopCanvas && liveDesktopCanvas.isConnected) {
      if (liveDesktopCanvas.parentNode !== stage) {
        stage.insertBefore(liveDesktopCanvas, stage.firstChild);
      }
      return liveDesktopCanvas;
    }
    const c = document.createElement('canvas');
    c.id = 'custom-theme-bg-canvas';
    c.className = 'custom-theme-bg-canvas';
    c.setAttribute('aria-hidden', 'true');
    stage.insertBefore(c, stage.firstChild);
    liveDesktopCanvas = c;
    return c;
  }

  function stopDesktopBgAnimator() {
    if (desktopBgAnimator) { desktopBgAnimator.stop(); desktopBgAnimator = null; }
  }

  function clearCustomThemeFromDesktop(keepStorage) {
    activeAppliedDoc = null;
    stopDesktopBgAnimator();
    for (const v of CUSTOM_CSS_VARS) themeVars.removeProperty(v);
    // <html> still names the built-in look that was chosen before the custom theme went on.
    const builtIn = document.documentElement.dataset.theme;
    if (builtIn) document.body.dataset.theme = builtIn;
    document.body.removeAttribute('data-custom-theme');
    document.body.removeAttribute('data-own-bubble');
    document.body.removeAttribute('data-anim-level');
    document.body.removeAttribute('data-btn-style');
    document.body.removeAttribute('data-glass-active');
    document.body.removeAttribute('data-shadow-level');
    if (liveDesktopCanvas && liveDesktopCanvas.parentNode) {
      liveDesktopCanvas.parentNode.removeChild(liveDesktopCanvas);
      liveDesktopCanvas = null;
    }
    if (!keepStorage) {
      try { localStorage.removeItem(STORAGE_ACTIVE_KEY); } catch {}
    }
    announceThemeChange();
    syncActiveThemeCards();
  }

  function applyCustomThemeToDesktop(doc, persist) {
    if (!doc || !doc.colors) return;
    const { doc: safe } = validateAndRepairTheme(doc, true);
    activeAppliedDoc = safe;
    // A theme synced from the phone can leave colours out. The preset it is based on fills the gaps.
    const preset = PHONE_PRESETS[safe.baseTheme] || PHONE_PRESETS[safe.flags && safe.flags.isLight ? 'light' : 'dark'];
    const c = { ...preset.colors, ...safe.colors };
    const root = themeVars;

    document.body.dataset.theme = safe.flags && safe.flags.isLight ? 'daylight' : 'nocturne';
    document.body.setAttribute('data-custom-theme', safe.id || 'custom');
    document.body.setAttribute('data-anim-level', (safe.effects && safe.effects.animation) || 'full');
    document.body.setAttribute('data-own-bubble', relLum(parseHex(c.bubbleMine)) < 0.179 ? 'dark' : 'light');

    root.setProperty('--bg', toCssColor(c.background));
    root.setProperty('--glass-tint', `color-mix(in srgb, ${toCssColor(c.background)} calc(var(--glass-alpha, 0.78) * 100%), transparent)`);
    root.setProperty('--bg-deep', toCssColor(c.backgroundDeep));
    root.setProperty('--bg-sidebar', toCssColor(c.backgroundDeep));
    root.setProperty('--bg-elevated', toCssColor(c.surface));
    root.setProperty('--bg-panel', toCssColor(c.surface));
    root.setProperty('--bg-input', toCssColor(c.surfaceMuted));
    root.setProperty('--bg-hover', toCssColor(c.surfaceMuted));
    // Selected items keep the normal text colour, so they get a tint. The own-bubble colour can be as dark as the text.
    root.setProperty('--bg-active', `color-mix(in srgb, ${toCssColor(c.accent)} 14%, transparent)`);
    root.setProperty('--user-bubble', toCssColor(c.bubbleMine));
    root.setProperty('--user-bubble-text', toCssColor(c.bubbleMineText));
    root.setProperty('--text', toCssColor(c.textPrimary));
    // The theme check covers these two on the card surface. The app also puts them on the muted one (fields, tool cards).
    const readableOnMuted = (hex) => {
      const nudged = nudgeTowardContrast(hex, c.surfaceMuted, 4.5);
      return toCssColor(contrastRatio(nudged, c.surface) >= 4.5 ? nudged : hex);
    };
    root.setProperty('--text-muted', readableOnMuted(c.textSecondary));
    root.setProperty('--text-dim', readableOnMuted(c.textTertiary));
    root.setProperty('--border', toCssColor(c.border));
    root.setProperty('--border-strong', toCssColor(c.borderStrong));
    root.setProperty('--accent', toCssColor(c.accent));
    root.setProperty('--accent-fg', toCssColor(c.onAccent));
    root.setProperty('--accent-soft', `color-mix(in srgb, ${toCssColor(c.accent)} 14%, transparent)`);
    root.setProperty('--accent-border', `color-mix(in srgb, ${toCssColor(c.accent)} 42%, transparent)`);
    root.setProperty('--secondary', toCssColor(c.secondary));
    root.setProperty('--tir', toCssColor(c.tir));
    root.setProperty('--link', toCssColor(c.link));
    root.setProperty('--code-bg', toCssColor(c.codeBackground));
    root.setProperty('--code-fg', toCssColor(c.codeForeground));
    root.setProperty('--code-text', toCssColor(c.codeText));
    root.setProperty('--green', toCssColor(c.success));
    root.setProperty('--amber', toCssColor(c.warning));
    root.setProperty('--red', toCssColor(c.error));
    root.setProperty('--bg-card', toCssColor(c.surface));
    root.setProperty('--tool-bg', toCssColor(c.surfaceMuted));
    root.setProperty('--accent-dim', `color-mix(in srgb, ${toCssColor(c.accent)} 16%, transparent)`);
    root.setProperty('--accent-ink', toCssColor(c.onAccent));
    root.setProperty('--stop', toCssColor(c.stopFill));
    root.setProperty('--stop-fg', toCssColor(c.stopGlyph));
    root.setProperty('--backdrop-scrim', toCssColor(c.scrim));
    root.setProperty('--green-dim', `color-mix(in srgb, ${toCssColor(c.success)} 14%, transparent)`);
    root.setProperty('--red-dim', `color-mix(in srgb, ${toCssColor(c.error)} 18%, transparent)`);
    root.setProperty('--scroll-thumb', toCssColor(c.borderStrong));
    root.setProperty('--led-cyan', toCssColor(c.secondary));
    root.setProperty('--led-cyan-glow', `color-mix(in srgb, ${toCssColor(c.secondary)} 48%, transparent)`);
    root.setProperty('--led-coral', toCssColor(c.accent));
    root.setProperty('--led-coral-glow', `color-mix(in srgb, ${toCssColor(c.accent)} 52%, transparent)`);

    if (safe.typography) {
      root.setProperty('--font-display', fontStackFor(safe.typography.headingFont));
      root.setProperty('--font-sans', fontStackFor(safe.typography.bodyFont));
      root.setProperty('--font-typewriter', fontStackFor(safe.typography.bodyFont)); // chat replies
      const lh = safe.typography.lineSpacing === 'compact' ? '1.42' : safe.typography.lineSpacing === 'relaxed' ? '1.8' : '1.6';
      root.setProperty('--theme-line-height', lh);
      const fs = safe.typography.sizeScale === 's' ? '0.92' : safe.typography.sizeScale === 'l' ? '1.08' : safe.typography.sizeScale === 'xl' ? '1.16' : '1';
      root.setProperty('--theme-font-scale', fs);
    }
    if (safe.shape) {
      const r = cornerRadii(safe.shape.corner);
      root.setProperty('--radius-sm', `${r.sm}px`);
      root.setProperty('--radius', `${r.md}px`);
      root.setProperty('--radius-lg', `${r.lg}px`);
      document.body.setAttribute('data-btn-style', safe.shape.buttonStyle || 'filled');
    }
    if (safe.effects) {
      const gap = safe.effects.density === 'compact' ? '8px' : safe.effects.density === 'spacious' ? '18px' : '12px';
      root.setProperty('--theme-density-gap', gap);
      const glassAmt = Math.max(0, Math.min(1, Number(safe.effects.glass || 0)));
      if (glassAmt > 0.04) {
        const surfPct = Math.round((1 - glassAmt * 0.42) * 100);
        root.setProperty('--theme-glass-blur', `${Math.round(glassAmt * 14)}px`);
        root.setProperty('--theme-surface-glass', `color-mix(in srgb, ${toCssColor(c.surface)} ${surfPct}%, transparent)`);
        document.body.setAttribute('data-glass-active', '1');
      } else {
        root.removeProperty('--theme-glass-blur');
        root.removeProperty('--theme-surface-glass');
        document.body.removeAttribute('data-glass-active');
      }
      const shLvl = safe.effects.shadow || 'standard';
      document.body.setAttribute('data-shadow-level', shLvl);
      const shCss = shLvl === 'none'
        ? 'none'
        : shLvl === 'deep'
          ? '0 10px 28px rgba(0, 0, 0, 0.36)'
          : '0 2px 10px rgba(0, 0, 0, 0.16)';
      root.setProperty('--theme-card-shadow', shCss);
    }

    stopDesktopBgAnimator();
    const bg = safe.background || { type: 'solid' };
    if (bg.type !== 'solid') {
      const cv = ensureDesktopBgCanvas();
      if (cv) {
        requestAnimationFrame(() => renderBgFrame(cv, safe, 0));
        if (bg.type === 'pattern' && (!safe.effects || safe.effects.animation !== 'off') && window.ThemeBgEngine) {
          desktopBgAnimator = window.ThemeBgEngine.createAnimator(
            () => (liveDesktopCanvas && activeAppliedDoc ? [{ canvas: liveDesktopCanvas, doc: activeAppliedDoc }] : []),
            { onlyWhenView: 'chat' }
          );
          desktopBgAnimator.start();
        }
      }
    } else if (liveDesktopCanvas && liveDesktopCanvas.parentNode) {
      liveDesktopCanvas.parentNode.removeChild(liveDesktopCanvas);
      liveDesktopCanvas = null;
    }

    if (persist) {
      try { localStorage.setItem(STORAGE_ACTIVE_KEY, safe.id); } catch {}
    }
    announceThemeChange();
    syncActiveThemeCards();
  }

  // Clearing a custom theme leaves its light/dark base behind; go back to the
  // built-in the user last picked (html keeps it, applyTheme sets both).
  function restoreBuiltinTheme() {
    document.body.dataset.theme = document.documentElement.dataset.theme || 'rack';
    announceThemeChange();
    syncActiveThemeCards();
  }

  // applyTheme() in app.js restores the stored built-in on startup, which would
  // reset data-theme underneath an active custom theme. Put the custom one back.
  function reapplyActiveTheme() {
    if (activeAppliedDoc) applyCustomThemeToDesktop(activeAppliedDoc, false);
    else syncActiveThemeCards();
  }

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

  // ── Theme Studio 3.0 Direct-Manipulation Workbench ─────────────────────────
  function mountThemeStudio() {
    const rootEl = document.getElementById('theme-studio-root');
    if (!rootEl || rootEl.dataset.mounted === '3') return;
    rootEl.dataset.mounted = '3';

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
      patternColor: '#48E8B931',
      patternScale: 1.0,
    };

    if (activeId) {
      const found = findThemeDoc(library, activeId);
      if (found) {
        draft = clone(found);
        applyCustomThemeToDesktop(draft, false);
      }
    }

    let studioOpen = false;
    let previewMode = 'desktop'; // 'phone' | 'desktop' | 'both'
    let canvasOnly = false;
    let compareMode = false;
    let comparePct = 50;
    let baselineDoc = clone(PHONE_PRESETS.dark);
    let previewMotionPaused = false;
    let sculptMode = false;
    let canvasBeforeSculpt = false;
    let activeTab = 'vibe'; // 'vibe' | 'backdrop' | 'craft' | 'tokens'
    let bgSubMode = 'fractal'; // 'solid' | 'gradient' | 'pattern' | 'fractal' | 'shader' | 'image'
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
    let phoneSyncState = { status: 'idle', url: '', downloadUrl: '', qrSvg: '', isLoopback: false, pushedAt: '', error: '' };
    let omarchyStatus = '';
    let vibePromptText = '';
    let vibeGenerating = false;
    let circadian = { enabled: false, dayId: 'light', nightId: 'barbatos', hour: new Date().getHours() + new Date().getMinutes() / 60 };
    try {
      const savedCirc = JSON.parse(localStorage.getItem('modesty_circadian_v1') || 'null');
      if (savedCirc && typeof savedCirc === 'object') circadian = { ...circadian, ...savedCirc };
    } catch {}
    let xyX = 0.24;
    let xyY = 0.22;
    let xyHue = 45;
    let xyVib = 0.80;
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
      if (override && /^https?:\/\//i.test(override)) return fetch(`${override}${path}`, opts);
      if (typeof window.apiFetch === 'function') return window.apiFetch(path, opts);
      return fetch(path, opts);
    }

    function syncBgSubModeFromDraft() {
      const bg = draft.background || { type: 'solid' };
      if (bg.type === 'pattern') {
        if (bg.shader && SHADER_IDS.has(bg.shader)) bgSubMode = 'shader';
        else bgSubMode = FRACTAL_IDS.has(bg.pattern) ? 'fractal' : 'pattern';
      } else {
        bgSubMode = bg.type || 'solid';
      }
    }
    syncBgSubModeFromDraft();

    function resolveThemeById(id) {
      if (PHONE_PRESETS[id]) return clone(PHONE_PRESETS[id]);
      const libHit = library.find((t) => t.id === id);
      return libHit ? clone(libHit) : clone(PHONE_PRESETS.dark);
    }

    // Blends the day and night themes for an hour of the day. Never touches the
    // studio draft, so the minute timer cannot overwrite what is being edited.
    function applyCircadianHour(hourFloat) {
      if (!window.ThemeCartridge || liveOnApp) return;
      const w = window.ThemeCartridge.computeCircadianFactor(hourFloat, 7, 19);
      const morphed = window.ThemeCartridge.interpolateThemes(resolveThemeById(circadian.nightId), resolveThemeById(circadian.dayId), w);
      morphed.id = 'circadian-blend';
      morphed.name = 'Day and Night';
      applyCustomThemeToDesktop(morphed, false);
    }
    function applyCircadianNow() {
      const now = new Date();
      circadian.hour = now.getHours() + now.getMinutes() / 60;
      applyCircadianHour(circadian.hour);
    }

    // Live 60fps animator for the Hero Preview Stage canvases
    const previewAnimator = window.ThemeBgEngine
      ? window.ThemeBgEngine.createAnimator(
        () => {
          const items = [];
          const { doc: safe } = validateAndRepairTheme(draft, autoFixContrast);
          rootEl.querySelectorAll('canvas.ts2-preview-canvas').forEach((cv) => {
            if (cv.dataset.previewLayer === 'before') {
              const { doc: baseSafe } = validateAndRepairTheme(baselineDoc, true);
              items.push({ canvas: cv, doc: docForCanvas(cv, baseSafe) });
            } else {
              items.push({ canvas: cv, doc: docForCanvas(cv, safe) });
            }
          });
          return items;
        },
        {
          onlyWhenView: 'appearance',
          isPaused: () => previewMotionPaused,
        }
      )
      : null;
    if (previewAnimator) previewAnimator.start();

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

    function syncDirtyBadge() {
      const saveBtn = rootEl.querySelector('#ts2-save');
      if (saveBtn) saveBtn.textContent = isDirty ? 'Save •' : 'Save';
      const undoBtn = rootEl.querySelector('#ts2-undo');
      const redoBtn = rootEl.querySelector('#ts2-redo');
      if (undoBtn) undoBtn.disabled = !undoStack.length;
      if (redoBtn) redoBtn.disabled = !redoStack.length;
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

    function buildMockupInner(mode, safe, m) {
      const c = safe.colors;
      const glassAmt = (safe.effects && safe.effects.glass) || 0;
      const surfaceBg = glassAmt > 0.05
        ? `color-mix(in srgb, ${toCssColor(c.surface)} ${Math.round((1 - glassAmt * 0.48) * 100)}%, transparent)`
        : toCssColor(c.surface);
      const blurCss = glassAmt > 0.05 ? `blur(${Math.round(glassAmt * 14)}px)` : 'none';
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
        <div class="ts2-desk-top" data-ts-inspect="surface" style="background:${surfaceBg};border-bottom:1px solid ${toCssColor(c.border)};color:${toCssColor(c.textPrimary)};font-family:${m.hFont};backdrop-filter:${blurCss}">
          <div class="ts2-desk-pills">
            <span class="ts2-desk-pill" style="background:${toCssColor(c.surfaceMuted)};color:${toCssColor(c.textPrimary)}">${emb}<span>Chats</span></span>
            <span class="ts2-desk-pill" style="color:${toCssColor(c.textSecondary)}">Tools</span>
          </div>
          <span class="ts2-desk-badge" style="color:${toCssColor(c.accent)}">${escapeHtml(safe.name)}</span>
        </div>`;

      const phoneHeader = isPhone ? `
        <div class="ts2-mock-bar" data-ts-inspect="surface" title="Click to paint Card Surface" style="background:${surfaceBg};border:1px solid ${toCssColor(c.border)};border-radius:${Math.min(m.radii.md, 14)}px;box-shadow:${m.shadowCss};backdrop-filter:${blurCss}">
          <span class="ts2-mock-head-left" style="color:${toCssColor(c.textPrimary)};font-family:${m.hFont}">${emb}<span class="ts2-mock-title">${escapeHtml(safe.name)}</span></span>
          <span class="ts2-mock-dot" data-ts-inspect="tir" title="Click to paint Tool Accent" style="background:${toCssColor(c.tir)}"></span>
        </div>` : '';

      const extraMsgsHtml = mockMessages.map((msg) => (
        msg.role === 'user'
          ? `<div class="ts2-mock-msg is-mine" data-ts-inspect="bubbleMine" style="background:${toCssColor(c.bubbleMine)};color:${toCssColor(c.bubbleMineText)};border-radius:${m.radii.md}px;box-shadow:${m.shadowCss}">${escapeHtml(msg.text)}</div>`
          : `<div class="ts2-mock-msg is-theirs" data-ts-inspect="bubbleTheirs" style="background:${surfaceBg};color:${toCssColor(c.textPrimary)};border:1px solid ${toCssColor(c.border)};border-radius:${m.radii.md}px;box-shadow:${m.shadowCss};backdrop-filter:${blurCss}">${escapeHtml(msg.text)}</div>`
      )).join('');

      return `
        ${statusBar}
        ${phoneHeader}
        <div class="ts2-mock-msgs" ${hideChat} style="gap:${m.gapPx}px;font-family:${m.bFont};line-height:${m.lineH};font-size:${(11.2 * m.scaleMult).toFixed(1)}px">
          <div class="ts2-mock-msg is-mine" data-ts-inspect="bubbleMine" title="Click to paint Your Bubble" style="background:${toCssColor(c.bubbleMine)};color:${toCssColor(c.bubbleMineText)};border-radius:${m.radii.md}px;box-shadow:${m.shadowCss}">
            Show me how this theme looks live
          </div>
          <div class="ts2-mock-msg is-theirs" data-ts-inspect="bubbleTheirs" title="Click to paint Assistant Bubble" style="background:${surfaceBg};color:${toCssColor(c.textPrimary)};border:1px solid ${toCssColor(c.border)};border-radius:${m.radii.md}px;box-shadow:${m.shadowCss};backdrop-filter:${blurCss}">
            <div class="ts2-mock-h" data-ts-inspect="textPrimary" title="Click to paint Primary Text" style="font-family:${m.hFont};color:${toCssColor(c.textPrimary)}">Ready to sync</div>
            <div class="ts2-mock-p" style="color:${toCssColor(c.textSecondary)}">
              Retina GPU · <span style="color:${toCssColor(c.success)};font-weight:600">WCAG AA</span> · <span style="color:${toCssColor(c.link)};text-decoration:underline">preview</span>
            </div>
            <div class="ts2-mock-code" data-ts-inspect="codeBackground" title="Click to paint Code Block" style="background:${toCssColor(c.codeBackground)};color:${toCssColor(c.codeText)};border:1px solid ${toCssColor(c.border)};border-radius:${m.radii.sm}px">
              <span style="color:${toCssColor(c.codeForeground)}">theme</span>.sync(<span style="color:${toCssColor(c.warning)}">"phone"</span>)
            </div>
          </div>
          ${extraMsgsHtml}
        </div>
        <form class="ts2-mock-composer" ${hideChat} data-ts-mock-form="1" style="background:${surfaceBg};border:1px solid ${toCssColor(c.borderStrong)};border-radius:${m.radii.lg}px;box-shadow:${m.shadowCss};backdrop-filter:${blurCss}">
          <input type="text" class="ts2-mock-input" placeholder="Type to test theme…" style="color:${toCssColor(c.textPrimary)};font-family:${m.bFont}" aria-label="Test chat inside theme preview" />
          <span class="ts2-mock-btn" data-ts-inspect="stopFill" title="Click to paint Stop Button" style="border-radius:${m.radii.sm}px;${stopStyle}">■</span>
          <button type="submit" class="ts2-mock-btn" data-ts-inspect="accent" title="Send test message or Shift+click to paint Accent" style="border-radius:${m.radii.sm}px;${sendStyle}">↑</button>
        </form>
      `;
    }

    function renderQuickPaintBar() {
      const wrap = rootEl.querySelector('#ts2-quick-paint-wrap');
      if (!wrap) return;
      if (!quickPaintToken || !draft.colors[quickPaintToken]) {
        wrap.dataset.qpToken = '';
        wrap.innerHTML = '';
        return;
      }
      const k = quickPaintToken;
      const lbl = TOKEN_LABELS[k] || k;
      const hex = draft.colors[k];
      if (wrap.dataset.qpToken === k && wrap.querySelector('.ts2-qpaint-bar')) {
        const dot = wrap.querySelector('.ts2-swatch-dot');
        if (dot) dot.style.background = toCssColor(hex);
        const colorIn = wrap.querySelector('#ts2-qp-color');
        if (colorIn && document.activeElement !== colorIn) colorIn.value = toRgb6(hex);
        const hexIn = wrap.querySelector('#ts2-qp-hex');
        if (hexIn && document.activeElement !== hexIn) hexIn.value = hex;
        return;
      }
      wrap.dataset.qpToken = k;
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
              <button type="button" class="btn-ghost btn-xs" id="ts2-qp-jump">All colors →</button>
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

    // For edits that patch the DOM directly: the cached markup no longer matches.
    function updateLivePreviewOnly() {
      regionHtml.top = null;
      regionHtml.tab = null;
      paintPreview();
    }

    function paintPreview() {
      const { doc: safe, nudged, checks, passCount, total } = validateAndRepairTheme(draft, autoFixContrast);
      const mAfter = computeRenderMetrics(safe);
      const tNow = previewAnimator ? previewAnimator.currentTime() : 0;
      const isSculptable = Boolean(draft.background && draft.background.type === 'pattern' && !draft.background.shader && SCULPTABLE_FRACTALS.has(draft.background.pattern));
      const sculptingNow = Boolean(sculptMode && isSculptable && !compareMode);

      const stage = rootEl.querySelector('#ts2-preview-stage');
      if (stage) {
        const frames = previewMode === 'both' ? ['phone', 'desktop'] : [previewMode];
        const layoutKey = `${previewMode}|${compareMode ? 1 : 0}|${sculptingNow ? 1 : 0}|${canvasOnly ? 1 : 0}`;
        const activeMockIn = stage.querySelector('.ts2-mock-input');
        const savedMockVal = activeMockIn ? activeMockIn.value : '';
        const savedMockFocus = Boolean(activeMockIn && document.activeElement === activeMockIn);
        const savedSelStart = savedMockFocus ? activeMockIn.selectionStart : null;

        stage.className = `ts2-preview-stage is-${previewMode}`;
        stage.style.setProperty('--ts2-ambient', toCssColor(safe.colors.accent));
        stage.style.setProperty('--ts2-ambient-bg', toCssColor(safe.colors.background));

        const canPatchInPlace = stage.dataset.tsLayoutKey === layoutKey && stage.querySelector('canvas.ts2-preview-canvas');

        if (compareMode && previewMode !== 'both') {
          const { doc: baseSafe } = validateAndRepairTheme(baselineDoc, true);
          const mBefore = computeRenderMetrics(baseSafe);
          const fm = frames[0];
          if (canPatchInPlace) {
            const bIn = stage.querySelector('.ts2-compare-layer.is-before .ts2-device-inner');
            const aIn = stage.querySelector('.ts2-compare-layer.is-after .ts2-device-inner');
            if (bIn) bIn.innerHTML = buildMockupInner(fm, baseSafe, mBefore);
            if (aIn) aIn.innerHTML = buildMockupInner(fm, safe, mAfter);
            const bCv = stage.querySelector('canvas[data-preview-layer="before"]');
            const aCv = stage.querySelector('canvas[data-preview-layer="after"]');
            if (bCv) renderBgFrame(bCv, docForCanvas(bCv, baseSafe), tNow);
            if (aCv) renderBgFrame(aCv, docForCanvas(aCv, safe), tNow);
          } else {
            stage.dataset.tsLayoutKey = layoutKey;
            stage.innerHTML = `
              <div class="ts2-device-frame is-${fm} is-comparing">
                <div class="ts2-compare-layer is-before">
                  <canvas class="ts2-preview-canvas" data-preview-layer="before"></canvas>
                  <div class="ts2-device-inner">${buildMockupInner(fm, baseSafe, mBefore)}</div>
                </div>
                <div class="ts2-compare-layer is-after" id="ts2-compare-after" style="clip-path:inset(0 0 0 ${comparePct}%)">
                  <canvas class="ts2-preview-canvas" data-preview-layer="after"></canvas>
                  <div class="ts2-device-inner">${buildMockupInner(fm, safe, mAfter)}</div>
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
              if (bCv) renderBgFrame(bCv, docForCanvas(bCv, baseSafe), tNow);
              if (aCv) renderBgFrame(aCv, docForCanvas(aCv, safe), tNow);
            });
          }
        } else if (canPatchInPlace) {
          frames.forEach((fm) => {
            const frameEl = stage.querySelector(`.ts2-device-frame.is-${fm}`);
            if (!frameEl) return;
            const innerEl = frameEl.querySelector('.ts2-device-inner');
            if (innerEl) innerEl.innerHTML = buildMockupInner(fm, safe, mAfter);
            const cv = frameEl.querySelector('canvas.ts2-preview-canvas');
            if (cv) renderBgFrame(cv, docForCanvas(cv, safe), tNow);
          });
        } else {
          stage.dataset.tsLayoutKey = layoutKey;
          stage.innerHTML = frames.map((fm) => `
            <div class="ts2-device-frame is-${fm}${sculptingNow ? ' is-sculpting' : ''}" data-ts-inspect="background">
              <canvas class="ts2-preview-canvas" data-preview-role="${fm}"></canvas>
              <div class="ts2-device-inner">${buildMockupInner(fm, safe, mAfter)}</div>
              ${sculptingNow ? `<span class="ts2-sculpt-pill">✦ Drag to sculpt · Scroll to zoom</span>` : ''}
            </div>
          `).join('');
          requestAnimationFrame(() => {
            stage.querySelectorAll('canvas.ts2-preview-canvas').forEach((cv) => renderBgFrame(cv, docForCanvas(cv, safe), tNow));
          });
        }

        if (savedMockVal || savedMockFocus) {
          const restoredIn = stage.querySelector('.ts2-mock-input');
          if (restoredIn) {
            restoredIn.value = savedMockVal;
            if (savedMockFocus) {
              restoredIn.focus({ preventScroll: true });
              if (savedSelStart !== null) {
                try { restoredIn.setSelectionRange(savedSelStart, savedSelStart); } catch {}
              }
            }
          }
        }
      }

      syncDirtyBadge();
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

    // ── Tab 1: Vibe (XY Pad + 360° Spectrum + Photo Seeds + 10 Phone Presets)
    function padValueText() {
      return `Brightness ${Math.round(xyY * 100)}%, warmth ${Math.round(xyX * 100)}%`;
    }

    function renderVibeTab() {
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
        <div class="ts2-section ts2-vibe-prompt-card">
          <form class="ts2-vibe-prompt-row" id="ts2-vibe-form">
            <input type="text" class="ts2-vibe-input" id="ts2-vibe-input" value="${escapeHtml(vibePromptText)}" placeholder="Describe a vibe… e.g. rainy Tokyo ramen shop at 2am" aria-label="Describe a theme vibe" />
            <button type="submit" class="btn-primary btn-xs" id="ts2-vibe-go" ${vibeGenerating ? 'disabled' : ''}>${vibeGenerating ? 'Dreaming…' : '✦ Describe'}</button>
          </form>
          <div class="ts2-vibe-chips">
            ${['Tokyo Rain 2AM', 'Apollo NASA', 'Mossy Greenhouse', 'Liquid Lagoon', 'Espresso Study'].map((s) => `
              <button type="button" class="ts2-chip" data-ts-vibe-example="${s}">${s}</button>
            `).join('')}
          </div>
        </div>

        <div class="ts2-section ts2-vibe-pad-card">
          <div class="ts2-sec-head">
            <div>
              <span class="ts2-sec-title">Vibe pad</span>
              <span class="ts2-sec-sub" style="margin-left:6px;">Drag to shift every color at once</span>
            </div>
            <div class="ts2-vibe-acts">
              <button type="button" class="btn-ghost btn-xs" id="ts2-shuffle-btn">✦ Shuffle</button>
            </div>
          </div>

          <div class="ts2-xy-wrap">
            <div class="ts2-xy-pad" id="ts2-xy-pad" role="slider" aria-label="Vibe pad. Left and right change warmth, up and down change brightness." aria-valuemin="0" aria-valuemax="100" aria-valuenow="${Math.round(xyY * 100)}" aria-valuetext="${padValueText()}" tabindex="0">
              <span class="ts2-xy-corner tl">Crisp Cool</span>
              <span class="ts2-xy-corner tr">Warm Paper</span>
              <span class="ts2-xy-corner bl">OLED Cool</span>
              <span class="ts2-xy-corner br">Obsidian Warm</span>
              <div class="ts2-xy-puck" id="ts2-xy-puck" style="left:${puckLeft};top:${puckTop};--puck-accent:${curAccentRgb}"></div>
            </div>
            <div class="ts2-hue-stack">
              <div class="ts2-hue-ribbon" id="ts2-hue-ribbon" role="slider" tabindex="0" aria-label="Accent hue spectrum (arrow keys to adjust)" aria-valuemin="0" aria-valuemax="360" aria-valuenow="${xyHue}" title="Drag or use arrow keys to sweep Accent hue across 360°">
                <div class="ts2-hue-thumb" id="ts2-hue-thumb" style="left:${hueLeft};background:${curAccentRgb}"></div>
              </div>
              <div class="ts2-vib-row">
                <span>Vibrancy</span>
                <input type="range" id="ts2-vib-slider" min="25" max="100" value="${Math.round(xyVib * 100)}" />
              </div>
            </div>
          </div>
        </div>

        <div class="ts2-section">
          <div class="ts2-sec-head">
            <span class="ts2-sec-title">Start from a template</span>
            <span class="ts2-sec-sub">Replaces the colors you are editing. Undo brings them back.</span>
          </div>
          <div class="ts2-preset-strip">${presetsHtml}</div>
        </div>

        <details class="ts2-sub-disclosure" data-ts-details="more">
          <summary>More ways to pick colors <span>▾</span></summary>
          <div class="ts2-more-body">
            <div class="ts2-more-row">
              <span class="ts2-field-lbl">Harmony</span>
              <div class="ts2-pill-row">
                ${HARMONIES.map((hm) => `<button type="button" class="ts2-chip ${genHarmony === hm.id ? 'active' : ''}" data-ts-gen-harmony="${hm.id}">${hm.label}</button>`).join('')}
              </div>
            </div>
            <div class="ts2-more-row">
              <span class="ts2-field-lbl">Photo</span>
              <label class="btn-ghost btn-xs" style="cursor:pointer;" title="Extract a 4-color palette from any photo or screenshot">Colors from Photo<input type="file" id="ts2-photo-inspire" accept="image/*" hidden /></label>
            </div>
            ${photoRowHtml}
          </div>
        </details>

      `;
    }

    // ── Tab 2: Backdrop (Live WebGL Fractals + High-Craft Retina Patterns) ───
    function renderBackdropTab() {
      const bg = draft.background || { type: 'solid', color: draft.colors.background };
      const stops = (bg.colors && bg.colors.length >= 2) ? bg.colors : [draft.colors.background, draft.colors.backgroundDeep];
      const pHex = bg.patternColor || '#48E8B931';
      const pAlphaPct = Math.round(parseHex(pHex).a * 100);
      const pScale = Number(bg.patternScale || 1);
      const animLvl = (draft.effects && draft.effects.animation) || 'full';
      const glBadge = window.ThemeBgEngine && window.ThemeBgEngine.hasWebGL() ? 'GPU WebGL' : 'Retina HD';

      const modeSeg = `
        <div class="ts2-bg-header">
          <div class="ts2-bg-modes" role="group" aria-label="Background type">
            ${[
              ['solid', 'Solid'],
              ['gradient', 'Gradient'],
              ['pattern', 'Patterns (17)'],
              ['fractal', 'Fractals (10)'],
              ['shader', 'Shaders (4)'],
              ['image', 'Photo'],
            ].map(([id, lbl]) => `
              <button type="button" class="ts2-seg-btn ${bgSubMode === id ? 'active' : ''}" data-ts-bg-mode="${id}">${lbl}</button>
            `).join('')}
          </div>
          ${(bgSubMode === 'fractal' || bgSubMode === 'pattern' || bgSubMode === 'shader') ? `
            <div class="ts2-bg-badges">
              <button type="button" class="btn-ghost btn-xs" id="ts2-pulse-test" title="Simulate AI token streaming heartbeat on the backdrop">⚡ Pulse</button>
              <span class="ts2-engine-pill">${glBadge} · Live</span>
            </div>` : ''}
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
      } else if (bgSubMode === 'pattern' || bgSubMode === 'fractal' || bgSubMode === 'shader') {
        const list = bgSubMode === 'shader' ? SHADER_MOTIFS : bgSubMode === 'fractal' ? FRACTAL_MOTIFS : CLASSIC_MOTIFS;
        const activeIdVal = bgSubMode === 'shader' ? bg.shader : bg.pattern;
        const canSculpt = bgSubMode === 'fractal' && SCULPTABLE_FRACTALS.has(bg.pattern);
        const bshipPresets = bg.pattern === 'burningShip' ? `
            <span class="ts2-sec-sub">View:</span>
            ${Object.entries(BURNING_SHIP_PRESETS).map(([id, p]) => `
              <button type="button" class="ts2-chip ${(bg.fractalPreset || (bg.fractalCenter ? '' : 'full')) === id ? 'active' : ''}" data-ts-bship-preset="${id}">${p.label}</button>
            `).join('')}` : '';
        const sculptBar = canSculpt ? `
          <div class="ts2-sculpt-bar">
            <button type="button" class="ts2-chip ${sculptMode ? 'active' : ''}" id="ts2-sculpt-toggle">✦ ${sculptMode ? 'Sculpting On' : 'Sculpt on Preview'}</button>
            <span class="ts2-sec-sub">${bg.pattern === 'julia' ? 'Drag preview to morph Julia c(re,im) · Scroll to zoom' : 'Drag preview to pan · Scroll to deep-zoom'}</span>
            ${bshipPresets}
            ${(bg.fractalCenter || bg.juliaC) ? `<button type="button" class="btn-ghost btn-xs" id="ts2-sculpt-reset">Reset View</button>` : ''}
          </div>` : '';
        body = `
          <div class="ts2-motif-thumb-grid ${bgSubMode === 'fractal' || bgSubMode === 'shader' ? 'is-fractal' : ''}" id="ts2-motif-thumb-grid">
            ${list.map((m) => `
              <button type="button" class="ts2-motif-tile ${activeIdVal === m.id ? 'active' : ''}" ${bgSubMode === 'shader' ? `data-ts-shader="${m.id}"` : `data-ts-motif="${m.id}"`}>
                <canvas class="ts2-motif-canvas" ${bgSubMode === 'shader' ? `data-shader-thumb="${m.id}"` : `data-motif-thumb="${m.id}"`} width="240" height="144"></canvas>
                <span class="ts2-motif-lbl">${m.label}</span>
              </button>
            `).join('')}
          </div>
          ${sculptBar}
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
              <div class="ts2-motion-row">
                <span class="ts2-field-lbl">Motion</span>
                <div class="ts2-seg">
                  ${[['full', 'Live 60fps'], ['reduced', 'Calm'], ['off', 'Static']].map(([id, lbl]) => `
                    <button type="button" class="ts2-seg-btn ${animLvl === id ? 'active' : ''}" data-ts-anim="${id}">${lbl}</button>
                  `).join('')}
                </div>
              </div>
              <div class="ts2-slider-head" style="margin-top:6px;"><span>Intensity</span><strong id="ts2-motif-alpha-val">${pAlphaPct}%</strong></div>
              <input type="range" id="ts2-motif-alpha" min="6" max="80" value="${Math.max(6, Math.min(80, pAlphaPct))}" />
              <div class="ts2-slider-head" style="margin-top:4px;"><span>${bgSubMode === 'fractal' || bgSubMode === 'shader' ? 'Zoom' : 'Scale'}</span><strong id="ts2-motif-scale-val">${pScale.toFixed(2)}×</strong></div>
              <input type="range" id="ts2-motif-scale" min="0.5" max="${bgSubMode === 'fractal' ? '6.0' : '2.0'}" step="0.05" value="${Math.min(bgSubMode === 'fractal' ? 6.0 : 2.0, pScale)}" />
            </div>
          </div>
          <details class="ts2-sub-disclosure" data-ts-details="underlay">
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

      return `<div class="ts2-ctrl-stack">${modeSeg}<p class="ts2-phone-note">${escapeHtml(phoneSupportNote(bgSubMode, bg))}</p>${body}</div>`;
    }

    // ── Tab 3: Craft (Unified Typography + Shape + Surface Physics) ──────────
    function renderCraftTab() {
      const t = draft.typography;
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
            <div class="ts2-sec-head"><span class="ts2-sec-title">Typography &amp; Pairings</span></div>
            <div class="ts2-pill-row">
              ${FONT_PAIRINGS.map((p) => `
                <button type="button" class="ts2-chip ${t.headingFont === p.heading && t.bodyFont === p.body ? 'active' : ''}" data-ts-font-pair="${p.id}">
                  ${p.label} <span class="ts2-chip-dim">${p.heading === p.body ? p.heading.split(' ')[0] : `${p.heading.split(' ')[0]} + ${p.body.split(' ')[0]}`}</span>
                </button>
              `).join('')}
            </div>
            <div class="ts2-font-grid" style="margin-top:4px;">
              ${FONT_CHOICES.map((f) => `
                <button type="button" class="ts2-font-card ${t.bodyFont === f.id ? 'active' : ''}" data-ts-font-both="${f.id}" title="Click to set Heading & Body to ${f.label}">
                  <span class="ts2-font-aa" style="font-family:${f.stack}">Aa</span>
                  <span class="ts2-font-name">${f.label}</span>
                  <span class="ts2-font-sub">${f.sample}</span>
                </button>
              `).join('')}
            </div>
            <div class="ts2-field-row" style="margin-top:4px;">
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
          </div>

          <div class="ts2-section">
            <div class="ts2-sec-head"><span class="ts2-sec-title">Corner Geometry &amp; Buttons</span></div>
            <div class="ts2-visual-4">
              ${[['sharp', 'Sharp', '2px'], ['soft', 'Soft', '8px'], ['rounded', 'Rounded', '14px'], ['pill', 'Pill', '22px']].map(([id, lbl, rad]) => `
                <button type="button" class="ts2-vis-card ${sh.corner === id ? 'active' : ''}" data-ts-corner="${id}">
                  <span class="ts2-corner-glyph" style="border-radius:${rad}"></span>
                  <span>${lbl}</span>
                </button>
              `).join('')}
            </div>
            <div class="ts2-visual-4" style="margin-top:4px;">
              ${[['filled', 'Filled'], ['outlined', 'Outlined'], ['ghost', 'Ghost'], ['keycap', 'Keycap']].map(([id, lbl]) => `
                <button type="button" class="ts2-vis-card ${sh.buttonStyle === id ? 'active' : ''}" data-ts-btnstyle="${id}">
                  <span class="ts2-btn-sample" style="${btnStyleCss(id, acc, onAcc, bStr)}">Send</span>
                  <span>${lbl}</span>
                </button>
              `).join('')}
            </div>
          </div>

          <div class="ts2-slider-box">
            <div class="ts2-slider-head"><span>Frosted Glass Surfaces</span><strong id="ts2-glass-val">${glassPct}%</strong></div>
            <input type="range" id="ts2-glass" min="0" max="100" value="${glassPct}" />
          </div>

          <div class="ts2-field-row three">
            <div class="ts2-field">
              <span class="ts2-field-lbl">Emblem</span>
              <div class="ts2-seg">
                ${[['mouse', 'Mouse'], ['barbatos', 'Barbatos'], ['tekkadan', 'Tekkadan']].map(([id, lbl]) => `
                  <button type="button" class="ts2-seg-btn ${fl.emblem === id ? 'active' : ''}" data-ts-emblem="${id}">${lbl}</button>
                `).join('')}
              </div>
            </div>
            <div class="ts2-field">
              <span class="ts2-field-lbl">Shadow</span>
              <div class="ts2-seg">
                ${[['none', 'None'], ['standard', 'Std'], ['deep', 'Deep']].map(([id, lbl]) => `
                  <button type="button" class="ts2-seg-btn ${fx.shadow === id ? 'active' : ''}" data-ts-shadow="${id}">${lbl}</button>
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

    // ── Tab 4: Tokens (All 27 Fine-Tune Tokens + Alpha Sliders) ──────────────
    function renderTokensTab() {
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

      return `
        <div class="ts2-section">
          <div class="ts2-sec-head">
            <span class="ts2-sec-title">Every color in this theme</span>
            <div class="ts2-seg">
              <button type="button" class="ts2-seg-btn ${!draft.flags.isLight ? 'active' : ''}" data-ts-light="0">Dark Status</button>
              <button type="button" class="ts2-seg-btn ${draft.flags.isLight ? 'active' : ''}" data-ts-light="1">Light Status</button>
            </div>
          </div>
          <div class="ts2-color-groups">${groupsHtml}</div>
        </div>`;
    }

    // ── Gallery: built-ins (static markup) plus bundled extras and saved themes ─
    const GALLERY_PRESETS = ['barbatos', 'tekkadan'];
    const mainEl = document.getElementById('appearance-main');
    const studioPanel = document.getElementById('theme-studio-panel');
    const galleryEl = document.getElementById('theme-gallery-custom');
    let pendingDeleteId = '';

    function renderGallery() {
      if (!galleryEl) return;
      const card = (doc, saved) => {
        const c = doc.colors;
        const id = escapeHtml(doc.id);
        const name = escapeHtml(doc.name);
        const font = escapeHtml((doc.typography && doc.typography.bodyFont) || 'Chakra Petch');
        const vars = `background:${toCssColor(c.background)};--tp-panel:${toCssColor(c.surface)};--tp-text:${toCssColor(c.textPrimary)};--tp-accent:${toCssColor(c.accent)};--tp-display:${fontStackFor(doc.typography && doc.typography.headingFont).replace(/"/g, "'")};`;
        const confirming = pendingDeleteId === doc.id;
        return `
          <div class="theme-card-wrap">
            <button type="button" class="theme-card" data-pick-custom="${id}">
              <div class="theme-preview" style="${vars}" aria-hidden="true">
                <div class="tp-panel"><span class="tp-title">${name}</span><span class="tp-chip"></span></div>
              </div>
              <div class="theme-card-name">${name}</div>
              <div class="theme-card-fonts">${saved ? 'Saved theme' : font}</div>
            </button>
            ${saved ? `<div class="theme-card-acts">
              <button type="button" class="btn-ghost btn-xs" data-gal-edit="${id}" aria-label="Edit ${name}">Edit</button>
              <button type="button" class="btn-ghost btn-xs" data-gal-phone="${id}" aria-label="Send ${name} to phone">Phone</button>
              <button type="button" class="btn-ghost btn-xs ${confirming ? 'is-danger' : ''}" data-gal-del="${id}" aria-label="${confirming ? 'Confirm delete' : 'Delete'} ${name}">${confirming ? 'Confirm?' : 'Delete'}</button>
            </div>` : ''}
          </div>`;
      };
      galleryEl.innerHTML = GALLERY_PRESETS.map((k) => card(PHONE_PRESETS[k], false)).join('')
        + library.map((d) => card(d, true)).join('');
      document.getElementById('theme-resume')?.classList.toggle('hidden', !isDirty);
      const status = document.getElementById('theme-gallery-status');
      if (status) {
        status.textContent = circadian.enabled
          ? 'Following the time of day. Click a theme to use it all day instead.'
          : 'Click a theme to use it.';
      }
      syncDayNight();
      syncActiveThemeCards();
    }

    function stopCircadian() {
      if (!circadian.enabled) return;
      circadian.enabled = false;
      saveCircadian();
      syncCircadianTimer();
    }

    const dayNight = {
      enable: document.getElementById('daynight-enable'),
      fields: document.getElementById('daynight-fields'),
      day: document.getElementById('daynight-day'),
      night: document.getElementById('daynight-night'),
      scrub: document.getElementById('daynight-scrub'),
      time: document.getElementById('daynight-time'),
    };
    function saveCircadian() {
      try { localStorage.setItem('modesty_circadian_v1', JSON.stringify(circadian)); } catch {}
    }
    function syncDayNight() {
      if (!dayNight.enable) return;
      dayNight.enable.checked = circadian.enabled;
      dayNight.fields.classList.toggle('hidden', !circadian.enabled);
      const opts = [...Object.entries(PHONE_PRESETS).map(([k, p]) => [k, p.name]), ...library.map((d) => [d.id, d.name])];
      const fill = (sel, cur) => {
        sel.innerHTML = opts.map(([id, nm]) => `<option value="${escapeHtml(id)}">${escapeHtml(nm)}</option>`).join('');
        sel.value = cur;
      };
      fill(dayNight.day, circadian.dayId);
      fill(dayNight.night, circadian.nightId);
      if (document.activeElement !== dayNight.scrub) dayNight.scrub.value = String(circadian.hour);
      showDayNightTime(Number(dayNight.scrub.value));
    }
    function showDayNightTime(h) {
      const label = `${String(Math.floor(h)).padStart(2, '0')}:${String(Math.round((h % 1) * 60) % 60).padStart(2, '0')}`;
      dayNight.time.textContent = label;
      dayNight.scrub.setAttribute('aria-valuetext', label);
    }
    dayNight.enable?.addEventListener('change', () => {
      if (dayNight.enable.checked) {
        circadian.enabled = true;
        saveCircadian();
        applyCircadianNow();
        syncCircadianTimer();
      } else {
        stopCircadian();
        const doc = findThemeDoc(library, activeId);
        if (doc) applyCustomThemeToDesktop(doc, false);
        else { clearCustomThemeFromDesktop(true); restoreBuiltinTheme(); }
      }
      renderGallery();
    });
    for (const [key, field] of [['day', 'dayId'], ['night', 'nightId']]) {
      dayNight[key]?.addEventListener('change', () => {
        circadian[field] = dayNight[key].value;
        saveCircadian();
        if (circadian.enabled) applyCircadianNow();
      });
    }
    // Drag to preview another hour; letting go returns to the real time.
    dayNight.scrub?.addEventListener('input', () => {
      const h = Number(dayNight.scrub.value);
      showDayNightTime(h);
      applyCircadianHour(h);
    });
    dayNight.scrub?.addEventListener('change', () => {
      applyCircadianNow();
      dayNight.scrub.value = String(circadian.hour);
      showDayNightTime(circadian.hour);
    });

    function applyFromGallery(id) {
      const found = findThemeDoc(library, id);
      if (!found) return;
      stopCircadian();
      liveOnApp = false;
      activeId = found.id;
      applyCustomThemeToDesktop(found, true);
      renderGallery();
    }

    // Start "Customize" from what is on screen: an applied custom theme, or the
    // built-in's preset with the live colours read back over it.
    const BUILTIN_TO_PRESET = {
      rack: 'system', nocturne: 'dark', 'nocturne-paper': 'light', instrument: 'instrument', daylight: 'light',
      rose: 'rose', sage: 'sage', 'classic-light': 'classicLight', oled: 'native',
    };
    function cssToAarrggbb(value) {
      const v = String(value || '').trim();
      const short = /^#([0-9a-f])([0-9a-f])([0-9a-f])$/i.exec(v);
      if (short) return normalizeAarrggbb(short.slice(1).map((x) => x + x).join(''));
      if (/^#[0-9a-f]{6}$/i.test(v)) return normalizeAarrggbb(v);
      const m = /^rgba?\(\s*([\d.]+)[\s,]+([\d.]+)[\s,]+([\d.]+)(?:[\s,/]+([\d.]+))?\s*\)$/i.exec(v);
      return m ? toAarrggbb({ r: m[1] / 255, g: m[2] / 255, b: m[3] / 255, a: m[4] === undefined ? 1 : Number(m[4]) }) : null;
    }
    function docFromCurrentTheme() {
      if (activeAppliedDoc) {
        const doc = clone(activeAppliedDoc);
        if (String(doc.id).startsWith('builtin-') || doc.id === 'circadian-blend') {
          doc.id = `custom-${slugify(doc.name)}-${Date.now().toString(36).slice(-4)}`;
          doc.name = `${doc.name} Custom`;
        }
        return doc;
      }
      const builtin = document.body.dataset.theme || 'rack';
      const doc = clone(PHONE_PRESETS[BUILTIN_TO_PRESET[builtin]] || PHONE_PRESETS.dark);
      const css = getComputedStyle(document.body);
      const live = {
        background: '--bg', surface: '--bg-elevated', surfaceMuted: '--bg-input', textPrimary: '--text',
        accent: '--accent', onAccent: '--accent-fg', secondary: '--secondary', border: '--border', borderStrong: '--border-strong',
      };
      for (const [token, cssVar] of Object.entries(live)) {
        const hex = cssToAarrggbb(css.getPropertyValue(cssVar));
        if (hex) doc.colors[token] = hex;
      }
      doc.background = { type: 'solid', color: doc.colors.background };
      const label = document.querySelector(`.theme-card[data-pick-theme="${builtin}"] .theme-card-name`);
      doc.name = `${(label && label.textContent) || 'My Theme'} Custom`;
      doc.id = `custom-${slugify(doc.name)}-${Date.now().toString(36).slice(-4)}`;
      return doc;
    }

    function setStudioOpen(open) {
      studioOpen = open;
      document.getElementById('theme-leave-bar')?.classList.add('hidden');
      mainEl?.classList.toggle('hidden', open);
      studioPanel?.classList.toggle('hidden', !open);
      const scroller = studioPanel?.closest('.page-scroll');
      if (scroller) scroller.scrollTop = 0;
    }

    function openStudio(doc) {
      if (doc) {
        // Unsaved edits stay reachable through Undo.
        if (isDirty) undoStack.push(clone(draft));
        else undoStack = [];
        redoStack = [];
        draft = clone(doc);
        isDirty = false;
        quickPaintToken = null;
        phoneDrawerOpen = false;
        syncBgSubModeFromDraft();
        // Start the vibe pad where this theme already is, so the first nudge
        // does not jump a light theme to dark or change its accent.
        const acc = parseHex(draft.colors.accent);
        const bgc = parseHex(draft.colors.background);
        xyHue = Math.round(rgbToHsl(acc.r, acc.g, acc.b).h);
        xyX = bgc.r >= bgc.b ? 0.7 : 0.24;
        xyY = relLum(bgc) > 0.4 ? 0.80 : relLum(bgc) < 0.002 ? 0.04 : 0.24;
      }
      setStudioOpen(true);
      render();
      document.getElementById('theme-studio-back')?.focus({ preventScroll: true });
    }

    function endLivePreview() {
      if (!liveOnApp) return;
      liveOnApp = false;
      if (preLiveCustomDoc) applyCustomThemeToDesktop(preLiveCustomDoc, false);
      else { clearCustomThemeFromDesktop(true); if (preLiveTheme) document.body.dataset.theme = preLiveTheme; syncActiveThemeCards(); }
    }

    function closeStudio() {
      endLivePreview();
      setStudioOpen(false);
      rootEl.innerHTML = '';
      regionHtml = {};
      renderGallery();
      document.getElementById('theme-customize')?.focus({ preventScroll: true });
    }

    document.getElementById('theme-customize')?.addEventListener('click', () => openStudio(docFromCurrentTheme()));
    document.getElementById('theme-resume')?.addEventListener('click', () => openStudio(null));
    document.getElementById('theme-new')?.addEventListener('click', () => {
      const doc = clone(PHONE_PRESETS.dark);
      doc.id = `custom-${Date.now().toString(36)}`;
      doc.name = 'Untitled Theme';
      openStudio(doc);
    });
    const leaveBar = document.getElementById('theme-leave-bar');
    document.getElementById('theme-studio-back')?.addEventListener('click', () => {
      if (!isDirty) { closeStudio(); return; }
      leaveBar?.classList.remove('hidden');
      document.getElementById('theme-leave-save')?.focus();
    });
    document.getElementById('theme-leave-save')?.addEventListener('click', () => { saveDraftToLibrary(false); closeStudio(); });
    document.getElementById('theme-leave-keep')?.addEventListener('click', closeStudio);
    document.getElementById('theme-leave-discard')?.addEventListener('click', () => {
      isDirty = false;
      undoStack = [];
      redoStack = [];
      closeStudio();
    });
    leaveBar?.addEventListener('keydown', (e) => {
      if (e.key !== 'Escape') return;
      e.stopPropagation();
      leaveBar.classList.add('hidden');
      document.getElementById('theme-studio-back')?.focus();
    });
    galleryEl?.addEventListener('click', (e) => {
      const del = e.target.closest('[data-gal-del]');
      if (del) {
        const id = del.dataset.galDel;
        if (pendingDeleteId !== id) {
          pendingDeleteId = id;
          renderGallery();
          galleryEl.querySelector(`[data-gal-del="${CSS.escape(id)}"]`)?.focus();
          return;
        }
        pendingDeleteId = '';
        library = library.filter((d) => d.id !== id);
        saveLibrary(library);
        if (activeId === id) { activeId = ''; clearCustomThemeFromDesktop(false); restoreBuiltinTheme(); }
        gatewayFetch(`/api/themes/${encodeURIComponent(id)}`, { method: 'DELETE' }).catch(() => {});
        renderGallery();
        return;
      }
      pendingDeleteId = '';
      const pick = e.target.closest('[data-pick-custom]');
      if (pick) {
        applyFromGallery(pick.dataset.pickCustom);
        galleryEl.querySelector(`[data-pick-custom="${CSS.escape(pick.dataset.pickCustom)}"]`)?.focus({ preventScroll: true });
        return;
      }
      const edit = e.target.closest('[data-gal-edit]');
      if (edit) { openStudio(findThemeDoc(library, edit.dataset.galEdit)); return; }
      const phone = e.target.closest('[data-gal-phone]');
      if (phone) {
        const doc = findThemeDoc(library, phone.dataset.galPhone);
        if (doc) { openStudio(doc); publishAndShowPhoneQr(doc); }
      }
    });

    function gatewayHost(url) {
      try { return new URL(url).hostname; } catch { return 'this gateway'; }
    }

    function renderPhoneDrawer() {
      if (!phoneDrawerOpen) return '';
      const clean = exportCleanDocument(draft);
      const phoneNote = clean.background && clean.background.type !== 'solid' && clean.background.type !== 'gradient' ? phoneSupportNote(bgSubMode, clean.background) : '';
      const filename = `${slugify(clean.name)}.modesty-theme.json`;
      const sizeKb = (JSON.stringify(clean).length / 1024).toFixed(1);
      let qrHtml = '';
      if (phoneSyncState.status === 'loading') {
        qrHtml = `<div class="muted" style="font-size:12px;">Publishing to gateway…</div>`;
      } else if (phoneSyncState.status === 'ready' && phoneSyncState.qrSvg) {
        qrHtml = `<div class="ts2-qr-svg">${phoneSyncState.qrSvg}</div>`;
      } else {
        qrHtml = `<div class="muted" style="font-size:11.5px;line-height:1.45;">${escapeHtml(phoneSyncState.error || 'Gateway unavailable — direct PNG Cartridge, JSON, and Omarchy exports still work offline.')}</div>`;
      }

      const reachPill = phoneSyncState.status === 'ready'
        ? (phoneSyncState.isLoopback
          ? `<span class="ts2-reach-pill is-warn">⚠ Localhost only — configure Tailscale/remote gateway below for phone scan</span>`
          : `<span class="ts2-reach-pill is-ok">✓ Phone link ready · expires in 15 minutes</span>`)
        : '';

      const showGatewayDetails = Boolean(phoneGatewayOverride || phoneSyncState.isLoopback || phoneSyncState.status === 'error');

      return `
        <div class="ts2-phone-drawer" id="ts2-phone-drawer">
          <div class="ts2-phone-drawer-head">
            <div>
              <h4>Send &amp; Export “${escapeHtml(clean.name)}”</h4>
              <div class="card-sub">Portable <code>${escapeHtml(filename)}</code> · schema v1 · ${sizeKb} KB · iOS, Android, Omarchy &amp; PNG Cartridge</div>
            </div>
            <button type="button" class="btn-ghost btn-xs" id="ts2-close-phone">Close</button>
          </div>
          <div class="ts2-phone-drawer-body">
            <div class="ts2-phone-qr-box">${qrHtml}</div>
            <div class="ts2-phone-actions">
              <div class="ts2-push-row">
                ${reachPill}
                ${phoneSyncState.pushedAt ? `<span class="ts2-reach-pill is-ok">Queued on ${escapeHtml(gatewayHost(phoneSyncState.url))}</span>` : ''}
              </div>
              <p class="card-sub" style="margin:0;">
                ${phoneSyncState.status === 'ready'
                  ? (phoneSyncState.pushedAt
                    ? `Your phone must be connected to this gateway to get it. Open Modesty on the phone, or tap Pull Pushed Theme from Desktop in its theme list. The QR code works on any gateway.`
                    : `Scan the code with your phone's camera, then tap Open in Modesty App. This works whichever gateway the phone is using.`)
                  : `Transfer <code>${escapeHtml(filename)}</code>, export a collectible PNG Cartridge (drag-and-drop importable), or export directly to Omarchy Linux.`}
              </p>
              ${phoneNote ? `<p class="ts2-phone-note">${escapeHtml(phoneNote)}</p>` : ''}
              ${phoneSyncState.url ? `
                <div class="ts2-url-row">
                  <code class="ts2-sync-url">${escapeHtml(phoneSyncState.url)}</code>
                  <button type="button" class="btn-ghost btn-xs" id="ts2-copy-link">Copy Link</button>
                </div>` : ''}
              <div class="btn-row" style="flex-wrap:wrap;">
                <button type="button" class="btn-ghost btn-xs" id="ts2-push-phone">Queue on This Gateway</button>
                <button type="button" class="btn-ghost btn-xs" id="ts2-export-cartridge">✦ Export PNG Cartridge</button>
                <button type="button" class="btn-ghost btn-xs" id="ts2-export-omarchy">Export to Omarchy</button>
                <button type="button" class="btn-ghost btn-xs" id="ts2-download-json">Download JSON</button>
                <button type="button" class="btn-ghost btn-xs" id="ts2-copy-json">Copy JSON</button>
              </div>
              <details class="ts2-sub-disclosure" data-ts-details="gateway" ${showGatewayDetails ? 'open' : ''}>
                <summary>Custom / Remote Gateway URL <span>${phoneGatewayOverride ? 'Custom ▾' : 'Optional ▾'}</span></summary>
                <div class="ts2-gw-override" style="margin-top:6px;">
                  <input type="text" class="ts2-gw-input" id="ts2-phone-gw-url" value="${escapeHtml(phoneGatewayOverride)}" placeholder="Leave blank for this laptop's Tailnet gateway" />
                </div>
              </details>
              ${omarchyStatus ? `<code class="ts2-sync-url">${escapeHtml(omarchyStatus)}</code>` : ''}
            </div>
          </div>
        </div>`;
    }

    function paintThumbnailsAsync() {
      const token = ++thumbRenderToken;
      const motifCanvases = Array.from(rootEl.querySelectorAll('canvas[data-motif-thumb], canvas[data-shader-thumb]'));
      let idx = 0;
      function paintBatch() {
        if (token !== thumbRenderToken) return;
        const start = performance.now();
        while (idx < motifCanvases.length) {
          const cv = motifCanvases[idx++];
          const shaderKind = cv.dataset.shaderThumb;
          const motifKind = cv.dataset.motifThumb;
          const previewDoc = {
            colors: draft.colors,
            background: {
              type: 'pattern',
              colors: (draft.background && draft.background.colors && draft.background.colors.length >= 2)
                ? draft.background.colors
                : [draft.colors.background, draft.colors.backgroundDeep],
              direction: (draft.background && draft.background.direction) || 'diagonal',
              pattern: motifKind || 'waves',
              shader: shaderKind || undefined,
              patternColor: (draft.background && draft.background.patternColor) || setAlphaPreserveRgb(draft.colors.accent, 0.34),
              patternScale: (draft.background && draft.background.patternScale) || 1.0,
            },
          };
          renderBgFrame(cv, previewDoc, 1.4);
          if (performance.now() - start > 14 && idx < motifCanvases.length) {
            requestAnimationFrame(paintBatch);
            return;
          }
        }
      }
      if (motifCanvases.length) requestAnimationFrame(paintBatch);
    }

    // render() replaces the studio DOM; carry keyboard focus and caret across it.
    function focusKeyOf(el) {
      if (!el || el === rootEl || !rootEl.contains(el)) return '';
      if (el.id) return `#${CSS.escape(el.id)}`;
      const attr = Array.from(el.attributes).find((a) => a.name.startsWith('data-ts-'));
      return attr ? `[${attr.name}="${CSS.escape(attr.value)}"]` : '';
    }

    function render() {
      const focused = document.activeElement;
      const focusKey = focusKeyOf(focused);
      let caret = null;
      try { if (focusKey && typeof focused.selectionStart === 'number') caret = [focused.selectionStart, focused.selectionEnd]; } catch {}
      renderDom();
      if (!focusKey || focused.isConnected) return;
      const next = rootEl.querySelector(focusKey);
      if (!next) return;
      next.focus({ preventScroll: true });
      try { if (caret) next.setSelectionRange(caret[0], caret[1]); } catch {}
    }

    // The studio is a fixed skeleton of regions. A region is repainted only when
    // its markup changes, so clicks leave the preview canvases, scroll position
    // and open sections alone.
    let regionHtml = {};
    const STUDIO_TABS = [['vibe', 'Colors'], ['backdrop', 'Background'], ['craft', 'Type & Shape'], ['tokens', 'All Colors']];

    function paintRegion(name, html) {
      if (regionHtml[name] === html) return null;
      const el = rootEl.querySelector(`[data-ts-region="${name}"]`);
      if (!el) return null;
      const open = new Set(Array.from(el.querySelectorAll('details[data-ts-details][open]')).map((d) => d.dataset.tsDetails));
      regionHtml[name] = html;
      el.innerHTML = html;
      el.querySelectorAll('details[data-ts-details]').forEach((d) => { if (open.has(d.dataset.tsDetails)) d.open = true; });
      el.querySelectorAll('.ts2-seg-btn, [data-ts-gen-harmony], [data-ts-preset], [data-ts-motif], [data-ts-shader], [data-ts-bship-preset], .ts2-preview-toggles .ts2-chip, #ts2-live-toggle, #ts2-sculpt-toggle')
        .forEach((b) => b.setAttribute('aria-pressed', b.classList.contains('active') ? 'true' : 'false'));
      return el;
    }

    function renderDom() {
      renderGallery();
      if (!studioOpen) return;
      const tabContent = activeTab === 'vibe' ? renderVibeTab()
        : activeTab === 'backdrop' ? renderBackdropTab()
        : activeTab === 'craft' ? renderCraftTab()
        : renderTokensTab();
      const isAnimatedBg = draft.background && draft.background.type === 'pattern';

      const firstPaint = !rootEl.querySelector('#ts2-drop-zone');
      if (firstPaint) {
        regionHtml = {};
        rootEl.innerHTML = `
          <div class="ts2-shell" id="ts2-drop-zone">
            <div class="ts2-top-bar" data-ts-region="top"></div>
            <div data-ts-region="drawer"></div>
            <div class="ts2-workspace" id="ts2-workspace">
              <div class="ts2-preview-col">
                <div class="ts2-preview-head" data-ts-region="previewHead"></div>
                <div class="ts2-preview-stage" id="ts2-preview-stage"></div>
                <div class="ts2-preview-hint" data-ts-region="hint"></div>
                <div id="ts2-quick-paint-wrap"></div>
                <div id="ts2-wcag-wrap"></div>
              </div>
              <div class="ts2-controls-col">
                <div class="ts2-tabs" role="tablist" aria-label="Theme settings" data-ts-region="tabs"></div>
                <div class="ts2-tab-body" id="ts2-tab-panel" role="tabpanel" data-ts-region="tab"></div>
              </div>
            </div>
          </div>`;
      }
      rootEl.querySelector('#ts2-workspace').classList.toggle('is-wide-preview', previewMode === 'both');
      rootEl.querySelector('#ts2-tab-panel').setAttribute('aria-labelledby', `ts2-tab-${activeTab}`);

      const painted = [
        paintRegion('top', `
            <div class="ts2-top-left">
              <input type="text" class="ts2-name-input" id="ts2-name" value="${escapeHtml(draft.name)}" placeholder="Theme name…" aria-label="Theme name" />
              <div class="ts2-undo-grp">
                <button type="button" class="btn-ghost btn-xs" id="ts2-undo" title="Undo (Ctrl+Z)">↶</button>
                <button type="button" class="btn-ghost btn-xs" id="ts2-redo" title="Redo (Ctrl+Shift+Z)">↷</button>
              </div>
              <button type="button" class="ts2-live-pill ${liveOnApp ? 'active' : ''}" id="ts2-live-toggle" title="Preview your edits live across the Modesty Desktop window">
                <span class="ts2-live-dot"></span><span>Live on App</span>
              </button>
            </div>
            <div class="ts2-top-actions">
              <label class="btn-ghost btn-xs" style="cursor:pointer;" title="Import .modesty-theme.json, PNG Theme Cartridge, or photo for palette extraction (or drag-and-drop anywhere)">Import<input type="file" id="ts2-import-file" accept=".json,.modesty-theme.json,.png,.jpg,.jpeg,.webp,image/png,image/jpeg,image/webp" hidden /></label>
              <button type="button" class="btn-ghost btn-xs" id="ts2-send-phone">Send to Phone</button>
              <button type="button" class="btn-ghost btn-xs" id="ts2-save">Save</button>
              ${library.some((d) => d.id === draft.id) ? '<button type="button" class="btn-ghost btn-xs" id="ts2-save-copy">Save as Copy</button>' : ''}
              <button type="button" class="btn-primary btn-xs" id="ts2-apply">Apply Theme</button>
            </div>
        `),
        paintRegion('drawer', renderPhoneDrawer()),
        paintRegion('previewHead', `
                <div class="ts2-seg" role="group" aria-label="Preview device">
                  <button type="button" class="ts2-seg-btn ${previewMode === 'phone' ? 'active' : ''}" data-ts-preview="phone">Phone</button>
                  <button type="button" class="ts2-seg-btn ${previewMode === 'desktop' ? 'active' : ''}" data-ts-preview="desktop">Desktop</button>
                  <button type="button" class="ts2-seg-btn ${previewMode === 'both' ? 'active' : ''}" data-ts-preview="both">Both</button>
                </div>
                <div class="ts2-preview-toggles">
                  <button type="button" class="ts2-chip ${compareMode ? 'active' : ''}" id="ts2-compare-toggle" title="Drag curtain left/right to compare Before vs After">Compare</button>
                  <button type="button" class="ts2-chip ${canvasOnly ? 'active' : ''}" id="ts2-canvas-only" title="Hide sample chat to inspect background">${canvasOnly ? 'Chat' : 'Canvas'}</button>
                  ${isAnimatedBg ? `<button type="button" class="ts2-chip ${!previewMotionPaused ? 'active' : ''}" id="ts2-motion-play" title="Toggle live 60fps backdrop animation">${previewMotionPaused ? '○ Paused' : '● Live'}</button>` : ''}
                </div>
        `),
        paintRegion('hint', `${compareMode ? 'Drag the ↔ handle across the screen to compare Before vs After' : sculptMode ? 'Drag preview to sculpt fractal · Scroll wheel to zoom · Click Sculpting On to exit' : 'Tap any element to paint it · Type in the phone composer to test live chat'}`),
        paintRegion('tabs', STUDIO_TABS.map(([id, lbl]) => `
          <button type="button" class="ts2-tab ${activeTab === id ? 'active' : ''}" id="ts2-tab-${id}" role="tab" aria-controls="ts2-tab-panel" aria-selected="${activeTab === id}" tabindex="${activeTab === id ? 0 : -1}" data-ts-tab="${id}">${escapeHtml(lbl)}</button>
        `).join('')),
      ];
      const tabPainted = paintRegion('tab', tabContent);
      painted.push(tabPainted);

      paintPreview();
      if (tabPainted) paintThumbnailsAsync();
      // Listeners go only on markup painted just now; the rest already has them.
      const scopes = firstPaint ? [rootEl] : painted.filter(Boolean);
      bindEvents({
        querySelector: (s) => { for (const el of scopes) { const hit = el.querySelector(s); if (hit) return hit; } return null; },
        querySelectorAll: (s) => scopes.flatMap((el) => Array.from(el.querySelectorAll(s))),
      });
    }

    function saveDraftAsCopy() {
      draft.id = `custom-${slugify(draft.name)}-${Date.now().toString(36).slice(-4)}`;
      draft.name = `${draft.name} copy`;
      saveDraftToLibrary(false);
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
      if (applyNow) stopCircadian();
      if (applyNow || activeId === safe.id) {
        activeId = safe.id;
        liveOnApp = false;
        applyCustomThemeToDesktop(safe, true);
        toast(`Applied “${safe.name}”`);
      } else {
        toast(`Saved “${safe.name}”`);
      }
      render();
    }

    async function publishAndShowPhoneQr(docToSend, isPushToPhone) {
      if (docToSend) { draft = clone(docToSend); syncBgSubModeFromDraft(); }
      phoneDrawerOpen = true;
      omarchyStatus = '';
      phoneSyncState = { status: 'loading', url: '', downloadUrl: '', qrSvg: '', isLoopback: false, pushedAt: '', error: '' };
      render();
      const { doc: safe } = validateAndRepairTheme(draft, autoFixContrast);
      const payload = exportCleanDocument(safe);
      const endpoint = isPushToPhone ? '/api/themes/push' : '/api/themes';
      try {
        const res = await gatewayFetch(endpoint, {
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
          pushedAt: data.pushed_at || '',
          error: qrSvg ? '' : 'Gateway did not return QR SVG.',
        };
        if (isPushToPhone) toast(`Queued “${safe.name}” on ${gatewayHost(shareUrl)}`);
      } catch (err) {
        phoneSyncState = {
          status: 'error',
          url: '',
          downloadUrl: '',
          qrSvg: '',
          isLoopback: false,
          pushedAt: '',
          error: `Could not reach ${endpoint} on gateway (${err && err.message ? err.message : 'offline'}) — check that modesty.service is running or enter a custom gateway URL below. PNG Cartridge, JSON, and Omarchy exports still work offline.`,
        };
      }
      render();
      requestAnimationFrame(() => {
        rootEl.querySelector('#ts2-phone-drawer')?.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
      });
    }

    async function handleUniversalFileImport(file) {
      if (!file) return;
      if (/\.png$/i.test(file.name) || file.type === 'image/png') {
        const buf = await file.arrayBuffer();
        const embedded = window.ThemeCartridge ? window.ThemeCartridge.decodeCartridgePng(buf) : null;
        if (embedded) {
          importThemeJsonText(JSON.stringify(embedded));
          toast(`Loaded PNG Theme Cartridge: “${embedded.name || file.name}”`);
          return;
        }
      }
      if (/^image\//i.test(file.type) || /\.(png|jpe?g|webp)$/i.test(file.name)) {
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
            const pal = synthesizeFromXY(xyX, xyY, xyHue, xyVib, genHarmony);
            mutateDraft((d) => { d.colors = pal.colors; d.flags.isLight = pal.isLight; });
            toast(`Extracted ${photoGems.length} color seeds from ${file.name}`);
          });
        };
        reader.readAsDataURL(file);
        return;
      }
      const reader = new FileReader();
      reader.onload = () => importThemeJsonText(String(reader.result || ''));
      reader.readAsText(file);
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
        activeTab = 'backdrop';
        render();
        return;
      }
      activeTab = 'tokens';
      openColorGroup = TOKEN_TO_GROUP[tokenKey] || 'surfaces';
      highlightedToken = tokenKey;
      render();
      requestAnimationFrame(() => {
        rootEl.querySelector(`[data-ts-token-card="${tokenKey}"]`)?.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
      });
      setTimeout(() => {
        if (highlightedToken === tokenKey) {
          highlightedToken = null;
          rootEl.querySelector(`[data-ts-token-card="${tokenKey}"]`)?.classList.remove('is-focused');
        }
      }, 1800);
    }

    function bindEvents(fresh) {
      fresh.querySelector('#ts2-name')?.addEventListener('input', (e) => {
        draft.name = e.target.value;
        isDirty = true;
        updateLivePreviewOnly();
      });

      fresh.querySelector('#ts2-undo')?.addEventListener('click', performUndo);
      fresh.querySelector('#ts2-redo')?.addEventListener('click', performRedo);

      fresh.querySelector('#ts2-live-toggle')?.addEventListener('click', () => {
        liveOnApp = !liveOnApp;
        if (liveOnApp) {
          preLiveTheme = document.body.dataset.theme || 'nocturne';
          preLiveCustomDoc = activeAppliedDoc ? clone(activeAppliedDoc) : null;
          applyCustomThemeToDesktop(draft, false);
        } else {
          liveOnApp = true;
          endLivePreview();
        }
        render();
      });

      fresh.querySelector('#ts2-import-file')?.addEventListener('change', (e) => {
        const file = e.target.files && e.target.files[0];
        if (file) handleUniversalFileImport(file);
        e.target.value = '';
      });

      const dropZone = fresh.querySelector('#ts2-drop-zone');
      if (dropZone) {
        dropZone.addEventListener('dragover', (e) => { e.preventDefault(); dropZone.classList.add('is-drag-over'); });
        dropZone.addEventListener('dragleave', () => dropZone.classList.remove('is-drag-over'));
        dropZone.addEventListener('drop', (e) => {
          e.preventDefault();
          dropZone.classList.remove('is-drag-over');
          const file = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
          if (file) handleUniversalFileImport(file);
        });
      }

      fresh.querySelector('#ts2-save')?.addEventListener('click', () => saveDraftToLibrary(false));
      fresh.querySelector('#ts2-save-copy')?.addEventListener('click', saveDraftAsCopy);
      fresh.querySelector('#ts2-apply')?.addEventListener('click', () => saveDraftToLibrary(true));
      fresh.querySelector('#ts2-send-phone')?.addEventListener('click', () => publishAndShowPhoneQr());

      // Hero Preview controls
      fresh.querySelectorAll('[data-ts-preview]').forEach((btn) => {
        btn.addEventListener('click', () => {
          previewMode = btn.dataset.tsPreview;
          if (previewMode === 'both') compareMode = false;
          render();
        });
      });
      fresh.querySelector('#ts2-compare-toggle')?.addEventListener('click', () => {
        if (previewMode === 'both') previewMode = 'phone';
        compareMode = !compareMode;
        if (compareMode) baselineDoc = activeAppliedDoc ? clone(activeAppliedDoc) : clone(PHONE_PRESETS.dark);
        render();
      });
      fresh.querySelector('#ts2-canvas-only')?.addEventListener('click', () => { canvasOnly = !canvasOnly; render(); });
      fresh.querySelector('#ts2-motion-play')?.addEventListener('click', () => {
        previewMotionPaused = !previewMotionPaused;
        if (!previewMotionPaused && draft.effects.animation === 'off') draft.effects.animation = 'full';
        render();
      });

      // Preview stage: interactive mock chat, compare curtain drag, and tap-to-paint
      const previewStage = fresh.querySelector('#ts2-preview-stage');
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
          }, 240);
        });

        previewStage.addEventListener('pointerdown', (e) => {
          const div = e.target.closest('#ts2-compare-divider');
          if (div) {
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
            const onUp = () => { div.removeEventListener('pointermove', onMove); div.removeEventListener('pointerup', onUp); };
            div.addEventListener('pointermove', onMove);
            div.addEventListener('pointerup', onUp);
            return;
          }

          // Interactive Fractal Sculpting (drag to pan Mandelbrot/Burning Ship OR morph Julia c(re,im))
          const isSculptable = draft.background && draft.background.type === 'pattern' && !draft.background.shader && SCULPTABLE_FRACTALS.has(draft.background.pattern);
          if ((sculptMode || canvasOnly) && isSculptable && !compareMode) {
            const frame = e.target.closest('.ts2-device-frame');
            if (!frame || e.target.closest('.ts2-mock-input')) return;
            e.preventDefault();
            pushUndo();
            frame.setPointerCapture(e.pointerId);
            let lastX = e.clientX, lastY = e.clientY;
            const kind = draft.background.pattern;
            const bshipPreset = BURNING_SHIP_PRESETS[draft.background.fractalPreset] || BURNING_SHIP_PRESETS.full;
            const defaultCenter = kind === 'mandelbrot' ? [-0.743643887, 0.131825904] : kind === 'burningShip' ? bshipPreset.center.slice() : kind === 'tricorn' ? [-0.18, 0] : [0, 0];
            if (kind === 'julia' && !draft.background.juliaC) draft.background.juliaC = [-0.742, 0.184];
            if (kind !== 'julia' && !draft.background.fractalCenter) draft.background.fractalCenter = defaultCenter.slice();
            const onMove = (ev) => {
              const rect = frame.getBoundingClientRect();
              const dx = (ev.clientX - lastX) / Math.max(1, rect.width);
              const dy = (ev.clientY - lastY) / Math.max(1, rect.height);
              lastX = ev.clientX; lastY = ev.clientY;
              if (kind === 'julia') {
                const nx = ((ev.clientX - rect.left) / Math.max(1, rect.width)) * 2 - 1;
                const ny = ((ev.clientY - rect.top) / Math.max(1, rect.height)) * 2 - 1;
                draft.background.juliaC = [Number((-0.78 + nx * 0.45).toFixed(4)), Number((0.16 + ny * 0.45).toFixed(4))];
              } else {
                const sc = Math.max(0.45, Number(draft.background.patternScale || 1));
                const baseH = kind === 'mandelbrot' ? 0.22 : kind === 'burningShip' ? bshipPreset.baseH : 2.65;
                const span = baseH / (sc * sc);
                draft.background.fractalCenter = [
                  Number((draft.background.fractalCenter[0] - dx * span).toFixed(6)),
                  Number((draft.background.fractalCenter[1] + dy * span).toFixed(6)),
                ];
              }
              isDirty = true;
              if (liveOnApp) applyCustomThemeToDesktop(draft, false);
              const cv = frame.querySelector('canvas.ts2-preview-canvas');
              if (cv) renderBgFrame(cv, draft, previewAnimator ? previewAnimator.currentTime() : 0);
            };
            const onUp = () => { frame.removeEventListener('pointermove', onMove); frame.removeEventListener('pointerup', onUp); };
            frame.addEventListener('pointermove', onMove);
            frame.addEventListener('pointerup', onUp);
          }
        });

        previewStage.addEventListener('wheel', (e) => {
          const isSculptable = draft.background && draft.background.type === 'pattern' && !draft.background.shader && SCULPTABLE_FRACTALS.has(draft.background.pattern);
          if (!(sculptMode || canvasOnly) || !isSculptable || compareMode) return;
          e.preventDefault();
          const cur = Number(draft.background.patternScale || 1);
          const factor = e.deltaY < 0 ? 1.12 : 0.89;
          draft.background.patternScale = Number(Math.max(0.45, Math.min(12.0, cur * factor)).toFixed(2));
          isDirty = true;
          const val = rootEl.querySelector('#ts2-motif-scale-val');
          if (val) val.textContent = `${draft.background.patternScale.toFixed(2)}×`;
          if (liveOnApp) applyCustomThemeToDesktop(draft, false);
          updateLivePreviewOnly();
        }, { passive: false });

        previewStage.addEventListener('click', (e) => {
          if (compareMode || sculptMode) return;
          if (e.target.closest('.ts2-mock-input')) return;
          if (e.target.closest('button[type="submit"]') && !e.shiftKey) return;
          const target = e.target.closest('[data-ts-inspect]');
          if (!target) return;
          const key = target.dataset.tsInspect;
          if (key === 'background') { activeTab = 'backdrop'; quickPaintToken = null; render(); return; }
          quickPaintToken = key;
          renderQuickPaintBar();
        });
      }

      // Quick-Paint bar
      const qpWrap = fresh.querySelector('#ts2-quick-paint-wrap');
      if (qpWrap) {
        qpWrap.addEventListener('click', (e) => {
          if (e.target.closest('#ts2-qp-close')) { quickPaintToken = null; renderQuickPaintBar(); return; }
          if (e.target.closest('#ts2-qp-jump')) { const k = quickPaintToken; quickPaintToken = null; jumpToToken(k); return; }
          const sw = e.target.closest('[data-ts-qp-swatch]');
          if (sw && quickPaintToken) {
            mutateDraft((d) => { d.colors[quickPaintToken] = setRgbPreserveAlpha(d.colors[quickPaintToken], sw.dataset.tsQpSwatch); }, true);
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

      // WCAG inspector
      fresh.querySelector('#ts2-wcag-wrap')?.addEventListener('click', (e) => {
        if (e.target.closest('#ts2-wcag-toggle')) { contrastDrawerOpen = !contrastDrawerOpen; updateLivePreviewOnly(); return; }
        const jump = e.target.closest('[data-ts-jump-token]');
        if (jump) jumpToToken(jump.dataset.tsJumpToken);
      });
      fresh.querySelector('#ts2-wcag-wrap')?.addEventListener('change', (e) => {
        if (e.target.id === 'ts2-autofix-chk') {
          autoFixContrast = e.target.checked;
          if (liveOnApp) applyCustomThemeToDesktop(draft, false);
          updateLivePreviewOnly();
        }
      });

      // Tabs
      fresh.querySelectorAll('[data-ts-tab]').forEach((btn) => {
        btn.addEventListener('keydown', (e) => {
          const at = STUDIO_TABS.findIndex(([id]) => id === btn.dataset.tsTab);
          const last = STUDIO_TABS.length - 1;
          const to = e.key === 'ArrowRight' ? (at === last ? 0 : at + 1) : e.key === 'ArrowLeft' ? (at === 0 ? last : at - 1)
            : e.key === 'Home' ? 0 : e.key === 'End' ? last : -1;
          if (to < 0) return;
          e.preventDefault();
          const next = rootEl.querySelector(`[data-ts-tab="${STUDIO_TABS[to][0]}"]`);
          next?.click();
          rootEl.querySelector(`[data-ts-tab="${STUDIO_TABS[to][0]}"]`)?.focus();
        });
        btn.addEventListener('click', () => { activeTab = btn.dataset.tsTab; render(); });
      });

      // Describe a Vibe AI Co-Pilot + Circadian Auto-Morph
      const applyVibeRecipe = (recipe) => {
        if (!recipe) return;
        xyX = recipe.x; xyY = recipe.y; xyHue = recipe.hue; xyVib = recipe.vib;
        genHarmony = recipe.harmony || 'balanced';
        const pal = synthesizeFromXY(xyX, xyY, xyHue, xyVib, genHarmony);
        const pair = FONT_PAIRINGS.find((p) => p.id === recipe.font) || FONT_PAIRINGS[0];
        mutateDraft((d) => {
          d.name = recipe.name || d.name;
          d.colors = pal.colors;
          d.flags.isLight = pal.isLight;
          d.flags.isNative = pal.isOled;
          d.typography.headingFont = pair.heading;
          d.typography.bodyFont = pair.body;
          d.shape.corner = recipe.corner || 'soft';
          d.effects.glass = Number(recipe.glass || 0.15);
          if (recipe.mode === 'shader' && SHADER_IDS.has(recipe.kind)) {
            const sh = SHADER_MOTIFS.find((s) => s.id === recipe.kind);
            d.background = { type: 'pattern', colors: pal.gradStops, direction: 'diagonal', pattern: (sh && sh.fallback) || 'waves', shader: recipe.kind, patternColor: setAlphaPreserveRgb(pal.colors.accent, 0.42), patternScale: 1.0 };
          } else {
            d.background = { type: 'pattern', colors: pal.gradStops, direction: 'diagonal', pattern: recipe.kind || 'julia', patternColor: setAlphaPreserveRgb(pal.colors.accent, 0.34), patternScale: 1.0 };
          }
          syncBgSubModeFromDraft();
        });
      };

      const runVibePrompt = async (text) => {
        const clean = String(text || '').trim();
        if (!clean || !window.ThemeCartridge) return;
        vibePromptText = clean;
        vibeGenerating = true;
        render();
        const recipe = await window.ThemeCartridge.generateVibeRecipe(clean, gatewayFetch);
        vibeGenerating = false;
        applyVibeRecipe(recipe);
        toast(`Applied vibe “${recipe.name}” (${recipe.source === 'local-ai' ? 'Local AI' : 'Instant'})`);
      };

      fresh.querySelector('#ts2-vibe-form')?.addEventListener('submit', (e) => {
        e.preventDefault();
        runVibePrompt(rootEl.querySelector('#ts2-vibe-input')?.value);
      });
      fresh.querySelectorAll('[data-ts-vibe-example]').forEach((btn) => {
        btn.addEventListener('click', () => runVibePrompt(btn.dataset.tsVibeExample));
      });

      // Vibe Tab — XY Pad + 360° Hue Ribbon + Vibrancy + Photo Seeds + Presets + Shuffle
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
              d.background.patternColor = setAlphaPreserveRgb(res.colors.accent, parseHex(d.background.patternColor || '#48FFFFFF').a || 0.28);
            }
          }
        };
        if (commitUndo) { mutateDraft(applyFn); return; }
        applyFn(draft);
        isDirty = true;
        if (!xyRaf) {
          xyRaf = requestAnimationFrame(() => {
            xyRaf = 0;
            const puck = rootEl.querySelector('#ts2-xy-puck');
            const thumb = rootEl.querySelector('#ts2-hue-thumb');
            const accRgb = toRgb6(draft.colors.accent);
            if (puck) { puck.style.left = `${(xyX * 100).toFixed(1)}%`; puck.style.top = `${((1 - xyY) * 100).toFixed(1)}%`; puck.style.setProperty('--puck-accent', accRgb); }
            const pad = rootEl.querySelector('#ts2-xy-pad');
            if (pad) { pad.setAttribute('aria-valuenow', String(Math.round(xyY * 100))); pad.setAttribute('aria-valuetext', padValueText()); }
            rootEl.querySelector('#ts2-hue-ribbon')?.setAttribute('aria-valuenow', String(xyHue));
            if (thumb) { thumb.style.left = `${((xyHue / 360) * 100).toFixed(1)}%`; thumb.style.background = accRgb; }
            if (liveOnApp) applyCustomThemeToDesktop(draft, false);
            updateLivePreviewOnly();
          });
        }
      };

      const xyPad = fresh.querySelector('#ts2-xy-pad');
      if (xyPad) {
        const setFromPointer = (ev) => {
          const rect = xyPad.getBoundingClientRect();
          xyX = Math.max(0, Math.min(1, (ev.clientX - rect.left) / Math.max(1, rect.width)));
          xyY = Math.max(0, Math.min(1, 1 - (ev.clientY - rect.top) / Math.max(1, rect.height)));
          applyXYRealtime(false);
        };
        xyPad.addEventListener('pointerdown', (e) => {
          e.preventDefault();
          pushUndo();
          xyPad.setPointerCapture(e.pointerId);
          setFromPointer(e);
          const onMove = (ev) => setFromPointer(ev);
          const onUp = (ev) => {
            xyPad.removeEventListener('pointermove', onMove);
            xyPad.removeEventListener('pointerup', onUp);
            setFromPointer(ev);
            render();
          };
          xyPad.addEventListener('pointermove', onMove);
          xyPad.addEventListener('pointerup', onUp);
        });
        xyPad.addEventListener('keydown', (e) => {
          const step = e.shiftKey ? 0.12 : 0.04;
          if (e.key === 'ArrowLeft') { e.preventDefault(); xyX = Math.max(0, xyX - step); applyXYRealtime(true); }
          else if (e.key === 'ArrowRight') { e.preventDefault(); xyX = Math.min(1, xyX + step); applyXYRealtime(true); }
          else if (e.key === 'ArrowUp') { e.preventDefault(); xyY = Math.min(1, xyY + step); applyXYRealtime(true); }
          else if (e.key === 'ArrowDown') { e.preventDefault(); xyY = Math.max(0, xyY - step); applyXYRealtime(true); }
        });
      }

      const hueRibbon = fresh.querySelector('#ts2-hue-ribbon');
      if (hueRibbon) {
        const setHueFromPointer = (ev) => {
          const rect = hueRibbon.getBoundingClientRect();
          xyHue = Math.round(Math.max(0, Math.min(1, (ev.clientX - rect.left) / Math.max(1, rect.width))) * 360);
          applyXYRealtime(false);
        };
        hueRibbon.addEventListener('pointerdown', (e) => {
          e.preventDefault();
          pushUndo();
          hueRibbon.setPointerCapture(e.pointerId);
          setHueFromPointer(e);
          const onMove = (ev) => setHueFromPointer(ev);
          const onUp = () => { hueRibbon.removeEventListener('pointermove', onMove); hueRibbon.removeEventListener('pointerup', onUp); render(); };
          hueRibbon.addEventListener('pointermove', onMove);
          hueRibbon.addEventListener('pointerup', onUp);
        });
        hueRibbon.addEventListener('keydown', (e) => {
          const step = e.shiftKey ? 18 : 6;
          if (e.key === 'ArrowLeft' || e.key === 'ArrowDown') { e.preventDefault(); xyHue = (xyHue - step + 360) % 360; applyXYRealtime(true); }
          else if (e.key === 'ArrowRight' || e.key === 'ArrowUp') { e.preventDefault(); xyHue = (xyHue + step) % 360; applyXYRealtime(true); }
        });
      }

      fresh.querySelector('#ts2-vib-slider')?.addEventListener('input', (e) => { xyVib = Number(e.target.value) / 100; applyXYRealtime(false); });
      fresh.querySelector('#ts2-vib-slider')?.addEventListener('change', () => { pushUndo(); render(); });
      fresh.querySelectorAll('[data-ts-gen-harmony]').forEach((btn) => {
        btn.addEventListener('click', () => { genHarmony = btn.dataset.tsGenHarmony; applyXYRealtime(true); });
      });

      fresh.querySelector('#ts2-photo-inspire')?.addEventListener('change', (e) => {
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
      fresh.querySelectorAll('[data-ts-photo-gem]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const c = parseHex(btn.dataset.tsPhotoGem);
          const hsl = rgbToHsl(c.r, c.g, c.b);
          xyHue = Math.round(hsl.h);
          xyVib = Math.max(0.5, Math.min(0.95, hsl.s || 0.78));
          applyXYRealtime(true);
        });
      });
      fresh.querySelector('#ts2-photo-use-bg')?.addEventListener('click', () => {
        if (!photoDataUrl) return;
        mutateDraft((d) => {
          d.background = { type: 'image', imageRef: photoFileName || 'wallpaper.jpg', imageFill: 'cover', imageDim: 0.35, _dataUrl: photoDataUrl };
          bgSubMode = 'image';
        });
        toast('Applied photo as background wallpaper');
      });

      fresh.querySelectorAll('[data-ts-preset]').forEach((btn) => {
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
            syncBgSubModeFromDraft();
          });
        });
      });

      fresh.querySelector('#ts2-shuffle-btn')?.addEventListener('click', () => {
        xyHue = Math.floor(Math.random() * 360);
        xyX = Number((0.1 + Math.random() * 0.8).toFixed(2));
        xyY = Math.random() > 0.32 ? Number((0.04 + Math.random() * 0.44).toFixed(2)) : Number((0.66 + Math.random() * 0.30).toFixed(2));
        xyVib = Number((0.60 + Math.random() * 0.35).toFixed(2));
        genHarmony = HARMONIES[Math.floor(Math.random() * HARMONIES.length)].id;
        const allMotifs = [...FRACTAL_MOTIFS, ...CLASSIC_MOTIFS];
        const pickMotif = allMotifs[Math.floor(Math.random() * allMotifs.length)].id;
        const res = synthesizeFromXY(xyX, xyY, xyHue, xyVib, genHarmony);
        mutateDraft((d) => {
          d.colors = res.colors;
          d.flags.isLight = res.isLight;
          d.flags.isNative = res.isOled;
          d.background = {
            type: 'pattern',
            colors: res.gradStops,
            direction: Math.random() > 0.5 ? 'diagonal' : 'vertical',
            pattern: pickMotif,
            patternColor: setAlphaPreserveRgb(res.colors.accent, FRACTAL_IDS.has(pickMotif) ? 0.32 : 0.22),
            patternScale: 1.0,
          };
          syncBgSubModeFromDraft();
        });
      });

      // Backdrop Tab
      fresh.querySelectorAll('[data-ts-bg-mode]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const mode = btn.dataset.tsBgMode;
          bgSubMode = mode;
          mutateDraft((d) => {
            const existingStops = (d.background && d.background.colors && d.background.colors.length >= 2)
              ? d.background.colors
              : [d.colors.background, d.colors.backgroundDeep];
            if (mode === 'solid') d.background = { type: 'solid', color: d.colors.background };
            else if (mode === 'gradient') d.background = { type: 'gradient', colors: existingStops, direction: (d.background && d.background.direction) || 'vertical' };
            else if (mode === 'pattern') {
              const curPat = d.background && d.background.pattern && !FRACTAL_IDS.has(d.background.pattern) ? d.background.pattern : 'contour';
              d.background = {
                type: 'pattern', colors: existingStops, direction: (d.background && d.background.direction) || 'diagonal',
                pattern: curPat, patternColor: (d.background && d.background.patternColor) || setAlphaPreserveRgb(d.colors.accent, 0.24),
                patternScale: (d.background && d.background.patternScale) || 1.0,
              };
            } else if (mode === 'fractal') {
              const curFrac = d.background && d.background.pattern && FRACTAL_IDS.has(d.background.pattern) ? d.background.pattern : 'julia';
              d.background = {
                type: 'pattern', colors: existingStops, direction: (d.background && d.background.direction) || 'diagonal',
                pattern: curFrac, patternColor: (d.background && d.background.patternColor) || setAlphaPreserveRgb(d.colors.accent, 0.34),
                patternScale: (d.background && d.background.patternScale) || 1.0,
              };
            } else if (mode === 'shader') {
              const curSh = (d.background && d.background.shader && SHADER_IDS.has(d.background.shader)) ? d.background.shader : 'aurora';
              const spec = SHADER_MOTIFS.find((s) => s.id === curSh) || SHADER_MOTIFS[0];
              d.background = {
                type: 'pattern', colors: existingStops, direction: (d.background && d.background.direction) || 'diagonal',
                pattern: spec.fallback, shader: spec.id,
                patternColor: (d.background && d.background.patternColor) || setAlphaPreserveRgb(d.colors.accent, 0.42),
                patternScale: (d.background && d.background.patternScale) || 1.0,
              };
            } else if (mode === 'image') {
              d.background = {
                type: 'image', imageRef: (d.background && d.background.imageRef) || '',
                imageFill: (d.background && d.background.imageFill) || 'cover',
                imageDim: Number((d.background && d.background.imageDim) ?? 0.25),
                _dataUrl: (d.background && d.background._dataUrl) || '',
              };
            }
          });
        });
      });

      fresh.querySelector('#ts2-bg-solid')?.addEventListener('input', (e) => {
        draft.background.color = setRgbPreserveAlpha('#FF000000', e.target.value);
        draft.colors.background = draft.background.color;
        const hexIn = rootEl.querySelector('#ts2-bg-solid-hex');
        if (hexIn) hexIn.value = draft.background.color;
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        updateLivePreviewOnly();
      });
      fresh.querySelector('#ts2-bg-solid-hex')?.addEventListener('change', (e) => {
        const norm = normalizeAarrggbb(e.target.value, 'FF');
        if (norm) mutateDraft((d) => { d.background.color = norm; d.colors.background = norm; });
      });
      fresh.querySelector('#ts2-bg-sync-base')?.addEventListener('click', () => {
        mutateDraft((d) => { d.background.color = d.colors.background; });
      });

      fresh.querySelectorAll('[data-ts-grad]').forEach((inp) => {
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
      fresh.querySelectorAll('[data-ts-grad-hex]').forEach((inp) => {
        inp.addEventListener('change', () => {
          const idx = Number(inp.dataset.tsGradHex);
          const norm = normalizeAarrggbb(inp.value, 'FF');
          if (norm) mutateDraft((d) => {
            if (!Array.isArray(d.background.colors)) d.background.colors = [d.colors.background, d.colors.backgroundDeep];
            d.background.colors[idx] = norm;
          });
        });
      });
      fresh.querySelectorAll('[data-ts-grad-dir]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.background.direction = btn.dataset.tsGradDir; }));
      });
      fresh.querySelector('#ts2-grad-swap')?.addEventListener('click', () => {
        mutateDraft((d) => { if (Array.isArray(d.background.colors) && d.background.colors.length >= 2) d.background.colors = d.background.colors.slice().reverse(); });
      });
      fresh.querySelector('#ts2-grad-add-mid')?.addEventListener('click', () => {
        mutateDraft((d) => {
          const s = d.background.colors || [d.colors.background, d.colors.backgroundDeep];
          const a = parseHex(s[0]), b = parseHex(s[s.length - 1]);
          const mid = toAarrggbb({ a: 1, r: (a.r + b.r) / 2, g: (a.g + b.g) / 2, b: (a.b + b.b) / 2 });
          d.background.colors = [s[0], mid, s[s.length - 1]];
        });
      });
      fresh.querySelector('#ts2-grad-rm-mid')?.addEventListener('click', () => {
        mutateDraft((d) => { if (Array.isArray(d.background.colors) && d.background.colors.length > 2) d.background.colors = [d.background.colors[0], d.background.colors[d.background.colors.length - 1]]; });
      });

      fresh.querySelectorAll('[data-ts-motif]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => {
          d.background.type = 'pattern';
          d.background.pattern = btn.dataset.tsMotif;
          delete d.background.shader;
          delete d.background.fractalCenter;
          delete d.background.juliaC;
        }));
      });
      fresh.querySelectorAll('[data-ts-shader]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => {
          const spec = SHADER_MOTIFS.find((s) => s.id === btn.dataset.tsShader) || SHADER_MOTIFS[0];
          d.background.type = 'pattern';
          d.background.pattern = spec.fallback;
          d.background.shader = spec.id;
        }));
      });
      fresh.querySelector('#ts2-pulse-test')?.addEventListener('click', () => {
        window.ThemeBgEngine?.pulseEnergy?.(0.95);
        toast('AI Heartbeat pulse sent to backdrop');
      });
      fresh.querySelector('#ts2-sculpt-toggle')?.addEventListener('click', () => {
        if (!sculptMode) {
          canvasBeforeSculpt = canvasOnly;
          sculptMode = true;
          canvasOnly = true;
        } else {
          sculptMode = false;
          canvasOnly = canvasBeforeSculpt;
        }
        render();
      });
      fresh.querySelectorAll('[data-ts-bship-preset]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const preset = BURNING_SHIP_PRESETS[btn.dataset.tsBshipPreset];
          if (!preset) return;
          mutateDraft((d) => {
            d.background.fractalPreset = btn.dataset.tsBshipPreset;
            delete d.background.fractalCenter;
            d.background.patternScale = 1.0;
          });
        });
      });
      fresh.querySelector('#ts2-sculpt-reset')?.addEventListener('click', () => {
        mutateDraft((d) => { delete d.background.fractalCenter; delete d.background.juliaC; delete d.background.fractalPreset; d.background.patternScale = 1.0; });
      });
      fresh.querySelector('#ts2-motif-color')?.addEventListener('input', (e) => {
        draft.background.patternColor = setRgbPreserveAlpha(draft.background.patternColor || '#48FFFFFF', e.target.value);
        const hexIn = rootEl.querySelector('#ts2-motif-hex');
        const dot = e.target.closest('.ts2-color-card')?.querySelector('.ts2-swatch-dot');
        if (hexIn) hexIn.value = draft.background.patternColor;
        if (dot) dot.style.background = toCssColor(draft.background.patternColor);
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        updateLivePreviewOnly();
      });
      fresh.querySelector('#ts2-motif-color')?.addEventListener('change', () => paintThumbnailsAsync());
      fresh.querySelector('#ts2-motif-hex')?.addEventListener('change', (e) => {
        const norm = normalizeAarrggbb(e.target.value, (draft.background.patternColor || '#48FFFFFF').slice(1, 3));
        if (norm) mutateDraft((d) => { d.background.patternColor = norm; });
      });
      fresh.querySelectorAll('[data-ts-motif-quick]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => {
          d.background.patternColor = setRgbPreserveAlpha(d.background.patternColor || '#48FFFFFF', btn.dataset.tsMotifQuick);
        }));
      });
      fresh.querySelector('#ts2-motif-alpha')?.addEventListener('input', (e) => {
        const pct = Number(e.target.value);
        draft.background.patternColor = setAlphaPreserveRgb(draft.background.patternColor || '#48FFFFFF', pct / 100);
        const val = rootEl.querySelector('#ts2-motif-alpha-val');
        const hexIn = rootEl.querySelector('#ts2-motif-hex');
        if (val) val.textContent = `${pct}%`;
        if (hexIn) hexIn.value = draft.background.patternColor;
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        updateLivePreviewOnly();
      });
      fresh.querySelector('#ts2-motif-scale')?.addEventListener('input', (e) => {
        draft.background.patternScale = Number(e.target.value);
        const val = rootEl.querySelector('#ts2-motif-scale-val');
        if (val) val.textContent = `${draft.background.patternScale.toFixed(2)}×`;
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        updateLivePreviewOnly();
      });
      fresh.querySelectorAll('[data-ts-anim]').forEach((btn) => {
        btn.addEventListener('click', () => {
          previewMotionPaused = btn.dataset.tsAnim === 'off';
          mutateDraft((d) => { d.effects.animation = btn.dataset.tsAnim; });
        });
      });

      // Photo background upload
      fresh.querySelector('#ts2-bg-img-file')?.addEventListener('change', (e) => {
        const file = e.target.files && e.target.files[0];
        if (!file) return;
        const reader = new FileReader();
        reader.onload = () => mutateDraft((d) => {
          d.background = { type: 'image', imageRef: file.name, imageFill: (d.background && d.background.imageFill) || 'cover', imageDim: Number((d.background && d.background.imageDim) ?? 0.25), _dataUrl: String(reader.result || '') };
        });
        reader.readAsDataURL(file);
      });
      fresh.querySelector('#ts2-extract-palette-btn')?.addEventListener('click', () => {
        const url = draft.background && draft.background._dataUrl;
        if (!url) return;
        extractPaletteFromImageDataUrl(url, (res) => {
          if (!res) { toast('Could not sample image colors.', true); return; }
          photoGems = res.accents || [res.accentHex];
          const hsl = rgbToHsl(parseHex(res.accentHex).r, parseHex(res.accentHex).g, parseHex(res.accentHex).b);
          xyHue = Math.round(hsl.h);
          xyY = res.xyY;
          xyVib = Math.max(0.55, Math.min(0.95, hsl.s || 0.78));
          const pal = synthesizeFromXY(xyX, xyY, xyHue, xyVib, genHarmony);
          mutateDraft((d) => { d.colors = pal.colors; d.flags.isLight = pal.isLight; });
          toast('Extracted WCAG-verified palette from image');
        });
      });
      fresh.querySelector('#ts2-bg-img-clear')?.addEventListener('click', () => {
        mutateDraft((d) => { d.background = { type: 'solid', color: d.colors.background }; bgSubMode = 'solid'; });
      });
      fresh.querySelectorAll('[data-ts-img-fill]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.background.imageFill = btn.dataset.tsImgFill; }));
      });
      fresh.querySelector('#ts2-img-dim')?.addEventListener('input', (e) => {
        const pct = Number(e.target.value);
        draft.background.imageDim = pct / 100;
        const val = rootEl.querySelector('#ts2-img-dim-val');
        if (val) val.textContent = `${pct}%`;
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        updateLivePreviewOnly();
      });

      // Craft Tab
      fresh.querySelectorAll('[data-ts-font-pair]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const pair = FONT_PAIRINGS.find((p) => p.id === btn.dataset.tsFontPair);
          if (pair) mutateDraft((d) => { d.typography.headingFont = pair.heading; d.typography.bodyFont = pair.body; });
        });
      });
      fresh.querySelectorAll('[data-ts-font-both]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.typography.headingFont = btn.dataset.tsFontBoth; d.typography.bodyFont = btn.dataset.tsFontBoth; }));
      });
      fresh.querySelectorAll('[data-ts-scale]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.typography.sizeScale = btn.dataset.tsScale; }));
      });
      fresh.querySelectorAll('[data-ts-lh]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.typography.lineSpacing = btn.dataset.tsLh; }));
      });
      fresh.querySelectorAll('[data-ts-corner]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.shape.corner = btn.dataset.tsCorner; }));
      });
      fresh.querySelectorAll('[data-ts-btnstyle]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.shape.buttonStyle = btn.dataset.tsBtnstyle; }));
      });
      fresh.querySelectorAll('[data-ts-emblem]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.flags.emblem = btn.dataset.tsEmblem; }));
      });
      fresh.querySelectorAll('[data-ts-light]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.flags.isLight = btn.dataset.tsLight === '1'; }));
      });
      fresh.querySelector('#ts2-glass')?.addEventListener('input', (e) => {
        const pct = Number(e.target.value);
        draft.effects.glass = pct / 100;
        const val = rootEl.querySelector('#ts2-glass-val');
        if (val) val.textContent = `${pct}%`;
        if (liveOnApp) applyCustomThemeToDesktop(draft, false);
        updateLivePreviewOnly();
      });
      fresh.querySelectorAll('[data-ts-shadow]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.effects.shadow = btn.dataset.tsShadow; }));
      });
      fresh.querySelectorAll('[data-ts-density]').forEach((btn) => {
        btn.addEventListener('click', () => mutateDraft((d) => { d.effects.density = btn.dataset.tsDensity; }));
      });

      // Tokens Tab
      fresh.querySelectorAll('[data-ts-group]').forEach((btn) => {
        btn.addEventListener('click', () => { openColorGroup = openColorGroup === btn.dataset.tsGroup ? '' : btn.dataset.tsGroup; render(); });
      });
      fresh.querySelectorAll('[data-ts-color]').forEach((inp) => {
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
      fresh.querySelectorAll('[data-ts-hex]').forEach((inp) => {
        inp.addEventListener('change', () => {
          const k = inp.dataset.tsHex;
          const prevAlpha = (draft.colors[k] || '#FF000000').slice(1, 3);
          const norm = normalizeAarrggbb(inp.value, prevAlpha);
          if (!norm) { inp.value = draft.colors[k]; return; }
          mutateDraft((d) => { d.colors[k] = norm; if (k === 'background' && d.background.type === 'solid') d.background.color = norm; });
        });
      });
      fresh.querySelectorAll('[data-ts-alpha]').forEach((inp) => {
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

      // Phone & Export Drawer
      fresh.querySelector('#ts2-close-phone')?.addEventListener('click', () => { phoneDrawerOpen = false; render(); });
      fresh.querySelector('#ts2-phone-gw-url')?.addEventListener('change', (e) => {
        phoneGatewayOverride = String(e.target.value || '').trim();
        try { localStorage.setItem('modesty_phone_gateway_url', phoneGatewayOverride); } catch {}
      });
      fresh.querySelector('#ts2-copy-link')?.addEventListener('click', async () => {
        if (!phoneSyncState.url) return;
        try { await navigator.clipboard.writeText(phoneSyncState.url); toast('Phone share link copied'); }
        catch { toast('Clipboard copy blocked', true); }
      });
      fresh.querySelector('#ts2-push-phone')?.addEventListener('click', () => {
        const gwIn = rootEl.querySelector('#ts2-phone-gw-url');
        if (gwIn) {
          phoneGatewayOverride = gwIn.value.trim();
          try { localStorage.setItem('modesty_phone_gateway_url', phoneGatewayOverride); } catch {}
        }
        publishAndShowPhoneQr(null, true);
      });
      fresh.querySelector('#ts2-export-cartridge')?.addEventListener('click', async () => {
        if (!window.ThemeCartridge) return;
        const { doc: safe } = validateAndRepairTheme(draft, autoFixContrast);
        const clean = exportCleanDocument(safe);
        const blob = await window.ThemeCartridge.buildCartridgePngBlob(safe, JSON.stringify(clean));
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url; a.download = `${slugify(clean.name)}-cartridge.png`;
        document.body.appendChild(a); a.click(); a.remove();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
        toast(`Exported PNG Cartridge: ${slugify(clean.name)}-cartridge.png`);
      });
      fresh.querySelector('#ts2-export-omarchy')?.addEventListener('click', async () => {
        if (!window.ThemeCartridge) return;
        const { doc: safe } = validateAndRepairTheme(draft, autoFixContrast);
        const tomlText = window.ThemeCartridge.buildOmarchyColorsToml(safe);
        const id = slugify(safe.name);
        try {
          const res = await gatewayFetch(`/api/themes/${encodeURIComponent(id)}/omarchy`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ name: safe.name, colors_toml: tomlText }),
          });
          if (!res.ok) throw new Error(`HTTP ${res.status}`);
          const data = await res.json();
          omarchyStatus = `Saved ${data.path} · Apply: ${data.apply_cmd}`;
          toast(`Exported Omarchy theme to ~/.config/omarchy/themes/${data.slug}/`);
          render();
        } catch {
          const blob = new Blob([tomlText], { type: 'text/plain' });
          const url = URL.createObjectURL(blob);
          const a = document.createElement('a');
          a.href = url; a.download = `${id}-colors.toml`;
          document.body.appendChild(a); a.click(); a.remove();
          setTimeout(() => URL.revokeObjectURL(url), 1000);
          omarchyStatus = `Downloaded ${id}-colors.toml — drop into ~/.config/omarchy/themes/${id}/colors.toml`;
          toast('Downloaded Omarchy colors.toml');
          render();
        }
      });
      fresh.querySelector('#ts2-download-json')?.addEventListener('click', () => {
        const { doc: safe } = validateAndRepairTheme(draft, autoFixContrast);
        const clean = exportCleanDocument(safe);
        const blob = new Blob([JSON.stringify(clean, null, 2)], { type: 'application/json' });
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url; a.download = `${slugify(clean.name)}.modesty-theme.json`;
        document.body.appendChild(a); a.click(); a.remove();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
        toast(`Downloaded ${slugify(clean.name)}.modesty-theme.json`);
      });
      fresh.querySelector('#ts2-copy-json')?.addEventListener('click', async () => {
        const { doc: safe } = validateAndRepairTheme(draft, autoFixContrast);
        try { await navigator.clipboard.writeText(JSON.stringify(exportCleanDocument(safe), null, 2)); toast('Theme JSON copied'); }
        catch { toast('Clipboard copy blocked', true); }
      });
    }

    document.addEventListener('keydown', (e) => {
      if (!studioOpen || document.body.dataset.activeView !== 'appearance') return;
      if (e.target && (e.target.tagName === 'INPUT' || e.target.tagName === 'TEXTAREA')) return;
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'z') {
        e.preventDefault();
        if (e.shiftKey) performRedo(); else performUndo();
      }
    });

    document.addEventListener('click', (e) => {
      if (e.target.closest('[data-pick-theme]')) {
        stopCircadian();
        if (activeId || liveOnApp || activeAppliedDoc) {
          activeId = ''; liveOnApp = false; clearCustomThemeFromDesktop(false);
        }
        render();
      }
    }, true);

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

    let circadianTimer = 0;
    function syncCircadianTimer() {
      if (circadian.enabled && !circadianTimer) {
        circadianTimer = setInterval(() => {
          if (!circadian.enabled || document.hidden) return;
          applyCircadianNow();
        }, 60 * 1000);
      } else if (!circadian.enabled && circadianTimer) {
        clearInterval(circadianTimer);
        circadianTimer = 0;
      }
    }

    if (circadian.enabled) {
      applyCircadianNow();
      syncCircadianTimer();
    }

    render();
  }

  let resizeListenerWired = false;
  let preMountClickWired = false;
  function wireSharedDesktopListeners() {
    if (!resizeListenerWired) {
      resizeListenerWired = true;
      let resizeRaf = 0;
      window.addEventListener('resize', () => {
        if (!liveDesktopCanvas || !activeAppliedDoc || resizeRaf) return;
        resizeRaf = requestAnimationFrame(() => {
          resizeRaf = 0;
          if (liveDesktopCanvas && activeAppliedDoc) {
            renderBgFrame(liveDesktopCanvas, activeAppliedDoc, 0);
          }
        });
      });
    }
    if (!preMountClickWired) {
      preMountClickWired = true;
      document.addEventListener('click', (e) => {
        const rootEl = document.getElementById('theme-studio-root');
        if (rootEl && rootEl.dataset.mounted === '3') return;
        if (e.target.closest('[data-pick-theme]') && document.body.hasAttribute('data-custom-theme')) {
          clearCustomThemeFromDesktop(false);
        }
      }, true);
    }
  }

  function bootThemeStudio() {
    wireSharedDesktopListeners();
    // Apply any persisted custom theme immediately on boot without constructing
    // the full Theme Studio DOM or compiling WebGL preview shaders until the
    // user actually opens the Appearance view.
    let activeId = '';
    let circadianEnabled = false;
    try {
      activeId = localStorage.getItem(STORAGE_ACTIVE_KEY) || '';
      const savedCirc = JSON.parse(localStorage.getItem('modesty_circadian_v1') || 'null');
      circadianEnabled = Boolean(savedCirc && savedCirc.enabled);
    } catch {}
    if (activeId) {
      const library = loadLibrary();
      const found = findThemeDoc(library, activeId);
      if (found) applyCustomThemeToDesktop(found, false);
    }
    if (circadianEnabled || document.body?.dataset?.activeView === 'appearance') {
      mountThemeStudio();
      return;
    }
    if (typeof MutationObserver === 'function' && document.body) {
      const viewObs = new MutationObserver(() => {
        if (document.body.dataset.activeView === 'appearance') {
          viewObs.disconnect();
          mountThemeStudio();
        }
      });
      viewObs.observe(document.body, { attributes: true, attributeFilter: ['data-active-view'] });
    }
  }

  window.ThemeStudio = {
    mount: mountThemeStudio,
    applyCustomTheme: applyCustomThemeToDesktop,
    clearCustomTheme: clearCustomThemeFromDesktop,
    reapplyActive: reapplyActiveTheme,
    validateAndRepairTheme,
    renderThemeBackground: renderBgFrame,
    PHONE_PRESETS,
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', bootThemeStudio);
  } else {
    bootThemeStudio();
  }
})();
