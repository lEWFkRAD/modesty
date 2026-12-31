//! Streaming chat completion dispatch, SSE accumulation, and completion finalization for [`BasaltClient`].

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::Result;
use futures_util::StreamExt;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

use crate::client::{
    bearer_auth_header, classify_in_stream_error, cloud_header_timeout_secs, BasaltClient,
    StreamTelemetry,
};
use crate::error::LlmError;
use crate::events::{StreamEvent, TirEventParser};
use crate::sse::{
    accumulate_tool_call_delta, ChatCompletionPayload, SseChunk, StreamOptionsPayload,
};
use crate::stream_helpers::{detect_stream_repetition_loop, extract_live_html_draft};
use crate::tool_adapt::{self, ModelProfile, ProviderKind};
use crate::types::{BasaltRequestOptions, ChatMessage, ThinkingLevel, ToolCall, TurnCompletion};

const MAX_SSE_LINE_BYTES: usize = 8 * 1024 * 1024;
const SSE_CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const LOCAL_HEADER_TIMEOUT_SECS: u64 = 240;

fn is_this_computer(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|host| {
        let host = host.trim_matches(['[', ']']);
        host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

async fn send_request_with_timeout(
    req: reqwest::RequestBuilder,
    provider: &str,
    timeout_secs: u64,
) -> Result<reqwest::Response> {
    match tokio::time::timeout(Duration::from_secs(timeout_secs), req.send()).await {
        Ok(Ok(res)) => Ok(res),
        Ok(Err(e)) if e.is_connect() && e.url().is_some_and(is_this_computer) => {
            tracing::warn!("local model does not answer: {e}");
            Err(LlmError::LocalModelNotRunning {
                provider: provider.to_string(),
            }
            .into())
        }
        Ok(Err(e)) => Err(LlmError::Transport {
            provider: provider.to_string(),
            message: e.to_string(),
        }
        .into()),
        Err(_) => Err(LlmError::Timeout {
            provider: provider.to_string(),
            secs: timeout_secs,
        }
        .into()),
    }
}

fn apply_local_request_headers(
    mut req: reqwest::RequestBuilder,
    opts: &BasaltRequestOptions,
    include_kiln_headers: bool,
) -> reqwest::RequestBuilder {
    if let Some(scope) = opts
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        req = req.header("X-Basalt-Scope", scope);
    }
    if let Some(sid) = opts
        .session_header
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        req = req.header("X-Basalt-Session", sid);
    }
    if include_kiln_headers {
        for (val, kiln_hdr, barbatos_hdr) in [
            (
                opts.kiln_overlay.as_deref(),
                "X-Kiln-Overlay",
                "X-Barbatos-Overlay",
            ),
            (
                opts.kiln_loop_mode.as_deref(),
                "X-Kiln-Loop-Mode",
                "X-Barbatos-Loop-Mode",
            ),
            (
                opts.kiln_priority.as_deref(),
                "X-Kiln-Priority",
                "X-Barbatos-Priority",
            ),
            (
                opts.kiln_tir_policy.as_deref(),
                "X-Kiln-Tir-Policy",
                "X-Barbatos-Tir-Policy",
            ),
        ] {
            if let Some(v) = val.map(str::trim).filter(|s| !s.is_empty()) {
                req = req.header(kiln_hdr, v).header(barbatos_hdr, v);
            }
        }
    }
    req
}

async fn check_stream_http_status(
    provider_label: &str,
    resp: reqwest::Response,
    tx: &UnboundedSender<StreamEvent>,
) -> Result<reqwest::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let err_body = resp.text().await.unwrap_or_default();
    let full_trimmed = err_body.trim();
    let snippet = full_trimmed.chars().take(280).collect::<String>();
    let err = if crate::error::is_context_overflow_text(full_trimmed) {
        LlmError::ContextOverflow {
            provider: provider_label.to_string(),
            status: status.as_u16(),
            body: snippet,
        }
    } else {
        LlmError::classify_http_status(provider_label, status.as_u16(), snippet)
    };
    // Do not emit premature StreamEvent::Error for transient retryable statuses
    // (408/429/500/502/503/504/520/522/524/529); turn_loop retries them automatically
    // and gateways emit StreamEvent::Error if the turn ultimately fails.
    if !err.is_retryable_transient() {
        let _ = tx.send(StreamEvent::Error {
            message: err.to_string(),
        });
    }
    Err(err.into())
}

