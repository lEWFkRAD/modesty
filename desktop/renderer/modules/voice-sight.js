/* Modesty Desktop — Live Streaming Voice (/api/voice/stream) + Camera Eye/Hand Sight
 *
 * Gives the native Desktop GUI the same zero-latency multimodal loop as Web/Mobile:
 *   - Hands-free streaming PCM16 mic -> Rust adaptive VAD (~280 ms) -> speculative
 *     Ghosthand /prewarm -> Tier-0 / deictic /act_intent ("click that", "type here").
 *   - Instant 0 ms Web Audio earcons + streaming 24 kHz PCM16 TTS + VAD barge-in.
 *   - Native PC Sight daemon (:8769) integration (Eyes+Pinch / Hand Ray / Fused +
 *     interactive 5-point screen calibration overlay) with automatic in-WebView
 *     webcam fallback.
 */
(function () {
  'use strict';

  const SIGHT_DAEMON_URL = 'http://127.0.0.1:8769';
  const CAL_POINTS = [
    { nx: 0.08, ny: 0.10, label: 'Top Left' },
    { nx: 0.50, ny: 0.10, label: 'Top Center' },
    { nx: 0.92, ny: 0.10, label: 'Top Right' },
    { nx: 0.08, ny: 0.50, label: 'Mid Left' },
    { nx: 0.50, ny: 0.50, label: 'Center' },
    { nx: 0.92, ny: 0.50, label: 'Mid Right' },
    { nx: 0.08, ny: 0.90, label: 'Bottom Left' },
    { nx: 0.50, ny: 0.90, label: 'Bottom Center' },
    { nx: 0.92, ny: 0.90, label: 'Bottom Right' },
  ];

  let host = null;
  let voiceWs = null;
  let voiceAudioCtx = null;
  let voiceStream = null;
  let voiceProcNode = null;
  let voiceActive = false;
  let voiceStarting = false;
  let mediaRec = null;
  let recChunks = [];
  // Whether a speech service answers: true, false, or null while nobody has said so yet.
  let speechReady = null;
  let speechTries = 0;

  let earconCtx = null;
  let ttsPlayer = null;
  let ttsAbort = null;
  let ttsAudioCtx = null;

  let sightActive = false;
  let sightUsingDaemon = false;
  let sightMode = 'eyes_pinch';
  let sightPinchClick = false;
  let sightControlCursor = false;
  let sightHudActive = false;
  let sightAutoFocus = false;
  let sightHandControl = true;
  let sightGazeJump = true;
  let dictateAtGaze = false;
  let sightLastPinchTs = 0;
  let sightPollTimer = null;
  let sightCamStream = null;
  let sightCamTimer = null;
  let sightSmoothX = 0.5;
  let sightSmoothY = 0.5;

  let calOverlay = null;
  let calIdx = 0;
  let calPreviewTimer = null;
  let reticleEl = null;
  let simPointActive = false;
  let simLastSent = 0;

  function el(id) {
    return document.getElementById(id);
  }

  function ensureReticle() {
    if (reticleEl) return reticleEl;
    reticleEl = document.createElement('div');
    reticleEl.id = 'vs-reticle';
    reticleEl.className = 'vs-reticle hidden';
    reticleEl.innerHTML = '<span class="vs-reticle-ring"></span><span class="vs-reticle-tag"></span>';
    document.body.appendChild(reticleEl);
    return reticleEl;
  }

  function showReticle(nx, ny, source, snapLabel) {
    if (sightHudActive && !simPointActive) {
      hideReticle();
      return;
    }
    const r = ensureReticle();
    r.classList.remove('hidden');
    r.dataset.source = source || 'gaze';
    r.style.left = `${Math.max(0, Math.min(1, nx)) * 100}%`;
    r.style.top = `${Math.max(0, Math.min(1, ny)) * 100}%`;
    const tag = r.querySelector('.vs-reticle-tag');
    if (tag) {
      tag.textContent = snapLabel ? `SNAP: ${snapLabel}` : (source === 'hand' ? 'hand' : 'gaze');
      tag.classList.toggle('snapped', Boolean(snapLabel));
    }
  }

  function hideReticle() {
    if (reticleEl) reticleEl.classList.add('hidden');
  }

  function playEarcon(kind) {
    try {
      const AC = window.AudioContext || window.webkitAudioContext;
      if (!AC) return;
      if (!earconCtx) earconCtx = new AC();
      if (earconCtx.state === 'suspended') earconCtx.resume().catch(() => {});
      const now = earconCtx.currentTime;
      const osc = earconCtx.createOscillator();
      const gain = earconCtx.createGain();
      osc.connect(gain);
      gain.connect(earconCtx.destination);
      if (kind === 'error') {
        osc.frequency.setValueAtTime(240, now);
        gain.gain.setValueAtTime(0.08, now);
        gain.gain.exponentialRampToValueAtTime(0.001, now + 0.08);
        osc.start(now);
        osc.stop(now + 0.085);
      } else if (kind === 'stop') {
        osc.frequency.setValueAtTime(380, now);
        osc.frequency.exponentialRampToValueAtTime(220, now + 0.06);
        gain.gain.setValueAtTime(0.09, now);
        gain.gain.exponentialRampToValueAtTime(0.001, now + 0.065);
        osc.start(now);
        osc.stop(now + 0.07);
      } else if (kind === 'ask') {
        osc.frequency.setValueAtTime(587, now);
        osc.frequency.setValueAtTime(784, now + 0.045);
        gain.gain.setValueAtTime(0.07, now);
        gain.gain.exponentialRampToValueAtTime(0.001, now + 0.10);
        osc.start(now);
        osc.stop(now + 0.11);
      } else {
        osc.frequency.setValueAtTime(880, now);
        osc.frequency.exponentialRampToValueAtTime(1320, now + 0.045);
        gain.gain.setValueAtTime(0.07, now);
        gain.gain.exponentialRampToValueAtTime(0.001, now + 0.055);
        osc.start(now);
        osc.stop(now + 0.06);
      }
    } catch {}
  }

  function stopTts() {
    if (ttsAbort) {
      try { ttsAbort.abort(); } catch {}
      ttsAbort = null;
    }
    if (ttsPlayer) {
      try { ttsPlayer.pause(); ttsPlayer.src = ''; } catch {}
      ttsPlayer = null;
    }
    if (ttsAudioCtx) {
      try { ttsAudioCtx.close(); } catch {}
      ttsAudioCtx = null;
    }
  }

  // The voice server names its own default voice. Until it answers, the gateway chooses.
  let serverVoice = '';
  async function defaultVoice() {
    if (serverVoice) return serverVoice;
    try {
      const r = await host.apiFetch('/api/voice/voices');
      if (r.ok) serverVoice = String((await r.json())?.default || '');
    } catch {}
    return serverVoice;
  }

  async function speakText(text) {
    if (!text || !text.trim() || !host) return;
    stopTts();
    const ac = new AbortController();
    ttsAbort = ac;
    try {
      const voice = await defaultVoice();
      if (ac.signal.aborted) return;
      const r = await host.apiFetch('/api/voice/tts/stream', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ text, voice: voice || undefined, speed: 1.0 }),
        signal: ac.signal,
      });
      if (!r.ok) return;
      const ctype = (r.headers.get('content-type') || '').toLowerCase();
      if (ctype.includes('audio/pcm') && r.body && (window.AudioContext || window.webkitAudioContext)) {
        const sr = Number(r.headers.get('x-sample-rate') || '24000') || 24000;
        const AC = window.AudioContext || window.webkitAudioContext;
        ttsAudioCtx = new AC({ sampleRate: sr });
        let nextTime = ttsAudioCtx.currentTime + 0.02;
        const reader = r.body.getReader();
        let leftover = new Uint8Array(0);
        while (true) {
          const { done, value } = await reader.read();
          if (done || ac.signal.aborted) break;
          if (!value || !value.length) continue;
          const merged = new Uint8Array(leftover.length + value.length);
          merged.set(leftover);
          merged.set(value, leftover.length);
          const usable = merged.length - (merged.length % 2);
          leftover = merged.slice(usable);
          if (usable < 2) continue;
          const pcm = new Int16Array(merged.buffer, merged.byteOffset, usable / 2);
          const abuf = ttsAudioCtx.createBuffer(1, pcm.length, sr);
          const ch = abuf.getChannelData(0);
          for (let i = 0; i < pcm.length; i++) ch[i] = pcm[i] / 32768.0;
          const src = ttsAudioCtx.createBufferSource();
          src.buffer = abuf;
          src.connect(ttsAudioCtx.destination);
          const startAt = Math.max(ttsAudioCtx.currentTime, nextTime);
          src.start(startAt);
          nextTime = startAt + abuf.duration;
        }
        return;
      }
      const blob = await r.blob();
      if (ac.signal.aborted) return;
      const url = URL.createObjectURL(blob);
      const audio = new Audio(url);
      ttsPlayer = audio;
      audio.onended = audio.onerror = () => URL.revokeObjectURL(url);
      await audio.play().catch(() => {});
    } catch {}
  }

  function updateStrip(opts) {
    const strip = el('voice-sight-strip');
    if (!strip) return;
    const show = voiceActive || sightActive || simPointActive;
    strip.classList.toggle('hidden', !show);
    if (!show) {
      hideReticle();
      return;
    }

    const statusEl = el('vs-status-text');
    const snapEl = el('vs-snap-pill');
    const handBtn = el('vs-hand-btn');
    const gazeJumpBtn = el('vs-gazejump-btn');
    const dictateBtn = el('vs-dictate-btn');
    const autoFocusBtn = el('vs-autofocus-btn');
    const modeBtn = el('vs-mode-btn');
    const hudBtn = el('vs-hud-btn');
    const cursorBtn = el('vs-cursor-btn');
    const recenterBtn = el('vs-recenter-btn');
    const handCalBtn = el('vs-handcal-btn');
    const calBtn = el('vs-cal-btn');
    const pinchBtn = el('vs-pinch-btn');
    const simBtn = el('vs-sim-btn');

    if (opts && typeof opts.status === 'string' && statusEl) {
      statusEl.textContent = opts.status;
    }
    if (opts && typeof opts.snap === 'string' && snapEl) {
      snapEl.textContent = opts.snap;
      snapEl.classList.toggle('hidden', !opts.snap);
    }
    if (handBtn) {
      handBtn.classList.toggle('hidden', !(sightActive && sightUsingDaemon));
      handBtn.classList.toggle('active', sightHandControl);
      handBtn.textContent = sightHandControl ? 'Hand: ON' : 'Hand: off';
    }
    if (gazeJumpBtn) {
      gazeJumpBtn.classList.toggle('hidden', !(sightActive && sightUsingDaemon && sightHandControl));
      gazeJumpBtn.classList.toggle('active', sightGazeJump);
      gazeJumpBtn.textContent = sightGazeJump ? 'Gaze Jump: ON' : 'Gaze Jump: off';
    }
    if (dictateBtn) {
      dictateBtn.classList.toggle('hidden', !(voiceActive || sightActive));
      dictateBtn.classList.toggle('active', dictateAtGaze);
      dictateBtn.textContent = dictateAtGaze ? 'Dictate: ON' : 'Dictate: off';
    }
    if (autoFocusBtn) {
      autoFocusBtn.classList.toggle('hidden', !(sightActive && sightUsingDaemon));
      autoFocusBtn.classList.toggle('active', sightAutoFocus);
      autoFocusBtn.textContent = sightAutoFocus ? 'Focus: ON' : 'Focus: off';
    }
    if (modeBtn) {
      modeBtn.classList.toggle('hidden', !sightActive);
      const labels = { eyes_pinch: 'Eyes + Pinch', hand_ray: 'Air Trackpad', fused: 'Eyes + Refine' };
      modeBtn.textContent = labels[sightMode] || sightMode;
    }
    if (hudBtn) {
      hudBtn.classList.toggle('hidden', !(sightActive && sightUsingDaemon));
      hudBtn.classList.toggle('active', sightHudActive);
      hudBtn.textContent = sightHudActive ? 'HUD: ON' : 'HUD: off';
    }
    if (cursorBtn) {
      cursorBtn.classList.toggle('hidden', !(sightActive && sightUsingDaemon));
      cursorBtn.classList.toggle('active', sightControlCursor);
      cursorBtn.textContent = sightControlCursor ? 'Cursor: ON' : 'Cursor: off';
    }
    if (recenterBtn) {
      recenterBtn.classList.toggle('hidden', !(sightActive && sightUsingDaemon));
    }
    if (handCalBtn) {
      handCalBtn.classList.toggle('hidden', !(sightActive && sightUsingDaemon));
    }
    if (calBtn) {
      calBtn.classList.toggle('hidden', !(sightActive && sightUsingDaemon));
    }
    if (pinchBtn) {
      pinchBtn.classList.toggle('hidden', !(sightActive && sightUsingDaemon));
      pinchBtn.classList.toggle('active', sightPinchClick);
      pinchBtn.textContent = sightPinchClick ? 'Pinch: ON' : 'Pinch: off';
    }
    if (simBtn) {
      simBtn.classList.toggle('active', simPointActive);
      simBtn.textContent = simPointActive ? 'Point Test: ON' : 'Point Test';
    }
  }

  function downsampleTo16kPcm16(float32, srcRate) {
    const ratio = srcRate / 16000;
    const outLen = Math.max(1, Math.floor(float32.length / ratio));
    const out = new Int16Array(outLen);
    for (let i = 0; i < outLen; i++) {
      const s = Math.max(-1, Math.min(1, float32[Math.floor(i * ratio)] || 0));
      out[i] = s < 0 ? s * 32768 : s * 32767;
    }
    return out.buffer;
  }

  function buildVoiceWsUrl() {
    const apiBase = (host?.getApi?.() || 'http://127.0.0.1:8790').replace(/\/+$/, '');
    const wsBase = apiBase.replace(/^https:/i, 'wss:').replace(/^http:/i, 'ws:');
    const tok = host?.getApiToken?.() || '';
    const qs = tok ? `?token=${encodeURIComponent(tok)}` : '';
    return `${wsBase}/api/voice/stream${qs}`;
  }

  /* ── May I listen, and can anybody here turn it into text? ───────────── */

  /** Asks the gateway. One from before this question existed says nothing; there talking stays on offer. */
  async function checkSpeech() {
    try {
      const r = await host.apiFetch('/api/voice/status');
      if (r.status === 404) speechReady = true;
      else if (r.ok) speechReady = (await r.json())?.speech_to_text === true;
    } catch {}
    // The gateway may still be starting.
    if (speechReady === null && speechTries++ < 12) setTimeout(checkSpeech, 5000);
    showMicSetting();
    return speechReady === true;
  }

  const canListen = () => speechReady === true;

  /** What went wrong with the microphone, in words that say what to do. */
  function micProblem(err, mac = /mac/i.test(navigator.platform || '')) {
    const name = err?.name || '';
    if (name === 'NotAllowedError' || name === 'SecurityError') {
      return mac
        ? 'Your Mac blocks the microphone. Allow Modesty in System Settings, Privacy & Security, Microphone.'
        : 'This computer blocks the microphone. Allow it in the privacy settings and try again.';
    }
    if (name === 'NotFoundError' || name === 'OverconstrainedError') return 'No microphone found. Connect one and try again.';
    if (name === 'NotReadableError' || name === 'AbortError') return 'The microphone does not answer. Another program may be using it.';
    return 'The microphone did not start. Try again.';
  }

  async function micAllowed() {
    try { return (await window.modestyDesktop.getPermissions())?.microphone === true; } catch { return false; }
  }

  async function allowMic(on) {
    try { await window.modestyDesktop.setPermission('microphone', on); } catch {}
    await showMicSetting();
    return micAllowed();
  }

  /** The switch under Permissions: there to take the yes back. A browser keeps that itself. */
  async function showMicSetting() {
    const box = el('mic-setting');
    if (!box || !window.modestyDesktop?.getPermissions) return;
    const on = await micAllowed();
    el('set-microphone').checked = on;
    box.classList.toggle('hidden', !on && !canListen());
  }

  function askForMic() {
    return new Promise((resolve) => {
      const back = document.createElement('div');
      back.className = 'nocturne-modal-backdrop';
      back.innerHTML = `
        <div class="nocturne-modal mic-ask" role="dialog" aria-modal="true" aria-labelledby="mic-ask-title">
          <h3 id="mic-ask-title">May Modesty use the microphone?</h3>
          <p>Modesty listens from when you start talking to it until you stop it. The sound goes to the speech service this Modesty uses.</p>
          <p>You can take this back under Permissions.</p>
          <div class="mic-ask-keys">
            <button type="button" class="btn-ghost" data-mic="no">Not now</button>
            <button type="button" class="btn-primary" data-mic="yes">Allow</button>
          </div>
        </div>`;
      const modals = window.StudioModules?.ModalManager;
      const done = (yes) => { modals?.close?.(back); back.remove(); resolve(yes); };
      back.addEventListener('click', (e) => {
        const key = e.target.closest('[data-mic]');
        if (key || e.target === back) done(key?.dataset.mic === 'yes');
      });
      document.body.appendChild(back);
      modals?.open?.(back, () => done(false), { initialFocus: '[data-mic="yes"]' });
    });
  }

  /** The app refuses the microphone until the person said yes once. In a browser the browser asks. */
  async function mayUseMic() {
    if (!window.modestyDesktop?.getPermissions || await micAllowed()) return true;
    if (!(await askForMic())) return false;
    if (await allowMic(true)) return true;
    host?.showToast?.('That could not be saved. Try again.', 'error');
    return false;
  }

  function stopVoice() {
    voiceActive = false;
    const btn = el('desktop-mic-btn');
    if (btn) btn.classList.remove('active', 'speaking');
    if (voiceProcNode) { try { voiceProcNode.disconnect(); } catch {} voiceProcNode = null; }
    if (voiceAudioCtx) { try { voiceAudioCtx.close(); } catch {} voiceAudioCtx = null; }
    if (voiceStream) { try { voiceStream.getTracks().forEach((t) => t.stop()); } catch {} voiceStream = null; }
    if (voiceWs) { try { voiceWs.close(); } catch {} voiceWs = null; }
    if (mediaRec && mediaRec.state === 'recording') {
      try { mediaRec.stop(); } catch {}
    }
    mediaRec = null;
    updateStrip({ status: sightActive ? 'Sight active' : '' });
  }

  async function startVoiceFallbackRecorder() {
    if (!navigator.mediaDevices?.getUserMedia || !window.MediaRecorder) {
      host?.showToast?.('This window cannot use a microphone.', 'warn');
      return;
    }
    try {
      voiceStream = await navigator.mediaDevices.getUserMedia({ audio: true });
      recChunks = [];
      mediaRec = new MediaRecorder(voiceStream);
      mediaRec.ondataavailable = (ev) => { if (ev.data && ev.data.size) recChunks.push(ev.data); };
      mediaRec.onstop = async () => {
        const blob = new Blob(recChunks, { type: mediaRec?.mimeType || 'audio/webm' });
        stopVoice();
        if (!blob.size || !host) return;
        const dataUrl = await new Promise((resolve, reject) => {
          const r = new FileReader();
          r.onload = () => resolve(String(r.result || ''));
          r.onerror = () => reject(r.error);
          r.readAsDataURL(blob);
        });
        let out = null;
        try {
          const res = await host.apiFetch('/api/voice/stt', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ audio: dataUrl, mime: blob.type || 'audio/webm' }),
          });
          out = await res.json();
        } catch {}
        if (!out?.ok) host.showToast?.('That could not be turned into text. Try again.', 'error');
        if (out?.ok && out.text) {
          const ta = el('msg');
          if (ta) {
            ta.value = (ta.value ? ta.value.trimEnd() + ' ' : '') + out.text;
            ta.dispatchEvent(new Event('input'));
          }
          host.sendCurrentMessage?.();
        }
      };
      mediaRec.start();
      voiceActive = true;
      el('desktop-mic-btn')?.classList.add('active');
      updateStrip({ status: '🎙 Recording (tap mic to finish)…' });
    } catch (err) {
      stopVoice();
      host?.showToast?.(micProblem(err), 'warn');
    }
  }

  async function startLiveVoice() {
    const AC = window.AudioContext || window.webkitAudioContext;
    if (!AC || !navigator.mediaDevices?.getUserMedia || !window.WebSocket) {
      await startVoiceFallbackRecorder();
      return;
    }
    try {
      voiceStream = await navigator.mediaDevices.getUserMedia({
        audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true, channelCount: 1 },
      });
    } catch (err) {
      host?.showToast?.(micProblem(err), 'warn');
      return;
    }

    const ws = new WebSocket(buildVoiceWsUrl());
    ws.binaryType = 'arraybuffer';
    voiceWs = ws;
    let opened = false;
    const timer = setTimeout(() => {
      if (!opened) {
        stopVoice();
        startVoiceFallbackRecorder();
      }
    }, 2500);

    ws.onopen = () => {
      opened = true;
      clearTimeout(timer);
      voiceActive = true;
      el('desktop-mic-btn')?.classList.add('active');
      updateStrip({
        status: dictateAtGaze
          ? '🎙 Look at any window to dictate · say "Ghosthand ..." for commands'
          : '🎙 Live voice ready — speak or point + say "Ghosthand click that"',
      });
      ws.send(JSON.stringify({
        type: 'config',
        workspace: 'desktop',
        direct_ghosthand: true,
        dictate_at_gaze: dictateAtGaze,
        wake_word: 'ghosthand',
        silence_ms: 300,
      }));
      voiceAudioCtx = new AC();
      const src = voiceAudioCtx.createMediaStreamSource(voiceStream);
      voiceProcNode = voiceAudioCtx.createScriptProcessor(2048, 1, 1);
      voiceProcNode.onaudioprocess = (ev) => {
        if (!voiceActive || ws.readyState !== 1) return;
        const buf = downsampleTo16kPcm16(ev.inputBuffer.getChannelData(0), voiceAudioCtx.sampleRate);
        ws.send(buf);
      };
      src.connect(voiceProcNode);
      voiceProcNode.connect(voiceAudioCtx.destination);
    };

    ws.onmessage = (ev) => {
      try {
        const msg = JSON.parse(String(ev.data || '{}'));
        const btn = el('desktop-mic-btn');
        if (msg.type === 'vad') {
          btn?.classList.toggle('speaking', Boolean(msg.speaking));
          if (msg.barge_in) stopTts();
          if (msg.speaking) updateStrip({ status: '🎙 Listening…' });
        } else if (msg.type === 'partial' && msg.text) {
          updateStrip({ status: `🎙 ${msg.text}` });
        } else if (msg.type === 'dictated') {
          const typed = msg.result?.typed || msg.text || '';
          const enterTag = msg.result?.pressed_enter ? ' ↵' : '';
          updateStrip({ status: `⌨ Typed at gaze: "${typed}"${enterTag}` });
        } else if (msg.type === 'wake') {
          playEarcon('confirm');
          updateStrip({ status: '⚡ Ghosthand listening…' });
        } else if (msg.type === 'ghosthand_acted') {
          playEarcon(msg.earcon || 'confirm');
          const ms = msg.total_ms != null ? `${msg.total_ms}ms` : '';
          updateStrip({ status: `⚡ ${msg.text} ${ms}`.trim() });
          if (msg.needs_confirmation && msg.result?.spoken) {
            speakText(msg.result.spoken);
          }
        } else if (msg.type === 'cancelled') {
          stopTts();
          playEarcon('stop');
          updateStrip({ status: '⏹ Cancelled' });
        } else if (msg.type === 'pointer_ack' && msg.snapped) {
          updateStrip({ snap: `SNAP: ${msg.snapped.label || msg.snapped.role || ''}` });
        } else if (msg.type === 'final' && msg.text) {
          updateStrip({ status: `✓ ${msg.text}` });
          const ta = el('msg');
          if (ta) {
            ta.value = (ta.value ? ta.value.trimEnd() + ' ' : '') + msg.text;
            ta.dispatchEvent(new Event('input'));
          }
          host?.sendCurrentMessage?.();
        }
      } catch {}
    };

    ws.onerror = ws.onclose = () => {
      clearTimeout(timer);
      if (voiceActive) stopVoice();
    };
  }

  async function toggleVoice() {
    if (voiceActive) {
      if (voiceWs && voiceWs.readyState === 1) {
        try { voiceWs.send(JSON.stringify({ type: 'flush' })); } catch {}
      }
      setTimeout(stopVoice, 120);
      return;
    }
    if (voiceStarting) return;
    voiceStarting = true;
    try {
      if (!(await checkSpeech())) {
        host?.showToast?.('Modesty cannot listen here: no speech service answers.', 'warn');
        return;
      }
      if (await mayUseMic()) await startLiveVoice();
    } finally {
      voiceStarting = false;
    }
  }

  // -------------------------------------------------------------------------
  // Camera Eye-Gaze + Hand-Pointing Sight (PC daemon :8769 -> WebView fallback)
  // -------------------------------------------------------------------------

  async function probeSightDaemon() {
    // 1) Preferred: go through Modesty gateway (works over Desktop, Web, Mobile; zero CORS)
    if (host?.apiFetch) {
      try {
        const r = await host.apiFetch('/api/ghosthand/sight/health');
        if (r.ok) {
          const d = await r.json();
          if (d && d.ok) return d;
        }
      } catch {}
    }
    // 2) Direct loopback fallback
    try {
      const r = await fetch(`${SIGHT_DAEMON_URL}/health`, { signal: AbortSignal.timeout(700) });
      if (r.ok) {
        const d = await r.json();
        if (d && d.ok) return d;
      }
    } catch {}
    return null;
  }

  async function ensureSightDaemon() {
    const existing = await probeSightDaemon();
    if (existing) return existing;
    if (host?.apiFetch) {
      try {
        updateStrip({ status: '👁 Starting local camera tracker…' });
        const r = await host.apiFetch('/api/ghosthand/sight/start', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ camera: 0, mode: sightMode }),
        });
        if (r.ok) {
          const d = await r.json();
          if (d && d.ok) return d;
        }
      } catch {}
    }
    return null;
  }

  async function sightPost(subpath, body) {
    if (host?.apiFetch) {
      try {
        const r = await host.apiFetch(`/api/ghosthand/sight${subpath}`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(body || {}),
        });
        if (r.ok) return await r.json();
      } catch {}
    }
    const r = await fetch(`${SIGHT_DAEMON_URL}${subpath}`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body || {}),
    });
    return await r.json();
  }

  function stopSight() {
    if (sightUsingDaemon && sightHudActive) {
      fetch(`${SIGHT_DAEMON_URL}/overlay/hud`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ enabled: false }),
      }).catch(() => {});
    }
    sightActive = false;
    sightUsingDaemon = false;
    sightHudActive = false;
    el('desktop-sight-btn')?.classList.remove('active');
    if (sightPollTimer) { clearInterval(sightPollTimer); sightPollTimer = null; }
    if (sightCamTimer) { clearInterval(sightCamTimer); sightCamTimer = null; }
    if (sightCamStream) {
      try { sightCamStream.getTracks().forEach((t) => t.stop()); } catch {}
      sightCamStream = null;
    }
    closeCalibration();
    updateStrip({ snap: '' });
  }

  async function startSightWebCamFallback() {
    if (!navigator.mediaDevices?.getUserMedia) {
      host?.showToast?.('Start ghosthand_sight.py for PC webcam eye/hand tracking.', 'warn');
      return;
    }
    try {
      sightCamStream = await navigator.mediaDevices.getUserMedia({
        video: { width: 320, height: 240, facingMode: 'user' },
      });
    } catch (err) {
      host?.showToast?.(`Webcam unavailable (${err.message || err}). Run ghosthand_sight.py locally.`, 'warn');
      return;
    }
    sightActive = true;
    sightUsingDaemon = false;
    el('desktop-sight-btn')?.classList.add('active');
    updateStrip({ status: voiceActive ? undefined : '👁 Camera Sight active (in-app)', snap: 'Pointing…' });

    const video = document.createElement('video');
    video.srcObject = sightCamStream;
    video.muted = true;
    video.playsInline = true;
    await video.play();
    const canvas = document.createElement('canvas');
    canvas.width = 160;
    canvas.height = 120;
    const cctx = canvas.getContext('2d', { willReadFrequently: true });
    let prev = null;

    sightCamTimer = setInterval(() => {
      if (!sightActive || video.readyState < 2) return;
      cctx.drawImage(video, 0, 0, 160, 120);
      const frame = cctx.getImageData(0, 0, 160, 120).data;
      let sx = 0, sy = 0, wsum = 0;
      if (prev) {
        for (let y = 4; y < 116; y += 2) {
          for (let x = 4; x < 156; x += 2) {
            const i = (y * 160 + x) * 4;
            const r = frame[i], g = frame[i + 1], b = frame[i + 2];
            const diff = Math.abs(r - prev[i]) + Math.abs(g - prev[i + 1]) + Math.abs(b - prev[i + 2]);
            const isSkin = r > 85 && g > 38 && b > 20 && r > g && r > b && (r - g) > 12;
            const w = (diff > 36 ? 2.5 : 0) + (isSkin && y < 90 ? 0.5 : 0);
            if (w > 0) {
              sx += (1.0 - x / 160.0) * w;
              sy += (y / 120.0) * w;
              wsum += w;
            }
          }
        }
      }
      prev = new Uint8ClampedArray(frame);
      if (wsum < 25) return;
      sightSmoothX = sightSmoothX * 0.65 + (sx / wsum) * 0.35;
      sightSmoothY = sightSmoothY * 0.65 + (sy / wsum) * 0.35;
      const payload = {
        type: 'pointer',
        nx: Number(Math.max(0, Math.min(1, sightSmoothX)).toFixed(4)),
        ny: Number(Math.max(0, Math.min(1, sightSmoothY)).toFixed(4)),
        source: 'hand',
        confidence: Math.min(0.95, wsum / 160.0),
        gesture: 'point',
        workspace: 'ghost',
      };
      if (voiceWs && voiceWs.readyState === 1) {
        voiceWs.send(JSON.stringify(payload));
        showReticle(payload.nx, payload.ny, 'hand', '');
      } else if (host) {
        host.apiFetch('/api/ghosthand/pointer', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(payload),
        }).then((r) => r.json()).then((d) => {
          const sn = d?.pointer?.snapped;
          const lbl = sn ? (sn.label || sn.role || '') : '';
          updateStrip({ snap: lbl ? `SNAP: ${lbl}` : 'Pointing…' });
          showReticle(payload.nx, payload.ny, 'hand', lbl);
        }).catch(() => {});
      }
    }, 65);
  }

  async function fetchLivePointer() {
    // 1) Try Modesty gateway first
    if (host?.apiFetch) {
      try {
        const r = await host.apiFetch('/api/ghosthand/pointer');
        if (r.ok) {
          const d = await r.json();
          if (d && d.pointer) return d.pointer;
        }
      } catch {}
    }
    // 2) Direct Ghosthand (:8767) with magnetic AT-SPI snap
    try {
      const r = await fetch('http://127.0.0.1:8767/sight/pointer', { signal: AbortSignal.timeout(400) });
      if (r.ok) {
        const d = await r.json();
        if (d && d.pointer) return d.pointer;
      }
    } catch {}
    // 3) Direct Sight daemon (:8769)
    try {
      const r = await fetch(`${SIGHT_DAEMON_URL}/pointer`, { signal: AbortSignal.timeout(400) });
      if (r.ok) {
        const d = await r.json();
        if (d && d.pointer) {
          d.pointer.fresh = (d.pointer.confidence || 0) >= 0.2;
          return d.pointer;
        }
      }
    } catch {}
    return null;
  }

  async function toggleSight() {
    if (sightActive) {
      stopSight();
      return;
    }
    const daemonInfo = await ensureSightDaemon();
    if (daemonInfo && daemonInfo.ok) {
      sightActive = true;
      sightUsingDaemon = true;
      sightMode = daemonInfo.mode || 'eyes_pinch';
      sightPinchClick = Boolean(daemonInfo.gesture_click);
      sightControlCursor = Boolean(daemonInfo.control_cursor);
      sightAutoFocus = Boolean(daemonInfo.auto_focus);
      sightHandControl = daemonInfo.hand_control !== false;
      sightGazeJump = daemonInfo.gaze_jump !== false;
      sightHudActive = Boolean(daemonInfo.hud_running);
      // Automatically turn on the full-screen transparent HUD overlay across the entire monitor
      if (!sightHudActive) {
        try {
          const hr = await fetch(`${SIGHT_DAEMON_URL}/overlay/hud`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ enabled: true }),
          });
          if (hr.ok) {
            const hd = await hr.json();
            sightHudActive = Boolean(hd && hd.hud);
          }
        } catch {}
      }
      el('desktop-sight-btn')?.classList.add('active');
      updateStrip({
        status: voiceActive ? undefined : `👁 Sight (${daemonInfo.backend}${daemonInfo.calibrated ? ' · calibrated' : ''})`,
        snap: 'Tracking…',
      });
      sightPollTimer = setInterval(async () => {
        if (!sightActive) return;
        try {
          const p = await fetchLivePointer();
          if (!p || (!p.fresh && (p.confidence || 0) < 0.2)) {
            updateStrip({ snap: 'Waiting for eyes/hand…' });
            return;
          }
          if (p.gesture === 'pinch_click' && performance.now() - sightLastPinchTs > 350) {
            sightLastPinchTs = performance.now();
            playEarcon('confirm');
            // If cursor control is off but Pinch: ON, click the element under the reticle inside Modesty Desktop!
            if (sightPinchClick && !sightControlCursor) {
              const cx = Math.round(p.nx * window.innerWidth);
              const cy = Math.round(p.ny * window.innerHeight);
              const target = document.elementFromPoint(cx, cy);
              if (target && typeof target.click === 'function') {
                target.click();
                if (target.matches?.('input, textarea, select, [contenteditable="true"]') && typeof target.focus === 'function') {
                  window.modestyDesktop?.focusWebview?.().catch(() => {});
                  target.focus();
                }
              }
            }
          }
          if (p.snapped) {
            updateStrip({ snap: `SNAP: ${p.snapped.label || p.snapped.role}` });
            showReticle(p.nx, p.ny, p.source, p.snapped.label || p.snapped.role);
          } else {
            const gTag = p.gesture && p.gesture !== 'idle' ? ` · ${p.gesture}` : '';
            updateStrip({ snap: `${p.source}: ${(p.nx * 100).toFixed(0)}%, ${(p.ny * 100).toFixed(0)}%${gTag}` });
            showReticle(p.nx, p.ny, p.source, p.gesture === 'pinch_click' ? 'PINCH!' : '');
          }
        } catch {}
      }, 55);
      return;
    }
    await startSightWebCamFallback();
  }

  async function cycleSightMode() {
    const order = ['eyes_pinch', 'hand_ray', 'fused'];
    sightMode = order[(order.indexOf(sightMode) + 1) % order.length];
    if (sightUsingDaemon) {
      try {
        await sightPost('/mode', { mode: sightMode, gesture_click: sightPinchClick, control_cursor: sightControlCursor });
      } catch {}
    }
    updateStrip({});
  }

  async function toggleHudOverlay() {
    if (!sightUsingDaemon) return;
    const next = !sightHudActive;
    try {
      const r = await fetch(`${SIGHT_DAEMON_URL}/overlay/hud`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ enabled: next }),
      });
      if (r.ok) {
        const d = await r.json();
        sightHudActive = Boolean(d && d.hud);
      }
    } catch {}
    updateStrip({});
  }

  async function toggleHandControl() {
    sightHandControl = !sightHandControl;
    if (sightUsingDaemon) {
      try {
        const res = await sightPost('/mode', {
          mode: sightMode,
          hand_control: sightHandControl,
          gaze_jump: sightGazeJump,
        });
        if (res && typeof res.hand_control === 'boolean') {
          sightHandControl = res.hand_control;
        }
        host?.showToast?.(
          sightHandControl
            ? 'Full-Screen Air Trackpad ON — glide across the entire screen, pinch to click/drag, 2 fingers to scroll, hold fist to re-aim.'
            : 'Hand Control paused.',
          'info',
        );
      } catch {}
    }
    updateStrip({});
  }

  async function toggleGazeJump() {
    sightGazeJump = !sightGazeJump;
    if (sightUsingDaemon) {
      try {
        const res = await sightPost('/mode', {
          mode: sightMode,
          gaze_jump: sightGazeJump,
        });
        if (res && typeof res.gaze_jump === 'boolean') {
          sightGazeJump = res.gaze_jump;
        }
        host?.showToast?.(
          sightGazeJump
            ? 'Gaze Jump ON — raising hand or holding Fist jumps cursor to where you look.'
            : 'Gaze Jump OFF — pure full-screen Air Trackpad mode.',
          'info',
        );
      } catch {}
    }
    updateStrip({});
  }

  async function launchHandCalibration() {
    if (!sightUsingDaemon) return;
    try {
      const r = await fetch(`${SIGHT_DAEMON_URL}/overlay/hand_calibrate`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: '{}',
      });
      const d = await r.json();
      if (d && d.ok) {
        host?.showToast?.('Hand Calibration started — sweep your comfort zone, hold open, then pinch!', 'info');
      }
    } catch {}
  }

  async function toggleAutoFocus() {
    sightAutoFocus = !sightAutoFocus;
    if (sightUsingDaemon) {
      try {
        const res = await sightPost('/mode', {
          mode: sightMode,
          gesture_click: sightPinchClick,
          control_cursor: sightControlCursor,
          auto_focus: sightAutoFocus,
        });
        if (res && typeof res.auto_focus === 'boolean') {
          sightAutoFocus = res.auto_focus;
        }
        host?.showToast?.(
          sightAutoFocus
            ? 'Gaze Auto-Focus ON — look at any window to make it active (yields when you move your mouse).'
            : 'Gaze Auto-Focus off (restored click-to-focus).',
          'info',
        );
      } catch {}
    }
    updateStrip({});
  }

  async function toggleControlCursor() {
    sightControlCursor = !sightControlCursor;
    if (sightControlCursor && !sightPinchClick) {
      sightPinchClick = true; // Auto-enable pinch-click when turning on live OS cursor control
    }
    if (sightUsingDaemon) {
      try {
        const res = await sightPost('/mode', {
          mode: sightMode,
          gesture_click: sightPinchClick,
          control_cursor: sightControlCursor,
        });
        if (sightControlCursor) {
          host?.showToast?.('Real OS cursor control ON — look/point to move, pinch to click, open palm to pause.', 'info');
        }
        if (res && typeof res.control_cursor === 'boolean') {
          sightControlCursor = res.control_cursor;
        }
      } catch {}
    }
    updateStrip({});
  }

  function toggleDictateAtGaze() {
    dictateAtGaze = !dictateAtGaze;
    if (voiceWs && voiceWs.readyState === 1) {
      voiceWs.send(JSON.stringify({
        type: 'config',
        workspace: 'desktop',
        direct_ghosthand: true,
        dictate_at_gaze: dictateAtGaze,
        wake_word: 'ghosthand',
      }));
    }
    updateStrip({
      status: dictateAtGaze
        ? '🎙 Look-to-Dictate ON · say "Ghosthand ..." for commands'
        : '🎙 Chat/Command voice mode (Look-to-Dictate off)',
    });
  }

  async function recenterGaze() {
    if (!sightUsingDaemon) return;
    try {
      const r = await fetch(`${SIGHT_DAEMON_URL}/overlay/recenter`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: '{}',
      });
      const d = await r.json();
      if (d && d.ok) {
        host?.showToast?.('Look at the center bullseye and press Space or Click to recenter.', 'info');
      }
    } catch {}
  }

  async function togglePinchClick() {
    sightPinchClick = !sightPinchClick;
    if (sightUsingDaemon) {
      try {
        await sightPost('/mode', { mode: sightMode, gesture_click: sightPinchClick, control_cursor: sightControlCursor });
      } catch {}
    }
    updateStrip({});
  }

  // -------------------------------------------------------------------------
  // Interactive 5-Point Eye-Gaze Calibration Overlay
  // -------------------------------------------------------------------------

  function closeCalibration() {
    if (calPreviewTimer) {
      clearInterval(calPreviewTimer);
      calPreviewTimer = null;
    }
    if (calOverlay) {
      calOverlay.remove();
      calOverlay = null;
    }
  }

  function renderCalTarget(note) {
    if (!calOverlay) return;
    const pt = CAL_POINTS[calIdx];
    const dot = calOverlay.querySelector('.vs-cal-dot');
    const txt = calOverlay.querySelector('.vs-cal-prompt');
    if (dot && pt) {
      dot.style.left = `${pt.nx * 100}%`;
      dot.style.top = `${pt.ny * 100}%`;
    }
    if (txt && pt) {
      txt.textContent = note
        ? note
        : `Look at the glowing dot (${pt.label} · ${calIdx + 1}/${CAL_POINTS.length}) and click it or press Space`;
    }
  }

  async function captureCalPoint() {
    const pt = CAL_POINTS[calIdx];
    if (!pt) return;
    try {
      const d = await sightPost('/calibrate/point', { nx: pt.nx, ny: pt.ny });
      if (!d || !d.ok) {
        const msg = (d && d.error) || 'No face/eyes detected yet — look at the dot and retry.';
        playEarcon('error');
        renderCalTarget(`⚠ ${msg}`);
        host?.showToast?.(msg, 'warn');
        return;
      }
      playEarcon('confirm');
      calIdx += 1;
      if (calIdx >= CAL_POINTS.length) {
        const sd = await sightPost('/calibrate/solve', {});
        closeCalibration();
        if (sd && sd.ok) {
          host?.showToast?.(`Eye calibration complete (RMSE ${(sd.rmse_norm * 100).toFixed(1)}%)`, 'success');
          updateStrip({ status: '👁 Sight calibrated' });
        } else {
          host?.showToast?.((sd && sd.error) || 'Calibration solve failed', 'error');
        }
      } else {
        renderCalTarget();
      }
    } catch (err) {
      renderCalTarget(`⚠ Calibration request failed: ${err?.message || err}`);
      host?.showToast?.('Could not reach ghosthand_sight.py on :8769', 'error');
    }
  }

  async function startCalibration() {
    if (!sightUsingDaemon) return;
    // Prefer native FULL-SCREEN 9-point calibrator across the entire physical monitor (e.g. 4096x1152)!
    try {
      const r = await fetch(`${SIGHT_DAEMON_URL}/overlay/calibrate`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({}),
      });
      if (r.ok) {
        const d = await r.json();
        if (d && d.ok) {
          host?.showToast?.('Full-screen 9-point calibration launched across your entire monitor — look at each dot & press Space.', 'info');
          return;
        }
      }
    } catch {}
    // Fallback: in-window calibration
    try {
      await sightPost('/calibrate/reset', {});
    } catch {}
    calIdx = 0;
    closeCalibration();
    calOverlay = document.createElement('div');
    calOverlay.className = 'vs-cal-overlay';
    calOverlay.innerHTML =
      '<div class="vs-cal-prompt"></div>' +
      '<img class="vs-cal-preview" alt="Camera tracking preview" />' +
      '<button type="button" class="vs-cal-dot" aria-label="Calibration target"></button>' +
      '<button type="button" class="vs-cal-cancel">Cancel (Esc)</button>';
    calOverlay.querySelector('.vs-cal-dot').onclick = captureCalPoint;
    calOverlay.querySelector('.vs-cal-cancel').onclick = closeCalibration;
    document.body.appendChild(calOverlay);
    const prevImg = calOverlay.querySelector('.vs-cal-preview');
    const refreshPrev = () => {
      if (prevImg) prevImg.src = `${SIGHT_DAEMON_URL}/preview.jpg?t=${Date.now()}`;
    };
    refreshPrev();
    calPreviewTimer = setInterval(refreshPrev, 180);
    renderCalTarget();
  }

  function toggleSimPoint() {
    simPointActive = !simPointActive;
    if (!simPointActive) {
      if (!sightActive) hideReticle();
      updateStrip({ snap: sightActive ? undefined : '' });
      return;
    }
    updateStrip({
      status: voiceActive ? undefined : '✋ Point Test active — move cursor & ask "what is this?" or say "click that"',
      snap: 'Move pointer…',
    });
  }

  function handleSimMouseMove(e) {
    if (!simPointActive) return;
    const now = performance.now();
    if (now - simLastSent < 65) return;
    simLastSent = now;
    const nx = Math.max(0, Math.min(1, e.clientX / Math.max(1, window.innerWidth)));
    const ny = Math.max(0, Math.min(1, e.clientY / Math.max(1, window.innerHeight)));
    const payload = {
      type: 'pointer',
      nx: Number(nx.toFixed(4)),
      ny: Number(ny.toFixed(4)),
      source: 'hand',
      confidence: 0.96,
      gesture: 'point',
      workspace: 'ghost',
    };
    showReticle(nx, ny, 'hand', '');
    if (voiceWs && voiceWs.readyState === 1) {
      voiceWs.send(JSON.stringify(payload));
    } else if (host) {
      host.apiFetch('/api/ghosthand/pointer', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      }).then((r) => r.json()).then((d) => {
        const sn = d?.pointer?.snapped;
        const lbl = sn ? (sn.label || sn.role || '') : '';
        updateStrip({ snap: lbl ? `SNAP: ${lbl}` : `hand: ${(nx * 100).toFixed(0)}%, ${(ny * 100).toFixed(0)}%` });
        showReticle(nx, ny, 'hand', lbl);
      }).catch(() => {});
    }
  }

  function restoreComposerFocus(delayMs = 0) {
    const run = () => {
      if (calOverlay && calOverlay.isConnected) return;
      if (document.body?.dataset?.activeView && document.body.dataset.activeView !== 'chat') return;
      const msg = el('msg');
      if (!msg) return;
      if (window.modestyDesktop && typeof window.modestyDesktop.focusWebview === 'function') {
        window.modestyDesktop.focusWebview().catch(() => {});
      }
      msg.focus();
    };
    if (delayMs > 0) setTimeout(run, delayMs);
    else run();
  }

  function wireControl(id, fn, { refocus = true, postHudRefocus = false } = {}) {
    const node = el(id);
    if (!node) return;
    node.addEventListener('click', async () => {
      node.blur();
      await fn();
      if (refocus) {
        restoreComposerFocus(0);
        if (postHudRefocus) restoreComposerFocus(220);
      }
    });
  }

  function init(studioHost) {
    host = studioHost;
    wireControl('desktop-mic-btn', toggleVoice);
    wireControl('desktop-sight-btn', toggleSight, { refocus: true, postHudRefocus: true });
    wireControl('vs-hand-btn', toggleHandControl);
    wireControl('vs-gazejump-btn', toggleGazeJump);
    wireControl('vs-dictate-btn', toggleDictateAtGaze);
    wireControl('vs-autofocus-btn', toggleAutoFocus);
    wireControl('vs-mode-btn', cycleSightMode);
    wireControl('vs-hud-btn', toggleHudOverlay, { refocus: true, postHudRefocus: true });
    wireControl('vs-cursor-btn', toggleControlCursor);
    wireControl('vs-pinch-btn', togglePinchClick);
    wireControl('vs-recenter-btn', recenterGaze, { refocus: false });
    wireControl('vs-handcal-btn', launchHandCalibration, { refocus: false });
    wireControl('vs-cal-btn', startCalibration, { refocus: false });
    wireControl('vs-sim-btn', toggleSimPoint);
    window.addEventListener('mousemove', handleSimMouseMove, { passive: true });
    el('set-microphone')?.addEventListener('change', (e) => allowMic(e.target.checked));
    document.addEventListener('visibilitychange', () => { if (!document.hidden) checkSpeech(); });
    checkSpeech();

    window.addEventListener('keydown', (e) => {
      if (calOverlay && calOverlay.isConnected) {
        if (e.key === 'Escape') { e.preventDefault(); closeCalibration(); return; }
        if (e.key === ' ' || e.key === 'Enter') { e.preventDefault(); captureCalPoint(); return; }
      }
      if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === 'v') {
        e.preventDefault();
        toggleVoice();
      } else if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === 'e') {
        e.preventDefault();
        toggleSight();
      }
    });
  }

  window.StudioModules = window.StudioModules || {};
  window.StudioModules.VoiceSight = {
    init,
    canListen,
    micProblem,
    toggleVoice,
    toggleSight,
    startCalibration,
    playEarcon,
    speakText,
    stopTts,
  };
})();
