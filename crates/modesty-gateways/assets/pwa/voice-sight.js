let mediaRec = null, recChunks = [], recStream = null, speechRec = null;
let ttsUnlocked = false, activeAudioUrl = null;
const ttsPlayer = $('#tts-player');

function unlockTtsAudio() {
  if (ttsUnlocked || !ttsPlayer) return;
  try {
    ttsPlayer.src = SILENT_WAV_URL;
    const p = ttsPlayer.play();
    if (p && typeof p.then === 'function') {
      p.then(() => { ttsPlayer.pause(); ttsPlayer.currentTime = 0; ttsUnlocked = true; }).catch(() => {});
    } else {
      ttsUnlocked = true;
    }
  } catch (e) {}
}

function stopVoicePlayback() {
  if (ttsPlayer) {
    try { ttsPlayer.pause(); ttsPlayer.currentTime = 0; ttsPlayer.removeAttribute('src'); ttsPlayer.load(); } catch (e) {}
  }
  if (activeAudioUrl) {
    try { URL.revokeObjectURL(activeAudioUrl); } catch (e) {}
    activeAudioUrl = null;
  }
  try { window.speechSynthesis && window.speechSynthesis.cancel(); } catch (e) {}
  $$('.speak-btn.speaking').forEach(b => b.classList.remove('speaking'));
}