struct SseStreamAccumulator<'a> {
    client: &'a BasaltClient,
    provider_label: &'a str,
    allow_text_tool_calls: bool,
    tx: &'a UnboundedSender<StreamEvent>,
    t_start: Instant,
    t_first_tok: Option<Instant>,
    parser: TirEventParser,
    reasoning: String,
    content: String,
    telemetry: StreamTelemetry,
    prompt_tokens: u64,
    completion_tokens: u64,
    cached_prompt_tokens: u64,
    reasoning_tokens: u64,
    native_hops: Option<u64>,
    native_depth: Option<u64>,
    kiln_loop_passes: u64,
    kiln_overlay_id: Option<u32>,
    kiln_loop_mode: Option<String>,
    finish_reason: Option<String>,
    tc_acc: BTreeMap<usize, ToolCall>,
    content_gate: tool_adapt::ContentGate,
    tc_last_progress: BTreeMap<usize, usize>,
    tc_last_preview: BTreeMap<usize, usize>,
    last_content_loop_check: usize,
    last_reasoning_loop_check: usize,
    inline_stream_err: Option<LlmError>,
}

impl<'a> SseStreamAccumulator<'a> {
    fn new(
        client: &'a BasaltClient,
        provider_label: &'a str,
        allow_text_tool_calls: bool,
        tx: &'a UnboundedSender<StreamEvent>,
        t_start: Instant,
    ) -> Self {
        Self {
            client,
            provider_label,
            allow_text_tool_calls,
            tx,
            t_start,
            t_first_tok: None,
            parser: TirEventParser::new(),
            reasoning: String::new(),
            content: String::new(),
            telemetry: StreamTelemetry::default(),
            prompt_tokens: 0,
            completion_tokens: 0,
            cached_prompt_tokens: 0,
            reasoning_tokens: 0,
            native_hops: None,
            native_depth: None,
            kiln_loop_passes: 0,
            kiln_overlay_id: None,
            kiln_loop_mode: None,
            finish_reason: None,
            tc_acc: BTreeMap::new(),
            content_gate: tool_adapt::ContentGate::new(),
            tc_last_progress: BTreeMap::new(),
            tc_last_preview: BTreeMap::new(),
            last_content_loop_check: 0,
            last_reasoning_loop_check: 0,
            inline_stream_err: None,
        }
    }

