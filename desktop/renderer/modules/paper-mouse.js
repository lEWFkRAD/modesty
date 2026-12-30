/* Modesty Desktop — the paper mouse on the message box.
 * He stands on its right end and shows what Modesty is doing: he works along, splits into one helper for every
 * subagent, folds himself into something when a longer job is done, and holds still when nothing happens.
 * Click: a trick. Right-click: all tricks, sounds, hide him.
 *
 * His brain, his tricks and his shaders are the ones of the desktop mouse (assets/mouse/mouse-core.js is made from
 * its Rust code, see the first lines there). This file only draws the numbers with WebGL and listens to the app.
 */
(() => {
  'use strict';

  const SIZE = 176; // the square he lives in; he himself is about 100 px tall
  const FOOT = 0.203; // his point stands this far above its lower edge
  const HIDE_KEY = 'modesty_mouse_hidden';
  const QUIET_KEY = 'modesty_mouse_quiet';
  const TRICKS = 13; // the tricks begin here in the list of the core
  const MODE = { idle: 0, coding: 1, building: 2, searching: 3, reading: 4, writing: 5, thinking: 6, swarm: 7, listening: 8, speaking: 9, alert: 10, error: 11 };
  const LONG_JOB_MS = 20000; // shorter answers are nothing to celebrate

  /* ── What he does, worked out apart from the page, so it can be tested ── */

  // `tool` gives the kind of work that belongs to a tool's name.
  function modeOf(view, tool) {
    if (!view) return MODE.idle;
    switch (view.phase) {
      case 'connecting': case 'thinking': case 'quiet': return MODE.thinking;
      case 'drafting_tool': case 'running_tool': return tool(view.toolName || '') || MODE.building;
      case 'writing': return MODE.writing;
      case 'waiting_user': return MODE.alert;
      case 'stalled': return MODE.error;
      default: return MODE.idle;
    }
  }

  // A finished turn: null, 'party' or 'crumple'.
  function endOf(view) {
    if (!view?.isTerminal) return null;
    if (view.phase === 'stopped') return view.stopReason === 'error' ? 'crumple' : null;
    return view.elapsedMs >= LONG_JOB_MS || view.toolExecCount > 2 ? 'party' : null;
  }

  // How many pictures a second are worth it.
  function rateOf({ hidden, still, moving, focused, away, plain }) {
    if (hidden) return 0;
    if (still) return moving ? 30 : 2;
    if (moving) return plain ? 24 : 60;
    return away ? 4 : focused && !plain ? 20 : 8;
  }

  const store = {
    has: (k) => { try { return localStorage.getItem(k) === '1'; } catch { return false; } },
    set: (k, on) => { try { if (on) localStorage.setItem(k, '1'); else localStorage.removeItem(k); } catch { /* private window */ } },
  };

  // He is drawn larger than he is shown and scaled down, small ones most. `plain` is for computers whose graphics are slow.
  const timesOf = (px, plain) => (plain || px > 640 ? 1 : px > 260 ? 1.5 : 2);

  /* ── Drawing ─────────────────────────────────────────────────────────── */

  const SLOW_MS = 14; // a picture that takes longer is not worth its beauty

  function createPainter(canvas, core) {
    const gl = canvas.getContext('webgl2', { alpha: true, antialias: false, premultipliedAlpha: true, powerPreference: 'low-power' });
    if (!gl) return null;
    const bytes = (what) => { const at = core.data(what); return new Uint8Array(core.memory.buffer, at, core.size(what)); };
    const floats = (what) => { const at = core.data(what); return new Float32Array(core.memory.buffer, at, core.size(what) >> 2); };
    const words = (what) => new TextDecoder().decode(bytes(what)).split('\0');

    const program = (vs, fs) => {
      const p = gl.createProgram();
      for (const [kind, src] of [[gl.VERTEX_SHADER, vs], [gl.FRAGMENT_SHADER, fs]]) {
        const s = gl.createShader(kind);
        gl.shaderSource(s, src);
        gl.compileShader(s);
        gl.attachShader(p, s);
        gl.deleteShader(s);
      }
      gl.linkProgram(p);
      if (!gl.getProgramParameter(p, gl.LINK_STATUS)) throw new Error(`mouse: ${gl.getProgramInfoLog(p)} ${gl.getAttachedShaders(p).map((s) => gl.getShaderInfoLog(s)).join(" ")}`);
      return p;
    };
    const buffer = (p, parts) => {
      const vao = gl.createVertexArray();
      const buf = gl.createBuffer();
      const stride = parts.reduce((n, [, size]) => n + size * 4, 0);
      let at = 0;
      gl.bindVertexArray(vao);
      gl.bindBuffer(gl.ARRAY_BUFFER, buf);
      for (const [name, size] of parts) {
        const loc = gl.getAttribLocation(p, name);
        if (loc >= 0) { gl.enableVertexAttribArray(loc); gl.vertexAttribPointer(loc, size, gl.FLOAT, false, stride, at); }
        at += size * 4;
      }
      return { vao, buf };
    };
    const [vsPaper, fsPaper, vsBits, fsBits, fsShadow, vsPhoto, fsPhoto] = words(5);
    const paper = program(vsPaper, fsPaper);
    const bits = program(vsBits, fsBits);
    const shadow = program(vsPaper, fsShadow);
    const photo = program(vsPhoto, fsPhoto);
    const PAPER = [['aPos', 3], ['aBone', 3], ['aKind', 2]];
    const body = buffer(paper, PAPER);
    const bodyData = floats(3);
    gl.bufferData(gl.ARRAY_BUFFER, bodyData, gl.STATIC_DRAW);
    const bodyCorners = bodyData.length / 8;
    const scene = buffer(paper, PAPER);
    const dots = buffer(bits, [['aPos', 3], ['aLook', 4]]);
    const u = {};
    for (const n of ['uMVP', 'uBones', 'uFace', 'uEyeC', 'uEyeA', 'uEye', 'uEarL', 'uGlow', 'uGround', 'uWarm', 'uLamp', 'uTaps']) u[n] = gl.getUniformLocation(paper, n);
    const s = {};
    for (const n of ['uMVP', 'uBones', 'uFace', 'uEyeC', 'uEyeA']) s[n] = gl.getUniformLocation(shadow, n);
    const f = { halo: gl.getUniformLocation(photo, 'uHalo'), shine: gl.getUniformLocation(photo, 'uShine') };
    const b = { mvp: gl.getUniformLocation(bits, 'uMVP'), scale: gl.getUniformLocation(bits, 'uScale') };
    const fixed = Float32Array.from(floats(4));

    // The lamp's picture: only how far away everything is from there.
    const lampSize = fixed[9];
    const picture = (form, w, h, kind, type, how) => {
      const t = gl.createTexture();
      gl.bindTexture(gl.TEXTURE_2D, t);
      gl.texImage2D(gl.TEXTURE_2D, 0, form, w, h, 0, kind, type, null);
      for (const [what, value] of [[gl.TEXTURE_MIN_FILTER, how], [gl.TEXTURE_MAG_FILTER, how], [gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE], [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE]]) gl.texParameteri(gl.TEXTURE_2D, what, value);
      return t;
    };
    const lampPicture = picture(gl.DEPTH_COMPONENT24, lampSize, lampSize, gl.DEPTH_COMPONENT, gl.UNSIGNED_INT, gl.NEAREST);
    const lampFrame = gl.createFramebuffer();
    gl.bindFramebuffer(gl.FRAMEBUFFER, lampFrame);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.TEXTURE_2D, lampPicture, 0);
    gl.drawBuffers([gl.NONE]);
    gl.readBuffer(gl.NONE);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);

    // Where he is drawn larger: once with four samples a pixel, then as a plain picture.
    const empty = gl.createVertexArray();
    let large = null;
    function fit(size) {
      if (large?.size === size) return large;
      if (large) { large.stores.forEach((x) => gl.deleteRenderbuffer(x)); large.frames.forEach((x) => gl.deleteFramebuffer(x)); gl.deleteTexture(large.picture); }
      const stores = [gl.RGBA8, gl.DEPTH_COMPONENT24].map((form) => {
        const x = gl.createRenderbuffer();
        gl.bindRenderbuffer(gl.RENDERBUFFER, x);
        gl.renderbufferStorageMultisample(gl.RENDERBUFFER, 4, form, size, size);
        return x;
      });
      const frames = [gl.createFramebuffer(), gl.createFramebuffer()];
      gl.bindFramebuffer(gl.FRAMEBUFFER, frames[0]);
      gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.RENDERBUFFER, stores[0]);
      gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.RENDERBUFFER, stores[1]);
      const flat = picture(gl.RGBA8, size, size, gl.RGBA, gl.UNSIGNED_BYTE, gl.LINEAR);
      gl.bindFramebuffer(gl.FRAMEBUFFER, frames[1]);
      gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, flat, 0);
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      large = { size, stores, frames, picture: flat };
      return large;
    }

    // Slow graphics (or none at all) get a plainer him. Asking for one pixel waits until the picture is done.
    let plain = false;
    const took = [];
    const pixel = new Uint8Array(4);
    function judge(since) {
      if (plain || took.length > 11) return;
      gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
      took.push(performance.now() - since);
      // The first ones also build the programs.
      if (took.length === 12) plain = took.slice(4).sort((a, z) => a - z)[4] > SLOW_MS;
    }

    // Gives back the sounds that belong to this picture.
    function draw() {
      const n = floats(0);
      const [nGrounds, oneGround, nSolid, nGlass, nBits, nHelpers, hide, glow, warm, eye, jaw, nSounds] = n;
      let at = 12;
      const take = (len) => n.subarray(at, (at += len));
      const since = performance.now();
      const ear = take(3), mvp = take(16), lamp = take(16), bones = take(128), grounds = take(nGrounds * 3);
      const helpers = Array.from({ length: nHelpers }, () => ({ bones: take(128), ear: take(3), glow: take(1)[0], eye: take(1)[0] }));
      const px = canvas.width;
      const times = timesOf(px, plain);
      const big = fit(Math.round(px * times));
      const w = big.size;
      gl.clearColor(0, 0, 0, 0);
      gl.depthMask(true);
      gl.bindBuffer(gl.ARRAY_BUFFER, scene.buf);
      gl.bufferData(gl.ARRAY_BUFFER, floats(1), gl.DYNAMIC_DRAW);
      gl.bindBuffer(gl.ARRAY_BUFFER, dots.buf);
      gl.bufferData(gl.ARRAY_BUFFER, floats(2), gl.DYNAMIC_DRAW);
      gl.enable(gl.DEPTH_TEST);
      gl.depthFunc(gl.LEQUAL);
      gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);

      // Everything solid, seen from the lamp or from the front, without any colour.
      const solid = (seen, faces) => {
        gl.useProgram(shadow);
        gl.uniformMatrix4fv(s.uMVP, false, seen);
        gl.uniform3fv(s.uEyeC, fixed.subarray(3, 6));
        gl.uniform3fv(s.uEyeA, fixed.subarray(6, 9));
        gl.bindVertexArray(body.vao);
        for (const one of faces) {
          gl.uniform3f(s.uFace, one.eye, one.jaw || 0, 1);
          gl.uniformMatrix4fv(s.uBones, false, one.bones);
          gl.drawArrays(gl.TRIANGLES, 0, bodyCorners);
        }
        gl.uniform3f(s.uFace, 0, 0, 0);
        gl.bindVertexArray(scene.vao);
        gl.drawArrays(gl.TRIANGLES, nGrounds * oneGround, nSolid);
      };
      const all = hide ? helpers : [{ bones, eye, jaw }, ...helpers];
      gl.disable(gl.BLEND);
      gl.bindTexture(gl.TEXTURE_2D, null);
      gl.bindFramebuffer(gl.FRAMEBUFFER, lampFrame);
      gl.viewport(0, 0, lampSize, lampSize);
      gl.clear(gl.DEPTH_BUFFER_BIT);
      solid(lamp, all);
      gl.bindFramebuffer(gl.FRAMEBUFFER, big.frames[0]);
      gl.bindTexture(gl.TEXTURE_2D, lampPicture);
      gl.viewport(0, 0, w, w);
      gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
      gl.enable(gl.BLEND);

      gl.useProgram(bits);
      gl.uniformMatrix4fv(b.mvp, false, mvp);
      gl.uniform1f(b.scale, w / 140);
      gl.useProgram(paper);
      gl.uniformMatrix4fv(u.uMVP, false, mvp);
      gl.uniformMatrix4fv(u.uBones, false, bones);
      gl.uniform3fv(u.uEye, fixed.subarray(0, 3));
      gl.uniform3fv(u.uEyeC, fixed.subarray(3, 6));
      gl.uniform3fv(u.uEyeA, fixed.subarray(6, 9));
      gl.uniform3fv(u.uEarL, ear);
      gl.uniform1f(u.uGlow, glow);
      gl.uniformMatrix4fv(u.uLamp, false, lamp);
      gl.uniform1f(u.uTaps, plain ? 8 : times > 1.6 ? 14 : 20);

      // The shadows lie behind him.
      gl.depthMask(false);
      gl.uniform3f(u.uFace, 0, 0, 0);
      gl.bindVertexArray(scene.vao);
      for (let i = 0; i < nGrounds; i++) {
        gl.uniform3fv(u.uGround, grounds.subarray(i * 3, i * 3 + 3));
        gl.uniform1f(u.uWarm, i ? -1 : warm);
        gl.drawArrays(gl.TRIANGLES, i * oneGround, oneGround);
      }

      // Only paper one can see gets its fibres and light.
      gl.depthMask(true);
      gl.colorMask(false, false, false, false);
      solid(mvp, all);
      gl.colorMask(true, true, true, true);
      gl.useProgram(paper);
      gl.bindVertexArray(body.vao);
      gl.uniform3f(u.uFace, eye, jaw, 1);
      if (!hide) gl.drawArrays(gl.TRIANGLES, 0, bodyCorners);
      for (const one of helpers) {
        gl.uniformMatrix4fv(u.uBones, false, one.bones);
        gl.uniform3fv(u.uEarL, one.ear);
        gl.uniform1f(u.uGlow, one.glow);
        gl.uniform3f(u.uFace, one.eye, 0, 1);
        gl.drawArrays(gl.TRIANGLES, 0, bodyCorners);
      }
      gl.uniform3fv(u.uEarL, ear);
      gl.uniform1f(u.uGlow, glow);
      gl.uniform3f(u.uFace, 0, 0, 0);
      gl.bindVertexArray(scene.vao);
      gl.drawArrays(gl.TRIANGLES, nGrounds * oneGround, nSolid);
      gl.depthMask(false);
      gl.drawArrays(gl.TRIANGLES, nGrounds * oneGround + nSolid, nGlass);
      gl.useProgram(bits);
      gl.bindVertexArray(dots.vao);
      gl.drawArrays(gl.POINTS, 1, nBits);
      gl.depthMask(true);

      // The small picture of it, with the ear's light around him.
      gl.bindFramebuffer(gl.READ_FRAMEBUFFER, big.frames[0]);
      gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER, big.frames[1]);
      gl.blitFramebuffer(0, 0, w, w, 0, 0, w, w, gl.COLOR_BUFFER_BIT, gl.NEAREST);
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      gl.viewport(0, 0, px, px);
      gl.clear(gl.COLOR_BUFFER_BIT);
      gl.disable(gl.DEPTH_TEST);
      gl.disable(gl.BLEND);
      gl.useProgram(photo);
      gl.bindTexture(gl.TEXTURE_2D, big.picture);
      const h = floats(2);
      const at3 = (row) => mvp[row] * h[0] + mvp[4 + row] * h[1] + mvp[8 + row] * h[2] + mvp[12 + row];
      const far = Math.max(at3(3), 0.1);
      gl.uniform3f(f.halo, 0.5 + 0.5 * at3(0) / far, 0.5 + 0.5 * at3(1) / far, h[5] * 1.3 / 140 / far);
      gl.uniform2f(f.shine, h[4], 1);
      gl.bindVertexArray(empty);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
      gl.bindVertexArray(null);
      judge(since);
      return nSounds ? Array.from(take(nSounds * 3)) : [];
    }
    return { draw, names: words(6), isPlain: () => plain };
  }

  /* ── Sound ───────────────────────────────────────────────────────────── */

  function createSpeaker(core, url) {
    let ctx = null;
    let loaded = null;
    const load = () => (loaded ||= fetch(url).then((r) => r.arrayBuffer()).then((raw) => {
      const pcm = new Int16Array(raw.slice(44));
      return core.sounds.parts.map(([from, len]) => {
        const buf = ctx.createBuffer(1, len, core.sounds.rate);
        const out = buf.getChannelData(0);
        for (let i = 0; i < len; i++) out[i] = pcm[from + i] / 32768;
        return buf;
      });
    }).catch(() => []));
    return {
      // [which, how loud, how high] one after the other
      async play(list) {
        ctx ||= new (window.AudioContext || window.webkitAudioContext)();
        if (ctx.state === 'suspended') ctx.resume().catch(() => {});
        const parts = await load();
        if (ctx.state !== 'running') return;
        for (let i = 0; i < list.length; i += 3) {
          const buf = parts[list[i]];
          if (!buf) continue;
          const src = ctx.createBufferSource();
          const vol = ctx.createGain();
          src.buffer = buf;
          src.playbackRate.value = list[i + 2];
          vol.gain.value = list[i + 1] * 0.5;
          src.connect(vol).connect(ctx.destination);
          src.start();
        }
      },
    };
  }

  /* ── On the page ─────────────────────────────────────────────────────── */

  let mouse = null;

  function build(host, core) {
    const dock = document.querySelector('.composer-dock');
    const card = document.getElementById('composer-card');
    if (!dock || !card) return null;
    const canvas = document.createElement('canvas');
    canvas.className = 'paper-mouse';
    canvas.setAttribute('aria-hidden', 'true');
    const painter = createPainter(canvas, core);
    if (!painter) return null;
    const hit = document.createElement('button');
    hit.type = 'button';
    hit.className = 'paper-mouse-hit';
    hit.tabIndex = -1;
    hit.setAttribute('aria-label', 'The Modesty mouse. Click for a trick, right-click for more');
    dock.append(canvas, hit);
    const speaker = createSpeaker(core, 'assets/mouse/mouse-sounds.wav');
    const calm = window.matchMedia('(prefers-reduced-motion: reduce)');

    const tool = (name) => {
      const raw = new TextEncoder().encode(name.slice(0, 80));
      const at = core.text(raw.length); // first, because it can move the memory
      new Uint8Array(core.memory.buffer, at, raw.length).set(raw);
      return core.tool_mode();
    };

    let view = null;
    let t = 0;
    let last = 0;
    let raf = 0;
    let timer = 0;
    let busyUntil = 3;
    let look = [0.35, -0.2];
    let lastTouch = performance.now();
    let crowd = false; // his helpers stand in front of him and need the edge of the box
    let asked = 0; // sounds are for what somebody asked for and for the end of a job
    let menu = null;

    const helpers = () => Math.max(view && !view.isTerminal ? view.activeSubagents || 0 : 0, window.StudioModules?.SubagentsPanel?.summary?.().running || 0);

    function place() {
      if (!canvas.isConnected) return;
      const d = dock.getBoundingClientRect();
      const c = card.getBoundingClientRect();
      if (!c.width) return;
      // He stands on whatever is on top of the message box: the box itself, the subagents, the checklist.
      let top = c.top;
      for (const el of dock.children) {
        if (el === canvas || el === hit || el.classList.contains('scroll-latest-btn') || el.classList.contains('hidden')) continue;
        const r = el.getBoundingClientRect();
        if (r.height > 4 && r.top < top && r.right > c.right - 60) top = r.top;
      }
      const x = Math.min(c.right - 8, window.innerWidth - 58) - d.left;
      const y = top - d.top - (crowd ? 26 : 0);
      // Without free room beside the talk he would stand on the words.
      const roomy = window.innerWidth - c.right >= 40 || document.getElementById('chat-pane')?.classList.contains('is-empty');
      canvas.hidden = hit.hidden = !roomy;
      canvas.style.transform = `translate(${Math.round(x - SIZE / 2)}px, ${Math.round(y - SIZE * (1 - FOOT) + 2)}px)`;
      hit.style.transform = `translate(${Math.round(x - 34)}px, ${Math.round(y - 104)}px)`;
      const px = Math.round(SIZE * Math.min(window.devicePixelRatio || 1, 2.5));
      if (canvas.width !== px) canvas.width = canvas.height = px;
    }

    function frame(now) {
      raf = 0;
      const dt = Math.min(0.05, last ? (now - last) / 1000 : 0.016);
      last = now;
      t += dt;
      const mode = modeOf(view, tool);
      const agents = helpers();
      if (crowd !== agents > 0) { crowd = agents > 0; place(); }
      const d = new Date();
      const still = calm.matches;
      core.step(t, dt, agents && mode !== MODE.alert ? MODE.swarm : mode, look[0], look[1], agents, d.getHours() + d.getMinutes() / 60, 0);
      const sounds = painter.draw();
      if (sounds.length && t < asked && !store.has(QUIET_KEY)) speaker.play(sounds);
      next({ still, moving: t < busyUntil || (!still && (mode !== MODE.idle || agents > 0)) });
    }

    function next({ still = calm.matches, moving = t < busyUntil } = {}) {
      if (raf || timer) return;
      const hidden = canvas.hidden || document.hidden || !canvas.offsetParent;
      // His menu does not stay behind on another page.
      if (hidden) closeMenu();
      const rate = rateOf({ hidden, still, moving, focused: document.hasFocus(), away: performance.now() - lastTouch > 90000, plain: painter.isPlain() });
      if (!rate) { last = 0; return; }
      if (rate >= 60) raf = requestAnimationFrame(frame);
      else timer = setTimeout(() => { timer = 0; raf = requestAnimationFrame(frame); }, 1000 / rate - 8);
    }

    function wake(seconds = 2) {
      busyUntil = Math.max(busyUntil, t + seconds);
      if (timer) { clearTimeout(timer); timer = 0; }
      next();
    }

    function trick(i) {
      asked = t + 12;
      core.trick(i, t);
      wake(11);
    }

    function onLive(v) {
      const was = view;
      view = v;
      const end = was && !was.isTerminal ? endOf(v) : null;
      if (end && !calm.matches) {
        asked = t + 12;
        if (end === 'party') core.celebrate(t); else core.trick(painter.names.indexOf('Crumple up'), t);
        wake(11);
      } else wake(3);
    }

    /* The menu */
    function closeMenu() {
      menu?.remove();
      menu = null;
      document.removeEventListener('pointerdown', outside, true);
      document.removeEventListener('keydown', escape, true);
    }
    const outside = (e) => { if (!menu?.contains(e.target)) closeMenu(); };
    const escape = (e) => { if (e.key === 'Escape') { e.stopPropagation(); closeMenu(); } };

    function openMenu() {
      closeMenu();
      menu = document.createElement('div');
      menu.className = 'paper-mouse-menu';
      menu.setAttribute('role', 'menu');
      const row = (text, act, cls = '') => {
        const el = document.createElement('button');
        el.type = 'button';
        el.className = `pm-row ${cls}`;
        el.setAttribute('role', 'menuitem');
        el.textContent = text;
        el.addEventListener('click', act);
        return el;
      };
      const tricks = document.createElement('div');
      tricks.className = 'pm-tricks';
      painter.names.slice(TRICKS).forEach((name, i) => tricks.append(row(name, () => trick(TRICKS + i))));
      const quiet = row('Sounds', () => {
        const off = !store.has(QUIET_KEY);
        store.set(QUIET_KEY, off);
        quiet.setAttribute('aria-checked', String(!off));
        if (!off) speaker.play([11, 0.9, 1]);
      }, 'pm-switch');
      quiet.setAttribute('role', 'menuitemcheckbox');
      quiet.setAttribute('aria-checked', String(!store.has(QUIET_KEY)));
      const line = () => Object.assign(document.createElement('div'), { className: 'pm-line' });
      menu.append(tricks, line(), quiet, row('Hide him', () => { closeMenu(); show(false); host.showToast?.('The mouse is hidden. Settings, Devices brings him back.', 'ok'); }));
      document.body.append(menu);
      const h = hit.getBoundingClientRect();
      const m = menu.getBoundingClientRect();
      menu.style.left = `${Math.max(8, Math.min(h.left + h.width / 2 - m.width / 2, window.innerWidth - m.width - 8))}px`;
      menu.style.top = `${Math.max(8, h.top - m.height - 22)}px`;
      document.addEventListener('pointerdown', outside, true);
      document.addEventListener('keydown', escape, true);
    }

    function show(on) {
      store.set(HIDE_KEY, !on);
      canvas.classList.toggle('hidden', !on);
      hit.classList.toggle('hidden', !on);
      if (on) { place(); core.born(t); wake(4); }
    }

    /* Wiring */
    let turn = 0;
    hit.addEventListener('click', () => { trick(TRICKS + (turn++ * 5) % (painter.names.length - TRICKS)); });
    hit.addEventListener('contextmenu', (e) => { e.preventDefault(); openMenu(); });
    window.addEventListener('keydown', () => { lastTouch = performance.now(); }, { passive: true, capture: true });
    window.addEventListener('pointermove', (e) => {
      lastTouch = performance.now();
      const h = canvas.getBoundingClientRect();
      if (!h.width) return;
      look = [Math.max(-1, Math.min(1, (e.clientX - h.left - h.width / 2) / 420)), Math.max(-1, Math.min(1, (e.clientY - h.top - h.height * 0.4) / 420))];
    }, { passive: true });
    const resized = new ResizeObserver(place);
    resized.observe(dock);
    resized.observe(card);
    window.addEventListener('resize', place);
    for (const name of ['visibilitychange', 'focus']) (name === 'focus' ? window : document).addEventListener(name, () => { last = 0; wake(1); });
    new MutationObserver((all) => {
      place();
      if (all.some((m) => m.attributeName === 'data-active-view')) closeMenu();
      // Another chat was opened: what this one was doing is over.
      if (document.body.dataset.workMode === 'idle' && view && !view.isTerminal) view = null;
      wake(1);
    }).observe(document.body, { attributes: true, attributeFilter: ['data-work-mode', 'data-active-view'] });
    host.on?.('turn:live', onLive);
    canvas.addEventListener('webglcontextlost', () => { canvas.hidden = hit.hidden = true; });
    canvas.classList.toggle('hidden', store.has(HIDE_KEY));
    hit.classList.toggle('hidden', store.has(HIDE_KEY));
    place();
    if (!store.has(HIDE_KEY) && !calm.matches) core.born(0);
    wake(4);
    return { show, trick, isShown: () => !store.has(HIDE_KEY) };
  }

  /* ── Settings, Devices: him here, and the companion on the desktop ───── */

  async function syncCompanion(does) {
    const button = document.getElementById('btn-launch-desktop-hologram');
    const note = document.getElementById('companion-note');
    if (!button) return;
    const desk = window.modestyDesktop;
    const now = await desk?.companion?.(does || 'status').catch(() => null);
    const there = Boolean(now?.installed);
    button.disabled = !there;
    button.dataset.on = now?.running ? '1' : '';
    button.textContent = now?.running ? 'Stop' : 'Start';
    if (note) note.textContent = there ? 'The same mouse on your desktop, on top of every window.' : 'The same mouse on your desktop. Not installed on this computer.';
  }
  const toggleCompanion = () => syncCompanion(document.getElementById('btn-launch-desktop-hologram')?.dataset.on ? 'stop' : 'start');

  function wireSettings() {
    const box = document.getElementById('set-paper-mouse');
    if (box) {
      box.checked = !store.has(HIDE_KEY);
      box.addEventListener('change', () => api.show(box.checked));
    }
    // Only looked up when the page is opened.
    const page = document.getElementById('view-devices');
    if (page) new MutationObserver(() => { if (page.classList.contains('active')) syncCompanion(); if (box) box.checked = !store.has(HIDE_KEY); }).observe(page, { attributes: true, attributeFilter: ['class'] });
  }

  function init(host) {
    wireSettings();
    const go = () => {
      if (mouse || !window.ModestyMouseCore) return;
      try { mouse = build(host, window.ModestyMouseCore()); } catch (e) { console.warn('[mouse]', e); }
    };
    // The app comes first: he is loaded when it stands.
    const load = () => {
      const s = document.createElement('script');
      s.src = 'assets/mouse/mouse-core.js';
      s.onload = go;
      document.head.append(s);
    };
    setTimeout(() => (window.requestIdleCallback ? requestIdleCallback(load, { timeout: 3000 }) : load()), 600);
  }

  const api = { init, isShown: () => !store.has(HIDE_KEY), show: (on) => (mouse ? mouse.show(on) : store.set(HIDE_KEY, !on)), trick: (i) => mouse?.trick(i), toggleCompanion, modeOf, endOf, rateOf, timesOf, MODE };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else {
    window.StudioModules = window.StudioModules || {};
    window.StudioModules.PaperMouse = api;
  }
})();
