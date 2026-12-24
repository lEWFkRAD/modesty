// Theme Background Engine 2.0 — Real-time WebGL GLSL Fractals, Generative Shaders,
// Interactive Fractal Sculpting, Living AI Heartbeat, and Full-Retina Patterns.
//
// Powers both Theme Studio live Phone/Desktop previews and the live Desktop #chat-pane backdrop.
// - Single shared offscreen WebGL context (zero WebGL context-limit issues).
// - Full native devicePixelRatio rendering up to 1920px (zero blur cap).
// - 5 GPU Escape/Basin Fractals (Mandelbrot, Julia Set, Burning Ship, Tricorn, Newton) with
//   custom pan/zoom/Julia-theremin sculpting coordinates (fractalCenter, juliaC).
// - 4 GPU Generative Shaders (Aurora Silk, Liquid Caustics, Orbital Mercury, Starlight Nebula).
// - 5 Retina Animated Geometric Fractals + 17 Studio-Grade Retina Classic Patterns.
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

  // ── High-Craft Retina Classic Patterns (17 Studio-Grade Procedural Art) ────
  function drawClassicMotif(ctx, kind, doc, motifHex, scale, w, h, timeSec, energy) {
    const s = Math.max(0.45, Math.min(2.2, Number(scale) || 1));
    const t = (timeSec || 0) * (1 + (energy || 0) * 0.65);
    const m = parseHex(motifHex || '#2EFFFFFF');
    const sec = parseHex((doc && doc.colors && doc.colors.secondary) || motifHex || '#FF3B82F6');
    const baseA = Math.max(0.06, Math.min(0.85, m.a * (1 + (energy || 0) * 0.25)));
    const ink = (mult = 1) => `rgba(${Math.round(m.r * 255)},${Math.round(m.g * 255)},${Math.round(m.b * 255)},${Math.min(1, baseA * mult).toFixed(3)})`;
    const inkSec = (mult = 1) => `rgba(${Math.round(sec.r * 255)},${Math.round(sec.g * 255)},${Math.round(sec.b * 255)},${Math.min(1, baseA * mult).toFixed(3)})`;

    ctx.save();
    ctx.lineCap = 'round';
    ctx.lineJoin = 'round';

    if (kind === 'contour') {
      const rows = 18, stepY = h / rows, amp = 16 * s;
      for (let r = -2; r <= rows + 2; r++) {
        const y0 = r * stepY, isMajor = r % 4 === 0;
        ctx.beginPath();
        for (let x = 0; x <= w; x += 6) {
          const nx = x * 0.011 / s;
          const y = y0 + Math.sin(nx + r * 0.55 + t * 0.35) * amp + Math.cos(nx * 0.52 - r * 0.35 - t * 0.22) * amp * 0.6 + Math.sin(nx * 2.1 + r * 1.1) * amp * 0.18;
          if (x === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
        }
        ctx.strokeStyle = isMajor ? ink(1.35) : ink(0.68);
        ctx.lineWidth = isMajor ? 1.5 : 0.85; ctx.stroke();
        if (isMajor) { ctx.lineTo(w, h); ctx.lineTo(0, h); ctx.closePath(); ctx.fillStyle = ink(0.10); ctx.fill(); }
      }
    } else if (kind === 'waves') {
      const layers = 9;
      for (let i = 0; i < layers; i++) {
        const baseY = (i + 1.2) * (h / (layers + 1));
        const amp = (10 + i * 1.4) * s;
        const speed = (0.35 + (i % 3) * 0.16) * (i % 2 ? 1 : -1);
        ctx.beginPath();
        for (let x = 0; x <= w; x += 5) {
          const y = baseY + Math.sin(x * 0.018 / s + t * speed + i * 0.8) * amp + Math.cos(x * 0.009 / s - t * speed * 0.6 + i) * amp * 0.45;
          if (x === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
        }
        ctx.strokeStyle = i % 3 === 0 ? inkSec(1.1) : ink(1.0);
        ctx.lineWidth = i % 2 === 0 ? 1.4 : 0.9; ctx.stroke();
        ctx.lineTo(w, h); ctx.lineTo(0, h); ctx.closePath(); ctx.fillStyle = ink(0.09); ctx.fill();
      }
    } else if (kind === 'hex') {
      const rad = 20 * s, dx = rad * 1.5, dy = rad * Math.sqrt(3);
      ctx.lineWidth = 1.05;
      for (let col = -1; col * dx < w + rad; col++) {
        for (let row = -1; row * dy < h + rad; row++) {
          const cx = col * dx, cy = row * dy + (Math.abs(col) % 2 ? dy * 0.5 : 0);
          const seed = det(col * 31 + row * 17 + 7);
          const glow = Math.pow(0.5 + 0.5 * Math.sin(t * 0.85 + seed * 12.0), 4.0);
          ctx.beginPath();
          for (let i = 0; i < 6; i++) {
            const a = (Math.PI / 3) * i;
            const px = cx + rad * Math.cos(a), py = cy + rad * Math.sin(a);
            if (i === 0) ctx.moveTo(px, py); else ctx.lineTo(px, py);
          }
          ctx.closePath();
          if (seed > 0.72) { ctx.fillStyle = ink(0.14 + glow * 0.34); ctx.fill(); }
          ctx.strokeStyle = ink(0.75 + glow * 0.45); ctx.stroke();
        }
      }
    } else if (kind === 'circuit') {
      const step = 28 * s;
      const cols = Math.max(4, Math.ceil(w / step)), rows = Math.max(4, Math.ceil(h / step));
      const count = Math.min(48, Math.max(16, Math.round((cols * rows) * 0.32)));
      for (let i = 0; i < count; i++) {
        const gx = Math.floor(det(i * 5 + 1) * cols) * step;
        const gy = Math.floor(det(i * 5 + 2) * rows) * step;
        const dirX = det(i * 5 + 3) > 0.5 ? 1 : -1, dirY = det(i * 5 + 4) > 0.5 ? 1 : -1;
        const len1 = (1 + Math.floor(det(i * 5 + 5) * 2)) * step;
        const x1 = gx + len1 * dirX, y1 = gy;
        const x2 = x1 + step * 0.7 * dirX, y2 = y1 + step * 0.7 * dirY;
        const x3 = x2 + step * dirX, y3 = y2;
        ctx.beginPath(); ctx.moveTo(gx, gy); ctx.lineTo(x1, y1); ctx.lineTo(x2, y2); ctx.lineTo(x3, y3);
        ctx.strokeStyle = ink(0.85); ctx.lineWidth = 1.25; ctx.stroke();
        ctx.beginPath(); ctx.arc(gx, gy, 2.6, 0, Math.PI * 2); ctx.fillStyle = ink(1.2); ctx.fill();
        ctx.beginPath(); ctx.arc(x3, y3, 3.0, 0, Math.PI * 2); ctx.strokeStyle = ink(1.25); ctx.lineWidth = 1.2; ctx.stroke();
        const p = (t * (0.28 + det(i * 9) * 0.25) + det(i * 11)) % 1;
        const px = p < 0.45 ? gx + (x1 - gx) * (p / 0.45) : p < 0.72 ? x1 + (x2 - x1) * ((p - 0.45) / 0.27) : x2 + (x3 - x2) * ((p - 0.72) / 0.28);
        const py = p < 0.45 ? gy : p < 0.72 ? y1 + (y2 - y1) * ((p - 0.45) / 0.27) : y2;
        ctx.beginPath(); ctx.arc(px, py, 2.8, 0, Math.PI * 2);
        ctx.fillStyle = i % 3 === 0 ? inkSec(1.8) : ink(1.9); ctx.fill();
      }
    } else if (kind === 'stars' || kind === 'sparkle') {
      const count = kind === 'stars' ? 90 : 34;
      for (let i = 0; i < count; i++) {
        const x = det(i * 7 + 1) * w, y = det(i * 7 + 2) * h;
        const tw = 0.5 + 0.5 * Math.sin(t * (1.2 + det(i * 7 + 4) * 2.2) + det(i * 7 + 5) * 10);
        const sz = (kind === 'stars' ? (0.8 + det(i * 7 + 3) * 2.0) : (4.5 + det(i * 7 + 3) * 7.5)) * s;
        if (kind === 'stars' && det(i * 7 + 6) < 0.82) {
          ctx.beginPath(); ctx.arc(x, y, sz * (0.65 + tw * 0.45), 0, Math.PI * 2);
          ctx.fillStyle = i % 5 === 0 ? inkSec(0.55 + tw * 0.9) : ink(0.45 + tw * 0.95); ctx.fill();
        } else {
          const r = sz * (0.75 + tw * 0.35);
          const grad = ctx.createRadialGradient(x, y, 0, x, y, r * 1.4);
          grad.addColorStop(0, ink(0.45 * tw)); grad.addColorStop(1, ink(0));
          ctx.fillStyle = grad; ctx.beginPath(); ctx.arc(x, y, r * 1.4, 0, Math.PI * 2); ctx.fill();
          ctx.beginPath();
          ctx.moveTo(x - r, y); ctx.quadraticCurveTo(x, y, x, y - r);
          ctx.quadraticCurveTo(x, y, x + r, y); ctx.quadraticCurveTo(x, y, x, y + r);
          ctx.quadraticCurveTo(x, y, x - r, y);
          ctx.fillStyle = ink(0.8 + tw * 0.65); ctx.fill();
        }
      }
    } else if (kind === 'rings') {
      const step = 24 * s, cx = w * 0.5, cy = h * 0.44, maxR = Math.hypot(w, h) * 0.85, drift = (t * 8 * s) % step;
      for (let r = drift; r < maxR; r += step) {
        if (r < 4) continue;
        ctx.beginPath(); ctx.arc(cx, cy, r, 0, Math.PI * 2);
        ctx.strokeStyle = ink(Math.max(0.15, 1 - r / maxR) * 1.15);
        ctx.lineWidth = r % (step * 3) < step ? 1.5 : 0.85; ctx.stroke();
      }
    } else if (kind === 'spiral') {
      const cx = w * 0.5, cy = h * 0.5, rot = t * 0.14;
      for (let arm = 0; arm < 3; arm++) {
        ctx.beginPath();
        const armOff = (arm * Math.PI * 2) / 3 + rot;
        for (let a = 0; a < 34; a += 0.08) {
          const r = Math.pow(a, 1.18) * 3.2 * s;
          const x = cx + Math.cos(a + armOff) * r, y = cy + Math.sin(a + armOff) * r;
          if (a === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
        }
        ctx.strokeStyle = arm === 1 ? inkSec(0.85) : ink(1.0);
        ctx.lineWidth = arm === 0 ? 1.5 : 1.0; ctx.stroke();
      }
    } else if (kind === 'rays') {
      const cx = w * 0.5, cy = h * 0.08, maxR = Math.hypot(w, h) * 1.15, count = 20, rot = t * 0.04;
      for (let i = 0; i < count; i++) {
        const a1 = (i / count) * Math.PI * 2 + rot, a2 = a1 + (Math.PI / count) * 0.55;
        const grad = ctx.createRadialGradient(cx, cy, 0, cx, cy, maxR);
        grad.addColorStop(0, ink(0.55)); grad.addColorStop(0.55, ink(0.16)); grad.addColorStop(1, ink(0));
        ctx.beginPath(); ctx.moveTo(cx, cy);
        ctx.lineTo(cx + Math.cos(a1) * maxR, cy + Math.sin(a1) * maxR);
        ctx.lineTo(cx + Math.cos(a2) * maxR, cy + Math.sin(a2) * maxR); ctx.closePath();
        ctx.fillStyle = grad; ctx.fill();
      }
    } else if (kind === 'diamonds') {
      const step = 32 * s;
      for (let y = -step; y < h + step; y += step) {
        for (let x = -step; x < w + step; x += step) {
          const cx = x + ((Math.round(y / step) % 2) * step) * 0.5, r = step * 0.44;
          ctx.beginPath(); ctx.moveTo(cx, y - r); ctx.lineTo(cx + r, y); ctx.lineTo(cx, y + r); ctx.lineTo(cx - r, y); ctx.closePath();
          ctx.strokeStyle = ink(0.95); ctx.lineWidth = 1.05; ctx.stroke();
          ctx.beginPath(); ctx.moveTo(cx, y - r * 0.55); ctx.lineTo(cx + r * 0.55, y); ctx.lineTo(cx, y + r * 0.55); ctx.lineTo(cx - r * 0.55, y); ctx.closePath();
          ctx.strokeStyle = ink(0.45); ctx.lineWidth = 0.75; ctx.stroke();
        }
      }
    } else if (kind === 'dots') {
      const step = 18 * s;
      for (let y = step * 0.5; y < h; y += step) {
        for (let x = step * 0.5; x < w; x += step) {
          const wave = 0.55 + 0.45 * Math.sin(x * 0.025 + y * 0.02 - t * 1.1);
          ctx.beginPath(); ctx.arc(x, y, (1.1 + wave * 1.55) * Math.sqrt(s), 0, Math.PI * 2);
          ctx.fillStyle = ink(0.55 + wave * 0.75); ctx.fill();
        }
      }
    } else if (kind === 'grid' || kind === 'blueprint') {
      const step = 24 * s, major = step * 4;
      ctx.strokeStyle = ink(kind === 'blueprint' ? 0.52 : 0.72); ctx.lineWidth = 0.85;
      ctx.beginPath();
      for (let x = 0; x <= w; x += step) { ctx.moveTo(x, 0); ctx.lineTo(x, h); }
      for (let y = 0; y <= h; y += step) { ctx.moveTo(0, y); ctx.lineTo(w, y); }
      ctx.stroke();
      ctx.strokeStyle = ink(1.25); ctx.lineWidth = 1.3;
      ctx.beginPath();
      for (let x = 0; x <= w; x += major) { ctx.moveTo(x, 0); ctx.lineTo(x, h); }
      for (let y = 0; y <= h; y += major) { ctx.moveTo(0, y); ctx.lineTo(w, y); }
      ctx.stroke();
      ctx.fillStyle = ink(1.4);
      for (let x = 0; x <= w; x += major) for (let y = 0; y <= h; y += major) ctx.fillRect(x - 1.5, y - 1.5, 3, 3);
    } else if (kind === 'stripes') {
      const step = 22 * s, drift = (t * 6) % step;
      for (let x = -h - step; x < w + h + step; x += step) {
        ctx.beginPath();
        ctx.moveTo(x + drift, 0); ctx.lineTo(x + drift + step * 0.45, 0);
        ctx.lineTo(x + drift + step * 0.45 + h, h); ctx.lineTo(x + drift + h, h); ctx.closePath();
        ctx.fillStyle = ink(0.32); ctx.fill();
        ctx.beginPath(); ctx.moveTo(x + drift, 0); ctx.lineTo(x + drift + h, h);
        ctx.strokeStyle = ink(0.9); ctx.lineWidth = 1.0; ctx.stroke();
      }
    } else if (kind === 'scanlines') {
      const step = Math.max(3, 4.5 * s);
      ctx.strokeStyle = ink(0.82); ctx.lineWidth = 1.0;
      ctx.beginPath();
      for (let y = 0; y < h; y += step) { ctx.moveTo(0, y); ctx.lineTo(w, y); }
      ctx.stroke();
      const bandY = ((t * 36) % (h + 120)) - 60;
      const grad = ctx.createLinearGradient(0, bandY - 50, 0, bandY + 50);
      grad.addColorStop(0, ink(0)); grad.addColorStop(0.5, ink(0.38)); grad.addColorStop(1, ink(0));
      ctx.fillStyle = grad; ctx.fillRect(0, bandY - 50, w, 100);
    } else if (kind === 'petals' || kind === 'leaves') {
      for (let i = 0; i < 28; i++) {
        const bx = det(i * 5 + 1) * w;
        const by = (det(i * 5 + 2) * (h + 60) + t * (5 + det(i * 5 + 4) * 6)) % (h + 60) - 30;
        const x = bx + Math.sin(t * 0.6 + i) * 10;
        const ang = det(i * 5 + 3) * Math.PI * 2 + Math.sin(t * 0.5 + i) * 0.2;
        const r = (kind === 'petals' ? 11 : 15) * s;
        ctx.save(); ctx.translate(x, by); ctx.rotate(ang);
        ctx.beginPath(); ctx.moveTo(-r, 0); ctx.quadraticCurveTo(0, -r * 0.62, r, 0); ctx.quadraticCurveTo(0, r * 0.62, -r, 0); ctx.closePath();
        ctx.fillStyle = ink(0.18); ctx.fill();
        ctx.strokeStyle = ink(0.95); ctx.lineWidth = 1.05; ctx.stroke();
        if (kind === 'leaves') { ctx.beginPath(); ctx.moveTo(-r * 0.9, 0); ctx.lineTo(r * 0.9, 0); ctx.strokeStyle = ink(0.65); ctx.lineWidth = 0.8; ctx.stroke(); }
        ctx.restore();
      }
    }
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