    /// Process one raw SSE line; returns `(stop_stream, saw_payload)`.
    fn process_line(&mut self, raw_line_bytes: &[u8]) -> (bool, bool) {
        let line_cow = String::from_utf8_lossy(raw_line_bytes);
        let line = line_cow.trim();
        let Some(rest) = line.strip_prefix("data:") else {
            return (false, false);
        };
        let data = rest.trim();
        if data.is_empty() {
            return (false, false);
        }
        if data == "[DONE]" {
            // Terminate the SSE loop immediately so proxies that keep the HTTP body open
            // after `[DONE]` cannot trigger a spurious StreamStalled timeout.
            return (true, true);
        }
        if let Ok(parsed) = serde_json::from_str::<SseChunk<'_>>(data) {
            if let Some(err_val) = parsed.error {
                self.record_inline_error(err_val);
                return (true, true);
            }
            if let Some(u) = parsed.usage {
                self.record_usage(u);
            }
            if let Some(choice) = parsed.choices.and_then(|mut c| {
                if c.is_empty() {
                    None
                } else {
                    Some(c.swap_remove(0))
                }
            }) {
                self.record_choice(choice);
            }
        }
        if self.check_repetition_loops() {
            return (true, true);
        }
        (false, true)
    }

    fn record_inline_error(&mut self, err_val: Value) {
        let status_code = err_val
            .get("code")
            .and_then(|v| v.as_u64())
            .and_then(|c| u16::try_from(c).ok())
            .unwrap_or(502);
        let raw_msg = err_val
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| err_val.to_string());
        let snippet: String = raw_msg.trim().chars().take(280).collect();
        let classified = if crate::error::is_context_overflow_text(&raw_msg) {
            LlmError::ContextOverflow {
                provider: self.provider_label.to_string(),
                status: status_code,
                body: snippet,
            }
        } else {
            LlmError::classify_http_status(self.provider_label, status_code, snippet)
        };
        self.inline_stream_err = Some(classified);
    }

    fn record_usage(&mut self, u: crate::sse::SseUsage) {
        if let Some(pt) = u.prompt_tokens {
            self.prompt_tokens = pt;
        }
        if let Some(ct) = u.completion_tokens {
            self.completion_tokens = ct;
        }
        if let Some(cached) = u
            .prompt_tokens_details
            .and_then(|d| d.cached_tokens)
            .or(u.cached_prompt_tokens)
            .or(u.cache_read_input_tokens)
        {
            self.cached_prompt_tokens = cached;
        }
        if let Some(rtok) = u
            .completion_tokens_details
            .and_then(|d| d.reasoning_tokens)
            .or(u.reasoning_tokens)
        {
            self.reasoning_tokens = rtok;
        } else if let Some(tt) = u.total_tokens {
            // MOD-50 section 7: when Gemini omits itemized reasoning_tokens,
            // fall back to total_tokens minus the itemized prompt/completion counts.
            let cur_pt = u.prompt_tokens.unwrap_or(self.prompt_tokens);
            let cur_ct = u.completion_tokens.unwrap_or(self.completion_tokens);
            if cur_pt > 0 && tt > cur_pt.saturating_add(cur_ct) {
                self.reasoning_tokens = tt.saturating_sub(cur_pt.saturating_add(cur_ct));
            }
        }
        // Cumulative values, not deltas. Keep native depth out of milestone work.
        self.native_hops = u.barbatos_tir_hops.or(self.native_hops);
        self.native_depth = u.barbatos_loop_passes.or(self.native_depth);
        if let Some(lp) = u.kiln_loop_passes {
            self.kiln_loop_passes = lp;
        }
        if let Some(ov) = u.kiln_overlay_id {
            self.kiln_overlay_id = Some(ov);
        }
        if let Some(lm) = u.kiln_loop_mode {
            self.kiln_loop_mode = Some(lm);
        }
    }

    fn record_choice(&mut self, choice: crate::sse::SseChoice<'_>) {
        if let Some(fr) = choice.finish_reason {
            if !fr.is_empty() {
                self.finish_reason = Some(fr.into_owned());
            }
        }
        let Some(d) = choice.delta else {
            return;
        };
        if let Some(r) = d
            .reasoning_content
            .filter(|s| !s.is_empty())
            .or_else(|| d.reasoning.filter(|s| !s.is_empty()))
        {
            if !r.is_empty() {
                if self.t_first_tok.is_none() {
                    self.t_first_tok = Some(Instant::now());
                }
                self.reasoning.push_str(&r);
                for ev in self.parser.feed_reasoning(&r) {
                    self.client
                        .dispatch_parsed(ev, self.tx, &mut self.telemetry);
                }
                let _ = self.tx.send(StreamEvent::ReasoningDelta {
                    text: r.into_owned(),
                });
            }
        }
        if let Some(c) = d.content {
            if !c.is_empty() {
                if self.t_first_tok.is_none() {
                    self.t_first_tok = Some(Instant::now());
                }
                self.content.push_str(&c);
                // Withhold Barbatos' in-stream error payload from the live content stream;
                // it is surfaced as a typed error below.
                let inline_error_payload = self.content.trim_start().starts_with("[barbatos")
                    && self.content.to_ascii_lowercase().contains("error:");
                if inline_error_payload {
                    // do not forward as assistant prose
                } else if self.allow_text_tool_calls {
                    let fwd = self.content_gate.next_forward(&self.content);
                    if !fwd.is_empty() {
                        let _ = self.tx.send(StreamEvent::ContentDelta {
                            text: fwd.to_string(),
                        });
                    }
                } else {
                    let _ = self.tx.send(StreamEvent::ContentDelta {
                        text: c.into_owned(),
                    });
                }
            }
        }
        if let Some(arr) = d.tool_calls {
            for (fallback_idx, item) in arr.into_iter().enumerate() {
                let (idx, name_just_arrived, args_len, entry_name, args_updated) =
                    accumulate_tool_call_delta(&mut self.tc_acc, fallback_idx, item);
                if name_just_arrived {
                    self.tc_last_progress.insert(idx, 0);
                    self.tc_last_preview.insert(idx, 0);
                    let _ = self.tx.send(StreamEvent::ToolCallProgress {
                        tool: entry_name.clone(),
                        bytes: 0,
                        preview_path: None,
                        preview_html: None,
                    });
                }
                if args_updated {
                    let last = *self.tc_last_progress.get(&idx).unwrap_or(&0);
                    if !entry_name.is_empty() && args_len.saturating_sub(last) >= 256 {
                        self.tc_last_progress.insert(idx, args_len);
                        let last_pv = *self.tc_last_preview.get(&idx).unwrap_or(&0);
                        let (preview_path, preview_html) = if last_pv == 0
                            || args_len.saturating_sub(last_pv) >= 512
                        {
                            let args_str = self
                                .tc_acc
                                .get(&idx)
                                .map(|tc| tc.arguments.as_str())
                                .unwrap_or("");
                            if let Some((pp, html)) = extract_live_html_draft(&entry_name, args_str)
                            {
                                self.tc_last_preview.insert(idx, args_len);
                                (pp, Some(html))
                            } else {
                                (None, None)
                            }
                        } else {
                            (None, None)
                        };
                        let _ = self.tx.send(StreamEvent::ToolCallProgress {
                            tool: entry_name,
                            bytes: args_len,
                            preview_path,
                            preview_html,
                        });
                    }
                }
            }
        }
    }

    fn check_repetition_loops(&mut self) -> bool {
        if self
            .content
            .len()
            .saturating_sub(self.last_content_loop_check)
            >= 128
        {
            self.last_content_loop_check = self.content.len();
            if let Some(trim_to) = detect_stream_repetition_loop(&self.content) {
                self.content.truncate(trim_to);
                self.finish_reason = Some("loop_guard".to_string());
                let _ = self.tx.send(StreamEvent::ReasoningDelta {
                    text: "\n[Harness: detected repetitive output loop — aborted stream early]\n"
                        .to_string(),
                });
                return true;
            }
        }
        if self
            .reasoning
            .len()
            .saturating_sub(self.last_reasoning_loop_check)
            >= 256
        {
            self.last_reasoning_loop_check = self.reasoning.len();
            if let Some(trim_to) = detect_stream_repetition_loop(&self.reasoning) {
                self.reasoning.truncate(trim_to);
                self.finish_reason = Some("loop_guard".to_string());
                let _ = self.tx.send(StreamEvent::ReasoningDelta {
                    text:
                        "\n[Harness: detected repetitive reasoning loop — aborted stream early]\n"
                            .to_string(),
                });
                return true;
            }
        }
        false
    }

    async fn consume_response(
        &mut self,
        resp: reqwest::Response,
        payload_idle_timeout: Duration,
    ) -> Result<()> {
        let mut stream = resp.bytes_stream();
        let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
        let mut stream_loop_aborted = false;
        let mut last_payload_at = Instant::now();
        loop {
            let remaining_payload = payload_idle_timeout
                .checked_sub(last_payload_at.elapsed())
                .unwrap_or(Duration::ZERO);
            if remaining_payload.is_zero() {
                return Err(LlmError::StreamStalled {
                    provider: self.provider_label.to_string(),
                    secs: payload_idle_timeout.as_secs(),
                }
                .into());
            }
            let step_timeout = SSE_CHUNK_IDLE_TIMEOUT.min(remaining_payload);
            let next_chunk = match tokio::time::timeout(step_timeout, stream.next()).await {
                Ok(Some(Ok(bytes))) => bytes,
                Ok(Some(Err(e))) => {
                    return Err(LlmError::Transport {
                        provider: self.provider_label.to_string(),
                        message: e.to_string(),
                    }
                    .into());
                }
                Ok(None) => break,
                Err(_) => {
                    return Err(LlmError::StreamStalled {
                        provider: self.provider_label.to_string(),
                        secs: payload_idle_timeout.as_secs(),
                    }
                    .into());
                }
            };
            if raw_buf.len().saturating_add(next_chunk.len()) > MAX_SSE_LINE_BYTES {
                return Err(anyhow::anyhow!(
                    "inference SSE line buffer exceeded {} byte cap",
                    MAX_SSE_LINE_BYTES
                ));
            }
            raw_buf.extend_from_slice(&next_chunk);
            let mut start = 0usize;
            while let Some(rel) = raw_buf[start..].iter().position(|&b| b == b'\n') {
                let (aborted, saw_payload) = self.process_line(&raw_buf[start..start + rel]);
                if saw_payload {
                    last_payload_at = Instant::now();
                }
                if aborted {
                    stream_loop_aborted = true;
                    break;
                }
                start += rel + 1;
            }
            if start > 0 {
                raw_buf.drain(..start);
            }
            if stream_loop_aborted {
                break;
            }
        }
        if !stream_loop_aborted && !raw_buf.is_empty() {
            let _ = self.process_line(&raw_buf);
            raw_buf.clear();
        }
        Ok(())
    }

    fn finalize(mut self) -> Result<TurnCompletion> {
        if let Some(err) = self.inline_stream_err {
            if !err.is_retryable_transient() {
                let _ = self.tx.send(StreamEvent::Error {
                    message: err.to_string(),
                });
            }
            return Err(err.into());
        }
        if let Some(err) = classify_in_stream_error(
            self.provider_label,
            self.finish_reason.as_deref(),
            &self.content,
        ) {
            if !err.is_retryable_transient() {
                let _ = self.tx.send(StreamEvent::Error {
                    message: err.to_string(),
                });
            }
            return Err(err.into());
        }

        for ev in self.parser.flush() {
            self.client
                .dispatch_parsed(ev, self.tx, &mut self.telemetry);
        }

        // Reconcile only after the final marker has been flushed. A count alone is
        // not evidence of tool execution and must never create a TirHopRecord.
        if self.allow_text_tool_calls
            && (self.native_hops.is_some() || self.native_depth.is_some())
            && std::env::var("MODESTY_TIR_USAGE_DIAGNOSTICS").as_deref() == Ok("1")
        {
            tracing::debug!(
                reported_hops = ?self.native_hops,
                parsed_hops = self.telemetry.tir_hops.len(),
                depth = ?self.native_depth,
                mismatch = ?self.native_hops.map(|count| count != self.telemetry.tir_hops.len() as u64),
                "native usage reconciliation"
            );
        }

        let tool_calls: Vec<ToolCall> = self
            .tc_acc
            .into_values()
            .filter(|tc| !tc.name.is_empty())
            .map(finalize_tool_call)
            .collect();

        // Text-call extraction runs on EVERY local turn so mixed turns (structured call +
        // Hermes text call) strip raw `<tool_call>` markup from stored prose and dedupe calls.
        let (content, tool_calls) = if self.allow_text_tool_calls {
            let (cleaned, merged) =
                tool_adapt::merge_extracted_text_tool_calls(&self.content, tool_calls);
            let merged: Vec<ToolCall> = merged.into_iter().map(finalize_tool_call).collect();
            (cleaned, merged)
        } else {
            (self.content, tool_calls)
        };

        // Stream-gate flush: release any withheld tail in `content` so the live view matches
        // the stored transcript.
        if self.allow_text_tool_calls && self.content_gate.has_pending(&content) {
            let withheld = self.content_gate.withheld(&content);
            if !withheld.is_empty() {
                let _ = self.tx.send(StreamEvent::ContentDelta {
                    text: withheld.to_string(),
                });
            }
        }

        // Measure decode throughput over actual generation duration (excluding prefill TTFT).
        let decode_elapsed_s = self
            .t_first_tok
            .map(|t0| t0.elapsed().as_secs_f64())
            .unwrap_or_else(|| self.t_start.elapsed().as_secs_f64())
            .max(0.001);
        let decode_tok_s = if self.completion_tokens > 0 {
            self.completion_tokens as f64 / decode_elapsed_s
        } else {
            0.0
        };
        let final_reasoning_tokens = if self.reasoning_tokens > 0 {
            self.reasoning_tokens
        } else if !self.reasoning.is_empty() {
            (self.reasoning.len() as u64).div_ceil(4)
        } else {
            0
        };

        Ok(TurnCompletion {
            content,
            reasoning: self.reasoning,
            tool_calls,
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            cached_prompt_tokens: self.cached_prompt_tokens,
            reasoning_tokens: final_reasoning_tokens,
            decode_tok_s,
            decode_elapsed_s,
            tir_hops: self.telemetry.tir_hops,
            kv_rollbacks: self.telemetry.kv_rollbacks,
            kv_tokens_reclaimed: self.telemetry.kv_tokens_reclaimed,
            kv_folds: self.telemetry.kv_folds,
            kv_tokens_saved: self.telemetry.kv_tokens_saved,
            kiln_loop_passes: self.kiln_loop_passes,
            barbatos_tir_hops: self.native_hops,
            barbatos_loop_passes: self.native_depth,
            kiln_overlay_id: self.kiln_overlay_id,
            kiln_loop_mode: self.kiln_loop_mode,
            finish_reason: self.finish_reason,
        })
    }
}

