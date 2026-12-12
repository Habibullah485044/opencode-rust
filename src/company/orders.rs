//! Work orders: what a planning director is asked, reading its orders, the
//! waves that keep two workers off one file, a worker's task, and an
//! order's state through the run (`Job`, `State`). Moved from `company.rs`
//! (H-company-split, no logic change).

use super::report::{announce_plan, say};
use super::review::director_ended;
use super::staffing::Dept;
use super::stopped;
use super::text::first_json;
use crate::server::Shared;
use crate::subagent;
use anyhow::Result;
use futures::future::join_all;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

/// Most work orders one director may issue.
pub(super) const MAX_ORDERS_PER_DIRECTOR: usize = 6;
/// Most work orders one run hands out.
const MAX_ORDERS: usize = 12;

const ORDER_FORMAT: &str = "Reply ONLY with a JSON array of 1-6 work orders: \
[{\"title\": string, \"files\": [paths the worker may change], \"instructions\": string, \
\"done_when\": string}]. One worker does one order and cannot see this chat: put everything it \
needs in the instructions. Keep orders independent. Never put one file in two orders unless the \
second must follow the first. Fewer, complete orders beat many small ones.";

/// One work order: a director's task for one worker.
#[derive(Debug, Clone, PartialEq)]
pub struct Order {
    pub title: String,
    pub dept: Dept,
    /// The files the worker may change, as the director wrote them.
    pub files: Vec<String>,
    pub instructions: String,
    pub done_when: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    /// The worker reported; its director has not judged it yet.
    Reported,
    Approved,
    /// The director (or a run that did not finish) sent it back.
    Rework,
    /// Done, but its director gave no verdict.
    Unreviewed,
    /// Still not right after the rework rounds, or never started.
    Open,
}

impl State {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            State::Reported => "reported",
            State::Approved => "approved",
            State::Rework => "rework",
            State::Unreviewed => "not reviewed",
            State::Open => "open",
        }
    }
}

/// A work order on its way through the run.
pub(super) struct Job {
    pub(super) order: Order,
    /// Orders that share a file take turns: this one runs after every
    /// order of a lower wave it shares a file with.
    pub(super) wave: usize,
    /// The worker's agent id, once it started.
    pub(super) worker: Option<String>,
    pub(super) report: String,
    pub(super) state: State,
    /// What the director wants changed, or why it is open.
    pub(super) notes: String,
    /// New (T-R2): times this order went back to its worker, by its
    /// director or by QA. Before, the limit was a global round loop, so QA
    /// had no room to send work back and nothing knew how often an order
    /// had been redone; at `MAX_REWORK_ROUNDS` it is reported open.
    pub(super) rounds: usize,
}

/// Steps 3 and 4 of a run, extracted from `run_company_as` (H-company-split,
/// no logic change): the directors that plan work write their work orders,
/// and orders that share a file take turns. The planning directors' agent
/// ids (they review later) and the jobs.
#[allow(clippy::too_many_arguments)]
pub(super) async fn collect(
    st: &Shared,
    session_id: &str,
    goal: &str,
    acceptance: &str,
    facts: &str,
    depts: &[Dept],
    staff: &mut Vec<(Dept, String)>,
    abort: &AtomicBool,
) -> Result<(HashMap<Dept, String>, Vec<Job>)> {
    // 3. PLANS — the directors that plan work write their work orders.
    let planners: Vec<Dept> = depts.iter().copied().filter(|d| d.plans_work()).collect();
    let task = planning_task(goal, acceptance, facts, &planners);
    let runs = join_all(planners.iter().map(|d| subagent::run_role(st, session_id, d.director(), &task, abort))).await;
    let mut directors: HashMap<Dept, String> = HashMap::new();
    let mut orders: Vec<Order> = Vec::new();
    for (dept, run) in planners.iter().zip(runs) {
        let Some(ended) = director_ended(st, session_id, *dept, run, staff) else { continue };
        // New (B-report-cap): orders are read from the director's whole reply
        // (`Ended.text`), not the 4000-char report. A plan with 6 orders is
        // longer than that, and the cut JSON parsed to nothing (dispatch_bench
        // bigplan: 6 orders lost before, 0 after).
        let mut found = parse_orders(&ended.text, *dept);
        if found.is_empty() && ended.done && !stopped(abort) {
            // A director that wrote prose is asked once more, then left out.
            let again = subagent::ask_again(st, session_id, &ended.id, ORDER_FORMAT, abort).await;
            found = again.map(|e| parse_orders(&e.text, *dept)).unwrap_or_default();
        }
        if found.is_empty() {
            say(st, session_id, format!("[company] {} director gave no work orders\n", dept.name()));
        }
        directors.insert(*dept, ended.id);
        orders.extend(found);
    }
    if stopped(abort) {
        anyhow::bail!("stopped");
    }
    if orders.is_empty() {
        // Nothing usable from any director: one order, the goal itself
        // (what /team does when its planner gives nothing).
        let dept = planners.first().copied().unwrap_or(Dept::Engineering);
        let instructions = goal.chars().take(2000).collect();
        orders.push(Order { title: "task".into(), dept, files: Vec::new(), instructions, done_when: String::new() });
    }
    // New (B-dedup): one worker per piece of work. Seen live (2026-11-24,
    // 0.2.6, a one-page bakery site): the Engineering and the Design
    // director each ordered "build the site (index.html + styles.css)";
    // the orders only took turns, so the site was built twice (~620k
    // tokens). An order whose files another order already covers is
    // folded into it, with both directors' instructions.
    let (mut orders, folded) = fold_covered(orders);
    for line in &folded {
        say(st, session_id, format!("[company] {line}\n"));
    }
    orders.truncate(MAX_ORDERS);

    // 4. MERGE — code, not a model: orders that share a file take turns.
    let waves = waves(&orders);
    let jobs: Vec<Job> = orders
        .into_iter()
        .zip(waves)
        .map(|(order, wave)| Job {
            order,
            wave,
            worker: None,
            report: String::new(),
            state: State::Open,
            notes: String::new(),
            rounds: 0,
        })
        .collect();
    announce_plan(st, session_id, &jobs);
    Ok((directors, jobs))
}

