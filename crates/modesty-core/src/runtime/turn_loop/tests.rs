mod support {
    pub(super) use crate::config::{ModestyConfig, ThinkingLevel};
    pub(super) use crate::events::StreamEvent;
    pub(super) use crate::llm::{BasaltRequestOptions, ToolCall};
    pub(super) use crate::runtime::turn_loop::{
        is_direct_vision_inspect_prompt, is_trivial_greeting_or_phatic, is_verifiable_code_path,
        is_verification_command, strip_attached_image_markers, tir_read_advice,
    };
    pub(super) use crate::runtime::ModestyRuntime;
    pub(super) use crate::store::ChatMessage;
    pub(super) use anyhow::Result;
    pub(super) use serde_json::{json, Value};
    pub(super) use std::sync::Arc;
    pub(super) use tokio::sync::mpsc::UnboundedSender;
    pub(super) fn test_config(dir: &tempfile::TempDir, tir_mode: &str) -> ModestyConfig {
        ModestyConfig {
            data_dir: dir.path().display().to_string(),
            cwd: dir.path().display().to_string(),
            tir_mode: tir_mode.to_string(),
            model: "qwen4-35b-a3b".to_string(),
            ..ModestyConfig::default()
        }
    }
}
#[cfg(test)]
mod turn_loop_transport_tests {
    use super::support::*;
    use crate::config::ModelInfo;
    use crate::events::{BasaltStatus, GoalState};
    use crate::llm::{BoxFuture, LlmError, LlmTransport, TurnCompletion};
    use crate::runtime::turn_loop::message::{assistant_message, user_message};
    use crate::runtime::turn_loop::policy::full_window_message_budget;
    use crate::subagents::{SubagentDetail, SubagentSpawnRequest, SubagentTraceEvent};
    use crate::tool_adapt::ModelProfile;
    use modesty_secrets::SecretVault;
    use std::collections::VecDeque;
    use std::sync::Mutex as StdMutex;
    pub(super) struct ScriptedCall {
        pub(super) messages_len: usize,
        pub(super) messages: Vec<ChatMessage>,
        pub(super) tools: Vec<Value>,
        pub(super) thinking: ThinkingLevel,
        pub(super) temperature: Option<f32>,
        pub(super) reasoning_budget_override: Option<u32>,
    }
    pub(super) enum ScriptedResponse {
        Ok(TurnCompletion),
        Err(LlmError),
    }
    pub(super) struct InMemoryTransport {
        responses: StdMutex<VecDeque<ScriptedResponse>>,
        pub(super) recorded: StdMutex<Vec<ScriptedCall>>,
        tir_mode: String,
    }
    impl InMemoryTransport {
        pub(super) fn new(responses: Vec<ScriptedResponse>) -> Self {
            Self::with_tir_mode(responses, "off")
        }
        pub(super) fn with_tir_mode(responses: Vec<ScriptedResponse>, tir_mode: &str) -> Self {
            Self {
                responses: StdMutex::new(responses.into()),
                recorded: StdMutex::new(Vec::new()),
                tir_mode: tir_mode.to_string(),
            }
        }
    }
    impl LlmTransport for InMemoryTransport {
        fn stream_chat_with_options<'a>(
            &'a self,
            _model: &'a str,
            thinking_level: ThinkingLevel,
            messages: &'a [ChatMessage],
            tools: &'a [Value],
            opts: &'a BasaltRequestOptions,
            tx: UnboundedSender<StreamEvent>,
        ) -> BoxFuture<'a, Result<TurnCompletion>> {
            if opts
                .session_header
                .as_deref()
                .is_some_and(|h| h.starts_with("title_"))
            {
                return Box::pin(async move { Ok(text_completion("Generated Title", "")) });
            }
            self.recorded.lock().unwrap().push(ScriptedCall {
                messages_len: messages.len(),
                messages: messages.to_vec(),
                tools: tools.to_vec(),
                thinking: thinking_level,
                temperature: opts.temperature,
                reasoning_budget_override: opts.reasoning_budget_tokens_override,
            });
            let next = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(ScriptedResponse::Err(LlmError::Cancelled));
            Box::pin(async move {
                match next {
                    ScriptedResponse::Ok(comp) => {
                        if !comp.content.is_empty() {
                            let _ = tx.send(StreamEvent::ContentDelta {
                                text: comp.content.clone(),
                            });
                        }
                        Ok(comp)
                    }
                    ScriptedResponse::Err(err) => Err(err.into()),
                }
            })
        }
        fn fetch_models<'a>(&'a self, _fallback_model: &'a str) -> BoxFuture<'a, Vec<ModelInfo>> {
            Box::pin(async move { Vec::new() })
        }
        fn fetch_status<'a>(&'a self) -> BoxFuture<'a, BasaltStatus> {
            Box::pin(async move { BasaltStatus::default() })
        }
        fn model_profile(&self, model: &str) -> ModelProfile {
            ModelProfile::from_model_and_tir_mode(model, &self.tir_mode)
        }
    }
    pub(super) fn text_completion(text: &str, reasoning: &str) -> TurnCompletion {
        TurnCompletion {
            content: text.to_string(),
            reasoning: reasoning.to_string(),
            tool_calls: Vec::new(),
            tir_hops: Vec::new(),
            kv_rollbacks: 0,
            kv_tokens_reclaimed: 0,
            kv_folds: 0,
            kv_tokens_saved: 0,
            prompt_tokens: 100,
            completion_tokens: 10,
            cached_prompt_tokens: 0,
            reasoning_tokens: 0,
            decode_tok_s: 50.0,
            decode_elapsed_s: 0.2,
            kiln_loop_passes: 0,
            kiln_overlay_id: None,
            kiln_loop_mode: None,
            finish_reason: Some("stop".to_string()),
        }
    }
    #[tokio::test]
    async fn tool_round_echo_only_suppresses_an_exact_replay() {
        for (next, expected) in [
            ("blue", "blue"),
            ("blue sky", "blueblue sky"),
            ("red", "bluered"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let cfg = test_config(&dir, "off");
            let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
            let mut first = text_completion("blue", "");
            first.tool_calls.push(ToolCall {
                id: "call_mem".into(),
                name: if next == "blue" {
                    "loop_track"
                } else {
                    "memory_update"
                }
                .into(),
                arguments: json!({"file":"MEMORY.md","mode":"append","content":"fixture"})
                    .to_string(),
                extra_content: None,
            });
            let transport = Arc::new(InMemoryTransport::new(vec![
                ScriptedResponse::Ok(first),
                ScriptedResponse::Ok(text_completion(next, "")),
            ]));
            rt.basalt.set_transport_override(Some(transport.clone()));
            let sid = rt.create_session().await;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            rt.run_turn(&sid, "Return only the word blue.", tx)
                .await
                .unwrap();
            assert_eq!(transport.recorded.lock().unwrap().len(), 2);
            let mut visible = String::new();
            while let Ok(ev) = rx.try_recv() {
                if let StreamEvent::ContentDelta { text } = ev {
                    visible.push_str(&text);
                }
            }
            assert_eq!(visible, expected);
        }
    }
    #[tokio::test]
    async fn duplicate_greeting_loop_track_turn_persists_one_assistant_message() {
        // Regression for the 2026-12-17 duplicate-greeting loop (session
        // 37b1290a…): model greets + calls loop_track {action:"list"}, gets the
        // result, then generates the SAME greeting + the SAME call again.
        // The turn must end with exactly ONE assistant message persisted.
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(&dir, "off");
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let greeting = "Hi there! Great to see you — how can I help you today?";
        let mut first = text_completion(greeting, "");
        first.tool_calls.push(ToolCall {
            id: "call_loop_1".into(),
            name: "loop_track".into(),
            arguments: json!({"action": "list"}).to_string(),
            extra_content: None,
        });
        let mut second = text_completion(
            "  hi   there! great to see you —\nHOW CAN I HELP YOU TODAY? ",
            "",
        );
        second.tool_calls.push(ToolCall {
            id: "call_loop_2".into(),
            name: "loop_track".into(),
            arguments: json!({"action": "list"}).to_string(),
            extra_content: None,
        });
        let transport = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Ok(first),
            ScriptedResponse::Ok(second),
            ScriptedResponse::Ok(text_completion("This reply must never be generated.", "")),
        ]));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Hi", tx).await.unwrap();
        assert_eq!(
            transport.recorded.lock().unwrap().len(),
            2,
            "turn must end at the duplicate generation, not consume a third response"
        );
        let history = rt.sessions.get_messages(&sid).await.unwrap();
        let assistant_count = history.iter().filter(|m| m.role == "assistant").count();
        assert_eq!(
            assistant_count, 2,
            "both the executed round and the duplicate streamed reply must be persisted, got history: {history:?}"
        );
        let tool_count = history.iter().filter(|m| m.role == "tool").count();
        assert_eq!(tool_count, 1, "loop_track must execute exactly once");
        let last_assistant = history
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .expect("duplicate reply persisted");
        assert!(
            last_assistant
                .content
                .to_ascii_lowercase()
                .contains("great to see you"),
            "streamed duplicate reply must be stored in sessions.db: {last_assistant:?}"
        );
        assert!(
            last_assistant.tool_calls.is_none(),
            "duplicate tool calls must not be persisted as orphan tool_calls"
        );
    }
    #[tokio::test]
    async fn loop_track_with_different_args_still_completes_multi_step_turn() {
        // Control: same tool, DIFFERENT arguments across rounds is legitimate
        // multi-step work and must run to a normal final reply.
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(&dir, "off");
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let mut first = text_completion("Let me check your open loops first.", "");
        first.tool_calls.push(ToolCall {
            id: "call_loop_1".into(),
            name: "loop_track".into(),
            arguments: json!({"action": "list"}).to_string(),
            extra_content: None,
        });
        let mut second =
            text_completion("No open loops found, so I will add that follow-up now.", "");
        second.tool_calls.push(ToolCall {
            id: "call_loop_2".into(),
            name: "loop_track".into(),
            arguments: json!({"action": "add", "title": "Follow up on the greeting"}).to_string(),
            extra_content: None,
        });
        let transport = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Ok(first),
            ScriptedResponse::Ok(second),
            ScriptedResponse::Ok(text_completion("Done — your follow-up is tracked.", "")),
        ]));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Track a follow-up for me", tx)
            .await
            .unwrap();
        assert_eq!(transport.recorded.lock().unwrap().len(), 3);
        let history = rt.sessions.get_messages(&sid).await.unwrap();
        let tool_count = history.iter().filter(|m| m.role == "tool").count();
        assert_eq!(tool_count, 2, "both distinct loop_track calls must execute");
        let last_assistant = history
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .expect("final assistant reply persisted");
        assert!(last_assistant.content.contains("follow-up is tracked"));
    }
    #[tokio::test]
    async fn turn_loop_compacts_and_retries_on_typed_context_overflow_without_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(&dir, "off");
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let transport = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Err(LlmError::ContextOverflow {
                provider: "basalt".to_string(),
                status: 400,
                body: "context overflow in prefill: pos=327220 + rows=512 > max_ctx=327680"
                    .to_string(),
            }),
            ScriptedResponse::Ok(text_completion("Compaction recovery succeeded.", "")),
        ]));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        let big_payload = "X".repeat(6000);
        for _ in 0..6 {
            rt.sessions
                .append_message(
                    &sid,
                    &ChatMessage {
                        role: "user".to_string(),
                        content: big_payload.clone(),
                        reasoning_content: None,
                        tool_call_id: None,
                        name: None,
                        tool_calls: None,
                        images: None,
                        tir_hops: None,
                    },
                )
                .await
                .unwrap();
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Summarize now", tx).await.unwrap();
        assert_eq!(
            transport.recorded.lock().unwrap().len(),
            2,
            "expected overflow retry after compaction"
        );
        let mut saw_compaction_notice = false;
        let mut saw_final_reply = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                StreamEvent::ReasoningDelta { text } if text.contains("context limit hit") => {
                    saw_compaction_notice = true;
                }
                StreamEvent::ContentDelta { text }
                    if text.contains("Compaction recovery succeeded.") =>
                {
                    saw_final_reply = true;
                }
                _ => {}
            }
        }
        assert!(saw_compaction_notice, "expected compaction notice event");
        assert!(saw_final_reply, "expected recovered assistant reply");
    }
    #[tokio::test]
    async fn turn_loop_escalates_empty_completion_retry_without_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = test_config(&dir, "off");
        cfg.thinking_level = ThinkingLevel::High;
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let transport = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Ok(text_completion("", "thinking endlessly without output")),
            ScriptedResponse::Ok(text_completion("Recovered after empty retry.", "")),
        ]));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Give answer", tx).await.unwrap();
        let calls = transport.recorded.lock().unwrap();
        assert_eq!(calls.len(), 2, "expected 1 empty retry pass");
        assert_eq!(calls[0].thinking, ThinkingLevel::High);
        assert_eq!(
            calls[1].thinking,
            ThinkingLevel::Low,
            "empty retry pass 1 after reasoning should step thinking down from High -> Low"
        );
        assert!(
            calls[1].temperature.is_some(),
            "empty retry pass 1 should adjust temperature"
        );
        assert!(
            calls[1].messages_len > calls[0].messages_len,
            "empty retry should append ephemeral nudge message"
        );
    }
    /// Empty reply cut off by a full 262,144-token window, as the server reports it:
    /// HTTP 200, a normal finish reason, and reasoning but no text.
    fn full_window_completion(finish_reason: &str) -> TurnCompletion {
        let mut comp = text_completion("", "reasoning cut off mid-sen");
        comp.prompt_tokens = 261_654;
        comp.completion_tokens = 490;
        comp.finish_reason = Some(finish_reason.to_string());
        comp
    }
    async fn seed_large_history(rt: &ModestyRuntime, sid: &str) {
        for _ in 0..6 {
            rt.sessions
                .append_message(sid, &user_message("X".repeat(6000)))
                .await
                .unwrap();
        }
    }
    fn audit_count(rt: &ModestyRuntime, sid: &str, kind: &str) -> usize {
        rt.effects
            .audit_recent(50)
            .unwrap()
            .iter()
            .filter(|r| r.kind == kind && r.session_id == sid)
            .count()
    }
    #[tokio::test]
    async fn empty_reply_at_full_context_window_compacts_before_retrying() {
        // Regression: a reply cut off by a full window was retried against the same full
        // context until the turn gave up. The server reports "length" or "stop" for it.
        for finish_reason in ["length", "stop"] {
            let dir = tempfile::tempdir().unwrap();
            let cfg = test_config(&dir, "off");
            let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
            let transport = Arc::new(InMemoryTransport::new(vec![
                ScriptedResponse::Ok(full_window_completion(finish_reason)),
                ScriptedResponse::Ok(text_completion("Recovered after compaction.", "")),
            ]));
            rt.basalt.set_transport_override(Some(transport.clone()));
            let sid = rt.create_session().await;
            seed_large_history(&rt, &sid).await;
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let trace = rt.run_turn(&sid, "Summarize now", tx).await.unwrap();
            assert!(trace
                .response_preview
                .contains("Recovered after compaction."));
            let calls = transport.recorded.lock().unwrap();
            assert_eq!(calls.len(), 2);
            let sent =
                |i: usize| -> usize { calls[i].messages.iter().map(|m| m.content.len()).sum() };
            assert!(
                sent(1) < sent(0),
                "{finish_reason}: retry must send a smaller prompt ({} -> {} bytes)",
                sent(0),
                sent(1)
            );
            assert_eq!(
                calls[1].thinking, calls[0].thinking,
                "the window was the problem, so the retry keeps its thinking level"
            );
            assert_eq!(audit_count(&rt, &sid, "context_window_compaction"), 1);
            assert_eq!(audit_count(&rt, &sid, "empty_completion_retry"), 0);
        }
    }
    #[test]
    fn full_window_budget_needs_history_to_fill_the_window() {
        let budget = |prompt, completion| {
            full_window_message_budget(prompt, completion, 262_144, 183_500, 150_000)
        };
        // Both stalls from the report. The estimate was low, so the budget scales below it.
        assert_eq!(budget(261_654, 490), Some(150_000 * 183_500 / 261_654));
        assert_eq!(budget(262_029, 115), Some(150_000 * 183_500 / 262_029));
        // Room was left, so the window was not the limit.
        assert_eq!(budget(234_000, 373), None);
        // Runaway reasoning after a small prompt: compacting history would not help.
        assert_eq!(budget(80_000, 182_144), None);
        // No usage reported by the server.
        assert_eq!(budget(0, 0), None);
        // A compaction override above the window must not disable recovery.
        assert!(full_window_message_budget(261_654, 490, 262_144, 1_000_000, 150_000).is_some());
    }
    #[tokio::test]
    async fn window_still_full_after_compaction_falls_back_to_bounded_retries() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(&dir, "off");
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let transport = Arc::new(InMemoryTransport::new(
            (0..8)
                .map(|_| ScriptedResponse::Ok(full_window_completion("length")))
                .collect(),
        ));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        seed_large_history(&rt, &sid).await;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Summarize now", tx).await.unwrap();
        assert_eq!(
            transport.recorded.lock().unwrap().len(),
            4,
            "first attempt, one compacted retry, then two empty-completion retries"
        );
        assert_eq!(audit_count(&rt, &sid, "context_window_compaction"), 1);
        assert_eq!(audit_count(&rt, &sid, "empty_completion_retry"), 2);
        assert_eq!(audit_count(&rt, &sid, "empty_completion_stop"), 1);
    }
    /// Run a subagent that reads three files of `lines` lines, then gets `after_reads`.
    async fn run_subagent_after_reads(
        lines: usize,
        after_reads: Vec<ScriptedResponse>,
    ) -> (Arc<InMemoryTransport>, SubagentDetail) {
        let dir = tempfile::tempdir().unwrap();
        let rt = ModestyRuntime::init(test_config(&dir, "off"), SecretVault::in_memory()).unwrap();
        let mut replies = Vec::new();
        for i in 0..3 {
            let name = format!("notes{i}.txt");
            std::fs::write(dir.path().join(&name), "lorem ipsum\n".repeat(lines)).unwrap();
            let mut read = text_completion("", "");
            read.tool_calls.push(ToolCall {
                id: format!("call_read_{i}"),
                name: "read_file".into(),
                arguments: json!({ "path": name }).to_string(),
                extra_content: None,
            });
            replies.push(ScriptedResponse::Ok(read));
        }
        replies.extend(after_reads);
        let transport = Arc::new(InMemoryTransport::new(replies));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let info = rt
            .spawn_subagent_direct(
                SubagentSpawnRequest {
                    parent_session_id: rt.create_session().await,
                    role: "researcher".into(),
                    persona: String::new(),
                    prompt: "Summarize the notes".into(),
                    context: None,
                    read_only: Some(true),
                    max_steps: 10,
                    execution_timeout_secs: 30,
                    model: None,
                    thinking_level: None,
                    allowed_tools: None,
                    cwd: None,
                },
                None,
            )
            .await
            .unwrap();
        rt.subagents.wait(Some(vec![info.id.clone()]), 30).await;
        let detail = rt.inspect_subagent(&info.id, 100, true).await.unwrap();
        (transport, detail)
    }
    fn compaction_retries(detail: &SubagentDetail) -> usize {
        let is_compaction = |e: &&SubagentTraceEvent| {
            e.kind == "retry" && e.label.starts_with("Context window full")
        };
        detail.events.iter().filter(is_compaction).count()
    }
    #[tokio::test]
    async fn subagent_empty_reply_at_full_context_window_compacts_before_retrying() {
        for finish_reason in ["length", "stop"] {
            let (transport, detail) = run_subagent_after_reads(
                400,
                vec![
                    ScriptedResponse::Ok(full_window_completion(finish_reason)),
                    ScriptedResponse::Ok(text_completion("Recovered after compaction.", "")),
                ],
            )
            .await;
            assert_eq!(detail.info.status, "done");
            assert_eq!(detail.info.summary, "Recovered after compaction.");
            let calls = transport.recorded.lock().unwrap();
            assert_eq!(calls.len(), 5);
            let sent =
                |i: usize| -> usize { calls[i].messages.iter().map(|m| m.content.len()).sum() };
            assert!(
                sent(4) < sent(3),
                "{finish_reason}: retry must send a smaller prompt ({} -> {} bytes)",
                sent(3),
                sent(4)
            );
            assert_eq!(
                calls[4].messages[1].content, "Summarize the notes",
                "the subagent must keep its task"
            );
            assert_eq!(calls[4].thinking, calls[3].thinking);
            assert_eq!(compaction_retries(&detail), 1);
        }
    }
    #[tokio::test]
    async fn subagent_window_still_full_after_compaction_falls_back_to_bounded_retries() {
        let still_full = (0..8)
            .map(|_| ScriptedResponse::Ok(full_window_completion("length")))
            .collect();
        let (transport, detail) = run_subagent_after_reads(400, still_full).await;
        assert_eq!(
            transport.recorded.lock().unwrap().len(),
            8,
            "three reads, first attempt, one compacted retry, two empty-reply retries, wrap-up"
        );
        assert_eq!(compaction_retries(&detail), 1);
    }
    #[tokio::test]
    async fn subagent_keeps_its_task_when_overflow_drops_old_messages() {
        // Short reads leave nothing to trim, so compaction has to drop old messages.
        let (transport, detail) = run_subagent_after_reads(
            2,
            vec![
                ScriptedResponse::Err(LlmError::ContextOverflow {
                    provider: "basalt".to_string(),
                    status: 400,
                    body: "context overflow in prefill".to_string(),
                }),
                ScriptedResponse::Ok(text_completion("Recovered after overflow.", "")),
            ],
        )
        .await;
        assert_eq!(detail.info.summary, "Recovered after overflow.");
        let calls = transport.recorded.lock().unwrap();
        assert_eq!(calls[4].messages[1].content, "Summarize the notes");
        assert!(calls[4].messages[2].content.contains("dropped"));
    }
    #[tokio::test]
    async fn current_request_survives_when_compaction_drops_old_messages() {
        // Regression: a request older than the last four messages was cut to a 90-character
        // preview, so the model carried on without its full instructions.
        let overflow = || {
            ScriptedResponse::Err(LlmError::ContextOverflow {
                provider: "basalt".to_string(),
                status: 400,
                body: "context overflow in prefill".to_string(),
            })
        };
        let full_window = || ScriptedResponse::Ok(full_window_completion("length"));
        let request = format!(
            "Check the notes. {} Never edit the config file.",
            "Work through them one at a time and compare each with the last. ".repeat(3)
        );
        for cut_off in [overflow as fn() -> ScriptedResponse, full_window] {
            let dir = tempfile::tempdir().unwrap();
            let rt =
                ModestyRuntime::init(test_config(&dir, "off"), SecretVault::in_memory()).unwrap();
            let read = |i: usize| {
                let name = format!("notes{i}.txt");
                std::fs::write(dir.path().join(&name), "lorem ipsum").unwrap();
                let mut read = text_completion("", "");
                read.tool_calls.push(ToolCall {
                    id: format!("call_read_{i}"),
                    name: "read_file".into(),
                    arguments: json!({ "path": name }).to_string(),
                    extra_content: None,
                });
                ScriptedResponse::Ok(read)
            };
            // Two compactions in one turn: the request must survive the second as well.
            let transport = Arc::new(InMemoryTransport::new(vec![
                read(0),
                read(1),
                read(2),
                cut_off(),
                read(3),
                read(4),
                cut_off(),
                ScriptedResponse::Ok(text_completion("All checked.", "")),
            ]));
            rt.basalt.set_transport_override(Some(transport.clone()));
            let sid = rt.create_session().await;
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            rt.run_turn(&sid, &request, tx).await.unwrap();
            let calls = transport.recorded.lock().unwrap();
            assert_eq!(calls.len(), 8);
            for i in [4, 7] {
                let sent = &calls[i].messages;
                assert!(
                    sent.iter().any(|m| m.content.contains("dropped")),
                    "call {i}: the test must exercise dropping"
                );
                assert!(
                    sent.iter().any(|m| m.role == "tool"),
                    "call {i}: recent tool results must survive"
                );
                let copies = sent.iter().filter(|m| m.content.contains(&request)).count();
                assert_eq!(copies, 1, "call {i}: {sent:#?}");
            }
        }
    }
    #[tokio::test]
    async fn resumed_turn_keeps_its_request_when_compaction_drops_old_messages() {
        // A turn resumed after an approval puts the goal note after the request, so the
        // request is no longer the last `user` message.
        let dir = tempfile::tempdir().unwrap();
        let rt = ModestyRuntime::init(test_config(&dir, "off"), SecretVault::in_memory()).unwrap();
        rt.save_goal(&GoalState {
            text: "Ship the release".to_string(),
            status: "active".to_string(),
            created_at: String::new(),
            updated_at: String::new(),
            log: vec![],
            watch_enabled: false,
        })
        .unwrap();
        let sid = rt.create_session().await;
        let request = format!(
            "{} Never edit the config file.",
            "Check each note. ".repeat(10)
        );
        let mut history = vec![user_message(request.clone())];
        for i in 0..4 {
            let id = format!("call_read_{i}");
            let call = json!([{
                "id": id,
                "type": "function",
                "function": { "name": "read_file", "arguments": "{}" }
            }]);
            history.push(assistant_message(
                String::new(),
                String::new(),
                Some(call),
                vec![],
            ));
            let mut result = user_message("lorem ipsum".to_string());
            result.role = "tool".to_string();
            result.name = Some("read_file".to_string());
            result.tool_call_id = Some(id);
            history.push(result);
        }
        for m in &history {
            rt.sessions.append_message(&sid, m).await.unwrap();
        }
        let transport = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Ok(full_window_completion("length")),
            ScriptedResponse::Ok(text_completion("All checked.", "")),
        ]));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.continue_turn(&sid, tx).await.unwrap();
        let calls = transport.recorded.lock().unwrap();
        assert_eq!(calls.len(), 2);
        let position = |call: usize, text: &str| {
            let sent = &calls[call].messages;
            sent.iter().position(|m| m.content.contains(text))
        };
        assert!(position(0, "## Active Goal") > position(0, &request));
        assert!(
            position(1, "dropped").is_some(),
            "the test must exercise dropping"
        );
        assert!(position(1, &request).is_some(), "{:#?}", calls[1].messages);
        assert!(position(1, "## Active Goal") > position(1, &request));
    }
    #[tokio::test]
    async fn finish_reason_error_overflow_routes_to_compaction_without_persisting_error_text() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(&dir, "off");
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let mut err_comp = text_completion(
            "[barbatos qwen4 error: Qwen4SlotStateGpu context overflow in prefill: pos=327220 + rows=512 > max_ctx=327680]",
            "",
        );
        err_comp.finish_reason = Some("error".to_string());
        let transport = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Ok(err_comp),
            ScriptedResponse::Ok(text_completion("Recovered after overflow.", "")),
        ]));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        let big_payload = "X".repeat(6000);
        for _ in 0..6 {
            rt.sessions
                .append_message(
                    &sid,
                    &ChatMessage {
                        role: "user".to_string(),
                        content: big_payload.clone(),
                        reasoning_content: None,
                        tool_call_id: None,
                        name: None,
                        tool_calls: None,
                        images: None,
                        tir_hops: None,
                    },
                )
                .await
                .unwrap();
        }
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Summarize now", tx).await.unwrap();
        assert_eq!(
            transport.recorded.lock().unwrap().len(),
            2,
            "in-stream overflow error must compact and retry the round"
        );
        let history = rt.sessions.get_messages(&sid).await.unwrap();
        assert!(
            !history
                .iter()
                .any(|m| m.role == "assistant" && m.content.contains("[barbatos qwen4 error")),
            "in-stream error text must never be persisted as an assistant reply"
        );
        assert!(history
            .iter()
            .any(|m| m.role == "assistant" && m.content.contains("Recovered after overflow.")));
    }
    #[tokio::test]
    async fn finish_reason_error_without_overflow_is_surfaced_and_not_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(&dir, "off");
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let mut err_comp = text_completion("generation failed hard", "");
        err_comp.finish_reason = Some("error".to_string());
        let transport = Arc::new(InMemoryTransport::new(vec![ScriptedResponse::Ok(err_comp)]));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let result = rt.run_turn(&sid, "Do something", tx).await;
        assert!(
            result.is_err(),
            "finish_reason=error must surface as an error"
        );
        let history = rt.sessions.get_messages(&sid).await.unwrap();
        assert!(
            !history
                .iter()
                .any(|m| m.role == "assistant" && m.content.contains("generation failed hard")),
            "error text must never be persisted as an assistant reply"
        );
    }
    #[tokio::test]
    async fn phatic_fast_path_uses_512_budget_and_retry_clears_override_on_tier_change() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(&dir, "off");
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let transport = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Ok(text_completion("", "short think")),
            ScriptedResponse::Ok(text_completion("", "still thinking")),
            ScriptedResponse::Ok(text_completion("Hello! How can I help?", "")),
        ]));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Hi", tx).await.unwrap();
        let calls = transport.recorded.lock().unwrap();
        assert_eq!(
            calls.len(),
            3,
            "expected phatic reply + 2 empty retry passes"
        );
        assert_eq!(calls[0].thinking, ThinkingLevel::Low);
        assert_eq!(
            calls[0].reasoning_budget_override,
            Some(512),
            "phatic fast path budget raised from 96 to 512"
        );
        assert_eq!(calls[1].thinking, ThinkingLevel::Low);
        assert_eq!(calls[1].reasoning_budget_override, Some(512));
        assert_eq!(
            calls[2].thinking,
            ThinkingLevel::Off,
            "pass 2 must step Low -> Off"
        );
        assert_eq!(
            calls[2].reasoning_budget_override, None,
            "tier-changing retry must clear the stale 512-token override"
        );
    }
    #[tokio::test]
    async fn empty_retry_pass1_after_tool_keeps_in_turn_reasoning() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(&dir, "off");
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let mut first = text_completion("Let me check your memory.", "thought-1");
        first.tool_calls.push(ToolCall {
            id: "call_mem_1".into(),
            name: "memory_update".into(),
            arguments: json!({"file":"MEMORY.md","mode":"append","content":"fixture"}).to_string(),
            extra_content: None,
        });
        let transport = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Ok(first),
            ScriptedResponse::Ok(text_completion("", "thinking after tool")),
            ScriptedResponse::Ok(text_completion("Done now.", "")),
        ]));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Remember the fixture", tx).await.unwrap();
        let calls = transport.recorded.lock().unwrap();
        assert_eq!(calls.len(), 3);
        let retry_call = &calls[2];
        assert!(
            retry_call
                .messages
                .iter()
                .any(|m| m.role == "assistant"
                    && m.reasoning_content.as_deref() == Some("thought-1")),
            "empty retry pass 1 post_tool must keep in-turn reasoning for KV prefix stability"
        );
    }
    #[tokio::test]
    async fn loop_guard_does_not_mutate_tool_schema_mid_turn() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(&dir, "off");
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let mut responses = Vec::new();
        for i in 0..3 {
            let mut c = text_completion("", "");
            c.tool_calls.push(ToolCall {
                id: format!("call_loop_{i}"),
                name: "loop_track".into(),
                arguments: json!({"action": "list"}).to_string(),
                extra_content: None,
            });
            responses.push(ScriptedResponse::Ok(c));
        }
        responses.push(ScriptedResponse::Ok(text_completion("All set.", "")));
        let transport = Arc::new(InMemoryTransport::new(responses));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Check loops", tx).await.unwrap();
        let calls = transport.recorded.lock().unwrap();
        assert!(calls.len() >= 3);
        let first_tools = serde_json::to_vec(&calls[0].tools).unwrap();
        for (i, call) in calls.iter().enumerate() {
            assert_eq!(
                serde_json::to_vec(&call.tools).unwrap(),
                first_tools,
                "tool schema changed on round {i} after loop guard trips"
            );
        }
    }
    #[test]
    fn vision_inspect_prompt_detection() {
        assert!(is_direct_vision_inspect_prompt(""));
        assert!(is_direct_vision_inspect_prompt("What\u{2019}s this"));
        assert!(is_direct_vision_inspect_prompt("What is this?"));
        assert!(is_direct_vision_inspect_prompt(
            "Describe this photo briefly"
        ));
        assert!(is_direct_vision_inspect_prompt("Read this label for me"));
        assert_eq!(
            strip_attached_image_markers("What\u{2019}s this  [Attached image #1: foo.jpg]"),
            "What\u{2019}s this"
        );
        assert!(!is_direct_vision_inspect_prompt(
            "Fix this stack trace in server.rs and commit"
        ));
        assert!(!is_direct_vision_inspect_prompt(
            "What is this error in our systemd service config?"
        ));
    }
    #[tokio::test]
    async fn resource_meter_is_transient_and_never_mutates_persisted_tool_messages() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = test_config(&dir, "off");
        cfg.resource_meter_enabled = true;
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let mut first = text_completion("", "");
        first.tool_calls.push(ToolCall {
            id: "call_meter_1".into(),
            name: "loop_track".into(),
            arguments: json!({"action": "list"}).to_string(),
            extra_content: None,
        });
        let transport = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Ok(first),
            ScriptedResponse::Ok(text_completion("Done.", "")),
        ]));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Check loops for the meter test", tx)
            .await
            .unwrap();

        let sent_tool_content = {
            let calls = transport.recorded.lock().unwrap();
            assert!(calls.len() >= 2, "expected tool round + final round");
            let second = &calls[1];
            let sent_tool = second
                .messages
                .iter()
                .find(|m| m.role == "tool")
                .expect("tool message sent on next round");
            assert!(
                !sent_tool.content.contains("[meter:"),
                "tool message sent to model must not contain the meter: {}",
                sent_tool.content
            );
            assert!(
                second
                    .messages
                    .iter()
                    .any(|m| m.role == "user" && m.content.contains("[meter:")),
                "meter should ride a transient ephemeral user message"
            );
            sent_tool.content.clone()
        };

        let persisted = rt.sessions.get_messages(&sid).await.unwrap();
        let stored_tool = persisted
            .iter()
            .find(|m| m.role == "tool")
            .expect("persisted tool message");
        assert_eq!(
            sent_tool_content, stored_tool.content,
            "in-turn tool message must be byte-identical to sessions.db"
        );
        assert!(
            persisted.iter().all(|m| !m.content.contains("[meter:")),
            "meter must never be persisted into sessions.db"
        );
    }

    #[tokio::test]
    async fn decision_routing_disabled_gates_non_cua_semantic_adapter_calls() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let body = "{\"error\":\"test mock\"}";
                let resp = format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let mut cfg = test_config(&dir, "off");
        cfg.decision_adapter_url = Some(format!("http://{addr}"));
        cfg.decision_routing_enabled = false;
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let transport = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Ok(text_completion("Here is the answer.", "")),
            ScriptedResponse::Ok(text_completion("Updated.", "")),
        ]));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Summarize the report.", tx)
            .await
            .unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt.run_turn(&sid, "Please make the title shorter.", tx)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "decision_routing_enabled=false must suppress semantic-correction adapter calls"
        );

        // Flip the routing flag on in a second runtime: the semantic backstop is
        // allowed to call the adapter again (proving the fixture reaches the guard).
        let dir2 = tempfile::tempdir().unwrap();
        let mut cfg2 = test_config(&dir2, "off");
        cfg2.decision_adapter_url = Some(format!("http://{addr}"));
        cfg2.decision_routing_enabled = true;
        let rt2 = ModestyRuntime::init(cfg2, SecretVault::in_memory()).unwrap();
        let transport2 = Arc::new(InMemoryTransport::new(vec![
            ScriptedResponse::Ok(text_completion("Here is the answer.", "")),
            ScriptedResponse::Ok(text_completion("Updated again.", "")),
        ]));
        rt2.basalt.set_transport_override(Some(transport2.clone()));
        let sid2 = rt2.create_session().await;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt2.run_turn(&sid2, "Summarize the report.", tx)
            .await
            .unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        rt2.run_turn(&sid2, "Please shorten that title.", tx)
            .await
            .unwrap();
        let mut saw_call = false;
        for _ in 0..40 {
            if hits.load(Ordering::SeqCst) > 0 {
                saw_call = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            saw_call,
            "with decision_routing_enabled=true the adapter call should fire"
        );
        server.abort();
    }
}
#[cfg(test)]
mod bm_advice_tests {
    use super::support::*;
    use crate::runtime::turn_loop::tests::turn_loop_transport_tests::{
        text_completion, InMemoryTransport, ScriptedResponse,
    };
    use modesty_secrets::SecretVault;
    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    #[test]
    fn bm_advice_modes() {
        const EXPECTED_LEGACY_LITERAL: &str = "[Harness note: you have made 4+ outer read/shell tool calls in this turn with 0 native TIR hops. Use native TIR / read-only tools (`fs_inspect`, `read_file`, `search_files`, `sys_probe`, `kb_recall`, or `sandbox_shell`) — and avoid chaining `;`/`&&` in `terminal` — so reads stay in-GPU.]";
        for silent_val in ["silent", "Silent", "SILENT", "  silent \n"] {
            assert_eq!(tir_read_advice(silent_val), None);
        }
        for neutral_val in ["neutral", "Neutral", " NEUTRAL "] {
            let hint = tir_read_advice(neutral_val).unwrap();
            assert!(hint.contains("different approach"));
            for forbidden in [
                "shell",
                "terminal",
                "fs_inspect",
                "kb_recall",
                "0 native",
                "in-GPU",
            ] {
                assert!(!hint.contains(forbidden));
            }
        }
        for mode in ["", "legacy", "LEGACY", "  legacy ", "bogus-mode"] {
            assert_eq!(tir_read_advice(mode), Some(EXPECTED_LEGACY_LITERAL));
        }
    }
    #[tokio::test]
    async fn bm_advice_outbound_request_respects_silent_and_neutral_modes() {
        let _guard = ENV_LOCK.lock().await;
        for (env_val, expect_present, expected_substr) in [
            ("SILENT", false, ""),
            (" Neutral ", true, "different approach"),
            ("", true, "4+ outer read/shell tool calls"),
        ] {
            if env_val.is_empty() {
                std::env::remove_var("MODESTY_TIR_ADVICE");
            } else {
                std::env::set_var("MODESTY_TIR_ADVICE", env_val);
            }
            let dir = tempfile::tempdir().unwrap();
            for i in 0..4 {
                std::fs::write(dir.path().join(format!("f{i}.txt")), format!("content {i}"))
                    .unwrap();
            }
            let cfg = test_config(&dir, "native");
            let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
            let mut responses = Vec::new();
            for i in 0..4 {
                let mut c = text_completion("", "");
                c.tool_calls.push(ToolCall {
                    id: format!("call_r{i}"),
                    name: "read_file".into(),
                    arguments: json!({"path": format!("f{i}.txt")}).to_string(),
                    extra_content: None,
                });
                responses.push(ScriptedResponse::Ok(c));
            }
            responses.push(ScriptedResponse::Ok(text_completion("All read.", "")));
            let transport = Arc::new(InMemoryTransport::with_tir_mode(responses, "native"));
            rt.basalt.set_transport_override(Some(transport.clone()));
            let sid = rt.create_session().await;
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            rt.run_turn(&sid, "Read the files.", tx).await.unwrap();
            let calls = transport.recorded.lock().unwrap();
            assert_eq!(
                calls.len(),
                5,
                "expected 4 tool rounds + 1 final round (mode={env_val:?})"
            );
            let fifth_user_msgs: Vec<&str> = calls[4]
                .messages
                .iter()
                .filter(|m| m.role == "user")
                .map(|m| m.content.as_str())
                .collect();
            let has_harness_note = fifth_user_msgs.iter().any(|c| c.contains("[Harness note:"));
            assert_eq!(
                has_harness_note, expect_present,
                "mode={env_val:?} fifth call user msgs={fifth_user_msgs:?}"
            );
            if expect_present {
                assert!(
                    fifth_user_msgs.iter().any(|c| c.contains(expected_substr)),
                    "mode={env_val:?} missing {expected_substr:?} in {fifth_user_msgs:?}"
                );
            }
        }
        std::env::remove_var("MODESTY_TIR_ADVICE");
    }
}
#[cfg(test)]
mod bm_prefix_memory_tests {
    use super::support::*;
    use crate::runtime::turn_loop::tests::turn_loop_transport_tests::{
        text_completion, InMemoryTransport, ScriptedResponse,
    };
    use modesty_secrets::SecretVault;
    #[tokio::test]
    async fn bm_prefix_reuse_rebuilds_head_on_memory_replacement_and_withdrawal() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(&dir, "native");
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        rt.write_memory_file("MEMORY.md", "- FACT_ALPHA_1213: port is 4001")
            .unwrap();
        let transport = Arc::new(InMemoryTransport::with_tir_mode(
            vec![
                ScriptedResponse::Ok(text_completion("turn1", "")),
                ScriptedResponse::Ok(text_completion("turn2", "")),
                ScriptedResponse::Ok(text_completion("turn3", "")),
                ScriptedResponse::Ok(text_completion("turn4", "")),
                ScriptedResponse::Ok(text_completion("turn5", "")),
                ScriptedResponse::Ok(text_completion("turn6", "")),
            ],
            "native",
        ));
        rt.basalt.set_transport_override(Some(transport.clone()));
        let sid = rt.create_session().await;
        let run = |msg: &str| {
            let rt_ref = &rt;
            let sid_ref = &sid;
            let msg_s = msg.to_string();
            async move {
                let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
                rt_ref.run_turn(sid_ref, &msg_s, tx).await.unwrap();
            }
        };
        run("t1").await;
        run("t2").await;
        rt.write_memory_file(
            "MEMORY.md",
            "- FACT_ALPHA_1213: port is 4001\n- FACT_BETA_1213: region is east",
        )
        .unwrap();
        run("t3").await;
        run("t4").await;
        rt.write_memory_file("MEMORY.md", "- FACT_GAMMA_1213: port is 9009")
            .unwrap();
        run("t5").await;
        rt.write_memory_file("MEMORY.md", "").unwrap();
        run("t6").await;
        let (sys4_rebuilt, sys5_cleared) = {
            let calls = transport.recorded.lock().unwrap();
            assert_eq!(calls.len(), 6);
            let sys = |idx: usize| -> &str { &calls[idx].messages[0].content };
            let tools_json =
                |idx: usize| -> String { serde_json::to_string(&calls[idx].tools).unwrap() };
            assert!(sys(0).contains("FACT_ALPHA_1213"));
            assert_eq!(sys(1), sys(0));
            assert_eq!(tools_json(1), tools_json(0));
            assert_eq!(sys(2), sys(0));
            assert_eq!(tools_json(2), tools_json(0));
            assert!(
                calls[2].messages[1..]
                    .iter()
                    .any(|m| m.content.contains("FACT_BETA_1213")),
                "appended fact B must appear in dynamic tail"
            );
            assert_eq!(sys(3), sys(0));
            let beta_count_t4 = calls[3].messages[1..]
                .iter()
                .filter(|m| m.content.contains("FACT_BETA_1213"))
                .count();
            assert_eq!(
                beta_count_t4, 1,
                "pinned tail note for B must not duplicate"
            );
            assert_ne!(
                sys(4),
                sys(0),
                "destructive replacement must rebuild message 0"
            );
            assert!(sys(4).contains("FACT_GAMMA_1213"));
            assert!(
                !sys(4).contains("FACT_ALPHA_1213"),
                "stale fact A leaked into rebuilt head"
            );
            assert!(
                !sys(4).contains("FACT_BETA_1213"),
                "stale fact B leaked into rebuilt head"
            );
            assert!(
                !calls[4].messages[1..]
                    .iter()
                    .any(|m| m.content.contains("FACT_BETA_1213")),
                "stale pinned tail note for B must be cleared on destructive rebuild"
            );
            (sys(4).to_string(), sys(5).to_string())
        };
        let cold_sid = rt.create_session().await;
        rt.write_memory_file("MEMORY.md", "- FACT_GAMMA_1213: port is 9009")
            .unwrap();
        let (cold_sys_c, cold_delta_c) = rt
            .session_system_prompt_and_memory_delta(&cold_sid, None)
            .await;
        assert!(cold_delta_c.is_none());
        assert_eq!(
            sys4_rebuilt, cold_sys_c,
            "rebuilt head must match fresh cold composition"
        );
        assert_ne!(
            sys5_cleared, sys4_rebuilt,
            "clearing MEMORY.md must rebuild message 0"
        );
        assert!(!sys5_cleared.contains("FACT_ALPHA_1213"));
        assert!(!sys5_cleared.contains("FACT_BETA_1213"));
        assert!(!sys5_cleared.contains("FACT_GAMMA_1213"));
    }
    #[tokio::test]
    async fn bm_prefix_reuse_invalidates_on_scope_and_user_soul_changes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(&dir, "native");
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let sid = rt.create_session().await;
        rt.write_memory_file("USER.md", "User prefers concise output.")
            .unwrap();
        let (sys_a, delta_a) = rt.session_system_prompt_and_memory_delta(&sid, None).await;
        assert!(delta_a.is_none());
        assert!(sys_a.contains("User prefers concise output."));
        rt.write_memory_file("USER.md", "User prefers detailed tables.")
            .unwrap();
        let (sys_b, delta_b) = rt.session_system_prompt_and_memory_delta(&sid, None).await;
        assert!(delta_b.is_none());
        assert!(!sys_b.contains("User prefers concise output."));
        assert!(sys_b.contains("User prefers detailed tables."));
        let scope: crate::scopes::ScopeDefinition = serde_json::from_value(json!({
            "name": "private-lab",
            "no_rsi_export": true
        }))
        .unwrap();
        let (sys_scoped, _) = rt
            .session_system_prompt_and_memory_delta(&sid, Some(&scope))
            .await;
        let (sys_unscoped_again, _) = rt.session_system_prompt_and_memory_delta(&sid, None).await;
        assert_eq!(sys_unscoped_again, sys_b);
        let (sys_scoped_2, _) = rt
            .session_system_prompt_and_memory_delta(&sid, Some(&scope))
            .await;
        assert_eq!(sys_scoped, sys_scoped_2);
    }
    #[test]
    fn phatic_greeting_classifier_matches_greetings_and_rejects_tasks() {
        for p in [
            "Hi",
            "hello!",
            "  Good   morning. ",
            "Thanks!",
            "thank you",
            "Hey Modesty!",
            "What\u{2019}s up?",
            "gn",
        ] {
            assert!(
                is_trivial_greeting_or_phatic(p),
                "expected phatic match for {p:?}"
            );
        }
        for p in [
            "",
            "yes",
            "ok",
            "nope",
            "go on",
            "do it",
            "fix that",
            "Hi, can you check the server?",
            "Thanks! Now run cargo test",
            "Hello\ncheck disk space",
        ] {
            assert!(
                !is_trivial_greeting_or_phatic(p),
                "must NOT classify task/follow-up as phatic: {p:?}"
            );
        }
    }
}
#[cfg(test)]
mod verification_telemetry_tests {
    use super::support::*;
    #[test]
    fn is_verification_command_accepts_all_real_repo_gates() {
        for cmd in [
            "cargo check",
            "cargo test",
            "cargo clippy --all-targets -- -D warnings",
            "cargo fmt --all -- --check",
            "cargo build --release",
            "cargo kani --offline",
            "python3 scripts/ci_local.py --offline",
            "./ci_local.py",
            "python3 scripts/verify_desktop.py --mode headless",
            "node desktop/check.mjs",
            "node --check desktop/app.js",
            "node --test desktop/tests/unit.test.mjs",
            "pytest -q",
            "python3 -m unittest discover",
            "python3 -m py_compile scripts/verify_desktop.py",
            "bash -n scripts/deploy_onyx.sh",
            "sh -n scripts/self_rebuild.sh",
            "tlc Model.tla",
            "npm test",
            "npm run check",
            "tsc --noEmit",
            "swift test",
            "go test ./...",
        ] {
            assert!(
                is_verification_command(cmd),
                "must recognize real verification command: {cmd}"
            );
        }
    }
    #[test]
    fn is_verification_command_rejects_reads_and_echoes() {
        for cmd in ["ls", "git status", "cat foo.rs", "echo cargo test"] {
            assert!(
                !is_verification_command(cmd),
                "must reject non-verification command: {cmd}"
            );
        }
    }
    #[test]
    fn is_verifiable_code_path_covers_code_ui_build_and_config() {
        for path in [
            "src/main.rs",
            "desktop/app.js",
            "desktop/style.css",
            "desktop/index.html",
            "scripts/ci_local.py",
            "scripts/deploy_onyx.sh",
            "Cargo.toml",
        ] {
            assert!(is_verifiable_code_path(path), "must be verifiable: {path}");
        }
    }
    #[test]
    fn is_verifiable_code_path_excludes_plain_notes_and_prose() {
        for path in [
            "notes.md",
            "scratch.txt",
            "run.log",
            "data.csv",
            "events.jsonl",
        ] {
            assert!(
                !is_verifiable_code_path(path),
                "plain prose must not demand verification: {path}"
            );
        }
    }
    #[test]
    fn is_verifiable_code_path_fails_safe_on_missing_or_unknown_paths() {
        assert!(is_verifiable_code_path(""));
        assert!(is_verifiable_code_path("   "));
        assert!(is_verifiable_code_path("README")); // no extension -> fail-safe
        assert!(is_verifiable_code_path("md")); // bare name without dot -> fail-safe
        assert!(is_verifiable_code_path("Cargo.lock"));
    }
}