async function speakText(text, btn) {
  unlockTtsAudio();
  if (btn && btn.classList.contains('speaking')) { stopVoicePlayback(); return; }
  stopVoicePlayback();
  if (!text || !text.trim()) return;
  if (btn) btn.classList.add('speaking');
  try {
    const r = await apiFetch('/api/voice/tts', {
      method:'POST', headers:{'Content-Type':'application/json'},
      body: JSON.stringify({ text, voice: activeTtsVoice })
    });
    if (r.ok && ttsPlayer) {
      const blob = await r.blob();
      const url = URL.createObjectURL(blob);
      activeAudioUrl = url;
      ttsPlayer.src = url;
      ttsPlayer.onended = ttsPlayer.onerror = () => {
        if (activeAudioUrl === url) { URL.revokeObjectURL(url); activeAudioUrl = null; }
        if (btn) btn.classList.remove('speaking');
      };
      await ttsPlayer.play();
      return;
    }
  } catch (e) {}
  if (window.speechSynthesis) {
    const clean = text.replace(/```[\s\S]*?```/g, ' ').replace(/[#*`>_]/g, '').slice(0, 1200);
    const u = new SpeechSynthesisUtterance(clean);
    u.onend = u.onerror = () => { if (btn) btn.classList.remove('speaking'); };
    window.speechSynthesis.speak(u);
  } else if (btn) {
    btn.classList.remove('speaking');
  }
}

async function finishRecording(blob, mime) {
  const mic = $('#mic-btn');
  mic.classList.remove('recording');
  mic.classList.add('transcribing');
  document.body.classList.remove('recording');
  try {
    const dataUrl = await new Promise((resolve, reject) => {
      const r = new FileReader();
      r.onload = () => resolve(String(r.result || ''));
      r.onerror = () => reject(r.error);
      r.readAsDataURL(blob);
    });
    const res = await apiFetch('/api/voice/stt', {
      method:'POST', headers:{'Content-Type':'application/json'},
      body: JSON.stringify({ audio: dataUrl, mime })
    });
    const out = await res.json();
    if (out && out.ok && out.text) {
      const ta = $('#msg');
      ta.value = (ta.value ? ta.value.trimEnd() + ' ' : '') + out.text;
      autoGrowInput();
      if (autoSendVoice && !isBusy) send();
    } else if (out && out.error) {
      alert('Voice STT: ' + out.error);
    }
  } catch (e) {
    alert('Voice transcription failed: ' + (e.message || e));
  } finally {
    mic.classList.remove('transcribing');
  }
}

async function toggleMic() {
  unlockTtsAudio();
  const mic = $('#mic-btn');
  if (mediaRec && mediaRec.state === 'recording') {
    haptic(12);
    mediaRec.stop();
    return;
  }
  if (speechRec) {
    try { speechRec.stop(); } catch (e) {}
    speechRec = null;
    mic.classList.remove('recording');
    document.body.classList.remove('recording');
    return;
  }
  if (navigator.mediaDevices && navigator.mediaDevices.getUserMedia && window.MediaRecorder) {
    try {
      recStream = await navigator.mediaDevices.getUserMedia({ audio: true });
      const candidates = [
        'audio/webm;codecs=opus',
        'audio/webm',
        'audio/mp4',
        'audio/ogg;codecs=opus'
      ];
      const mime = (typeof MediaRecorder.isTypeSupported === 'function')
        ? (candidates.find(t => MediaRecorder.isTypeSupported(t)) || '')
        : '';
      mediaRec = mime ? new MediaRecorder(recStream, { mimeType: mime }) : new MediaRecorder(recStream);
      recChunks = [];
      mediaRec.ondataavailable = ev => { if (ev.data && ev.data.size) recChunks.push(ev.data); };
      mediaRec.onstop = () => {
        const chunkMime = recChunks.find(c => c && c.type)?.type || '';
        const fallbackMime = /^((?!chrome|android).)*safari/i.test(navigator.userAgent || '') ? 'audio/mp4' : 'audio/webm';
        const finalMime = (mediaRec && mediaRec.mimeType) || mime || chunkMime || fallbackMime;
        const blob = new Blob(recChunks, { type: finalMime });
        if (recStream) { recStream.getTracks().forEach(t => t.stop()); recStream = null; }
        mediaRec = null;
        if (blob.size > 0) finishRecording(blob, finalMime);
        else { mic.classList.remove('recording'); document.body.classList.remove('recording'); }
      };
      mediaRec.start();
      haptic(14);
      mic.classList.add('recording');
      document.body.classList.add('recording');
      return;
    } catch (e) {
      const name = (e && e.name) || '';
      if (name === 'NotAllowedError' || name === 'PermissionDeniedError' || name === 'SecurityError') {
        alert('Microphone permission was denied. Enable Microphone access for Safari/Modesty in iOS Settings and try again.');
        return;
      }
      if (name === 'NotFoundError' || name === 'DevicesNotFoundError') {
        alert('No microphone device was found on this device.');
        return;
      }
    }
  }
  const SR = window.SpeechRecognition || window.webkitSpeechRecognition;
  if (!SR) { alert('Microphone access requires HTTPS or Tailscale Serve, or a browser supporting audio capture.'); return; }
  speechRec = new SR();
  speechRec.lang = 'en-US'; speechRec.interimResults = false;
  speechRec.onresult = ev => {
    const txt = ev.results?.[0]?.[0]?.transcript || '';
    if (txt) {
      const ta = $('#msg');
      ta.value = (ta.value ? ta.value.trimEnd() + ' ' : '') + txt;
      autoGrowInput();
      if (autoSendVoice && !isBusy) send();
    }
  };
  speechRec.onend = speechRec.onerror = () => {
    speechRec = null; mic.classList.remove('recording'); document.body.classList.remove('recording');
  };
  mic.classList.add('recording'); document.body.classList.add('recording');
  speechRec.start();
}

/* ── Live Streaming Voice (/api/voice/stream) + Earcons + Camera Sight ── */
let voiceWs = null;
let voiceAudioCtx = null;
let voiceStream = null;
let voiceProcNode = null;
let voiceLiveActive = false;
let earconCtx = null;

function playEarcon(kind = 'confirm') {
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
      osc.start(now); osc.stop(now + 0.085);
    } else if (kind === 'stop') {
      osc.frequency.setValueAtTime(380, now);
      osc.frequency.exponentialRampToValueAtTime(220, now + 0.06);
      gain.gain.setValueAtTime(0.09, now);
      gain.gain.exponentialRampToValueAtTime(0.001, now + 0.065);
      osc.start(now); osc.stop(now + 0.07);
    } else if (kind === 'ask') {
      osc.frequency.setValueAtTime(587, now);
      osc.frequency.setValueAtTime(784, now + 0.045);
      gain.gain.setValueAtTime(0.07, now);
      gain.gain.exponentialRampToValueAtTime(0.001, now + 0.10);
      osc.start(now); osc.stop(now + 0.11);
    } else {
      osc.frequency.setValueAtTime(880, now);
      osc.frequency.exponentialRampToValueAtTime(1320, now + 0.045);
      gain.gain.setValueAtTime(0.07, now);
      gain.gain.exponentialRampToValueAtTime(0.001, now + 0.055);
      osc.start(now); osc.stop(now + 0.06);
    }
  } catch (e) {}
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

function stopLiveVoice() {
  voiceLiveActive = false;
  const mic = $('#mic-btn');
  if (mic) mic.classList.remove('recording', 'transcribing');
  document.body.classList.remove('recording');
  if (voiceProcNode) { try { voiceProcNode.disconnect(); } catch (e) {} voiceProcNode = null; }
  if (voiceAudioCtx) { try { voiceAudioCtx.close(); } catch (e) {} voiceAudioCtx = null; }
  if (voiceStream) { try { voiceStream.getTracks().forEach(t => t.stop()); } catch (e) {} voiceStream = null; }
  if (voiceWs) { try { voiceWs.close(); } catch (e) {} voiceWs = null; }
}

async function startLiveVoiceStream() {
  const AC = window.AudioContext || window.webkitAudioContext;
  if (!AC || !navigator.mediaDevices?.getUserMedia || !window.WebSocket) return false;
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const tok = (typeof authToken !== 'undefined' && authToken) ? ('?token=' + encodeURIComponent(authToken)) : '';
  const wsUrl = `${proto}//${location.host}/api/voice/stream${tok}`;
  return new Promise(async (resolve) => {
    let settled = false;
    try {
      voiceStream = await navigator.mediaDevices.getUserMedia({
        audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true, channelCount: 1 }
      });
    } catch (e) {
      resolve(false);
      return;
    }
    const ws = new WebSocket(wsUrl);
    ws.binaryType = 'arraybuffer';
    voiceWs = ws;
    const openTimer = setTimeout(() => {
      if (!settled) { settled = true; stopLiveVoice(); resolve(false); }
    }, 2500);
    ws.onopen = () => {
      clearTimeout(openTimer);
      voiceLiveActive = true;
      const mic = $('#mic-btn');
      if (mic) mic.classList.add('recording');
      document.body.classList.add('recording');
      haptic(14);
      ws.send(JSON.stringify({ type: 'config', workspace: 'ghost', direct_ghosthand: true, silence_ms: 280 }));
      voiceAudioCtx = new AC();
      const src = voiceAudioCtx.createMediaStreamSource(voiceStream);
      voiceProcNode = voiceAudioCtx.createScriptProcessor(2048, 1, 1);
      voiceProcNode.onaudioprocess = (ev) => {
        if (!voiceLiveActive || ws.readyState !== 1) return;
        const buf = downsampleTo16kPcm16(ev.inputBuffer.getChannelData(0), voiceAudioCtx.sampleRate);
        ws.send(buf);
      };
      src.connect(voiceProcNode);
      voiceProcNode.connect(voiceAudioCtx.destination);
      if (!settled) { settled = true; resolve(true); }
    };
    ws.onmessage = (ev) => {
      try {
        const msg = JSON.parse(String(ev.data || '{}'));
        const ta = $('#msg');
        if (msg.type === 'vad' && msg.barge_in) {
          stopVoicePlayback();
        } else if (msg.type === 'partial' && msg.text && ta) {
          ta.placeholder = '🎙 ' + msg.text;
        } else if (msg.type === 'ghosthand_acted') {
          playEarcon(msg.earcon || 'confirm');
          haptic(10);
          if (ta) ta.placeholder = `⚡ ${msg.text} (${msg.total_ms || 0}ms)`;
          if (msg.needs_confirmation && msg.result?.spoken) {
            speakText(msg.result.spoken);
          }
        } else if (msg.type === 'cancelled') {
          stopVoicePlayback();
          playEarcon('stop');
          if (ta) ta.placeholder = '⏹ stopped';
        } else if (msg.type === 'pointer_ack' && msg.snapped) {
          updateSightBadge(msg.snapped.label || msg.snapped.role || '');
        } else if (msg.type === 'final' && msg.text && ta) {
          ta.placeholder = 'ask modesty anything…';
          ta.value = (ta.value ? ta.value.trimEnd() + ' ' : '') + msg.text;
          autoGrowInput();
          if (autoSendVoice && !isBusy) send();
        }
      } catch (e) {}
    };
    ws.onerror = ws.onclose = () => {
      clearTimeout(openTimer);
      if (!settled) { settled = true; stopLiveVoice(); resolve(false); }
      else if (voiceLiveActive) { stopLiveVoice(); }
    };
  });
}