/// What a director that plans work is asked: the goal, what done means,
/// the facts, who else plans, and the order format.
fn planning_task(goal: &str, acceptance: &str, facts: &str, planners: &[Dept]) -> String {
    let mut task = format!("The company's task:\n\n{goal}");
    if !acceptance.is_empty() {
        task.push_str(&format!("\n\n## Done means (from the Product director)\n\n{acceptance}"));
    }
    if !facts.is_empty() {
        task.push_str(&format!("\n\n## Facts (from the Research director)\n\n{facts}"));
    }
    // New (B-dedup): each director plans at the same time and cannot see
    // the others, so without this both Engineering and Design ordered the
    // whole site (seen live 2026-11-24). `fold_covered` still catches it.
    if planners.len() > 1 {
        let names: Vec<&str> = planners.iter().map(|d| d.name()).collect();
        task.push_str(&format!(
            "\n\n## Who plans what\n\nThese departments write work orders at the same time: {}. \
Plan ONLY your own department's part and never order the same files as another department. \
Design owns how it looks (styles, layout, visual assets); Engineering owns structure, \
behaviour and code. When one worker can do the whole task, only Engineering orders it and \
Design orders nothing.",
            names.join(", ")
        ));
    }
    task.push_str(&format!("\n\n## Your answer\n\nWrite the work orders for your department. {ORDER_FORMAT}"));
    task
}

#[cfg(test)]
pub(super) fn planning_task_for_test(goal: &str, acceptance: &str, facts: &str, planners: &[Dept]) -> String {
    planning_task(goal, acceptance, facts, planners)
}

/// New (B-dedup): folds an order whose files another order already covers
/// into that order, so one worker does the work once. Two orders merge when
/// one's file set (by `same_file_key`) is inside the other's; the merged
/// order keeps the larger file list and the owner of that list (the first
/// one when equal) and carries both directors' instructions. Orders that only
/// share some files still take turns (`waves`); orders without files are
/// never merged (nothing says they overlap). Returns the orders and one
/// line per merge for the chat.
pub fn fold_covered(orders: Vec<Order>) -> (Vec<Order>, Vec<String>) {
    // A merged order can grow to cover a third one ({x} + {x, y} now
    // covers {y}), so fold until nothing changes.
    let (mut orders, mut lines) = fold_once(orders);
    loop {
        let (next, more) = fold_once(orders);
        orders = next;
        if more.is_empty() {
            return (orders, lines);
        }
        lines.extend(more);
    }
}

