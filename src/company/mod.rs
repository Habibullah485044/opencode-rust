//! Company mode (`/company <goal>`): one large task, run the way a company
//! runs a project. Design: docs/company-mode.md.
//!
//! - The main chat is the CEO: it decides which departments work on the task.
//! - A director per department turns the goal into work orders and checks
//!   the work that comes back. Directors do not edit files.
//! - A worker does one work order.
//!
//! The process is code, the judgment is the model's. The steps, the routing
//! and the limits below are Rust (like `/team`, `crate::team`); a model is
//! asked only what it is good at: which departments, what the plan is,
//! whether the work is good. A weak model with a small context cannot run a
//! ten-step protocol over a dozen agents, and it cannot hold their reports:
//! here each agent reads a clipped piece of the others' reports, never all.
//!
//! Every agent is a direct child of the main chat (`subagent::run_role`;
//! subagents cannot spawn), and takes a running place like any spawned
//! agent, so at most `agent.max_subagents` work at the same time. A director
//! "has" workers only on paper: the work order names its department, and
//! that worker's report is sent to that director.
//!
//! Parts (H-company-split, no logic change): `staffing` (departments, the
//! CEO's step, `auto`), `orders` (work orders, waves, the planning step
//! `collect`), `review` (how agents ended, directors' reviews, QA's task),
//! `report` (progress lines, the final report), `text` (helpers). This file
//! keeps the run itself.

// New (F-ceo-5): the owner intake before a company the owner asked for.
pub mod intake;
mod orders;
mod report;
mod review;
mod staffing;
#[cfg(test)]
mod tests;
mod text;

use crate::agents::AgentMode;
use crate::db::Part;
use crate::server::Shared;
use crate::subagent;
use anyhow::Result;
use futures::future::join_all;
use orders::{collect, worker_task, State};
use report::{say, synthesis, tokens_by_dept};
use review::{
    director_ended, qa_again_message, qa_apply, qa_reply, qa_task, review, touched_of, worker_ended, QaStep, Seen,
    QA_REWORK_LEAD, REWORK_LEAD,
};
use staffing::decide;
pub use staffing::{auto, Dept};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use text::{body, clip};

// New (H-company-split): for examples (orders_check, staffing_check) that
// measure the parsers and the waves; not an API for the rest of the app.
#[doc(hidden)]
pub use orders::{parse_orders, same_file_key, waves, Order};
#[doc(hidden)]
pub use staffing::{parse_staffing, Staffing, CEO_STAFFING};
// New (T-R0): for examples/review_bench.rs (bench/company_review).
#[doc(hidden)]
pub use review::{
    bench_baseline, bench_judge, bench_qa_route, bench_review_message, Baseline, BenchOrder, BenchQa, BenchVerify,
};

/// Times an order goes back to its worker before it is reported as open.
const MAX_REWORK_ROUNDS: usize = 2;
/// Longest piece of one agent's report handed to another agent, in
/// characters: directors and QA may run on a small context.
const MAX_PASSED_CHARS: usize = 1500;

/// How a `/company` call ended.
pub enum Outcome {
    /// The CEO found the task too small for a company (its reason): the
    /// caller runs it as a normal message. Nothing was stored in the chat.
    Small(String),
    /// The run's summary, already stored and streamed.
    Done(String),
}

fn stopped(abort: &AtomicBool) -> bool {
    abort.load(Ordering::SeqCst)
}

/// Run `goal` as a company: staffing, briefs, plans, work, review, rework,
/// QA and the report. See the module text.
pub async fn run_company(st: &Shared, session_id: &str, goal: &str, abort: Arc<AtomicBool>) -> Result<Outcome> {
    run_company_as(st, session_id, goal, &format!("/company {goal}"), true, abort).await
}

