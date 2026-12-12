//! What the chat is told: progress lines, the plan, and the final report
//! with the tokens per department. Moved from `company.rs` (H-company-split,
//! no logic change).

use super::orders::{Job, State};
use super::review::{qa_verdict_line, QaVerdict};
use super::staffing::Dept;
use super::text::{body, first_line};
use crate::server::{ServerEvent, Shared};
use std::collections::HashMap;

/// Stream one line of progress to the chat.
pub(super) fn say(st: &Shared, session_id: &str, text: String) {
    let _ = st.events.send(ServerEvent::AssistantDelta { session_id: session_id.to_string(), text });
}

/// Stream the merged plan: one numbered line per work order.
pub(super) fn announce_plan(st: &Shared, session_id: &str, jobs: &[Job]) {
    say(st, session_id, format!("[company] plan: {} work order(s)\n", jobs.len()));
    for (n, job) in jobs.iter().enumerate() {
        let mut line = format!("  {}. [{}] {}", n + 1, job.order.dept.name(), job.order.title.replace('\n', " "));
        if !job.order.files.is_empty() {
            line.push_str(&format!(" — {}", job.order.files.join(", ")));
        }
        if job.wave > 0 {
            line.push_str(" (after the order that shares its file)");
        }
        say(st, session_id, format!("{line}\n"));
    }
}

/// The tokens (in and out) each department's agents used.
pub(super) async fn tokens_by_dept(st: &Shared, staff: Vec<(Dept, String)>) -> HashMap<Dept, u64> {
    st.db
        .run(move |db| {
            let mut by: HashMap<Dept, u64> = HashMap::new();
            for (dept, id) in &staff {
                let used = db.usage_totals(Some(id), None).map(|u| u.input + u.output).unwrap_or(0);
                *by.entry(*dept).or_default() += used;
            }
            Ok(by)
        })
        .await
        .unwrap_or_default()
}

/// New (T-R2): the run's one-line result, for the summary and for the
/// run's end (`RunFinished`'s message, both on `/company` in
/// `frontend::kick_company` and on the automatic path in `server::run`).
/// Before, the summary said "QA: <QA's raw first line>" and counted only
/// `Open`, so a QA FAIL, unreviewed work and QA findings nobody owned all
/// read as done, and the automatic company ended with no message at all.
/// `qa`: `None` = QA did not run, `Some(None)` = QA gave no verdict.
/// `unowned`: QA findings no order owns; they count as open.
pub(super) fn headline(jobs: &[Job], qa: Option<Option<QaVerdict>>, unowned: usize) -> String {
    let word = match qa {
        None => "QA did not run",
        Some(None) => "QA gave no verdict",
        Some(Some(QaVerdict::Pass)) => "QA: PASS",
        Some(Some(QaVerdict::Fail)) => "QA: FAIL",
    };
    let count = |f: fn(State) -> bool| jobs.iter().filter(|j| f(j.state)).count();
    let approved = count(|s| s == State::Approved);
    let unreviewed = count(|s| matches!(s, State::Unreviewed | State::Reported));
    let open = count(|s| matches!(s, State::Open | State::Rework)) + unowned;
    let mut line = format!("[company] {word} · {approved} approved, {unreviewed} not reviewed, {open} open");
    if unowned > 0 {
        line.push_str(&format!(" ({unowned} QA finding(s) with no owner)"));
    }
    line
}

/// The final message: the headline, then each department with its orders
/// and what it cost, then QA's other lines.
pub(super) fn synthesis(
    goal: &str,
    depts: &[Dept],
    jobs: &[Job],
    qa: &str,
    headline: &str,
    tokens: &HashMap<Dept, u64>,
    secs: u64,
) -> String {
    let mut out = format!("[company] results for: {goal}\n{headline}\n");
    out.push_str(&format!("[company] {} work order(s), {secs}s\n", jobs.len()));
    for dept in depts {
        let used = tokens.get(dept).copied().unwrap_or(0);
        let mine: Vec<&Job> = jobs.iter().filter(|j| j.order.dept == *dept).collect();
        out.push_str(&format!("\n{} — {} tokens\n", dept.name(), used));
        for job in mine {
            // What the worker said, or (sent back, open) what is wrong.
            let said = match job.state {
                State::Approved | State::Unreviewed | State::Reported => first_line(body(&job.report)),
                State::Rework | State::Open => first_line(&job.notes),
            };
            out.push_str(&format!("- [{}] {}: {said}\n", job.state.as_str(), job.order.title.replace('\n', " ")));
        }
    }
    // QA's lines besides its verdict line (all of them when it gave none).
    let verdict_at = qa_verdict_line(qa).map(|(at, _)| at);
    let rest: Vec<&str> = qa
        .lines()
        .enumerate()
        .filter(|(n, l)| Some(*n) != verdict_at && !l.trim().is_empty())
        .map(|(_, l)| l)
        .collect();
    if !rest.is_empty() {
        out.push_str(&format!("\nQA notes:\n{}\n", rest.join("\n")));
    }
    out
}
