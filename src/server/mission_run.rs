//! Mission mode (`/mission <goal>`): the agent works on its own until the
//! goal is reached, without the user.
//!
//! A coordinator (one plain model call each time, no tools) splits the goal
//! into steps. Each step runs as its own worker run in a fresh child chat,
//! with a short brief (the goal, the plan, what earlier steps did) instead
//! of the whole history, so a long mission does not resend a growing chat
//! and fits small context windows. After each step the project's checks run
//! (with the usual keep-best fix rounds), the step's receipt is saved
//! (summary, files, checks), and the coordinator decides what comes next:
//! go on, redo the step, add a step, or finish.
//!
//! While a mission runs, its own chats (the mission chat and the step chats
//! under it) get their approvals as in turbo (nobody is there to click
//! them) and the worker may not ask questions. The user's other chats keep
//! their mode. The mission, its
//! steps and their receipts are kept in the database, so `/mission resume`
//! carries on after a stop, a pause or a restart.

use super::*;
use crate::db::{Mission, MissionStep};

/// Tries per step before it is marked failed and the mission moves on.
const MAX_ATTEMPTS: i64 = 3;
/// Step runs that end in an error (provider down, network) in a row before
/// the mission pauses instead of burning through its steps.
const MAX_ERRORS_IN_A_ROW: usize = 3;
/// A plan never grows past this many steps: more ADDs count as NEXT, so a
/// coordinator that keeps finding "one more thing" cannot run forever.
const MAX_PLAN_STEPS: usize = 20;

const COORDINATOR: &str = "You coordinate an autonomous coding mission. Workers with full tool \
access do the steps you assign, one at a time, in the project folder. You never do the work \
yourself and you never ask the user anything: they are away until the mission is complete.";

/// The first numbered or bulleted list in a reply, as plain lines.
fn parse_steps(reply: &str) -> Vec<String> {
    let mut steps = Vec::new();
    for line in reply.lines() {
        let l = line.trim();
        let rest = l
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .strip_prefix(['.', ')', ':'])
            .filter(|_| l.starts_with(|c: char| c.is_ascii_digit()))
            .or_else(|| l.strip_prefix("- "))
            .or_else(|| l.strip_prefix("* "));
        if let Some(step) = rest.map(|r| r.trim().trim_matches('*').trim()).filter(|r| r.len() > 3) {
            steps.push(step.to_string());
        } else if !steps.is_empty() && l.is_empty() {
            continue;
        }
    }
    steps.truncate(12);
    steps
}

/// What the coordinator wants after a step.
#[derive(Debug, PartialEq)]
enum Verdict {
    Next,
    Redo(String),
    Add(String),
    Done,
}

/// The first line that starts with a known word wins; anything else means
/// go on (a weak model's chatter must not stop the mission).
#[allow(dead_code)]
fn parse_verdict(reply: &str) -> Verdict {
    find_verdict(reply).unwrap_or(Verdict::Next)
}

/// [`parse_verdict`], or `None` when no line starts with a verdict word.
fn find_verdict(reply: &str) -> Option<Verdict> {
    for line in reply.lines() {
        let l = line.trim().trim_start_matches(['*', '#', '-', ' ', '`']);
        let upper = l.to_ascii_uppercase();
        let after = |word: &str| l[word.len()..].trim_start_matches([':', ' ', '-', '—', '*']).trim().to_string();
        if upper.starts_with("REDO") {
            return Some(Verdict::Redo(after("REDO")));
        }
        if upper.starts_with("ADD") {
            let step = after("ADD");
            if !step.is_empty() {
                return Some(Verdict::Add(step));
            }
        }
        if upper.starts_with("DONE") {
            return Some(Verdict::Done);
        }
        if upper.starts_with("NEXT") {
            return Some(Verdict::Next);
        }
    }
    None
}

/// The verdict when the coordinator gave none (unreachable, or chatter):
/// the step's own check decides. A step whose check was NOT proven is
/// not counted as done just because the reviewer could not say so.
fn verdict_without_reviewer(receipt: &str, why: &str) -> Verdict {
    if receipt.contains("Step check: NOT proven") {
        Verdict::Redo(format!("its check is not proven ({why})"))
    } else {
        Verdict::Next
    }
}

fn mark(status: &str) -> &'static str {
    match status {
        "done" => "[x]",
        "working" => "[>]",
        "failed" => "[!]",
        _ => "[ ]",
    }
}

/// A step line `<result> — check: <proof>` as (result, proof). Like Codebuff's
/// reviewer and test runner: what proves a step is decided when it is
/// planned, and proven with tools after it, not taken from the worker's word.
fn split_check(title: &str) -> (&str, Option<&str>) {
    let lower = title.to_ascii_lowercase();
    match lower.find("check:") {
        Some(i) => {
            let result = title[..i].trim_end().trim_end_matches(['—', '-', '–', ';', ',', '(']).trim_end();
            let proof = title[i + "check:".len()..].trim().trim_end_matches(')').trim();
            (if result.is_empty() { title } else { result }, Some(proof).filter(|p| !p.is_empty()))
        }
        None => (title, None),
    }
}

