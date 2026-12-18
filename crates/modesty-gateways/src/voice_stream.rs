//! Universal low-latency multimodal Voice + Eye-Gaze/Hand-Pointing gateway.
//!
//! Serves ALL clients identically — PC desktop, web browser/PWA, iOS/Android mobile app,
//! and Discord voice bridge:
//!   - `GET  /api/voice/stream`       Binary 16kHz PCM16 streaming STT with adaptive VAD,
//!     speculative Ghosthand `/prewarm`, deictic `/act_intent`,
//!     barge-in, and multiplexed live pointer/gaze/hand frames.
//!   - `POST /api/voice/tts/stream`   Chunked streaming TTS passthrough (falls back to `/tts`).
//!   - `GET  /api/ghosthand/pointer`  Current fused eye-gaze + hand-pointing state & magnetic snap.
//!   - `POST /api/ghosthand/pointer`  Push live gaze/hand/touch pointer + gestures to Ghosthand.
//!   - `POST /api/ghosthand/intent`   One-hop deictic/natural GUI execution via `/act_intent`.
//!   - `POST /api/ghosthand/prewarm`  Speculative prewarm trigger.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use axum::{
    body::Body,
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::web::{
    build_multipart_audio, is_kokoro_voice, resolve_voice_targets, strip_markdown_for_tts,
    voice_http,
};

const PCM_SAMPLE_RATE: u32 = 16_000;
const BYTES_PER_SAMPLE: usize = 2; // i16 mono
const MAX_UTTERANCE_BYTES: usize = PCM_SAMPLE_RATE as usize * BYTES_PER_SAMPLE * 20; // 20s safety cap

fn ghosthand_base_url() -> String {
    std::env::var("MODESTY_GHOSTHAND_URL")
        .or_else(|_| std::env::var("GHOSTHAND_URL"))
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8767".to_string())
}

fn sight_base_url() -> String {
    std::env::var("MODESTY_SIGHT_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8769".to_string())
}

fn sight_child_slot() -> &'static std::sync::Mutex<Option<std::process::Child>> {
    static CHILD: OnceLock<std::sync::Mutex<Option<std::process::Child>>> = OnceLock::new();
    CHILD.get_or_init(|| std::sync::Mutex::new(None))
}

fn fallback_pointer_slot() -> &'static std::sync::Mutex<Option<Value>> {
    static PTR: OnceLock<std::sync::Mutex<Option<Value>>> = OnceLock::new();
    PTR.get_or_init(|| std::sync::Mutex::new(None))
}

fn ghosthand_http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(600))
            .timeout(Duration::from_secs(6))
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_nodelay(true)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// Fast, zero-dependency adaptive energy + zero-crossing-rate VAD for 16kHz PCM16.
#[derive(Debug, Clone)]
pub(crate) struct AdaptiveVad {
    noise_floor: f32,
    speaking: bool,
    speech_ms: u64,
    silence_ms: u64,
    short_silence_ms: u64,
    long_silence_ms: u64,
    min_speech_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VadTransition {
    None,
    SpeechStart,
    UtteranceReady,
}

impl AdaptiveVad {
    pub(crate) fn new(short_silence_ms: u64) -> Self {
        let short = short_silence_ms.clamp(160, 1200);
        Self {
            noise_floor: 0.008,
            speaking: false,
            speech_ms: 0,
            silence_ms: 0,
            short_silence_ms: short,
            long_silence_ms: (short + 140).min(1400),
            min_speech_ms: 180,
        }
    }

    pub(crate) fn is_speaking(&self) -> bool {
        self.speaking
    }

    pub(crate) fn speech_ms(&self) -> u64 {
        self.speech_ms
    }

    pub(crate) fn reset(&mut self) {
        self.speaking = false;
        self.speech_ms = 0;
        self.silence_ms = 0;
    }