async function toggleMicLiveOrFallback() {
  unlockTtsAudio();
  if (voiceLiveActive) {
    haptic(12);
    if (voiceWs && voiceWs.readyState === 1) {
      try { voiceWs.send(JSON.stringify({ type: 'flush' })); } catch (e) {}
    }
    setTimeout(stopLiveVoice, 120);
    return;
  }
  const ok = await startLiveVoiceStream();
  if (!ok) {
    await toggleMic();
  }
}

/* ── Camera Sight (Browser Eye/Hand Pointing -> Ghosthand) ── */
let sightActive = false;
let sightStream = null;
let sightTimer = null;
let sightHudEl = null;
let sightSmoothX = 0.5, sightSmoothY = 0.5;

function updateSightBadge(label) {
  if (!sightHudEl) return;
  const b = sightHudEl.querySelector('.sight-snap');
  if (b) b.textContent = label ? ('SNAP: ' + label) : 'pointing…';
}

function stopSightMode() {
  sightActive = false;
  const btn = $('#sight-btn');
  if (btn) btn.classList.remove('recording');
  if (sightTimer) { clearInterval(sightTimer); sightTimer = null; }
  if (sightStream) { try { sightStream.getTracks().forEach(t => t.stop()); } catch (e) {} sightStream = null; }
  if (sightHudEl) { sightHudEl.remove(); sightHudEl = null; }
}