fn finalize_tool_call(mut tc: ToolCall) -> ToolCall {
    if tc.id.trim().is_empty() {
        tc.id = format!("call_{}", &Uuid::new_v4().simple().to_string()[..12]);
    }
    tc.arguments = tool_adapt::normalize_arguments_string(&tc.arguments);
    tc
}

struct StreamRequestParams<'a> {
    trimmed_model: &'a str,
    profile: &'a ModelProfile,
    thinking_level: ThinkingLevel,
    messages: &'a [ChatMessage],
    tools: &'a [Value],
    opts: &'a BasaltRequestOptions,
}

impl BasaltClient {
    async fn dispatch_stream_request(
        &self,
        params: &StreamRequestParams<'_>,
        tx: &UnboundedSender<StreamEvent>,
    ) -> Result<(&'static str, reqwest::Response)> {
        let StreamRequestParams {
            trimmed_model,
            profile,
            thinking_level,
            messages,
            tools,
            opts,
        } = *params;
        let keys = self
            .router_keys
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        match profile.provider {
            ProviderKind::OpenRouter => {
                let Some(api_key) = keys.openrouter.as_deref() else {
                    let err = LlmError::MissingCredentials {
                        provider: "openrouter".to_string(),
                        detail: "OpenRouter API key not configured. Add secret 'openrouter' under scope 'routers' in Vault (or set OPENROUTER_API_KEY).".to_string(),
                    };
                    let _ = tx.send(StreamEvent::Error {
                        message: err.to_string(),
                    });
                    return Err(err.into());
                };
                let body = crate::request::build_openai_body(
                    &self.config,
                    trimmed_model,
                    profile,
                    thinking_level,
                    messages,
                    tools,
                    opts,
                );
                let req = self
                    .external_http
                    .post("https://openrouter.ai/api/v1/chat/completions")
                    .header(reqwest::header::AUTHORIZATION, bearer_auth_header(api_key))
                    .header("HTTP-Referer", "https://github.com/lEWFkRAD/modesty")
                    .header("X-Title", "Modesty")
                    .json(&body);
                let r = send_request_with_timeout(req, "openrouter", cloud_header_timeout_secs())
                    .await?;
                Ok(("openrouter", r))
            }
            ProviderKind::Nous => {
                let Some((nous_base, nous_token)) = keys.nous_endpoint_and_token() else {
                    let err = LlmError::MissingCredentials {
                        provider: "nous".to_string(),
                        detail: "Nous Portal / API not configured. Start hermes-nous-proxy (NOUS_PROXY_URL) or add secret 'nous' under scope 'routers' in Vault.".to_string(),
                    };
                    let _ = tx.send(StreamEvent::Error {
                        message: err.to_string(),
                    });
                    return Err(err.into());
                };
                let body = crate::request::build_openai_body(
                    &self.config,
                    trimmed_model,
                    profile,
                    thinking_level,
                    messages,
                    tools,
                    opts,
                );
                let req = self
                    .external_http
                    .post(format!("{nous_base}/chat/completions"))
                    .header(
                        reqwest::header::AUTHORIZATION,
                        bearer_auth_header(&nous_token),
                    )
                    .json(&body);
                let r =
                    send_request_with_timeout(req, "nous portal/api", cloud_header_timeout_secs())
                        .await?;
                Ok(("nous", r))
            }
            ProviderKind::Gemini => {
                let Some(api_key) = keys.gemini.as_deref() else {
                    let err = LlmError::MissingCredentials {
                        provider: "gemini".to_string(),
                        detail: "Google Gemini API key not configured. Add secret 'gemini' under scope 'routers' in Vault (or set GEMINI_API_KEY).".to_string(),
                    };
                    let _ = tx.send(StreamEvent::Error {
                        message: err.to_string(),
                    });
                    return Err(err.into());
                };
                let body = crate::request::build_openai_body(
                    &self.config,
                    trimmed_model,
                    profile,
                    thinking_level,
                    messages,
                    tools,
                    opts,
                );
                let req = self
                    .external_http
                    .post(
                        "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
                    )
                    .header(
                        reqwest::header::AUTHORIZATION,
                        // MOD-50 section 5: Bearer header only (never ?key= in the URL),
                        // marked sensitive so it never appears in debug traces.
                        bearer_auth_header(api_key),
                    )
                    .json(&body);
                let r =
                    send_request_with_timeout(req, "gemini", cloud_header_timeout_secs()).await?;
                Ok(("gemini", r))
            }
            ProviderKind::LocalOpenAi => {
                let body = crate::request::build_openai_body(
                    &self.config,
                    trimmed_model,
                    profile,
                    thinking_level,
                    messages,
                    tools,
                    opts,
                );
                let req = apply_local_request_headers(
                    self.apply_local_auth_no_tir(self.http.post(self.chat_url()))
                        .json(&body),
                    opts,
                    false,
                );
                let r = send_request_with_timeout(req, "local openai", LOCAL_HEADER_TIMEOUT_SECS)
                    .await?;
                Ok(("local-openai", r))
            }
            ProviderKind::BasaltTir => {
                let eff_max_tokens = opts
                    .max_tokens_override
                    .or_else(|| (self.config.max_tokens > 0).then_some(self.config.max_tokens));
                let use_tuned_sampling = profile.uses_local_tool_sampling();
                let (eff_temp, eff_pp) = if use_tuned_sampling {
                    let (t, pp) = crate::request::qwen_sampling_defaults(
                        !tools.is_empty(),
                        opts.temperature,
                        opts.presence_penalty,
                    );
                    (Some(t), (pp != 0.0).then_some(pp))
                } else {
                    (opts.temperature, opts.presence_penalty)
                };
                let eff_budget_cap = opts
                    .reasoning_budget_tokens_override
                    .unwrap_or(self.config.reasoning_budget_tokens);
                // MOD-50 Correction 6 + MOD-76: strip Gemini `extra_content`/`thought_signature`
                // and harness-only `tir_hops` metadata before replaying to Barbatos.
                let wire_messages: Cow<'_, [ChatMessage]> =
                    tool_adapt::strip_extra_content_for_replay(messages);
                let payload = ChatCompletionPayload {
                    model: trimmed_model,
                    messages: wire_messages.as_ref(),
                    tools,
                    stream: true,
                    stream_options: StreamOptionsPayload {
                        include_usage: true,
                    },
                    max_tokens: eff_max_tokens,
                    temperature: eff_temp,
                    top_p: use_tuned_sampling.then_some(0.95),
                    top_k: use_tuned_sampling.then_some(20),
                    min_p: use_tuned_sampling.then_some(0.0),
                    presence_penalty: eff_pp,
                    reasoning_effort: Some(thinking_level.reasoning_effort()),
                    reasoning_budget: thinking_level.reasoning_budget_flag(),
                    reasoning_budget_tokens: opts
                        .reasoning_budget_tokens_override
                        .filter(|&v| v > 0 && thinking_level != ThinkingLevel::Off)
                        .or_else(|| thinking_level.budget_tokens(eff_budget_cap)),
                    enable_thinking: opts.skip_thinking.then_some(false),
                };
                let base_req = if opts.disable_tir {
                    self.apply_local_auth_no_tir(self.http.post(self.chat_url()))
                } else {
                    self.apply_local_auth(self.http.post(self.chat_url()))
                };
                let req = apply_local_request_headers(base_req.json(&payload), opts, true);
                let r = send_request_with_timeout(req, "basalt/kiln", LOCAL_HEADER_TIMEOUT_SECS)
                    .await?;
                Ok(("basalt", r))
            }
        }
    }