/// [`run_company`], with `said` stored as the user's message: the typed
/// `/company …` line, or the user's own words when the app started the
/// company by itself ([`auto`]). `asked` (New, B-ceo-1): the owner asked
/// for a company, so the CEO's "small" does not hand it back
/// ([`staffing::decide`]).
async fn run_company_as(
    st: &Shared,
    session_id: &str,
    goal: &str,
    said: &str,
    asked: bool,
    abort: Arc<AtomicBool>,
) -> Result<Outcome> {
    // Like /team: plan mode is read-only, and workers edit files.
    if st.mode_for(session_id) == AgentMode::Plan {
        anyhow::bail!("/company is not available in plan mode: workers can edit files. Switch with /build first.");
    }
    let abort: &AtomicBool = &abort;
    let started = Instant::now();
    // New (T-R2): an older run's headline is never this run's.
    with_headlines(|m| m.remove(session_id));

    // 1. STAFFING — the CEO sizes the task and picks the departments
    // (`staffing::decide`, H-company-split).
    let staffing = match decide(st, session_id, goal, said, asked, abort).await? {
        Ok(staffing) => staffing,
        Err(why) => return Ok(Outcome::Small(why)),
    };

    // Every agent of the run, by department: for the tokens in the report.
    let mut staff: Vec<(Dept, String)> = Vec::new();

    // 2. BRIEFS — what done means (Product) and the facts (Research).
    let briefers: Vec<Dept> =
        staffing.depts.iter().copied().filter(|d| matches!(d, Dept::Product | Dept::Research)).collect();
    let task = format!("The company's task:\n\n{goal}");
    let runs = join_all(briefers.iter().map(|d| subagent::run_role(st, session_id, d.director(), &task, abort))).await;
    let (mut acceptance, mut facts) = (String::new(), String::new());
    for (dept, run) in briefers.iter().zip(runs) {
        let Some(ended) = director_ended(st, session_id, *dept, run, &mut staff) else { continue };
        if ended.done {
            let text = clip(body(&ended.report), MAX_PASSED_CHARS);
            match dept {
                Dept::Product => acceptance = text,
                _ => facts = text,
            }
        }
    }
    if stopped(abort) {
        anyhow::bail!("stopped");
    }

    // 3. PLANS and 4. MERGE — the directors' work orders, in waves
    // (`orders::collect`, H-company-split).
    let (directors, mut jobs) =
        collect(st, session_id, goal, &acceptance, &facts, &staffing.depts, &mut staff, abort).await?;

    // 5. WORK — a worker per order; a wave at a time, each wave in parallel.
    // New (T-R1): first a copy of every order's files, to show each
    // director what its workers really changed.
    let mut seen = Seen::before_work(st, session_id, &jobs).await;
    let last_wave = jobs.iter().map(|j| j.wave).max().unwrap_or(0);
    for wave in 0..=last_wave {
        let turn: Vec<usize> = (0..jobs.len()).filter(|&i| jobs[i].wave == wave).collect();
        let tasks: Vec<String> = turn.iter().map(|&i| worker_task(goal, &acceptance, &jobs[i].order)).collect();
        let runs = join_all(
            turn.iter()
                .zip(&tasks)
                .map(|(&i, task)| subagent::run_role(st, session_id, jobs[i].order.dept.worker(), task, abort)),
        )
        .await;
        for (&i, run) in turn.iter().zip(runs) {
            worker_ended(st, session_id, i, &mut jobs[i], run, &mut staff);
        }
        if stopped(abort) {
            anyhow::bail!("stopped");
        }
    }

    // 6. REVIEW — each director judges its own workers' reports, with the
    // facts: its files against the copy, and (New, T-R1) the project's
    // check, run once here.
    seen.check(st, session_id, 0, abort).await;
    let reported: Vec<usize> = (0..jobs.len()).filter(|&i| jobs[i].state == State::Reported).collect();
    review(st, session_id, &directors, &mut jobs, &reported, &seen, abort).await;

    // 7. REWORK — back to the same worker (it keeps its context), then to
    // the director again. Bounded: after the last round it is reported open.
    // New (T-R2): each order counts its own rounds (`Job.rounds`), so QA
    // can send work back later within the same limit.
    let mut rounds_done = 0;
    for round in 1..=MAX_REWORK_ROUNDS {
        if stopped(abort) {
            anyhow::bail!("stopped");
        }
        let again: Vec<usize> = (0..jobs.len())
            .filter(|&i| {
                jobs[i].state == State::Rework && jobs[i].worker.is_some() && jobs[i].rounds < MAX_REWORK_ROUNDS
            })
            .collect();
        if again.is_empty() {
            break;
        }
        say(st, session_id, format!("[company] rework round {round}: {} order(s)\n", again.len()));
        send_back(st, session_id, &mut jobs, &again, last_wave, REWORK_LEAD, &mut staff, abort).await;
        rounds_done = round;
        // The check again only if a file changed in this round.
        seen.check(st, session_id, round, abort).await;
        let reported: Vec<usize> = again.into_iter().filter(|&i| jobs[i].state == State::Reported).collect();
        review(st, session_id, &directors, &mut jobs, &reported, &seen, abort).await;
    }
    for job in jobs.iter_mut().filter(|j| j.state == State::Rework) {
        job.state = State::Open;
    }
    if stopped(abort) {
        anyhow::bail!("stopped");
    }

    // 8. QA — independent of the people who did the work. New (T-R2): QA
    // gets the check's last result; the orders its FAIL findings name go
    // back to their workers once (within each order's limit), then QA looks
    // again, so QA runs at most twice. Before, QA's word changed nothing.
    say(st, session_id, "[company] QA is checking the result\n".to_string());
    let task = qa_task(goal, &acceptance, &jobs, &seen.checks_text());
    let root = seen.root().to_path_buf();
    // QA's last reply and what it did; `None`: QA did not run.
    let mut qa: Option<(String, QaStep)> = None;
    let mut qa_id = None;
    match subagent::run_role(st, session_id, Dept::Qa.director(), &task, abort).await {
        Ok(ended) => {
            staff.push((Dept::Qa, ended.id.clone()));
            qa_id = Some(ended.id.clone());
            let text = qa_reply(&ended);
            let touched = touched_of(&jobs);
            let step = qa_apply(&mut jobs, &text, &touched, Some(&root), false);
            qa = Some((text, step));
        }
        Err(e) => say(st, session_id, format!("[company] QA did not run: {e:#}\n")),
    }
    if stopped(abort) {
        anyhow::bail!("stopped");
    }
    let back = qa.as_ref().map(|(_, step)| step.back.clone()).unwrap_or_default();
    if let (false, Some(qa_id)) = (back.is_empty(), qa_id) {
        let titles: Vec<String> = back.iter().map(|&i| jobs[i].order.title.replace('\n', " ")).collect();
        say(st, session_id, format!("[company] QA sent {} order(s) back: {}\n", back.len(), titles.join("; ")));
        let before: Vec<State> = back.iter().map(|&i| jobs[i].state).collect();
        send_back(st, session_id, &mut jobs, &back, last_wave, QA_REWORK_LEAD, &mut staff, abort).await;
        // QA, not the director, judges the redone work: a finished one keeps
        // the state it had, an unfinished one is open.
        for (&i, was) in back.iter().zip(before) {
            jobs[i].state = match jobs[i].state {
                State::Reported => was,
                State::Rework => State::Open,
                now => now,
            };
        }
        if stopped(abort) {
            anyhow::bail!("stopped");
        }
        seen.check(st, session_id, rounds_done + 1, abort).await;
        say(st, session_id, "[company] QA is checking the result again\n".to_string());
        let message = qa_again_message(&jobs, &back, &seen.checks_text());
        qa = Some(match subagent::ask_again(st, session_id, &qa_id, &message, abort).await {
            Ok(ended) => {
                let text = qa_reply(&ended);
                let touched = touched_of(&jobs);
                let step = qa_apply(&mut jobs, &text, &touched, Some(&root), true);
                (text, step)
            }
            // The redone work has no verdict.
            Err(e) => {
                say(st, session_id, format!("[company] QA's second look did not run: {e:#}\n"));
                (String::new(), QaStep::default())
            }
        });
        if stopped(abort) {
            anyhow::bail!("stopped");
        }
        // New (T-R2, QA 03:05): QA's second look did not run or gave no
        // verdict (an error, no reply): nobody checked the fix QA asked
        // for, so the redone orders are "not reviewed", never the state
        // they had before QA's FAIL (often "approved").
        if qa.as_ref().is_some_and(|(_, step)| step.verdict.is_none()) {
            for &i in &back {
                if jobs[i].state != State::Open {
                    jobs[i].state = State::Unreviewed;
                }
            }
        }
    }

    // 9. REPORT — by department, with what each one cost.
    let headline = match &qa {
        Some((_, step)) => report::headline(&jobs, Some(step.verdict), step.unowned.len()),
        None => report::headline(&jobs, None, 0),
    };
    let notes = qa.as_ref().map(|(text, _)| clip(body(text), MAX_PASSED_CHARS)).unwrap_or_default();
    let tokens = tokens_by_dept(st, staff).await;
    let summary = synthesis(goal, &staffing.depts, &jobs, &notes, &headline, &tokens, started.elapsed().as_secs());
    let (sid, text) = (session_id.to_string(), summary.clone());
    st.db.run(move |db| db.add_message(&sid, "assistant", &[Part::Text { text }])).await?;
    say(st, session_id, summary.clone());
    with_headlines(|m| m.insert(session_id.to_string(), headline));
    Ok(Outcome::Done(summary))
}

