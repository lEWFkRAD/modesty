//! Whole projects with a model that plays every part.

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use modesty_peer::{ProjectChange, ProjectTodo};
use modesty_secrets::SecretVault;
use serde_json::{json, Value};
use tokio::sync::{mpsc::UnboundedSender, Barrier};

use super::*;
use crate::config::{ModelInfo, ThinkingLevel};
use crate::events::{BasaltStatus, StreamEvent};
use crate::llm::{BasaltRequestOptions, BoxFuture, LlmTransport, ToolCall, TurnCompletion};
use crate::store::ChatMessage;
use crate::tool_adapt::ModelProfile;

/// What the model does when it is its turn.
enum Act {
    Say(String),
    Use(&'static str, Value),
    /// Thinks until somebody stops it.
    Hang,
    /// Waits until another helper is here too, then says it.
    Meet(Arc<Barrier>, String),
}

fn say(text: &str) -> Act {
    Act::Say(text.to_string())
}

/// What the model has in front of it: who it is, and what it was told and did since.
struct Seen {
    first: String,
    last: String,
    all: String,
    tools: Vec<String>,
    /// How often it answered in this conversation already.
    turns: usize,
}

impl Seen {
    fn plans(&self) -> bool {
        self.first.contains("Make a plan for this project")
    }
    fn checks(&self) -> bool {
        self.first.contains("Check the work of another helper")
    }
    fn works_on(&self, title: &str) -> bool {
        self.first.contains(&format!("Your step: {title}\n"))
    }
}

type Play = dyn Fn(&Seen) -> Act + Send + Sync;

struct Cast {
    play: Box<Play>,
    seen: Mutex<Vec<Seen>>,
}

impl LlmTransport for Cast {
    fn stream_chat_with_options<'a>(
        &'a self,
        _model: &'a str,
        _thinking: ThinkingLevel,
        messages: &'a [ChatMessage],
        tools: &'a [Value],
        _opts: &'a BasaltRequestOptions,
        _tx: UnboundedSender<StreamEvent>,
    ) -> BoxFuture<'a, Result<TurnCompletion>> {
        let told: Vec<&ChatMessage> = messages.iter().filter(|m| m.role != "system").collect();
        let seen = Seen {
            first: told.first().map(|m| m.content.clone()).unwrap_or_default(),
            last: told.last().map(|m| m.content.clone()).unwrap_or_default(),
            all: told
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            tools: tools
                .iter()
                .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
                .map(str::to_string)
                .collect(),
            turns: told.iter().filter(|m| m.role == "assistant").count(),
        };
        let act = (self.play)(&seen);
        self.seen.lock().unwrap().push(seen);
        Box::pin(async move {
            let (content, tool_calls) = match act {
                Act::Say(text) => (text, Vec::new()),
                Act::Use(name, args) => (
                    String::new(),
                    vec![ToolCall {
                        id: format!("call_{}", uuid::Uuid::new_v4().simple()),
                        name: name.to_string(),
                        arguments: args.to_string(),
                        extra_content: None,
                    }],
                ),
                Act::Hang => std::future::pending().await,
                Act::Meet(place, text) => {
                    tokio::time::timeout(Duration::from_secs(10), place.wait())
                        .await
                        .expect("the other helper never came");
                    (text, Vec::new())
                }
            };
            Ok(TurnCompletion {
                content,
                reasoning: String::new(),
                tool_calls,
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
                barbatos_tir_hops: None,
                barbatos_loop_passes: None,
                kiln_overlay_id: None,
                kiln_loop_mode: None,
                finish_reason: Some("stop".to_string()),
            })
        })
    }
    fn fetch_models<'a>(&'a self, _fallback: &'a str) -> BoxFuture<'a, Vec<ModelInfo>> {
        Box::pin(async { Vec::new() })
    }
    fn fetch_status<'a>(&'a self) -> BoxFuture<'a, BasaltStatus> {
        Box::pin(async { BasaltStatus::default() })
    }
    fn model_profile(&self, model: &str) -> ModelProfile {
        ModelProfile::from_model_and_tir_mode(model, "off")
    }
}

struct World {
    rt: Arc<ModestyRuntime>,
    cast: Arc<Cast>,
    runner: tokio::task::JoinHandle<()>,
    project: String,
    dir: tempfile::TempDir,
}