/// The plan with each step's state, for the coordinator and the brief.
fn plan_text(m: &Mission) -> String {
    m.steps
        .iter()
        .enumerate()
        .map(|(i, s)| format!("{} {}. {}", mark(&s.status), i + 1, split_check(&s.title).0))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The first line of each finished step's receipt.
fn done_so_far(m: &Mission) -> String {
    let lines: Vec<String> = m
        .steps
        .iter()
        .enumerate()
        .filter(|(_, s)| s.status == "done" || s.status == "failed")
        .map(|(i, s)| {
            let first: String = s.result.lines().next().unwrap_or("").chars().take(300).collect();
            format!("- step {} ({}): {first}", i + 1, s.status)
        })
        .collect();
    if lines.is_empty() {
        "nothing yet".into()
    } else {
        lines.join("\n")
    }
}

/// What a worker is told for one step.
fn step_brief(m: &Mission, n: usize, step: &MissionStep, redo: Option<&str>) -> String {
    let mut b = format!(
        "[mission step {n} of {}] {}\n\nMission goal: {}\n\nPlan:\n{}\n\nDone so far:\n{}\n\n\
         Do only this step, fully, in the project folder. Nobody can answer questions: decide \
         yourself. Check your work (run the tests or open the page). When the step is done, \
         reply with a short report: what you changed (file paths) and how you checked it.",
        m.steps.len(),
        step.title,
        m.goal,
        plan_text(m),
        done_so_far(m)
    );
    if let Some(why) = redo.filter(|w| !w.is_empty()) {
        b.push_str(&format!("\n\nThis step was tried before and is not done yet: {why}"));
    }
    b
}

async fn plan(st: &Shared, ws: &std::path::Path, goal: &str, abort: &AtomicBool) -> Vec<String> {
    let map = crate::repomap::render(&crate::repomap::scan(ws, &st.state_dir), goal, &[], 600);
    let user = format!(
        "Mission goal:\n{goal}\n{map}\n\nSplit the mission into 2 to 8 steps, in order. Each step is one \
         line: a concrete result one focused work session can finish, then ` — check: ` and how a tool \
         call proves it (a file opens as a PNG, `node tests/x.mjs` passes, check_page shows the cart). \
         Make the last step \"Check that the whole result works — check: every done-when item of the \
         goal\". Reply with only the numbered list."
    );
    match one_shot(st, COORDINATOR, &user, abort, false).await {
        Ok(reply) => {
            let steps = parse_steps(&reply);
            if steps.is_empty() {
                vec![goal.to_string()]
            } else {
                steps
            }
        }
        Err(_) => vec![goal.to_string()],
    }
}

async fn review(st: &Shared, m: &Mission, n: usize, receipt: &str, abort: &AtomicBool) -> Verdict {
    let user = format!(
        "Mission goal:\n{}\n\nPlan ([x] done, [>] just worked on, [!] failed, [ ] to do):\n{}\n\n\
         Report of step {n}:\n{}\n\nA step whose check is NOT proven is not done. \
         Decide what happens next. Reply with exactly one line:\n\
         NEXT — step {n} is done, go on with the plan\n\
         REDO: <what is missing> — step {n} is not done yet\n\
         ADD: <new step> — step {n} is done, and the mission needs one more step right after it\n\
         DONE — the whole mission goal is reached",
        m.goal,
        plan_text(m),
        receipt.chars().take(3000).collect::<String>()
    );
    // Asked twice: one failed call (a busy provider) must not mark an
    // unproven step done.
    let mut why = String::new();
    for _ in 0..2 {
        if abort.load(Ordering::SeqCst) {
            break;
        }
        match one_shot(st, COORDINATOR, &user, abort, false).await {
            Ok(reply) => match find_verdict(&reply) {
                Some(v) => return v,
                None => why = "the reviewer gave no verdict".into(),
            },
            Err(e) => {
                core_log(&format!("[mission] review of step {n} failed: {e:#}"));
                why = "the reviewer could not be reached".into();
            }
        }
    }
    verdict_without_reviewer(receipt, &why)
}

/// The chat's mission, which must exist by now. T-012: read off the async
/// threads.
async fn current(st: &Shared, session_id: &str) -> Result<Mission> {
    let sid = session_id.to_string();
    st.db.run(move |db| db.mission(&sid)).await.and_then(gone_if_none)
}

/// A mission that is gone (the chat was deleted mid-run) as an error.
fn gone_if_none(m: Option<Mission>) -> Result<Mission> {
    m.ok_or_else(|| anyhow::anyhow!("the mission of this chat is gone (was the chat deleted?)"))
}

/// Tell the chat: a line in the transcript and a live event. T-012: saved
/// off the async threads. T-060: a note that could not be saved is missing
/// from the history, so the failure goes to core.log.
async fn say(st: &Shared, session_id: &str, text: String) {
    if let Err(e) = save_message(st, session_id, "assistant", vec![Part::Text { text: text.clone() }]).await {
        core_log(&format!("[mission] saving a note in {session_id} failed: {e:#}"));
    }
    let _ =
        st.events.send(ServerEvent::AssistantDelta { session_id: session_id.to_string(), text: format!("{text}\n\n") });
}

/// [`Db::mission_step_update`] off the async threads (no child chat change).
async fn update_step(st: &Shared, id: i64, status: &'static str, attempts: i64, result: &str) -> Result<()> {
    let result = result.to_string();
    st.db.run(move |db| db.mission_step_update(id, status, attempts, &result, None)).await
}

/// A new child chat of the mission's chat, made off the async threads.
async fn child_chat(st: &Shared, session_id: &str, title: &str) -> Result<Session> {
    let (sid, title) = (session_id.to_string(), title.to_string());
    st.db.run(move |db| db.create_session(&title, Some(&sid))).await
}

/// Start a new mission (`goal: Some`) or carry on with the chat's mission
/// (`None`). Returns the final summary.
pub(super) async fn run_mission(
    st: &Shared,
    session_id: &str,
    goal: Option<&str>,
    deep: bool,
    abort: &Arc<AtomicBool>,
) -> Result<String> {
    st.require_build(session_id, "/mission")?;
    let note = |text: String| {
        let _ = st.events.send(ServerEvent::Note { session_id: session_id.to_string(), text });
    };
    let ws = st.workspace_for(session_id);
    // Pages changed from here on are the mission's (a resume counts from the resume).
    let mission_started = std::time::SystemTime::now() - std::time::Duration::from_secs(1);
    // A resume carries on the same way the mission started: a `--deep`
    // mission keeps running every step as a Deep run.
    let mut deep = deep;
    if let Some(goal) = goal {
        start_mission(st, session_id, goal, deep, &ws, abort, &note).await?;
    } else {
        // T-014: read and mark running in one trip off the async threads.
        let sid = session_id.to_string();
        let found = st
            .db
            .run(move |db| {
                let m = db.mission(&sid)?;
                if m.as_ref().is_some_and(|m| m.status != "done") {
                    db.mission_set_status(&sid, "running")?;
                }
                Ok(m)
            })
            .await?;
        let Some(m) = found else {
            anyhow::bail!("this chat has no mission to resume; start one with /mission <goal>");
        };
        if m.status == "done" {
            return Ok("This mission is already complete.".into());
        }
        deep = m.deep;
        note(format!(
            "mission: resuming — {} step(s) left",
            m.steps.iter().filter(|s| s.status != "done" && s.status != "failed").count()
        ));
    }

    // Nobody is there to approve: this chat and its step chats run like
    // turbo until the guard goes — on every way out, `?` and panics too.
    // The user's mode and their other chats (and what those wait on) are
    // left alone.
    let _approvals = st.auto_approve_session(session_id);
    if st.perm_mode() != PermissionMode::Turbo {
        note("mission: approvals in this mission's chats are automatic until it ends (deny rules still apply)".into());
    }
    if deep {
        note(format!(
            "mission: each step is a Deep run ({} attempts, the best checked one kept)",
            st.cfg.agent.deep_attempts
        ));
    }
    let result = steps_loop(st, session_id, &ws, deep, abort).await;
    let checked = if matches!(result, Ok(true)) {
        checks_after_mission(st, session_id, mission_started, abort).await?
    } else {
        String::new()
    };
    let status = match &result {
        Ok(true) => "done",
        Ok(false) => "paused",
        Err(_) if abort.load(Ordering::SeqCst) => "stopped",
        Err(_) => "paused",
    };
    let sid = session_id.to_string();
    let m = st
        .db
        .run(move |db| {
            db.mission_set_status(&sid, status)?;
            db.mission(&sid)
        })
        .await
        .and_then(gone_if_none)?;
    Ok(mission_summary(&m, status, &result, &checked))
}

/// Plan a new mission for `goal` and save it.
async fn start_mission(
    st: &Shared,
    session_id: &str,
    goal: &str,
    deep: bool,
    ws: &std::path::Path,
    abort: &Arc<AtomicBool>,
    note: &impl Fn(String),
) -> Result<()> {
    save_message(st, session_id, "user", vec![Part::Text { text: format!("[mission] {goal}") }]).await?;
    // The goal is kept with its spec: the plan, every step brief and the
    // coordinator see the done-when checks, and the final check proves them.
    let spec = make_spec(st, session_id, goal, None, abort).await;
    let goal = spec.as_ref().map_or_else(|| goal.to_string(), |s| crate::spec::with_goal(goal, s));
    note("mission: planning the steps…".into());
    let steps = tagged("mission planning", session_id, plan(st, ws, &goal, abort)).await;
    if abort.load(Ordering::SeqCst) {
        anyhow::bail!("aborted");
    }
    let (sid, saved_goal) = (session_id.to_string(), goal.clone());
    let m = st
        .db
        .run(move |db| {
            db.mission_start(&sid, &saved_goal, &steps, deep)?;
            db.mission(&sid)
        })
        .await
        .and_then(gone_if_none)?;
    let shown = spec.as_ref().map(|s| format!("{}\n\n", crate::spec::for_user(s))).unwrap_or_default();
    say(st, session_id, format!("{shown}**Mission plan** — I keep working until it is done:\n{}", plan_text(&m))).await;
    Ok(())
}

/// Every step said done: prove the goal's checks on the whole result and
/// judge the pages by eye, each in a chat of its own (still with automatic
/// approvals). Returns the lines for the summary.
async fn checks_after_mission(
    st: &Shared,
    session_id: &str,
    mission_started: std::time::SystemTime,
    abort: &Arc<AtomicBool>,
) -> Result<String> {
    let mut checked = String::new();
    if st.cfg.agent.final_check {
        let goal = current(st, session_id).await.map(|m| m.goal).unwrap_or_default();
        if let Some(spec) = crate::spec::from_goal(&goal) {
            let child = child_chat(st, session_id, "mission final check").await?;
            let passed = final_check(st, &child.id, &spec, abort, None).await;
            checked = match passed {
                Some(true) => "\nFinal check: every done-when item proven.".into(),
                Some(false) => {
                    "\nFinal check: not every done-when item could be proven — see the final check chat.".into()
                }
                None => "\nFinal check: could not run (provider unreachable) — check the result yourself.".into(),
            };
        }
    }
    // The pages the mission changed, judged by eye (a mission is where the
    // biggest sites get built, and it skipped this until the wiring audit).
    if !abort.load(Ordering::SeqCst) {
        let goal = current(st, session_id).await.map(|m| m.goal).unwrap_or_default();
        let spec = crate::spec::from_goal(&goal);
        let child = child_chat(st, session_id, "mission design review").await?;
        if design_review(st, &child.id, &goal, spec.as_ref(), mission_started, true, abort, None).await.is_some() {
            checked.push_str("\nDesign review: done — see the design review chat.");
        }
    }
    Ok(checked)
}

/// The mission's closing summary for its `status`.
fn mission_summary(m: &Mission, status: &str, result: &Result<bool>, checked: &str) -> String {
    let counts = |s: &str| m.steps.iter().filter(|x| x.status == s).count();
    match status {
        "done" => format!(
            "**Mission complete** — {} step(s) done{}.\n{}{checked}",
            counts("done"),
            if counts("failed") > 0 { format!(", {} failed", counts("failed")) } else { String::new() },
            plan_text(m)
        ),
        "stopped" => format!("**Mission stopped.** `/mission resume` carries on.\n{}", plan_text(m)),
        _ => format!(
            "**Mission paused** ({}). `/mission resume` carries on.\n{}",
            match result {
                Err(e) => format!("{e:#}"),
                _ => "step limit reached (agent.mission_max_steps)".into(),
            },
            plan_text(m)
        ),
    }
}

/// Work through the steps. `Ok(true)` = mission complete, `Ok(false)` = the
/// step limit was reached.
async fn steps_loop(
    st: &Shared,
    session_id: &str,
    ws: &std::path::Path,
    deep: bool,
    abort: &Arc<AtomicBool>,
) -> Result<bool> {
    let limit = st.cfg.agent.mission_max_steps;
    let mut runs = 0usize;
    let mut errors = 0usize;
    let mut redo_reason: Option<String> = None;
    loop {
        if abort.load(Ordering::SeqCst) {
            anyhow::bail!("aborted");
        }
        let m = current(st, session_id).await?;
        let Some((i, step)) = m.steps.iter().enumerate().find(|(_, s)| s.status == "pending" || s.status == "working")
        else {
            return Ok(true);
        };
        if limit > 0 && runs >= limit {
            return Ok(false);
        }
        runs += 1;
        let n = i + 1;
        let step = step.clone();
        let attempts = step.attempts + 1;
        // T-013: the step's chat and its "working" mark in one trip off the
        // async threads.
        let (sid, step_id, kept) = (session_id.to_string(), step.id, step.result.clone());
        let child = st
            .db
            .run(move |db| {
                let child = db.create_session(&format!("mission step {n}"), Some(&sid))?;
                db.mission_step_update(step_id, "working", attempts, &kept, Some(&child.id))?;
                Ok(child)
            })
            .await?;
        let info = AgentInfo {
            id: child.id.clone(),
            parent: session_id.to_string(),
            name: format!("step {n}/{}", m.steps.len()),
            task: step.title.clone(),
        };
        agent_status(st, &info, "working", if attempts > 1 { format!("try {attempts}") } else { "starting…".into() });
        let m_now = current(st, session_id).await?;
        let brief = step_brief(&m_now, n, &step, redo_reason.as_deref());
        // No slack: files the previous step wrote a moment ago must not
        // count as this step's (they would show up in its receipt).
        let since = std::time::SystemTime::now();
        let run = tagged("mission step", &child.id, run_step(st, &child.id, &brief, deep, abort)).await;
        if abort.load(Ordering::SeqCst) {
            put_step_back(st, &step, attempts, &info).await?;
            anyhow::bail!("aborted");
        }
        let report = match &run {
            Ok(_) => last_assistant_text(st, &child.id).await.unwrap_or_else(|| "(no report)".into()),
            Err(e) => format!("the step run failed: {e:#}"),
        };
        if run.is_err() {
            errors += 1;
            update_step(st, step.id, "pending", attempts - 1, &report).await?;
            agent_status(st, &info, "failed", report.chars().take(120).collect());
            if errors >= MAX_ERRORS_IN_A_ROW {
                anyhow::bail!("{errors} step runs failed in a row ({})", report.chars().take(200).collect::<String>());
            }
            continue;
        }
        errors = 0;
        let files = step_files(ws, since);
        let checks = if files.is_empty() {
            None
        } else {
            agent_status(st, &info, "working", "checking the result…".into());
            check_after_run(st, &child.id, &brief, since, true, abort, None).await
        };
        let proof = prove_step_check(st, &child.id, &info, &step.title, abort).await;
        if abort.load(Ordering::SeqCst) {
            put_step_back(st, &step, attempts, &info).await?;
            anyhow::bail!("aborted");
        }
        let receipt = step_receipt(ws, &report, &files, &checks, proof, &step.title);
        // The coordinator sees this step as the one just worked on.
        let (sid, step_id, saved) = (session_id.to_string(), step.id, receipt.clone());
        let m = st
            .db
            .run(move |db| {
                db.mission_step_update(step_id, "working", attempts, &saved, None)?;
                db.mission(&sid)
            })
            .await
            .and_then(gone_if_none)?;
        let verdict = tagged("mission planning", session_id, review(st, &m, n, &receipt, abort)).await;
        let first_line: String = report.trim().lines().next().unwrap_or("").chars().take(200).collect();
        let done = StepDone { step: &step, n, attempts, receipt: &receipt, first_line: &first_line, info: &info };
        redo_reason = None;
        if apply_verdict(st, session_id, &m, &done, verdict, &mut redo_reason).await? {
            return Ok(true);
        }
    }
}

/// One run of a step. Deep: the step is tried several times in separate
/// copies and the best checked attempt is applied. Without git it runs once.
async fn run_step(st: &Shared, child_id: &str, brief: &str, deep: bool, abort: &Arc<AtomicBool>) -> Result<String> {
    if deep {
        match super::deep::run_deep(st, child_id, brief, st.cfg.agent.deep_attempts, abort).await {
            Ok(summary) => {
                if !summary.is_empty() {
                    save_message(st, child_id, "assistant", vec![Part::Text { text: summary.clone() }]).await?;
                }
                Ok(summary)
            }
            Err(e) if format!("{e:#}").contains("needs a git repository") => {
                agent_inner(st, child_id, brief, abort).await.map(LoopEnd::into_legacy)
            }
            Err(e) => Err(e),
        }
    } else {
        agent_inner(st, child_id, brief, abort).await.map(LoopEnd::into_legacy)
    }
}

/// A stopped step goes back to pending, its try not counted.
async fn put_step_back(st: &Shared, step: &MissionStep, attempts: i64, info: &AgentInfo) -> Result<()> {
    update_step(st, step.id, "pending", attempts - 1, &step.result).await?;
    agent_status(st, info, "failed", "stopped".into());
    Ok(())
}

/// Files the step wrote or changed since `since`.
fn step_files(ws: &std::path::Path, since: std::time::SystemTime) -> Vec<PathBuf> {
    let mut files = crate::keepbest::written_since(ws, since);
    files.extend(crate::pagecheck::recently_modified(ws, since));
    files.sort();
    files.dedup();
    files
}

/// The step's own check, proven with tools in the step's chat. The
/// last step's whole-goal check is the mission's final check instead.
/// `None` = no check to prove.
async fn prove_step_check(
    st: &Shared,
    child_id: &str,
    info: &AgentInfo,
    title: &str,
    abort: &Arc<AtomicBool>,
) -> Option<Option<bool>> {
    match split_check(title).1 {
        Some(check) if st.cfg.agent.final_check && !check.to_ascii_lowercase().contains("every done-when") => {
            agent_status(st, info, "working", "proving the step's check…".into());
            let spec = crate::spec::Spec {
                goal: split_check(title).0.to_string(),
                output: "the work of this step".into(),
                done_when: vec![check.to_string()],
                assuming: vec![],
                design: None,
                skills: vec![],
            };
            Some(final_check(st, child_id, &spec, abort, None).await)
        }
        _ => None,
    }
}

/// The step's receipt: its report, the files it changed, and what the
/// checks said.
fn step_receipt(
    ws: &std::path::Path,
    report: &str,
    files: &[PathBuf],
    checks: &Option<(bool, String)>,
    proof: Option<Option<bool>>,
    title: &str,
) -> String {
    let shown: Vec<String> =
        files.iter().take(12).map(|f| f.strip_prefix(ws).unwrap_or(f).to_string_lossy().replace('\\', "/")).collect();
    format!(
        "{}\nFiles changed: {}\nChecks: {}{}",
        report.trim(),
        if shown.is_empty() { "none".to_string() } else { shown.join(", ") },
        match checks {
            Some((true, s)) => format!("passed ({s})"),
            Some((false, s)) => format!("still failing ({s})"),
            None => "none ran".into(),
        },
        match proof {
            Some(Some(true)) => "\nStep check: proven with tools".to_string(),
            Some(None) => "\nStep check: could not run (provider unreachable); judge from the report".to_string(),
            Some(Some(false)) => format!(
                "\nStep check: NOT proven ({}) — see the end of the step chat",
                split_check(title).1.unwrap_or("")
            ),
            None => String::new(),
        }
    )
}

/// A worked step, as the coordinator's verdict needs it.
struct StepDone<'a> {
    step: &'a MissionStep,
    n: usize,
    attempts: i64,
    receipt: &'a str,
    first_line: &'a str,
    info: &'a AgentInfo,
}