#[cfg(test)]
mod image_fold_tests {
    use super::super::fast_paths::fold_earlier_in_turn_images;
    use crate::store::ChatMessage;

    fn msg(role: &str, content: &str, images: Option<Vec<String>>) -> ChatMessage {
        ChatMessage {
            role: role.to_string(),
            content: content.to_string(),
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images,
            tir_hops: None,
        }
    }

    #[test]
    fn folds_earlier_images_to_digest_and_keeps_newest_frame() {
        let mut msgs = vec![
            msg(
                "user",
                "look at this",
                Some(vec!["data:image/png;base64,AAA".into()]),
            ),
            msg("assistant", "seen", None),
            msg(
                "tool",
                "tool output",
                Some(vec!["data:image/png;base64,BBB".into()]),
            ),
        ];
        let folded = fold_earlier_in_turn_images(&mut msgs);
        assert_eq!(folded, 1);
        assert!(msgs[0].images.is_none(), "earlier image must be folded out");
        assert!(msgs[0].content.contains("[earlier image folded"));
        assert!(
            msgs[2].images.is_some(),
            "newest image frame must stay a real image"
        );
        assert!(!msgs[2].content.contains("folded"));
        // Idempotent: second pass finds nothing left to fold.
        assert_eq!(fold_earlier_in_turn_images(&mut msgs), 0);
    }

    #[test]
    fn leaves_single_or_image_free_history_untouched() {
        let mut single = vec![msg(
            "user",
            "one frame",
            Some(vec!["data:image/png;base64,AAA".into()]),
        )];
        assert_eq!(fold_earlier_in_turn_images(&mut single), 0);
        assert!(single[0].images.is_some());
        assert_eq!(single[0].content, "one frame");

        let mut none = vec![msg("user", "no frames", None)];
        assert_eq!(fold_earlier_in_turn_images(&mut none), 0);
        assert_eq!(none[0].content, "no frames");
    }
}
