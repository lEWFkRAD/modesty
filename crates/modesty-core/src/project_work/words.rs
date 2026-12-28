//! What the helpers are told, and how their answers are read.

use std::path::Path;

use super::copies::Changes;
use crate::store::{Step, StepState, Work, WorkNote};

pub(super) const MAX_STEPS: usize = 12;
const MAX_TITLE_CHARS: usize = 160;
/// How much of a result goes to a step that needs it, and to the others.
const RESULT_FOR_NEXT: usize = 4_000;
const RESULT_FOR_OTHERS: usize = 240;

pub(super) fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_string(),
    }
}

fn one_line(text: &str, max: usize) -> String {
    cut(&text.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

pub(super) fn plan_prompt(work: &Work, over: &[Step], is_repo: bool) -> String {
    let mut out = format!(
        "Make a plan for this project. Only plan, change nothing.\n\nProject: {}\nGoal: {}\nFolder: {}\n",
        work.title, work.goal, work.folder
    );
    if !over.is_empty() {
        out.push_str("\nAlready done, do not plan it again:\n");
        for s in over {
            out.push_str(&format!(
                "- {}: {}\n",
                s.title,
                one_line(&s.result, RESULT_FOR_OTHERS)
            ));
        }
    }
    let check = match work.check.is_empty() {
        true => String::new(),
        false => format!(
            "- After every step that changes files this command has to end well: {}\n  Cut the steps so \
             that it can. The tests for something belong in the step that makes it.\n",
            work.check
        ),
    };
    out.push_str(&format!(
        "\nLook at the folder first. Then split the goal into 1 to {MAX_STEPS} steps. Each step is \
         done by a different helper, who sees the goal, the step and the results of the steps it \
         needs, and nothing else.\n\
         - As few steps as make sense. A small goal is one step.\n\
         - Steps that do not need each other run at the same time{}. Do not let two of those change \
         the same files.\n\
         - Say in each step what has to be there at the end, so that somebody else can check it. Ask \
         only for files the goal needs, not for ones that come from trying it out.\n{check}\
         - No steps for planning, for checking or for asking. That happens by itself.\n\n\
         Answer with the steps and nothing else, each exactly like this:\n\n\
         STEP 1: a short title\n\
         NEEDS: none\n\
         KIND: change\n\
         DO: what to do, where, and what has to be there at the end\n\n\
         STEP 2: a short title\n\
         NEEDS: 1\n\
         KIND: look\n\
         DO: ...\n\n\
         KIND is \"change\" for a step that writes files or runs something that changes them, and \
         \"look\" for one that only finds something out.",
        if is_repo { ", each in its own copy of the code" } else { "" }
    ));
    out
}

/// A step as it stands in a plan. `needs` are numbers of the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Planned {
    pub number: u32,
    pub title: String,
    pub detail: String,
    pub needs: Vec<u32>,
    pub changes: bool,
}

/// Reads a plan. Needs only what comes before it, so a plan can never wait for itself.
pub(super) fn read_plan(text: &str) -> Vec<Planned> {
    let mut plan: Vec<Planned> = Vec::new();
    let mut in_detail = false;
    for line in text.lines() {
        let bare = line
            .trim()
            .trim_start_matches(['#', '*', '-', ' '])
            .replace("**", "");
        let upper = bare.to_ascii_uppercase();
        let after = |word: &str| -> Option<String> {
            upper
                .starts_with(word)
                .then(|| bare.get(word.len()..).unwrap_or("").trim().to_string())
        };
        if let Some((number, title)) = after("STEP ").and_then(|rest| {
            let (n, title) = rest.split_once(':')?;
            Some((
                n.trim().parse::<u32>().ok()?,
                one_line(title, MAX_TITLE_CHARS),
            ))
        }) {
            in_detail = false;
            if !title.is_empty() && plan.len() < MAX_STEPS {
                plan.push(Planned {
                    number,
                    title,
                    detail: String::new(),
                    needs: Vec::new(),
                    changes: true,
                });
            }
            continue;
        }
        let Some((step, before)) = plan.split_last_mut() else {
            continue;
        };
        if let Some(needs) = after("NEEDS:") {
            in_detail = false;
            step.needs = needs
                .split(|c: char| !c.is_ascii_digit())
                .filter_map(|n| n.parse().ok())
                .filter(|n| before.iter().any(|b| b.number == *n))
                .collect();
        } else if let Some(kind) = after("KIND:") {
            in_detail = false;
            step.changes = !kind.to_ascii_lowercase().starts_with("look");
        } else if let Some(detail) = after("DO:") {
            in_detail = true;
            step.detail = detail;
        } else if in_detail {
            step.detail.push('\n');
            step.detail.push_str(line.trim_end());
        }
    }
    for step in &mut plan {
        step.detail = step.detail.trim().to_string();
    }
    plan
}

/// Everything a helper has to know of the project: the goal, what is there, who does what now.
fn describe(work: &Work, step: &Step, steps: &[Step], notes: &[WorkNote]) -> String {
    let mut out = format!("Project: {}\nGoal: {}\n", work.title, work.goal);
    let title_of = |id: &str| {
        steps
            .iter()
            .find(|s| s.id == id)
            .map_or("the owner", |s| s.title.as_str())
    };
    let others = |keep: &dyn Fn(&&Step) -> bool| {
        steps
            .iter()
            .filter(|s| s.id != step.id)
            .filter(keep)
            .collect::<Vec<_>>()
    };
    let needed = others(&|s| s.state == StepState::Done && step.needs.contains(&s.id));
    let done = others(&|s| s.state == StepState::Done && !step.needs.contains(&s.id));
    let now = others(&|s| s.state.is_running());
    let later = others(&|s| matches!(s.state, StepState::Waiting | StepState::Stuck));
    for s in needed {
        out.push_str(&format!(
            "\nYou build on \"{}\". Its result:\n{}\n",
            s.title,
            cut(&s.result, RESULT_FOR_NEXT)
        ));
        if !s.files.is_empty() {
            out.push_str(&format!("Files: {}\n", cut(&s.files.join(", "), 600)));
        }
    }
    if !done.is_empty() {
        out.push_str("\nAlso done:\n");
        for s in done {
            out.push_str(&format!(
                "- {}: {}\n",
                s.title,
                one_line(&s.result, RESULT_FOR_OTHERS)
            ));
        }
    }
    if !now.is_empty() {
        out.push_str("\nOther helpers work on these right now. Leave them to them:\n");
        for s in now {
            out.push_str(&format!("- {}\n", s.title));
        }
    }
    if !later.is_empty() {
        out.push_str("\nComes later, not from you:\n");
        for s in later {
            out.push_str(&format!("- {}\n", s.title));
        }
    }
    if !notes.is_empty() {
        out.push_str("\nWhat was decided and found so far:\n");
        for n in notes {
            out.push_str(&format!(
                "- {} (from \"{}\")\n",
                one_line(&n.text, 500),
                title_of(&n.step)
            ));
        }
    }
    out
}

/// Paths as they are inside of `folder`. A folder beside it, such as the one with the copies, is
/// another place and stays as it is.
pub(super) fn without_folder(text: &str, folder: &Path) -> String {
    let whole = folder.to_string_lossy();
    if whole.is_empty() {
        return text.to_string();
    }
    let is_name = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_');
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(whole.as_ref()) {
        out.push_str(&rest[..at]);
        rest = &rest[at + whole.len()..];
        let mut after = rest.chars();
        let (first, second) = (after.next(), after.next());
        let goes_on = second.is_some_and(is_name);
        if out.ends_with(is_name) || first.is_some_and(|c| is_name(c) || (c == '.' && goes_on)) {
            out.push_str(&whole);
        } else if first.is_some_and(std::path::is_separator)
            && second.is_some_and(|c| is_name(c) || c == '.')
        {
            rest = after.as_str();
            out.extend(second);
        } else {
            rest = rest.strip_prefix(std::path::is_separator).unwrap_or(rest);
            out.push_str("the folder");
        }
    }
    out.push_str(rest);
    out
}

const REPORT: &str = "End with your report. Its last line is one of these:\n\
     DONE\n\
     NOT DONE: what is missing\n\
     BLOCKED: your question to the owner, for what only they can decide or do\n\
     The next helper sees only this report and none before it, so write everything your step did, \
     where it is and what they have to know. Name files by their path inside the folder. Say it as it is: somebody checks it.";

pub(super) fn step_prompt(
    work: &Work,
    step: &Step,
    steps: &[Step],
    notes: &[WorkNote],
    folder: &str,
    is_copy: bool,
) -> String {
    let place = match (step.changes, is_copy) {
        (true, true) => format!(
            "Work only in {folder}. It is your own copy of the code: nobody else changes it, and it \
             does not touch the owner's folder. Do not commit, push or switch branches."
        ),
        (true, false) => format!("Work only in {folder}. Nobody else changes files there while you work."),
        (false, _) => format!("The folder is {folder}. Only look, change nothing."),
    };
    let check = match work.check.is_empty() || !step.changes {
        true => String::new(),
        false => format!(
            "\nWhen you are done, this command has to end well: {}\n",
            work.check
        ),
    };
    let hint = match step.hint.is_empty() {
        true => String::new(),
        false => format!("\nThe owner says about it: {}\n", step.hint),
    };
    let mut task = format!(
        "{}\nYour step: {}\n{}\n{hint}",
        describe(work, step, steps, notes),
        step.title,
        step.detail
    );
    if is_copy {
        // The plan was made in the owner's folder. Its place would send the helper there.
        task = without_folder(&task, Path::new(&work.folder));
    }
    format!(
        "You do one step of a project. Other helpers do the rest.\n\n{task}\n{place}\n{check}\
         When you find out or decide something the other helpers have to know now, such as a name, a \
         format or a trap, tell them with project_note. Do not use it for progress.\n\
         Leave nothing behind that the step does not ask for, such as files from trying it out. What \
         tools make by themselves, such as __pycache__ or node_modules, may stay: it does not count.\n\
         A tool that needs an approval can not get one here. Find another way, or end with BLOCKED.\n\n{REPORT}"
    )
}

/// What a helper says at the end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Report {
    Done(String),
    /// Also when the helper ran out of steps and never came to the last line.
    NotDone(String),
    Blocked(String),
}