/// Act on the coordinator's verdict for a worked step. `Ok(true)` = the
/// goal is reached. A redo leaves its reason in `redo_reason`.
async fn apply_verdict(
    st: &Shared,
    session_id: &str,
    m: &Mission,
    done: &StepDone<'_>,
    verdict: Verdict,
    redo_reason: &mut Option<String>,
) -> Result<bool> {
    let StepDone { step, n, attempts, receipt, first_line, info } = *done;
    match verdict {
        Verdict::Redo(why) if attempts < MAX_ATTEMPTS => {
            update_step(st, step.id, "pending", attempts, receipt).await?;
            agent_status(st, info, "failed", format!("redo: {why}"));
            say(
                st,
                session_id,
                format!("↻ Step {n} again — {}", if why.is_empty() { "not done yet".to_string() } else { why.clone() }),
            )
            .await;
            *redo_reason = Some(why);
        }
        Verdict::Redo(why) => {
            update_step(st, step.id, "failed", attempts, receipt).await?;
            agent_status(st, info, "failed", "gave up after 3 tries".into());
            say(st, session_id, format!("✗ Step {n} failed after {MAX_ATTEMPTS} tries ({why}); moving on.")).await;
        }
        Verdict::Add(new_step) if m.steps.len() < MAX_PLAN_STEPS => {
            let (sid, step_id, saved, added) = (session_id.to_string(), step.id, receipt.to_string(), new_step.clone());
            st.db
                .run(move |db| {
                    db.mission_step_update(step_id, "done", attempts, &saved, None)?;
                    db.mission_step_insert_after(&sid, step_id, &added)
                })
                .await?;
            agent_status(st, info, "done", first_line.to_string());
            say(
                st,
                session_id,
                format!("✓ Step {n}: {} — {first_line}\n➕ Added next: {new_step}", split_check(&step.title).0),
            )
            .await;
        }
        Verdict::Done => {
            update_step(st, step.id, "done", attempts, receipt).await?;
            agent_status(st, info, "done", first_line.to_string());
            say(st, session_id, format!("✓ Step {n}: {} — {first_line}", split_check(&step.title).0)).await;
            // The coordinator says the goal is reached: what is left is not needed.
            return Ok(true);
        }
        Verdict::Next | Verdict::Add(_) => {
            update_step(st, step.id, "done", attempts, receipt).await?;
            agent_status(st, info, "done", first_line.to_string());
            say(st, session_id, format!("✓ Step {n}: {} — {first_line}", split_check(&step.title).0)).await;
        }
    }
    Ok(false)
}

