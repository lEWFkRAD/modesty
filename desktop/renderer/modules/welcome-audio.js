/* Modesty Desktop - British Gentleman Host Voice & Quiet Instrument Audio
 * - 100% local voice playback for the geometric Obsidian Mouse commissioning host
 * - Primary: bundled studio Kokoro bm_george British gentleman clips (assets/voice/<plate>.mp3)
 *   decoded via WebAudio decodeAudioData + AnalyserNode for real-time syllable RMS reactivity
 * - Secondary fallback: local browser speechSynthesis selecting an en-GB male voice
 * - Optional live synthesis helper for local gateway POST /api/voice/tts (bm_george / bm_lewis)
 * - Voice defaults ON (user toggleable via VOICE: ON / OFF); mechanical key clicks default OFF
 * - Zero cloud requests, zero em dashes
 */
(() => {
  'use strict';

  const SOUND_ON_KEY = 'modesty_welcome_sound_on';
  const VOICE_ON_KEY = 'modesty_welcome_voice_on';

  const VOICE_PROFILE = {
    id: 'bm_george',
    fallbackId: 'bm_lewis',
    label: 'Warm British Gentleman',
    lang: 'en-GB',
    speed: 1.02,
  };

  const HOST_SCRIPTS = {
    intro: "Oh, hello there. Do come in and make yourself comfortable. I'm Modesty. Before we set anything to work, I'd love to get this desk fitted properly to you. First things first: what should I call you?",
    purpose: "Lovely. Now, tell me where an extra pair of hands would actually make your week a bit easier. Pick whatever feels right, and we'll arrange the place around it.",
    boundaries: "Right then. Every good workshop has a few house rules, and you're the one who sets them. Tell me how much freedom you're comfortable with, and if there's anything I shouldn't touch, just say the word.",
    voice_devices: 'Now, how would you like me to write to you: plain and straightforward, or with all the technical nuts and bolts? And is it just this computer today, or your phone and other machines as well?',
    engine: 'Bear with me a tick while I have a quiet look under the bonnet. Everything here stays right on your own machine, mind you. Not a single word leaves this room.',
    commission: "There we are. Have a quick look over everything we've set out. Nothing gets saved until you give the nod, and whenever you're ready, we'll step right inside.",
  };

  const CLIP_URLS = {
    intro: 'assets/voice/intro.mp3',
    purpose: 'assets/voice/purpose.mp3',
    boundaries: 'assets/voice/boundaries.mp3',
    voice_devices: 'assets/voice/voice_devices.mp3',
    engine: 'assets/voice/engine.mp3',
    commission: 'assets/voice/commission.mp3',
  };

  let clickCtx = null;
  let voiceCtx = null;
  let activeSource = null;
  let activeAnalyser = null;
  let activeMeterRaf = 0;
  let activeSynthTimer = 0;
  let activeToken = 0;
  let activeNativePlaying = false;
  let nativeEndedWired = false;
  let speaking = false;
  let audioBlocked = false;
  let pendingUnlock = null;

  const bufferCache = new Map();
  const levelListeners = new Set();
  const stateListeners = new Set();

  function isEnabled() {
    try {
      return localStorage.getItem(SOUND_ON_KEY) === '1';
    } catch {
      return false;
    }
  }

  function setEnabled(on) {
    const flag = Boolean(on);
    try {
      localStorage.setItem(SOUND_ON_KEY, flag ? '1' : '0');
    } catch {}
    return flag;
  }

  function toggleEnabled() {
    return setEnabled(!isEnabled());
  }

  function isVoiceEnabled() {
    try {
      const v = localStorage.getItem(VOICE_ON_KEY);
      return v === null ? true : v === '1';
    } catch {
      return true;
    }
  }

  function setVoiceEnabled(on) {
    const flag = Boolean(on);
    try {
      localStorage.setItem(VOICE_ON_KEY, flag ? '1' : '0');
    } catch {}
    if (!flag) stopVoice();
    return flag;
  }

  function toggleVoiceEnabled() {
    return setVoiceEnabled(!isVoiceEnabled());
  }

  function emitLevel(lvl) {
    const clamped = lvl < 0 ? 0 : lvl > 1 ? 1 : lvl;
    for (const fn of levelListeners) {
      try { fn(clamped); } catch {}
    }
  }

  function emitState(nextState) {
    speaking = nextState === 'speaking';
    for (const fn of stateListeners) {
      try { fn(nextState, { blocked: audioBlocked }); } catch {}
    }
  }

  function onLevel(fn) {
    if (typeof fn !== 'function') return () => {};
    levelListeners.add(fn);
    return () => levelListeners.delete(fn);
  }

  function onStateChange(fn) {
    if (typeof fn !== 'function') return () => {};
    stateListeners.add(fn);
    return () => stateListeners.delete(fn);
  }

  function ensureClickContext() {
    if (!isEnabled() || typeof window === 'undefined') return null;
    const AudioCtx = window.AudioContext || window.webkitAudioContext;
    if (!AudioCtx) return null;
    try {
      if (!clickCtx) clickCtx = new AudioCtx();
      if (clickCtx.state === 'suspended') clickCtx.resume().catch(() => {});
      return clickCtx;
    } catch {
      return null;
    }
  }

  function ensureVoiceContext() {
    if (typeof window === 'undefined') return null;
    const AudioCtx = window.AudioContext || window.webkitAudioContext;
    if (!AudioCtx) return null;
    try {
      if (!voiceCtx || voiceCtx.state === 'closed') {
        voiceCtx = new AudioCtx();
      }
      return voiceCtx;
    } catch {
      return null;
    }
  }

  function pulseTone(ac, freq, offset, dur, gainPeak, type = 'sine') {
    const t0 = ac.currentTime + offset;
    const osc = ac.createOscillator();
    const g = ac.createGain();
    osc.type = type;
    osc.frequency.setValueAtTime(freq, t0);
    g.gain.setValueAtTime(0.0001, t0);
    g.gain.linearRampToValueAtTime(gainPeak, t0 + 0.005);
    g.gain.exponentialRampToValueAtTime(0.0001, t0 + dur);
    osc.connect(g);
    g.connect(ac.destination);
    osc.start(t0);
    osc.stop(t0 + dur + 0.02);
  }

  function play(kind) {
    const ac = ensureClickContext();
    if (!ac) return false;
    try {
      if (kind === 'detent' || kind === 'step') {
        pulseTone(ac, 680, 0, 0.045, 0.035, 'triangle');
      } else if (kind === 'select') {
        pulseTone(ac, 840, 0, 0.055, 0.04, 'sine');
      } else if (kind === 'confirm') {
        pulseTone(ac, 523.25, 0, 0.14, 0.055, 'sine');
        pulseTone(ac, 783.99, 0.06, 0.22, 0.06, 'sine');
      }
      return true;
    } catch {
      return false;
    }
  }

  function stopMeter() {
    if (activeMeterRaf && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(activeMeterRaf);
    }
    activeMeterRaf = 0;
    if (activeSynthTimer) {
      clearInterval(activeSynthTimer);
      activeSynthTimer = 0;
    }
    emitLevel(0);
  }

  function stopVoice() {
    activeToken += 1;
    pendingUnlock = null;
    audioBlocked = false;
    stopMeter();
    if (activeNativePlaying) {
      activeNativePlaying = false;
      try { window.modestyDesktop?.stopVoiceClip?.(); } catch {}
    }
    if (activeSource) {
      try {
        activeSource.onended = null;
        activeSource.stop();
        activeSource.disconnect();
      } catch {}
      activeSource = null;
    }
    if (activeAnalyser) {
      try { activeAnalyser.disconnect(); } catch {}
      activeAnalyser = null;
    }
    if (typeof window !== 'undefined' && window.speechSynthesis) {
      try { window.speechSynthesis.cancel(); } catch {}
    }
    emitState('idle');
  }

  function pickBritishSpeechVoice(voices) {
    const list = Array.isArray(voices) ? voices : [];
    const gb = list.filter((v) => /en[-_]gb/i.test(String(v?.lang || '')));
    const maleHint = /\b(george|daniel|arthur|oliver|lewis|ryan|alfie|male)\b/i;
    const femaleHint = /\bfemale\b/i;
    const isMale = (v) => {
      const name = String(v?.name || '');
      return !femaleHint.test(name) && maleHint.test(name);
    };
    const preferredMale = gb.find(isMale);
    if (preferredMale) return preferredMale;
    if (gb.length) return gb[0];
    const anyEn = list.find((v) => /^en/i.test(String(v?.lang || '')) && isMale(v));
    return anyEn || list.find((v) => /^en/i.test(String(v?.lang || ''))) || null;
  }

  function speakWithBrowserFallback(text, token) {
    if (typeof window === 'undefined' || !window.speechSynthesis || typeof window.SpeechSynthesisUtterance !== 'function') {
      emitState('idle');
      return false;
    }
    try {
      window.speechSynthesis.cancel();
      const utt = new window.SpeechSynthesisUtterance(text);
      utt.lang = VOICE_PROFILE.lang;
      utt.rate = VOICE_PROFILE.speed;
      utt.pitch = 0.92;
      const chosen = pickBritishSpeechVoice(window.speechSynthesis.getVoices?.() || []);
      if (chosen) utt.voice = chosen;

      let phase = 0;
      utt.onstart = () => {
        if (token !== activeToken) return;
        emitState('speaking');
        activeSynthTimer = setInterval(() => {
          if (token !== activeToken) return;
          phase += 0.34;
          const env = 0.22 + Math.abs(Math.sin(phase) * Math.cos(phase * 0.47)) * 0.58;
          emitLevel(env);
        }, 48);
      };
      utt.onend = utt.onerror = () => {
        if (token !== activeToken) return;
        stopMeter();
        emitState('idle');
      };
      window.speechSynthesis.speak(utt);
      return true;
    } catch {
      emitState('idle');
      return false;
    }
  }

  async function loadDecodedClip(ac, plateId) {
    if (bufferCache.has(plateId)) {
      return bufferCache.get(plateId);
    }
    const url = CLIP_URLS[plateId];
    if (!url || typeof fetch !== 'function') return null;
    const res = await fetch(url);
    if (!res.ok) return null;
    const arr = await res.arrayBuffer();
    if (!arr || !arr.byteLength) return null;
    const decoded = await ac.decodeAudioData(arr.slice(0));
    bufferCache.set(plateId, decoded);
    return decoded;
  }

  function playDecodedBuffer(ac, audioBuf, token) {
    if (token !== activeToken || !audioBuf) return false;
    const source = ac.createBufferSource();
    const analyser = ac.createAnalyser();
    const gain = ac.createGain();
    analyser.fftSize = 256;
    analyser.smoothingTimeConstant = 0.65;
    gain.gain.value = 0.96;

    source.buffer = audioBuf;
    source.connect(analyser);
    analyser.connect(gain);
    gain.connect(ac.destination);

    activeSource = source;
    activeAnalyser = analyser;
    const samples = new Uint8Array(analyser.fftSize);

    const sampleMeter = () => {
      if (token !== activeToken || !activeAnalyser) return;
      activeAnalyser.getByteTimeDomainData(samples);
      let sumSq = 0;
      for (let i = 0; i < samples.length; i++) {
        const v = (samples[i] - 128) / 128;
        sumSq += v * v;
      }
      const rms = Math.sqrt(sumSq / samples.length);
      const level = Math.min(1, Math.max(0, (rms - 0.012) * 5.2));
      emitLevel(level);
      if (typeof requestAnimationFrame === 'function') {
        activeMeterRaf = requestAnimationFrame(sampleMeter);
      }
    };

    source.onended = () => {
      if (token !== activeToken) return;
      activeSource = null;
      if (activeAnalyser) {
        try { activeAnalyser.disconnect(); } catch {}
        activeAnalyser = null;
      }
      stopMeter();
      emitState('idle');
    };

    audioBlocked = false;
    emitState('speaking');
    source.start(0);
    if (typeof requestAnimationFrame === 'function') {
      activeMeterRaf = requestAnimationFrame(sampleMeter);
    }
    return true;
  }

  async function synthesizeLive(apiFetch, text) {
    if (typeof apiFetch !== 'function' || !text) return null;
    try {
      const res = await apiFetch('/api/voice/tts', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          text,
          voice: VOICE_PROFILE.id,
          speed: VOICE_PROFILE.speed,
        }),
      });
      if (!res || !res.ok) return null;
      const arr = await res.arrayBuffer();
      return arr && arr.byteLength ? arr : null;
    } catch {
      return null;
    }
  }

  function wireNativeEndedListener() {
    if (nativeEndedWired || typeof window === 'undefined') return;
    if (typeof window.modestyDesktop?.onVoiceEnded !== 'function') return;
    nativeEndedWired = true;
    window.modestyDesktop.onVoiceEnded(() => {
      if (!activeNativePlaying) return;
      activeNativePlaying = false;
      stopMeter();
      emitState('idle');
    });
  }

  async function tryNativeDesktopClip(plateId, token) {
    if (typeof window === 'undefined' || typeof window.modestyDesktop?.playVoiceClip !== 'function') {
      return false;
    }
    if (!CLIP_URLS[plateId]) return false;
    wireNativeEndedListener();
    try {
      const res = await window.modestyDesktop.playVoiceClip(plateId);
      if (token !== activeToken) {
        try { window.modestyDesktop?.stopVoiceClip?.(); } catch {}
        return true;
      }
      if (!res || !res.ok) return false;
      activeNativePlaying = true;
      audioBlocked = false;
      emitState('speaking');
      let phase = 0;
      activeSynthTimer = setInterval(() => {
        if (token !== activeToken || !activeNativePlaying) return;
        phase += 0.28;
        const pauseGate = Math.sin(phase * 0.21) > -0.62 ? 1 : 0.08;
        const syllable = 0.18 + Math.abs(Math.sin(phase) * Math.cos(phase * 0.43)) * 0.68;
        emitLevel(syllable * pauseGate);
      }, 42);
      return true;
    } catch {
      return false;
    }
  }

  async function speakPlate(plateId, opts = {}) {
    stopVoice();
    if (!isVoiceEnabled() && !opts.force) {
      return false;
    }
    const token = activeToken;
    const text = String(opts.text || HOST_SCRIPTS[plateId] || '').trim();
    if (!text) return false;

    if (!opts.useLiveTts) {
      const playedNative = await tryNativeDesktopClip(plateId, token);
      if (playedNative) return true;
      if (token !== activeToken) return false;
    }

    const ac = ensureVoiceContext();
    if (!ac) {
      return speakWithBrowserFallback(text, token);
    }

    try {
      if (ac.state === 'suspended') {
        await ac.resume().catch(() => {});
      }
      if (token !== activeToken) return false;

      if (ac.state !== 'running') {
        audioBlocked = true;
        pendingUnlock = { plateId, opts };
        emitState('blocked');
        return false;
      }

      let audioBuf = null;
      if (opts.useLiveTts && typeof opts.apiFetch === 'function') {
        const liveArr = await synthesizeLive(opts.apiFetch, text);
        if (token !== activeToken) return false;
        if (liveArr) {
          audioBuf = await ac.decodeAudioData(liveArr.slice(0)).catch(() => null);
        }
      }

      if (!audioBuf) {
        audioBuf = await loadDecodedClip(ac, plateId).catch(() => null);
      }
      if (token !== activeToken) return false;

      if (audioBuf) {
        return playDecodedBuffer(ac, audioBuf, token);
      }
      return speakWithBrowserFallback(text, token);
    } catch {
      if (token !== activeToken) return false;
      return speakWithBrowserFallback(text, token);
    }
  }

  function unlockPending() {
    if (!pendingUnlock || !isVoiceEnabled()) return false;
    const saved = pendingUnlock;
    pendingUnlock = null;
    speakPlate(saved.plateId, saved.opts);
    return true;
  }

  function getScript(plateId) {
    return HOST_SCRIPTS[plateId] || '';
  }

  const api = {
    SOUND_ON_KEY,
    VOICE_ON_KEY,
    VOICE_PROFILE,
    HOST_SCRIPTS,
    CLIP_URLS,
    isEnabled,
    setEnabled,
    toggleEnabled,
    isVoiceEnabled,
    setVoiceEnabled,
    toggleVoiceEnabled,
    isSpeaking: () => speaking,
    isAudioBlocked: () => audioBlocked,
    getScript,
    pickBritishSpeechVoice,
    synthesizeLive,
    speakPlate,
    stopVoice,
    unlockPending,
    onLevel,
    onStateChange,
    play,
  };

  if (typeof window !== 'undefined') {
    window.ModestyWelcomeAudio = api;
  }
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  }
})();