async function toggleSightMode() {
  if (sightActive) { stopSightMode(); return; }
  if (!navigator.mediaDevices?.getUserMedia) {
    alert('Camera access requires HTTPS or Tailscale Serve.');
    return;
  }
  try {
    sightStream = await navigator.mediaDevices.getUserMedia({ video: { width: 320, height: 240, facingMode: 'user' } });
  } catch (e) {
    alert('Camera permission denied or unavailable.');
    return;
  }
  sightActive = true;
  const btn = $('#sight-btn');
  if (btn) btn.classList.add('recording');
  const video = document.createElement('video');
  video.srcObject = sightStream;
  video.muted = true;
  video.playsInline = true;
  await video.play();

  const canvas = document.createElement('canvas');
  canvas.width = 160; canvas.height = 120;
  const cctx = canvas.getContext('2d', { willReadFrequently: true });
  let prevFrame = null;

  sightHudEl = document.createElement('div');
  sightHudEl.style.cssText = 'position:fixed;bottom:84px;right:16px;z-index:999;background:rgba(12,24,38,0.88);border:1px solid #38bdf8;border-radius:12px;padding:6px 10px;color:#e0f2fe;font:12px ui-monospace,monospace;display:flex;align-items:center;gap:8px;backdrop-filter:blur(8px);';
  sightHudEl.innerHTML = '<span style="width:8px;height:8px;border-radius:50%;background:#38bdf8;display:inline-block"></span><span class="sight-snap">Sight active</span>';
  document.body.appendChild(sightHudEl);

  sightTimer = setInterval(() => {
    if (!sightActive || video.readyState < 2) return;
    cctx.drawImage(video, 0, 0, 160, 120);
    const frame = cctx.getImageData(0, 0, 160, 120).data;
    // Fast motion + bright-skin fingertip/head centroid tracking (mirrored X)
    let sx = 0, sy = 0, wsum = 0;
    if (prevFrame) {
      for (let y = 4; y < 116; y += 2) {
        for (let x = 4; x < 156; x += 2) {
          const i = (y * 160 + x) * 4;
          const r = frame[i], g = frame[i + 1], b = frame[i + 2];
          const diff = Math.abs(r - prevFrame[i]) + Math.abs(g - prevFrame[i + 1]) + Math.abs(b - prevFrame[i + 2]);
          const isSkin = r > 85 && g > 38 && b > 20 && r > g && r > b && (r - g) > 12;
          const weight = (diff > 36 ? 2.5 : 0) + (isSkin && y < 90 ? 0.5 : 0);
          if (weight > 0) {
            sx += (1.0 - x / 160.0) * weight;
            sy += (y / 120.0) * weight;
            wsum += weight;
          }
        }
      }
    }
    prevFrame = new Uint8ClampedArray(frame);
    if (wsum < 25) return;
    const nx = Math.max(0, Math.min(1, sx / wsum));
    const ny = Math.max(0, Math.min(1, sy / wsum));
    sightSmoothX = sightSmoothX * 0.65 + nx * 0.35;
    sightSmoothY = sightSmoothY * 0.65 + ny * 0.35;
    const payload = {
      type: 'pointer',
      nx: Number(sightSmoothX.toFixed(4)),
      ny: Number(sightSmoothY.toFixed(4)),
      source: 'hand',
      confidence: Math.min(0.95, wsum / 160.0),
      gesture: 'point',
      workspace: 'ghost',
    };
    if (voiceWs && voiceWs.readyState === 1) {
      voiceWs.send(JSON.stringify(payload));
    } else {
      apiFetch('/api/ghosthand/pointer', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      }).then(r => r.json()).then(d => {
        if (d?.pointer?.snapped) updateSightBadge(d.pointer.snapped.label || d.pointer.snapped.role || '');
      }).catch(() => {});
    }
  }, 60);
}

$('#mic-btn').onclick = toggleMicLiveOrFallback;
const sightBtnEl = $('#sight-btn');
if (sightBtnEl) sightBtnEl.onclick = toggleSightMode;

/* Status, Sessions & Controls Sync */