    pub async fn stream_chat_with_options(
        &self,
        model: &str,
        thinking_level: ThinkingLevel,
        messages: &[ChatMessage],
        tools: &[Value],
        opts: &BasaltRequestOptions,
        tx: UnboundedSender<StreamEvent>,
    ) -> Result<TurnCompletion> {
        if let Some(transport) = self.active_transport_override() {
            return transport
                .stream_chat_with_options(model, thinking_level, messages, tools, opts, tx)
                .await;
        }
        let t_start = Instant::now();
        let trimmed_model = model.trim();
        let profile =
            tool_adapt::ModelProfile::from_model_and_tir_mode(trimmed_model, &self.config.tir_mode);

        let req_params = StreamRequestParams {
            trimmed_model,
            profile: &profile,
            thinking_level,
            messages,
            tools,
            opts,
        };
        let (provider_label, resp) = self.dispatch_stream_request(&req_params, &tx).await?;
        let resp = check_stream_http_status(provider_label, resp, &tx).await?;

        let allow_text_tool_calls = matches!(
            profile.provider,
            ProviderKind::BasaltTir | ProviderKind::LocalOpenAi
        );
        // Cloud proxies (Nous Portal / OpenRouter) periodically drip SSE comments even when
        // upstream stalls. Track actual `data:` payload progress separately.
        let payload_idle_timeout = if profile.is_cloud {
            Duration::from_millis(self.cloud_sse_stall_ms.load(Ordering::Relaxed).max(50))
        } else {
            SSE_CHUNK_IDLE_TIMEOUT
        };

        let mut acc =
            SseStreamAccumulator::new(self, provider_label, allow_text_tool_calls, &tx, t_start);
        acc.consume_response(resp, payload_idle_timeout).await?;
        acc.finalize()
    }
}

#[cfg(test)]
mod no_model_tests {
    use super::*;

    async fn error_for(url: String) -> anyhow::Error {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        send_request_with_timeout(http.post(url), "basalt/kiln", 5)
            .await
            .unwrap_err()
    }

    #[tokio::test]
    async fn no_model_on_this_computer_says_what_to_do() {
        // A port that was just free: nothing answers there.
        let port = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let err = error_for(format!("http://127.0.0.1:{port}/v1/chat/completions")).await;
        let text = err.to_string();
        assert!(text.contains("Open Settings"), "{text}");
        assert!(!text.contains("http") && !text.contains("kiln"), "{text}");
        assert!(crate::error::is_retryable_transient_error(&err));
    }

    #[test]
    fn only_this_computer_counts_as_local() {
        for (url, local) in [
            ("http://127.0.0.1:8010/v1", true),
            ("http://localhost:8010/v1", true),
            ("http://[::1]:8010/v1", true),
            ("http://192.168.1.20:8010/v1", false),
            ("https://api.example.com/v1", false),
        ] {
            assert_eq!(is_this_computer(&url.parse().unwrap()), local, "{url}");
        }
    }
}