impl Drop for World {
    fn drop(&mut self) {
        self.runner.abort();
    }
}

fn config(dir: &Path) -> ModestyConfig {
    ModestyConfig {
        data_dir: dir.join("data").to_string_lossy().into_owned(),
        cwd: dir.to_string_lossy().into_owned(),
        tir_mode: "off".to_string(),
        auto_approve: true,
        ..Default::default()
    }
}

fn start(
    dir: &Path,
    play: impl Fn(&Seen) -> Act + Send + Sync + 'static,
) -> (Arc<ModestyRuntime>, Arc<Cast>) {
    let rt = ModestyRuntime::init(config(dir), SecretVault::in_memory()).unwrap();
    let cast = Arc::new(Cast {
        play: Box::new(play),
        seen: Mutex::default(),
    });
    rt.basalt.set_transport_override(Some(cast.clone()));
    (rt, cast)
}

impl World {
    async fn new(play: impl Fn(&Seen) -> Act + Send + Sync + 'static) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::create_dir_all(dir.path().join("shop")).unwrap();
        let (rt, cast) = start(dir.path(), play);
        let project = rt.new_project("Our shop").unwrap();
        let runner = tokio::spawn(run(Arc::clone(&rt)));
        Self {
            rt,
            cast,
            runner,
            project,
            dir,
        }
    }

    fn folder(&self) -> PathBuf {
        self.dir.path().join("shop")
    }

    async fn begin(&self, goal: &str, check: &str, goes_on: bool) {
        let new = NewWork {
            goal: goal.to_string(),
            folder: self.folder().to_string_lossy().into_owned(),
            check: check.to_string(),
            goes_on,
        };
        begin(&self.rt, &self.project, new).await.unwrap();
    }

    async fn work(&self) -> Work {
        let work = self.rt.sessions.project_work(&self.project).await.unwrap();
        work.unwrap()
    }

    async fn steps(&self) -> Vec<Step> {
        self.rt.sessions.project_steps(&self.project).await.unwrap()
    }

    async fn step(&self, title: &str) -> Step {
        let steps = self.steps().await;
        steps.into_iter().find(|s| s.title == title).unwrap()
    }

    fn todos(&self) -> Vec<ProjectTodo> {
        let (_, store) = open(&self.rt).unwrap();
        store.project_todos(&self.project).unwrap()
    }

    fn add_todo(&self, todo: &str, text: &str) {
        let what = ProjectChange::TodoAdd {
            todo: todo.to_string(),
            text: text.to_string(),
            who: None,
        };
        crate::projects::change(&self.rt, &self.project, what, false).unwrap();
    }