fn fold_once(orders: Vec<Order>) -> (Vec<Order>, Vec<String>) {
    let keys = |o: &Order| -> Vec<String> {
        let mut k: Vec<String> = o.files.iter().map(|f| same_file_key(f)).collect();
        k.sort();
        k.dedup();
        k
    };
    let inside = |a: &[String], b: &[String]| !a.is_empty() && a.iter().all(|f| b.contains(f));
    let mut kept: Vec<Order> = Vec::new();
    let mut lines = Vec::new();
    for order in orders {
        let mine = keys(&order);
        let host = kept.iter().position(|k| {
            let theirs = keys(k);
            inside(&mine, &theirs) || inside(&theirs, &mine)
        });
        let Some(i) = host else {
            kept.push(order);
            continue;
        };
        let theirs = keys(&kept[i]);
        // The order with the larger file list keeps its files and owner.
        let (mut base, other) = if inside(&mine, &theirs) {
            (kept[i].clone(), order)
        } else {
            (order, kept[i].clone())
        };
        lines.push(format!(
            "\"{}\" ({}) is folded into \"{}\" ({}): the same files, so one worker does both",
            other.title,
            other.dept.name(),
            base.title,
            base.dept.name()
        ));
        if !other.instructions.is_empty() {
            base.instructions.push_str(&format!(
                "\n\nAlso, from the {} director (\"{}\"): {}",
                other.dept.name(),
                other.title,
                other.instructions
            ));
        }
        if !other.done_when.is_empty() && other.done_when != base.done_when {
            base.done_when = if base.done_when.is_empty() {
                other.done_when.clone()
            } else {
                format!("{}; {}", base.done_when, other.done_when)
            };
        }
        kept[i] = base;
    }
    (kept, lines)
}

/// A worker's whole task: it cannot see the chat or the other agents.
/// The desktop app's Office view reads the "Your work order:" and "Your
/// files (…):" lines for the desk's name tag (`gui::office::desk_label`).
pub(super) fn worker_task(goal: &str, acceptance: &str, order: &Order) -> String {
    let mut task = format!(
        "The company's task: {goal}\n\nYou work for the {} department. Your work order: {}\n\n{}",
        order.dept.name(),
        order.title,
        order.instructions
    );
    if !order.files.is_empty() {
        task.push_str(&format!(
            "\n\nYour files (change only these; other workers own the rest): {}",
            order.files.join(", ")
        ));
    }
    if !order.done_when.is_empty() {
        task.push_str(&format!("\n\nDone when: {}", order.done_when));
    }
    if !acceptance.is_empty() {
        task.push_str(&format!("\n\n## The whole task is done when\n\n{acceptance}"));
    }
    task
}

/// A director's work orders, at most `MAX_ORDERS_PER_DIRECTOR`. Entries
/// without a title are left out; `files` may be a list or one string.
pub fn parse_orders(text: &str, dept: Dept) -> Vec<Order> {
    let has_title = |v: &Value| v.get("title").and_then(Value::as_str).is_some();
    let Some(Value::Array(items)) = first_json(text, '[', |v| v.as_array().is_some_and(|a| a.iter().any(has_title)))
    else {
        return Vec::new();
    };
    let field = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string();
    items
        .iter()
        .filter_map(|v| {
            let title = field(v, "title");
            if title.is_empty() {
                return None;
            }
            let files: Vec<String> = match v.get("files") {
                Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                Some(Value::String(s)) => s.split(',').map(str::to_string).collect(),
                _ => Vec::new(),
            };
            let files = files.iter().map(|f| f.trim().to_string()).filter(|f| !f.is_empty()).collect();
            Some(Order { title, dept, files, instructions: field(v, "instructions"), done_when: field(v, "done_when") })
        })
        .take(MAX_ORDERS_PER_DIRECTOR)
        .collect()
}

/// A path as two directors would both write it, for comparing only.
pub fn same_file_key(path: &str) -> String {
    path.trim().replace('\\', "/").trim_start_matches("./").to_lowercase()
}

/// The wave of each order: 0 unless it shares a file with an earlier
/// order, then one after the latest of those. Two workers never hold the
/// same file at the same time, whatever the directors wrote.
pub fn waves(orders: &[Order]) -> Vec<usize> {
    let keys: Vec<Vec<String>> = orders.iter().map(|o| o.files.iter().map(|f| same_file_key(f)).collect()).collect();
    let mut out: Vec<usize> = Vec::with_capacity(orders.len());
    for i in 0..orders.len() {
        let wave = (0..i).filter(|&j| keys[i].iter().any(|f| keys[j].contains(f))).map(|j| out[j] + 1).max();
        out.push(wave.unwrap_or(0));
    }
    out
}
