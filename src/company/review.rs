//! How each agent's run ended, the directors' reviews and QA's task. Moved
//! from `company.rs` (H-company-split, no logic change).

use super::orders::{Job, State};
use super::report::say;
use super::staffing::Dept;
use super::text::{clip, first_json};
use super::MAX_PASSED_CHARS;
use crate::server::Shared;
use crate::subagent::{self, Ended};
use anyhow::Result;
use futures::future::join_all;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

const REVIEW_FORMAT: &str = "Reply ONLY with a JSON array, one entry per work order: \
[{\"title\": the order's title, \"verdict\": \"APPROVE\" or \"REWORK\", \"notes\": what to fix (for REWORK)}]. \
APPROVE when the order's done_when holds; REWORK only for a real problem.";

/// Note how a director's run ended; `None` when it never ran.
pub(super) fn director_ended(
    st: &Shared,
    session_id: &str,
    dept: Dept,
    run: Result<Ended>,
    staff: &mut Vec<(Dept, String)>,
) -> Option<Ended> {
    match run {
        Ok(ended) => {
            staff.push((dept, ended.id.clone()));
            let state = if ended.done { "done" } else { "failed" };
            say(st, session_id, format!("[company] {} director {state}\n", dept.name()));
            Some(ended)
        }
        Err(e) => {
            say(st, session_id, format!("[company] {} director failed: {e:#}\n", dept.name()));
            None
        }
    }
}

/// Record how a worker's run (its first, or a rework round) ended.
pub(super) fn worker_ended(
    st: &Shared,
    session_id: &str,
    n: usize,
    job: &mut Job,
    run: Result<Ended>,
    staff: &mut Vec<(Dept, String)>,
) {
    let title = job.order.title.replace('\n', " ");
    match run {
        Ok(ended) => {
            if job.worker.is_none() {
                staff.push((job.order.dept, ended.id.clone()));
            }
            job.worker = Some(ended.id);
            job.report = ended.report;
            if ended.done {
                job.state = State::Reported;
                say(st, session_id, format!("[company] worker {} ({title}) done\n", n + 1));
            } else {
                // Its work so far is kept in its session: the next round
                // has it go on instead of starting over.
                job.state = State::Rework;
                job.notes = "The run did not finish. Continue the task.".into();
                say(st, session_id, format!("[company] worker {} ({title}) failed\n", n + 1));
            }
        }
        Err(e) => {
            job.state = State::Open;
            job.notes = format!("{e:#}");
            say(st, session_id, format!("[company] worker {} ({title}) failed: {e:#}\n", n + 1));
        }
    }
}

/// Send each department's reported orders to its director and apply the
/// verdicts. An order whose department has no director, or whose director
/// gave no verdict for it, is "not reviewed" (QA still checks it).
pub(super) async fn review(
    st: &Shared,
    session_id: &str,
    directors: &HashMap<Dept, String>,
    jobs: &mut [Job],
    which: &[usize],
    seen: &Seen,
    abort: &AtomicBool,
) {
    // New (T-R1): the facts go with the reports (see `Seen`).
    let files = seen.files(jobs, which).await;
    let checks = checks_part(seen.checks.as_ref(), seen.checked_round);
    let mut asks: Vec<(Dept, Vec<usize>, String, String)> = Vec::new();
    for dept in Dept::ALL {
        let mine: Vec<usize> = which.iter().copied().filter(|&i| jobs[i].order.dept == dept).collect();
        if mine.is_empty() {
            continue;
        }
        match directors.get(&dept) {
            Some(id) => {
                let message = review_message(jobs, &mine, &files, &checks);
                asks.push((dept, mine, id.clone(), message));
            }
            None => mine.iter().for_each(|&i| jobs[i].state = State::Unreviewed),
        }
    }
    let runs =
        join_all(asks.iter().map(|(_, _, id, message)| subagent::ask_again(st, session_id, id, message, abort))).await;
    for ((dept, mine, id, _), run) in asks.iter().zip(runs) {
        // New (QA #26): verdicts are read from the director's whole reply
        // (`Ended.text`); `.report` is cut at 4000 chars, so a long review
        // lost its last verdicts.
        let mut verdicts = run.as_ref().map(|e| parse_verdicts(&e.text)).unwrap_or_default();
        // New (T-R1): a director that answered in prose is asked once more
        // for the format, like a planning director (`orders::collect`).
        // Before, its orders went straight to "not reviewed".
        if verdicts.is_empty() && run.as_ref().is_ok_and(|e| e.done) && !super::stopped(abort) {
            let again = subagent::ask_again(st, session_id, id, REVIEW_FORMAT, abort).await;
            verdicts = again.map(|e| parse_verdicts(&e.text)).unwrap_or_default();
        }
        let mut sent_back = 0;
        for (pos, &i) in mine.iter().enumerate() {
            let title = jobs[i].order.title.trim().to_lowercase();
            // By title; by position when the director kept the order and count.
            let verdict = verdicts
                .iter()
                .find(|v| v.title.trim().to_lowercase() == title)
                .or_else(|| verdicts.get(pos).filter(|_| verdicts.len() == mine.len()));
            match verdict {
                Some(v) if v.approve => jobs[i].state = State::Approved,
                Some(v) => {
                    jobs[i].state = State::Rework;
                    jobs[i].notes = match v.notes.trim() {
                        "" => "The director sent it back without saying why: check it against the work order.".into(),
                        notes => notes.to_string(),
                    };
                    sent_back += 1;
                }
                None => jobs[i].state = State::Unreviewed,
            }
        }
        let line =
            format!("[company] {} director reviewed {} order(s): {} sent back\n", dept.name(), mine.len(), sent_back);
        say(st, session_id, line);
    }
}