    async fn until(&self, state: WorkState) {
        let steps = || async {
            let steps = self.steps().await;
            let line = |s: &Step| format!("{} {:?} {}", s.title, s.state, s.problem);
            steps.iter().map(line).collect::<Vec<_>>()
        };
        for _ in 0..400 {
            let now = self.work().await;
            if now.state == state {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let now = self.work().await;
        panic!(
            "never {state:?}: {:?} \"{}\" {:?}",
            now.state,
            now.note,
            steps().await
        );
    }

    /// Waits until the helper of a step was asked something that ends like this.
    async fn until_seen(&self, what: impl Fn(&Seen) -> bool) {
        for _ in 0..400 {
            if self.cast.seen.lock().unwrap().iter().any(&what) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the model never saw it");
    }

    fn count(&self, what: impl Fn(&Seen) -> bool) -> usize {
        self.cast
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| what(s))
            .count()
    }
}

/// The id of a to-do that a person wrote.
const TODO: &str = "0123456789abcdef0123456789abcdef";
const ONE_STEP: &str = "STEP 1: Write the page\nNEEDS: none\nKIND: change\nDO: Make page.txt.";

fn sh(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=Owner", "-c", "user.email=o@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn a_path_from_windows_is_shown_as_people_write_it() {
    let plain = |p: &str| super::plain(p.into()).to_string_lossy().into_owned();
    assert_eq!(plain(r"\\?\C:\Users\Ann\shop"), r"C:\Users\Ann\shop");
    // A folder on a server has another form, and stays.
    assert_eq!(plain(r"\\?\UNC\server\shop"), r"\\?\UNC\server\shop");
    assert_eq!(plain("/home/ann/shop"), "/home/ann/shop");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_goal_becomes_steps_that_run_side_by_side_and_build_on_each_other() {
    let both = Arc::new(Barrier::new(2));
    let w = World::new(move |s| {
        if s.plans() {
            return say(
                "STEP 1: Find the prices\nNEEDS: none\nKIND: look\nDO: Read them.\n\
                 STEP 2: Find the colour\nNEEDS: none\nKIND: look\nDO: Read it.\n\
                 STEP 3: Write the page\nNEEDS: 1, 2\nKIND: change\nDO: Make page.txt.",
            );
        }
        if s.checks() {
            return say("PASS");
        }
        if s.works_on("Find the prices") {
            return Act::Meet(both.clone(), "Tea costs 4.\nDONE".into());
        }
        if s.works_on("Find the colour") {
            return Act::Meet(both.clone(), "It is green.\nDONE".into());
        }
        match s.turns {
            0 => Act::Use(
                "write_file",
                json!({"path": "page.txt", "content": "Tea 4, green"}),
            ),
            _ => say("Wrote page.txt.\nDONE"),
        }
    })
    .await;
    w.begin("A page with our prices", "", false).await;
    w.until(WorkState::Planned).await;
    assert!(w.todos().is_empty(), "nobody said go yet");
    assert_eq!(w.count(|s| s.first.contains("You do one step")), 0);

    go(&w.rt, &w.project).await.unwrap();
    w.until(WorkState::Finished).await;
    assert_eq!(
        std::fs::read_to_string(w.folder().join("page.txt")).unwrap(),
        "Tea 4, green"
    );
    let todos = w.todos();
    assert_eq!(todos.len(), 3);
    assert!(todos.iter().all(|t| t.done && t.who.is_none()), "{todos:?}");
    let steps = w.steps().await;
    assert_eq!(steps[2].result, "Wrote page.txt.");
    assert_eq!(w.count(Seen::checks), 3, "every step is checked");

    {
        let seen = w.cast.seen.lock().unwrap();
        let writer = seen.iter().find(|s| s.works_on("Write the page")).unwrap();
        for part in ["A page with our prices", "Tea costs 4.", "It is green."] {
            assert!(writer.first.contains(part), "{part}: {}", writer.first);
        }
        assert!(writer.tools.iter().any(|t| t == "project_note"));
        let looker = seen.iter().find(|s| s.works_on("Find the prices")).unwrap();
        for tool in ["write_file", "edit_file", "terminal"] {
            assert!(!looker.tools.iter().any(|t| t == tool), "{tool}");
        }
    }

    let shown = view(&w.rt, &w.project).await.unwrap();
    assert_eq!(
        (&shown["state"], &shown["done"], &shown["all"]),
        (&json!("finished"), &json!(3), &json!(3))
    );
    assert_eq!(
        shown["steps"][2]["needs"],
        json!(["Find the prices", "Find the colour"])
    );
    assert_eq!(shown["can_take_over"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_comes_back_from_the_check_to_the_same_helper() {
    let w = World::new(|s| {
        if s.plans() {
            return say(ONE_STEP);
        }
        if s.checks() {
            return say(match s.first.contains("with tea") {
                true => "PASS\nIt is there.",
                false => "FAIL: the tea is missing",
            });
        }
        say(match s.turns {
            0 => "Wrote it.\nDONE",
            _ => "Wrote it with tea.\nDONE",
        })
    })
    .await;
    w.begin("A page", "", true).await;
    w.until(WorkState::Finished).await;
    let step = w.step("Write the page").await;
    assert_eq!(
        (step.tries, step.result.as_str()),
        (1, "Wrote it with tea.")
    );
    let second = |s: &Seen| s.works_on("Write the page") && s.turns == 1;
    assert_eq!(w.count(second), 1);
    w.until_seen(|s| second(s) && s.last.contains("the tea is missing"))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_that_never_passes_waits_for_the_owner() {
    let w = World::new(|s| {
        if s.plans() {
            return say(ONE_STEP);
        }
        say(match s.checks() {
            true => "FAIL: still wrong",
            false => "I tried.\nDONE",
        })
    })
    .await;
    w.begin("A page", "", true).await;
    w.until(WorkState::NeedsYou).await;
    let step = w.step("Write the page").await;
    assert_eq!((step.state, step.tries), (StepState::Stuck, 4));
    assert!(step.problem.contains("still wrong"), "{}", step.problem);
    assert!(w.todos().iter().all(|t| !t.done));

    skip(&w.rt, &w.project, &step.id).await.unwrap();
    w.until(WorkState::Finished).await;
    assert!(w.todos().iter().all(|t| t.done));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_goes_to_the_owner_and_the_answer_back_to_the_helper() {
    let w = World::new(|s| {
        if s.plans() {
            return say(&format!(
                "{ONE_STEP}\nSTEP 2: Print it\nNEEDS: 1\nKIND: look\nDO: x"
            ));
        }
        if s.checks() {
            return say("PASS");
        }
        if s.works_on("Print it") || s.last.contains("Blue, please") {
            return say("Made it blue.\nDONE");
        }
        say("BLOCKED: which colour?")
    })
    .await;
    w.begin("A page", "", true).await;
    w.until(WorkState::NeedsYou).await;
    let step = w.step("Write the page").await;
    assert_eq!(step.problem, "which colour?");
    let now = standings(&w.rt).await.unwrap().remove(0);
    let asked = Some(("Write the page".to_string(), "which colour?".to_string()));
    let question = now.question.map(|q| (q.title, q.problem));
    assert_eq!((now.done, now.all, question), (0, 2, asked));
    assert_eq!(w.step("Print it").await.state, StepState::Waiting);
    // The chat that holds the helpers is no chat of the owner.
    let chats = w.rt.sessions.list_sessions().await.unwrap();
    let inner = w.work().await.session_id;
    assert!(chats.iter().all(|c| c.id != inner));

    try_again(&w.rt, &w.project, &step.id, "Blue, please")
        .await
        .unwrap();
    w.until(WorkState::Finished).await;
    let after = w.step("Write the page").await;
    assert_eq!(after.helper, step.helper, "it knows what it did before");
    assert!(try_again(&w.rt, &w.project, &step.id, "").await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_helper_that_did_not_finish_is_told_to_go_on() {
    let w = World::new(|s| {
        if s.plans() {
            return say(ONE_STEP);
        }
        if s.checks() {
            return say("PASS");
        }
        match s.turns {
            0 => say("I looked around."),
            1 => say("Half of it.\nNOT DONE: the prices"),
            _ => say("All of it.\nDONE"),
        }
    })
    .await;
    w.begin("A page", "", true).await;
    w.until(WorkState::Finished).await;
    w.until_seen(|s| s.turns == 2 && s.last.contains("the prices"))
        .await;
    assert_eq!(w.count(Seen::checks), 1, "only what is said to be done");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_stops_the_helpers_and_they_go_on_where_they_were() {
    let w = World::new(|s| {
        if s.plans() {
            return say(ONE_STEP);
        }
        if s.checks() {
            return say("PASS");
        }
        if s.last.contains("You were stopped") {
            return say("Finished it.\nDONE");
        }
        match s.turns {
            0 => Act::Use("write_file", json!({"path": "half.txt", "content": "half"})),
            _ => Act::Hang,
        }
    })
    .await;
    w.begin("A page", "", true).await;
    w.until_seen(|s| s.works_on("Write the page") && s.turns == 1)
        .await;
    pause(&w.rt, &w.project).await.unwrap();
    // Going on right away must not start it twice.
    go(&w.rt, &w.project).await.unwrap();
    w.until(WorkState::Finished).await;
    assert_eq!(w.rt.subagents.active_count().await, 0);
    let helpers = |s: &Seen| s.works_on("Write the page") && s.turns == 0;
    assert_eq!(
        w.count(helpers),
        1,
        "one helper from the first to the last word"
    );
    assert!(pause(&w.rt, &w.project).await.is_err(), "it does not run");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_during_the_check_is_no_problem_of_the_step() {
    let w = World::new(|s| {
        if s.plans() {
            return say(ONE_STEP);
        }
        match s.checks() {
            true => Act::Hang,
            false => say("Wrote it.\nDONE"),
        }
    })
    .await;
    w.begin("A page", "", true).await;
    w.until_seen(Seen::checks).await;
    pause(&w.rt, &w.project).await.unwrap();
    for _ in 0..200 {
        if w.step("Write the page").await.state == StepState::Waiting {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let step = w.step("Write the page").await;
    assert_eq!(
        (step.state, step.problem.as_str()),
        (StepState::Waiting, "")
    );
    assert_eq!(w.work().await.state, WorkState::Paused);
}

#[tokio::test(flavor = "multi_thread")]
async fn work_goes_on_after_a_restart() {
    let play = |s: &Seen| {
        if s.plans() {
            return say(ONE_STEP);
        }
        if s.checks() {
            return say("PASS");
        }
        if s.last.contains("You were stopped") {
            return say(match s.all.contains("Make page.txt.") {
                true => "Finished it.\nDONE",
                false => "BLOCKED: I forgot everything",
            });
        }
        Act::Hang
    };
    let w = World::new(play).await;
    w.begin("A page", "", true).await;
    w.until_seen(|s| s.works_on("Write the page")).await;
    // What a killed program leaves behind: no task, and a step that says a helper works on it.
    pause(&w.rt, &w.project).await.unwrap();
    run::settle(&w.rt, &w.project).await.unwrap();
    w.runner.abort();
    let mut step = w.step("Write the page").await;
    step.state = StepState::Working;
    w.rt.sessions.save_project_step(&step).await.unwrap();
    let from = &[WorkState::Paused];
    w.rt.sessions
        .move_project_work(&w.project, from, WorkState::Working, "")
        .await
        .unwrap();

    let (again, _cast) = start(w.dir.path(), play);
    let runner = tokio::spawn(run(Arc::clone(&again)));
    // The program before it still runs, so this one keeps its hands off.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(w.work().await.state, WorkState::Working);
    assert_eq!(w.step("Write the page").await.state, StepState::Working);
    runner.abort();
    drop(again);

    let runner = tokio::spawn(run(Arc::clone(&w.rt)));
    w.until(WorkState::Finished).await;
    runner.abort();
    let done = w.step("Write the page").await;
    assert_eq!(
        (done.helper, done.result),
        (step.helper, "Finished it.".into())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn what_one_helper_finds_out_reaches_the_ones_that_work_now_and_later() {
    let w = World::new(|s| {
        if s.plans() {
            return say("STEP 1: Pick the colour\nNEEDS: none\nKIND: look\nDO: x\n\
                 STEP 2: Paint the door\nNEEDS: none\nKIND: look\nDO: x\n\
                 STEP 3: Paint the wall\nNEEDS: 2\nKIND: look\nDO: x");
        }
        if s.checks() {
            return say("PASS");
        }
        if s.works_on("Pick the colour") {
            return match s.turns {
                0 => Act::Use("project_note", json!({"text": "The colour is #1f6f4a"})),
                _ => say("Picked.\nDONE"),
            };
        }
        if s.all.contains("The colour is #1f6f4a") {
            return say("Painted.\nDONE");
        }
        match s.works_on("Paint the wall") {
            true => say("BLOCKED: nobody told me the colour"),
            // It works on, and the note comes in between.
            false => {
                std::thread::sleep(Duration::from_millis(60));
                Act::Use(
                    "list_dir",
                    json!({"path": format!("./{}", "./".repeat(s.turns))}),
                )
            }
        }
    })
    .await;
    w.begin("Paint the house", "", true).await;
    w.until(WorkState::Finished).await;
    let shown = view(&w.rt, &w.project).await.unwrap();
    assert_eq!(shown["notes"][0]["from"], "Pick the colour");
    assert_eq!(shown["notes"].as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_note_from_the_time_a_step_stood_still_is_heard_when_it_goes_on() {
    let w = World::new(|s| {
        if s.plans() {
            return say(ONE_STEP);
        }
        if s.checks() {
            return say("PASS");
        }
        if s.all.contains("From the owner: The colour is green") {
            return say("Painted it.\nDONE");
        }
        if s.last.contains("BLOCKED") && !s.all.contains("The owner says: Go on") {
            return say("BLOCKED: which colour?");
        }
        std::thread::sleep(Duration::from_millis(30));
        Act::Use(
            "list_dir",
            json!({"path": format!("./{}", "./".repeat(s.turns))}),
        )
    })
    .await;
    w.begin("A page", "", true).await;
    w.until(WorkState::NeedsYou).await;
    w.rt.sessions
        .add_work_note(&w.project, "", "The colour is green")
        .await
        .unwrap();
    let step = w.step("Write the page").await;
    try_again(&w.rt, &w.project, &step.id, "Go on")
        .await
        .unwrap();
    w.until(WorkState::Finished).await;
    let heard = |s: &Seen| s.last.contains("For your information") && s.last.contains("green");
    assert!(w.count(heard) <= 1, "told once");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_to_do_starts_nothing_until_the_owner_hands_over_what_they_read() {
    let w = World::new(|s| match s.checks() {
        true => say("PASS"),
        false => say("Did it.\nDONE"),
    })
    .await;
    w.add_todo(TODO, "Order the sink");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(w.cast.seen.lock().unwrap().is_empty());
    assert_eq!(view(&w.rt, &w.project).await.unwrap(), Value::Null);

    // Somebody changed it after the owner saw it.
    let changed = take_todo(&w.rt, &w.project, TODO, "Order the tap").await;
    assert!(changed.unwrap_err().to_string().contains("Read it again"));
    assert!(w.cast.seen.lock().unwrap().is_empty());

    // Its own folder would be in the home of whoever runs the test.
    w.begin("A kitchen", "", false).await;
    let from = &[WorkState::Planning, WorkState::Planned, WorkState::NeedsYou];
    w.until(WorkState::NeedsYou).await;
    w.rt.sessions
        .move_project_work(&w.project, from, WorkState::Finished, "")
        .await
        .unwrap();
    take_todo(&w.rt, &w.project, TODO, "Order the sink")
        .await
        .unwrap();
    w.until(WorkState::Finished).await;
    assert!(w.todos()[0].done);
    assert_eq!(w.todos().len(), 1, "it is the same to-do");
    assert_eq!(w.count(|s| s.works_on("Order the sink")), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_goal_takes_the_steps_of_the_old_plan_off_the_list() {
    let w = World::new(|s| {
        if s.plans() {
            return say(match s.first.contains("Goal: A shed") {
                true => "STEP 1: Build the shed\nNEEDS: none\nKIND: change\nDO: x",
                false => {
                    "STEP 1: Dig\nNEEDS: none\nKIND: change\nDO: x\n\
                     STEP 2: Plant\nNEEDS: 1\nKIND: change\nDO: x"
                }
            });
        }
        if s.checks() {
            return say("PASS");
        }
        say(match s.works_on("Plant") {
            true => "BLOCKED: what?",
            false => "Did it.\nDONE",
        })
    })
    .await;
    w.begin("A garden", "", true).await;
    w.until(WorkState::NeedsYou).await;
    w.begin("A shed", "", true).await;
    w.until(WorkState::Finished).await;
    let titles: Vec<String> = w.steps().await.into_iter().map(|s| s.title).collect();
    assert_eq!(titles, ["Dig", "Build the shed"]);
    let texts: Vec<String> = w.todos().into_iter().map(|t| t.text).collect();
    assert_eq!(texts, ["Dig", "Build the shed"]);
    assert_eq!(w.steps().await[1].pos, 3, "a number is never used twice");
}

/// Fails until a file ok-* is there. In PowerShell `ls ok-*` finds nothing and still passes.
const OK_FILES: &str = if cfg!(windows) {
    "if (-not (Test-Path ok-*)) { exit 1 }"
} else {
    "ls ok-*"
};

#[tokio::test(flavor = "multi_thread")]
async fn in_a_repository_every_helper_has_a_copy_and_the_owner_takes_the_result_over() {
    let both = Arc::new(Barrier::new(2));
    let w = World::new(move |s| {
        if s.plans() {
            return say("STEP 1: Write a\nNEEDS: none\nKIND: change\nDO: a.txt\n\
                 STEP 2: Write b\nNEEDS: none\nKIND: change\nDO: b.txt");
        }
        if s.checks() {
            return say(match s.first.contains("+text of") {
                true => "PASS",
                false => "FAIL: I see no changes",
            });
        }
        let name = if s.works_on("Write a") { "a" } else { "b" };
        match s.turns {
            0 => Act::Use(
                "write_file",
                json!({"path": format!("{name}.txt"), "content": format!("text of {name}\n")}),
            ),
            1 => Act::Meet(both.clone(), "Wrote it.\nDONE".into()),
            // The command for the check said that this is missing.
            2 => Act::Use(
                "write_file",
                json!({"path": format!("ok-{name}"), "content": "ok"}),
            ),
            _ => say("Now with ok.\nDONE"),
        }
    })
    .await;
    let shop = w.folder();
    sh(&shop, &["init", "-q", "-b", "main"]);
    std::fs::write(shop.join("readme"), "shop\n").unwrap();
    sh(&shop, &["add", "-A"]);
    sh(&shop, &["commit", "-qm", "first"]);

    w.begin("Two files", OK_FILES, true).await;
    assert!(!w.work().await.folder.starts_with(r"\\?\"));
    w.until(WorkState::Finished).await;
    for step in w.steps().await {
        assert_eq!((step.tries, step.files.len()), (1, 2), "{step:?}");
    }
    w.until_seen(|s| s.turns == 2 && s.last.contains(OK_FILES))
        .await;
    // Who plans and who checks know the command too, or they ask for something that can not pass it.
    let knows = |s: &Seen| s.first.contains(OK_FILES);
    assert_eq!(w.count(|s| s.plans() && knows(s)), 1);
    assert_eq!(w.count(|s| s.checks() && !knows(s)), 0);
    // Nothing happened in the folder of the owner so far, and no copy is left.
    assert_eq!(sh(&shop, &["status", "--porcelain"]), "");
    assert!(!shop.join("a.txt").exists());
    assert_eq!(sh(&shop, &["worktree", "list"]).lines().count(), 1);
    assert!(!w.dir.path().join("shop-modesty").exists());
    let shown = view(&w.rt, &w.project).await.unwrap();
    assert_eq!(shown["can_take_over"], true);

    take_over(&w.rt, &w.project).await.unwrap();
    for file in ["a.txt", "b.txt", "ok-a", "ok-b"] {
        assert!(shop.join(file).exists(), "{file}");
    }
    let shown = view(&w.rt, &w.project).await.unwrap();
    assert_eq!(shown["can_take_over"], false);
    assert_eq!(shown["state"], "finished");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_would_have_to_ask_the_owner_is_said_before_a_helper_starts() {
    let w = World::new(|s| {
        if s.plans() {
            return say(match s.first.contains("Goal: Only look") {
                true => "STEP 1: Look\nNEEDS: none\nKIND: look\nDO: x",
                false => ONE_STEP,
            });
        }
        say(match s.checks() {
            true => "PASS",
            false => "Did it.\nDONE",
        })
    })
    .await;
    // Outside of the folders for scratch files, where a delete asks. It is not there.
    w.begin("A page", "rm -rf /no-such-place/keep", true).await;
    w.until(WorkState::Planned).await;
    for _ in 0..100 {
        if !w.work().await.note.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let note = w.work().await.note;
    assert!(note.contains("no-such-place"), "{note}");
    assert!(go(&w.rt, &w.project).await.is_err());

    w.rt.effects.set_auto_approve(false);
    w.begin("A page", "", true).await;
    w.until(WorkState::Planned).await;
    let said = go(&w.rt, &w.project).await.unwrap_err().to_string();
    assert!(said.contains("asks before it writes"), "{said}");
    assert_eq!(w.count(|s| s.first.contains("You do one step")), 0);

    // To look around needs no permission.
    w.begin("Only look", "", true).await;
    w.until(WorkState::Finished).await;

    // It can start as soon as the owner allows it.
    w.begin("A page", "", false).await;
    w.until(WorkState::Planned).await;
    w.rt.effects.set_auto_approve(true);
    go(&w.rt, &w.project).await.unwrap();
    w.until(WorkState::Finished).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_a_project_stops_its_work() {
    let w = World::new(|s| match s.plans() {
        true => say(ONE_STEP),
        false => Act::Hang,
    })
    .await;
    w.begin("A page", "", true).await;
    w.until_seen(|s| s.works_on("Write the page")).await;
    {
        let (me, store) = open(&w.rt).unwrap();
        assert!(store.leave_project(&me, &w.project).unwrap());
    }
    w.until(WorkState::Paused).await;
    run::settle(&w.rt, &w.project).await.unwrap();
    assert_eq!(w.rt.subagents.active_count().await, 0);
    assert!(go(&w.rt, &w.project).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_with_modestys_own_files_is_refused() {
    let w = World::new(|_| Act::Hang).await;
    let data = w.dir.path().join("data");
    std::fs::create_dir_all(data.join("inside")).unwrap();
    for folder in [
        data.clone(),
        data.join("inside"),
        w.dir.path().to_path_buf(),
    ] {
        let new = NewWork {
            goal: "x".into(),
            folder: folder.to_string_lossy().into_owned(),
            ..NewWork::default()
        };
        let said = begin(&w.rt, &w.project, new).await.unwrap_err().to_string();
        assert!(said.contains("its own files"), "{folder:?}: {said}");
    }
    for (goal, folder) in [("", "/tmp"), ("x", "shop"), ("x", "/there/is/nothing")] {
        let new = NewWork {
            goal: goal.into(),
            folder: folder.into(),
            ..NewWork::default()
        };
        assert!(begin(&w.rt, &w.project, new).await.is_err(), "{folder}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn where_several_people_share_one_modesty_there_is_no_work_in_projects() {
    let dir = tempfile::tempdir().unwrap();
    for off in ["other_work", "project_work"] {
        let mut cfg = config(&dir.path().join(off));
        match off {
            "other_work" => cfg.other_work_enabled = false,
            _ => cfg.project_work_enabled = false,
        }
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let project = rt.new_project("Our shop").unwrap();
        let new = NewWork {
            goal: "x".into(),
            ..NewWork::default()
        };
        assert!(begin(&rt, &project, new).await.is_err(), "{off}");
        assert_eq!(view(&rt, &project).await.unwrap(), Value::Null);
        assert!(standings(&rt).await.unwrap().is_empty());
        // It ends at once instead of looking for work.
        tokio::time::timeout(Duration::from_secs(2), run(Arc::clone(&rt)))
            .await
            .unwrap();
        let chat = rt.create_session().await;
        rt.sessions
            .begin_turn_activity(&chat, Some("x".into()), true)
            .await
            .unwrap();
        let list = json!({"action": "list"});
        let said = rt.project_tool(&chat, &list, None).await.unwrap();
        assert!(said.contains("not available"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owners_chat_starts_a_project_and_answers_its_question() {
    let w = World::new(|s| {
        if s.plans() {
            return say(ONE_STEP);
        }
        if s.checks() {
            return say("PASS");
        }
        say(match s.last.contains("In green") {
            true => "Wrote it.\nDONE",
            false => "BLOCKED: which colour?",
        })
    })
    .await;
    let chat = w.rt.create_session().await;
    let ask = |args: Value| {
        let (rt, chat) = (Arc::clone(&w.rt), chat.clone());
        async move { rt.project_tool(&chat, &args, None).await }
    };
    // Not from a chat that somebody else writes in, such as a messenger.
    assert!(ask(json!({"action": "list"}))
        .await
        .unwrap()
        .contains("not available"));
    w.rt.sessions
        .begin_turn_activity(&chat, Some("x".into()), true)
        .await
        .unwrap();
    w.add_todo(TODO, "WORDS_OF_SOMEBODY_ELSE");
    let folder = w.folder().to_string_lossy().into_owned();
    ask(json!({"action": "start", "project": "Our shop", "goal": "A page", "folder": folder, "go": true}))
        .await
        .unwrap();
    w.until(WorkState::NeedsYou).await;
    let read = ask(json!({"action": "read", "project": "our shop"}))
        .await
        .unwrap();
    assert!(read.contains("Needs the user: which colour?"), "{read}");
    assert!(!read.contains("WORDS_OF_SOMEBODY_ELSE"), "{read}");
    ask(json!({"action": "answer", "project": "Our shop", "text": "In green"}))
        .await
        .unwrap();
    w.until(WorkState::Finished).await;
    assert_eq!(w.count(|s| s.all.contains("WORDS_OF_SOMEBODY_ELSE")), 0);
    let list = ask(json!({"action": "list"})).await.unwrap();
    assert!(list.contains("Our shop: finished, 1 of 1"), "{list}");
    for wrong in [
        json!({"action": "read", "project": "Nothing like it"}),
        json!({"action": "start", "project": "New one"}),
        json!({"action": "dance", "project": "Our shop"}),
    ] {
        assert!(ask(wrong.clone()).await.is_err(), "{wrong}");
    }
}
