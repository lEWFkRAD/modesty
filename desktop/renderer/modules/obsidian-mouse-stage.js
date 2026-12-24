/* Modesty Desktop - Canonical Geometric Faceted Obsidian Mouse Stage (Zero-Build)
 * Uses the exact canonical 283-vertex / 514-triangle / 532-edge / 13-bone crystal mesh
 * from ObsidianMouseHologram.swift (loaded via obsidian-mouse-mesh.js).
 * - Flat-shaded translucent obsidian facets + glowing geometric polygon wireframes + vertex nodes
 * - Zero organic eyeballs, eyelids, brows, or cartoon toys
 * - Theme-aware palette: crisp graphite-obsidian + vermilion crown on light/Instrument themes,
 *   luminous smoked-obsidian + cyan/vermilion wireframe on dark themes
 * - 0% idle CPU when paused, hidden, or under prefers-reduced-motion
 */
(() => {
  'use strict';

  const PI = Math.PI;
  const TAU = Math.PI * 2;
  const BONE_COUNT = 13;

  function clamp(v, lo, hi) {
    return v < lo ? lo : v > hi ? hi : v;
  }

  function lerp(a, b, t) {
    return a + (b - a) * t;
  }

  function getMeshData() {
    if (typeof window !== 'undefined' && window.ModestyObsidianMouseMesh) {
      return window.ModestyObsidianMouseMesh;
    }
    if (typeof require === 'function') {
      try {
        return require('./obsidian-mouse-mesh.js');
      } catch {}
    }
    return null;
  }

  function rotAround(x, y, z, px, py, pz, yaw, pitch, roll) {
    let lx = x - px, ly = y - py, lz = z - pz;
    if (roll) {
      const cr = Math.cos(roll), sr = Math.sin(roll);
      const nx = lx * cr - ly * sr;
      const ny = lx * sr + ly * cr;
      lx = nx; ly = ny;
    }
    if (pitch) {
      const cp = Math.cos(pitch), sp = Math.sin(pitch);
      const ny = ly * cp - lz * sp;
      const nz = ly * sp + lz * cp;
      ly = ny; lz = nz;
    }
    if (yaw) {
      const cy = Math.cos(yaw), sy = Math.sin(yaw);
      const nx = lx * cy + lz * sy;
      const nz = -lx * sy + lz * cy;
      lx = nx; lz = nz;
    }
    return [lx + px, ly + py, lz + pz];
  }

  function createMouseBrain() {
    const s = {
      t: 0,
      ptrX: 0,
      ptrY: 0,
      gazeX: 0,
      gazeY: 0,
      mode: 'idle', // 'idle' | 'calibrating' | 'active' | 'ready'
      pulse: 0.35,
      crownNod: 0,
      speechTarget: 0,
      speech: 0,
    };

    function setPointer(nx, ny) {
      s.ptrX = clamp(Number(nx) || 0, -1, 1);
      s.ptrY = clamp(Number(ny) || 0, -1, 1);
    }

    function setMode(mode) {
      s.mode = String(mode || 'idle');
      s.pulse = Math.max(s.pulse, 0.55);
    }

    function setSpeechLevel(level) {
      s.speechTarget = clamp(Number(level) || 0, 0, 1);
    }

    function triggerPulse(kind) {
      s.pulse = 1.0;
      if (kind === 'crown' || kind === 'ready') {
        s.crownNod = 1.0;
      }
    }

    function step(dt) {
      const h = clamp(Number(dt) || 0.016, 0.001, 0.08);
      s.t += h;
      const rate = 1 - Math.exp(-h * 6.5);
      s.gazeX = lerp(s.gazeX, s.ptrX, rate);
      s.gazeY = lerp(s.gazeY, s.ptrY, rate);
      const spRate = s.speechTarget > s.speech ? (1 - Math.exp(-h * 18)) : (1 - Math.exp(-h * 8.5));
      s.speech = lerp(s.speech, s.speechTarget, spRate);
      if (s.speech < 0.004 && s.speechTarget === 0) s.speech = 0;
      s.pulse = Math.max(0, s.pulse - h * 1.15);
      s.crownNod = Math.max(0, s.crownNod - h * 1.1);
      return {
        t: s.t,
        gazeX: s.gazeX,
        gazeY: s.gazeY,
        mode: s.mode,
        pulse: s.pulse,
        crownNod: s.crownNod,
        speech: s.speech,
      };
    }

    return {
      setPointer,
      setMode,
      setSpeechLevel,
      triggerPulse,
      step,
      getState: () => ({ ...s }),
    };
  }

  function deformMesh(mesh, frame, outBuf) {
    const n = mesh.vertexCount;
    const out = outBuf && outBuf.length === n * 3 ? outBuf : new Float32Array(n * 3);
    const basePos = mesh.basePos;
    const bones = mesh.bones;

    const t = frame.t;
    const isCal = frame.mode === 'calibrating';
    const isAct = frame.mode === 'active';
    const isReady = frame.mode === 'ready';
    const pulse = frame.pulse || 0;
    const crownNod = frame.crownNod || 0;
    const speech = frame.speech || 0;

    const breath = Math.sin(t * 1.75);
    const hoverY = 0.02 + Math.sin(t * 1.55) * 0.024 + pulse * 0.028 + speech * 0.024;

    const baseYaw = frame.gazeX * 0.24 + Math.sin(t * 0.52) * (isCal ? 0.16 : 0.07) + Math.sin(t * 1.6) * speech * 0.06;
    const basePitch = -frame.gazeY * 0.10 + Math.sin(t * 0.85) * 0.02 + speech * 0.025;
    const baseRoll = -frame.gazeX * 0.04;

    const headYaw = frame.gazeX * 0.30 + (isCal ? Math.sin(t * 1.4) * 0.14 : 0) + Math.sin(t * 2.4) * speech * 0.065;
    const headPitch = -frame.gazeY * 0.22 + (isAct ? 0.08 : 0) + Math.sin(crownNod * PI) * 0.14 + Math.sin(t * 7.4) * speech * 0.072;
    const headRoll = Math.sin(t * 0.68 + 0.6) * 0.04 + Math.sin(t * 4.1) * speech * 0.042;

    const earPerk = (isCal ? -0.09 : isAct ? -0.06 : 0) - speech * 0.075;
    const earL = earPerk + Math.pow(Math.max(0, Math.sin(t * 0.82 + 0.4)), 16) * 0.16 + pulse * 0.08 + speech * 0.04;
    const earR = earPerk + Math.pow(Math.max(0, Math.sin(t * 0.71 + 2.8)), 18) * 0.16 + pulse * 0.08 + speech * 0.04;
    const crownLift = 0.012 + Math.sin(t * 2.2) * 0.008 + pulse * 0.055 + Math.sin(crownNod * PI) * 0.07 + speech * 0.048;

    const pawTap = isAct ? Math.max(0, Math.sin(t * 11)) * 0.045 : 0;

    const cBY = Math.cos(baseYaw), sBY = Math.sin(baseYaw);
    const cBP = Math.cos(basePitch), sBP = Math.sin(basePitch);
    const cBR = Math.cos(baseRoll), sBR = Math.sin(baseRoll);

    for (let i = 0; i < n; i++) {
      let x = basePos[i * 3];
      let y = basePos[i * 3 + 1];
      let z = basePos[i * 3 + 2];
      const bone = bones[i];

      if (bone === 0 && y > -0.52 && y < 0.08) {
        const bs = 1 + breath * 0.016;
        x *= bs; z *= bs;
      } else if (bone === 11) {
        const r = rotAround(x, y, z, -0.19, -0.16, 0.23, 0, -pawTap * 2.4, 0);
        x = r[0]; y = r[1] + pawTap * 0.3; z = r[2] + pawTap * 0.2;
      } else if (bone === 12) {
        const r = rotAround(x, y, z, 0.19, -0.16, 0.23, 0, -pawTap * 2.4, 0);
        x = r[0]; y = r[1] + pawTap * 0.3; z = r[2] + pawTap * 0.2;
      }

      if (bone === 2) {
        const r = rotAround(x, y, z, -0.26, 0.56, -0.02, -earL * 0.5, earL * 0.35, earL);
        x = r[0]; y = r[1]; z = r[2];
      } else if (bone === 3) {
        const r = rotAround(x, y, z, 0.26, 0.56, -0.02, earR * 0.5, earR * 0.35, -earR);
        x = r[0]; y = r[1]; z = r[2];
      } else if (bone === 4) {
        y += crownLift;
      }

      if (bone >= 1 && bone <= 4) {
        const r = rotAround(x, y, z, 0, 0.14, 0.02, headYaw, headPitch, headRoll);
        x = r[0]; y = r[1]; z = r[2];
      }

      if (bone >= 5 && bone <= 10) {
        const seg = (bone - 5) / 5;
        const spd = isReady ? 3.8 : isCal ? 3.2 : 1.9;
        const amp = isReady ? 1.25 : 0.92;
        const sway = Math.sin(t * spd - seg * 2.1) * (0.04 + seg * 0.095) * amp;
        const lift = Math.cos(t * (spd * 0.82) - seg * 1.8) * (0.012 + seg * 0.045) * amp;
        x += sway * 0.62;
        y += lift;
        z += sway * 0.42;
      }

      const x1 = x * cBR - y * sBR;
      const y1 = x * sBR + y * cBR;
      const z1 = z;

      const y2 = y1 * cBP - z1 * sBP;
      const z2 = y1 * sBP + z1 * cBP;
      const x2 = x1;

      const x3 = x2 * cBY + z2 * sBY;
      const z3 = -x2 * sBY + z2 * cBY;

      out[i * 3] = x3;
      out[i * 3 + 1] = y2 + hoverY;
      out[i * 3 + 2] = z3;
    }

    return out;
  }

  function renderGeometricMouse(ctx, w, h, mesh, deformed, frame, opts) {
    ctx.clearRect(0, 0, w, h);
    const isLight = Boolean(opts.isLight);
    const compact = Boolean(opts.compact);
    const hero = Boolean(opts.hero);
    const cx = w * 0.5;
    const cy = h * (hero ? 0.56 : 0.54);
    const sc = Math.min(w, h) * (compact ? 0.54 : hero ? 0.47 : 0.49);
    const camZ = 3.25;
    const speech = frame.speech || 0;

    const n = mesh.vertexCount;
    const px = new Float32Array(n);
    const py = new Float32Array(n);
    const pz = new Float32Array(n);
    for (let i = 0; i < n; i++) {
      const vx = deformed[i * 3];
      const vy = deformed[i * 3 + 1];
      const vz = deformed[i * 3 + 2];
      const persp = camZ / Math.max(0.8, camZ - vz);
      px[i] = cx + vx * sc * persp;
      py[i] = cy - vy * sc * persp;
      pz[i] = vz;
    }

    // Subtle machined ground disc shadow
    const discY = cy + sc * 0.72;
    const discR = sc * 0.68;
    const gDisc = ctx.createRadialGradient(cx, discY, discR * 0.05, cx, discY, discR);
    if (isLight) {
      gDisc.addColorStop(0, 'rgba(20, 20, 18, 0.22)');
      gDisc.addColorStop(0.65, 'rgba(20, 20, 18, 0.07)');
      gDisc.addColorStop(1, 'rgba(20, 20, 18, 0)');
    } else {
      gDisc.addColorStop(0, 'rgba(52, 224, 240, 0.22)');
      gDisc.addColorStop(0.65, 'rgba(52, 224, 240, 0.05)');
      gDisc.addColorStop(1, 'rgba(52, 224, 240, 0)');
    }
    ctx.fillStyle = gDisc;
    ctx.beginPath();
    ctx.ellipse(cx, discY, discR, discR * 0.20, 0, 0, TAU);
    ctx.fill();

    // Restrained acoustic hairline ring on the ground plane while speaking
    if (speech > 0.03) {
      ctx.save();
      const ringR = discR * (0.84 + speech * 0.44);
      const ringA = Math.min(0.55, speech * (isLight ? 0.46 : 0.58));
      ctx.strokeStyle = isLight
        ? `rgba(240, 84, 40, ${ringA.toFixed(2)})`
        : `rgba(82, 236, 252, ${ringA.toFixed(2)})`;
      ctx.lineWidth = Math.max(1, Math.min(w, h) * 0.0045);
      ctx.beginPath();
      ctx.ellipse(cx, discY, ringR, ringR * 0.20, 0, 0, TAU);
      ctx.stroke();

      const outerR = discR * (1.06 + speech * 0.68);
      const outerA = ringA * 0.36;
      ctx.strokeStyle = isLight
        ? `rgba(240, 84, 40, ${outerA.toFixed(2)})`
        : `rgba(255, 118, 92, ${outerA.toFixed(2)})`;
      ctx.beginPath();
      ctx.ellipse(cx, discY, outerR, outerR * 0.20, 0, 0, TAU);
      ctx.stroke();
      ctx.restore();
    }

    // Sort 514 triangles back-to-front (painter's algorithm matching ObsidianMouseCanvas3DView)
    const triCount = mesh.triangleCount;
    const tris = mesh.tris;
    const order = new Array(triCount);
    for (let ti = 0; ti < triCount; ti++) {
      const o = ti * 4;
      order[ti] = {
        ti,
        z: (pz[tris[o]] + pz[tris[o + 1]] + pz[tris[o + 2]]) * 0.33333,
      };
    }
    order.sort((a, b) => a.z - b.z);

    // Normalized studio key light
    const lx = -0.37, ly = 0.72, lz = 0.59;
    const pulse = frame.pulse || 0;

    for (let k = 0; k < triCount; k++) {
      const o = order[k].ti * 4;
      const i0 = tris[o], i1 = tris[o + 1], i2 = tris[o + 2];
      const mat = tris[o + 3];

      const ax = deformed[i0 * 3], ay = deformed[i0 * 3 + 1], az = deformed[i0 * 3 + 2];
      const bx = deformed[i1 * 3], by = deformed[i1 * 3 + 1], bz = deformed[i1 * 3 + 2];
      const cx3 = deformed[i2 * 3], cy3 = deformed[i2 * 3 + 1], cz3 = deformed[i2 * 3 + 2];

      const e1x = bx - ax, e1y = by - ay, e1z = bz - az;
      const e2x = cx3 - ax, e2y = cy3 - ay, e2z = cz3 - az;
      let nx = e1y * e2z - e1z * e2y;
      let ny = e1z * e2x - e1x * e2z;
      let nz = e1x * e2y - e1y * e2x;
      const nl = Math.hypot(nx, ny, nz) || 1;
      nx /= nl; ny /= nl; nz /= nl;

      const front = nz > 0;
      const diff = Math.max(0, nx * lx + ny * ly + nz * lz);
      const spec = Math.pow(Math.max(0, nz * 0.65 + ny * 0.55 - nx * 0.35), 11);
      const fres = Math.pow(1 - Math.min(1, Math.abs(nz)), 2.2);

      ctx.beginPath();
      ctx.moveTo(px[i0], py[i0]);
      ctx.lineTo(px[i1], py[i1]);
      ctx.lineTo(px[i2], py[i2]);
      ctx.closePath();

      if (mat === 3) {
        // Geometric diamond crystal eyes
        const a = front ? 0.96 : 0.25;
        ctx.fillStyle = isLight
          ? `rgba(24, 168, 184, ${a.toFixed(2)})`
          : `rgba(92, 244, 255, ${a.toFixed(2)})`;
      } else if (mat === 2) {
        // Faceted vermilion/crimson 3-point geometric crown
        const r = Math.min(255, Math.round((isLight ? 196 : 168) + diff * 68 + spec * 55));
        const g = Math.min(255, Math.round((isLight ? 52 : 42) + diff * 34 + spec * 44));
        const b = Math.min(255, Math.round((isLight ? 28 : 34) + diff * 22 + spec * 36));
        const a = front ? (isLight ? 0.88 : 0.66) : 0.26;
        ctx.fillStyle = `rgba(${r},${g},${b},${a.toFixed(2)})`;
      } else {
        // Sculpted flat-faceted obsidian gemstone
        const lum = (isLight ? 0.075 : 0.05) + diff * (isLight ? 0.16 : 0.14) + spec * (isLight ? 0.48 : 0.58);
        const r = Math.min(255, Math.round((lum + fres * (isLight ? 0.08 : 0.10)) * 255));
        const g = Math.min(255, Math.round((lum * (isLight ? 1.04 : 1.12) + fres * (isLight ? 0.16 : 0.42)) * 255));
        const b = Math.min(255, Math.round((lum * (isLight ? 1.10 : 1.30) + fres * (isLight ? 0.22 : 0.52)) * 255));
        const a = front ? (isLight ? 0.84 : 0.62) : (isLight ? 0.30 : 0.22);
        ctx.fillStyle = `rgba(${r},${g},${b},${a.toFixed(2)})`;
      }
      ctx.fill();
    }

    // Glowing structural polygon wireframe edges (532 edges)
    ctx.save();
    if (!isLight) ctx.globalCompositeOperation = 'lighter';
    const edges = mesh.edges;
    const edgeCount = mesh.edgeCount;
    const lw = Math.max(0.65, Math.min(w, h) * 0.0038);
    ctx.lineWidth = lw;

    ctx.beginPath();
    for (let ei = 0; ei < edgeCount; ei++) {
      const o = ei * 3;
      if (edges[o + 2] === 2) continue;
      const a = edges[o], b = edges[o + 1];
      ctx.moveTo(px[a], py[a]);
      ctx.lineTo(px[b], py[b]);
    }
    const bodyAlpha = isLight ? (0.34 + pulse * 0.14 + speech * 0.16) : (0.30 + pulse * 0.18 + speech * 0.24);
    ctx.strokeStyle = isLight
      ? `rgba(42, 74, 88, ${bodyAlpha.toFixed(2)})`
      : `rgba(68, 236, 255, ${bodyAlpha.toFixed(2)})`;
    ctx.stroke();

    ctx.beginPath();
    for (let ei = 0; ei < edgeCount; ei++) {
      const o = ei * 3;
      if (edges[o + 2] !== 2) continue;
      const a = edges[o], b = edges[o + 1];
      ctx.moveTo(px[a], py[a]);
      ctx.lineTo(px[b], py[b]);
    }
    const crownAlpha = isLight ? (0.62 + pulse * 0.18 + speech * 0.22) : (0.50 + pulse * 0.20 + speech * 0.28);
    ctx.strokeStyle = isLight
      ? `rgba(240, 84, 40, ${crownAlpha.toFixed(2)})`
      : `rgba(255, 118, 92, ${crownAlpha.toFixed(2)})`;
    ctx.stroke();

    // Subtle geometric vertex connection points
    const dotR = Math.max(0.85, Math.min(w, h) * 0.0055);
    const vertGlow = mesh.vertGlow;
    const vertMats = mesh.vertMats;
    for (let i = 0; i < n; i++) {
      const g = vertGlow[i];
      if (g <= 0.12) continue;
      if (compact && (i % 2 !== 0) && vertMats[i] !== 3) continue;
      const r = vertMats[i] === 3 ? dotR * 1.45 : dotR;
      const isCrown = vertMats[i] === 2;
      const alpha = Math.min(0.82, g * (isLight ? 0.42 : 0.54));
      ctx.fillStyle = isCrown
        ? (isLight ? `rgba(240, 84, 40, ${alpha.toFixed(2)})` : `rgba(255, 150, 128, ${alpha.toFixed(2)})`)
        : (isLight ? `rgba(38, 128, 144, ${alpha.toFixed(2)})` : `rgba(142, 248, 255, ${alpha.toFixed(2)})`);
      ctx.beginPath();
      ctx.arc(px[i], py[i], r, 0, TAU);
      ctx.fill();
    }
    ctx.restore();
  }

  function createStage(container, opts = {}) {
    if (!container) return null;
    const mesh = getMeshData();
    if (!mesh) return null;
    const compact = Boolean(opts.compact);
    const hero = Boolean(opts.hero);

    const canvas = document.createElement('canvas');
    canvas.className = 'obsidian-mouse-canvas';
    canvas.setAttribute('aria-hidden', 'true');
    container.innerHTML = '';
    container.appendChild(canvas);

    const ctx = canvas.getContext('2d');
    const brain = createMouseBrain();
    if (opts.mode) brain.setMode(opts.mode);

    const deformed = new Float32Array(mesh.vertexCount * 3);
    let rafId = 0;
    let running = false;
    let disposed = false;
    let lastTs = 0;

    const reducedMotion = () => Boolean(window.matchMedia?.('(prefers-reduced-motion: reduce)')?.matches);

    function isLightThemeActive() {
      const th = document.body?.dataset?.theme || document.documentElement?.dataset?.theme || '';
      return /^(instrument|daylight|nocturne-paper|classic-light|rose|sage)$/.test(th);
    }

    function resize() {
      if (disposed) return { w: 1, h: 1 };
      const rect = container.getBoundingClientRect();
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      const cssW = Math.max(compact ? 84 : 220, Math.round(rect.width || (compact ? 112 : 340)));
      const cssH = Math.max(compact ? 84 : 220, Math.round(rect.height || (compact ? 112 : 340)));
      const pw = Math.round(cssW * dpr);
      const ph = Math.round(cssH * dpr);
      if (canvas.width !== pw || canvas.height !== ph) {
        canvas.width = pw;
        canvas.height = ph;
      }
      return { w: pw, h: ph };
    }

    function renderOnce(dt) {
      if (disposed || !canvas.isConnected || !ctx) return;
      const { w, h } = resize();
      const frame = brain.step(dt);
      deformMesh(mesh, frame, deformed);
      renderGeometricMouse(ctx, w, h, mesh, deformed, frame, {
        isLight: isLightThemeActive(),
        compact,
        hero,
      });
    }

    function tick(ts) {
      rafId = 0;
      if (!running || disposed) return;
      if (document.hidden || !canvas.isConnected) {
        lastTs = 0;
        return;
      }
      const dt = lastTs ? Math.min(0.05, Math.max(0.008, (ts - lastTs) / 1000)) : 0.016;
      lastTs = ts;
      renderOnce(dt);
      if (!reducedMotion()) {
        rafId = requestAnimationFrame(tick);
      }
    }

    function start() {
      if (disposed || running) return;
      running = true;
      lastTs = 0;
      if (reducedMotion()) {
        renderOnce(0.016);
      } else {
        rafId = requestAnimationFrame(tick);
      }
    }

    function stop() {
      running = false;
      lastTs = 0;
      if (rafId) {
        cancelAnimationFrame(rafId);
        rafId = 0;
      }
    }

    const onVisibility = () => {
      if (disposed || !running) return;
      if (document.hidden) {
        if (rafId) { cancelAnimationFrame(rafId); rafId = 0; }
        lastTs = 0;
      } else if (!rafId && !reducedMotion()) {
        rafId = requestAnimationFrame(tick);
      }
    };
    document.addEventListener('visibilitychange', onVisibility);

    function handleClick() {
      brain.triggerPulse('crown');
      if (reducedMotion()) renderOnce(0.06);
      return 'crown';
    }

    function dispose() {
      if (disposed) return;
      disposed = true;
      stop();
      document.removeEventListener('visibilitychange', onVisibility);
      container.innerHTML = '';
    }

    return {
      mode: 'geometric-3d',
      start,
      stop,
      dispose,
      renderOnce,
      isRunning: () => running && !disposed,
      setPointer(nx, ny) {
        brain.setPointer(nx, ny);
        if (reducedMotion() && running) renderOnce(0.016);
      },
      setMode(m) {
        brain.setMode(m);
        if (reducedMotion() && running) renderOnce(0.016);
      },
      setSpeechLevel(lvl) {
        brain.setSpeechLevel(lvl);
        if (reducedMotion() && running) renderOnce(0.016);
      },
      triggerPulse(k) {
        brain.triggerPulse(k);
        if (reducedMotion() && running) renderOnce(0.06);
      },
      handleClick,
      getState: () => brain.getState(),
    };
  }

  const api = {
    BONE_COUNT,
    getMeshData,
    deformMesh,
    createMouseBrain,
    createStage,
  };

  if (typeof window !== 'undefined') {
    window.ModestyObsidianMouse = api;
  }
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  }
})();
