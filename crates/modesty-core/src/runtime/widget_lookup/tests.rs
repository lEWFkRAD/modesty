use std::collections::VecDeque;

use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;

use super::*;
use crate::config::ModestyConfig;
use crate::events::StreamEvent;
use crate::llm::{BasaltStatus, BoxFuture, LlmTransport, ModelInfo, TurnCompletion};
use crate::tool_adapt::ModelProfile;

fn samples(raw: Value) -> Map<String, Value> {
    raw.as_object().unwrap().clone()
}

#[test]
fn only_values_of_the_right_form_are_taken() {
    let wanted = [
        ("n", "a"),
        ("s", "b"),
        ("l", "c"),
        ("gone", "d"),
        ("no", "e"),
    ];
    let forms = samples(json!({ "n": 3, "s": "7:09 AM", "l": [1, 2], "gone": "x", "no": 1 }));
    let answer = r#"Here it is:
```json
{"n": "1,240 steps", "s": "6:58 AM\nand more", "l": [3, "4", null], "gone": null, "no": "unknown", "extra": 5}
```"#;
    let got = values_in(answer, &wanted, &forms).unwrap();
    assert_eq!(
        got,
        vec![
            ("n".into(), "a".into(), json!(1240)),
            ("s".into(), "b".into(), json!("6:58 AM and more")),
            ("l".into(), "c".into(), json!([3, 4])),
        ]
    );
    assert!(values_in("I could not find it.", &wanted, &forms).is_none());
}

#[test]
fn the_last_morning_is_today_or_yesterday() {
    let at = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
    let local = |s: &str| {
        Local
            .from_local_datetime(&at(s))
            .earliest()
            .unwrap()
            .timestamp_millis()
    };
    assert_eq!(
        last_morning(at("2026-12-28 06:00")),
        local("2026-12-28 05:00")
    );
    assert_eq!(
        last_morning(at("2026-12-28 04:59")),
        local("2026-12-27 05:00")
    );
}

/// Gives the prepared answers and keeps which tools were offered with what was said.
#[derive(Default)]
struct Model {
    answers: Mutex<VecDeque<TurnCompletion>>,
    calls: Mutex<Vec<(Vec<String>, String)>>,
}

impl LlmTransport for Model {
    fn stream_chat_with_options<'a>(
        &'a self,
        _model: &'a str,
        _thinking: ThinkingLevel,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        opts: &'a BasaltRequestOptions,
        _tx: UnboundedSender<StreamEvent>,
    ) -> BoxFuture<'a, Result<TurnCompletion>> {
        assert!(opts.disable_tir);
        let offered = tools
            .iter()
            .filter_map(|t| Some(t.pointer("/function/name")?.as_str()?.to_string()))
            .collect();
        let said = messages.last().unwrap().content.clone();
        self.calls.lock().unwrap().push((offered, said));
        let answer = self.answers.lock().unwrap().pop_front();
        Box::pin(async move { answer.ok_or_else(|| anyhow!("no more answers")) })
    }

    fn fetch_models<'a>(&'a self, _fallback: &'a str) -> BoxFuture<'a, Vec<ModelInfo>> {
        Box::pin(async { Vec::new() })
    }

    fn fetch_status<'a>(&'a self) -> BoxFuture<'a, BasaltStatus> {
        Box::pin(async { BasaltStatus::default() })
    }

    fn model_profile(&self, model: &str) -> ModelProfile {
        ModelProfile::from_model_and_tir_mode(model, "kernel_merge")
    }
}

fn completion(content: &str, tool_calls: Vec<ToolCall>) -> TurnCompletion {
    TurnCompletion {
        content: content.to_string(),
        reasoning: String::new(),
        tool_calls,
        tir_hops: Vec::new(),
        kv_rollbacks: 0,
        kv_tokens_reclaimed: 0,
        kv_folds: 0,
        kv_tokens_saved: 0,
        prompt_tokens: 64,
        completion_tokens: 16,
        cached_prompt_tokens: 0,
        reasoning_tokens: 0,
        decode_tok_s: 80.0,
        decode_elapsed_s: 0.2,
        kiln_loop_passes: 0,
        barbatos_tir_hops: None,
        barbatos_loop_passes: None,
        kiln_overlay_id: None,
        kiln_loop_mode: None,
        finish_reason: Some("stop".to_string()),
    }
}

fn says(content: &str) -> TurnCompletion {
    completion(content, Vec::new())
}