/// Send `again` back to their workers with `lead` and each order's notes, a
/// wave at a time, and count the round on each order. Moved out of step 7
/// (New, T-R2) so QA's round asks the same way.
#[allow(clippy::too_many_arguments)]
async fn send_back(
    st: &Shared,
    session_id: &str,
    jobs: &mut [orders::Job],
    again: &[usize],
    last_wave: usize,
    lead: &str,
    staff: &mut Vec<(Dept, String)>,
    abort: &AtomicBool,
) {
    for wave in 0..=last_wave {
        let turn: Vec<usize> = again.iter().copied().filter(|&i| jobs[i].wave == wave).collect();
        let asks: Vec<(String, String)> = turn
            .iter()
            .map(|&i| {
                let message = format!("{lead}\n\n{}\n\nFix it, check it, and report what you changed.", jobs[i].notes);
                (jobs[i].worker.clone().unwrap_or_default(), message)
            })
            .collect();
        let runs =
            join_all(asks.iter().map(|(id, message)| subagent::ask_again(st, session_id, id, message, abort))).await;
        for (&i, run) in turn.iter().zip(runs) {
            jobs[i].rounds += 1;
            worker_ended(st, session_id, i, &mut jobs[i], run, staff);
        }
    }
}

/// New (T-R2): each chat's last company headline (`report::headline`),
/// until the run's end takes it. The automatic path (`staffing::auto`,
/// `intake::resume`) hands back only "the summary is in the chat", and
/// server::run sends the run's `RunFinished`: it takes the headline here.
fn with_headlines<T>(f: impl FnOnce(&mut HashMap<String, String>) -> T) -> T {
    static MAP: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    f(&mut MAP.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner()))
}

/// The headline of the company that just ended in `session_id`, once: what
/// `RunFinished` says (`frontend::kick_company`, `server::run`).
pub fn take_headline(session_id: &str) -> Option<String> {
    with_headlines(|m| m.remove(session_id))
}
