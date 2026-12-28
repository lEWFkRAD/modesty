//! Works through the steps of every project that is under way.
//!
//! One task looks after all projects ([`run`]). Each step has a task of its own that takes it from
//! the first word to the end: a helper works, the check command runs, a second helper checks, and
//! the result is handed in. What stands in the store is enough to go on after a restart.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use modesty_effects::{EffectDecision, EffectRequest};
use modesty_peer::ProjectChange;
use tokio::sync::watch;
use tracing::{debug, warn};

use super::copies::{self, Copy};
use super::words::{self, Report};
use super::{enabled, ProjectDesk};
use crate::runtime::SubagentCtxSpec;
use crate::store::{Step, StepState, Work, WorkState};
use crate::subagents::{SteerOrResumeReq, SubagentInfo, SubagentSpawnSpec};
use crate::ModestyRuntime;

/// How often to look when nobody said that something changed.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// Helpers at once in one project.
const HELPERS: usize = 3;
/// How often a step may come back from its check, and how often a helper that ran out of time or
/// steps is told to go on, before the owner is asked.
const MAX_TRIES: u32 = 4;
const MAX_GO_ONS: u32 = 4;
/// How often a fault of the engine is waited out.
const MAX_FAULTS: u32 = 3;
const HELPER_STEPS: usize = 50;
const HELPER_SECS: u64 = 1_800;
const CHECK_SECS: u64 = 900;
/// How many notes a helper reads, the latest ones.
const NOTES_READ: u32 = 40;
/// The plan of a project stands in the list of what runs under this name.
const PLAN: &str = "plan";

/// What a helper that changes nothing may use.
const LOOK_TOOLS: &[&str] = &[
    "read_file",
    "search_files",
    "list_dir",
    "view_image",
    "web_search",
    "web_fetch",
    "load_skill",
    "hindsight_recall",
    "project_note",
];

static CHANGES: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::channel(0).0);
type Running = HashSet<(PathBuf, String, String)>;
/// Steps that have a task in this process, as data folder, project and step.
static RUNNING: LazyLock<Mutex<Running>> = LazyLock::new(Mutex::default);

/// Says that there may be something to do.
pub(crate) fn changed() {
    CHANGES.send_modify(|n| *n = n.wrapping_add(1));
}

/// Stands in [`RUNNING`] for as long as it lives.
struct Busy((PathBuf, String, String));

impl Busy {
    fn start(rt: &ModestyRuntime, project: &str, step: &str) -> Option<Self> {
        let key = (rt.data_dir_path(), project.to_string(), step.to_string());
        let is_free = RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone());
        // Made only now: one that is dropped takes the lock, and the place of the one before it.
        is_free.then(|| Self(key))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
        changed();
    }
}

/// The steps of a project that have a task right now.
fn busy_steps(rt: &ModestyRuntime, project: &str) -> HashSet<String> {
    let data = rt.data_dir_path();
    let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    running
        .iter()
        .filter(|(d, p, step)| *d == data && p == project && step != PLAN)
        .map(|(_, _, step)| step.clone())
        .collect()
}

fn is_any_busy(rt: &ModestyRuntime, project: &str, keep: fn(&str) -> bool) -> bool {
    let data = rt.data_dir_path();
    let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    running
        .iter()
        .any(|(d, p, step)| *d == data && p == project && keep(step))
}

