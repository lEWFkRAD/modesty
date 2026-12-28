// Theme Background Engine 2.0 — Real-time WebGL GLSL Fractals, Generative Shaders,
// Interactive Fractal Sculpting, Living AI Heartbeat, and Full-Retina Patterns.
//
// Powers both Theme Studio live Phone/Desktop previews and the live Desktop #chat-pane backdrop.
// - Single shared offscreen WebGL context (zero WebGL context-limit issues).
// - Full native devicePixelRatio rendering up to 1920px (zero blur cap).
// - 5 GPU Escape/Basin Fractals (Mandelbrot, Julia Set, Burning Ship, Tricorn, Newton) with
//   custom pan/zoom/Julia-theremin sculpting coordinates (fractalCenter, juliaC).
// - 4 GPU Generative Shaders (Aurora Silk, Liquid Caustics, Orbital Mercury, Starlight Nebula).
// - 5 Retina Animated Geometric Fractals + 17 Classic Patterns (contour maps, routed circuits,
//   halftone, drafting sheets and more), each a painter in CLASSIC_PAINTERS.
// - Living AI Heartbeat: smooth uEnergy uniform driven by Modesty SSE streaming tokens.

(function () {
  'use strict';

  const FRACTAL_IDS = new Set([
    'mandelbrot', 'julia', 'burningShip', 'tricorn', 'newton',
    'barnsley', 'sierpinski', 'koch', 'fractalTree', 'apollonian',
  ]);

  const SHADER_IDS = new Set(['aurora', 'caustics', 'metaballs', 'nebula']);

  const GL_MODE = {
    mandelbrot: 0,
    julia: 1,
    burningShip: 2,
    tricorn: 3,
    newton: 4,
    aurora: 5,
    caustics: 6,
    metaballs: 7,
    nebula: 8,
  };

  // Living AI Heartbeat state (updated by app.js during SSE streaming)
  let streamingActive = false;
  let targetEnergy = 0;
  let smoothEnergy = 0;
  let lastEnergyTick = performance.now();

  function setStreaming(active) {
    streamingActive = Boolean(active);
    if (streamingActive) targetEnergy = Math.max(targetEnergy, 0.55);
  }

  function pulseEnergy(amount) {
    targetEnergy = Math.min(1.0, Math.max(targetEnergy, 0.35) + (Number(amount) || 0.25));
  }

  function sampleEnergy(now) {
    const dt = Math.min(0.1, Math.max(0.001, (now - lastEnergyTick) / 1000));
    lastEnergyTick = now;
    const floor = streamingActive ? 0.52 : 0.0;
    targetEnergy = Math.max(floor, targetEnergy - dt * (streamingActive ? 0.65 : 1.1));
    const lerpRate = targetEnergy > smoothEnergy ? 7.5 : 2.6;
    smoothEnergy += (targetEnergy - smoothEnergy) * Math.min(1, dt * lerpRate);
    return smoothEnergy;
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
    return { a: 1, r: 0.1, g: 0.12, b: 0.16 };
  }

  function toCssColor(hex, alphaOverride) {
    const c = parseHex(hex);
    const a = alphaOverride !== undefined ? Math.max(0, Math.min(1, alphaOverride)) : c.a;
    const r = Math.round(c.r * 255), g = Math.round(c.g * 255), b = Math.round(c.b * 255);
    if (a >= 0.996) return `rgb(${r},${g},${b})`;
    return `rgba(${r},${g},${b},${Number(a.toFixed(3))})`;
  }

  function srgbToLin(c) { return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4); }
  function relLum(c) { return 0.2126 * srgbToLin(c.r) + 0.7152 * srgbToLin(c.g) + 0.0722 * srgbToLin(c.b); }
  function det(seed) {
    const x = Math.sin(seed * 12.9898) * 43758.5453;
    return x - Math.floor(x);
  }

  function buildPaletteVectors(doc, motifHex, stopHexes) {
    const m = parseHex(motifHex || (doc && doc.colors && doc.colors.accent) || '#FFE8B931');
    const sec = parseHex((doc && doc.colors && doc.colors.secondary) || motifHex || '#FF3B82F6');
    const stops = (stopHexes && stopHexes.length >= 2 ? stopHexes : [
      (doc && doc.colors && doc.colors.background) || '#FF13161D',
      (doc && doc.colors && doc.colors.backgroundDeep) || '#FF0D1016',
    ]).map(parseHex);

    let darkest = stops[0];
    for (const s of stops) if (relLum(s) < relLum(darkest)) darkest = s;

    const base = [darkest.r, darkest.g, darkest.b];
    const mid = [
      darkest.r * 0.55 + m.r * 0.30 + sec.r * 0.15,
      darkest.g * 0.55 + m.g * 0.30 + sec.g * 0.15,
      darkest.b * 0.55 + m.b * 0.30 + sec.b * 0.15,
    ];
    const accent = [m.r, m.g, m.b];
    const highlight = [
      Math.min(1, m.r * 0.62 + 0.38),
      Math.min(1, m.g * 0.62 + 0.38),
      Math.min(1, m.b * 0.62 + 0.38),
    ];
    const secondary = [sec.r, sec.g, sec.b];
    return { base, mid, accent, highlight, secondary, motifAlpha: m.a };
  }

  // ── Shared Hardware-Accelerated WebGL GLSL Engine (9 GPU Modes) ────────────
  const VERT_SRC = `
    attribute vec2 aPos;
    varying vec2 vUv;
    void main() {
      vUv = aPos * 0.5 + 0.5;
      gl_Position = vec4(aPos, 0.0, 1.0);
    }
  `;

  const FRAG_SRC = `
    precision highp float;
    varying vec2 vUv;
    uniform vec2 uRes;
    uniform float uTime;
    uniform float uZoom;
    uniform float uEnergy;
    uniform int uMode;
    uniform vec2 uCenter;
    uniform float uUseCenter;
    uniform vec2 uJuliaC;
    uniform float uUseJuliaC;
    uniform float uBurningPreset;
    uniform float uBurningDrift;
    uniform vec3 uBase;
    uniform vec3 uMid;
    uniform vec3 uAccent;
    uniform vec3 uHighlight;
    uniform vec3 uSecondary;

    float hash21(vec2 p) {
      p = fract(p * vec2(123.34, 456.21));
      p += dot(p, p + 45.32);
      return fract(p.x * p.y);
    }

    float vnoise(vec2 p) {
      vec2 i = floor(p);
      vec2 f = fract(p);
      f = f * f * (3.0 - 2.0 * f);
      float a = hash21(i);
      float b = hash21(i + vec2(1.0, 0.0));
      float c = hash21(i + vec2(0.0, 1.0));
      float d = hash21(i + vec2(1.0, 1.0));
      return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
    }

    float fbm(vec2 p) {
      float v = 0.0;
      float amp = 0.52;
      mat2 rot = mat2(0.80, 0.60, -0.60, 0.80);
      for (int i = 0; i < 5; i++) {
        v += amp * vnoise(p);
        p = rot * p * 2.03 + vec2(1.7, 9.2);
        amp *= 0.5;
      }
      return v;
    }

    vec3 palette(float t, float phase) {
      float x = clamp(t, 0.0, 1.0);
      vec3 c0 = mix(uBase, uMid, smoothstep(0.0, 0.32, x));
      vec3 c1 = mix(c0, uAccent, smoothstep(0.24, 0.68, x));
      vec3 c2 = mix(c1, uHighlight, smoothstep(0.62, 0.94, x));
      float shimmer = 0.5 + 0.5 * sin(phase * 1.45 + uTime * (0.55 + uEnergy * 0.5));
      vec3 iridescent = mix(c2, mix(uSecondary, uHighlight, 0.45), shimmer * (0.18 + uEnergy * 0.14) * smoothstep(0.2, 0.9, x));
      return iridescent;
    }

    void main() {
      vec2 p = (vUv - 0.5) * vec2(uRes.x / max(uRes.y, 1.0), 1.0);
      float zScale = max(0.35, uZoom) * max(0.35, uZoom);
      float liveBoost = 1.0 + uEnergy * 0.32;
      float tLive = uTime * (1.0 + uEnergy * 0.55);

      // ── Mode 5: Aurora Silk (Domain-warped FBM liquid curtains) ────────────
      if (uMode == 5) {
        vec2 uv = p * (1.55 / max(0.5, uZoom));
        vec2 q = vec2(
          fbm(uv + vec2(tLive * 0.08, -tLive * 0.05)),
          fbm(uv + vec2(5.2, 1.3) + vec2(-tLive * 0.06, tLive * 0.07))
        );
        vec2 r = vec2(
          fbm(uv + 2.6 * q + vec2(1.7, 9.2) + 0.14 * tLive),
          fbm(uv + 2.4 * q + vec2(8.3, 2.8) - 0.11 * tLive)
        );
        float f = fbm(uv + 2.2 * r);
        float ribbon = smoothstep(0.28, 0.85, f);
        float crest = exp(-abs(f - 0.62) * 10.0) * (0.45 + uEnergy * 0.35);
        vec3 col = mix(uBase, uMid, smoothstep(0.0, 0.55, length(q)));
        col = mix(col, uSecondary, smoothstep(0.25, 0.85, r.x) * 0.55);
        col = mix(col, uAccent, ribbon * 0.72);
        col += uHighlight * crest;
        gl_FragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
      }

      // ── Mode 6: Liquid Caustics (Crisp refractive Voronoi underwater light webs)
      if (uMode == 6) {
        vec2 uv = p * (4.6 / max(0.5, uZoom));
        vec2 warp = vec2(
          sin(uv.y * 1.4 + tLive * 0.45) * 0.28,
          cos(uv.x * 1.4 - tLive * 0.38) * 0.28
        );
        vec2 q = uv + warp;
        vec2 iCell = floor(q);
        vec2 fCell = fract(q);
        float f1 = 8.0;
        float f2 = 8.0;
        for (int dy = -1; dy <= 1; dy++) {
          for (int dx = -1; dx <= 1; dx++) {
            vec2 g = vec2(float(dx), float(dy));
            vec2 id = iCell + g;
            float r1 = hash21(id);
            float r2 = hash21(id + vec2(31.7, 17.3));
            vec2 pt = 0.5 + 0.42 * sin(tLive * (0.45 + r1 * 0.4) + 6.28318 * vec2(r1, r2));
            float d = length(g + pt - fCell);
            if (d < f1) { f2 = f1; f1 = d; }
            else if (d < f2) { f2 = d; }
          }
        }
        float edge = clamp(1.0 - (f2 - f1) * 3.4, 0.0, 1.0);
        float web = pow(edge, 3.2);
        float glow = pow(edge, 1.4) * 0.55;
        vec3 col = mix(uBase, uMid, 0.35 + glow * 0.65);
        col = mix(col, mix(uAccent, uSecondary, 0.45 + 0.35 * sin(q.x * 0.7 + tLive * 0.2)), glow);
        col += uHighlight * web * (0.95 + uEnergy * 0.45);
        gl_FragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
      }

      // ── Mode 7: Orbital Mercury (Smooth 6-orb metaball liquid field) ───────
      if (uMode == 7) {
        vec2 uv = p * (1.7 / max(0.5, uZoom));
        float field = 0.0;
        vec3 tintSum = vec3(0.0);
        for (int k = 0; k < 6; k++) {
          float fk = float(k);
          float ang = tLive * (0.28 + fk * 0.06) + fk * 1.15;
          vec2 pos = vec2(
            sin(ang * 1.1 + fk) * (0.48 + 0.14 * sin(tLive * 0.2 + fk)),
            cos(ang * 0.85 - fk * 0.7) * (0.44 + 0.12 * cos(tLive * 0.23 + fk))
          );
          float d2 = dot(uv - pos, uv - pos) + 0.025;
          float w = (0.048 + 0.009 * sin(fk * 2.0 + tLive)) / d2;
          field += w;
          vec3 orbCol = (mod(fk, 2.0) < 0.5) ? uAccent : uSecondary;
          tintSum += orbCol * w;
        }
        vec3 avgTint = tintSum / max(field, 0.001);
        float body = smoothstep(0.75, 1.45, field);
        float rim = exp(-abs(field - 1.15) * 4.5) * (0.65 + uEnergy * 0.35);
        float aura = smoothstep(0.18, 0.9, field) * 0.45;
        vec3 col = mix(uBase, uMid, aura);
        col = mix(col, mix(uMid, avgTint, 0.72), body);
        col += uHighlight * rim;
        gl_FragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
      }

      // ── Mode 8: Starlight Nebula (Volumetric cosmic dust + twinkling stars) ─
      if (uMode == 8) {
        vec2 uv = p * (2.1 / max(0.5, uZoom));
        float n1 = fbm(uv + vec2(tLive * 0.03, -tLive * 0.02));
        float n2 = fbm(uv * 1.9 - vec2(tLive * 0.04, tLive * 0.025) + n1 * 1.4);
        float cloud = smoothstep(0.26, 0.84, n1 * 0.55 + n2 * 0.55);
        vec3 col = mix(uBase, uMid, smoothstep(0.15, 0.75, n1));
        col = mix(col, uSecondary, smoothstep(0.35, 0.85, n2) * 0.55);
        col = mix(col, uAccent, cloud * 0.52);
        col += uHighlight * pow(cloud, 3.0) * (0.35 + uEnergy * 0.35);
        // Crisp 2-layer twinkling starfield
        for (int layer = 0; layer < 2; layer++) {
          float sc = (layer == 0) ? 26.0 : 52.0;
          vec2 gv = fract(vUv * sc) - 0.5;
          vec2 id = floor(vUv * sc) + float(layer) * 71.0;
          float rnd = hash21(id);
          if (rnd > 0.84) {
            vec2 off = vec2(hash21(id + 3.1) - 0.5, hash21(id + 7.7) - 0.5) * 0.65;
            float d = length(gv - off);
            float tw = 0.55 + 0.45 * sin(tLive * (1.8 + rnd * 3.0) + rnd * 20.0);
            float star = exp(-d * (layer == 0 ? 22.0 : 30.0)) * tw * liveBoost;
            col += mix(uHighlight, vec3(1.0), 0.5) * star;
          }
        }
        gl_FragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
      }

      // ── Modes 0..4: Interactive Sculptable Fractals ────────────────────────
      float breath = 1.0 + (0.055 + uEnergy * 0.04) * sin(tLive * 0.35);

      if (uMode == 4) {
        float viewH = 2.65 / (zScale * breath);
        vec2 center = (uUseCenter > 0.5) ? uCenter : vec2(0.0);
        vec2 z = center + p * viewH;
        float rot = tLive * 0.16;
        vec2 cRoot = vec2(cos(rot), sin(rot));
        vec2 r0 = vec2(cos(rot / 3.0), sin(rot / 3.0));
        vec2 r1 = vec2(cos((rot + 6.2831853) / 3.0), sin((rot + 6.2831853) / 3.0));
        vec2 r2 = vec2(cos((rot + 12.5663706) / 3.0), sin((rot + 12.5663706) / 3.0));

        float it = 0.0;
        int basin = 0;
        for (int i = 0; i < 42; i++) {
          vec2 z2 = vec2(z.x * z.x - z.y * z.y, 2.0 * z.x * z.y);
          vec2 z3 = vec2(z2.x * z.x - z2.y * z.y, z2.x * z.y + z2.y * z.x);
          vec2 f = z3 - cRoot;
          vec2 df = 3.0 * z2;
          float d = dot(df, df) + 1e-8;
          vec2 stepZ = vec2(f.x * df.x + f.y * df.y, f.y * df.x - f.x * df.y) / d;
          z -= stepZ;
          it = float(i);
          if (dot(z - r0, z - r0) < 1e-4) { basin = 0; break; }
          if (dot(z - r1, z - r1) < 1e-4) { basin = 1; break; }
          if (dot(z - r2, z - r2) < 1e-4) { basin = 2; break; }
        }
        float smoothT = pow(1.0 - it / 42.0, 1.35);
        vec3 bCol = (basin == 0) ? uAccent : (basin == 1) ? uSecondary : mix(uMid, uHighlight, 0.55);
        float ridge = exp(-abs(smoothT - 0.52) * 8.0) * (0.25 + uEnergy * 0.25);
        vec3 col = mix(uBase, bCol, smoothT * 0.88) + uHighlight * ridge;
        gl_FragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
      }

      vec2 z = vec2(0.0);
      vec2 c = vec2(0.0);
      float maxIter = 128.0;

      if (uMode == 0) {
        float viewH = 0.22 / (zScale * breath);
        vec2 center = (uUseCenter > 0.5) ? uCenter : vec2(-0.743643887, 0.131825904);
        c = center + p * viewH;
        z = vec2(0.0);
        maxIter = 148.0;
      } else if (uMode == 1) {
        float viewH = 2.75 / (zScale * breath);
        vec2 center = (uUseCenter > 0.5) ? uCenter : vec2(0.0);
        z = center + p * viewH;
        float a = tLive * 0.28;
        vec2 autoC = vec2(-0.742 + 0.042 * cos(a), 0.184 + 0.046 * sin(a * 0.83));
        c = (uUseJuliaC > 0.5) ? (uJuliaC + vec2(0.012 * cos(a), 0.012 * sin(a * 0.9))) : autoC;
        maxIter = 132.0;
      } else if (uMode == 2) {
        // Burning Ship framing presets: 0 full ship, 1 hull, 2 flame tip.
        // Centers and heights come from the set extent (x about -2 to 0.3,
        // y about -1.2 to 0.45). An explicit sculpt center still wins.
        vec2 baseCenter = vec2(-0.85, -0.40);
        float baseH = 1.9;
        if (uBurningPreset > 1.5) { baseCenter = vec2(0.08, 0.05); baseH = 0.60; }
        else if (uBurningPreset > 0.5) { baseCenter = vec2(-0.70, -0.30); baseH = 1.05; }
        vec2 center = (uUseCenter > 0.5) ? uCenter : baseCenter;
        if (uBurningDrift > 0.5) {
          // Slow idle drift, scaled to the frame so it never leaves the ship.
          center += vec2(sin(tLive * 0.11), cos(tLive * 0.073)) * baseH * 0.035;
        }
        float viewH = baseH / (zScale * breath);
        c = center + vec2(p.x, -p.y) * viewH;
        z = vec2(0.0);
        maxIter = 148.0;
      } else {
        float viewH = 2.95 / (zScale * breath);
        vec2 center = (uUseCenter > 0.5) ? uCenter : vec2(-0.18, 0.0);
        float ang = tLive * 0.07;
        mat2 R = mat2(cos(ang), -sin(ang), sin(ang), cos(ang));
        c = center + (R * p) * viewH;
        z = vec2(0.0);
        maxIter = 116.0;
      }

      float iter = 0.0;
      float mag2 = 0.0;
      float minTrap = 1e6;
      bool escaped = false;

      for (int i = 0; i < 148; i++) {
        if (float(i) >= maxIter) break;
        if (uMode == 2) z = abs(z);
        else if (uMode == 3) z.y = -z.y;
        z = vec2(z.x * z.x - z.y * z.y, 2.0 * z.x * z.y) + c;
        mag2 = dot(z, z);
        minTrap = min(minTrap, abs(z.y) + abs(z.x) * 0.35);
        iter = float(i) + 1.0;
        if (mag2 > 256.0) { escaped = true; break; }
      }

      if (!escaped) {
        float core = exp(-minTrap * 3.8) * (0.24 + uEnergy * 0.14);
        gl_FragColor = vec4(mix(uBase, uMid, core), 1.0);
      } else {
        float logZn = log(mag2) * 0.5;
        float nu = log(max(logZn / log(2.0), 1e-6)) / log(2.0);
        float mu = max(0.0, iter + 1.0 - nu);
        float t = 1.0 - exp(-mu * 0.045);
        float filament = exp(-minTrap * 6.0) * (0.32 + uEnergy * 0.28);
        vec3 col = palette(t, mu * 0.42);
        col += uHighlight * filament * smoothstep(0.08, 0.7, t);
        float wave = 0.94 + 0.06 * sin(mu * 0.95 - tLive * 0.7);
        gl_FragColor = vec4(clamp(col * wave * (1.0 + uEnergy * 0.08), 0.0, 1.0), 1.0);
      }
    }
  `;

  let sharedGL = null;
  let glUnavailable = false;

  function initSharedGL() {
    if (sharedGL) return sharedGL;
    if (glUnavailable) return null;
    try {
      const canvas = document.createElement('canvas');
      const gl = canvas.getContext('webgl', {
        alpha: false, antialias: true, depth: false, stencil: false,
        preserveDrawingBuffer: true, powerPreference: 'high-performance',
      });
      if (!gl) { glUnavailable = true; return null; }

      const compile = (type, src) => {
        const sh = gl.createShader(type);
        gl.shaderSource(sh, src);
        gl.compileShader(sh);
        if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) { gl.deleteShader(sh); return null; }
        return sh;
      };
      const vs = compile(gl.VERTEX_SHADER, VERT_SRC);
      const fs = compile(gl.FRAGMENT_SHADER, FRAG_SRC);
      if (!vs || !fs) { glUnavailable = true; return null; }

      const prog = gl.createProgram();
      gl.attachShader(prog, vs);
      gl.attachShader(prog, fs);
      gl.linkProgram(prog);
      if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) { glUnavailable = true; return null; }

      const buf = gl.createBuffer();
      gl.bindBuffer(gl.ARRAY_BUFFER, buf);
      gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
      const aPos = gl.getAttribLocation(prog, 'aPos');
      gl.enableVertexAttribArray(aPos);
      gl.vertexAttribPointer(aPos, 2, gl.FLOAT, false, 0, 0);

      sharedGL = {
        canvas, gl, prog,
        uRes: gl.getUniformLocation(prog, 'uRes'),
        uTime: gl.getUniformLocation(prog, 'uTime'),
        uZoom: gl.getUniformLocation(prog, 'uZoom'),
        uEnergy: gl.getUniformLocation(prog, 'uEnergy'),
        uMode: gl.getUniformLocation(prog, 'uMode'),
        uCenter: gl.getUniformLocation(prog, 'uCenter'),
        uUseCenter: gl.getUniformLocation(prog, 'uUseCenter'),
        uJuliaC: gl.getUniformLocation(prog, 'uJuliaC'),
        uUseJuliaC: gl.getUniformLocation(prog, 'uUseJuliaC'),
        uBurningPreset: gl.getUniformLocation(prog, 'uBurningPreset'),
        uBurningDrift: gl.getUniformLocation(prog, 'uBurningDrift'),
        uBase: gl.getUniformLocation(prog, 'uBase'),
        uMid: gl.getUniformLocation(prog, 'uMid'),
        uAccent: gl.getUniformLocation(prog, 'uAccent'),
        uHighlight: gl.getUniformLocation(prog, 'uHighlight'),
        uSecondary: gl.getUniformLocation(prog, 'uSecondary'),
      };
      return sharedGL;
    } catch {
      glUnavailable = true;
      return null;
    }
  }

  function renderGLMode(kind, doc, motifHex, stopHexes, scale, w, h, timeSec, energy) {
    const s = initSharedGL();
    if (!s) return null;
    const mode = GL_MODE[kind];
    if (mode === undefined) return null;

    const maxEdge = 1920;
    const f = Math.min(1, maxEdge / Math.max(1, Math.max(w, h)));
    const rw = Math.max(64, Math.round(w * f));
    const rh = Math.max(48, Math.round(h * f));
    if (s.canvas.width !== rw || s.canvas.height !== rh) {
      s.canvas.width = rw;
      s.canvas.height = rh;
    }

    const { gl } = s;
    const pal = buildPaletteVectors(doc, motifHex, stopHexes);
    const bg = (doc && doc.background) || {};
    const hasCenter = Array.isArray(bg.fractalCenter) && bg.fractalCenter.length === 2;
    const hasJulia = Array.isArray(bg.juliaC) && bg.juliaC.length === 2;

    gl.viewport(0, 0, rw, rh);
    gl.useProgram(s.prog);
    gl.uniform2f(s.uRes, rw, rh);
    gl.uniform1f(s.uTime, timeSec || 0);
    gl.uniform1f(s.uZoom, Math.max(0.35, Math.min(16.0, Number(scale) || 1)));
    gl.uniform1f(s.uEnergy, Math.max(0, Math.min(1, Number(energy) || 0)));
    gl.uniform1i(s.uMode, mode);
    gl.uniform2f(s.uCenter, hasCenter ? Number(bg.fractalCenter[0]) : 0, hasCenter ? Number(bg.fractalCenter[1]) : 0);
    gl.uniform1f(s.uUseCenter, hasCenter ? 1.0 : 0.0);
    gl.uniform2f(s.uJuliaC, hasJulia ? Number(bg.juliaC[0]) : -0.742, hasJulia ? Number(bg.juliaC[1]) : 0.184);
    gl.uniform1f(s.uUseJuliaC, hasJulia ? 1.0 : 0.0);
    // Burning Ship presets: full (0), hull (1), flame tip (2). Drift on by default.
    const burningPreset = kind === 'burningShip' ? (bg.fractalPreset === 'hull' ? 1 : bg.fractalPreset === 'flame' ? 2 : 0) : 0;
    gl.uniform1f(s.uBurningPreset, burningPreset);
    gl.uniform1f(s.uBurningDrift, kind === 'burningShip' && bg.fractalDrift !== false ? 1.0 : 0.0);
    gl.uniform3fv(s.uBase, pal.base);
    gl.uniform3fv(s.uMid, pal.mid);
    gl.uniform3fv(s.uAccent, pal.accent);
    gl.uniform3fv(s.uHighlight, pal.highlight);
    gl.uniform3fv(s.uSecondary, pal.secondary);
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    return s.canvas;
  }

  // ── Full-Retina Geometric Fractals (Animated + Multi-layer Glow) ───────────
  function drawGeometricFractal(ctx, kind, doc, motifHex, stopHexes, scale, w, h, timeSec, energy) {
    const s = Math.max(0.45, Math.min(2.5, Number(scale) || 1));
    const t = (timeSec || 0) * (1 + (energy || 0) * 0.55);
    const pal = buildPaletteVectors(doc, motifHex, stopHexes);
    const alpha = Math.max(0.18, Math.min(1, (pal.motifAlpha > 0.02 ? Math.min(1, pal.motifAlpha * 2.2) : 0.6) * (1 + (energy || 0) * 0.22)));
    const rgbCss = (v, a) => `rgba(${Math.round(v[0] * 255)},${Math.round(v[1] * 255)},${Math.round(v[2] * 255)},${Math.min(1, a * alpha).toFixed(3)})`;

    ctx.save();
    if (kind === 'barnsley') {
      let x = 0, y = 0;
      const pts = Math.min(34000, Math.max(10000, Math.round((w * h) * 0.14)));
      const sc = Math.min(w, h) * 0.088 * s;
      const sway = Math.sin(t * 0.85) * 0.035;
      const dotSz = Math.max(1.0, Math.min(2.1, Math.min(w, h) / 260));
      for (let i = 0; i < pts; i++) {
        const r = det(i + 17);
        let nx, ny;
        if (r < 0.01) { nx = 0; ny = 0.16 * y; }
        else if (r < 0.86) { nx = 0.85 * x + 0.04 * y; ny = -0.04 * x + 0.85 * y + 1.6; }
        else if (r < 0.93) { nx = 0.20 * x - 0.26 * y; ny = 0.23 * x + 0.22 * y + 1.6; }
        else { nx = -0.15 * x + 0.28 * y; ny = 0.26 * x + 0.24 * y + 0.44; }
        x = nx; y = ny;
        const px = w * 0.51 + (x + sway * y * y * 0.14) * sc;
        const py = h * 0.94 - y * sc;
        const k = Math.min(1, Math.max(0, y / 10));
        ctx.fillStyle = rgbCss(k > 0.65 ? pal.highlight : pal.accent, 0.35 + k * 0.55);
        ctx.fillRect(px, py, dotSz, dotSz);
      }
    } else if (kind === 'sierpinski') {
      const pulse = 1 + 0.025 * Math.sin(t * 0.7);
      const size = Math.min(w, h) * 0.82 * s * pulse;
      const cx = w * 0.5, cy = h * 0.55;
      const triH = size * 0.866;
      const depth = Math.min(w, h) > 220 ? 6 : 5;
      const drawTri = (x1, y1, x2, y2, x3, y3, d) => {
        if (d <= 0) {
          ctx.beginPath(); ctx.moveTo(x1, y1); ctx.lineTo(x2, y2); ctx.lineTo(x3, y3); ctx.closePath();
          ctx.fill(); ctx.stroke(); return;
        }
        const m12x = (x1 + x2) * 0.5, m12y = (y1 + y2) * 0.5;
        const m23x = (x2 + x3) * 0.5, m23y = (y2 + y3) * 0.5;
        const m31x = (x3 + x1) * 0.5, m31y = (y3 + y1) * 0.5;
        drawTri(x1, y1, m12x, m12y, m31x, m31y, d - 1);
        drawTri(m12x, m12y, x2, y2, m23x, m23y, d - 1);
        drawTri(m31x, m31y, m23x, m23y, x3, y3, d - 1);
      };
      ctx.fillStyle = rgbCss(pal.accent, 0.28);
      ctx.strokeStyle = rgbCss(pal.highlight, 0.78);
      ctx.lineWidth = Math.max(0.7, Math.min(w, h) / 480);
      drawTri(cx, cy - triH * 0.58, cx - size * 0.5, cy + triH * 0.42, cx + size * 0.5, cy + triH * 0.42, depth);
    } else if (kind === 'koch') {
      const cx = w * 0.5, cy = h * 0.5;
      const buildKoch = (rad, rot, iters) => {
        let pts = [0, 1, 2].map((i) => {
          const a = (i * 2 * Math.PI) / 3 - Math.PI / 2 + rot;
          return [cx + Math.cos(a) * rad, cy + Math.sin(a) * rad];
        });
        for (let iter = 0; iter < iters; iter++) {
          const next = [];
          for (let i = 0; i < pts.length; i++) {
            const p1 = pts[i], p2 = pts[(i + 1) % pts.length];
            const dx = (p2[0] - p1[0]) / 3, dy = (p2[1] - p1[1]) / 3;
            const a = [p1[0] + dx, p1[1] + dy];
            const b = [p1[0] + dx * 2, p1[1] + dy * 2];
            const peak = [a[0] + dx * 0.5 + dy * 0.866025, a[1] + dy * 0.5 - dx * 0.866025];
            next.push(p1, a, peak, b);
          }
          pts = next;
        }
        return pts;
      };
      const baseR = Math.min(w, h) * 0.39 * s;
      const tiers = [
        { rad: baseR, rot: t * 0.06, iters: 4, fill: 0.22, stroke: 0.85, col: pal.highlight },
        { rad: baseR * 0.62, rot: -t * 0.09 + Math.PI / 3, iters: 3, fill: 0.16, stroke: 0.65, col: pal.accent },
        { rad: baseR * 0.30, rot: t * 0.12, iters: 3, fill: 0.20, stroke: 0.72, col: pal.secondary },
      ];
      for (const tier of tiers) {
        const pts = buildKoch(tier.rad, tier.rot, tier.iters);
        ctx.beginPath();
        pts.forEach((p, idx) => (idx === 0 ? ctx.moveTo(p[0], p[1]) : ctx.lineTo(p[0], p[1])));
        ctx.closePath();
        ctx.fillStyle = rgbCss(tier.col, tier.fill); ctx.fill();
        ctx.strokeStyle = rgbCss(tier.col, tier.stroke);
        ctx.lineWidth = Math.max(1.0, Math.min(w, h) / 360); ctx.stroke();
      }
    } else if (kind === 'fractalTree') {
      const maxDepth = Math.min(w, h) > 220 ? 10 : 8;
      const wind = Math.sin(t * 0.9) * 0.055;
      const branch = (x, y, len, ang, depth) => {
        if (depth <= 0 || len < 1.5) return;
        const x2 = x + Math.cos(ang) * len, y2 = y + Math.sin(ang) * len;
        const prog = 1 - depth / maxDepth;
        ctx.beginPath(); ctx.moveTo(x, y); ctx.lineTo(x2, y2);
        ctx.strokeStyle = rgbCss(prog > 0.6 ? pal.highlight : pal.accent, 0.38 + prog * 0.56);
        ctx.lineWidth = Math.max(0.75, depth * (Math.min(w, h) / 420));
        ctx.lineCap = 'round'; ctx.stroke();
        if (depth <= 2) {
          ctx.beginPath(); ctx.arc(x2, y2, Math.max(1.4, Math.min(w, h) / 220), 0, Math.PI * 2);
          ctx.fillStyle = rgbCss(pal.highlight, 0.45); ctx.fill();
        }
        const sway = wind * (1.2 - depth / maxDepth);
        branch(x2, y2, len * 0.73, ang - 0.39 + sway, depth - 1);
        branch(x2, y2, len * 0.73, ang + 0.35 + sway, depth - 1);
      };
      branch(w * 0.5, h * 0.96, Math.min(w, h) * 0.25 * s, -Math.PI / 2, maxDepth);
    } else if (kind === 'apollonian') {
      const rot = t * 0.06;
      const maxDepth = Math.min(w, h) > 220 ? 5 : 4;
      const drawGasket = (cx, cy, r, depth) => {
        if (depth <= 0 || r < 2.0) return;
        const k = 1 - depth / maxDepth;
        ctx.beginPath(); ctx.arc(cx, cy, r, 0, Math.PI * 2);
        ctx.fillStyle = rgbCss(k > 0.5 ? pal.secondary : pal.accent, 0.12 + k * 0.10); ctx.fill();
        ctx.strokeStyle = rgbCss(k > 0.5 ? pal.highlight : pal.accent, 0.45 + k * 0.45);
        ctx.lineWidth = Math.max(0.75, depth * (Math.min(w, h) / 600)); ctx.stroke();
        const subR = r * 0.4641, dist = r - subR;
        for (let i = 0; i < 3; i++) {
          const a = (i * 2 * Math.PI) / 3 - Math.PI / 2 + rot * (depth % 2 ? 1 : -1);
          drawGasket(cx + Math.cos(a) * dist, cy + Math.sin(a) * dist, subR, depth - 1);
        }
        drawGasket(cx, cy, r * 0.1547, depth - 1);
      };
      drawGasket(w * 0.5, h * 0.5, Math.min(w, h) * 0.44 * s, maxDepth);
    }
    ctx.restore();
  }

  // ── Classic Patterns 2.0 (17 procedural backdrops) ─────────────────────────
  // Each pattern is a painter in CLASSIC_PAINTERS, keyed by the id a theme stores in
  // background.pattern. They draw in CSS pixels, scale their detail count to the canvas
  // area so a thumbnail and a full window both look composed, and batch their shapes into
  // as few fills and strokes as they can, because the backdrop repaints every frame.
  const TAU = Math.PI * 2;
  const clampNum = (v, lo, hi) => Math.max(lo, Math.min(hi, v));

  function hash2(ix, iy) {
    const x = Math.sin(ix * 127.1 + iy * 311.7) * 43758.5453;
    return x - Math.floor(x);
  }
  function vnoise(x, y) {
    const ix = Math.floor(x), iy = Math.floor(y);
    const fx = x - ix, fy = y - iy;
    const ux = fx * fx * (3 - 2 * fx), uy = fy * fy * (3 - 2 * fy);
    const a = hash2(ix, iy), b = hash2(ix + 1, iy), c = hash2(ix, iy + 1), d = hash2(ix + 1, iy + 1);
    return a + (b - a) * ux + (c - a) * uy + (a - b - c + d) * ux * uy;
  }
  function fbm2(x, y) {
    return vnoise(x, y) * 0.68 + vnoise(x * 2.07 + 13.1, y * 2.07 - 7.9) * 0.32;
  }
  // A field that changes shape in place instead of scrolling: two noise sheets sliding in
  // opposite directions. Values sit around 0.5, mostly inside 0.25 to 0.75.
  function flowField(x, y, t) {
    return 0.5 * (fbm2(x + t, y + t * 0.37) + fbm2(x - t + 41.3, y - t * 0.61 + 17.9));
  }
  function mulberry32(seed) {
    let a = seed >>> 0;
    return () => {
      a = (a + 0x6D2B79F5) >>> 0;
      let r = Math.imul(a ^ (a >>> 15), 1 | a);
      r = (r + Math.imul(r ^ (r >>> 7), 61 | r)) ^ r;
      return ((r ^ (r >>> 14)) >>> 0) / 4294967296;
    };
  }

  let scratchField = new Float32Array(0);
  const crossX = [0, 0, 0, 0], crossY = [0, 0, 0, 0];

  // Circuit board layouts are routed once per grid size and reused every frame.
  const CIRCUIT_CACHE_MAX = 4;
  const circuitCache = new Map();
  function circuitLayout(cols, rows) {
    const key = `${cols}x${rows}`;
    const hit = circuitCache.get(key);
    if (hit) return hit;
    const rnd = mulberry32(cols * 7919 + rows * 104729);
    const used = new Uint8Array(cols * rows);
    const diag = new Uint8Array(cols * rows);
    const at = (x, y) => y * cols + x;
    const inb = (x, y) => x >= 0 && y >= 0 && x < cols && y < rows;
    const DX = [1, 1, 0, -1, -1, -1, 0, 1], DY = [0, 1, 1, 1, 0, -1, -1, -1];
    const chips = [], traces = [], pinStarts = [];

    const chipCount = clampNum(Math.round((cols * rows) / 380), 1, 10);
    for (let c = 0, tries = 0; c < chipCount && tries < 90; tries++) {
      const cw = 3 + Math.floor(rnd() * 3), ch = 2 + Math.floor(rnd() * 2);
      const roomX = cols - cw - 4, roomY = rows - ch - 4;
      if (roomX <= 0 || roomY <= 0) break;
      const x = 2 + Math.floor(rnd() * roomX), y = 2 + Math.floor(rnd() * roomY);
      let free = true;
      for (let j = y - 1; j <= y + ch + 1 && free; j++) {
        for (let i = x - 1; i <= x + cw + 1; i++) if (used[at(i, j)]) { free = false; break; }
      }
      if (!free) continue;
      for (let j = y; j <= y + ch; j++) for (let i = x; i <= x + cw; i++) used[at(i, j)] = 1;
      chips.push({ x, y, w: cw, h: ch });
      for (let i = x; i <= x + cw; i++) { pinStarts.push([i, y, 6]); pinStarts.push([i, y + ch, 2]); }
      c++;
    }

    const walk = (pts, x, y, dir, maxLen) => {
      let straight = 0;
      for (let n = 0; n < maxLen; n++) {
        let want = dir;
        if (straight >= 2 && rnd() < 0.3) want = (dir + (rnd() < 0.5 ? 1 : 7)) % 8;
        const cands = [want, dir, (dir + 1) % 8, (dir + 7) % 8];
        let moved = false;
        for (let q = 0; q < cands.length; q++) {
          const cand = cands[q];
          const nx = x + DX[cand], ny = y + DY[cand];
          if (!inb(nx, ny) || used[at(nx, ny)]) continue;
          if (DX[cand] && DY[cand]) {
            const ci = at(Math.min(x, nx), Math.min(y, ny));
            if (diag[ci]) continue;
            diag[ci] = 1;
          }
          straight = cand === dir ? straight + 1 : 0;
          used[at(nx, ny)] = 1;
          x = nx; y = ny; dir = cand;
          pts.push(x, y);
          moved = true;
          break;
        }
        if (!moved) break;
      }
    };
    const finish = (pts, pin) => {
      if (pts.length < 6) return;
      const len = [0];
      for (let i = 2; i < pts.length; i += 2) {
        len.push(len[len.length - 1] + Math.hypot(pts[i] - pts[i - 2], pts[i + 1] - pts[i - 1]));
      }
      traces.push({ pts, len, total: len[len.length - 1], pin });
    };

    for (const [px, py, dir] of pinStarts) {
      const nx = px + DX[dir], ny = py + DY[dir];
      if (!inb(nx, ny) || used[at(nx, ny)]) continue;
      used[at(nx, ny)] = 1;
      const pts = [px, py, nx, ny];
      walk(pts, nx, ny, dir, 3 + Math.floor(rnd() * 11));
      finish(pts, true);
    }
    const freeCount = clampNum(Math.round(cols * rows * 0.07), 8, 220);
    for (let i = 0, tries = 0; i < freeCount && tries < freeCount * 4; tries++) {
      const x = Math.floor(rnd() * cols), y = Math.floor(rnd() * rows);
      if (used[at(x, y)]) continue;
      used[at(x, y)] = 1;
      const pts = [x, y];
      walk(pts, x, y, Math.floor(rnd() * 4) * 2, 4 + Math.floor(rnd() * 12));
      finish(pts, false);
      i++;
    }

    const layout = { chips, traces };
    if (circuitCache.size >= CIRCUIT_CACHE_MAX) circuitCache.delete(circuitCache.keys().next().value);
    circuitCache.set(key, layout);
    return layout;
  }

  // Falling petals and leaves share their flight: three depths, a tumble around the long
  // axis, a sway, and a steady wind, so near ones cross the window faster than far ones.
  function drawFallers(p, kind) {
    const { ctx, w, h, s, t, ink, inkSec } = p;
    const isPetal = kind === 'petals';
    const n = Math.round(clampNum((w * h) / 11000, 18, 84));
    for (let i = 0; i < n; i++) {
      const depth = 0.35 + 0.65 * (i / Math.max(1, n - 1));
      const r = (isPetal ? 12 : 16) * s * depth;
      const spanY = h + r * 4, spanX = w + r * 4;
      const fall = (9 + det(i * 5 + 4) * 9) * depth;
      const y = ((det(i * 5 + 2) * spanY + t * fall) % spanY) - r * 2;
      const x = ((det(i * 5 + 1) * spanX + t * 6 * depth + Math.sin(t * 0.55 + i * 1.9) * 16 * depth + spanX) % spanX) - r * 2;
      const ang = det(i * 5 + 3) * TAU + t * (0.2 + det(i * 5 + 6) * 0.45) * (i % 2 ? 1 : -1);
      const flip = Math.cos(t * (0.6 + det(i * 5 + 7) * 0.9) + i * 2.3);
      const outline = new Path2D(), detail = new Path2D();
      if (isPetal) {
        outline.moveTo(-r, 0);
        outline.bezierCurveTo(-r * 0.3, -r * 0.85, r * 0.75, -r * 0.7, r, -r * 0.16);
        outline.lineTo(r * 0.76, 0);
        outline.lineTo(r, r * 0.16);
        outline.bezierCurveTo(r * 0.75, r * 0.7, -r * 0.3, r * 0.85, -r, 0);
        outline.closePath();
        detail.moveTo(-r * 0.8, 0); detail.lineTo(r * 0.45, 0);
      } else {
        outline.moveTo(-r, 0);
        outline.bezierCurveTo(-r * 0.55, -r * 0.62, r * 0.35, -r * 0.5, r, 0);
        outline.bezierCurveTo(r * 0.35, r * 0.5, -r * 0.55, r * 0.62, -r, 0);
        outline.closePath();
        detail.moveTo(-r * 1.32, r * 0.07); detail.lineTo(-r, 0); detail.lineTo(r * 0.9, 0);
        for (let v = 0; v < 3; v++) {
          const vx = r * (-0.52 + v * 0.4), reach = r * (0.36 - v * 0.07);
          detail.moveTo(vx, 0); detail.lineTo(vx + reach * 0.85, -reach);
          detail.moveTo(vx, 0); detail.lineTo(vx + reach * 0.85, reach);
        }
      }
      ctx.save();
      ctx.translate(x, y); ctx.rotate(ang); ctx.scale(1, 0.22 + 0.78 * Math.abs(flip));
      const tint = i % 4 === 0 ? inkSec : ink;
      ctx.fillStyle = tint((flip > 0 ? 0.26 : 0.15) * (0.5 + 0.7 * depth)); ctx.fill(outline);
      ctx.strokeStyle = tint(0.45 + 0.65 * depth); ctx.lineWidth = 0.6 + 0.5 * depth; ctx.stroke(outline);
      ctx.strokeStyle = tint(0.3 + 0.4 * depth); ctx.lineWidth = 0.6; ctx.stroke(detail);
      ctx.restore();
    }
  }

  // Most of a pattern does not move, and what does move often moves slowly. Painters put
  // that part on a per-canvas layer through p.still(key, draw): it is redrawn only when the
  // key, size, scale or ink changes, and copied in one blit on every other frame. The layer
  // is inked at the brightest the stream heartbeat can reach and blitted at the current
  // level, so a pulse never forces a redraw.
  const stillLayers = new WeakMap();
  function paintStill(p, key, draw) {
    const dest = p.ctx.canvas;
    const pw = dest.width, ph = dest.height, dpr = pw / p.w;
    const fullKey = `${p.kind}|${key}|${pw}x${ph}|${p.s}|${p.mRgb}|${p.sRgb}|${p.peakA.toFixed(3)}`;
    let entry = stillLayers.get(dest);
    if (!entry || entry.key !== fullKey) {
      const cv = (entry && entry.cv) || document.createElement('canvas');
      cv.width = pw; cv.height = ph;
      const c2 = cv.getContext('2d');
      if (!c2) { draw(p.ctx, p.ink, p.inkSec); return; }
      c2.scale(dpr, dpr);
      c2.lineCap = 'round'; c2.lineJoin = 'round';
      draw(c2, p.inkPeak, p.inkSecPeak);
      entry = { key: fullKey, cv };
      stillLayers.set(dest, entry);
    }
    p.ctx.save();
    p.ctx.setTransform(1, 0, 0, 1, 0, 0);
    p.ctx.globalAlpha = Math.min(1, p.baseA / p.peakA);
    p.ctx.drawImage(entry.cv, 0, 0);
    p.ctx.restore();
  }

  const CLASSIC_PAINTERS = {
    // Topographic map: real contour lines traced through a slowly shifting height field.
    contour(p) {
      const { w, h, s } = p;
      const tick = Math.floor(p.t * 10);
      p.still(`t${tick}`, (ctx, ink) => {
        const cell = clampNum(Math.min(w, h) / 36, 5, 18);
        const span = s * clampNum(Math.min(w, h) * 0.34, 70, 210);
        const cols = Math.ceil(w / cell) + 1, rows = Math.ceil(h / cell) + 1;
        if (scratchField.length < cols * rows) scratchField = new Float32Array(cols * rows);
        const f = scratchField, tt = (tick / 10) * 0.016;
        for (let j = 0, k = 0; j < rows; j++) {
          for (let i = 0; i < cols; i++, k++) f[k] = flowField((i * cell) / span, (j * cell) / span, tt);
        }
        const l0 = 0.26, dl = 0.035;
        const minor = new Path2D(), major = new Path2D();
        for (let j = 0; j < rows - 1; j++) {
          const y0 = j * cell, y1 = y0 + cell;
          for (let i = 0; i < cols - 1; i++) {
            const k = j * cols + i;
            const a = f[k], b = f[k + 1], d = f[k + cols], c = f[k + cols + 1];
            const lmax = Math.floor((Math.max(a, b, c, d) - l0) / dl);
            let li = Math.ceil((Math.min(a, b, c, d) - l0) / dl);
            if (li > lmax) continue;
            const x0 = i * cell, x1 = x0 + cell;
            for (; li <= lmax; li++) {
              const lv = l0 + li * dl;
              let n = 0;
              if ((a >= lv) !== (b >= lv)) { crossX[n] = x0 + (cell * (lv - a)) / (b - a); crossY[n++] = y0; }
              if ((b >= lv) !== (c >= lv)) { crossX[n] = x1; crossY[n++] = y0 + (cell * (lv - b)) / (c - b); }
              if ((d >= lv) !== (c >= lv)) { crossX[n] = x0 + (cell * (lv - d)) / (c - d); crossY[n++] = y1; }
              if ((a >= lv) !== (d >= lv)) { crossX[n] = x0; crossY[n++] = y0 + (cell * (lv - a)) / (d - a); }
              const path = ((li % 4) + 4) % 4 === 0 ? major : minor;
              if (n >= 2) { path.moveTo(crossX[0], crossY[0]); path.lineTo(crossX[1], crossY[1]); }
              if (n === 4) { path.moveTo(crossX[2], crossY[2]); path.lineTo(crossX[3], crossY[3]); }
            }
          }
        }
        ctx.strokeStyle = ink(0.6); ctx.lineWidth = 0.8; ctx.stroke(minor);
        ctx.strokeStyle = ink(1.3); ctx.lineWidth = 1.4; ctx.stroke(major);
      });
    },

    // Open water seen from above the deck: swells get taller, slower and brighter as they
    // come closer, each one shading the water behind it.
    waves({ ctx, w, h, s, t, ink, inkSec }) {
      const layers = 7;
      for (let i = 0; i < layers; i++) {
        const d = i / (layers - 1);
        const baseY = h * (0.16 + 0.8 * Math.pow(d, 1.25));
        const amp = (5 + 20 * d) * s, len = (90 + 170 * d) * s;
        const ph = t * (0.25 + 0.45 * d) + i * 1.7;
        ctx.beginPath();
        for (let x = -8; x <= w + 8; x += 6) {
          const u = (x / len) * TAU;
          const crest = Math.pow(0.5 + 0.5 * Math.sin(u * 0.5 + ph * 0.6 + i), 3);
          const y = baseY - amp * (0.55 * Math.sin(u + ph) + 0.9 * crest) + Math.sin(u * 3.1 - ph * 1.3) * amp * 0.08;
          if (x === -8) ctx.moveTo(x, y); else ctx.lineTo(x, y);
        }
        ctx.strokeStyle = (i % 3 === 1 ? inkSec : ink)(0.5 + 0.8 * d);
        ctx.lineWidth = 0.8 + 0.9 * d; ctx.stroke();
        const bandH = h * 0.2 + amp * 2;
        ctx.lineTo(w + 8, baseY + bandH); ctx.lineTo(-8, baseY + bandH); ctx.closePath();
        const grad = ctx.createLinearGradient(0, baseY - amp * 1.5, 0, baseY + bandH);
        grad.addColorStop(0, ink(0.06 + 0.2 * d)); grad.addColorStop(1, ink(0));
        ctx.fillStyle = grad; ctx.fill();
      }
    },

    // Honeycomb with a ripple of light travelling out from a wandering point.
    hex(p) {
      const { ctx, w, h, s, t, ink } = p;
      const rad = 22 * s, dx = rad * 1.5, dy = rad * Math.sqrt(3), hx = rad * 0.5, hy = dy * 0.5;
      const hexPath = (c, list, r) => {
        c.beginPath();
        for (let i = 0; i < list.length; i += 2) {
          const cx = list[i], cy = list[i + 1], rx = r * 0.5, ry = r * 0.866;
          c.moveTo(cx + r, cy); c.lineTo(cx + rx, cy + ry); c.lineTo(cx - rx, cy + ry);
          c.lineTo(cx - r, cy); c.lineTo(cx - rx, cy - ry); c.lineTo(cx + rx, cy - ry); c.closePath();
        }
      };
      const cellSeed = (col, row) => det(col * 31 + row * 17 + 7);
      p.still('comb', (c, inkS, inkSecS) => {
        const cores = [];
        c.beginPath();
        for (let col = -1; col * dx < w + rad; col++) {
          for (let row = -1; row * dy < h + dy; row++) {
            const cx = col * dx, cy = row * dy + ((col & 1) ? hy : 0);
            c.moveTo(cx + rad, cy); c.lineTo(cx + hx, cy + hy); c.lineTo(cx - hx, cy + hy); c.lineTo(cx - rad, cy);
            if (cellSeed(col, row) > 0.93) cores.push(cx, cy);
          }
        }
        c.strokeStyle = inkS(0.8); c.lineWidth = 1; c.stroke();
        if (cores.length) { hexPath(c, cores, rad * 0.46); c.strokeStyle = inkSecS(1.05); c.stroke(); }
      });
      const ox = w * (0.5 + 0.28 * Math.sin(t * 0.05)), oy = h * (0.5 + 0.3 * Math.cos(t * 0.037));
      const waveLen = 230 * s, B = 5;
      const lit = [[], [], [], [], []];
      for (let col = -1; col * dx < w + rad; col++) {
        for (let row = -1; row * dy < h + dy; row++) {
          const cx = col * dx, cy = row * dy + ((col & 1) ? hy : 0);
          const seed = cellSeed(col, row);
          const dist = Math.hypot(cx - ox, cy - oy);
          const ripple = Math.pow(Math.max(0, Math.sin((dist / waveLen) * TAU - t * 0.9)), 3) * Math.max(0, 1 - dist / (waveLen * 4));
          const glint = seed > 0.9 ? Math.pow(0.5 + 0.5 * Math.sin(t * 0.7 + seed * 40), 3) : 0;
          const g = Math.min(1, ripple * 0.9 + glint * 0.8);
          if (g > 0.06) lit[Math.min(B - 1, Math.floor(g * B))].push(cx, cy);
        }
      }
      for (let b = 0; b < B; b++) {
        if (!lit[b].length) continue;
        hexPath(ctx, lit[b], rad * 0.84);
        ctx.fillStyle = ink(0.1 + (0.55 * (b + 0.5)) / B); ctx.fill();
      }
    },

    // A routed board: chips, buses that bend at 45 degrees and never cross, vias, and
    // signals running along a third of the traces.
    circuit(p) {
      const { ctx, w, h, s, t, ink, inkSec } = p;
      const step = 26 * s;
      const cols = Math.max(6, Math.floor(w / step) + 1), rows = Math.max(5, Math.floor(h / step) + 1);
      const { chips, traces } = circuitLayout(cols, rows);
      const ox = (w - (cols - 1) * step) / 2, oy = (h - (rows - 1) * step) / 2;
      const X = (g) => ox + g * step, Y = (g) => oy + g * step;

      p.still('board', (ctx, ink) => {
        ctx.beginPath();
        for (const tr of traces) {
          ctx.moveTo(X(tr.pts[0]), Y(tr.pts[1]));
          for (let i = 2; i < tr.pts.length; i += 2) ctx.lineTo(X(tr.pts[i]), Y(tr.pts[i + 1]));
        }
        ctx.strokeStyle = ink(0.7); ctx.lineWidth = 1.2; ctx.stroke();

        const viaR = Math.max(2.2, 3 * Math.sqrt(s));
        ctx.beginPath();
        for (const tr of traces) {
          const ex = X(tr.pts[tr.pts.length - 2]), ey = Y(tr.pts[tr.pts.length - 1]);
          ctx.moveTo(ex + viaR, ey); ctx.arc(ex, ey, viaR, 0, TAU);
        }
        ctx.strokeStyle = ink(1.15); ctx.lineWidth = 1.2; ctx.stroke();
        ctx.beginPath();
        for (const tr of traces) {
          if (tr.pin) continue;
          const bx = X(tr.pts[0]), by = Y(tr.pts[1]);
          ctx.moveTo(bx + viaR * 0.75, by); ctx.arc(bx, by, viaR * 0.75, 0, TAU);
        }
        ctx.fillStyle = ink(1.05); ctx.fill();

        ctx.font = `${Math.round(clampNum(8 * s, 7, 12))}px ui-monospace, monospace`;
        ctx.textBaseline = 'middle'; ctx.textAlign = 'center';
        chips.forEach((chip, idx) => {
          const x = X(chip.x) - step * 0.3, y = Y(chip.y) + step * 0.22;
          const cw = chip.w * step + step * 0.6, ch = chip.h * step - step * 0.44;
          ctx.fillStyle = ink(0.2); ctx.fillRect(x, y, cw, ch);
          ctx.strokeStyle = ink(1.0); ctx.lineWidth = 1.1; ctx.strokeRect(x, y, cw, ch);
          ctx.beginPath(); ctx.arc(x + step * 0.3, y + ch - step * 0.26, Math.max(1.2, step * 0.07), 0, TAU);
          ctx.fillStyle = ink(1.2); ctx.fill();
          ctx.fillStyle = ink(0.95); ctx.fillText(`U${idx + 1}`, x + cw / 2, y + ch / 2);
        });
      });

      const pointAt = (tr, dist, out) => {
        let i = 1;
        while (i < tr.len.length - 1 && tr.len[i] < dist) i++;
        const l0 = tr.len[i - 1], segLen = tr.len[i] - l0 || 1, k = clampNum((dist - l0) / segLen, 0, 1);
        const ax = tr.pts[(i - 1) * 2], ay = tr.pts[(i - 1) * 2 + 1];
        out[0] = X(ax + (tr.pts[i * 2] - ax) * k); out[1] = Y(ay + (tr.pts[i * 2 + 1] - ay) * k); out[2] = i;
      };
      const tails = new Path2D(), heads = new Path2D(), a = [0, 0, 0], b = [0, 0, 0];
      for (let i = 0; i < traces.length; i += 3) {
        const tr = traces[i];
        const p = (t * (0.1 + det(i * 9 + 1) * 0.12) + det(i * 11 + 2)) % 1;
        const head = p * (tr.total + 2) - 1, tail = head - 1.6;
        if (head <= 0 || tail >= tr.total) continue;
        pointAt(tr, Math.max(0, tail), a); pointAt(tr, Math.min(tr.total, head), b);
        tails.moveTo(a[0], a[1]);
        for (let v = a[2]; v < b[2]; v++) tails.lineTo(X(tr.pts[v * 2]), Y(tr.pts[v * 2 + 1]));
        tails.lineTo(b[0], b[1]);
        if (head < tr.total) { heads.moveTo(b[0] + 2.2, b[1]); heads.arc(b[0], b[1], 2.2, 0, TAU); }
      }
      ctx.strokeStyle = inkSec(1.7); ctx.lineWidth = 2; ctx.stroke(tails);
      ctx.fillStyle = ink(2.4); ctx.fill(heads);
    },

    // Night sky: a faint galactic band, far more dim stars than bright ones, diffraction
    // spikes on the brightest, a slow drift, and a meteor every so often.
    stars(p) {
      const { ctx, w, h, s, t, ink, inkSec } = p;
      const tilt = -Math.atan2(h * 0.5, w), cosT = Math.cos(tilt), sinT = Math.sin(tilt);
      const bandH = Math.min(w, h) * 0.34, reach = Math.hypot(w, h);
      p.still('band', (c, inkS) => {
        c.translate(w / 2, h / 2); c.rotate(tilt);
        const band = c.createLinearGradient(0, -bandH, 0, bandH);
        band.addColorStop(0, inkS(0)); band.addColorStop(0.5, inkS(0.17)); band.addColorStop(1, inkS(0));
        c.fillStyle = band; c.fillRect(-reach, -bandH, reach * 2, bandH * 2);
      });

      const count = Math.round(clampNum((w * h) / 2800, 70, 440));
      const B = 5, buckets = [];
      for (let b = 0; b < B * 2; b++) buckets.push([]);
      const bright = [];
      const spanX = w + 24;
      for (let i = 0; i < count; i++) {
        const mag = Math.pow(det(i * 7 + 3), 5);
        let x, y;
        if (i % 3 === 0) {
          const u = (det(i * 7 + 1) - 0.5) * reach, v = (det(i * 7 + 2) + det(i * 7 + 8) - 1) * bandH * 0.62;
          x = w / 2 + u * cosT - v * sinT; y = h / 2 + u * sinT + v * cosT;
        } else {
          x = det(i * 7 + 1) * spanX; y = det(i * 7 + 2) * h;
        }
        x = (((x + t * (0.5 + mag * 1.4)) % spanX) + spanX) % spanX - 12;
        const tw = 0.5 + 0.5 * Math.sin(t * (0.8 + det(i * 7 + 4) * 2.4) + det(i * 7 + 5) * 10);
        const r = (0.45 + mag * 2.1) * Math.sqrt(s);
        const alpha = (0.28 + 0.72 * mag) * (0.55 + 0.45 * tw);
        buckets[Math.min(B - 1, Math.floor(alpha * B)) + (i % 7 === 0 ? B : 0)].push(x, y, r);
        if (mag > 0.84) bright.push(x, y, r, tw, mag);
      }
      for (let b = 0; b < B * 2; b++) {
        const list = buckets[b];
        if (!list.length) continue;
        ctx.beginPath();
        for (let i = 0; i < list.length; i += 3) { ctx.moveTo(list[i] + list[i + 2], list[i + 1]); ctx.arc(list[i], list[i + 1], list[i + 2], 0, TAU); }
        ctx.fillStyle = (b >= B ? inkSec : ink)(0.5 + (2.6 * ((b % B) + 0.5)) / B); ctx.fill();
      }
      for (let i = 0; i < bright.length; i += 5) {
        const x = bright[i], y = bright[i + 1], r = bright[i + 2], tw = bright[i + 3], mag = bright[i + 4];
        const len = (6 + 15 * mag) * s * (0.65 + 0.35 * tw);
        ctx.beginPath(); ctx.arc(x, y, r * 3.2, 0, TAU); ctx.fillStyle = ink(0.16 + 0.1 * tw); ctx.fill();
        ctx.beginPath();
        ctx.moveTo(x - len, y); ctx.lineTo(x + len, y); ctx.moveTo(x, y - len); ctx.lineTo(x, y + len);
        ctx.strokeStyle = ink(0.7 + 0.9 * tw); ctx.lineWidth = 0.7; ctx.stroke();
      }

      const period = 11, cyc = Math.floor(t / period), k = (t / period - cyc) / 0.085;
      if (k < 1) {
        const dir = 0.45 + det(cyc * 3 + 3) * 0.5, travel = Math.min(w, h) * 0.5;
        const hx = det(cyc * 3 + 1) * w * 0.8 + Math.cos(dir) * travel * k;
        const hy = det(cyc * 3 + 2) * h * 0.4 + Math.sin(dir) * travel * k;
        const tail = travel * 0.34 * Math.sin(Math.PI * k);
        const tx = hx - Math.cos(dir) * tail, ty = hy - Math.sin(dir) * tail;
        const streak = ctx.createLinearGradient(tx, ty, hx, hy);
        streak.addColorStop(0, ink(0)); streak.addColorStop(1, ink(2.6));
        ctx.beginPath(); ctx.moveTo(tx, ty); ctx.lineTo(hx, hy);
        ctx.strokeStyle = streak; ctx.lineWidth = 1.4; ctx.stroke();
      }
    },

    // Glints that flare up somewhere new each time, over slow out-of-focus discs of light.
    sparkle({ ctx, w, h, s, t, ink, inkSec }) {
      const area = w * h;
      const discs = Math.round(clampNum(area / 90000, 5, 16));
      for (let i = 0; i < discs; i++) {
        const r = (18 + det(i * 9 + 1) * 46) * s;
        const x = det(i * 9 + 2) * w + Math.sin(t * 0.07 + i * 2.1) * 26;
        const y = det(i * 9 + 3) * h + Math.cos(t * 0.05 + i * 1.3) * 20;
        const breathe = 0.6 + 0.4 * Math.sin(t * 0.3 + i * 1.9);
        ctx.beginPath(); ctx.arc(x, y, r, 0, TAU);
        ctx.fillStyle = (i % 3 === 0 ? inkSec : ink)(0.11 * breathe); ctx.fill();
        ctx.strokeStyle = ink(0.28 * breathe); ctx.lineWidth = 0.8; ctx.stroke();
      }
      const n = Math.round(clampNum(area / 16000, 14, 90));
      for (let i = 0; i < n; i++) {
        const ph = t * (0.16 + det(i * 11 + 1) * 0.22) + det(i * 11 + 2) * 10;
        const cyc = Math.floor(ph), life = Math.pow(Math.sin(Math.PI * (ph - cyc)), 2);
        if (life < 0.03) continue;
        const x = det(i * 11 + cyc * 7.13 + 3) * w, y = det(i * 11 + cyc * 5.71 + 4) * h;
        const big = det(i * 11 + 5);
        const r = (3 + big * big * 13) * s * (0.35 + 0.65 * life);
        ctx.beginPath();
        ctx.moveTo(x - r, y); ctx.quadraticCurveTo(x, y, x, y - r);
        ctx.quadraticCurveTo(x, y, x + r, y); ctx.quadraticCurveTo(x, y, x, y + r);
        ctx.quadraticCurveTo(x, y, x - r, y);
        if (big > 0.6) {
          const q = r * 0.34;
          ctx.moveTo(x - q, y - q); ctx.quadraticCurveTo(x, y, x + q, y - q);
          ctx.quadraticCurveTo(x, y, x + q, y + q); ctx.quadraticCurveTo(x, y, x - q, y + q);
          ctx.quadraticCurveTo(x, y, x - q, y - q);
        }
        ctx.moveTo(x + r * 0.12, y); ctx.arc(x, y, r * 0.12, 0, TAU);
        ctx.fillStyle = (i % 5 === 0 ? inkSec : ink)(0.5 + 1.6 * life); ctx.fill();
      }
    },

    // Rain on a pond: several sources, each sending out rings that fade as they widen and
    // cross the others.
    rings({ ctx, w, h, s, t, ink, inkSec }) {
      const sources = [[0.28, 0.36], [0.74, 0.58], [0.46, 0.88], [0.88, 0.12]];
      const spacing = 38 * s, maxR = Math.hypot(w, h) * 0.55;
      const n = Math.ceil(maxR / spacing), used = w * h < 60000 ? 3 : 4;
      for (let e = 0; e < used; e++) {
        const cx = sources[e][0] * w, cy = sources[e][1] * h;
        const travelled = t * (8 + e * 2.5) * s;
        const off = travelled % spacing, born = Math.floor(travelled / spacing);
        const tint = e === 1 ? inkSec : ink;
        for (let j = 0; j < n; j++) {
          const r = off + j * spacing;
          const a = Math.pow(1 - r / maxR, 1.6) * Math.min(1, r / (spacing * 1.5));
          if (r < 2 || a < 0.06) continue;
          const major = (((j - born) % 4) + 4) % 4 === 0;
          ctx.beginPath(); ctx.arc(cx, cy, r, 0, TAU);
          ctx.strokeStyle = tint(a * (major ? 1.6 : 0.85)); ctx.lineWidth = major ? 1.5 : 0.8; ctx.stroke();
        }
        ctx.beginPath(); ctx.arc(cx, cy, 1.8, 0, TAU); ctx.fillStyle = tint(1.1); ctx.fill();
      }
    },

    // Sunflower head: seeds placed by the golden angle, so the spiral arms appear on their
    // own, with a pulse moving out from the middle.
    spiral(p) {
      const { w, h, s } = p;
      const tick = Math.floor(p.t * 20), t = tick / 20;
      p.still(`t${tick}`, (ctx, ink, inkSec) => {
        const cx = w * 0.5, cy = h * 0.5, reach = Math.hypot(w, h) * 0.5 + 12;
        const maxSeeds = 2000;
        const c = Math.max(8.5 * s, reach / Math.sqrt(maxSeeds));
        const n = Math.min(maxSeeds, Math.ceil((reach / c) * (reach / c)));
        const golden = 2.399963229728653, rot = t * 0.012, B = 4;
        const buckets = [];
        for (let b = 0; b < B * 2; b++) buckets.push([]);
        for (let i = 1; i < n; i++) {
          const root = Math.sqrt(i), r = c * root, a = i * golden + rot;
          const x = cx + r * Math.cos(a), y = cy + r * Math.sin(a);
          if (x < -8 || x > w + 8 || y < -8 || y > h + 8) continue;
          const wave = 0.5 + 0.5 * Math.sin(root * 0.55 - t * 0.9);
          const arm = i % 13 === 0;
          buckets[Math.min(B - 1, Math.floor(wave * B)) + (arm ? B : 0)].push(x, y, c * (0.2 + 0.1 * wave) * (arm ? 1.3 : 1));
        }
        for (let b = 0; b < B * 2; b++) {
          const list = buckets[b];
          if (!list.length) continue;
          ctx.beginPath();
          for (let i = 0; i < list.length; i += 3) { ctx.moveTo(list[i] + list[i + 2], list[i + 1]); ctx.arc(list[i], list[i + 1], list[i + 2], 0, TAU); }
          ctx.fillStyle = (b >= B ? inkSec : ink)(0.6 + (1.0 * ((b % B) + 0.5)) / B); ctx.fill();
        }
    
      });
    },

    // Light through a high window: uneven shafts that brighten and fade on their own, with
    // dust rising through them.
    rays({ ctx, w, h, s, t, ink }) {
      const sx = w * (0.5 + 0.1 * Math.sin(t * 0.045)), sy = -h * 0.14;
      const maxR = Math.hypot(Math.max(sx, w - sx), h - sy) * 1.05;
      const grad = ctx.createRadialGradient(sx, sy, 0, sx, sy, maxR);
      grad.addColorStop(0, ink(1.1)); grad.addColorStop(0.38, ink(0.42)); grad.addColorStop(1, ink(0));
      ctx.fillStyle = grad;
      const n = 30;
      for (let i = 0; i < n; i++) {
        const strength = vnoise(i * 0.9 + t * 0.07, i * 0.31 + 3.7);
        if (strength < 0.28) continue;
        const a = ((i + 0.5) / n) * Math.PI + Math.sin(t * 0.06 + i * 1.7) * 0.03;
        const half = (Math.PI / n) * (0.18 + 0.5 * det(i * 3 + 1)) * (0.6 + strength);
        ctx.globalAlpha = Math.min(1, (strength - 0.2) * 1.15);
        ctx.beginPath(); ctx.moveTo(sx, sy);
        ctx.lineTo(sx + Math.cos(a - half) * maxR, sy + Math.sin(a - half) * maxR);
        ctx.lineTo(sx + Math.cos(a + half) * maxR, sy + Math.sin(a + half) * maxR);
        ctx.closePath(); ctx.fill();
      }
      ctx.globalAlpha = 1;
      const motes = Math.round(clampNum((w * h) / 30000, 12, 60));
      const dim = new Path2D(), lit = new Path2D();
      for (let i = 0; i < motes; i++) {
        const x = det(i * 6 + 1) * w + Math.sin(t * 0.2 + i * 1.3) * 14;
        const y = h - ((det(i * 6 + 2) * h + t * (3 + det(i * 6 + 3) * 5)) % h);
        const r = (0.7 + det(i * 6 + 4) * 1.1) * Math.sqrt(s);
        const path = Math.sin(t * (0.5 + det(i * 6 + 5)) + i) > 0.2 ? lit : dim;
        path.moveTo(x + r, y); path.arc(x, y, r, 0, TAU);
      }
      ctx.fillStyle = ink(0.6); ctx.fill(dim);
      ctx.fillStyle = ink(1.5); ctx.fill(lit);
    },

    // Cut-gem lattice: every diamond has four facets lit from the upper left, a stitched
    // argyle overlay, and a sheen that crosses the whole field.
    diamonds(p) {
      const { ctx, w, h, s, t, ink } = p;
      const dw = 34 * s, dh = 56 * s, hw = dw / 2, hh = dh / 2;
      p.still('lattice', (c, inkS, inkSecS) => {
        const facets = [new Path2D(), new Path2D(), new Path2D(), new Path2D()];
        const edges = new Path2D();
        for (let j = -1; j * hh < h + hh; j++) {
          for (let i = -1; i * dw < w + dw; i++) {
            const cx = i * dw + ((j & 1) ? hw : 0), cy = j * hh;
            const tri = (path, x1, y1, x2, y2) => { path.moveTo(cx, cy); path.lineTo(x1, y1); path.lineTo(x2, y2); path.closePath(); };
            tri(facets[0], cx, cy - hh, cx - hw, cy);
            tri(facets[1], cx, cy - hh, cx + hw, cy);
            tri(facets[2], cx - hw, cy, cx, cy + hh);
            tri(facets[3], cx + hw, cy, cx, cy + hh);
            edges.moveTo(cx - hw, cy); edges.lineTo(cx, cy + hh); edges.lineTo(cx + hw, cy);
          }
        }
        const shade = [0.26, 0.14, 0.08, 0.02];
        for (let k = 0; k < 4; k++) { c.fillStyle = inkS(shade[k]); c.fill(facets[k]); }
        c.strokeStyle = inkS(0.9); c.lineWidth = 1; c.stroke(edges);
        const slope = hw / hh, run = h * slope;
        c.beginPath();
        for (let x0 = -Math.ceil(run / dw) * dw - dw; x0 < w + run + dw; x0 += dw) {
          c.moveTo(x0, 0); c.lineTo(x0 + run, h);
          c.moveTo(x0, 0); c.lineTo(x0 - run, h);
        }
        c.setLineDash([3 * s, 4 * s]);
        c.strokeStyle = inkSecS(0.75); c.lineWidth = 0.8; c.stroke();
        c.setLineDash([]);
      });
      const sheen = [new Path2D(), new Path2D(), new Path2D()];
      const sweep = ((t * 0.035) % 1) * 1.7 - 0.35;
      for (let j = -1; j * hh < h + hh; j++) {
        for (let i = -1; i * dw < w + dw; i++) {
          const cx = i * dw + ((j & 1) ? hw : 0), cy = j * hh;
          const g = 1 - Math.abs((cx + cy) / (w + h) - sweep) / 0.07;
          if (g <= 0.05) continue;
          const path = sheen[Math.min(2, Math.floor(g * 3))];
          path.moveTo(cx, cy - hh); path.lineTo(cx + hw, cy); path.lineTo(cx, cy + hh); path.lineTo(cx - hw, cy); path.closePath();
        }
      }
      for (let k = 0; k < 3; k++) { ctx.fillStyle = ink(0.05 + 0.08 * k); ctx.fill(sheen[k]); }
    },

    // Halftone print: a 45 degree screen whose dot size follows a drifting field of tone.
    dots(p) {
      const { w, h, s } = p;
      const tick = Math.floor(p.t * 10);
      p.still(`t${tick}`, (ctx, ink) => {
        const step = Math.max(9, 21 * s), row = step * 0.5;
        const span = s * clampNum(Math.min(w, h) * 0.4, 80, 260), tt = (tick / 10) * 0.02;
        ctx.beginPath();
        for (let j = 0, y = 0; y < h + row; j++, y += row) {
          for (let x = (j & 1) ? row : 0; x < w + step; x += step) {
            const k = clampNum((flowField(x / span, y / span, tt) - 0.33) / 0.34, 0, 1);
            const r = step * 0.31 * k * k * (3 - 2 * k);
            if (r < 0.45) continue;
            ctx.moveTo(x + r, y); ctx.arc(x, y, r, 0, TAU);
          }
        }
        ctx.fillStyle = ink(0.8); ctx.fill();
      });
    },

    // Graph paper with ruled edges, registration crosses, and cells that light up briefly.
    grid(p) {
      const { ctx, w, h, s, t, ink, inkSec } = p;
      const step = 24 * s, major = step * 4;
      p.still('paper', (c, inkS) => {
        c.beginPath();
        for (let x = 0; x <= w; x += step) { c.moveTo(x, 0); c.lineTo(x, h); }
        for (let y = 0; y <= h; y += step) { c.moveTo(0, y); c.lineTo(w, y); }
        c.strokeStyle = inkS(0.42); c.lineWidth = 0.7; c.stroke();
        c.beginPath();
        for (let x = 0; x <= w; x += major) { c.moveTo(x, 0); c.lineTo(x, h); }
        for (let y = 0; y <= h; y += major) { c.moveTo(0, y); c.lineTo(w, y); }
        c.strokeStyle = inkS(0.85); c.lineWidth = 1; c.stroke();
        const arm = Math.max(3, 5 * s);
        c.beginPath();
        for (let x = 0; x <= w; x += major) {
          for (let y = 0; y <= h; y += major) { c.moveTo(x - arm, y); c.lineTo(x + arm, y); c.moveTo(x, y - arm); c.lineTo(x, y + arm); }
        }
        for (let x = 0, i = 0; x <= w; x += step / 2, i++) { c.moveTo(x, 0); c.lineTo(x, i % 8 === 0 ? 9 : i % 2 === 0 ? 6 : 3); }
        for (let y = 0, i = 0; y <= h; y += step / 2, i++) { c.moveTo(0, y); c.lineTo(i % 8 === 0 ? 9 : i % 2 === 0 ? 6 : 3, y); }
        c.strokeStyle = inkS(1.5); c.lineWidth = 1.3; c.stroke();
      });
      const cols = Math.ceil(w / step), rows = Math.ceil(h / step);
      const cells = Math.round(clampNum((cols * rows) / 36, 5, 64));
      for (let i = 0; i < cells; i++) {
        const ph = t * (0.07 + det(i * 13 + 1) * 0.1) + det(i * 13 + 2) * 10;
        const cyc = Math.floor(ph), life = Math.pow(Math.sin(Math.PI * (ph - cyc)), 2);
        if (life < 0.04) continue;
        const gx = Math.floor(det(i * 13 + cyc * 3.17 + 3) * cols), gy = Math.floor(det(i * 13 + cyc * 2.63 + 4) * rows);
        ctx.fillStyle = (i % 4 === 0 ? inkSec : ink)(0.55 * life);
        ctx.fillRect(gx * step + 1, gy * step + 1, step - 2, step - 2);
      }
    },

    // Drafting sheet: a fine grid under dimensioned parts (flanges, plates, hex nuts), with a
    // compass arc being swept around each flange.
    blueprint(p) {
      const { w, h, s, t } = p;
      const sweeps = new Path2D();
      p.still('sheet', (ctx, ink) => {
        const step = 20 * s, major = step * 5;
        ctx.beginPath();
        for (let x = 0; x <= w; x += step) { ctx.moveTo(x, 0); ctx.lineTo(x, h); }
        for (let y = 0; y <= h; y += step) { ctx.moveTo(0, y); ctx.lineTo(w, y); }
        ctx.strokeStyle = ink(0.26); ctx.lineWidth = 0.6; ctx.stroke();
        ctx.beginPath();
        for (let x = 0; x <= w; x += major) { ctx.moveTo(x, 0); ctx.lineTo(x, h); }
        for (let y = 0; y <= h; y += major) { ctx.moveTo(0, y); ctx.lineTo(w, y); }
        ctx.strokeStyle = ink(0.55); ctx.lineWidth = 0.9; ctx.stroke();

        const fontPx = Math.round(clampNum(9 * s, 7, 13));
        ctx.font = `${fontPx}px ui-monospace, monospace`;
        ctx.textBaseline = 'middle'; ctx.textAlign = 'center';
        const solid = new Path2D(), thin = new Path2D(), dashed = new Path2D(), arrows = new Path2D();
        const labels = [];
        const circle = (path, x, y, r) => { path.moveTo(x + r, y); path.arc(x, y, r, 0, TAU); };
        const arrow = (x, y, ang) => {
          const len = 6, wid = 2.2, c = Math.cos(ang), sn = Math.sin(ang);
          arrows.moveTo(x, y);
          arrows.lineTo(x - c * len + sn * wid, y - sn * len - c * wid);
          arrows.lineTo(x - c * len - sn * wid, y - sn * len + c * wid);
          arrows.closePath();
        };
        const dimH = (x1, x2, y, fromY, text) => {
          thin.moveTo(x1, fromY); thin.lineTo(x1, y - 4); thin.moveTo(x2, fromY); thin.lineTo(x2, y - 4);
          thin.moveTo(x1, y); thin.lineTo(x2, y);
          arrow(x1, y, Math.PI); arrow(x2, y, 0);
          labels.push(text, (x1 + x2) / 2, y - fontPx * 0.8);
        };
        const centre = (x, y, r) => { dashed.moveTo(x - r, y); dashed.lineTo(x + r, y); dashed.moveTo(x, y - r); dashed.lineTo(x, y + r); };

        const nx = Math.max(1, Math.round(w / (420 * s))), ny = Math.max(1, Math.round(h / (340 * s)));
        const cw = w / nx, ch = h / ny;
        for (let gy = 0; gy < ny; gy++) {
          for (let gx = 0; gx < nx; gx++) {
            const idx = gy * nx + gx;
            const cx = (gx + 0.5) * cw + (det(idx * 7 + 1) - 0.5) * cw * 0.18;
            const cy = (gy + 0.5) * ch + (det(idx * 7 + 2) - 0.5) * ch * 0.14;
            const R = Math.min(cw, ch) * (0.2 + det(idx * 7 + 3) * 0.08);
            const type = (gx + gy * 2) % 3;
            if (type === 0) {
              circle(solid, cx, cy, R); circle(solid, cx, cy, R * 0.36); circle(dashed, cx, cy, R * 0.72);
              const spin = idx;
              for (let b = 0; b < 6; b++) circle(solid, cx + Math.cos(spin + (b * TAU) / 6) * R * 0.72, cy + Math.sin(spin + (b * TAU) / 6) * R * 0.72, R * 0.085);
              centre(cx, cy, R * 1.22);
              const la = -0.7;
              thin.moveTo(cx, cy); thin.lineTo(cx + Math.cos(la) * R, cy + Math.sin(la) * R);
              arrow(cx + Math.cos(la) * R, cy + Math.sin(la) * R, la);
              labels.push(`R${Math.round(R)}`, cx + Math.cos(la) * R * 0.55 + fontPx, cy + Math.sin(la) * R * 0.55 - fontPx * 0.7);
            } else if (type === 1) {
              const pw = R * 1.9, ph = R * 1.2, x0 = cx - pw / 2, y0 = cy - ph / 2;
              solid.rect(x0, y0, pw, ph);
              for (const [ux, uy] of [[0.14, 0.2], [0.86, 0.2], [0.14, 0.8], [0.86, 0.8]]) {
                circle(solid, x0 + pw * ux, y0 + ph * uy, R * 0.08);
                centre(x0 + pw * ux, y0 + ph * uy, R * 0.16);
              }
              const bx0 = x0 + pw * 0.3, bx1 = x0 + pw * 0.7, by0 = y0 + ph * 0.3, bh = ph * 0.4;
              solid.rect(bx0, by0, bx1 - bx0, bh);
              for (let hx = bx0 - bh + 6; hx < bx1; hx += 6) {
                const sx = Math.max(hx, bx0), ex = Math.min(hx + bh, bx1);
                thin.moveTo(sx, by0 + bh - (sx - hx)); thin.lineTo(ex, by0 + bh - (ex - hx));
              }
              dimH(x0, x0 + pw, y0 - R * 0.3, y0, `${Math.round(pw)}.0`);
            } else {
              const spin = idx * 0.7;
              for (let k = 0; k <= 6; k++) {
                const a = spin + (k * TAU) / 6, px = cx + Math.cos(a) * R, py = cy + Math.sin(a) * R;
                if (k === 0) solid.moveTo(px, py); else solid.lineTo(px, py);
              }
              circle(solid, cx, cy, R * 0.5); circle(dashed, cx, cy, R * 0.62);
              centre(cx, cy, R * 1.22);
              dimH(cx - R * 0.866, cx + R * 0.866, cy - R * 1.36, cy - R * 0.5, `${Math.round(R * 1.732)} A/F`);
            }
          }
        }
        ctx.strokeStyle = ink(1.3); ctx.lineWidth = 1.3; ctx.stroke(solid);
        ctx.strokeStyle = ink(0.8); ctx.lineWidth = 0.7; ctx.stroke(thin);
        ctx.setLineDash([9 * s, 3 * s, 2 * s, 3 * s]);
        ctx.strokeStyle = ink(0.8); ctx.lineWidth = 0.7; ctx.stroke(dashed);
        ctx.setLineDash([]);
        ctx.fillStyle = ink(1.2); ctx.fill(arrows);
        ctx.fillStyle = ink(1.25);
        for (let i = 0; i < labels.length; i += 3) ctx.fillText(labels[i], labels[i + 1], labels[i + 2]);
      });
      const nx = Math.max(1, Math.round(w / (420 * s))), ny = Math.max(1, Math.round(h / (340 * s)));
      const cw = w / nx, ch = h / ny;
      for (let gy = 0; gy < ny; gy++) {
        for (let gx = 0; gx < nx; gx++) {
          if ((gx + gy * 2) % 3 !== 0) continue;
          const idx = gy * nx + gx;
          const cx = (gx + 0.5) * cw + (det(idx * 7 + 1) - 0.5) * cw * 0.18;
          const cy = (gy + 0.5) * ch + (det(idx * 7 + 2) - 0.5) * ch * 0.14;
          const sr = Math.min(cw, ch) * (0.2 + det(idx * 7 + 3) * 0.08) * 1.12;
          const a0 = idx * 1.3, sweepAng = ((t * 0.22 + det(idx * 7 + 4)) % 1) * TAU;
          sweeps.moveTo(cx + Math.cos(a0) * sr, cy + Math.sin(a0) * sr);
          sweeps.arc(cx, cy, sr, a0, a0 + sweepAng);
          sweeps.lineTo(cx, cy);
        }
      }
      p.ctx.strokeStyle = p.inkSec(1.3); p.ctx.lineWidth = 1; p.ctx.stroke(sweeps);
    },

    // Shirting stripe: a repeating wide band, two pinstripes and a second-colour band on
    // the diagonal. The cloth holds still and a soft light moves along it.
    stripes(p) {
      const { ctx, w, h, s, t, ink } = p;
      const period = 72 * s, reach = Math.hypot(w, h), half = reach / 2;
      p.still('cloth', (c, inkS, inkSecS) => {
        c.translate(w / 2, h / 2); c.rotate(-Math.PI / 4);
        const wide = new Path2D(), pins = new Path2D(), second = new Path2D();
        for (let x = -half - period; x < half + period; x += period) {
          wide.rect(x, -half, period * 0.34, reach);
          pins.rect(x, -half, 1, reach); pins.rect(x + period * 0.34, -half, 1, reach);
          pins.rect(x + period * 0.48, -half, 1.6, reach); pins.rect(x + period * 0.56, -half, 1.6, reach);
          second.rect(x + period * 0.7, -half, period * 0.16, reach);
        }
        c.fillStyle = inkS(0.24); c.fill(wide);
        c.fillStyle = inkSecS(0.2); c.fill(second);
        c.fillStyle = inkS(0.85); c.fill(pins);
      });
      ctx.save();
      ctx.translate(w / 2, h / 2); ctx.rotate(-Math.PI / 4);
      const light = ((t * 20) % (reach * 1.6)) - reach * 0.8, soft = reach * 0.2;
      const grad = ctx.createLinearGradient(0, light - soft, 0, light + soft);
      grad.addColorStop(0, ink(0)); grad.addColorStop(0.5, ink(0.2)); grad.addColorStop(1, ink(0));
      ctx.fillStyle = grad; ctx.fillRect(-half, light - soft, reach, soft * 2);
      ctx.restore();
    },

    // Tube monitor: raster lines, a refresh bar with a hard leading edge, specks of static,
    // and a brief tear every few seconds.
    scanlines(p) {
      const { ctx, w, h, s, t, ink, inkSec } = p;
      const step = Math.max(3, 4 * s);
      p.still('raster', (c, inkS) => {
        c.beginPath();
        for (let y = 0.5; y < h; y += step) { c.moveTo(0, y); c.lineTo(w, y); }
        c.strokeStyle = inkS(0.62); c.lineWidth = 1; c.stroke();
      });

      const bar = (speed, height, tint, strength) => {
        const y = ((t * speed) % (h + height * 2)) - height;
        const grad = ctx.createLinearGradient(0, y - height, 0, y);
        grad.addColorStop(0, tint(0)); grad.addColorStop(0.88, tint(strength)); grad.addColorStop(1, tint(strength * 0.25));
        ctx.fillStyle = grad; ctx.fillRect(0, y - height, w, height);
        ctx.fillStyle = tint(strength * 3); ctx.fillRect(0, y - 1, w, 1);
      };
      bar(42, h * 0.22, ink, 0.36);
      bar(13, h * 0.12, inkSec, 0.2);

      const frame = Math.floor(t * 12);
      const specks = Math.round(clampNum((w * h) / 26000, 8, 60));
      ctx.beginPath();
      for (let i = 0; i < specks; i++) {
        const x = det(frame * 1.37 + i * 7.1) * w;
        const y = Math.floor((det(frame * 2.11 + i * 3.3) * h) / step) * step + 0.5;
        ctx.moveTo(x, y); ctx.lineTo(x + 4 + det(frame + i * 5.9) * 24, y);
      }
      ctx.strokeStyle = ink(1.2); ctx.lineWidth = 1; ctx.stroke();

      const cyc = Math.floor(t / 5.2);
      if (t / 5.2 - cyc < 0.055 && det(cyc * 3.7 + 1) > 0.35) {
        for (let i = 0; i < 3; i++) {
          const y = det(cyc * 5 + i * 2 + 2) * h, tall = 5 + det(cyc * 5 + i * 2 + 3) * 20;
          ctx.fillStyle = (i === 1 ? inkSec : ink)(0.24);
          ctx.fillRect((det(cyc * 7 + i) - 0.5) * w * 0.3, y, w, tall);
        }
      }
    },

    petals(p) { drawFallers(p, 'petals'); },
    leaves(p) { drawFallers(p, 'leaves'); },
  };

  // The stream heartbeat speeds a pattern up. Time is accumulated per canvas so that the
  // speed-up changes how fast the pattern moves from here on, and never jumps it forward.
  const motifClocks = new WeakMap();
  function motifTime(canvas, timeSec, energy) {
    const now = Number(timeSec) || 0;
    const clock = motifClocks.get(canvas);
    if (!clock) { motifClocks.set(canvas, { last: now, phase: now }); return now; }
    const dt = now - clock.last;
    clock.last = now;
    if (dt > 0 && dt < 0.5) clock.phase += dt * (1 + (energy || 0) * 0.65);
    else if (dt !== 0) clock.phase = now;
    return clock.phase;
  }

  function drawClassicMotif(ctx, kind, doc, motifHex, scale, w, h, timeSec, energy) {
    const painter = Object.prototype.hasOwnProperty.call(CLASSIC_PAINTERS, kind) ? CLASSIC_PAINTERS[kind] : null;
    if (!painter) return;
    const s = Math.max(0.45, Math.min(2.2, Number(scale) || 1));
    const t = motifTime(ctx.canvas, timeSec, energy);
    const m = parseHex(motifHex || '#2EFFFFFF');
    const sec = parseHex((doc && doc.colors && doc.colors.secondary) || motifHex || '#FF3B82F6');
    const baseA = Math.max(0.06, Math.min(0.85, m.a * (1 + (energy || 0) * 0.25)));
    const peakA = Math.max(baseA, Math.min(0.85, m.a * 1.25));
    const mRgb = `${Math.round(m.r * 255)},${Math.round(m.g * 255)},${Math.round(m.b * 255)}`;
    const sRgb = `${Math.round(sec.r * 255)},${Math.round(sec.g * 255)},${Math.round(sec.b * 255)}`;
    const inker = (rgb, a) => (mult = 1) => `rgba(${rgb},${Math.min(1, a * mult).toFixed(3)})`;
    const p = {
      ctx, kind, w, h, s, t, baseA, peakA, mRgb, sRgb,
      ink: inker(mRgb, baseA), inkSec: inker(sRgb, baseA),
      inkPeak: inker(mRgb, peakA), inkSecPeak: inker(sRgb, peakA),
    };
    p.still = (key, draw) => paintStill(p, key, draw);

    ctx.save();
    ctx.lineCap = 'round';
    ctx.lineJoin = 'round';
    painter(p);
    ctx.restore();
  }

  const loadedImages = new Map();
  const canvasSizeCache = new WeakMap();
  const canvasResizeObserver = typeof ResizeObserver === 'function'
    ? new ResizeObserver((entries) => {
        for (const entry of entries) {
          const rect = entry.contentRect;
          if (rect && rect.width > 0 && rect.height > 0) {
            canvasSizeCache.set(entry.target, { w: rect.width, h: rect.height });
          }
        }
      })
    : null;

  function getCanvasCssSize(canvas, dpr) {
    let cached = canvasSizeCache.get(canvas);
    if (!cached) {
      const rect = canvas.getBoundingClientRect();
      if (rect.width > 0 && rect.height > 0) {
        cached = { w: rect.width, h: rect.height };
        canvasSizeCache.set(canvas, cached);
        if (canvasResizeObserver) {
          try { canvasResizeObserver.observe(canvas); } catch {}
        }
      } else {
        return { w: (canvas.width / dpr) || 260, h: (canvas.height / dpr) || 180 };
      }
    }
    return cached;
  }

  // A canvas gradient is rounded to 8 bits per channel with no dithering, so a subtle fade
  // (the default backdrop moves about 9 levels over the whole window height) shows as wide
  // flat stripes. Compute the fade in floating point and add one level of triangular noise
  // before rounding, which trades the stripes for grain too fine to see. The noise is the
  // same on all three channels so it never tints, and seeded so a redraw does not shimmer.
  // A vertical fade is built as a narrow strip and tiled sideways; a diagonal one needs the
  // full canvas. Results are cached because pattern backdrops refill the base every frame.
  const DITHER_STRIP = 256;
  const DITHER_CACHE_MAX = 3;
  const ditherCache = new Map();
  function ditheredGradient(stops, diagonal, w, h) {
    const key = `${diagonal ? 'd' : 'v'}|${w}x${h}|${stops.join(',')}`;
    const hit = ditherCache.get(key);
    if (hit) return hit;
    const tw = diagonal ? w : Math.min(w, DITHER_STRIP);
    const cv = document.createElement('canvas');
    cv.width = tw; cv.height = h;
    const c2 = cv.getContext('2d');
    if (!c2) return null;
    const cols = stops.map(parseHex);
    const last = cols.length - 1;
    const img = c2.createImageData(tw, h);
    const px = img.data;
    const span = diagonal ? (w * w + h * h) : h;
    let seed = 0x9E3779B9;
    const rand = () => { seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5; return (seed >>> 0) / 4294967296; };
    let i = 0;
    for (let y = 0; y < h; y++) {
      for (let x = 0; x < tw; x++) {
        const t = (diagonal ? ((x + 0.5) * w + (y + 0.5) * h) : (y + 0.5)) / span * last;
        const seg = Math.min(last - 1, Math.floor(t));
        const f = t - seg;
        const c0 = cols[seg], c1 = cols[seg + 1];
        const n = rand() + rand() - 1;
        px[i++] = Math.round((c0.r + (c1.r - c0.r) * f) * 255 + n);
        px[i++] = Math.round((c0.g + (c1.g - c0.g) * f) * 255 + n);
        px[i++] = Math.round((c0.b + (c1.b - c0.b) * f) * 255 + n);
        px[i++] = Math.round((c0.a + (c1.a - c0.a) * f) * 255);
      }
    }
    c2.putImageData(img, 0, 0);
    if (ditherCache.size >= DITHER_CACHE_MAX) ditherCache.delete(ditherCache.keys().next().value);
    ditherCache.set(key, cv);
    return cv;
  }

  function renderFrame(canvas, doc, timeSec, energyOverride, renderOpts) {
    if (!canvas || !doc) return;
    const maxDpr = (renderOpts && renderOpts.maxDpr) || 2;
    const dpr = Math.min(window.devicePixelRatio || 1, maxDpr);
    const { w: cssW, h: cssH } = getCanvasCssSize(canvas, dpr);
    const w = Math.max(64, Math.round(cssW * dpr));
    const h = Math.max(48, Math.round(cssH * dpr));
    if (canvas.width !== w || canvas.height !== h) { canvas.width = w; canvas.height = h; }
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const bg = doc.background || { type: 'solid', color: doc.colors.background };
    const fillBase = () => {
      if (bg.type === 'gradient' || bg.type === 'pattern') {
        const stops = (bg.colors && bg.colors.length >= 2) ? bg.colors : [doc.colors.background, doc.colors.backgroundDeep];
        const diagonal = bg.direction === 'diagonal';
        const dithered = ditheredGradient(stops, diagonal, w, h);
        if (dithered && diagonal) {
          ctx.drawImage(dithered, 0, 0);
        } else if (dithered) {
          ctx.fillStyle = ctx.createPattern(dithered, 'repeat-x'); ctx.fillRect(0, 0, w, h);
        } else {
          const grad = diagonal ? ctx.createLinearGradient(0, 0, w, h) : ctx.createLinearGradient(0, 0, 0, h);
          stops.forEach((hex, idx) => grad.addColorStop(idx / Math.max(1, stops.length - 1), toCssColor(hex)));
          ctx.fillStyle = grad; ctx.fillRect(0, 0, w, h);
        }
      } else {
        ctx.fillStyle = toCssColor(bg.color || doc.colors.background); ctx.fillRect(0, 0, w, h);
      }
    };

    fillBase();
    const energy = energyOverride !== undefined ? energyOverride : smoothEnergy;

    if (bg.type === 'pattern' && (bg.shader || bg.pattern)) {
      const pHex = bg.patternColor || '#48FFFFFF';
      const pRgba = parseHex(pHex);
      const stops = (bg.colors && bg.colors.length >= 2) ? bg.colors : [doc.colors.background, doc.colors.backgroundDeep];
      const activeKind = bg.shader && SHADER_IDS.has(bg.shader) ? bg.shader : bg.pattern;

      if (GL_MODE[activeKind] !== undefined) {
        const bmp = renderGLMode(activeKind, doc, pHex, stops, bg.patternScale || 1, w, h, timeSec || 0, energy);
        if (bmp) {
          ctx.save();
          ctx.globalAlpha = Math.max(0.18, Math.min(1, pRgba.a > 0.02 ? Math.min(1, pRgba.a * 2.5) : 0.72));
          ctx.drawImage(bmp, 0, 0, w, h);
          ctx.restore();
          return;
        }
      }
      if (FRACTAL_IDS.has(bg.pattern)) {
        drawGeometricFractal(ctx, bg.pattern, doc, pHex, stops, bg.patternScale || 1, w, h, timeSec || 0, energy);
      } else if (bg.pattern) {
        ctx.save(); ctx.scale(dpr, dpr);
        drawClassicMotif(ctx, bg.pattern, doc, pHex, bg.patternScale || 1, w / dpr, h / dpr, timeSec || 0, energy);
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
          const sc = mode === 'contain' ? Math.min(w / img.width, h / img.height) : Math.max(w / img.width, h / img.height);
          const dw = img.width * sc, dh = img.height * sc;
          ctx.drawImage(img, (w - dw) / 2, (h - dh) / 2, dw, dh);
        }
        const dim = Number(bg.imageDim || 0);
        if (dim > 0) { ctx.fillStyle = `rgba(0,0,0,${Math.min(0.85, dim)})`; ctx.fillRect(0, 0, w, h); }
      };
      const cached = loadedImages.get(bg._dataUrl);
      if (cached && cached.complete) drawImg(cached);
      else { const img = new Image(); img.onload = () => { loadedImages.set(bg._dataUrl, img); drawImg(img); }; img.src = bg._dataUrl; }
    }
  }

  function createAnimator(getCanvasesAndDocs, options) {
    const opts = options || {};
    let rafId = 0, running = false, startMs = performance.now(), elapsedSec = 0, lastDrawMs = 0;
    let viewObserver = null;
    const isAmbientDesktop = opts.onlyWhenView === 'chat';

    function isActiveNow() {
      if (!running || document.hidden) return false;
      if (opts.onlyWhenView && document.body.dataset.activeView !== opts.onlyWhenView) return false;
      return true;
    }

    function scheduleIfActive() {
      if (rafId || !isActiveNow()) return;
      startMs = performance.now();
      lastDrawMs = 0;
      rafId = requestAnimationFrame(tick);
    }

    function onVisibilityOrViewChange() {
      if (isActiveNow()) {
        scheduleIfActive();
      } else if (rafId) {
        cancelAnimationFrame(rafId);
        rafId = 0;
      }
    }

    function tick(now) {
      rafId = 0;
      if (!isActiveNow()) return;
      rafId = requestAnimationFrame(tick);

      // Pace full-viewport ambient desktop shaders to ~30fps at rest and ramp
      // immediately to 60fps when streaming or energy pulses are active.
      if (isAmbientDesktop && !streamingActive && smoothEnergy < 0.05 && lastDrawMs && (now - lastDrawMs) < 31) {
        return;
      }
      lastDrawMs = now;

      const items = getCanvasesAndDocs();
      if (!items || !items.length) return;
      const dt = Math.min(0.05, Math.max(0, (now - startMs) / 1000));
      startMs = now;
      elapsedSec += dt;
      const energy = sampleEnergy(now);
      const frameOpts = isAmbientDesktop ? { maxDpr: 1.5 } : undefined;

      for (const item of items) {
        if (!item || !item.canvas || !item.canvas.isConnected || !item.doc) continue;
        const animLvl = (item.doc.effects && item.doc.effects.animation) || 'full';
        const isAnimatedBg = item.doc.background && item.doc.background.type === 'pattern';
        if (!isAnimatedBg || animLvl === 'off' || (opts.isPaused && opts.isPaused())) continue;
        const speed = animLvl === 'reduced' ? 0.30 : 1.0;
        renderFrame(item.canvas, item.doc, elapsedSec * speed, energy, frameOpts);
      }
    }

    return {
      start() {
        if (running) return;
        running = true;
        document.addEventListener('visibilitychange', onVisibilityOrViewChange);
        if (opts.onlyWhenView && typeof MutationObserver === 'function' && document.body) {
          viewObserver = new MutationObserver(onVisibilityOrViewChange);
          viewObserver.observe(document.body, { attributes: true, attributeFilter: ['data-active-view'] });
        }
        scheduleIfActive();
      },
      stop() {
        running = false;
        if (rafId) { cancelAnimationFrame(rafId); rafId = 0; }
        document.removeEventListener('visibilitychange', onVisibilityOrViewChange);
        if (viewObserver) { viewObserver.disconnect(); viewObserver = null; }
      },
      isRunning() { return running; },
      currentTime() { return elapsedSec; },
    };
  }

  window.ThemeBgEngine = {
    FRACTAL_IDS,
    SHADER_IDS,
    GL_MODE,
    renderFrame,
    createAnimator,
    setStreaming,
    pulseEnergy,
    hasWebGL: () => Boolean(initSharedGL()),
  };
})();