/// The message a director gets to review its workers: the project's check,
/// then per order its done_when, what its files look like against the
/// baseline (`files`, by job index) and a clipped piece of its worker's
/// report. New (T-R1): at most `REVIEW_MAX_CHARS` in all, each order an
/// equal share; a cut part says where the rest is (directors can read).
fn review_message(jobs: &[Job], mine: &[usize], files: &HashMap<usize, String>, checks: &str) -> String {
    let mut message = format!(
        "{REVIEW_LEAD} Check each one against its work order. Under each order: what its files look like now \
         against the company's own copy from before the work (so new files and bash writes show too), then the \
         worker's report. Trust the files over the report; read a file when you need more.\n"
    );
    message.push_str(checks);
    let fixed = message.chars().count() + REVIEW_FORMAT.chars().count() + 2;
    let share = REVIEW_MAX_CHARS.saturating_sub(fixed) / mine.len().max(1);
    for (n, &i) in mine.iter().enumerate() {
        let job = &jobs[i];
        let mut part = format!("\n## {}. {}\n", n + 1, clip(&job.order.title, 200));
        if !job.order.done_when.is_empty() {
            part.push_str(&format!("Done when: {}\n", clip(&job.order.done_when, 300)));
        }
        let seen = match files.get(&i) {
            _ if job.order.files.is_empty() => "(this order named no files)\n",
            Some(text) => text.as_str(),
            None => "(not compared)\n",
        };
        let room = share.saturating_sub(part.chars().count() + 20);
        let report_room = (room * 35 / 100).min(MAX_PASSED_CHARS).min(job.report.chars().count());
        let seen = clip_noted(seen, room.saturating_sub(report_room), "read the files for the rest");
        let report_room = room.saturating_sub(seen.chars().count()).min(MAX_PASSED_CHARS);
        part.push_str(&format!("Files:\n{seen}"));
        part.push_str(&format!(
            "Report:\n{}\n",
            clip_noted(&job.report, report_room, "the worker's chat has the rest")
        ));
        message.push_str(&part);
    }
    message.push_str(&format!("\n{REVIEW_FORMAT}"));
    message
}

/// QA's task: the goal, the acceptance list, what each order ended as and
/// (New, T-R2) the project's check as the company last ran it (`checks`,
/// from `Seen::checks_text`), so QA does not spend minutes running the
/// same command again (a cargo test takes ~11 minutes on the user's laptop).
pub(super) fn qa_task(goal: &str, acceptance: &str, jobs: &[Job], checks: &str) -> String {
    let mut task = format!("The company's task:\n\n{goal}");
    if !acceptance.is_empty() {
        task.push_str(&format!("\n\n## Acceptance list\n\n{acceptance}"));
    }
    task.push_str("\n\n## The work that was done\n");
    for job in jobs {
        task.push_str(&format!("\n- [{}] {} ({})", job.state.as_str(), job.order.title, job.order.dept.name()));
        if !job.order.files.is_empty() {
            task.push_str(&format!(" — files: {}", job.order.files.join(", ")));
        }
    }
    if !checks.is_empty() {
        task.push_str(&format!("\n{checks}Do not run that command again: use this result."));
    }
    task.push_str("\n\nCheck the result as a whole, in the project folder.");
    task
}

/// New (T-R2): QA's second look, after the orders it sent back were redone.
pub(super) fn qa_again_message(jobs: &[Job], redone: &[usize], checks: &str) -> String {
    let titles: Vec<&str> = redone.iter().map(|&i| jobs[i].order.title.as_str()).collect();
    let mut message = format!("{QA_AGAIN_LEAD} Redone: {}.\n", titles.join("; "));
    if !checks.is_empty() {
        message.push_str(&format!("{checks}Do not run that command again: use this result.\n"));
    }
    message.push_str(
        "\nCheck the result again. Start with exactly \"VERDICT: PASS\" or \"VERDICT: FAIL\", then each real \
         problem with its file:line.",
    );
    message
}

/// How a rework message starts (qa-answer #18); the mock in tests.rs keys
/// on "sent it back".
pub(super) const REWORK_LEAD: &str = "Your director checked the work and sent it back:";
/// New (T-R2): the same for work QA sent back.
pub(super) const QA_REWORK_LEAD: &str = "QA checked the whole result and sent it back:";
/// New (T-R2): how QA's second look starts; the mock keys on it.
pub(super) const QA_AGAIN_LEAD: &str = "The work you sent back was redone.";

// ---------------------------------------------------------------------------
// New (T-R2): QA closes the loop. Before, QA's reply changed nothing: no
// order went back, the summary showed its raw first line ("-" when empty,
// "**VERDICT: FAIL**" as it came) and a FAIL still ended as a clean run.

/// QA's word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QaVerdict {
    Pass,
    Fail,
}