    /// Analyze a 16kHz mono PCM16 chunk and return any VAD transition.
    pub(crate) fn push_pcm16(&mut self, bytes: &[u8]) -> VadTransition {
        let samples = bytes.len() / BYTES_PER_SAMPLE;
        if samples == 0 {
            return VadTransition::None;
        }
        let chunk_ms = ((samples as u64) * 1000 / PCM_SAMPLE_RATE as u64).max(1);
        let mut sum_sq = 0.0_f64;
        let mut prev_pos = false;
        let mut zcr_count = 0_usize;

        for (i, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
            let s = i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0;
            sum_sq += (s as f64) * (s as f64);
            let pos = s >= 0.0;
            if i > 0 && pos != prev_pos {
                zcr_count += 1;
            }
            prev_pos = pos;
        }
        let rms = (sum_sq / samples as f64).sqrt() as f32;
        let zcr = zcr_count as f32 / samples as f32;

        // Speech has meaningful energy above noise floor and avoids pure high-freq hiss.
        let threshold = (self.noise_floor * 2.6).clamp(0.014, 0.12);
        let is_voice = rms >= threshold && zcr < 0.42;

        if !self.speaking {
            // Track ambient noise floor slowly while idle.
            self.noise_floor = (self.noise_floor * 0.94 + rms * 0.06).clamp(0.003, 0.05);
            if is_voice {
                self.speaking = true;
                self.speech_ms = chunk_ms;
                self.silence_ms = 0;
                return VadTransition::SpeechStart;
            }
            return VadTransition::None;
        }

        if is_voice {
            self.speech_ms = self.speech_ms.saturating_add(chunk_ms);
            self.silence_ms = 0;
            VadTransition::None
        } else {
            self.silence_ms = self.silence_ms.saturating_add(chunk_ms);
            let endpoint_ms = if self.speech_ms <= 1600 {
                self.short_silence_ms
            } else {
                self.long_silence_ms
            };
            if self.silence_ms >= endpoint_ms {
                let had_speech = self.speech_ms >= self.min_speech_ms;
                self.reset();
                if had_speech {
                    VadTransition::UtteranceReady
                } else {
                    VadTransition::None
                }
            } else {
                VadTransition::None
            }
        }
    }
}

/// Detect whether a partial or final transcript looks like a direct GUI / deictic command
/// so we can speculatively prewarm Ghosthand while the user is still speaking.
pub(crate) fn looks_like_gui_or_deictic(text: &str) -> bool {
    let low = text.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    const PREFIXES: &[&str] = &[
        "click",
        "double click",
        "right click",
        "press",
        "tap",
        "hit",
        "open",
        "launch",
        "close",
        "quit",
        "scroll",
        "type",
        "focus",
        "switch to",
        "drag",
        "drop",
        "select",
        "ghost ",
        "gui ",
        "desktop ",
        "hotkey",
        "stop",
        "cancel",
        "undo",
    ];
    if PREFIXES.iter().any(|p| low.starts_with(p)) {
        return true;
    }
    low.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| matches!(w, "this" | "that" | "here" | "there"))
}

/// Wrap raw 16kHz mono PCM16 bytes in a 44-byte WAV header for backends without `/stt/pcm`.
pub(crate) fn pcm16_to_wav(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let byte_rate = sample_rate * 2;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

async fn transcribe_pcm16(pcm: &[u8], language: Option<&str>, partial: bool) -> Option<String> {
    if pcm.len() < (PCM_SAMPLE_RATE as usize * BYTES_PER_SAMPLE) / 10 {
        return None;
    }
    let targets = resolve_voice_targets(
        "MODESTY_STT_URL",
        "MODESTY_STT_FALLBACK_URL",
        "http://127.0.0.1:8120/stt",
        "/stt",
    );
    let client = voice_http();
    for (_label, stt_url) in targets {
        // Fast path: raw PCM directly to `/stt/pcm` (zero tempfile, zero ffmpeg decode)
        let pcm_url = if let Some(base) = stt_url.strip_suffix("/stt") {
            format!("{base}/stt/pcm")
        } else {
            format!("{}/pcm", stt_url.trim_end_matches('/'))
        };
        let mut req = client
            .post(&pcm_url)
            .timeout(Duration::from_secs(if partial { 3 } else { 12 }))
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .query(&[
                ("sample_rate", "16000"),
                ("vad_filter", "false"),
                ("partial", if partial { "true" } else { "false" }),
            ])
            .body(pcm.to_vec());
        if let Some(lang) = language {
            req = req.query(&[("language", lang)]);
        }
        if let Ok(resp) = req.send().await {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    let txt = v
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    return Some(txt);
                }
            }
        }
        // Fallback: multipart WAV to `/stt` (skip fallback for partials to stay snappy)
        if partial {
            continue;
        }
        let wav = pcm16_to_wav(pcm, PCM_SAMPLE_RATE);
        let boundary = format!("----ModestyWs{}", &uuid::Uuid::new_v4().to_string()[..10]);
        let body = build_multipart_audio(&boundary, "stream.wav", "audio/wav", &wav);
        let mut fb = client
            .post(&stt_url)
            .timeout(Duration::from_secs(12))
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body);
        if let Some(lang) = language {
            fb = fb.query(&[("language", lang)]);
        }
        if let Ok(resp) = fb.send().await {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    let txt = v
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    return Some(txt);
                }
            }
        }
    }
    None
}

async fn ghosthand_post(path: &str, payload: Value) -> Option<Value> {
    let url = format!("{}{}", ghosthand_base_url(), path);
    let resp = ghosthand_http()
        .post(&url)
        .json(&payload)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok()
}