/// Waits until the helpers of a paused project have stopped, so that none is started twice.
pub(super) async fn settle(rt: &ModestyRuntime, project: &str) -> Result<()> {
    for _ in 0..100 {
        if !is_any_busy(rt, project, |step| step != PLAN) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(anyhow!(
        "the helpers are still stopping. Try again in a moment"
    ))
}

/// Runs for as long as the program does.
pub async fn run(rt: Arc<ModestyRuntime>) {
    if !enabled(&rt) {
        return;
    }
    let mut changes = CHANGES.subscribe();
    loop {
        changes.mark_unchanged();
        if let Err(e) = look(&rt).await {
            warn!(error = %e, "could not go on with the projects");
        }
        tokio::select! {
            _ = changes.changed() => {}
            () = tokio::time::sleep(LOOK_AGAIN) => {}
        }
    }
}

/// Starts what can start.
pub(super) async fn look(rt: &Arc<ModestyRuntime>) -> Result<()> {
    for work in rt.sessions.all_project_work().await? {
        let id = work.project_id.clone();
        if !matches!(work.state, WorkState::Planning | WorkState::Working) {
            if is_any_busy(rt, &id, |_| true) {
                stop_helpers(rt, &work).await;
            }
            continue;
        }
        if !rt.sessions.claim_project_work(&id).await? {
            continue;
        }
        // The owner left the project, or switched the work off.
        if let Err(e) = super::place_for_work(rt, &id) {
            let from = &[WorkState::Planning, WorkState::Working];
            rt.sessions
                .move_project_work(&id, from, WorkState::Paused, &e.to_string())
                .await?;
            changed();
            continue;
        }
        let went = match work.state {
            WorkState::Planning => {
                start_plan(rt, work);
                Ok(())
            }
            _ => go_through(rt, work).await,
        };
        // One project that is broken must not hold up the others.
        if let Err(e) = went {
            warn!(error = %e, "a project can not go on");
            stop_for_owner(rt, &id, &format!("Something went wrong: {e}")).await?;
        }
    }
    Ok(())
}

async fn stop_helpers(rt: &ModestyRuntime, work: &Work) {
    for ended in rt
        .subagents
        .kill_all_for_session(&work.session_id, None)
        .await
    {
        if let Err(e) = ended {
            debug!(error = %e, "a helper had ended already");
        }
    }
}

async fn stop_for_owner(rt: &ModestyRuntime, id: &str, note: &str) -> Result<()> {
    let from = &[WorkState::Planning, WorkState::Working];
    rt.sessions
        .move_project_work(id, from, WorkState::NeedsYou, &rt.scrub(note))
        .await?;
    Ok(())
}

async fn go_through(rt: &Arc<ModestyRuntime>, work: Work) -> Result<()> {
    let id = &work.project_id;
    // Before the steps are read: a task that ends in between has written down how its step ended,
    // and the step must not look like one that was stopped in the middle.
    let busy = busy_steps(rt, id);
    let steps = rt.sessions.project_steps(id).await?;
    tell_the_others(rt, &work, &steps).await?;

    let mut running = busy.len();
    // Without copies two helpers that change files would get in each other's way.
    let mut folder_is_taken =
        work.branch.is_empty() && steps.iter().any(|s| s.changes && busy.contains(&s.id));
    let is_over = |need: &String| {
        steps
            .iter()
            .find(|s| s.id == *need)
            .is_none_or(|s| s.state.is_over())
    };
    for step in &steps {
        if running >= HELPERS {
            break;
        }
        // Working without a task here: Modesty was stopped in the middle of it.
        let can_start = step.state == StepState::Waiting || step.state.is_running();
        if !can_start || busy.contains(&step.id) || !step.needs.iter().all(is_over) {
            continue;
        }
        if step.changes && folder_is_taken {
            continue;
        }
        let Some(busy) = Busy::start(rt, id, &step.id) else {
            continue;
        };
        folder_is_taken |= step.changes && work.branch.is_empty();
        running += 1;
        let (rt, work, step) = (Arc::clone(rt), work.clone(), step.clone());
        tokio::spawn(async move {
            let _busy = busy;
            let id = step.id.clone();
            if let Err(e) = do_step(&rt, &work, step).await {
                if let Err(e) = break_off(&rt, &work, &id, &e.to_string()).await {
                    warn!(error = %e, "could not record that a step broke off");
                }
            }
        });
    }
    if running > 0 {
        return Ok(());
    }
    if steps.iter().all(|s| s.state.is_over()) {
        let note = match (
            work.branch.is_empty(),
            steps.iter().any(|s| !s.files.is_empty()),
        ) {
            (false, true) => "The changes come into your folder when you say so.",
            _ => "",
        };
        let from = &[WorkState::Working];
        rt.sessions
            .move_project_work(id, from, WorkState::Finished, note)
            .await?;
        return Ok(());
    }
    let stuck = steps.iter().filter(|s| s.state == StepState::Stuck).count();
    let note = match stuck {
        1 => "One step needs you.".to_string(),
        n => format!("{n} steps need you."),
    };
    stop_for_owner(rt, id, &note).await
}

/// A step that broke off waits for the owner, or for the end of the pause that stopped it.
async fn break_off(rt: &ModestyRuntime, work: &Work, step: &str, why: &str) -> Result<()> {
    let is_paused = !goes_on(rt, work).await?;
    let steps = rt.sessions.project_steps(&work.project_id).await?;
    if let Some(mut step) = steps.into_iter().find(|s| s.id == step) {
        if is_paused {
            step.state = StepState::Waiting;
        } else {
            warn!(error = why, "a step of a project broke off");
            step.state = StepState::Stuck;
            step.problem = words::cut(&rt.scrub(why), 2_000);
        }
        rt.sessions.save_project_step(&step).await?;
    }
    Ok(())
}

/// Tells every helper that works right now the notes it has not heard. One that is not registered
/// yet, is being checked or waits for the owner hears them as soon as it works.
async fn tell_the_others(rt: &Arc<ModestyRuntime>, work: &Work, steps: &[Step]) -> Result<()> {
    let notes = rt.sessions.work_notes(&work.project_id, NOTES_READ).await?;
    let Some(last) = notes.last().map(|n| n.id) else {
        return Ok(());
    };
    for step in steps
        .iter()
        .filter(|s| s.state == StepState::Working && !s.helper.is_empty() && s.notes_heard < last)
    {
        let new: Vec<String> = notes
            .iter()
            .filter(|n| n.id > step.notes_heard && n.step != step.id)
            .map(|n| {
                let from = steps.iter().find(|s| s.id == n.step);
                words::note_for_others(from.map(|s| s.title.as_str()), &n.text)
            })
            .collect();
        if !new.is_empty() {
            let told = rt
                .subagents
                .steer_or_resume(SteerOrResumeReq {
                    id: &step.helper,
                    session_filter: Some(&work.session_id),
                    sender: "another helper",
                    message: &words::notes_for_others(&new),
                    interrupt: false,
                    extra_steps: None,
                    // Without it only a helper that still runs is told.
                    resume_ctx: None,
                    parent_tx: None,
                })
                .await;
            if let Err(e) = told {
                debug!(error = %e, "a helper has stopped and hears the notes when it goes on");
                continue;
            }
        }
        rt.sessions
            .heard_notes(&work.project_id, &step.id, last)
            .await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The plan
// ---------------------------------------------------------------------------

fn start_plan(rt: &Arc<ModestyRuntime>, work: Work) {
    let Some(busy) = Busy::start(rt, &work.project_id, PLAN) else {
        return;
    };
    let rt = Arc::clone(rt);
    tokio::spawn(async move {
        let _busy = busy;
        let id = work.project_id.clone();
        if let Err(e) = make_plan(&rt, work).await {
            warn!(error = %e, "could not plan a project");
            if let Err(e) = stop_for_owner(&rt, &id, &format!("There is no plan yet: {e}")).await {
                warn!(error = %e, "could not record that there is no plan");
            }
        }
    });
}

async fn make_plan(rt: &Arc<ModestyRuntime>, work: Work) -> Result<()> {
    // It may have been planned since the project was looked at.
    if !goes_on(rt, &work).await? {
        return Ok(());
    }
    let id = work.project_id.clone();
    let mut over = rt.sessions.project_steps(&id).await?;
    // A number is never used twice: the copy and the branch of a step are named after it.
    let first = over.iter().map(|s| s.pos).max().unwrap_or(0);
    let dropped: Vec<Step> = over
        .iter()
        .filter(|s| !s.state.is_over() && !s.taken)
        .cloned()
        .collect();
    over.retain(|s| s.state.is_over() || s.taken);
    let prompt = words::plan_prompt(&work, &over, !work.branch.is_empty());
    let folder = PathBuf::from(&work.folder);
    let mut plan = Vec::new();
    for _ in 0..2 {
        let said = ask_a_looker(rt, &work, "planner", &folder, &prompt).await?;
        plan = words::read_plan(&said);
        if !plan.is_empty() {
            break;
        }
    }
    if plan.is_empty() {
        return Err(anyhow!(
            "the plan could not be read. Try to say the goal in other words"
        ));
    }
    let ids: Vec<(u32, String)> = plan
        .iter()
        .map(|p| (p.number, uuid::Uuid::new_v4().simple().to_string()))
        .collect();
    let steps = plan
        .into_iter()
        .zip(&ids)
        .enumerate()
        .map(|(at, (p, (_, step)))| Step {
            project_id: id.clone(),
            id: step.clone(),
            pos: first + at as u32 + 1,
            title: rt.scrub(&words::without_folder(&p.title, &folder)),
            detail: rt.scrub(&words::without_folder(&p.detail, &folder)),
            needs: ids
                .iter()
                .filter(|(n, _)| p.needs.contains(n))
                .map(|(_, id)| id.clone())
                .collect(),
            changes: p.changes,
            taken: false,
            state: StepState::Waiting,
            helper: String::new(),
            tries: 0,
            hint: String::new(),
            result: String::new(),
            problem: String::new(),
            files: Vec::new(),
            notes_heard: 0,
        })
        .collect();
    // The owner may have stopped it, or asked for another plan.
    let now = rt.sessions.project_work(&id).await?;
    let Some(now) = now.filter(|w| w.state == WorkState::Planning && w.goal == work.goal) else {
        return Ok(());
    };
    rt.sessions.replan_project(&id, steps).await?;
    drop_steps(rt, &work, dropped).await;
    let from = &[WorkState::Planning];
    if rt
        .sessions
        .move_project_work(&id, from, WorkState::Planned, "")
        .await?
        && now.goes_on
    {
        if let Err(e) = super::go(rt, &id).await {
            // The plan is there, and the owner can start it once they have dealt with this.
            let from = &[WorkState::Planned];
            rt.sessions
                .move_project_work(&id, from, WorkState::Planned, &e.to_string())
                .await?;
        }
    }
    Ok(())
}

/// Takes steps of the plan before off the to-do list, and their copies away.
async fn drop_steps(rt: &ModestyRuntime, work: &Work, steps: Vec<Step>) {
    for step in steps {
        let id = step.id.clone();
        let what = ProjectChange::TodoSet {
            todo: id,
            done: None,
            text: None,
            who: None,
            removed: true,
        };
        // It was never on the list when nobody said go.
        if let Err(e) = crate::projects::change(rt, &work.project_id, what, false) {
            debug!(error = %e, "a dropped step had no to-do");
        }
        if work.branch.is_empty() || !step.changes {
            continue;
        }
        let (folder, branch) = (PathBuf::from(&work.folder), work.branch.clone());
        let away = blocking(move || match copies::repo_of(&folder) {
            Some(repo) => Copy::of_step(&repo, &folder, &branch, step.pos)?.put_away(),
            None => Ok(()),
        });
        if let Err(e) = away.await {
            warn!(error = %e, "the copy of a dropped step stays");
        }
    }
}

// ---------------------------------------------------------------------------
// One step
// ---------------------------------------------------------------------------

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .context("a git task broke off")?
}

/// Whether the owner still wants what was started when the project stood as in `work`.
async fn goes_on(rt: &ModestyRuntime, work: &Work) -> Result<bool> {
    let now = rt.sessions.project_work(&work.project_id).await?;
    Ok(now.is_some_and(|w| w.state == work.state))
}

async fn do_step(rt: &Arc<ModestyRuntime>, work: &Work, mut step: Step) -> Result<()> {
    let steps = rt.sessions.project_steps(&work.project_id).await?;
    let notes = rt.sessions.work_notes(&work.project_id, NOTES_READ).await?;
    if let Some(last) = notes.last().filter(|_| step.helper.is_empty()) {
        // They stand in what it is told first.
        rt.sessions
            .heard_notes(&work.project_id, &step.id, last.id)
            .await?;
    }
    let copy = match step.changes && !work.branch.is_empty() {
        false => None,
        true => {
            let repo = copies::repo_of(Path::new(&work.folder))
                .ok_or_else(|| anyhow!("the folder is no git repository any more"))?;
            let copy = Copy::of_step(&repo, Path::new(&work.folder), &work.branch, step.pos)?;
            let made = copy.clone();
            blocking(move || made.make()).await?;
            Some(copy)
        }
    };
    let folder = copy
        .as_ref()
        .map_or_else(|| PathBuf::from(&work.folder), |c| c.folder.clone());
    let first = words::step_prompt(
        work,
        &step,
        &steps,
        &notes,
        &folder.to_string_lossy(),
        copy.is_some(),
    );
    let mut next = match step.hint.is_empty() {
        true => words::after_restart(),
        false => words::with_hint(&step.hint),
    };
    step.hint.clear();
    step.problem.clear();
    let (mut go_ons, mut faults) = (0, 0);
    loop {
        step.state = StepState::Working;
        let done = work_on(rt, work, &mut step, &folder, &first, &next).await?;
        if !goes_on(rt, work).await? {
            // Paused. The helper keeps its memory, so it goes on from here later.
            step.state = StepState::Waiting;
            return rt.sessions.save_project_step(&step).await;
        }
        let report = match done.status.as_str() {
            "done" => words::read_report(&done.summary),
            "timeout" => Report::NotDone(String::new()),
            "killed" | "stopped" | "cancelled" => {
                Report::Blocked("You stopped the helper.".to_string())
            }
            _ => {
                faults += 1;
                if faults > MAX_FAULTS {
                    return Err(anyhow!("{}", done.summary));
                }
                tokio::time::sleep(Duration::from_secs(15 * u64::from(faults))).await;
                next = words::after_restart();
                continue;
            }
        };
        step.result = match report {
            // A copy goes away, so its place means nothing to the next helper.
            Report::Done(text) => words::without_folder(&text, &folder),
            Report::Blocked(why) => return Err(anyhow!("{why}")),
            Report::NotDone(missing) => {
                go_ons += 1;
                if go_ons > MAX_GO_ONS {
                    return Err(anyhow!("The helper does not get to the end. {missing}"));
                }
                next = words::go_on(&missing);
                continue;
            }
        };
        step.state = StepState::Checking;
        rt.sessions.save_project_step(&step).await?;
        let Some(wrong) = examine(rt, work, &mut step, copy.as_ref(), &folder).await? else {
            break;
        };
        if !goes_on(rt, work).await? {
            step.state = StepState::Waiting;
            step.hint = wrong;
            return rt.sessions.save_project_step(&step).await;
        }
        step.tries += 1;
        if step.tries >= MAX_TRIES {
            rt.sessions.save_project_step(&step).await?;
            return Err(anyhow!(
                "It came back from the check {} times. The last time: {wrong}",
                step.tries
            ));
        }
        next = wrong;
    }
    step.state = StepState::Done;
    rt.sessions.save_project_step(&step).await?;
    if let Some(copy) = copy {
        if let Err(e) = blocking(move || copy.remove()).await {
            // It holds something that is not committed, so it stays.
            warn!(error = %e, "the copy of a finished step stays");
        }
    }
    tick_off(rt, &step.project_id, &step.id);
    Ok(())
}

pub(super) fn tick_off(rt: &ModestyRuntime, project: &str, step: &str) {
    let what = ProjectChange::TodoSet {
        todo: step.to_string(),
        done: Some(true),
        text: None,
        who: None,
        removed: false,
    };
    if let Err(e) = crate::projects::change(rt, project, what, false) {
        warn!(error = %e, "could not tick off a to-do");
    }
}

/// Lets the helper of a step work, a new one or the one it has, and waits until it stops.
async fn work_on(
    rt: &Arc<ModestyRuntime>,
    work: &Work,
    step: &mut Step,
    folder: &Path,
    first: &str,
    next: &str,
) -> Result<SubagentInfo> {
    loop {
        if !goes_on(rt, work).await? {
            return Err(anyhow!("it was paused"));
        }
        let tools = (!step.changes).then(|| LOOK_TOOLS.iter().map(|t| t.to_string()).collect());
        let mut ctx = rt
            .build_subagent_worker_ctx(SubagentCtxSpec {
                parent_session_id: &work.session_id,
                allowed_tools: tools,
                cwd_override: Some(folder.to_string_lossy().into_owned()),
                ..Default::default()
            })
            .await?;
        ctx.tools.push(super::note_tool_spec());
        ctx.desk = Some(ProjectDesk {
            sessions: Arc::clone(&rt.sessions),
            project_id: work.project_id.clone(),
            step_id: step.id.clone(),
        });
        let started = if step.helper.is_empty() {
            rt.subagents
                .spawn(SubagentSpawnSpec {
                    current_depth: 0,
                    role: if step.changes {
                        "builder"
                    } else {
                        "researcher"
                    }
                    .to_string(),
                    persona: if step.changes {
                        "builder"
                    } else {
                        "researcher"
                    }
                    .to_string(),
                    prompt: first.to_string(),
                    read_only: !step.changes,
                    max_steps: HELPER_STEPS,
                    execution_timeout_secs: HELPER_SECS,
                    ctx,
                    parent_tx: None,
                })
                .await
                .map(|(info, rx)| (info, Some(rx)))
        } else {
            rt.subagents
                .steer_or_resume(SteerOrResumeReq {
                    id: &step.helper,
                    session_filter: Some(&work.session_id),
                    sender: "the project",
                    message: next,
                    interrupt: false,
                    extra_steps: Some(HELPER_STEPS),
                    resume_ctx: Some(ctx),
                    parent_tx: None,
                })
                .await
                .map(|(_, info, rx)| (info, rx))
        };
        let (info, rx) = match started {
            Ok(started) => started,
            // Every place for helpers is taken by other chats.
            Err(e) if e.to_string().contains("concurrency limit") => {
                tokio::time::sleep(LOOK_AGAIN * 2).await;
                continue;
            }
            // Its record is gone, because its chat was deleted. A new one starts over.
            Err(e) if e.to_string().contains("subagent not found") => {
                step.helper.clear();
                continue;
            }
            Err(e) => return Err(e),
        };
        step.helper = info.id;
        rt.sessions.save_project_step(step).await?;
        // Now it can be told what the others noted meanwhile.
        changed();
        let mut rx = rx.ok_or_else(|| anyhow!("another program runs this helper"))?;
        let ended = rx.wait_for(Option::is_some).await.map(|info| info.clone());
        return ended
            .ok()
            .flatten()
            .ok_or_else(|| anyhow!("the helper went away"));
    }
}

/// A helper with a short job that changes nothing. Gives back what it said.
async fn ask_a_looker(
    rt: &Arc<ModestyRuntime>,
    work: &Work,
    role: &str,
    folder: &Path,
    prompt: &str,
) -> Result<String> {
    let mut faults = 0;
    loop {
        if !goes_on(rt, work).await? {
            return Err(anyhow!("it was paused"));
        }
        let tools = LOOK_TOOLS
            .iter()
            .filter(|t| **t != "project_note")
            .map(|t| t.to_string())
            .collect();
        let ctx = rt
            .build_subagent_worker_ctx(SubagentCtxSpec {
                parent_session_id: &work.session_id,
                allowed_tools: Some(tools),
                cwd_override: Some(folder.to_string_lossy().into_owned()),
                ..Default::default()
            })
            .await?;
        let started = rt
            .subagents
            .spawn(SubagentSpawnSpec {
                current_depth: 0,
                role: role.to_string(),
                persona: role.to_string(),
                prompt: prompt.to_string(),
                read_only: true,
                max_steps: 30,
                execution_timeout_secs: HELPER_SECS,
                ctx,
                parent_tx: None,
            })
            .await;
        let why = match started {
            Ok((_, mut rx)) => {
                let ended = rx.wait_for(Option::is_some).await.map(|info| info.clone());
                match ended.ok().flatten() {
                    Some(info) if info.status == "done" => return Ok(info.summary),
                    Some(info) => info.summary,
                    None => "the helper went away".to_string(),
                }
            }
            Err(e) => e.to_string(),
        };
        faults += 1;
        if faults > MAX_FAULTS {
            return Err(anyhow!("{why}"));
        }
        // A pause stops it too, and must not wait for this.
        if goes_on(rt, work).await? {
            tokio::time::sleep(Duration::from_secs(10 * u64::from(faults))).await;
        }
    }
}

/// Whether the step is really done. `Some` is what the helper has to hear when it is not.
/// A step with a copy is handed in when it is.
async fn examine(
    rt: &Arc<ModestyRuntime>,
    work: &Work,
    step: &mut Step,
    copy: Option<&Copy>,
    folder: &Path,
) -> Result<Option<String>> {
    let mut is_judged = false;
    loop {
        let mut changes = None;
        if let Some(copy) = copy {
            let (at, title) = (copy.clone(), step.title.clone());
            let joined = blocking(move || {
                Ok(match at.join(&title)? {
                    true => Some(at.changes()?),
                    false => None,
                })
            })
            .await;
            match joined {
                Ok(Some(mut found)) => {
                    step.files = found.files.clone();
                    found.text = rt.scrub(&found.text);
                    changes = Some(found);
                }
                Ok(None) => return Ok(Some(words::meet_the_others(&copy.into))),
                // Mostly a hook of the repository that does not accept the commit.
                Err(e) => {
                    return Ok(Some(words::mend(
                        "Your changes could not be committed.",
                        &e.to_string(),
                    )))
                }
            }
        }
        if step.changes && !work.check.is_empty() {
            if let Some(said) = run_check(rt, work, folder).await? {
                let what = format!("The command `{}` does not end well.", work.check);
                return Ok(Some(words::mend(&what, &said)));
            }
        }
        if !is_judged {
            let prompt = words::check_prompt(
                work,
                step,
                &step.result,
                changes.as_ref(),
                &folder.to_string_lossy(),
            );
            if let Some(wrong) = judge(rt, work, folder, &prompt).await? {
                return Ok(Some(words::mend(
                    "Somebody checked your step. It is not done yet.",
                    &wrong,
                )));
            }
            is_judged = true;
        }
        let Some(copy) = copy.cloned() else {
            return Ok(None);
        };
        if blocking(move || copy.hand_in()).await? {
            return Ok(None);
        }
        // Another step was handed in meanwhile: put both together and run the command once more.
    }
}

async fn judge(
    rt: &Arc<ModestyRuntime>,
    work: &Work,
    folder: &Path,
    prompt: &str,
) -> Result<Option<String>> {
    for _ in 0..2 {
        let said = ask_a_looker(rt, work, "checker", folder, prompt).await?;
        if let Ok(verdict) = words::read_check(&said) {
            return Ok(verdict);
        }
    }
    Err(anyhow!(
        "The work is there, but the check gave no clear answer."
    ))
}

/// Runs the check command under the same rules as every command. `Some` is what it said when it
/// did not end well.
async fn run_check(rt: &Arc<ModestyRuntime>, work: &Work, folder: &Path) -> Result<Option<String>> {
    let command = EffectRequest::ExecCommand {
        command: work.check.clone(),
        cwd: Some(folder.to_string_lossy().into_owned()),
        timeout_secs: Some(CHECK_SECS),
    };
    if rt.effects.evaluate(&command) != EffectDecision::Auto {
        return Err(anyhow!(
            "The command `{}` is not allowed to run by itself.",
            work.check
        ));
    }
    let scope = rt.path_rules(None)?;
    let done = rt
        .execute_effect_with_plugins(
            &work.session_id,
            &command,
            "project_check",
            scope.as_deref(),
            None,
        )
        .await;
    if done.ok {
        return Ok(None);
    }
    let said = rt.scrub(&done.output);
    // The end of the output says what went wrong.
    let skip = said.chars().count().saturating_sub(5_000);
    Ok(Some(said.chars().skip(skip).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_second_start_finds_the_place_taken_and_leaves_it_taken() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::ModestyConfig {
            data_dir: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, modesty_secrets::SecretVault::in_memory()).unwrap();
        let first = Busy::start(&rt, "p", PLAN).unwrap();
        assert!(Busy::start(&rt, "p", PLAN).is_none());
        assert!(is_any_busy(&rt, "p", |step| step == PLAN));
        assert!(!is_any_busy(&rt, "p", |step| step != PLAN));
        drop(first);
        assert!(Busy::start(&rt, "p", PLAN).is_some());
    }
}