/// The first line that starts with "VERDICT" (any case, under `**bold**`,
/// `#`, `>` or a bullet), and its word: where it is and what it says.
/// Only the first such line counts: a later "VERDICT: FAIL" quoted in prose
/// does not flip a PASS. A first VERDICT line that says neither word is no
/// verdict, never a guess.
pub(super) fn qa_verdict_line(text: &str) -> Option<(usize, QaVerdict)> {
    let marks = |c: char| matches!(c, '*' | '_' | '#' | '>' | '`' | '-' | ' ' | '\t');
    let (at, line) = text.lines().enumerate().find_map(|(n, line)| {
        let line = line.trim().trim_start_matches(marks).to_ascii_uppercase();
        line.starts_with("VERDICT").then_some((n, line))
    })?;
    let word = line["VERDICT".len()..].trim_start_matches(|c: char| marks(c) || c == ':' || c == '=');
    if word.starts_with("PASS") {
        Some((at, QaVerdict::Pass))
    } else if word.starts_with("FAIL") {
        Some((at, QaVerdict::Fail))
    } else {
        None
    }
}

/// QA's verdict: PASS, FAIL, or none (no VERDICT line, an empty reply).
/// The run reads it through `qa_apply` (which also needs the line).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn parse_qa_verdict(text: &str) -> Option<QaVerdict> {
    qa_verdict_line(text).map(|(_, v)| v)
}

