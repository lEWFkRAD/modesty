// Theme Background Engine — Real-time WebGL GLSL Fractals + High-Craft Retina Patterns.
// Powers both Theme Studio live Phone/Desktop previews and the live Desktop #chat-pane backdrop.
//
// Architecture:
// - Single shared offscreen WebGL canvas (zero WebGL context-limit issues across thumbnails + previews).
// - Full native devicePixelRatio rendering (no 320px blur cap!) with smooth 4-stop linear-RGB theme ramp.
// - Real-time 60fps GPU shaders for Mandelbrot, morphing Julia Set, Burning Ship, Tricorn, and Newton basins.
// - Full-retina Canvas2D procedural art + living motion for all 5 geometric fractals and all 17 classic patterns.
// - Automatic visibility/view-aware rAF lifecycle (0% GPU usage when hidden or paused).

(function () {
  'use strict';

  const FRACTAL_IDS = new Set([
    'mandelbrot', 'julia', 'burningShip', 'tricorn', 'newton',
    'barnsley', 'sierpinski', 'koch', 'fractalTree', 'apollonian',
  ]);
  const GL_FRACTAL_MODE = {
    mandelbrot: 0,
    julia: 1,
    burningShip: 2,
    tricorn: 3,
    newton: 4,
  };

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
    const r = Math.round(c.r * 255);
    const g = Math.round(c.g * 255);
    const b = Math.round(c.b * 255);
    if (a >= 0.996) return `rgb(${r},${g},${b})`;
    return `rgba(${r},${g},${b},${Number(a.toFixed(3))})`;
  }

  function srgbToLin(c) { return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4); }
  function linToSrgb(x) {
    const v = Math.max(0, x);
    return v <= 0.0031308 ? v * 12.92 : 1.055 * Math.pow(v, 1 / 2.4) - 0.055;
  }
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

    // Rich 4-stop ramp: darkest base -> tinted mid -> motif jewel -> luminous highlight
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

  // ── Shared Hardware-Accelerated WebGL GLSL Fractal Engine ──────────────────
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
    uniform int uMode;
    uniform vec3 uBase;
    uniform vec3 uMid;
    uniform vec3 uAccent;
    uniform vec3 uHighlight;
    uniform vec3 uSecondary;

    vec3 palette(float t, float phase) {
      float x = clamp(t, 0.0, 1.0);
      vec3 c0 = mix(uBase, uMid, smoothstep(0.0, 0.32, x));
      vec3 c1 = mix(c0, uAccent, smoothstep(0.24, 0.68, x));
      vec3 c2 = mix(c1, uHighlight, smoothstep(0.62, 0.94, x));
      float shimmer = 0.5 + 0.5 * sin(phase * 1.45 + uTime * 0.55);
      vec3 iridescent = mix(c2, mix(uSecondary, uHighlight, 0.45), shimmer * 0.18 * smoothstep(0.2, 0.9, x));
      return iridescent;
    }

    void main() {
      vec2 p = (vUv - 0.5) * vec2(uRes.x / max(uRes.y, 1.0), 1.0);
      float zScale = max(0.35, uZoom) * max(0.35, uZoom);
      // Gentle living breathing zoom so animated fractals feel organic, never dizzying
      float breath = 1.0 + 0.065 * sin(uTime * 0.35);

      if (uMode == 4) {
        // Newton fractal z^3 - e^(i * angle) = 0 with softly orbiting roots
        float viewH = 2.65 / (zScale * breath);
        vec2 z = p * viewH;
        float rot = uTime * 0.16;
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
        float ridge = exp(-abs(smoothT - 0.52) * 8.0) * 0.25;
        vec3 col = mix(uBase, bCol, smoothT * 0.88) + uHighlight * ridge;
        gl_FragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
        return;
      }

      vec2 z = vec2(0.0);
      vec2 c = vec2(0.0);
      float maxIter = 128.0;

      if (uMode == 0) {
        // Mandelbrot — Seahorse Valley filigree with silky slow breathing zoom
        float viewH = 0.22 / (zScale * breath);
        vec2 center = vec2(-0.743643887, 0.131825904);
        c = center + p * viewH;
        z = vec2(0.0);
        maxIter = 140.0;
      } else if (uMode == 1) {
        // Julia Set — live organic c(t) orbit creating breathing luminous silk
        float viewH = 2.75 / (zScale * breath);
        z = p * viewH;
        float a = uTime * 0.28;
        c = vec2(-0.742 + 0.042 * cos(a), 0.184 + 0.046 * sin(a * 0.83));
        maxIter = 128.0;
      } else if (uMode == 2) {
        // Burning Ship — Fleet off the hull
        float viewH = 0.20 / (zScale * breath);
        vec2 center = vec2(-1.762, -0.028);
        c = center + vec2(p.x, -p.y) * viewH;
        z = vec2(0.0);
        maxIter = 140.0;
      } else {
        // Tricorn (Mandelbar) — gentle rotational shimmer
        float viewH = 2.95 / (zScale * breath);
        float ang = uTime * 0.07;
        mat2 R = mat2(cos(ang), -sin(ang), sin(ang), cos(ang));
        c = vec2(-0.18, 0.0) + (R * p) * viewH;
        z = vec2(0.0);
        maxIter = 112.0;
      }

      float iter = 0.0;
      float mag2 = 0.0;
      float minTrap = 1e6;
      bool escaped = false;

      for (int i = 0; i < 140; i++) {
        if (float(i) >= maxIter) break;
        if (uMode == 2) {
          z = abs(z);
        } else if (uMode == 3) {
          z.y = -z.y;
        }
        z = vec2(z.x * z.x - z.y * z.y, 2.0 * z.x * z.y) + c;
        mag2 = dot(z, z);
        minTrap = min(minTrap, abs(z.y) + abs(z.x) * 0.35);
        iter = float(i) + 1.0;
        if (mag2 > 256.0) {
          escaped = true;
          break;
        }
      }

      if (!escaped) {
        // Subtle glowing orbit-trap core inside set rather than flat black void
        float core = exp(-minTrap * 3.8) * 0.24;
        vec3 col = mix(uBase, uMid, core);
        gl_FragColor = vec4(col, 1.0);
      } else {
        float logZn = log(mag2) * 0.5;
        float nu = log(max(logZn / log(2.0), 1e-6)) / log(2.0);
        float mu = max(0.0, iter + 1.0 - nu);
        float t = 1.0 - exp(-mu * 0.045);
        float filament = exp(-minTrap * 6.0) * 0.32;
        vec3 col = palette(t, mu * 0.42);
        col += uHighlight * filament * smoothstep(0.08, 0.7, t);
        // Subtle harmonic contour ripple
        float wave = 0.94 + 0.06 * sin(mu * 0.95 - uTime * 0.7);
        gl_FragColor = vec4(clamp(col * wave, 0.0, 1.0), 1.0);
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
        alpha: false,
        antialias: true,
        depth: false,
        stencil: false,
        preserveDrawingBuffer: true,
        powerPreference: 'high-performance',
      });
      if (!gl) { glUnavailable = true; return null; }

      const compile = (type, src) => {
        const sh = gl.createShader(type);
        gl.shaderSource(sh, src);
        gl.compileShader(sh);
        if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
          gl.deleteShader(sh);
          return null;
        }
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
        canvas,
        gl,
        prog,
        uRes: gl.getUniformLocation(prog, 'uRes'),
        uTime: gl.getUniformLocation(prog, 'uTime'),
        uZoom: gl.getUniformLocation(prog, 'uZoom'),
        uMode: gl.getUniformLocation(prog, 'uMode'),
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

  function renderGLFractal(kind, doc, motifHex, stopHexes, scale, w, h, timeSec) {
    const s = initSharedGL();
    if (!s) return null;
    const mode = GL_FRACTAL_MODE[kind];
    if (mode === undefined) return null;

    // Native full-retina crispness up to 1920px long edge!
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
    gl.viewport(0, 0, rw, rh);
    gl.useProgram(s.prog);
    gl.uniform2f(s.uRes, rw, rh);
    gl.uniform1f(s.uTime, timeSec || 0);
    gl.uniform1f(s.uZoom, Math.max(0.45, Math.min(2.2, Number(scale) || 1)));
    gl.uniform1i(s.uMode, mode);
    gl.uniform3fv(s.uBase, pal.base);
    gl.uniform3fv(s.uMid, pal.mid);
    gl.uniform3fv(s.uAccent, pal.accent);
    gl.uniform3fv(s.uHighlight, pal.highlight);
    gl.uniform3fv(s.uSecondary, pal.secondary);
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    return s.canvas;
  }

  // High-res CPU fallback ONLY if WebGL is completely disabled in environment
  const CPU_FALLBACK_CACHE = new Map();
  function renderCpuFractalFallback(kind, doc, motifHex, stopHexes, scale, w, h, timeSec) {
    const maxEdge = Math.min(640, Math.max(120, Math.max(w, h)));
    const aspect = w / Math.max(1, h);
    const rw = aspect >= 1 ? Math.round(maxEdge / 4) * 4 : Math.max(64, Math.round((maxEdge * aspect) / 4) * 4);
    const rh = aspect >= 1 ? Math.max(64, Math.round((maxEdge / aspect) / 4) * 4) : Math.round(maxEdge / 4) * 4;
    const tBucket = Math.round((timeSec || 0) * 6);
    const key = `${kind}|${motifHex}|${(stopHexes || []).join(',')}|${Math.round(scale * 20)}|${rw}x${rh}|${tBucket}`;
    if (CPU_FALLBACK_CACHE.has(key)) return CPU_FALLBACK_CACHE.get(key);

    const off = document.createElement('canvas');
    off.width = rw; off.height = rh;
    const ctx = off.getContext('2d');
    const img = ctx.createImageData(rw, rh);
    const data = img.data;
    const pal = buildPaletteVectors(doc, motifHex, stopHexes);
    const zoom = Math.max(0.45, Number(scale) || 1) ** 2;
    const a = (timeSec || 0) * 0.28;
    const juliaC = [-0.742 + 0.042 * Math.cos(a), 0.184 + 0.046 * Math.sin(a * 0.83)];
    const invLog2 = 1 / Math.log(2);

    const sampleRamp = (t) => {
      const x = Math.max(0, Math.min(1, t));
      const lerp = (u, v, k) => [u[0] + (v[0] - u[0]) * k, u[1] + (v[1] - u[1]) * k, u[2] + (v[2] - u[2]) * k];
      if (x < 0.35) return lerp(pal.base, pal.mid, x / 0.35);
      if (x < 0.72) return lerp(pal.mid, pal.accent, (x - 0.35) / 0.37);
      return lerp(pal.accent, pal.highlight, (x - 0.72) / 0.28);
    };

    for (let py = 0; py < rh; py++) {
      const ny = (py / Math.max(1, rh - 1) - 0.5);
      for (let px = 0; px < rw; px++) {
        const nx = (px / Math.max(1, rw - 1) - 0.5) * (rw / rh);
        const idx = (py * rw + px) * 4;
        if (kind === 'newton') {
          let zr = nx * (2.65 / zoom), zi = -ny * (2.65 / zoom);
          let iter = 0, basin = 0;
          const roots = [[1, 0], [-0.5, 0.866025], [-0.5, -0.866025]];
          for (; iter < 32; iter++) {
            const zr2 = zr * zr, zi2 = zi * zi;
            const dRe = 3 * (zr2 - zi2), dIm = 6 * zr * zi;
            const den = dRe * dRe + dIm * dIm + 1e-9;
            const fRe = zr * (zr2 - 3 * zi2) - 1, fIm = zi * (3 * zr2 - zi2);
            zr -= (fRe * dRe + fIm * dIm) / den;
            zi -= (fIm * dRe - fRe * dIm) / den;
            let hit = -1;
            for (let k = 0; k < 3; k++) {
              const dr = zr - roots[k][0], di = zi - roots[k][1];
              if (dr * dr + di * di < 1e-4) { hit = k; break; }
            }
            if (hit >= 0) { basin = hit; break; }
          }
          const sh = Math.pow(1 - iter / 32, 1.3);
          const bc = basin === 0 ? pal.accent : basin === 1 ? pal.secondary : pal.highlight;
          data[idx] = Math.round((pal.base[0] * (1 - sh) + bc[0] * sh) * 255);
          data[idx + 1] = Math.round((pal.base[1] * (1 - sh) + bc[1] * sh) * 255);
          data[idx + 2] = Math.round((pal.base[2] * (1 - sh) + bc[2] * sh) * 255);
          data[idx + 3] = 255;
          continue;
        }
        let zr = 0, zi = 0, cr = 0, ci = 0, maxIter = 92;
        if (kind === 'mandelbrot') { cr = -0.74364 + nx * (0.22 / zoom); ci = 0.13183 - ny * (0.22 / zoom); maxIter = 110; }
        else if (kind === 'julia') { zr = nx * (2.75 / zoom); zi = -ny * (2.75 / zoom); cr = juliaC[0]; ci = juliaC[1]; }
        else if (kind === 'burningShip') { cr = -1.762 + nx * (0.20 / zoom); ci = -0.028 + ny * (0.20 / zoom); maxIter = 110; }
        else { cr = -0.18 + nx * (2.95 / zoom); ci = -ny * (2.95 / zoom); }

        let iter = 0, mag2 = 0;
        while (iter < maxIter && mag2 <= 256) {
          if (kind === 'burningShip') { zr = Math.abs(zr); zi = Math.abs(zi); }
          if (kind === 'tricorn') zi = -zi;
          const nr = zr * zr - zi * zi + cr;
          zi = 2 * zr * zi + ci;
          zr = nr;
          mag2 = zr * zr + zi * zi;
          iter++;
        }
        const col = iter >= maxIter
          ? pal.base
          : sampleRamp(1 - Math.exp(-Math.max(0, iter + 1 - Math.log(Math.log(Math.sqrt(mag2))) * invLog2) * 0.045));
        data[idx] = Math.round(col[0] * 255);
        data[idx + 1] = Math.round(col[1] * 255);
        data[idx + 2] = Math.round(col[2] * 255);
        data[idx + 3] = 255;
      }
    }
    ctx.putImageData(img, 0, 0);
    if (CPU_FALLBACK_CACHE.size > 36) CPU_FALLBACK_CACHE.delete(CPU_FALLBACK_CACHE.keys().next().value);
    CPU_FALLBACK_CACHE.set(key, off);
    return off;
  }

  // ── Full-Retina Geometric Fractals (Animated + Multi-layer Glow) ───────────
  function drawGeometricFractal(ctx, kind, doc, motifHex, stopHexes, scale, w, h, timeSec) {
    const s = Math.max(0.45, Math.min(2.2, Number(scale) || 1));
    const t = timeSec || 0;
    const pal = buildPaletteVectors(doc, motifHex, stopHexes);
    const alpha = Math.max(0.18, Math.min(1, pal.motifAlpha > 0.02 ? Math.min(1, pal.motifAlpha * 2.2) : 0.6));
    const rgbCss = (v, a) => `rgba(${Math.round(v[0] * 255)},${Math.round(v[1] * 255)},${Math.round(v[2] * 255)},${(a * alpha).toFixed(3)})`;

    ctx.save();
    if (kind === 'barnsley') {
      // High-density native-DPR Barnsley Fern with gentle living breeze sway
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
        const bend = sway * y * y * 0.14;
        const px = w * 0.51 + (x + bend) * sc;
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
          ctx.beginPath();
          ctx.moveTo(x1, y1); ctx.lineTo(x2, y2); ctx.lineTo(x3, y3); ctx.closePath();
          ctx.fill();
          ctx.stroke();
          return;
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
      // Nested rotating crystalline Koch snowflakes with soft highlight halo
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
        ctx.fillStyle = rgbCss(tier.col, tier.fill);
        ctx.fill();
        ctx.strokeStyle = rgbCss(tier.col, tier.stroke);
        ctx.lineWidth = Math.max(1.0, Math.min(w, h) / 360);
        ctx.stroke();
      }
    } else if (kind === 'fractalTree') {
      // Swaying organic recursive tree with luminous canopy blossoms
      const maxDepth = Math.min(w, h) > 220 ? 10 : 8;
      const wind = Math.sin(t * 0.9) * 0.055;
      const branch = (x, y, len, ang, depth) => {
        if (depth <= 0 || len < 1.5) return;
        const x2 = x + Math.cos(ang) * len;
        const y2 = y + Math.sin(ang) * len;
        const prog = 1 - depth / maxDepth;
        ctx.beginPath();
        ctx.moveTo(x, y); ctx.lineTo(x2, y2);
        ctx.strokeStyle = rgbCss(prog > 0.6 ? pal.highlight : pal.accent, 0.38 + prog * 0.56);
        ctx.lineWidth = Math.max(0.75, depth * (Math.min(w, h) / 420));
        ctx.lineCap = 'round';
        ctx.stroke();
        if (depth <= 2) {
          ctx.beginPath();
          ctx.arc(x2, y2, Math.max(1.4, Math.min(w, h) / 220), 0, Math.PI * 2);
          ctx.fillStyle = rgbCss(pal.highlight, 0.45);
          ctx.fill();
        }
        const sway = wind * (1.2 - depth / maxDepth);
        branch(x2, y2, len * 0.73, ang - 0.39 + sway, depth - 1);
        branch(x2, y2, len * 0.73, ang + 0.35 + sway, depth - 1);
      };
      branch(w * 0.5, h * 0.96, Math.min(w, h) * 0.25 * s, -Math.PI / 2, maxDepth);
    } else if (kind === 'apollonian') {
      // Precision rotating Apollonian circle gasket with concentric glow rings
      const rot = t * 0.06;
      const maxDepth = Math.min(w, h) > 220 ? 5 : 4;
      const drawGasket = (cx, cy, r, depth) => {
        if (depth <= 0 || r < 2.0) return;
        const k = 1 - depth / maxDepth;
        ctx.beginPath();
        ctx.arc(cx, cy, r, 0, Math.PI * 2);
        ctx.fillStyle = rgbCss(k > 0.5 ? pal.secondary : pal.accent, 0.12 + k * 0.10);
        ctx.fill();
        ctx.strokeStyle = rgbCss(k > 0.5 ? pal.highlight : pal.accent, 0.45 + k * 0.45);
        ctx.lineWidth = Math.max(0.75, depth * (Math.min(w, h) / 600));
        ctx.stroke();
        const subR = r * 0.4641;
        const dist = r - subR;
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
  function drawClassicMotif(ctx, kind, doc, motifHex, scale, w, h, timeSec) {
    const s = Math.max(0.45, Math.min(2.2, Number(scale) || 1));
    const t = timeSec || 0;
    const m = parseHex(motifHex || '#2EFFFFFF');
    const sec = parseHex((doc && doc.colors && doc.colors.secondary) || motifHex || '#FF3B82F6');
    const baseA = Math.max(0.06, Math.min(0.85, m.a));
    const ink = (mult = 1) => `rgba(${Math.round(m.r * 255)},${Math.round(m.g * 255)},${Math.round(m.b * 255)},${Math.min(1, baseA * mult).toFixed(3)})`;
    const inkSec = (mult = 1) => `rgba(${Math.round(sec.r * 255)},${Math.round(sec.g * 255)},${Math.round(sec.b * 255)},${Math.min(1, baseA * mult).toFixed(3)})`;

    ctx.save();
    ctx.lineCap = 'round';
    ctx.lineJoin = 'round';

    if (kind === 'contour') {
      // Multi-octave flowing topographic elevation strata + crisp isolines
      const rows = 18;
      const stepY = h / rows;
      const amp = 16 * s;
      for (let r = -2; r <= rows + 2; r++) {
        const y0 = r * stepY;
        const isMajor = r % 4 === 0;
        ctx.beginPath();
        for (let x = 0; x <= w; x += 6) {
          const nx = x * 0.011 / s;
          const y = y0
            + Math.sin(nx + r * 0.55 + t * 0.35) * amp
            + Math.cos(nx * 0.52 - r * 0.35 - t * 0.22) * amp * 0.6
            + Math.sin(nx * 2.1 + r * 1.1) * amp * 0.18;
          if (x === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
        }
        ctx.strokeStyle = isMajor ? ink(1.35) : ink(0.68);
        ctx.lineWidth = isMajor ? 1.5 : 0.85;
        ctx.stroke();
        if (isMajor) {
          ctx.lineTo(w, h); ctx.lineTo(0, h); ctx.closePath();
          ctx.fillStyle = ink(0.10);
          ctx.fill();
        }
      }
    } else if (kind === 'waves') {
      // Layered translucent silk ocean ribbons drifting smoothly
      const layers = 9;
      for (let i = 0; i < layers; i++) {
        const baseY = (i + 1.2) * (h / (layers + 1));
        const amp = (10 + i * 1.4) * s;
        const speed = (0.35 + (i % 3) * 0.16) * (i % 2 ? 1 : -1);
        ctx.beginPath();
        for (let x = 0; x <= w; x += 5) {
          const y = baseY
            + Math.sin(x * 0.018 / s + t * speed + i * 0.8) * amp
            + Math.cos(x * 0.009 / s - t * speed * 0.6 + i) * amp * 0.45;
          if (x === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
        }
        ctx.strokeStyle = i % 3 === 0 ? inkSec(1.1) : ink(1.0);
        ctx.lineWidth = i % 2 === 0 ? 1.4 : 0.9;
        ctx.stroke();
        ctx.lineTo(w, h); ctx.lineTo(0, h); ctx.closePath();
        ctx.fillStyle = ink(0.09);
        ctx.fill();
      }
    } else if (kind === 'hex') {
      // Precision architectural honeycomb with softly shimmering active cells
      const rad = 20 * s;
      const dx = rad * 1.5;
      const dy = rad * Math.sqrt(3);
      ctx.lineWidth = 1.05;
      for (let col = -1; col * dx < w + rad; col++) {
        for (let row = -1; row * dy < h + rad; row++) {
          const cx = col * dx;
          const cy = row * dy + (Math.abs(col) % 2 ? dy * 0.5 : 0);
          const seed = det(col * 31 + row * 17 + 7);
          const glow = Math.pow(0.5 + 0.5 * Math.sin(t * 0.85 + seed * 12.0), 4.0);
          ctx.beginPath();
          for (let i = 0; i < 6; i++) {
            const a = (Math.PI / 3) * i;
            const px = cx + rad * Math.cos(a), py = cy + rad * Math.sin(a);
            if (i === 0) ctx.moveTo(px, py); else ctx.lineTo(px, py);
          }
          ctx.closePath();
          if (seed > 0.72) {
            ctx.fillStyle = ink(0.14 + glow * 0.34);
            ctx.fill();
          }
          ctx.strokeStyle = ink(0.75 + glow * 0.45);
          ctx.stroke();
        }
      }
    } else if (kind === 'circuit') {
      // Authentic 45-degree chamfered PCB traces + glowing pads + animated signal pulses
      const step = 28 * s;
      const cols = Math.max(4, Math.ceil(w / step));
      const rows = Math.max(4, Math.ceil(h / step));
      const count = Math.min(48, Math.max(16, Math.round((cols * rows) * 0.32)));
      for (let i = 0; i < count; i++) {
        const gx = Math.floor(det(i * 5 + 1) * cols) * step;
        const gy = Math.floor(det(i * 5 + 2) * rows) * step;
        const dirX = det(i * 5 + 3) > 0.5 ? 1 : -1;
        const dirY = det(i * 5 + 4) > 0.5 ? 1 : -1;
        const len1 = (1 + Math.floor(det(i * 5 + 5) * 2)) * step;
        const x1 = gx + len1 * dirX, y1 = gy;
        const x2 = x1 + step * 0.7 * dirX, y2 = y1 + step * 0.7 * dirY;
        const x3 = x2 + step * dirX, y3 = y2;

        ctx.beginPath();
        ctx.moveTo(gx, gy); ctx.lineTo(x1, y1); ctx.lineTo(x2, y2); ctx.lineTo(x3, y3);
        ctx.strokeStyle = ink(0.85);
        ctx.lineWidth = 1.25;
        ctx.stroke();

        // Solder pads
        ctx.beginPath(); ctx.arc(gx, gy, 2.6, 0, Math.PI * 2);
        ctx.fillStyle = ink(1.2); ctx.fill();
        ctx.beginPath(); ctx.arc(x3, y3, 3.0, 0, Math.PI * 2);
        ctx.strokeStyle = ink(1.25); ctx.lineWidth = 1.2; ctx.stroke();

        // Living signal pulse gliding along trace
        const p = (t * (0.28 + det(i * 9) * 0.25) + det(i * 11)) % 1;
        const px = p < 0.45 ? gx + (x1 - gx) * (p / 0.45)
          : p < 0.72 ? x1 + (x2 - x1) * ((p - 0.45) / 0.27)
          : x2 + (x3 - x2) * ((p - 0.72) / 0.28);
        const py = p < 0.45 ? gy
          : p < 0.72 ? y1 + (y2 - y1) * ((p - 0.45) / 0.27)
          : y2;
        ctx.beginPath(); ctx.arc(px, py, 2.8, 0, Math.PI * 2);
        ctx.fillStyle = i % 3 === 0 ? inkSec(1.8) : ink(1.9);
        ctx.fill();
      }
    } else if (kind === 'stars' || kind === 'sparkle') {
      // 3-layer parallax starfield / astroid sparkle flares with gentle twinkle
      const count = kind === 'stars' ? 90 : 34;
      for (let i = 0; i < count; i++) {
        const x = det(i * 7 + 1) * w;
        const y = det(i * 7 + 2) * h;
        const tw = 0.5 + 0.5 * Math.sin(t * (1.2 + det(i * 7 + 4) * 2.2) + det(i * 7 + 5) * 10);
        const sz = (kind === 'stars' ? (0.8 + det(i * 7 + 3) * 2.0) : (4.5 + det(i * 7 + 3) * 7.5)) * s;
        if (kind === 'stars' && det(i * 7 + 6) < 0.82) {
          ctx.beginPath(); ctx.arc(x, y, sz * (0.65 + tw * 0.45), 0, Math.PI * 2);
          ctx.fillStyle = i % 5 === 0 ? inkSec(0.55 + tw * 0.9) : ink(0.45 + tw * 0.95);
          ctx.fill();
        } else {
          // 4-point crisp astroid flare + radial soft halo
          const r = sz * (0.75 + tw * 0.35);
          const grad = ctx.createRadialGradient(x, y, 0, x, y, r * 1.4);
          grad.addColorStop(0, ink(0.45 * tw));
          grad.addColorStop(1, ink(0));
          ctx.fillStyle = grad;
          ctx.beginPath(); ctx.arc(x, y, r * 1.4, 0, Math.PI * 2); ctx.fill();

          ctx.beginPath();
          ctx.moveTo(x - r, y); ctx.quadraticCurveTo(x, y, x, y - r);
          ctx.quadraticCurveTo(x, y, x + r, y);
          ctx.quadraticCurveTo(x, y, x, y + r);
          ctx.quadraticCurveTo(x, y, x - r, y);
          ctx.fillStyle = ink(0.8 + tw * 0.65);
          ctx.fill();
        }
      }
    } else if (kind === 'rings') {
      // Architectural expanding ripples with harmonic alpha falloff
      const step = 24 * s;
      const cx = w * 0.5, cy = h * 0.44;
      const maxR = Math.hypot(w, h) * 0.85;
      const drift = (t * 8 * s) % step;
      for (let r = drift; r < maxR; r += step) {
        if (r < 4) continue;
        const fade = Math.max(0.15, 1 - r / maxR);
        ctx.beginPath(); ctx.arc(cx, cy, r, 0, Math.PI * 2);
        ctx.strokeStyle = ink(fade * 1.15);
        ctx.lineWidth = r % (step * 3) < step ? 1.5 : 0.85;
        ctx.stroke();
      }
    } else if (kind === 'spiral') {
      // Dual golden logarithmic spiral arms turning smoothly
      const cx = w * 0.5, cy = h * 0.5;
      const rot = t * 0.14;
      for (let arm = 0; arm < 3; arm++) {
        ctx.beginPath();
        const armOff = (arm * Math.PI * 2) / 3 + rot;
        for (let a = 0; a < 34; a += 0.08) {
          const r = Math.pow(a, 1.18) * 3.2 * s;
          const x = cx + Math.cos(a + armOff) * r;
          const y = cy + Math.sin(a + armOff) * r;
          if (a === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
        }
        ctx.strokeStyle = arm === 1 ? inkSec(0.85) : ink(1.0);
        ctx.lineWidth = arm === 0 ? 1.5 : 1.0;
        ctx.stroke();
      }
    } else if (kind === 'rays') {
      // Feathered cathedral sunburst rays slowly rotating
      const cx = w * 0.5, cy = h * 0.08;
      const maxR = Math.hypot(w, h) * 1.15;
      const count = 20;
      const rot = t * 0.04;
      for (let i = 0; i < count; i++) {
        const a1 = (i / count) * Math.PI * 2 + rot;
        const a2 = a1 + (Math.PI / count) * 0.55;
        const grad = ctx.createRadialGradient(cx, cy, 0, cx, cy, maxR);
        grad.addColorStop(0, ink(0.55));
        grad.addColorStop(0.55, ink(0.16));
        grad.addColorStop(1, ink(0));
        ctx.beginPath();
        ctx.moveTo(cx, cy);
        ctx.lineTo(cx + Math.cos(a1) * maxR, cy + Math.sin(a1) * maxR);
        ctx.lineTo(cx + Math.cos(a2) * maxR, cy + Math.sin(a2) * maxR);
        ctx.closePath();
        ctx.fillStyle = grad;
        ctx.fill();
      }
    } else if (kind === 'diamonds') {
      // Art Deco double-line faceted diamond lattice
      const step = 32 * s;
      for (let y = -step; y < h + step; y += step) {
        for (let x = -step; x < w + step; x += step) {
          const cx = x + ((Math.round(y / step) % 2) * step) * 0.5;
          const r = step * 0.44;
          ctx.beginPath();
          ctx.moveTo(cx, y - r); ctx.lineTo(cx + r, y); ctx.lineTo(cx, y + r); ctx.lineTo(cx - r, y); ctx.closePath();
          ctx.strokeStyle = ink(0.95); ctx.lineWidth = 1.05; ctx.stroke();
          ctx.beginPath();
          ctx.moveTo(cx, y - r * 0.55); ctx.lineTo(cx + r * 0.55, y); ctx.lineTo(cx, y + r * 0.55); ctx.lineTo(cx - r * 0.55, y); ctx.closePath();
          ctx.strokeStyle = ink(0.45); ctx.lineWidth = 0.75; ctx.stroke();
        }
      }
    } else if (kind === 'dots') {
      // Breathing halftone dot wave matrix
      const step = 18 * s;
      for (let y = step * 0.5; y < h; y += step) {
        for (let x = step * 0.5; x < w; x += step) {
          const wave = 0.55 + 0.45 * Math.sin(x * 0.025 + y * 0.02 - t * 1.1);
          const rad = (1.1 + wave * 1.55) * Math.sqrt(s);
          ctx.beginPath(); ctx.arc(x, y, rad, 0, Math.PI * 2);
          ctx.fillStyle = ink(0.55 + wave * 0.75);
          ctx.fill();
        }
      }
    } else if (kind === 'grid' || kind === 'blueprint') {
      const step = 24 * s;
      ctx.strokeStyle = ink(kind === 'blueprint' ? 0.52 : 0.72);
      ctx.lineWidth = 0.85;
      ctx.beginPath();
      for (let x = 0; x <= w; x += step) { ctx.moveTo(x, 0); ctx.lineTo(x, h); }
      for (let y = 0; y <= h; y += step) { ctx.moveTo(0, y); ctx.lineTo(w, y); }
      ctx.stroke();

      const major = step * 4;
      ctx.strokeStyle = ink(1.25);
      ctx.lineWidth = 1.3;
      ctx.beginPath();
      for (let x = 0; x <= w; x += major) { ctx.moveTo(x, 0); ctx.lineTo(x, h); }
      for (let y = 0; y <= h; y += major) { ctx.moveTo(0, y); ctx.lineTo(w, y); }
      ctx.stroke();

      // Precision intersection crosshairs
      ctx.fillStyle = ink(1.4);
      for (let x = 0; x <= w; x += major) {
        for (let y = 0; y <= h; y += major) {
          ctx.fillRect(x - 1.5, y - 1.5, 3, 3);
        }
      }
    } else if (kind === 'stripes') {
      const step = 22 * s;
      const drift = (t * 6) % step;
      for (let x = -h - step; x < w + h + step; x += step) {
        ctx.beginPath();
        ctx.moveTo(x + drift, 0); ctx.lineTo(x + drift + step * 0.45, 0);
        ctx.lineTo(x + drift + step * 0.45 + h, h); ctx.lineTo(x + drift + h, h);
        ctx.closePath();
        ctx.fillStyle = ink(0.32);
        ctx.fill();
        ctx.beginPath();
        ctx.moveTo(x + drift, 0); ctx.lineTo(x + drift + h, h);
        ctx.strokeStyle = ink(0.9); ctx.lineWidth = 1.0; ctx.stroke();
      }
    } else if (kind === 'scanlines') {
      const step = Math.max(3, 4.5 * s);
      ctx.strokeStyle = ink(0.82); ctx.lineWidth = 1.0;
      ctx.beginPath();
      for (let y = 0; y < h; y += step) { ctx.moveTo(0, y); ctx.lineTo(w, y); }
      ctx.stroke();
      // Subtle rolling phosphor sheen band
      const bandY = ((t * 36) % (h + 120)) - 60;
      const grad = ctx.createLinearGradient(0, bandY - 50, 0, bandY + 50);
      grad.addColorStop(0, ink(0));
      grad.addColorStop(0.5, ink(0.38));
      grad.addColorStop(1, ink(0));
      ctx.fillStyle = grad;
      ctx.fillRect(0, bandY - 50, w, 100);
    } else if (kind === 'petals' || kind === 'leaves') {
      // Delicate botanical silhouettes drifting softly
      const count = 28;
      for (let i = 0; i < count; i++) {
        const bx = det(i * 5 + 1) * w;
        const by = (det(i * 5 + 2) * (h + 60) + t * (5 + det(i * 5 + 4) * 6)) % (h + 60) - 30;
        const x = bx + Math.sin(t * 0.6 + i) * 10;
        const ang = det(i * 5 + 3) * Math.PI * 2 + Math.sin(t * 0.5 + i) * 0.2;
        const r = (kind === 'petals' ? 11 : 15) * s;
        ctx.save();
        ctx.translate(x, by);
        ctx.rotate(ang);
        ctx.beginPath();
        ctx.moveTo(-r, 0);
        ctx.quadraticCurveTo(0, -r * 0.62, r, 0);
        ctx.quadraticCurveTo(0, r * 0.62, -r, 0);
        ctx.closePath();
        ctx.fillStyle = ink(0.18);
        ctx.fill();
        ctx.strokeStyle = ink(0.95);
        ctx.lineWidth = 1.05;
        ctx.stroke();
        if (kind === 'leaves') {
          ctx.beginPath(); ctx.moveTo(-r * 0.9, 0); ctx.lineTo(r * 0.9, 0);
          ctx.strokeStyle = ink(0.65); ctx.lineWidth = 0.8; ctx.stroke();
        }
        ctx.restore();
      }
    }
    ctx.restore();
  }

  const loadedImages = new Map();

  function renderFrame(canvas, doc, timeSec) {
    if (!canvas || !doc) return;
    const rect = canvas.getBoundingClientRect();
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const cssW = rect.width || (canvas.width / dpr) || 260;
    const cssH = rect.height || (canvas.height / dpr) || 180;
    const w = Math.max(64, Math.round(cssW * dpr));
    const h = Math.max(48, Math.round(cssH * dpr));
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
      const pHex = bg.patternColor || '#2EFFFFFF';
      const pRgba = parseHex(pHex);
      const stops = (bg.colors && bg.colors.length >= 2) ? bg.colors : [doc.colors.background, doc.colors.backgroundDeep];
      if (GL_FRACTAL_MODE[bg.pattern] !== undefined) {
        const bmp = renderGLFractal(bg.pattern, doc, pHex, stops, bg.patternScale || 1, w, h, timeSec || 0)
          || renderCpuFractalFallback(bg.pattern, doc, pHex, stops, bg.patternScale || 1, w, h, timeSec || 0);
        ctx.save();
        ctx.globalAlpha = Math.max(0.16, Math.min(1, pRgba.a > 0.02 ? Math.min(1, pRgba.a * 2.5) : 0.65));
        ctx.drawImage(bmp, 0, 0, w, h);
        ctx.restore();
      } else if (FRACTAL_IDS.has(bg.pattern)) {
        drawGeometricFractal(ctx, bg.pattern, doc, pHex, stops, bg.patternScale || 1, w, h, timeSec || 0);
      } else {
        ctx.save();
        ctx.scale(dpr, dpr);
        drawClassicMotif(ctx, bg.pattern, doc, pHex, bg.patternScale || 1, w / dpr, h / dpr, timeSec || 0);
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
        if (dim > 0) {
          ctx.fillStyle = `rgba(0,0,0,${Math.min(0.85, dim)})`;
          ctx.fillRect(0, 0, w, h);
        }
      };
      const cached = loadedImages.get(bg._dataUrl);
      if (cached && cached.complete) drawImg(cached);
      else {
        const img = new Image();
        img.onload = () => { loadedImages.set(bg._dataUrl, img); drawImg(img); };
        img.src = bg._dataUrl;
      }
    }
  }

  // Visibility-aware 60fps animation controller for any live canvas
  function createAnimator(getCanvasesAndDocs, options) {
    const opts = options || {};
    let rafId = 0;
    let running = false;
    let startMs = performance.now();
    let elapsedSec = 0;

    function tick(now) {
      if (!running) return;
      rafId = requestAnimationFrame(tick);
      if (document.hidden) return;
      if (opts.onlyWhenView && document.body.dataset.activeView !== opts.onlyWhenView) return;

      const items = getCanvasesAndDocs();
      if (!items || !items.length) return;
      const dt = Math.min(0.05, Math.max(0, (now - startMs) / 1000));
      startMs = now;
      elapsedSec += dt;

      for (const item of items) {
        if (!item || !item.canvas || !item.canvas.isConnected || !item.doc) continue;
        const animLvl = (item.doc.effects && item.doc.effects.animation) || 'full';
        const isAnimatedBg = item.doc.background && item.doc.background.type === 'pattern';
        if (!isAnimatedBg || animLvl === 'off' || opts.isPaused && opts.isPaused()) continue;
        const speed = animLvl === 'reduced' ? 0.30 : 1.0;
        renderFrame(item.canvas, item.doc, elapsedSec * speed);
      }
    }

    return {
      start() {
        if (running) return;
        running = true;
        startMs = performance.now();
        rafId = requestAnimationFrame(tick);
      },
      stop() {
        running = false;
        if (rafId) { cancelAnimationFrame(rafId); rafId = 0; }
      },
      isRunning() { return running; },
      currentTime() { return elapsedSec; },
    };
  }

  window.ThemeBgEngine = {
    FRACTAL_IDS,
    GL_FRACTAL_MODE,
    renderFrame,
    createAnimator,
    hasWebGL: () => Boolean(initSharedGL()),
  };
})();