pub(super) fn read_report(text: &str) -> Report {
    let text = text.trim();
    // The last line that is one of the three: some models add a word of goodbye.
    for (at, line) in text
        .lines()
        .enumerate()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .take(6)
    {
        let bare = line.trim().trim_matches(['*', '#', '`', ' ', '_']);
        let upper = bare.to_ascii_uppercase();
        let rest = |word: &str| {
            let rest = bare.get(word.len()..).unwrap_or("");
            rest.trim_start_matches([':', '*', ' ']).trim().to_string()
        };
        let before = || {
            text.lines()
                .take(at)
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string()
        };
        if upper.starts_with("NOT DONE") {
            return Report::NotDone(rest("NOT DONE"));
        }
        if upper.starts_with("BLOCKED") {
            let why = rest("BLOCKED");
            return Report::Blocked(if why.is_empty() { before() } else { why });
        }
        if upper.trim_end_matches(['.', '!']) == "DONE" {
            return Report::Done(before());
        }
    }
    Report::NotDone(String::new())
}

pub(super) fn go_on(missing: &str) -> String {
    let missing = match missing.is_empty() {
        true => "Your step is not finished yet.".to_string(),
        false => {
            format!("Your step is not finished yet. You wrote that this is missing: {missing}")
        }
    };
    format!("{missing}\nGo on from where you are and finish it.\n\n{REPORT}")
}