async fn ghosthand_get(path: &str) -> Option<Value> {
    let url = format!("{}{}", ghosthand_base_url(), path);
    let resp = ghosthand_http().get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok()
}

/// `GET /api/voice/stream` — universal WebSocket for streaming mic PCM16 + live camera gaze/hand pointer.
pub(crate) async fn api_voice_stream_ws(ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(handle_voice_ws)
}

/// Strip a leading wake word (default `"ghosthand"`, tolerant of `"ghost hand"`,
/// `"ghost-hand"`, `"hey ghosthand"`, `"ok ghost hand"`, etc.).
/// Returns `Some(remaining_command)` when the wake word matched.
pub(crate) fn strip_wake_word(text: &str, wake_word: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    let mut rest_offset: usize = 0;
    // Strip optional leading filler ("hey ", "ok ", "okay ")
    for lead in ["hey ", "okay ", "ok ", "yo "] {
        if low.starts_with(lead) {
            rest_offset = lead.len();
            break;
        }
    }
    let after_lead =
        &low[rest_offset..].trim_start_matches(|c: char| c.is_whitespace() || c == ',');
    let lead_delta = low.len() - after_lead.len();

    let w = wake_word.trim().to_ascii_lowercase();
    let mut variants: Vec<String> = Vec::with_capacity(5);
    if !w.is_empty() {
        variants.push(w.clone());
    }
    if w.is_empty() || w == "ghosthand" || w == "ghost hand" {
        for v in ["ghosthand", "ghost hand", "ghost-hand", "ghost hands"] {
            if !variants.iter().any(|x| x == v) {
                variants.push(v.to_string());
            }
        }
    }

    for v in &variants {
        if after_lead.starts_with(v.as_str()) {
            let after_v = &after_lead[v.len()..];
            // Must end at a word boundary (end-of-string, whitespace, or punctuation)
            let boundary_ok = after_v
                .chars()
                .next()
                .map(|c| !c.is_alphanumeric())
                .unwrap_or(true);
            if boundary_ok {
                let start_idx = lead_delta + v.len();
                let cmd = trimmed[start_idx..]
                    .trim_start_matches(|c: char| {
                        c.is_whitespace() || matches!(c, ',' | ':' | '.' | '-' | '!')
                    })
                    .trim();
                return Some(cmd.to_string());
            }
        }
    }
    None
}

/// Execute ultra-fast native Wayland `/dev/uinput` gaze actions via `ghosthand_sight.py`
/// so `"Ghosthand click that"`, `"Ghosthand right click"`, `"Ghosthand scroll down"`, etc.
/// work reliably on EVERY GNOME Wayland window (not just X11/XWayland!).
async fn try_wayland_uinput_command(cmd: &str) -> Option<Value> {
    let low = cmd
        .trim()
        .to_ascii_lowercase()
        .trim_end_matches(['.', '!', '?'])
        .trim()
        .to_string();
    if matches!(
        low.as_str(),
        "click"
            | "click that"
            | "click here"
            | "click this"
            | "click there"
            | "tap that"
            | "tap here"
    ) {
        return sight_post("/uinput/click", json!({"button": "left", "count": 1})).await;
    }
    if matches!(
        low.as_str(),
        "double click" | "double click that" | "double click here" | "double click this"
    ) {
        return sight_post("/uinput/click", json!({"button": "left", "count": 2})).await;
    }
    if matches!(
        low.as_str(),
        "right click" | "right click that" | "right click here" | "right click this"
    ) {
        return sight_post("/uinput/click", json!({"button": "right", "count": 1})).await;
    }
    if low.starts_with("scroll down") {
        let ticks = if low.contains("lot") || low.contains("page") {
            -10
        } else {
            -5
        };
        return sight_post("/uinput/scroll", json!({"ticks": ticks})).await;
    }
    if low.starts_with("scroll up") {
        let ticks = if low.contains("lot") || low.contains("page") {
            10
        } else {
            5
        };
        return sight_post("/uinput/scroll", json!({"ticks": ticks})).await;
    }
    if matches!(low.as_str(), "press enter" | "hit enter" | "enter") {
        return sight_post("/uinput/key", json!({"key": "enter"})).await;
    }
    if matches!(low.as_str(), "press escape" | "escape" | "cancel") {
        return sight_post("/uinput/key", json!({"key": "escape"})).await;
    }
    if matches!(low.as_str(), "recenter" | "recenter eyes" | "recenter gaze") {
        return sight_post("/calibrate/recenter", json!({"nx": 0.5, "ny": 0.5})).await;
    }
    None
}