fn calls(name: &str, arguments: Value) -> TurnCompletion {
    let call = ToolCall {
        id: "call_1".to_string(),
        name: name.to_string(),
        arguments: arguments.to_string(),
        extra_content: None,
    };
    completion("", vec![call])
}

const NOTES: &str = r#"```widget
{"name": "Letters", "values": {"wait": 2, "rain": "Yes"}, "every": "hour",
 "fill": {"wait": {"from": "mine", "what": "How many letters wait in letters.txt?"},
          "rain": {"from": "web", "what": "Does it rain in Boston tomorrow?"}},
 "body": [{"part": "text", "text": "{wait} letters. Rain: {rain}"}]}
```"#;

async fn made(dir: &std::path::Path) -> (Arc<ModestyRuntime>, WidgetRecord) {
    let config = ModestyConfig {
        data_dir: dir.join("data").to_string_lossy().to_string(),
        cwd: dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    std::fs::create_dir_all(dir.join("data")).unwrap();
    let vault = modesty_secrets::SecretVault::open_or_create_auto(dir.join("data"), None).unwrap();
    let rt = ModestyRuntime::init(config, vault).unwrap();
    let chat = rt.create_session().await;
    rt.sessions
        .append_message(&chat, &message("assistant", NOTES.to_string()))
        .await
        .unwrap();
    let id = rt.sessions.widgets().await.unwrap()[0].id.clone();
    let record = rt.sessions.widget(&id).await.unwrap().unwrap();
    (rt, record)
}

#[tokio::test]
async fn the_web_and_the_users_own_things_are_never_read_together() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("letters.txt"), "Letters waiting: 5\n").unwrap();
    let (rt, record) = made(dir.path()).await;
    let path = dir.path().join("letters.txt");
    let model = Arc::new(Model::default());
    model.answers.lock().unwrap().extend([
        // The web lookup tries to read a file as well.
        calls("read_file", json!({ "path": path })),
        says(r#"{"rain": "No", "wait": 99}"#),
        calls("read_file", json!({ "path": path })),
        says(r#"{"wait": 5}"#),
    ]);
    rt.basalt.set_transport_override(Some(model.clone()));

    rt.look_up_widget(&record).await;

    let calls = std::mem::take(&mut *model.calls.lock().unwrap());
    assert_eq!(calls.len(), 4);
    assert!(calls[0].1.contains("rain in Boston") && !calls[0].1.contains("letters.txt"));
    assert_eq!(calls[0].0, ["web_search", "web_fetch"]);
    assert_eq!(calls[1].1, "There is no such tool here.");
    assert!(!calls[2].0.iter().any(|t| WEB_TOOLS.contains(&t.as_str())));
    assert!(calls[2].0.contains(&"read_file".to_string()));
    assert!(calls[3].1.contains("Letters waiting: 5"), "{}", calls[3].1);

    let record = rt.sessions.widget(&record.id).await.unwrap().unwrap();
    let (values, missing) = record.values(Local::now().date_naive());
    // The web lookup had no say in the other value.
    assert_eq!(
        (&values["wait"], &values["rain"]),
        (&json!(5), &json!("No"))
    );
    assert!(missing.is_empty() && record.state.fails == 0);
    assert!(!is_due(&record, Local::now(), false));
    let later = Local::now() + chrono::Duration::minutes(61);
    assert!(is_due(&record, later, false));
    assert!(!is_due(&record, later, true), "a paid model waits longer");
}

#[tokio::test]
async fn a_lookup_that_fails_is_tried_again_later() {
    let dir = tempfile::tempdir().unwrap();
    let (rt, record) = made(dir.path()).await;
    let model = Arc::new(Model::default());
    model
        .answers
        .lock()
        .unwrap()
        .extend([says("I do not know."), says(r#"{"wait": 5}"#)]);
    rt.basalt.set_transport_override(Some(model));
    assert!(is_due(&record, Local::now(), false));

    rt.look_up_widget(&record).await;

    let record = rt.sessions.widget(&record.id).await.unwrap().unwrap();
    let (values, missing) = record.values(Local::now().date_naive());
    assert_eq!(values["wait"], 5);
    assert!(missing.contains("rain"));
    let after = |minutes| Local::now() + chrono::Duration::minutes(minutes);
    assert!(!is_due(&record, after(1), false) && is_due(&record, after(3), false));
}
