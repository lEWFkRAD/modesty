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
    use crate::events::BasaltStatus;
    use crate::llm::{BoxFuture, LlmError, LlmTransport, TurnCompletion};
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
            assistant_count, 1,
            "exactly one assistant message may be persisted, got history: {history:?}"
        );
        let tool_count = history.iter().filter(|m| m.role == "tool").count();
        assert_eq!(tool_count, 1, "loop_track must execute exactly once");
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
