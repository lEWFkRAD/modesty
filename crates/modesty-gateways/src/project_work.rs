//! What the owner says about the work Modesty does in a project. How it stands is part of
//! `GET /api/people/projects/{id}`.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use axum::{
    extract::{Path, State},
    Json,
};
use modesty_core::project_work::{self, NewWork, Standing, WorkState};
use modesty_core::ModestyRuntime;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::people::{bad, done, not_there, Reply};

/// How long a finished project stands among what waits for the owner.
const NEWS_MS: i64 = 2 * 24 * 60 * 60 * 1000;

/// Puts how the work stands into the answer of `GET /api/people`: a word at each project, and a
/// card where the owner has to do something.
pub(crate) fn put_in(body: &mut Value, all: &[Standing], now_ms: i64) {
    let mut cards = Vec::new();
    for entry in body["list"].as_array_mut().into_iter().flatten() {
        if entry["type"] != "project" || entry["state"] != "active" {
            continue;
        }
        let Some(work) = all.iter().find(|w| entry["id"] == w.project_id.as_str()) else {
            continue;
        };
        let is_asking = matches!(work.state, WorkState::Working | WorkState::NeedsYou);
        let question = work.question.as_ref().filter(|_| is_asking);
        // The first question counts at once, also when other steps still go on.
        let state = match question {
            Some(_) => WorkState::NeedsYou,
            None => work.state,
        };
        entry["work"] = json!({
            "state": state,
            "done": work.done,
            "all": work.all,
            "at": work.updated_ms / 1000,
        });
        // It comes back after "not now" only when there is something new.
        let mut mark = work.updated_ms.to_string();
        let text = match (state, question) {
            (WorkState::NeedsYou, Some(q)) => {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                q.hash(&mut hasher);
                mark = format!("{:x}", hasher.finish());
                format!("{}: {}", q.title, q.problem)
            }
            (WorkState::NeedsYou, None) => work.note.clone(),
            (WorkState::Planned, _) => match work.all - work.done {
                1 => "One step. It starts when you say so.".to_string(),
                n => format!("{n} steps. They start when you say so."),
            },
            (WorkState::Finished, _) if now_ms - work.updated_ms < NEWS_MS => {
                mark = work.done.to_string();
                work.note.clone()
            }
            _ => continue,
        };
        cards.push(json!({
            "id": format!("work-{}-{}-{mark}", work.project_id, state.as_str()),
            "type": "work",
            "project": work.project_id,
            "title": entry["name"],
            "state": state,
            "text": text,
            "at": work.updated_ms / 1000,
        }));
    }
    if let Some(waiting) = body["cards"].as_array_mut() {
        waiting.extend(cards);
    }
}

#[derive(Debug, Deserialize)]
pub struct WorkReq {
    pub goal: String,
    #[serde(default)]
    pub folder: String,
    #[serde(default)]
    pub check: String,
    /// Start right after the plan.
    #[serde(default)]
    pub go: bool,
}

fn answer(result: anyhow::Result<()>) -> Reply {
    result.map_err(|e| bad(e.to_string()))?;
    done(json!({}))
}

/// `POST /api/people/projects/{id}/work`: a goal, and a helper plans it.
pub async fn api_work_begin(
    State(rt): State<Arc<ModestyRuntime>>,
    Path(id): Path<String>,
    Json(req): Json<WorkReq>,
) -> Reply {
    let new = NewWork {
        goal: req.goal,
        folder: req.folder,
        check: req.check,
        goes_on: req.go,
    };
    answer(project_work::begin(&rt, &id, new).await)
}

/// `POST /api/people/projects/{id}/work/{go|pause|take-over}`
pub async fn api_work_do(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((id, what)): Path<(String, String)>,
) -> Reply {
    answer(match what.as_str() {
        "go" => project_work::go(&rt, &id).await,
        "pause" => project_work::pause(&rt, &id).await,
        "take-over" => project_work::take_over(&rt, &id).await,
        _ => return Err(not_there("action")),
    })
}

#[derive(Debug, Deserialize)]
pub struct StepReq {
    /// `again` for a step that is stuck, `skip`, or `take` for a to-do Modesty shall do.
    pub what: String,
    /// What the owner says about it. For `take` the text of the to-do as they read it.
    #[serde(default)]
    pub text: String,
}

/// `POST /api/people/projects/{id}/work/steps/{step}`. A step has the id of its to-do.
pub async fn api_work_step(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((id, step)): Path<(String, String)>,
    Json(req): Json<StepReq>,
) -> Reply {
    answer(match req.what.as_str() {
        "again" => project_work::try_again(&rt, &id, &step, &req.text).await,
        "skip" => project_work::skip(&rt, &id, &step).await,
        "take" => project_work::take_todo(&rt, &id, &step, &req.text).await,
        _ => return Err(not_there("action")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use modesty_core::project_work::Question;

    #[test]
    fn a_question_is_seen_at_once_and_comes_back_only_when_it_is_another() {
        let mut work = Standing {
            project_id: "p1".into(),
            title: "Bakery".into(),
            state: WorkState::Working,
            note: String::new(),
            question: None,
            done: 1,
            all: 3,
            updated_ms: 5_000,
        };
        let look = |work: &Standing| {
            let row = json!({ "id": "p1", "type": "project", "state": "active", "name": "Bakery" });
            let mut body = json!({ "list": [row], "cards": [] });
            put_in(&mut body, std::slice::from_ref(work), 6_000);
            (
                body["list"][0]["work"]["state"].clone(),
                body["cards"].clone(),
            )
        };
        assert_eq!(look(&work), (json!("working"), json!([])));

        let ask = |problem: &str| {
            Some(Question {
                step: "s1".into(),
                title: "Write the hours".into(),
                problem: problem.into(),
            })
        };
        work.question = ask("When do you open?");
        let (state, first) = look(&work);
        assert_eq!(
            (state, &first[0]["state"]),
            (json!("needs_you"), &json!("needs_you"))
        );
        assert_eq!(first[0]["text"], "Write the hours: When do you open?");
        // Another step gets done: the same question is no news.
        (work.done, work.updated_ms) = (2, 5_500);
        assert_eq!(look(&work).1[0]["id"], first[0]["id"]);
        work.question = ask("And on Sundays?");
        assert_ne!(look(&work).1[0]["id"], first[0]["id"]);
        // While it is paused nobody waits for the answer.
        work.state = WorkState::Paused;
        assert_eq!(look(&work), (json!("paused"), json!([])));
    }
}