async fn handle_voice_ws(mut socket: WebSocket) {
    let mut vad = AdaptiveVad::new(280);
    let mut pcm_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut workspace = "desktop".to_string();
    let mut direct_ghosthand = true;
    let mut dictate_at_gaze = false;
    let mut wake_word = "ghosthand".to_string();
    let mut language: Option<String> = Some("en".to_string());
    let mut last_partial_at = Instant::now();
    let mut last_partial_text = String::new();
    let mut prewarmed_this_utterance = false;

    let _ = socket
        .send(Message::Text(
            json!({
                "type": "ready",
                "sample_rate": PCM_SAMPLE_RATE,
                "format": "pcm16le",
                "workspace": workspace,
                "direct_ghosthand": direct_ghosthand,
                "dictate_at_gaze": dictate_at_gaze,
                "wake_word": wake_word,
            })
            .to_string()
            .into(),
        ))
        .await;

    while let Some(Ok(msg)) = socket.next().await {
        match msg {
            Message::Binary(bytes) => {
                if bytes.is_empty() {
                    continue;
                }
                let transition = vad.push_pcm16(&bytes);
                if transition == VadTransition::SpeechStart {
                    pcm_buf.clear();
                    last_partial_text.clear();
                    prewarmed_this_utterance = false;
                    last_partial_at = Instant::now();
                    // Speech-Start Gaze Latch: freeze target (nx, ny) & pulse floating reticle white!
                    tokio::spawn(async move {
                        let _ = sight_post(
                            "/voice_state",
                            json!({"state": "listening", "latch": true}),
                        )
                        .await;
                    });
                    let _ = socket
                        .send(Message::Text(
                            json!({"type": "vad", "speaking": true, "barge_in": true})
                                .to_string()
                                .into(),
                        ))
                        .await;
                }

                if (vad.is_speaking() || transition == VadTransition::UtteranceReady)
                    && pcm_buf.len() + bytes.len() <= MAX_UTTERANCE_BYTES
                {
                    pcm_buf.extend_from_slice(&bytes);
                }

                // Rolling speculative partial STT while user is still talking (~380 ms cadence)
                if vad.is_speaking()
                    && vad.speech_ms() >= 420
                    && last_partial_at.elapsed() >= Duration::from_millis(380)
                {
                    last_partial_at = Instant::now();
                    if let Some(partial_txt) =
                        transcribe_pcm16(&pcm_buf, language.as_deref(), true).await
                    {
                        if !partial_txt.is_empty() && partial_txt != last_partial_text {
                            last_partial_text = partial_txt.clone();
                            let _ = socket
                                .send(Message::Text(
                                    json!({"type": "partial", "text": partial_txt})
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            // If user started speaking the wake word, turn reticle electric purple immediately!
                            if strip_wake_word(&partial_txt, &wake_word).is_some() {
                                tokio::spawn(async move {
                                    let _ = sight_post(
                                        "/voice_state",
                                        json!({"state": "wake", "latch": false}),
                                    )
                                    .await;
                                });
                            }
                            // Speculatively prewarm Ghosthand while user is still speaking!
                            if direct_ghosthand
                                && !prewarmed_this_utterance
                                && looks_like_gui_or_deictic(&partial_txt)
                            {
                                prewarmed_this_utterance = true;
                                let ws_clone = workspace.clone();
                                tokio::spawn(async move {
                                    let _ =
                                        ghosthand_post("/prewarm", json!({"workspace": ws_clone}))
                                            .await;
                                });
                            }
                        }
                    }
                }

                if transition == VadTransition::UtteranceReady && !pcm_buf.is_empty() {
                    let utterance = std::mem::take(&mut pcm_buf);
                    let _ = socket
                        .send(Message::Text(
                            json!({"type": "vad", "speaking": false}).to_string().into(),
                        ))
                        .await;
                    finalize_and_dispatch(
                        &mut socket,
                        &utterance,
                        language.as_deref(),
                        &workspace,
                        direct_ghosthand,
                        dictate_at_gaze,
                        &wake_word,
                    )
                    .await;
                    tokio::spawn(async move {
                        let _ =
                            sight_post("/voice_state", json!({"state": "idle", "latch": false}))
                                .await;
                    });
                }
            }
            Message::Text(txt) => {
                let Ok(v) = serde_json::from_str::<Value>(txt.as_str()) else {
                    continue;
                };
                match v.get("type").and_then(Value::as_str).unwrap_or("") {
                    "config" => {
                        if let Some(ws) = v.get("workspace").and_then(Value::as_str) {
                            if matches!(ws, "ghost" | "desktop") {
                                workspace = ws.to_string();
                            }
                        }
                        if let Some(dg) = v.get("direct_ghosthand").and_then(Value::as_bool) {
                            direct_ghosthand = dg;
                        }
                        if let Some(dag) = v.get("dictate_at_gaze").and_then(Value::as_bool) {
                            dictate_at_gaze = dag;
                        }
                        if let Some(ww) = v.get("wake_word").and_then(Value::as_str) {
                            let w = ww.trim().to_ascii_lowercase();
                            if !w.is_empty() {
                                wake_word = w;
                            }
                        }
                        if let Some(lang) = v.get("language").and_then(Value::as_str) {
                            let l = lang.trim();
                            language = if l.is_empty() {
                                None
                            } else {
                                Some(l.to_string())
                            };
                        }
                        if let Some(ms) = v.get("silence_ms").and_then(Value::as_u64) {
                            vad = AdaptiveVad::new(ms);
                        }
                        let _ = socket
                            .send(Message::Text(
                                json!({
                                    "type": "config_ack",
                                    "workspace": workspace,
                                    "direct_ghosthand": direct_ghosthand,
                                    "dictate_at_gaze": dictate_at_gaze,
                                    "wake_word": wake_word,
                                })
                                .to_string()
                                .into(),
                            ))
                            .await;
                    }
                    "pointer" => {
                        let mut body = v.clone();
                        if body.get("workspace").is_none() {
                            body["workspace"] = json!(workspace);
                        }
                        if let Some(resp) = ghosthand_post("/pointer/update", body).await {
                            let snapped = resp.pointer("/pointer/snapped").cloned();
                            let triggered = resp.get("triggered").cloned();
                            if snapped.is_some() || triggered.is_some() {
                                let _ = socket
                                    .send(Message::Text(
                                        json!({
                                            "type": "pointer_ack",
                                            "snapped": snapped,
                                            "triggered": triggered,
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                            }
                        }
                    }
                    "flush" => {
                        vad.reset();
                        if !pcm_buf.is_empty() {
                            let utterance = std::mem::take(&mut pcm_buf);
                            finalize_and_dispatch(
                                &mut socket,
                                &utterance,
                                language.as_deref(),
                                &workspace,
                                direct_ghosthand,
                                dictate_at_gaze,
                                &wake_word,
                            )
                            .await;
                        }
                    }
                    "barge_in" => {
                        vad.reset();
                        pcm_buf.clear();
                        let _ = ghosthand_post("/cancel", json!({})).await;
                        let _ = socket
                            .send(Message::Text(
                                json!({"type": "cancelled", "earcon": "stop"})
                                    .to_string()
                                    .into(),
                            ))
                            .await;
                    }
                    "ping" => {
                        let _ = socket
                            .send(Message::Text(json!({"type": "pong"}).to_string().into()))
                            .await;
                    }
                    _ => {}
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
}

async fn finalize_and_dispatch(
    socket: &mut WebSocket,
    pcm: &[u8],
    language: Option<&str>,
    workspace: &str,
    direct_ghosthand: bool,
    dictate_at_gaze: bool,
    wake_word: &str,
) {
    let t0 = Instant::now();
    let Some(text) = transcribe_pcm16(pcm, language, false).await else {
        return;
    };
    if text.is_empty() {
        return;
    }
    let stt_ms = t0.elapsed().as_millis() as u64;

    // Look-to-Dictate + Wake-Word Gate:
    // - No wake word ("ghosthand") -> focus looked-at terminal/text box and type natively via /dev/uinput!
    // - With wake word ("Ghosthand <command>") -> execute via Ghosthand or route command to Modesty!
    let mut effective_text = text.clone();
    let mut woke_by_word = false;
    if dictate_at_gaze {
        if let Some(cmd) = strip_wake_word(&text, wake_word) {
            if cmd.is_empty() {
                let _ = socket
                    .send(Message::Text(
                        json!({"type": "wake", "wake_word": wake_word, "earcon": "confirm", "stt_ms": stt_ms})
                            .to_string()
                            .into(),
                    ))
                    .await;
                return;
            }
            effective_text = cmd;
            woke_by_word = true;
        } else {
            // Dictate directly into whichever window/terminal text block the user is looking at!
            if let Some(res) = sight_post(
                "/uinput/dictate",
                json!({"text": text, "click_to_focus": true, "auto_enter": false}),
            )
            .await
            {
                let _ = socket
                    .send(Message::Text(
                        json!({
                            "type": "dictated",
                            "text": text,
                            "result": res,
                            "earcon": "tick",
                            "stt_ms": stt_ms,
                            "total_ms": t0.elapsed().as_millis() as u64,
                        })
                        .to_string()
                        .into(),
                    ))
                    .await;
                return;
            }
        }
    }

    // Fast native Wayland /dev/uinput commands when woken by "Ghosthand ..." on desktop workspace
    if woke_by_word && workspace == "desktop" {
        if let Some(u_res) = try_wayland_uinput_command(&effective_text).await {
            if u_res.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                let _ = socket
                    .send(Message::Text(
                        json!({
                            "type": "ghosthand_acted",
                            "text": effective_text,
                            "executed": true,
                            "needs_confirmation": false,
                            "earcon": "confirm",
                            "stt_ms": stt_ms,
                            "total_ms": t0.elapsed().as_millis() as u64,
                            "result": u_res,
                        })
                        .to_string()
                        .into(),
                    ))
                    .await;
                return;
            }
        }
    }

    if direct_ghosthand {
        let route = ghosthand_post(
            "/route_intent",
            json!({"utterance": effective_text, "workspace": workspace}),
        )
        .await;
        let intent = route
            .as_ref()
            .and_then(|v| v.get("intent"))
            .and_then(Value::as_str)
            .unwrap_or(if looks_like_gui_or_deictic(&effective_text) {
                "gui_action"
            } else {
                "qa"
            });

        if intent == "cancel" {
            let _ = ghosthand_post("/cancel", json!({})).await;
            let _ = socket
                .send(Message::Text(
                    json!({
                        "type": "cancelled",
                        "text": effective_text,
                        "earcon": "stop",
                        "stt_ms": stt_ms,
                    })
                    .to_string()
                    .into(),
                ))
                .await;
            return;
        }

        if intent == "gui_action" {
            if let Some(acted) = ghosthand_post(
                "/act_intent",
                json!({"goal": effective_text, "workspace": workspace, "verify": true}),
            )
            .await
            {
                let executed = acted
                    .get("executed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let needs_confirm = acted
                    .get("needs_confirmation")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if executed || needs_confirm {
                    let earcon = acted
                        .get("earcon")
                        .and_then(Value::as_str)
                        .unwrap_or(if executed { "confirm" } else { "ask" });
                    let _ = socket
                        .send(Message::Text(
                            json!({
                                "type": "ghosthand_acted",
                                "text": effective_text,
                                "executed": executed,
                                "needs_confirmation": needs_confirm,
                                "earcon": earcon,
                                "stt_ms": stt_ms,
                                "total_ms": t0.elapsed().as_millis() as u64,
                                "result": acted,
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                    return;
                }
            }
        }
    }

    let _ = socket
        .send(Message::Text(
            json!({
                "type": "final",
                "text": effective_text,
                "wake_word": if woke_by_word { Some(wake_word) } else { None },
                "stt_ms": stt_ms,
            })
            .to_string()
            .into(),
        ))
        .await;
}

// ---------------------------------------------------------------------------
// Streaming TTS Passthrough (`POST /api/voice/tts/stream`)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct StreamTtsReq {
    text: String,
    #[serde(default)]
    voice: Option<String>,
    #[serde(default)]
    speed: Option<f32>,
}

pub(crate) async fn api_voice_tts_stream(
    Json(req): Json<StreamTtsReq>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let spoken = strip_markdown_for_tts(&req.text);
    if spoken.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "empty text".to_string()));
    }
    let voice = req
        .voice
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("af_heart")
        .to_ascii_lowercase();
    let speed = req.speed.unwrap_or(1.0).clamp(0.7, 1.4);

    let mut targets = resolve_voice_targets(
        "MODESTY_TTS_URL",
        "MODESTY_TTS_FALLBACK_URL",
        "http://127.0.0.1:8120/tts",
        "/tts",
    );
    if is_kokoro_voice(&voice) && targets.len() > 1 {
        targets.sort_by_key(|(label, _)| if *label == "fallback-voice" { 0 } else { 1 });
    }
    let client = voice_http();
    let payload = json!({
        "text": spoken,
        "input": spoken,
        "voice": voice,
        "speed": speed,
        "apply_eq": false,
    });

    for (_label, base_url) in targets {
        // Try low-latency streaming PCM16 endpoint first (`/tts/stream`)
        let stream_url = if let Some(b) = base_url.strip_suffix("/tts") {
            format!("{b}/tts/stream")
        } else {
            format!("{}/stream", base_url.trim_end_matches('/'))
        };
        if let Ok(resp) = client
            .post(&stream_url)
            .timeout(Duration::from_secs(60))
            .json(&payload)
            .send()
            .await
        {
            if resp.status().is_success() {
                let ctype = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("audio/pcm")
                    .to_string();
                let sr = resp
                    .headers()
                    .get("x-sample-rate")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("24000")
                    .to_string();
                let byte_stream = resp.bytes_stream();
                return axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header(axum::http::header::CONTENT_TYPE, ctype)
                    .header("X-Sample-Rate", sr)
                    .header(axum::http::header::CACHE_CONTROL, "no-store")
                    .body(Body::from_stream(byte_stream))
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
            }
        }
        // Fallback: stream regular `/tts` WAV bytes as they arrive
        if let Ok(resp) = client
            .post(&base_url)
            .timeout(Duration::from_secs(90))
            .json(&payload)
            .send()
            .await
        {
            if resp.status().is_success() {
                let byte_stream = resp.bytes_stream();
                return axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header(axum::http::header::CONTENT_TYPE, "audio/wav")
                    .header(axum::http::header::CACHE_CONTROL, "no-store")
                    .body(Body::from_stream(byte_stream))
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
            }
        }
    }

    Err((
        StatusCode::SERVICE_UNAVAILABLE,
        "local streaming TTS unavailable".to_string(),
    ))
}

// ---------------------------------------------------------------------------
// Universal Ghosthand Multimodal Pointer / Intent Proxy (PC, Web, Mobile)
// ---------------------------------------------------------------------------

pub(crate) async fn api_ghosthand_pointer_get() -> Json<Value> {
    if let Some(v) = ghosthand_get("/sight/pointer").await {
        return Json(v);
    }
    // Fallback to live Sight daemon (:8769) directly if Ghosthand (:8767) isn't running
    if let Ok(resp) = ghosthand_http()
        .get(format!("{}/pointer", sight_base_url()))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(mut v) = resp.json::<Value>().await {
                if let Some(p) = v.get_mut("pointer").and_then(Value::as_object_mut) {
                    let conf = p.get("confidence").and_then(Value::as_f64).unwrap_or(0.0);
                    p.insert("fresh".to_string(), json!(conf >= 0.15));
                }
                return Json(v);
            }
        }
    }
    if let Some(cached) = fallback_pointer_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return Json(json!({"ok": true, "pointer": cached}));
    }
    Json(json!({"ok": false, "error": "ghosthand and sight unreachable"}))
}

pub(crate) async fn api_ghosthand_pointer_post(Json(body): Json<Value>) -> Json<Value> {
    let mut cached = body.clone();
    if let Some(obj) = cached.as_object_mut() {
        obj.insert("fresh".to_string(), json!(true));
    }
    *fallback_pointer_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(cached.clone());
    match ghosthand_post("/pointer/update", body).await {
        Some(v) => Json(v),
        None => Json(json!({"ok": true, "pointer": cached, "fallback": "gateway_cache"})),
    }
}

pub(crate) async fn api_ghosthand_intent_post(Json(body): Json<Value>) -> Json<Value> {
    match ghosthand_post("/act_intent", body).await {
        Some(v) => Json(v),
        None => Json(json!({"ok": false, "error": "ghosthand unreachable"})),
    }
}

pub(crate) async fn api_ghosthand_prewarm_post(Json(body): Json<Value>) -> Json<Value> {
    match ghosthand_post("/prewarm", body).await {
        Some(v) => Json(v),
        None => Json(json!({"ok": false, "error": "ghosthand unreachable"})),
    }
}

async fn sight_get(path: &str) -> Option<Value> {
    let url = format!("{}{}", sight_base_url(), path);
    let resp = ghosthand_http().get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok()
}

async fn sight_post(path: &str, payload: Value) -> Option<Value> {
    let url = format!("{}{}", sight_base_url(), path);
    let resp = ghosthand_http()
        .post(&url)
        .json(&payload)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok()
}

fn find_sight_script() -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(p) = std::env::var("MODESTY_SIGHT_SCRIPT") {
        candidates.push(std::path::PathBuf::from(p));
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("scripts/ghosthand_sight.py"));
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join("modesty/scripts/ghosthand_sight.py"));
        candidates.push(home.join(".modesty/scripts/ghosthand_sight.py"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub(crate) async fn api_sight_health() -> Json<Value> {
    match sight_get("/health").await {
        Some(v) => Json(v),
        None => Json(json!({"ok": false, "running": false})),
    }
}

pub(crate) async fn api_sight_start(body: Option<Json<Value>>) -> Json<Value> {
    if let Some(h) = sight_get("/health").await {
        return Json(h);
    }
    let Some(script) = find_sight_script() else {
        return Json(json!({"ok": false, "error": "ghosthand_sight.py not found"}));
    };
    let req = body.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let camera = req.get("camera").and_then(Value::as_i64).unwrap_or(0);
    let mode = req
        .get("mode")
        .and_then(Value::as_str)
        .filter(|m| matches!(*m, "eyes_pinch" | "hand_ray" | "fused"))
        .unwrap_or("eyes_pinch");
    let py = crate::resolve_python_binary();
    let mut cmd = std::process::Command::new(py);
    cmd.arg(&script)
        .arg("--camera")
        .arg(camera.to_string())
        .arg("--mode")
        .arg(mode)
        .arg("--ghosthand-url")
        .arg(ghosthand_base_url())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(child) => {
            let mut slot = sight_child_slot().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut prev) = slot.take() {
                let _ = prev.kill();
                let _ = prev.wait();
            }
            *slot = Some(child);
        }
        Err(err) => {
            return Json(
                json!({"ok": false, "error": format!("failed to spawn sight daemon: {err}")}),
            );
        }
    }
    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(120)).await;
        if let Some(h) = sight_get("/health").await {
            return Json(h);
        }
    }
    Json(json!({"ok": false, "error": "sight daemon timed out starting on :8769"}))
}

pub(crate) async fn api_sight_stop() -> Json<Value> {
    let mut slot = sight_child_slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut child) = slot.take() {
        let _ = child.kill();
        let _ = child.wait();
        return Json(json!({"ok": true, "stopped": true}));
    }
    Json(json!({"ok": true, "stopped": false}))
}

pub(crate) async fn api_sight_mode(Json(body): Json<Value>) -> Json<Value> {
    match sight_post("/mode", body).await {
        Some(v) => Json(v),
        None => Json(json!({"ok": false, "error": "sight daemon unreachable"})),
    }
}

pub(crate) async fn api_sight_cal_point(Json(body): Json<Value>) -> Json<Value> {
    match sight_post("/calibrate/point", body).await {
        Some(v) => Json(v),
        None => Json(json!({"ok": false, "error": "sight daemon unreachable"})),
    }
}

pub(crate) async fn api_sight_cal_solve() -> Json<Value> {
    match sight_post("/calibrate/solve", json!({})).await {
        Some(v) => Json(v),
        None => Json(json!({"ok": false, "error": "sight daemon unreachable"})),
    }
}

pub(crate) async fn api_sight_cal_reset() -> Json<Value> {
    match sight_post("/calibrate/reset", json!({})).await {
        Some(v) => Json(v),
        None => Json(json!({"ok": false, "error": "sight daemon unreachable"})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth_pcm_chunk(amplitude: i16, duration_ms: usize) -> Vec<u8> {
        let samples = (PCM_SAMPLE_RATE as usize * duration_ms) / 1000;
        let mut out = Vec::with_capacity(samples * 2);
        for i in 0..samples {
            // ~400 Hz tone so zero-crossing rate stays well inside human speech band
            let angle = 2.0 * std::f32::consts::PI * 400.0 * (i as f32) / (PCM_SAMPLE_RATE as f32);
            let v = (angle.sin() * amplitude as f32) as i16;
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    #[test]
    fn adaptive_vad_detects_speech_and_endpoints_fast() {
        let mut vad = AdaptiveVad::new(280);
        let quiet = vec![0u8; (PCM_SAMPLE_RATE as usize * 2 * 20) / 1000];
        let loud = synth_pcm_chunk(6000, 20);

        for _ in 0..5 {
            assert_eq!(vad.push_pcm16(&quiet), VadTransition::None);
        }
        assert_eq!(vad.push_pcm16(&loud), VadTransition::SpeechStart);
        for _ in 0..12 {
            assert_eq!(vad.push_pcm16(&loud), VadTransition::None);
        }
        let mut ended = false;
        for _ in 0..16 {
            if vad.push_pcm16(&quiet) == VadTransition::UtteranceReady {
                ended = true;
                break;
            }
        }
        assert!(ended, "VAD should endpoint within ~300 ms of silence");
    }

    #[test]
    fn deictic_and_gui_detector_catches_pointing_phrases() {
        assert!(looks_like_gui_or_deictic("click that"));
        assert!(looks_like_gui_or_deictic("put my email here"));
        assert!(looks_like_gui_or_deictic("scroll down"));
        assert!(looks_like_gui_or_deictic("stop"));
        assert!(!looks_like_gui_or_deictic("what is the weather in Atlanta"));
    }

    #[test]
    fn wake_word_stripping_handles_ghosthand_variants() {
        assert_eq!(
            strip_wake_word("Ghosthand, click that", "ghosthand").as_deref(),
            Some("click that")
        );
        assert_eq!(
            strip_wake_word("Hey ghost hand open firefox", "ghosthand").as_deref(),
            Some("open firefox")
        );
        assert_eq!(
            strip_wake_word("OK ghost-hand: explain this error", "ghosthand").as_deref(),
            Some("explain this error")
        );
        assert_eq!(
            strip_wake_word("git status and run tests", "ghosthand"),
            None
        );
    }

    #[test]
    fn pcm16_to_wav_builds_valid_riff_header() {
        let pcm = vec![0u8; 320];
        let wav = pcm16_to_wav(&pcm, 16_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + 320);
    }
}