/// QA's findings: the bullet points after its verdict line, or (with no
/// bullets) every other line after it.
fn qa_findings(text: &str, verdict_at: usize) -> Vec<String> {
    let lines: Vec<&str> = text.lines().skip(verdict_at + 1).map(str::trim).filter(|l| !l.is_empty()).collect();
    let bullet = |l: &str| -> Option<String> {
        for mark in ["- ", "* ", "• "] {
            if let Some(rest) = l.strip_prefix(mark) {
                return Some(rest.trim().to_string());
            }
        }
        let digits = l.bytes().take_while(u8::is_ascii_digit).count();
        let rest = &l[digits..];
        (digits > 0)
            .then(|| rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")))
            .flatten()
            .map(|r| r.trim().to_string())
    };
    let bullets: Vec<String> = lines.iter().filter_map(|l| bullet(l)).collect();
    if bullets.is_empty() {
        lines.into_iter().map(str::to_string).collect()
    } else {
        bullets
    }
}

/// A path as the frozen key rule of examples/orders_check.rs (`ref_key`)
/// compares it: `clean_name` (quotes, backticks, " (note)", ":line[:col]"),
/// "\" -> "/", lowercased (Windows paths ignore case), "." and ".."
/// resolved; then, with the workspace's own key as `root`, an absolute path
/// inside it made relative.
fn qa_key(name: &str, root: Option<&str>) -> String {
    let s = clean_name(name).replace('\\', "/").to_lowercase();
    let absolute = s.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in s.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let key = if absolute { format!("/{}", parts.join("/")) } else { parts.join("/") };
    let inside = root.and_then(|r| key.strip_prefix(r)).and_then(|rest| rest.strip_prefix('/'));
    match inside.filter(|rest| !rest.is_empty()) {
        Some(rest) => rest.to_string(),
        None => key,
    }
}

fn is_absolute_key(key: &str) -> bool {
    let b = key.as_bytes();
    key.starts_with('/') || (b.len() > 1 && b[1] == b':' && b[0].is_ascii_alphabetic())
}

/// One QA point against one order file (both `qa_key`s). With no workspace
/// known (the bench), an absolute point matches the file it ends with.
fn same_point(point: &str, file: &str, rooted: bool) -> bool {
    point == file
        || (!rooted && is_absolute_key(point) && !is_absolute_key(file) && point.ends_with(&format!("/{file}")))
}

/// The words of a finding that may be paths: without the brackets, quotes
/// and punctuation around them (a `:line` or `:line:col` stays; `qa_key`
/// drops it).
fn points(finding: &str) -> Vec<String> {
    let lead = |c: char| matches!(c, '(' | '[' | '<' | '"' | '\'' | '`' | '*');
    let tail = |c: char| matches!(c, ')' | ']' | '>' | ',' | ';' | '.' | '"' | '\'' | '`' | '*' | ':');
    finding
        .split_whitespace()
        .map(|word| word.trim_start_matches(lead).trim_end_matches(tail).to_string())
        .filter(|word| !word.is_empty())
        .collect()
}

/// The orders a finding is about (qa-answer #17): (1) the orders that list a
/// file it names (`file:line`, a bare name, backticked, absolute in the
/// project), else (2) the orders whose worker changed that file (`touched`,
/// by job index). None: the finding has no owner.
fn finding_owners(finding: &str, jobs: &[Job], touched: &[Vec<String>], root: Option<&str>) -> Vec<usize> {
    let rooted = root.is_some();
    let mut owners: Vec<usize> = Vec::new();
    for word in points(finding) {
        let point = qa_key(&word, root);
        let owns = |files: &[String]| files.iter().any(|f| same_point(&point, &qa_key(f, root), rooted));
        let mut mine: Vec<usize> = (0..jobs.len()).filter(|&i| owns(&jobs[i].order.files)).collect();
        if mine.is_empty() {
            mine = (0..jobs.len()).filter(|&i| touched.get(i).is_some_and(|t| owns(t))).collect();
        }
        owners.extend(mine);
    }
    owners.sort_unstable();
    owners.dedup();
    owners
}

/// What one QA reply did.
#[derive(Debug, Default)]
pub(super) struct QaStep {
    pub(super) verdict: Option<QaVerdict>,
    /// Orders to send back to their workers (QA's findings in their notes).
    pub(super) back: Vec<usize>,
    /// Findings no order owns; they count as open.
    pub(super) unowned: Vec<String>,
}

/// Apply QA's `reply` to `jobs`, the same for a run and for the bench. On a
/// FAIL each finding goes to the orders it names (`finding_owners`). An
/// order with rounds left, a worker, and QA's look not the `last`, is sent
/// back; any other order a finding names is open, with the finding as why.
/// `root`: the workspace, to read absolute paths in it.
pub(super) fn qa_apply(
    jobs: &mut [Job],
    reply: &str,
    touched: &[Vec<String>],
    root: Option<&std::path::Path>,
    last: bool,
) -> QaStep {
    let found = qa_verdict_line(reply);
    let mut step = QaStep { verdict: found.map(|(_, v)| v), ..QaStep::default() };
    let Some((at, QaVerdict::Fail)) = found else { return step };
    let mut findings = qa_findings(reply, at);
    if findings.is_empty() {
        findings.push("QA said FAIL without naming a problem".to_string());
    }
    // A canonical Windows path starts with \\?\, which QA never writes.
    let root = root.map(|r| {
        let r = r.to_string_lossy();
        qa_key(r.strip_prefix(r"\\?\").unwrap_or(&r), None)
    });
    let mut by_job: std::collections::BTreeMap<usize, Vec<String>> = Default::default();
    for finding in findings {
        let owners = finding_owners(&finding, jobs, touched, root.as_deref());
        for &i in &owners {
            by_job.entry(i).or_default().push(finding.clone());
        }
        if owners.is_empty() {
            step.unowned.push(finding);
        }
    }
    for (i, said) in by_job {
        let job = &mut jobs[i];
        if !last && job.rounds < super::MAX_REWORK_ROUNDS && job.worker.is_some() {
            job.notes = said.iter().map(|s| format!("- {s}")).collect::<Vec<_>>().join("\n");
            step.back.push(i);
        } else {
            let why = if last { String::new() } else { format!(" (sent back {} times already)", job.rounds) };
            job.notes = format!("QA: {}{why}", said.join("; "));
            job.state = State::Open;
        }
    }
    step
}

/// Per job, the files its worker's last report says it wrote (the report's
/// "Files written:" line): where a finding about a file no order lists goes.
pub(super) fn touched_of(jobs: &[Job]) -> Vec<Vec<String>> {
    jobs.iter()
        .map(|j| {
            j.report
                .lines()
                .find_map(|l| l.strip_prefix("Files written:"))
                .map(|list| list.split(',').map(|f| f.trim().to_string()).filter(|f| !f.is_empty()).collect())
                .unwrap_or_default()
        })
        .collect()
}

/// QA's whole reply: its final text, or its report's own words.
pub(super) fn qa_reply(ended: &Ended) -> String {
    if ended.text.trim().is_empty() {
        super::text::body(&ended.report).to_string()
    } else {
        ended.text.clone()
    }
}

/// A director's verdict on one order.
pub(super) struct Verdict {
    pub(super) title: String,
    pub(super) approve: bool,
    pub(super) notes: String,
}

/// A director's verdicts. An entry that is neither APPROVE nor REWORK is
/// left out (its order is then "not reviewed").
pub(super) fn parse_verdicts(text: &str) -> Vec<Verdict> {
    let has_verdict = |v: &Value| v.get("verdict").and_then(Value::as_str).is_some();
    let Some(Value::Array(items)) = first_json(text, '[', |v| v.as_array().is_some_and(|a| a.iter().any(has_verdict)))
    else {
        return Vec::new();
    };
    let field = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string();
    items
        .iter()
        .filter_map(|v| {
            let verdict = field(v, "verdict").to_ascii_uppercase();
            let approve = match verdict.as_str() {
                word if word.starts_with("APPROVE") => true,
                word if word.starts_with("REWORK") => false,
                _ => return None,
            };
            Some(Verdict { title: field(v, "title"), approve, notes: field(v, "notes") })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// New (T-R1): evidence first. Until now a director judged from a clipped
// report only (company.rs:620-633 before the split): a worker that said
// "done" and wrote nothing, or broke the build, was caught only if a weak
// model chose to read the files, and a company ran no check at all (run.rs
// returns before `checks_after_run` for it). Now Rust gathers the facts:
// each order's files against a copy taken before the work, and one run of
// the project's check.

/// Longest review message, in characters (~3k tokens): with the 1150-token
/// system prompt and the 1300-token tool list it leaves room for a reply on
/// an 8192-token model (qa-answer #12).
pub(super) const REVIEW_MAX_CHARS: usize = 12_000;
/// Largest file the baseline keeps, and all of its files together.
const FILE_MAX_BYTES: u64 = 32 * 1024;
const BASELINE_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Most characters of the check's output in one review message.
const CHECKS_MAX_CHARS: usize = 1800;
/// How a review message starts; the mock in tests.rs keys on it.
pub(super) const REVIEW_LEAD: &str = "Your workers reported.";

/// One file as the company saw it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Snap {
    Missing,
    /// A text file up to `FILE_MAX_BYTES`: its content.
    Text(String),
    /// New (QA 00:50 F1): a bigger text file, kept as one hash per line
    /// (8 bytes a line against the budget) and its size. Before, only its
    /// size was kept, so a worker that cut a 450 KB page to 10 lines left
    /// the director with "read it", which an 8k-context model cannot do.
    Lines {
        hashes: Vec<u64>,
        bytes: u64,
    },
    /// Not text, or too big to read: only its size.
    Binary(u64),
    /// Past the copy budget of all the orders' files together: only its size.
    OverBudget(u64),
    Folder,
}

/// Largest file read at all; a bigger one is kept by its size only.
const READ_MAX_BYTES: u64 = 16 * 1024 * 1024;

fn line_hashes(text: &str) -> Vec<u64> {
    text.lines().map(|l| crate::hash::fnv1a64(l.as_bytes())).collect()
}

fn snap(path: &std::path::Path, budget: &mut u64) -> Snap {
    let Ok(meta) = std::fs::metadata(path) else { return Snap::Missing };
    if meta.is_dir() {
        return Snap::Folder;
    }
    let len = meta.len();
    if len > READ_MAX_BYTES {
        return Snap::Binary(len);
    }
    let Ok(bytes) = std::fs::read(path) else { return Snap::Missing };
    let Ok(text) = String::from_utf8(bytes) else { return Snap::Binary(len) };
    if len <= FILE_MAX_BYTES {
        if len > *budget {
            return Snap::OverBudget(len);
        }
        *budget -= len;
        return Snap::Text(text);
    }
    let hashes = line_hashes(&text);
    let cost = 8 * hashes.len() as u64;
    if cost > *budget {
        return Snap::OverBudget(len);
    }
    *budget -= cost;
    Snap::Lines { hashes, bytes: len }
}

/// A file's size for the director ("12.3 KB").
fn size_of(snap: &Snap) -> String {
    let bytes = match snap {
        Snap::Text(t) => t.len() as u64,
        Snap::Lines { bytes, .. } => *bytes,
        Snap::Binary(n) | Snap::OverBudget(n) => *n,
        Snap::Missing | Snap::Folder => 0,
    };
    format!("{:.1} KB", bytes as f64 / 1024.0)
}

/// New (QA 00:50 F2): the file a director's entry names, without the
/// decorations directors add: quotes and backticks, a trailing " (note)",
/// a `:line` or `:line:col` (the same rule as examples/orders_check.rs
/// `ref_key`, but keeping the case and slashes so the file can be read).
/// Before, "a.rs (new)" was read as that literal path, which never exists,
/// so the director was told the file was unchanged while the worker had
/// written a.rs. Until B-ord-4 normalises order files.
pub(super) fn clean_name(name: &str) -> String {
    let quotes = |c: char| c == '`' || c == '"' || c == '\'';
    let mut s = name.trim().trim_matches(quotes).trim().to_string();
    if s.ends_with(')') {
        if let Some(at) = s.rfind(" (") {
            s.truncate(at);
            s = s.trim().trim_matches(quotes).trim().to_string();
        }
    }
    for _ in 0..2 {
        match s.rsplit_once(':') {
            Some((head, tail)) if !head.is_empty() && !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => {
                s = head.to_string()
            }
            _ => break,
        }
    }
    s
}

/// Every file named in any order, as it was before the workers started.
/// Kept in memory, so it works for untracked files, folders that are not
/// git repos and files written by bash, and it never blames a worker for
/// the user's own uncommitted edits, as a diff against HEAD would
/// (qa-answer #11). Taken off the async threads.
#[doc(hidden)]
#[derive(Default, Clone)]
pub struct Baseline {
    /// (the cleaned name, comparison key, content).
    files: Vec<(String, String, Snap)>,
}

impl Baseline {
    pub(super) fn take<'a>(ws: &std::path::Path, names: impl IntoIterator<Item = &'a String>) -> Baseline {
        let mut budget = BASELINE_MAX_BYTES;
        let mut files: Vec<(String, String, Snap)> = Vec::new();
        for name in names {
            let name = clean_name(name);
            let key = super::same_file_key(&name);
            if key.is_empty() || files.iter().any(|(_, k, _)| *k == key) {
                continue;
            }
            let content = snap(&ws.join(&name), &mut budget);
            files.push((name, key, content));
        }
        Baseline { files }
    }

    fn before(&self, name: &str) -> Option<&Snap> {
        let key = super::same_file_key(&clean_name(name));
        self.files.iter().find(|(_, k, _)| *k == key).map(|(_, _, s)| s)
    }

    /// The baseline's files as they are now.
    fn now(&self, ws: &std::path::Path) -> Vec<Snap> {
        let mut budget = BASELINE_MAX_BYTES;
        self.files.iter().map(|(name, _, _)| snap(&ws.join(name), &mut budget)).collect()
    }
}

/// What a director reads about one order's files: each one unchanged, new,
/// deleted or changed (with its changed lines), against the baseline.
/// New (QA 01:20 F5): every file's status line (name, state, sizes) comes
/// first, then the changed lines file by file, so when a big order is cut
/// to its share the cut drops detail, never a file's status.
pub(super) fn files_seen(ws: &std::path::Path, baseline: &Baseline, files: &[String]) -> String {
    let mut budget = BASELINE_MAX_BYTES;
    let (mut statuses, mut details) = (String::new(), String::new());
    for name in files {
        let name = name.trim();
        let seen = match baseline.before(name) {
            None => format!("{name}: not compared\n"),
            Some(before) => file_seen(name, before, &ws.join(clean_name(name)), &mut budget),
        };
        let (status, detail) = seen.split_once('\n').unwrap_or((&seen, ""));
        statuses.push_str(&format!("{status}\n"));
        if !detail.is_empty() {
            details.push_str(&format!("Changes in {name}:\n{detail}"));
        }
    }
    statuses + &details
}

fn file_seen(name: &str, before: &Snap, path: &std::path::Path, budget: &mut u64) -> String {
    let now = snap(path, budget);
    let lines_of = |t: &str| t.lines().map(str::to_string).collect::<Vec<String>>();
    let sizes = format!("was {}, now {}", size_of(before), size_of(&now));
    match (before, &now) {
        // TODO (B-ord-4): folder entries ("src/") get no evidence until
        // order files are normalised and a folder's files can be listed.
        (Snap::Folder, _) | (_, Snap::Folder) => format!("{name}: a folder, not compared\n"),
        (Snap::Missing, Snap::Missing) => format!("{name}: unchanged (it still does not exist)\n"),
        (Snap::OverBudget(_), _) | (_, Snap::OverBudget(_)) => format!(
            "{name}: over the copy budget ({} MB for all the orders' files together), so not compared \
             ({sizes}): read it\n",
            BASELINE_MAX_BYTES / (1024 * 1024)
        ),
        // Only the size is known: the same size may still be other content.
        (Snap::Binary(_), Snap::Missing) => format!("{name}: deleted (it was {})\n", size_of(before)),
        (Snap::Binary(_), _) | (_, Snap::Binary(_)) => format!("{name}: not text, so not compared ({sizes})\n"),
        (a, b) if a == b => format!("{name}: unchanged since the company started\n"),
        (Snap::Missing, Snap::Text(b)) => {
            format!("{name}: new file ({})\n{}", size_of(&now), diff_block(&[], &lines_of(b)))
        }
        (Snap::Text(a), Snap::Missing) => {
            format!("{name}: deleted (it was {})\n{}", size_of(before), diff_block(&lines_of(a), &[]))
        }
        (Snap::Lines { .. }, Snap::Missing) => format!("{name}: deleted (it was {})\n", size_of(before)),
        (Snap::Text(a), Snap::Text(b)) => {
            let empty = if b.trim().is_empty() { ", now empty" } else { "" };
            format!("{name}: changed ({sizes}{empty})\n{}", diff_block(&lines_of(a), &lines_of(b)))
        }
        // A big file on either side: compare line hashes, show the new
        // lines by number, count the removed ones.
        _ => {
            let old: Vec<u64> = match before {
                Snap::Text(a) => line_hashes(a),
                Snap::Lines { hashes, .. } => hashes.clone(),
                _ => Vec::new(),
            };
            let text = std::fs::read_to_string(path).unwrap_or_default();
            let new_lines: Vec<&str> = text.lines().collect();
            let what = if matches!(before, Snap::Missing) { "new file" } else { "changed" };
            format!("{name}: {what} ({sizes}; new lines by number)\n{}", numbered_diff(&old, &new_lines))
        }
    }
}

/// The diff of a big file from its line hashes, in one pass over each side
/// (New, QA 01:20 F4): a new line whose hash the old file does not have is
/// "+ N: text"; old lines whose hash the new file lacks are counted as
/// removed, a run at a time, at their old line number. Lines are matched as
/// a multiset, so a moved line counts as kept. Not `sessions::diff_lines`:
/// past 1M line pairs it falls back to "all removed, all added", so two
/// edits far apart in an 8000-line file showed the whole file.
fn numbered_diff(old: &[u64], new_lines: &[&str]) -> String {
    use std::collections::HashMap;
    let new: Vec<u64> = new_lines.iter().map(|l| crate::hash::fnv1a64(l.as_bytes())).collect();
    let count = |hashes: &[u64]| {
        let mut m: HashMap<u64, usize> = HashMap::new();
        hashes.iter().for_each(|&h| *m.entry(h).or_default() += 1);
        m
    };
    let (mut old_left, mut new_left) = (count(old), count(&new));
    // (line number, order within the line, text): removed runs by their old
    // number, added lines by their new number.
    let mut events: Vec<(usize, u8, String)> = Vec::new();
    for (n, h) in new.iter().enumerate() {
        match old_left.get_mut(h) {
            Some(k) if *k > 0 => *k -= 1,
            _ => events.push((n + 1, 1, format!("+ {}: {}", n + 1, new_lines[n]))),
        }
    }
    let mut run: Option<(usize, usize)> = None;
    let end_run = |run: &mut Option<(usize, usize)>, events: &mut Vec<(usize, u8, String)>| {
        if let Some((at, len)) = run.take() {
            events.push((at, 0, format!("- {len} line(s) removed at old line {at}")));
        }
    };
    for (n, h) in old.iter().enumerate() {
        let kept = match new_left.get_mut(h) {
            Some(k) if *k > 0 => {
                *k -= 1;
                true
            }
            _ => false,
        };
        if kept {
            end_run(&mut run, &mut events);
        } else {
            run = Some(run.map_or((n + 1, 1), |(at, len)| (at, len + 1)));
        }
    }
    end_run(&mut run, &mut events);
    events.sort();
    let mut out = String::from("```diff\n");
    for (_, _, line) in events {
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str("```\n");
    out
}

/// The changed lines with two lines around each, as a diff block.
fn diff_block(a: &[String], b: &[String]) -> String {
    let all = crate::sessions::diff_lines(a, b);
    let changed: Vec<bool> = all.iter().map(|l| l.starts_with('-') || l.starts_with('+')).collect();
    let last = all.len().saturating_sub(1);
    let near = |i: usize| (i.saturating_sub(2)..=(i + 2).min(last)).any(|j| changed[j]);
    let mut out = String::from("```diff\n");
    let mut skipped = false;
    // A long run of removed lines shows its first `MAX_REMOVED_RUN`: when a
    // big file is rewritten, the diff puts every old line before every new
    // one, and the cap would show the director only what is gone.
    let (mut removed_run, mut hidden) = (0usize, 0usize);
    for (i, line) in all.iter().enumerate() {
        if line.starts_with('-') {
            removed_run += 1;
            if removed_run > MAX_REMOVED_RUN {
                hidden += 1;
                continue;
            }
        } else {
            removed_run = 0;
            if hidden > 0 {
                out.push_str(&format!("… ({hidden} more removed lines)\n"));
                hidden = 0;
            }
        }
        if !near(i) {
            skipped = true;
            continue;
        }
        if skipped {
            out.push_str("…\n");
            skipped = false;
        }
        out.push_str(line);
        out.push('\n');
    }
    if hidden > 0 {
        out.push_str(&format!("… ({hidden} more removed lines)\n"));
    }
    out.push_str("```\n");
    out
}

/// Most lines of one run of removed lines a review shows (`diff_block`).
const MAX_REMOVED_RUN: usize = 20;

/// `text` cut to `max` characters, saying where the rest is.
fn clip_noted(text: &str, max: usize, rest: &str) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let note = format!("\n… (cut: {rest})\n");
    let keep = max.saturating_sub(note.chars().count());
    text.chars().take(keep).collect::<String>() + &note
}

/// What the company knows besides the reports: the baseline, and the last
/// check's result.
pub(super) struct Seen {
    ws: std::path::PathBuf,
    baseline: std::sync::Arc<Baseline>,
    pub(super) checks: Option<crate::server::CheckResult>,
    /// When the work started: pages changed since then are checked.
    since: std::time::SystemTime,
    /// The baseline's files at the last check; `None` before the first.
    checked: Option<Vec<Snap>>,
    /// The rework round the last check ran after (0 = after the work).
    pub(super) checked_round: usize,
    /// New (QA 00:50 F3): the user said no to the check command, or did not
    /// answer in time, earlier in this run: it is not asked again, so an
    /// unattended run waits for an answer once, not after every round.
    refused: bool,
}

impl Seen {
    pub(super) fn new(ws: std::path::PathBuf, baseline: Baseline) -> Seen {
        Seen {
            ws,
            baseline: std::sync::Arc::new(baseline),
            checks: None,
            since: std::time::SystemTime::now(),
            checked: None,
            checked_round: 0,
            refused: false,
        }
    }

    /// Before the work: the baseline of every order's files.
    pub(super) async fn before_work(st: &Shared, session_id: &str, jobs: &[Job]) -> Seen {
        let ws = st.workspace_for_async(session_id).await;
        let names: Vec<String> = jobs.iter().flat_map(|j| j.order.files.iter().cloned()).collect();
        let at = ws.clone();
        let baseline = tokio::task::spawn_blocking(move || Baseline::take(&at, &names)).await.unwrap_or_default();
        Seen::new(ws, baseline)
    }

    /// Run the project's check once (`server::checks_once`), unless it ran
    /// before and no baseline file changed since: after a rework round that
    /// changed nothing the last result is reused (qa-answer #13; a cargo test
    /// takes ~11 minutes on the user's laptop).
    pub(super) async fn check(&mut self, st: &Shared, session_id: &str, round: usize, abort: &AtomicBool) {
        let (ws, baseline) = (self.ws.clone(), self.baseline.clone());
        let now = tokio::task::spawn_blocking(move || baseline.now(&ws)).await.ok();
        if self.checked.is_some() && now == self.checked {
            return;
        }
        self.checks = crate::server::checks_once(st, session_id, self.since, &mut self.refused, abort).await;
        self.checked = now;
        self.checked_round = round;
    }

    /// New (T-R2): the project folder (QA's absolute paths are read in it).
    pub(super) fn root(&self) -> &std::path::Path {
        &self.ws
    }

    /// New (T-R2): the last check's part of a message, or "".
    pub(super) fn checks_text(&self) -> String {
        checks_part(self.checks.as_ref(), self.checked_round)
    }

    /// Each order's files against the baseline, by job index (off the async
    /// threads).
    async fn files(&self, jobs: &[Job], which: &[usize]) -> HashMap<usize, String> {
        let wanted: Vec<(usize, Vec<String>)> = which.iter().map(|&i| (i, jobs[i].order.files.clone())).collect();
        let (ws, baseline) = (self.ws.clone(), self.baseline.clone());
        tokio::task::spawn_blocking(move || {
            wanted.into_iter().map(|(i, files)| (i, files_seen(&ws, &baseline, &files))).collect()
        })
        .await
        .unwrap_or_default()
    }
}

/// The check's part of a review message, or "" when nothing ran.
fn checks_part(checks: Option<&crate::server::CheckResult>, round: usize) -> String {
    let Some(c) = checks else { return String::new() };
    let when = if round == 0 { "after the work".to_string() } else { format!("after rework round {round}") };
    if c.passed {
        return format!("\n## The project's check ({when})\n{}\n", c.summary);
    }
    let report = clip_noted(&c.report, CHECKS_MAX_CHARS, "run the check yourself to see all of it");
    format!("\n## The project's check ({when})\nFailed: {}\n{report}\n", c.summary)
}

// New (T-R0): the seam examples/review_bench.rs measures through, on the
// frozen cases in bench/company_review/cases.json: what a director is shown
// for one batch of orders, its verdicts, and what QA's reply does. It goes
// through the same functions a run uses, so the bench measures the run, not
// a copy of it. Not an API for the rest of the app.

/// One order of a bench case: what its director planned and its worker said.
#[doc(hidden)]
pub struct BenchOrder {
    pub title: String,
    pub files: Vec<String>,
    pub done_when: String,
    pub report: String,
}

/// A verify command's result, given by the case instead of being run (the
/// bench must not depend on what this machine has installed).
#[doc(hidden)]
pub struct BenchVerify {
    pub command: String,
    pub passed: bool,
    pub tail: String,
}

/// What one QA reply did: the orders sent back (by index), the QA findings
/// no order owns, and the headline the chat gets.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct BenchQa {
    pub sent_back: Vec<usize>,
    pub unowned: usize,
    pub headline: String,
}

fn bench_jobs(orders: &[BenchOrder], state: State) -> Vec<Job> {
    orders
        .iter()
        .map(|o| Job {
            order: super::Order {
                title: o.title.clone(),
                dept: Dept::Engineering,
                files: o.files.clone(),
                instructions: String::new(),
                done_when: o.done_when.clone(),
            },
            wave: 0,
            worker: None,
            report: o.report.clone(),
            state,
            notes: String::new(),
            rounds: 0,
        })
        .collect()
}

/// The verify result as the app's check would report it (`gate_command`).
fn bench_checks(verify: Option<&BenchVerify>) -> Option<crate::server::CheckResult> {
    verify.map(|v| {
        let (summary, report) = if v.passed {
            (format!("`{}` passed", v.command), String::new())
        } else {
            let report = format!("`{}` failed (exit 1). Output (last 4000 chars):\n```\n{}\n```", v.command, v.tail);
            (format!("`{}` (exit 1)", v.command), report)
        };
        crate::server::CheckResult { passed: v.passed, summary, report }
    })
}

fn bench_seen(ws: &std::path::Path, baseline: &Baseline, verify: Option<&BenchVerify>) -> Seen {
    let mut seen = Seen::new(ws.to_path_buf(), baseline.clone());
    seen.checks = bench_checks(verify);
    seen
}

/// Taken in `ws` before the workers start.
#[doc(hidden)]
pub fn bench_baseline(ws: &std::path::Path, orders: &[BenchOrder]) -> Baseline {
    Baseline::take(ws, orders.iter().flat_map(|o| o.files.iter()))
}

/// The review message one director gets for `orders`, after the work.
#[doc(hidden)]
pub fn bench_review_message(
    ws: &std::path::Path,
    baseline: &Baseline,
    orders: &[BenchOrder],
    verify: Option<&BenchVerify>,
) -> String {
    let jobs = bench_jobs(orders, State::Reported);
    let all: Vec<usize> = (0..jobs.len()).collect();
    let files: HashMap<usize, String> =
        all.iter().map(|&i| (i, files_seen(ws, baseline, &jobs[i].order.files))).collect();
    review_message(&jobs, &all, &files, &checks_part(bench_checks(verify).as_ref(), 0))
}

/// Start an Engineering director in `session_id`, have it review `orders`
/// the way a run does, and give each order's state ("approved", "rework",
/// "not reviewed").
#[doc(hidden)]
pub async fn bench_judge(
    st: &Shared,
    session_id: &str,
    ws: &std::path::Path,
    baseline: &Baseline,
    orders: &[BenchOrder],
    verify: Option<&BenchVerify>,
    abort: &AtomicBool,
) -> Vec<String> {
    let mut jobs = bench_jobs(orders, State::Reported);
    let titles: Vec<&str> = orders.iter().map(|o| o.title.as_str()).collect();
    let task = format!("Plan the work orders for: {}", titles.join("; "));
    let mut staff = Vec::new();
    let run = subagent::run_role(st, session_id, Dept::Engineering.director(), &task, abort).await;
    if let Some(ended) = director_ended(st, session_id, Dept::Engineering, run, &mut staff) {
        let directors = HashMap::from([(Dept::Engineering, ended.id)]);
        let all: Vec<usize> = (0..jobs.len()).collect();
        let seen = bench_seen(ws, baseline, verify);
        review(st, session_id, &directors, &mut jobs, &all, &seen, abort).await;
    }
    jobs.iter()
        .map(|j| match j.state {
            State::Reported => State::Unreviewed.as_str(),
            s => s.as_str(),
        })
        .map(str::to_string)
        .collect()
}

/// What QA's first `reply` does to `orders` (no agent runs). `touched` is,
/// per order, the files its worker changed. New (T-R2): through the run's
/// own `qa_apply` and `report::headline` (approved orders, each with a
/// worker and rounds left; no workspace, so an absolute path matches the
/// order file it ends with).
#[doc(hidden)]
pub fn bench_qa_route(orders: &[BenchOrder], touched: &[Vec<String>], reply: &str) -> BenchQa {
    let mut jobs = bench_jobs(orders, State::Approved);
    jobs.iter_mut().for_each(|j| j.worker = Some("bench-worker".to_string()));
    let step = qa_apply(&mut jobs, reply, touched, None, false);
    let headline = super::report::headline(&jobs, Some(step.verdict), step.unowned.len());
    BenchQa { sent_back: step.back, unowned: step.unowned.len(), headline }
}