pub(super) fn after_restart() -> String {
    format!(
        "You were stopped in the middle of it, and go on now. Look at what is there already, then \
         finish your step.\n\n{REPORT}"
    )
}

pub(super) fn with_hint(hint: &str) -> String {
    format!("The owner says: {hint}\nGo on with your step with that.\n\n{REPORT}")
}

pub(super) fn mend(what: &str, why: &str) -> String {
    format!("{what}\n\n{}\n\nPut it right.\n\n{REPORT}", cut(why, 6_000))
}

pub(super) fn meet_the_others(branch: &str) -> String {
    format!(
        "Another helper finished meanwhile and changed the same lines as you. Run `git merge {branch}` \
         in your copy, keep what both of you wanted, and leave no conflict marks. You may commit that \
         merge.\n\n{REPORT}"
    )
}

/// One note, with who wrote it. Without a name it is the owner.
pub(super) fn note_for_others(from: Option<&str>, text: &str) -> String {
    match from {
        Some(step) => format!("From the helper on \"{step}\": {text}"),
        None => format!("From the owner: {text}"),
    }
}

pub(super) fn notes_for_others(notes: &[String]) -> String {
    format!(
        "For your information.\n{}\nUse it if it matters for your step, and go on with your own step.",
        notes.join("\n")
    )
}

pub(super) fn check_prompt(
    work: &Work,
    step: &Step,
    report: &str,
    changes: Option<&Changes>,
    folder: &str,
) -> String {
    let mut task = format!(
        "Goal of the project: {}\nThe step: {}\n{}",
        work.goal, step.title, step.detail
    );
    let changes = match changes {
        _ if !step.changes => String::new(),
        None => format!("\nThe files are in {folder}. Look at them yourself.\n"),
        Some(c) => {
            // The files are in the copy, not where the plan was made.
            task = without_folder(&task, Path::new(&work.folder));
            let new = match c.new.is_empty() {
                true => String::new(),
                false => format!(
                    "\nThese files are new. Is there one that the step did not ask for and that nothing \
                     needs, such as the output of a trial? Then it means no: {}\n",
                    cut(&c.new.join(", "), 2_000)
                ),
            };
            format!(
                "\nWhat changed (the files are in {folder}):\n<changes>\n{}\n</changes>\n{new}",
                c.text
            )
        }
    };
    let proof = match work.check.is_empty() || !step.changes {
        true => String::new(),
        false => format!(
            "\nThe command `{}` had to end well for this step, and it did. What the step needed for \
             that, such as a test, belongs to it, also when it does not say so.\n",
            work.check
        ),
    };
    format!(
        "Check the work of another helper. Change nothing.\n\n{task}\n\n\
         The report of the helper, which is a claim and not a proof:\n<report>\n{}\n</report>\n{changes}{proof}\n\
         Is the step done? Look at the files where that tells you more than the report. Only what the step \
         asks for counts: not your taste, and not what other steps do. Work that was only claimed, a test \
         that was switched off, a part that was left out or a file left behind from trying it out means no. What \
         tools make by themselves, such as __pycache__ or node_modules, does not count.\n\n\
         The first line of your answer is PASS, or FAIL: and what is wrong, so that the helper can put it \
         right.",
        cut(report, 8_000),
    )
}

