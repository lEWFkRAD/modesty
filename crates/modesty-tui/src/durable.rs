//! Standalone text jobs. Separate journal so ordinary jobs tick cannot claim
//! our Noop envelope. No chat history, tools, approvals or shell execution.
use anyhow::{ensure, Result};
use modesty_core::{jobs::*, BasaltClient, BasaltRequestOptions, ChatMessage, ModestyConfig};
use std::{
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

const HELP:&str="/jobs run SECONDS PROMPT | queue SECONDS PROMPT | start ID | status ID | attach ID | morning | list (text only, 1–3600 seconds, 4096 tokens)";
fn plan(scope: &str, model: &str, seconds: u64, text: &str) -> Result<JobPlan> {
    ensure!(
        !scope.trim().is_empty()
            && !model.trim().is_empty()
            && (1..=3600).contains(&seconds)
            && !text.trim().is_empty()
            && text.len() <= 32768,
        "{HELP}"
    );
    Ok(JobPlan {
        schema: PLAN_SCHEMA_VERSION,
        goal: text.into(),
        scope: scope.into(),
        workdir: String::new(),
        git_repo: None,
        git_base_ref: None,
        steps: vec![StepSpec {
            id: "answer".into(),
            title: "Text response".into(),
            class: StepClass::Plain,
            idempotency: Idempotency::Unsafe,
            action: StepAction::Noop,
            loop_passes: 1,
            est_ms: 0,
            expect: None,
            worker: String::new(),
            handoff_ttl_ms: None,
            on_expire: Default::default(),
        }],
        budget: Budget {
            max_steps: 1,
            max_wall_secs: seconds,
            max_loop_passes: 1,
        },
        pin: VersionPin::current("tui-text-v1", model, "off", "unknown"),
        est_minutes: seconds.div_ceil(60),
    })
}
fn owned(db: &JobStore, id: &str, scope: &str) -> Result<JobState> {
    let s = db
        .get_state(id)
        .ok()
        .filter(|s| !scope.trim().is_empty() && s.plan.scope == scope && s.job_id == id)
        .ok_or_else(|| anyhow::anyhow!("Job unavailable"))?;
    Ok(s)
}
fn ready(s: &JobState, model: &str) -> Result<()> {
    let p = &s.plan;
    ensure!(
        s.status == JobStatus::Pending
            && s.control == Control::Run
            && s.steps.len() == 1
            && s.steps[0].attempts == 0
            && serde_json::to_value(p)?
                == serde_json::to_value(plan(&p.scope, model, p.budget.max_wall_secs, &p.goal)?)?,
        "Only untouched queued jobs on the original model can start; no replay"
    );
    Ok(())
}
fn row(db: &JobStore, s: &JobState) -> Result<String> {
    let label = if s.status == JobStatus::Running
        && !db
            .lease(&s.job_id)?
            .is_some_and(|l| l.expires_ms > now_ms())
    {
        "Interrupted • inspect, never replay".into()
    } else if s.status == JobStatus::Pending && s.control == Control::Run {
        "Queued".into()
    } else {
        format!("{:?} / {:?}", s.status, s.control)
    };
    Ok(format!(
        "{}  {}  {}/1 steps • {}s budget",
        s.job_id, label, s.steps_done, s.plan.budget.max_wall_secs
    ))
}
fn report(db: &JobStore, scope: &str, morning: bool) -> Result<String> {
    let mut rows = vec![];
    for id in db.job_ids()?.into_iter().rev() {
        let Ok(s) = owned(db, &id, scope) else {
            continue;
        };
        if morning
            && db
                .events(&id)?
                .last()
                .is_none_or(|e| e.ts_ms < now_ms() - 86_400_000)
        {
            continue;
        }
        rows.push(row(db, &s)?);
    }
    Ok(format!(
        "{} • {} jobs\n{}",
        if morning { "Last 24h" } else { "Background" },
        rows.len(),
        rows.join("\n")
    ))
}
/// Pass the arguments after /jobs. Render returned text locally, never as a turn.
pub fn command(cfg: &ModestyConfig, scope: &str, model: &str, args: &str) -> Result<String> {
    ensure!(!scope.trim().is_empty(), "Resolve scope first");
    let dir = ModestyConfig::expand_path(&cfg.data_dir).canonicalize()?;
    let path = dir.join("tui-text-jobs.db");
    let db = JobStore::open(&path)?;
    let (verb, tail) = split(args);
    let id = match verb {
        "" | "list" | "morning" if tail.is_empty() => return report(&db, scope, verb == "morning"),
        "status" | "attach" => {
            let s = owned(&db, tail, scope)?;
            let mut out = row(&db, &s)?;
            if verb == "attach" {
                for e in db.events(tail)? {
                    if e.kind == "step_summary" {
                        if let Some(text) = e.payload["summary"].as_str() {
                            out.push('\n');
                            out.extend(text.chars().filter(|c| *c == '\n' || !c.is_control()));
                        }
                    }
                }
            }
            return Ok(out);
        }
        "queue" | "run" => {
            let (secs, text) = split(tail);
            let p = plan(scope, model, secs.parse().unwrap_or(0), text)?;
            let id = db.create_job(&p, &Actor::new("tui", ActorRole::Human))?;
            if verb == "queue" {
                return Ok(format!("Queued {id} • /jobs start {id}"));
            }
            id
        }
        "start" => tail.into(),
        _ => return Ok(HELP.into()),
    };
    ready(&owned(&db, &id, scope)?, model)?;
    match launch(&path, &id, cfg, scope, model) {
        Ok(()) => Ok(format!(
            "Worker dispatched • /jobs attach {id} • may close TUI"
        )),
        Err(_) => Ok(format!(
            "Dispatch uncertain • /jobs status {id} before starting again"
        )),
    }
}
fn split(s: &str) -> (&str, &str) {
    let s = s.trim();
    s.split_once(char::is_whitespace)
        .map(|(a, b)| (a, b.trim()))
        .unwrap_or((s, ""))
}
fn launch(path: &Path, id: &str, cfg: &ModestyConfig, scope: &str, model: &str) -> Result<()> {
    use std::io::Write;
    let mut cmd = Command::new(std::env::current_exe()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    // Pass credentials only via a private pipe, never argv, environment or disk.
    let mut child = cmd
        .args(["jobs", "--db"])
        .arg(path)
        .args(["tui-text", id, scope, model])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    input.write_all(&serde_json::to_vec(cfg)?)?;
    Ok(())
}
struct Text<'a> {
    db: &'a JobStore,
    cfg: ModestyConfig,
    state: JobState,
}
impl Effector for Text<'_> {
    fn effect_present(&self, _: &StepSpec, _: &EffectCtx) -> bool {
        false
    }
    fn execute(&self, s: &StepSpec, c: &EffectCtx) -> Result<()> {
        self.execute_with_meta(s, c).map(drop)
    }
    fn execute_with_meta(&self, step: &StepSpec, c: &EffectCtx) -> Result<StepExecMeta> {
        let s = self.db.get_state(&c.job_id)?;
        // Recheck under the worker lease, after step_started. A racing worker or
        // expired lease must never cause a second model request.
        ensure!(
            s.job_id == self.state.job_id
                && s.steps.len() == 1
                && s.steps[0].attempts == 1
                && s.control == Control::Run
                && step.id == "answer"
                && serde_json::to_value(&s.plan)? == serde_json::to_value(&self.state.plan)?,
            "Job changed or interrupted"
        );
        let msg = ChatMessage {
            role: "user".into(),
            content: s.plan.goal,
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        };
        let opts = BasaltRequestOptions {
            scope: Some(s.plan.scope),
            disable_tir: true,
            kiln_priority: Some("background".into()),
            max_tokens_override: Some(4096),
            ..Default::default()
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let answer = rt.block_on(async {
            let client = BasaltClient::new(&self.cfg);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            tokio::spawn(async move { while rx.recv().await.is_some() {} });
            let messages = [msg];
            let cancelled = async {
                while !c.cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            };
            let request = client.stream_chat_with_options(
                &s.plan.pin.weights_id, self.cfg.thinking_level, &messages, &[], &opts, tx,
            );
            tokio::select! {
                biased;
                _ = cancelled => anyhow::bail!("Cancelled"),
                _ = tokio::time::sleep(Duration::from_secs(s.plan.budget.max_wall_secs)) => anyhow::bail!("Time budget exhausted"),
                result = request => result.map_err(|_| anyhow::anyhow!("Text request failed")),
            }
        })?;
        ensure!(
            !answer.content.trim().is_empty() && answer.tool_calls.is_empty(),
            "No standalone answer"
        );
        Ok(StepExecMeta {
            loop_passes: 1,
            summary: Some(answer.content),
            git_sha: None,
        })
    }
}
/// Internal synchronous CLI entry, before Tokio startup.
pub fn worker(path: &Path, args: &[String]) -> Result<()> {
    let [id, scope, model] = args else {
        anyhow::bail!("Invalid text worker arguments")
    };
    let cfg: ModestyConfig = serde_json::from_reader(std::io::stdin().lock())?;
    let dir = ModestyConfig::expand_path(&cfg.data_dir).canonicalize()?;
    ensure!(path == dir.join("tui-text-jobs.db"), "Wrong journal");
    let db = JobStore::open(path)?;
    let state = owned(&db, id, scope)?;
    ready(&state, model)?;
    let eff = Text {
        db: &db,
        cfg,
        state,
    };
    let result = run_job(&db, id, &eff, &RunOptions::new(unique_owner("text"), dir));
    #[cfg(target_os = "linux")]
    {
        let message = if matches!(result, Ok(RunOutcome::Completed)) {
            "Background job completed"
        } else {
            "Background job needs attention"
        };
        let _ = Command::new("/usr/bin/notify-send")
            .args(["Modesty", message])
            .status();
    }
    result.map(drop)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds() {
        for n in [0, 3601, u64::MAX] {
            assert!(plan("s", "m", n, "x").is_err());
        }
        assert!(plan("", "m", 1, "x").is_err());
        assert!(plan("s", "m", 1, " ").is_err());
    }
    #[test]
    fn scope_and_recovery() -> Result<()> {
        let db = JobStore::in_memory()?;
        let actor = Actor::new("test", ActorRole::Human);
        let id = db.create_job(&plan("a", "m", 60, "secret")?, &actor)?;
        assert!(owned(&db, &id, "b").is_err());
        assert!(!report(&db, "b", true)?.contains(&id));
        assert!(report(&db, "a", true)?.contains(&id));
        assert!(!report(&db, "a", false)?.contains("secret"));
        let s = owned(&db, &id, "a")?;
        ready(&s, "m")?;
        assert!(ready(&s, "other").is_err());
        db.append_event(
            &id,
            &Actor::new("worker", ActorRole::Worker),
            "step_started",
            serde_json::json!({"step":"answer"}),
            None,
        )?;
        assert!(ready(&owned(&db, &id, "a")?, "m").is_err());
        assert!(report(&db, "a", false)?.contains("Interrupted"));
        Ok(())
    }
}