/// `/mission status`: the plan with each step's state and receipt line.
/// T-147: read off the async threads.
pub async fn mission_report(st: &AppState, session_id: &str) -> String {
    let sid = session_id.to_string();
    match st.db.run(move |db| db.mission(&sid)).await {
        Ok(Some(m)) => format!(
            "Mission ({}{}): {}\n{}\n\nReceipts:\n{}",
            m.status,
            if m.deep { ", deep" } else { "" },
            m.goal,
            plan_text(&m),
            done_so_far(&m)
        ),
        _ => "This chat has no mission. Start one with /mission <goal>.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_carries_its_own_check() {
        assert_eq!(
            split_check("Add the cart module — check: `node tests/cart.test.mjs` passes"),
            ("Add the cart module", Some("`node tests/cart.test.mjs` passes"))
        );
        assert_eq!(
            split_check("Draw the heart (check: heart.png opens as a PNG)"),
            ("Draw the heart", Some("heart.png opens as a PNG"))
        );
        assert_eq!(split_check("Build the page layout"), ("Build the page layout", None));
        assert_eq!(split_check("Build it - Check:"), ("Build it", None));
    }

    #[test]
    fn plans_are_read_from_lists() {
        let reply = "Here is the plan:\n1. Build the page layout\n2) Add the cart\n3. **Check that the whole result works**\n\nGood luck";
        assert_eq!(parse_steps(reply), ["Build the page layout", "Add the cart", "Check that the whole result works"]);
        assert_eq!(parse_steps("- one step\n- two step"), ["one step", "two step"]);
        assert!(parse_steps("I will do it all at once.").is_empty());
    }

    /// A whole mission against a fake model: the coordinator plans two
    /// steps, adds a third after the first, and ends with DONE. Each step
    /// writes its file in its own child chat; receipts and the final state
    /// are saved, and the user's approval mode is back afterwards.
    #[tokio::test]
    async fn a_mission_plans_works_adds_a_step_and_finishes() {
        use axum::{routing::post, Router};
        let dir = std::env::temp_dir().join(format!("ocrs-mission-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sse_text = |t: &str| {
            let frame = serde_json::json!({"choices":[{"delta":{"content":t},"finish_reason":"stop"}]});
            format!("data: {frame}\n\ndata: [DONE]\n\n")
        };
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |body: axum::extract::Json<Value>| async move {
                let msgs = body["messages"].as_array().cloned().unwrap_or_default();
                let all = |role: &str| -> String {
                    msgs.iter().filter(|m| m["role"] == role).filter_map(|m| m["content"].as_str()).collect::<Vec<_>>().join("\n")
                };
                let last_role = msgs.last().and_then(|m| m["role"].as_str()).unwrap_or("").to_string();
                let user = all("user");
                let payload = if user.contains("Split the mission") {
                    sse_text("1. Write a.txt\n2. Write b.txt")
                } else if user.contains("Decide what happens next") {
                    let report = user.split("Report of step").nth(1).unwrap_or("").to_string();
                    sse_text(if report.contains("a.txt") {
                        "ADD: Write c.txt"
                    } else if report.contains("c.txt") {
                        "NEXT"
                    } else {
                        "DONE — the goal is reached"
                    })
                } else if user.contains("[mission step") {
                    let brief = user.lines().find(|l| l.starts_with("[mission step")).unwrap_or("").to_string();
                    let file = ["a.txt", "b.txt", "c.txt"].into_iter().find(|f| brief.contains(f)).unwrap_or("x.txt");
                    if last_role == "tool" {
                        sse_text(&format!("Wrote {file}."))
                    } else {
                        let args = serde_json::json!({"path": file, "content": "ok\n"}).to_string();
                        let chunk = serde_json::json!({"choices":[{"delta":{"tool_calls":[
                            {"index":0,"id":"w1","function":{"name":"write","arguments":args}}
                        ]},"finish_reason":null}]});
                        format!("data: {chunk}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n")
                    }
                } else {
                    sse_text("?")
                };
                ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], payload)
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut cfg = crate::config::Config::default();
        cfg.provider.base_url = format!("http://{addr}/v1");
        cfg.provider.model = "mock".into();
        let st = build_state_ephemeral(cfg, dir.clone()).await;
        let s = st.db.create_session("mission", None).unwrap();
        let mut rx = st.events.subscribe();

        let out =
            run_mission(&st, &s.id, Some("make three files"), false, &Arc::new(AtomicBool::new(false))).await.unwrap();
        assert!(out.starts_with("**Mission complete**"), "{out}");
        for f in ["a.txt", "b.txt", "c.txt"] {
            assert!(dir.join(f).is_file(), "{f} written");
        }
        let m = st.db.mission(&s.id).unwrap().unwrap();
        assert_eq!(m.status, "done");
        let titles: Vec<&str> = m.steps.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Write a.txt", "Write c.txt", "Write b.txt"], "the added step runs right after step 1");
        assert!(m.steps.iter().all(|s| s.status == "done"));
        assert!(m.steps[0].result.contains("Files changed: a.txt"), "{}", m.steps[0].result);
        assert!(m.steps.iter().all(|s| s.child_id.is_some()), "each step ran in its own chat");
        assert_eq!(st.perm_mode(), PermissionMode::Default, "approval mode put back");
        let mut cards = 0;
        while let Ok(ev) = rx.try_recv() {
            if let ServerEvent::AgentStatus { parent_id, state, .. } = ev {
                cards += (parent_id == s.id && state == "done") as usize;
            }
        }
        assert_eq!(cards, 3, "one finished card per step");
        let chat: Vec<String> = st
            .db
            .messages(&s.id)
            .unwrap()
            .iter()
            .flat_map(|m| m.parts.clone())
            .filter_map(|p| match p {
                Part::Text { text } => Some(text),
                _ => None,
            })
            .collect();
        assert!(chat.iter().any(|t| t.starts_with("**Mission plan**")));
        assert!(chat.iter().any(|t| t.contains("Added next: Write c.txt")));
        assert!(mission_report(&st, &s.id).await.contains("Mission (done)"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A step the coordinator never accepts is tried MAX_ATTEMPTS times,
    /// then marked failed, and the mission ends instead of looping.
    #[tokio::test]
    async fn a_step_that_is_never_accepted_fails_after_three_tries() {
        use axum::{routing::post, Router};
        let dir = std::env::temp_dir().join(format!("ocrs-mission-redo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let worker_runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let w = worker_runs.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |body: axum::extract::Json<Value>| {
                let w = w.clone();
                async move {
                    let user: String = body["messages"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .filter(|m| m["role"] == "user")
                        .filter_map(|m| m["content"].as_str().map(str::to_string))
                        .collect();
                    let text = if user.contains("Split the mission") {
                        "1. Make it perfect"
                    } else if user.contains("Decide what happens next") {
                        "REDO: not perfect yet"
                    } else {
                        w.fetch_add(1, Ordering::SeqCst);
                        "I looked at it."
                    };
                    let frame = serde_json::json!({"choices":[{"delta":{"content":text},"finish_reason":"stop"}]});
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        format!("data: {frame}\n\ndata: [DONE]\n\n"),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mut cfg = crate::config::Config::default();
        cfg.provider.base_url = format!("http://{addr}/v1");
        cfg.provider.model = "mock".into();
        let st = build_state_ephemeral(cfg, dir.clone()).await;
        let s = st.db.create_session("m", None).unwrap();
        let out = run_mission(&st, &s.id, Some("perfection"), false, &Arc::new(AtomicBool::new(false))).await.unwrap();
        let m = st.db.mission(&s.id).unwrap().unwrap();
        assert_eq!((m.steps[0].status.as_str(), m.steps[0].attempts), ("failed", MAX_ATTEMPTS), "{out}");
        assert!(out.contains("1 failed"), "{out}");
        // Each try is one worker run; the nudge may add one request per try.
        let runs = worker_runs.load(Ordering::SeqCst);
        assert!((3..=9).contains(&runs), "three tries, not an endless loop: {runs}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-060: a mission note that cannot be saved leaves a core.log line.
    #[tokio::test]
    async fn a_lost_note_is_logged() {
        let st = build_state_ephemeral(crate::config::Config::default(), std::env::temp_dir()).await;
        let gone = format!("ses_gone_{}_{}", std::process::id(), crate::db::now_ms_for_tests());
        say(&st, &gone, "step 1 done".into()).await;
        let log = std::fs::read_to_string(core_log_path()).unwrap_or_default();
        assert!(
            log.lines().any(|l| l.contains("[mission]") && l.contains(&gone)),
            "no core.log line for the lost note"
        );
    }

    #[tokio::test]
    async fn resume_without_a_mission_says_how_to_start_one() {
        let st = build_state_ephemeral(crate::config::Config::default(), std::env::temp_dir()).await;
        let s = st.db.create_session("m", None).unwrap();
        let err = run_mission(&st, &s.id, None, false, &Arc::new(AtomicBool::new(false))).await.unwrap_err();
        assert!(format!("{err}").contains("/mission <goal>"));
    }

    /// A mission's automatic approvals cover its own chats only, end with
    /// the guard (an early `?` or a panic too), and never answer what
    /// another chat waits on.
    #[tokio::test]
    async fn mission_approvals_stay_in_the_mission() {
        let mut cfg = crate::config::Config::default();
        cfg.permissions.approval_timeout_secs = 5;
        let st = build_state_ephemeral(cfg, std::env::temp_dir()).await;
        let mission = st.db.create_session("mission", None).unwrap();
        let step = st.db.create_session("mission step 1", Some(&mission.id)).unwrap();
        let other = st.db.create_session("other chat", None).unwrap();
        // The other chat is already waiting on an approval.
        let mut rx = st.events.subscribe();
        let (st2, oid) = (st.clone(), other.id.clone());
        let waiting =
            tokio::spawn(
                async move { check_permission(&st2, &oid, "bash", "rm -rf build", &AtomicBool::new(false)).await },
            );
        loop {
            if let Ok(ServerEvent::ApprovalNeeded { .. }) = rx.recv().await {
                break;
            }
        }
        {
            let _grant = st.auto_approve_session(&mission.id);
            assert_eq!(st.perm_mode_for(&mission.id), PermissionMode::Turbo);
            assert_eq!(st.perm_mode_for(&step.id), PermissionMode::Turbo, "a step chat is the mission's");
            assert_eq!(st.perm_mode_for(&other.id), PermissionMode::Default);
            assert_eq!(st.perm_mode(), PermissionMode::Default, "the user's mode is not changed");
            assert!(check_permission(&st, &step.id, "bash", "cargo build", &AtomicBool::new(false)).await);
            assert_eq!(st.pending_approvals().len(), 1, "the other chat's approval still waits");
        }
        assert_eq!(st.perm_mode_for(&step.id), PermissionMode::Default, "the grant ends with the guard");
        // A mission that fails half way (here: a panic) still gives it back.
        let st3 = st.clone();
        let mid = mission.id.clone();
        let _ = tokio::spawn(async move {
            let _grant = st3.auto_approve_session(&mid);
            panic!("mission blew up");
        })
        .await;
        assert_eq!(st.perm_mode_for(&mission.id), PermissionMode::Default);
        let id = match st.pending_approvals().pop() {
            Some(ServerEvent::ApprovalNeeded { approval_id, .. }) => approval_id,
            other => panic!("still pending: {other:?}"),
        };
        assert!(st.decide(&id, false, false));
        assert!(!waiting.await.unwrap(), "only the user answered it");
    }

    #[test]
    fn verdicts_are_read_leniently() {
        assert_eq!(parse_verdict("NEXT"), Verdict::Next);
        assert_eq!(parse_verdict("**REDO**: the cart total is wrong"), Verdict::Redo("the cart total is wrong".into()));
        assert_eq!(
            parse_verdict("Looks good.\nADD: write tests for the cart"),
            Verdict::Add("write tests for the cart".into())
        );
        assert_eq!(parse_verdict("DONE — all goals met"), Verdict::Done);
        assert_eq!(parse_verdict("I think it is fine"), Verdict::Next, "chatter goes on");
        assert_eq!(find_verdict("I think it is fine"), None);
    }

    /// No verdict (reviewer down, or chatter): an unproven step is redone,
    /// a proven one goes on.
    #[test]
    fn no_verdict_falls_back_to_the_step_check() {
        let unproven = "Report...\nStep check: NOT proven (cart total) — see the end of the step chat";
        assert!(matches!(verdict_without_reviewer(unproven, "x"), Verdict::Redo(_)));
        assert_eq!(verdict_without_reviewer("Report...\nStep check: proven with tools", "x"), Verdict::Next);
        assert_eq!(verdict_without_reviewer("Report, no check ran", "x"), Verdict::Next);
    }
}