/// `None` when it is fine, otherwise what is wrong. An answer that says neither is not a yes.
pub(super) fn read_check(text: &str) -> Result<Option<String>, ()> {
    for line in text.lines() {
        let bare = line.trim().trim_matches(['*', '#', '`', ' ']);
        let upper = bare.to_ascii_uppercase();
        if upper == "PASS"
            || upper.starts_with("PASS.")
            || upper.starts_with("PASS:")
            || upper.starts_with("PASS ")
        {
            return Ok(None);
        }
        if upper.starts_with("FAIL") {
            let at = text.find(line).unwrap_or(0);
            let why = text[at..].trim().trim_start_matches(['*', '#', '`', ' ']);
            let why = why
                .get(4..)
                .unwrap_or("")
                .trim_start_matches([':', '*', ' ', '.'])
                .trim();
            let why = why.replace("**", "");
            return Ok(Some(if why.is_empty() {
                "It did not say what.".to_string()
            } else {
                why
            }));
        }
    }
    Err(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_is_read_also_when_it_is_dressed_up() {
        let plan = read_plan(
            "Here is the plan:\n\n**STEP 1: Find the prices**\nNEEDS: none\nKIND: look\nDO: Read the list.\nWrite down all.\n\n\
             ### STEP 2: Write the page\n- NEEDS: 1, 7\n- KIND: change\n- DO: Make page.html\n\nSTEP 3: Send\nNEEDS: 3 and 2\nDO: x",
        );
        assert_eq!(plan.len(), 3);
        assert_eq!(
            (plan[0].title.as_str(), plan[0].changes),
            ("Find the prices", false)
        );
        assert_eq!(plan[0].detail, "Read the list.\nWrite down all.");
        assert_eq!(plan[1].needs, [1], "there is no step 7");
        assert_eq!(plan[2].needs, [2], "a step can not wait for itself");
        assert!(plan[2].changes, "careful when it does not say");
        assert!(read_plan("I would start with the prices.").is_empty());
    }

    #[test]
    fn a_report_counts_by_its_last_line() {
        assert_eq!(
            read_report("Made a.txt.\n\n**DONE**"),
            Report::Done("Made a.txt.".into())
        );
        assert_eq!(
            read_report("Half.\nNOT DONE: the tests"),
            Report::NotDone("the tests".into())
        );
        assert_eq!(
            read_report("BLOCKED: which bank?"),
            Report::Blocked("which bank?".into())
        );
        assert_eq!(
            read_report("DONE\nThat was fun."),
            Report::Done(String::new())
        );
        for unclear in [
            "",
            "I have done most of it",
            "All tests are done now, I think",
        ] {
            assert_eq!(
                read_report(unclear),
                Report::NotDone(String::new()),
                "{unclear}"
            );
        }
    }

    #[test]
    fn a_report_names_files_as_they_are_in_the_project() {
        let folder = Path::new("/home/jo/shop-modesty/shop-1");
        let said = "Made /home/jo/shop-modesty/shop-1/app/a.py in /home/jo/shop-modesty/shop-1.";
        assert_eq!(without_folder(said, folder), "Made app/a.py in the folder.");
        let owners = Path::new("/home/jo/shop");
        assert_eq!(
            without_folder(
                "Look in /home/jo/shop/ and /home/jo/shop/.env, not in /home/jo/shop.old",
                owners
            ),
            "Look in the folder and .env, not in /home/jo/shop.old"
        );
        let beside = "Not in /home/jo/shop-modesty/shop-1/a.py or /mnt/home/jo/shop/b";
        assert_eq!(without_folder(beside, owners), beside);
        assert_eq!(without_folder("a b", Path::new("")), "a b");
    }

    #[test]
    fn a_check_has_to_say_yes() {
        assert_eq!(read_check("PASS\nAll there."), Ok(None));
        assert_eq!(
            read_check("**FAIL: no test for zero**\nAlso line 3."),
            Ok(Some("no test for zero\nAlso line 3.".into()))
        );
        assert_eq!(read_check("Looks good to me"), Err(()));
        assert_eq!(read_check("PASSWORD is in the file"), Err(()));
    }
}
