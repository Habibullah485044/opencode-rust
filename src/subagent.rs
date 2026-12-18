//! M2/A3: subagents. The `spawn` tool starts a role (built-in, or from a
//! role file — see `agents::load_subagents`) in a child session with its own
//! tools, model and step limit. A plain spawn waits and returns the child's
//! report; `background: true` returns at once, and the parent manages the
//! child with `agent_wait`, `agent_send`, `agent_stop` and `agent_list`.
//! At most `agent.max_subagents` children of one chat run at the same time;
//! the rest wait in line.

use crate::agents::{self, SubagentDef};
use crate::db::Part;
use crate::provider::{ToolFnSpec, ToolSpec};
use crate::server::{agent_status, run_loop, AgentInfo, LoopOpts, Shared};
use crate::worktree::Isolation;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

fn spec(name: &str, description: &str, parameters: Value) -> ToolSpec {
    ToolSpec {
        kind: "function".into(),
        function: ToolFnSpec { name: name.into(), description: description.into(), parameters },
    }
}

/// Model-facing spec for the `spawn` tool (only present for top-level
/// build-mode runs; plan mode and subagents never see it).
pub fn spawn_spec(roles: &[SubagentDef]) -> ToolSpec {
    let names: Vec<&str> = roles.iter().map(|d| d.name.as_str()).collect();
    spec(
        "spawn",
        &format!(
            "Run a subagent on one task in its own session. Roles:\n{}\n\n\
             Independent parts: one spawn each, in the same turn (they run in parallel). \
             The agent cannot see this chat: give the goal, the files, what done looks like. \
             Workers get separate files. Asked for agents: spawn at once. Small tasks: do them \
             yourself, spawning costs more.",
            agents::subagent_index(roles)
        ),
        json!({
            "type": "object",
            "properties": {
                "subagent": { "type": "string", "enum": names },
                "task": { "type": "string" },
                "background": { "type": "boolean", "description": "Return at once; get the report with agent wait" }
            },
            "required": ["subagent", "task"]
        }),
    )
}

/// The tool for managing spawned agents (offered together with `spawn`).
/// One tool with an `action`, not four: the tool list is sent with every
/// request.
pub fn is_agent_tool(name: &str) -> bool {
    name == "agent"
}

pub fn agent_tool_specs() -> Vec<ToolSpec> {
    vec![spec(
        "agent",
        "Manage spawned agents. wait: block until they finish and get their reports (no ids = \
         every unread one). send: message an agent; a finished one starts again with it. \
         stop: stop one. list: ids, roles, states.",
        json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["wait", "send", "stop", "list"] },
                "ids": { "type": "array", "items": { "type": "string" } },
                "id": { "type": "string" },
                "message": { "type": "string" },
                "timeout_secs": { "type": "integer", "description": "wait: default 600" }
            },
            "required": ["action"]
        }),
    )]
}

/// Where a spawned agent is. `as_str` is the word the agents panel, the
/// `agent list` rows and the report header show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunState {
    Queued,
    Working,
    Done,
    Failed,
    Stopped,
}

impl RunState {
    fn as_str(self) -> &'static str {
        match self {
            RunState::Queued => "queued",
            RunState::Working => "working",
            RunState::Done => "done",
            RunState::Failed => "failed",
            RunState::Stopped => "stopped",
        }
    }
}

/// One spawned agent, from start until it is pruned (see `prune_finished`).
#[derive(Clone)]
struct Run {
    parent: String,
    role: SubagentDef,
    task: String,
    state: RunState,
    started: Instant,
    ended: Option<Instant>,
    report: Option<String>,
    /// New (B-report-cap): the agent's own final reply, not clipped to the
    /// report's 4000 characters (at most `MAX_TEXT_CHARS`). Only pipelines
    /// read it (`Ended::text`); the spawn tool and `agent wait` keep the
    /// clipped report, which is what a model reads.
    text: Option<String>,
    abort: Arc<AtomicBool>,
    /// Messages from the parent, read before the child's next step.
    inbox: Vec<String>,
    background: bool,
    /// The parent has read the latest report.
    delivered: bool,
}

impl Run {
    fn running(&self) -> bool {
        matches!(self.state, RunState::Queued | RunState::Working)
    }

    fn elapsed(&self) -> Duration {
        self.ended.unwrap_or_else(Instant::now).duration_since(self.started)
    }
}

/// Every spawned agent, by child session id.
fn runs() -> &'static Mutex<HashMap<String, Run>> {
    static RUNS: OnceLock<Mutex<HashMap<String, Run>>> = OnceLock::new();
    RUNS.get_or_init(Default::default)
}

fn with_runs<T>(f: impl FnOnce(&mut HashMap<String, Run>) -> T) -> T {
    let mut map = runs().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut map)
}

/// Finished runs whose report was read, kept for `agent list`/`send`. Older
/// ones are forgotten, so a long session does not keep every run forever.
const MAX_FINISHED_RUNS: usize = 64;

/// Forget the oldest finished, delivered runs beyond `MAX_FINISHED_RUNS`.
/// Running runs and unread reports are always kept.
fn prune_finished(m: &mut HashMap<String, Run>) {
    let mut old: Vec<(Instant, String)> = m
        .iter()
        .filter(|(_, r)| !r.running() && r.delivered)
        .map(|(id, r)| (r.ended.unwrap_or(r.started), id.clone()))
        .collect();
    if old.len() <= MAX_FINISHED_RUNS {
        return;
    }
    old.sort();
    let extra = old.len() - MAX_FINISHED_RUNS;
    for (_, id) in old.into_iter().take(extra) {
        m.remove(&id);
    }
}

/// The running places of each parent chat: `agent.max_subagents` permits,
/// so extra spawns wait in line instead of failing. `max` is read on every
/// call, so a changed limit applies from the next spawn on.
fn slots(parent: &str, max: usize) -> Arc<tokio::sync::Semaphore> {
    type Slots = HashMap<String, (usize, Arc<tokio::sync::Semaphore>)>;
    static SLOTS: OnceLock<Mutex<Slots>> = OnceLock::new();
    let max = max.max(1);
    let mut map = SLOTS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    // A chat with nobody running or waiting holds no clone: forget it.
    map.retain(|_, (_, sem)| Arc::strong_count(sem) > 1);
    let (limit, sem) =
        map.entry(parent.to_string()).or_insert_with(|| (max, Arc::new(tokio::sync::Semaphore::new(max))));
    if *limit < max {
        sem.add_permits(max - *limit);
    } else if *limit > max {
        // Take away the free places now, the rest as running agents give
        // theirs back.
        let owed = (*limit - max) - sem.forget_permits(*limit - max);
        if owed > 0 {
            let sem = sem.clone();
            tokio::spawn(async move {
                if let Ok(p) = sem.acquire_many_owned(owed as u32).await {
                    p.forget();
                }
            });
        }
    }
    *limit = max;
    sem.clone()
}

fn info(id: &str, run: &Run) -> AgentInfo {
    AgentInfo { id: id.to_string(), parent: run.parent.clone(), name: run.role.name.clone(), task: run.task.clone() }
}

/// Execute a `spawn` call. A plain spawn waits for the child and returns its
/// report; `background: true` returns the child's id at once.
pub async fn spawn_subagent(st: &Shared, parent_session_id: &str, args: &Value, abort: &AtomicBool) -> Result<String> {
    release_browser(st, parent_session_id);
    let roles = agents::load_subagents(&st.workspace_for(parent_session_id));
    let names = || roles.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join(", ");
    let name = args
        .get("subagent")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing `subagent` (one of: {})", names()))?;
    let task = args
        .get("task")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| anyhow!("missing `task` — give the subagent a complete task"))?;
    let role = roles
        .iter()
        .find(|r| r.name == name)
        .cloned()
        .ok_or_else(|| anyhow!("unknown subagent `{name}` (available: {})", names()))?;
    let background = args.get("background").and_then(Value::as_bool).unwrap_or(false);
    let id = start(st, parent_session_id, role, task, background, abort).await?;
    if background {
        return Ok(format!(
            "[subagent `{name}` → session {id} · started in the background]\n\
             Get its report with agent {{\"action\": \"wait\", \"ids\": [\"{id}\"]}}."
        ));
    }
    wait_for(std::slice::from_ref(&id), None, abort).await;
    if abort.load(Ordering::SeqCst) {
        stop(&id);
        // Give the child a moment to end, so its last status is out.
        wait_for(std::slice::from_ref(&id), Some(Duration::from_secs(5)), &AtomicBool::new(false)).await;
        return Err(anyhow!("subagent `{name}` was aborted before it finished"));
    }
    let run = with_runs(|m| {
        let run = m.get_mut(&id)?;
        run.delivered = true;
        Some(run.clone())
    })
    .ok_or_else(|| anyhow!("subagent `{name}` disappeared"))?;
    match run.state {
        RunState::Done => Ok(run.report.unwrap_or_default()),
        state => Err(anyhow!("{}", run.report.unwrap_or_else(|| format!("subagent `{name}` {}", state.as_str())))),
    }
}

/// How an agent run by a pipeline ended (company mode, `crate::company`).
pub(crate) struct Ended {
    /// The agent's id (its session id): what `ask_again` takes.
    pub id: String,
    /// It finished its work (not failed, not stopped).
    pub done: bool,
    /// The header line, the files written and the agent's own summary
    /// (clipped to 4000 characters, as the spawn tool shows it).
    pub report: String,
    /// New (B-report-cap): the agent's whole final reply (at most
    /// `MAX_TEXT_CHARS`). A director's JSON with 6 work orders is longer
    /// than the report's 4000 characters, and a cut JSON parses to nothing
    /// (company.rs then ran one order instead of six). Parse this, and clip
    /// whatever is passed on to another model.
    // Read by company mode: orders (orders::collect) and verdicts (review).
    pub text: String,
}

/// Run `role` on `task` as a child of `parent` and wait for its report:
/// what a plain `spawn` call does, for a pipeline written in Rust. The role
/// need not be one the `spawn` tool lists. It takes a running place like
/// any spawned agent (`agent.max_subagents`).
pub(crate) async fn run_role(
    st: &Shared,
    parent: &str,
    role: SubagentDef,
    task: &str,
    abort: &AtomicBool,
) -> Result<Ended> {
    // New (B-stop-race): a pipeline that was stopped starts nobody (it
    // used to create the session and start the agent, then stop it).
    if abort.load(Ordering::SeqCst) {
        return Err(anyhow!("aborted"));
    }
    let id = start(st, parent, role, task, false, abort).await?;
    collect(&id, abort).await
}

/// Message a finished agent of `parent` and wait for its new report. It
/// starts again with its history, so a director still knows its own plan
/// and a worker its own change.
pub(crate) async fn ask_again(st: &Shared, parent: &str, id: &str, message: &str, abort: &AtomicBool) -> Result<Ended> {
    let run = with_runs(|m| m.get(id).filter(|r| r.parent == parent).cloned())
        .ok_or_else(|| anyhow!("no agent `{id}` in this chat"))?;
    if run.running() {
        return Err(anyhow!("agent `{id}` is still running"));
    }
    // New (B-stop-race): see run_role.
    if abort.load(Ordering::SeqCst) {
        return Err(anyhow!("aborted"));
    }
    restart(st, id, &run, message, abort).await?;
    collect(id, abort).await
}

/// Start a finished agent again with `message` as its next user message.
/// `abort` is the caller's (the parent run's or the pipeline's) flag.
async fn restart(st: &Shared, id: &str, run: &Run, message: &str, abort: &AtomicBool) -> Result<()> {
    let seen = stops_of(&run.parent);
    let (sid, text) = (id.to_string(), message.to_string());
    st.db.run(move |db| db.add_message(&sid, "user", &[Part::Text { text }])).await?;
    let flag = with_runs(|m| {
        m.get_mut(id).map(|r| {
            r.state = RunState::Queued;
            r.ended = None;
            r.delivered = false;
            r.abort = Arc::new(AtomicBool::new(false));
            r.abort.clone()
        })
    });
    agent_status(st, &info(id, run), "queued", "new message…".into());
    stop_if_stopped_meanwhile(&run.parent, seen, abort, flag.as_deref());
    launch(st.clone(), id.to_string());
    Ok(())
}

/// New (B-stop-race): times `stop_children` ran for each parent chat. A
/// start or restart reads it before its await and again after it
/// registered the run: Stop pressed in between found no run to stop
/// (`stop_children` sees only registered runs), so the agent ran on after
/// the user's Stop (seen with a background spawn and with `agent send`).
fn stops() -> &'static Mutex<HashMap<String, u64>> {
    static STOPS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    STOPS.get_or_init(Default::default)
}

fn stops_of(parent: &str) -> u64 {
    stops().lock().unwrap_or_else(|e| e.into_inner()).get(parent).copied().unwrap_or(0)
}

/// Stop a just-registered run (its own flag `run_abort`) when the caller
/// was stopped already, or when its parent's agents were stopped since
/// `seen`. It then ends as "stopped before it started" without working.
fn stop_if_stopped_meanwhile(parent: &str, seen: u64, abort: &AtomicBool, run_abort: Option<&AtomicBool>) {
    if abort.load(Ordering::SeqCst) || stops_of(parent) != seen {
        if let Some(flag) = run_abort {
            crate::server::signal_abort(flag);
        }
    }
}

/// Wait for agent `id` to end and take its report (marked as read). An
/// abort stops the agent and is an error.
async fn collect(id: &str, abort: &AtomicBool) -> Result<Ended> {
    let ids = [id.to_string()];
    wait_for(&ids, None, abort).await;
    if abort.load(Ordering::SeqCst) {
        stop(id);
        // Give the agent a moment to end, so its last status is out.
        wait_for(&ids, Some(Duration::from_secs(5)), &AtomicBool::new(false)).await;
        return Err(anyhow!("aborted"));
    }
    let run = with_runs(|m| {
        let run = m.get_mut(id)?;
        run.delivered = true;
        Some(run.clone())
    })
    .ok_or_else(|| anyhow!("agent `{id}` disappeared"))?;
    Ok(Ended {
        id: id.to_string(),
        done: run.state == RunState::Done,
        report: run.report.unwrap_or_default(),
        text: run.text.unwrap_or_default(),
    })
}

/// Create the child session, register the run and start it. Returns the
/// child's id (its session id).
async fn start(
    st: &Shared,
    parent: &str,
    role: SubagentDef,
    task: &str,
    background: bool,
    abort: &AtomicBool,
) -> Result<String> {
    let seen = stops_of(parent);
    let (title, parent_id, text) = (format!("sub:{}", role.name), parent.to_string(), task.to_string());
    let session = st
        .db
        .run(move |db| {
            let session = db.create_session(&title, Some(&parent_id))?;
            db.add_message(&session.id, "user", &[Part::Text { text }])?;
            Ok(session)
        })
        .await?;
    let run = Run {
        parent: parent.to_string(),
        role,
        task: task.to_string(),
        state: RunState::Queued,
        started: Instant::now(),
        ended: None,
        report: None,
        text: None,
        abort: Arc::new(AtomicBool::new(false)),
        inbox: Vec::new(),
        background,
        delivered: false,
    };
    agent_status(st, &info(&session.id, &run), "queued", "waiting for a free place…".into());
    let flag = run.abort.clone();
    with_runs(|m| {
        m.insert(session.id.clone(), run);
        prune_finished(m);
    });
    stop_if_stopped_meanwhile(parent, seen, abort, Some(&flag));
    launch(st.clone(), session.id.clone());
    Ok(session.id)
}

/// Run the child as its own task. Deliberately NOT async (like
/// `spawn_claimed_run`): it keeps run_loop → spawn → run_loop from being one
/// recursive future type.
fn launch(st: Shared, id: String) {
    let child = (st.clone(), id.clone());
    spawn_guarded(st, id, async move { run_child(&child.0, &child.1).await });
}

/// Run one agent's `work` as a task that always ends the run. New
/// (B-stop-race): without the guard a panic in `run_child` skipped
/// `finish`, the run stayed "working" for good, `wait_for(None)` waited
/// forever, and a company run (and the chat's "Thinking…") never ended.
fn spawn_guarded<F>(st: Shared, id: String, work: F)
where
    F: std::future::Future<Output = Result<(RunState, String, String)>> + Send + 'static,
{
    /// Ends the run as failed when dropped still armed: the task
    /// panicked, or the runtime dropped it before it finished.
    struct EndGuard {
        st: Shared,
        id: String,
        armed: bool,
    }
    impl Drop for EndGuard {
        fn drop(&mut self) {
            if self.armed {
                let why = "error: the agent's run crashed before it ended; its work so far is kept";
                finish(&self.st, &self.id, RunState::Failed, why.to_string(), why.to_string());
            }
        }
    }
    tokio::spawn(async move {
        let mut guard = EndGuard { st, id, armed: true };
        let (state, report, text) = match work.await {
            Ok(ended) => ended,
            Err(e) => (RunState::Failed, format!("error: {e:#}"), format!("error: {e:#}")),
        };
        guard.armed = false;
        finish(&guard.st, &guard.id, state, report, text);
    });
}

/// Record how a run ended and tell the agents panel (and, for a background
/// agent, the parent chat).
fn finish(st: &Shared, id: &str, state: RunState, report: String, text: String) {
    let Some(run) = with_runs(|m| {
        let run = m.get_mut(id)?;
        run.state = state;
        run.ended = Some(Instant::now());
        run.report = Some(report.clone());
        run.text = Some(text);
        Some(run.clone())
    }) else {
        return;
    };
    run_ended().notify_waiters();
    let first = report.lines().nth(1).or(report.lines().next()).unwrap_or("");
    let panel = if state == RunState::Stopped { "failed" } else { state.as_str() };
    agent_status(st, &info(id, &run), panel, first.to_string());
    if run.background {
        let _ = st.events.send(crate::server::ServerEvent::Note {
            session_id: run.parent.clone(),
            text: format!("background agent `{}` ({id}) {}", run.role.name, state.as_str()),
        });
    }
}

/// Wait for a place, run the role's loop (again while messages arrive), and
/// build the report. Returns the end state, the report and the agent's
/// uncut final reply (B-report-cap).
async fn run_child(st: &Shared, id: &str) -> Result<(RunState, String, String)> {
    let run = with_runs(|m| m.get(id).cloned()).ok_or_else(|| anyhow!("unknown agent {id}"))?;
    let abort = run.abort.clone();
    let role = run.role.clone();
    let agent = info(id, &run);
    let sem = slots(&run.parent, st.cfg.agent.max_subagents);
    let _permit = tokio::select! {
        p = sem.acquire_owned() => p.ok(),
        _ = crate::server::aborted(&abort) => None,
    };
    if abort.load(Ordering::SeqCst) {
        let (stopped, why) = (RunState::Stopped, "stopped before it started");
        return Ok((stopped, report(st, id, &run, stopped.as_str(), why).await, why.to_string()));
    }
    with_runs(|m| m.get_mut(id).map(|r| r.state = RunState::Working));
    agent_status(st, &agent, "working", "starting…".into());

    let project_ws = st.workspace_for(id);
    let mut system = child_system(st, id, &run, &project_ws);
    // F-05: an isolated role runs in its own git worktree and keeps to the
    // built-in tools among its own.
    let isolate = role.isolate.unwrap_or(st.cfg.agent.isolate_workers && role.name == "worker");
    let iso = match isolate {
        true => Some(Isolation::start_async(project_ws.clone(), st.state_dir.clone(), role.name.clone()).await),
        false => None,
    };
    let iso_ws = iso.as_ref().and_then(|i| i.workspace());
    let mut allow = role.tools.clone();
    if let Some(ws) = &iso_ws {
        system.push_str(&crate::worktree::isolation_prompt(ws));
        allow = Some(crate::worktree::isolated_tools(role.tools.as_deref()));
    }
    // A read-only role may use the cheaper small model.
    let small = if role.read_only { st.small_model().await } else { None };
    let model = role.model.clone().or(small);
    let opts = LoopOpts {
        system,
        emit_activity: false, // activity goes to the agents panel instead
        allow,
        can_spawn: false, // no recursive spawning
        agent: Some(agent.clone()),
        workspace: iso_ws.or_else(|| st.run_workspace(id)),
        model,
        max_steps: role.max_steps,
    };
    let out = run_rounds(st, id, &opts, &abort).await;
    let aborted = abort.load(Ordering::SeqCst);
    let (state, mut summary, text) = end_state(out, aborted);
    // F-05: report what the worktree produced, or why there was none. The
    // user sees it as a note too. A stopped worker's changes are dropped;
    // a failed one's are saved like a finished one's.
    match iso {
        Some(iso) if aborted => iso.discard_async().await,
        Some(iso) => {
            let made = iso.finish_async().await;
            let _ = st.events.send(crate::server::ServerEvent::Note {
                session_id: run.parent.clone(),
                text: format!("{} {id}: {made}", role.name),
            });
            summary.push_str("\n\n");
            summary.push_str(&made);
        }
        None => {}
    }
    Ok((state, report(st, id, &run, state.as_str(), &summary).await, text))
}

/// The child's system prompt: the shared prompt for its parent chat's
/// project folder, the role's prompt, and the subagent rules.
fn child_system(st: &Shared, id: &str, run: &Run, project_ws: &std::path::Path) -> String {
    let agents_md = crate::skills::load_agents_md(project_ws);
    let system = agents::compose_system(agents::PromptInputs {
        workspace: project_ws,
        mode: crate::agents::AgentMode::Build,
        configured: Some(&run.role.system),
        agents_md: agents_md.as_deref(),
        skills: &[],
        ponytail: st.ponytail_level(&run.parent), // P-05: parent's level
        baked: &crate::skills::load_baked(&st.skill_base),
        lessons: crate::server::load_lessons(st, project_ws).as_deref(),
        web: crate::agents::is_web_task(&run.task),
        map: Some(&crate::repomap::for_chat(id, project_ws, &st.state_dir, &run.task, st.cfg.agent.repo_map_tokens)),
        pack: crate::focuscode::load_pack(&st.cfg.focuscode).map(|(name, body)| agents::pack_section(&name, &body)),
    });
    // B-27: the shared prompt says "ask when unclear"; a child has nobody to ask.
    const CHILD_RULES: &str = "\n\n## Running as a subagent\n\n\
        Nobody can answer questions during this run. Do not ask clarifying \
        questions: make the most reasonable assumption, say which one in your \
        summary, and finish the task. End with a short report: what you found \
        or changed (with file paths), how you checked it, and anything left open.";
    format!("{system}{CHILD_RULES}")
}

/// Run the loop, and again for each message that came in after the last
/// step. An error ends the rounds; the caller still collects the worktree.
async fn run_rounds(st: &Shared, id: &str, opts: &LoopOpts, abort: &AtomicBool) -> Result<String> {
    let mut out = run_loop(st, id, opts, abort).await;
    while out.is_ok() && !abort.load(Ordering::SeqCst) {
        let Some(text) = take_inbox(id) else { break };
        let sid = id.to_string();
        st.db.run(move |db| db.add_message(&sid, "user", &[Part::Text { text }])).await?;
        out = run_loop(st, id, opts, abort).await;
    }
    out
}

/// Longest summary in a report: what the spawn tool hands the parent model.
const MAX_REPORT_CHARS: usize = 4000;
/// New (B-report-cap): longest final reply kept for a pipeline
/// (`Ended::text`). Far above any plan a director writes (6 orders are
/// 2-3k tokens); it only bounds memory for a model that runs away.
const MAX_TEXT_CHARS: usize = 64_000;

/// At most `max` characters of `text`, with "…" when cut.
fn capped(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect::<String>() + "…"
}

/// How the rounds ended, the child's summary (capped for the report) and
/// its whole final reply (capped at `MAX_TEXT_CHARS`, for pipelines).
fn end_state(out: Result<String>, aborted: bool) -> (RunState, String, String) {
    let (state, summary) = match out {
        // B-27: run_loop returns "aborted" when stopped; that is not a result.
        _ if aborted => (RunState::Stopped, "stopped before it finished".to_string()),
        Ok(text) if text.trim() == "aborted" => (RunState::Stopped, "stopped before it finished".to_string()),
        Ok(text) if text.trim().is_empty() => (RunState::Done, "(no summary)".to_string()),
        Ok(text) => (RunState::Done, text),
        Err(e) => (RunState::Failed, format!("error: {e:#}")),
    };
    (state, capped(&summary, MAX_REPORT_CHARS), capped(&summary, MAX_TEXT_CHARS))
}

/// The report the parent reads: one header line with the facts, the files
/// the child wrote, then its own summary.
async fn report(st: &Shared, id: &str, run: &Run, state: &str, summary: &str) -> String {
    let sid = id.to_string();
    let (messages, usage) = st
        .db
        .run(move |db| Ok((db.messages(&sid).unwrap_or_default(), db.usage_totals(Some(&sid), None).ok())))
        .await
        .unwrap_or_default();
    let mut calls = 0;
    let mut files: Vec<String> = Vec::new();
    // Paths of write/edit calls by call id; listed once their result is ok.
    let mut writes: HashMap<String, String> = HashMap::new();
    for m in messages {
        for p in m.parts {
            match p {
                Part::ToolCall { id, name, input } => {
                    calls += 1;
                    let path = input.get("path").and_then(Value::as_str);
                    if let (true, Some(path)) = (matches!(name.as_str(), "write" | "edit"), path) {
                        writes.insert(id, path.to_string());
                    }
                }
                Part::ToolResult { tool_id, output, is_error } => {
                    let ok = !is_error && !output.starts_with("error");
                    if let Some(path) = writes.remove(&tool_id).filter(|_| ok) {
                        if !files.contains(&path) {
                            files.push(path);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut head = format!(
        "[subagent `{}` → session {id} · {state} · {:.1}s · {calls} tool call{}",
        run.role.name,
        run.elapsed().as_secs_f64(),
        if calls == 1 { "" } else { "s" },
    );
    if let Some(u) = usage {
        if u.input + u.output > 0 {
            head.push_str(&format!(" · {} tokens", u.input + u.output));
        }
    }
    head.push(']');
    if !files.is_empty() {
        head.push_str(&format!("\nFiles written: {}", files.join(", ")));
    }
    // A failed agent's work so far stays in its session: tell the parent
    // how to go on instead of leaving it at the error.
    let next = if state == "failed" {
        format!(
            "\n\nThis agent did not finish; its work so far is kept. Next: resume it with \
             agent {{\"action\": \"send\", \"id\": \"{id}\", \"message\": \"continue the task\"}}, \
             or do the rest yourself — do not start over."
        )
    } else {
        String::new()
    };
    format!("{head}\n{summary}{next}")
}

/// Woken each time a run ends (see `finish`), so `wait_for` needs no polling.
fn run_ended() -> &'static tokio::sync::Notify {
    static ENDED: OnceLock<tokio::sync::Notify> = OnceLock::new();
    ENDED.get_or_init(tokio::sync::Notify::new)
}

/// Wait until none of `ids` is queued or working, `timeout` passes, or
/// `abort` is set.
async fn wait_for(ids: &[String], timeout: Option<Duration>, abort: &AtomicBool) {
    let ended = async {
        loop {
            let notified = run_ended().notified();
            tokio::pin!(notified);
            // Registered before the check, so a run ending in between is not lost.
            notified.as_mut().enable();
            if !with_runs(|m| ids.iter().any(|id| m.get(id).is_some_and(Run::running))) {
                return;
            }
            notified.await;
        }
    };
    let deadline = async {
        match timeout {
            Some(t) => tokio::time::sleep(t).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = ended => {}
        _ = crate::server::aborted(abort) => {}
        _ = deadline => {}
    }
}

/// Ask one agent to stop. False when it is not running.
pub fn stop(id: &str) -> bool {
    with_runs(|m| match m.get(id) {
        Some(run) if run.running() => {
            crate::server::signal_abort(&run.abort);
            true
        }
        _ => false,
    })
}

/// True when a `review` agent of `parent` finished its work after `since`.
pub fn reviewed_since(parent: &str, since: Instant) -> bool {
    with_runs(|m| {
        m.values()
            .any(|r| r.parent == parent && r.role.name == "review" && r.state == RunState::Done && r.started >= since)
    })
}

/// Stop every running agent of a parent chat (the user stopped its run).
pub fn stop_children(parent: &str) {
    // Counted first, so a start that registers after the loop below still
    // sees that Stop came (B-stop-race).
    *stops().lock().unwrap_or_else(|e| e.into_inner()).entry(parent.to_string()).or_default() += 1;
    with_runs(|m| {
        for run in m.values().filter(|r| r.parent == parent && r.running()) {
            crate::server::signal_abort(&run.abort);
        }
    });
}

fn take_inbox(id: &str) -> Option<String> {
    with_runs(|m| {
        let run = m.get_mut(id)?;
        if run.inbox.is_empty() {
            return None;
        }
        let msgs = std::mem::take(&mut run.inbox);
        Some(format!("Message from the parent agent:\n\n{}", msgs.join("\n\n")))
    })
}

/// Mail for a run before its next step: a child's messages from its parent,
/// or a parent's finished background reports it has not read yet.
pub fn take_mail(session_id: &str) -> Option<String> {
    if let Some(text) = take_inbox(session_id) {
        return Some(text);
    }
    let reports: Vec<String> = with_runs(|m| {
        m.values_mut()
            .filter(|r| r.parent == session_id && r.background && !r.delivered && !r.running())
            .map(|r| {
                r.delivered = true;
                r.report.clone().unwrap_or_default()
            })
            .collect()
    });
    (!reports.is_empty()).then(|| format!("Background agents finished:\n\n{}", reports.join("\n\n---\n\n")))
}

/// Execute the `agent` tool (wait, send, stop, list) for the agents of
/// `parent`.
/// A chat that starts or messages its agents gives up the browser panel,
/// so they can use it at once (it waits on them anyway).
fn release_browser(st: &Shared, parent: &str) {
    if let Some(handle) = st.browser.lock().ok().and_then(|g| g.clone()) {
        handle.release(parent);
    }
}

pub async fn agent_tool(st: &Shared, parent: &str, input: &Value, abort: &AtomicBool) -> (String, bool) {
    release_browser(st, parent);
    let action = input.get("action").and_then(Value::as_str).unwrap_or("");
    match agent_tool_inner(st, parent, action, input, abort).await {
        Ok(out) => (out, true),
        Err(e) => (format!("error: {e:#}"), false),
    }
}

async fn agent_tool_inner(st: &Shared, parent: &str, name: &str, input: &Value, abort: &AtomicBool) -> Result<String> {
    let mine = |id: &str| with_runs(|m| m.get(id).filter(|r| r.parent == parent).cloned());
    let id_arg = || {
        let id = input.get("id").and_then(Value::as_str).ok_or_else(|| anyhow!("missing `id`"))?;
        mine(id)
            .map(|run| (id.to_string(), run))
            .ok_or_else(|| anyhow!("no agent `{id}` in this chat — action list shows the ids"))
    };
    match name {
        "list" => {
            let mut rows: Vec<(Instant, String)> = with_runs(|m| {
                m.iter()
                    .filter(|(_, r)| r.parent == parent)
                    .map(|(id, r)| {
                        let task: String = r.task.chars().take(80).collect();
                        (
                            r.started,
                            format!(
                                "{id} · {} · {} · {:.0}s · {task}",
                                r.role.name,
                                r.state.as_str(),
                                r.elapsed().as_secs_f64()
                            ),
                        )
                    })
                    .collect()
            });
            rows.sort_by_key(|(t, _)| *t);
            Ok(if rows.is_empty() {
                "no agents spawned in this chat".into()
            } else {
                rows.into_iter().map(|(_, r)| r).collect::<Vec<_>>().join("\n")
            })
        }
        "stop" => {
            let (id, _) = id_arg()?;
            Ok(if stop(&id) { format!("stopping {id}") } else { format!("{id} is not running") })
        }
        "send" => {
            let (id, run) = id_arg()?;
            let message = input
                .get("message")
                .and_then(Value::as_str)
                .filter(|t| !t.trim().is_empty())
                .ok_or_else(|| anyhow!("missing `message`"))?;
            if run.running() {
                with_runs(|m| m.get_mut(&id).map(|r| r.inbox.push(message.to_string())));
                return Ok(format!("sent; {id} reads it before its next step"));
            }
            restart(st, &id, &run, message, abort).await?;
            Ok(format!("sent; {id} started again — collect its report with agent wait"))
        }
        "wait" => {
            let ids: Vec<String> = match input.get("ids").and_then(Value::as_array) {
                Some(list) => {
                    let ids: Vec<String> = list.iter().filter_map(Value::as_str).map(String::from).collect();
                    if let Some(bad) = ids.iter().find(|id| mine(id).is_none()) {
                        return Err(anyhow!("no agent `{bad}` in this chat — action list shows the ids"));
                    }
                    ids
                }
                None => with_runs(|m| {
                    m.iter()
                        .filter(|(_, r)| r.parent == parent && (r.running() || !r.delivered))
                        .map(|(id, _)| id.clone())
                        .collect()
                }),
            };
            if ids.is_empty() {
                return Ok("no agents to wait for: every report has been read".into());
            }
            let secs = input.get("timeout_secs").and_then(Value::as_u64).unwrap_or(600).clamp(1, 3600);
            wait_for(&ids, Some(Duration::from_secs(secs)), abort).await;
            let mut done = Vec::new();
            let mut busy = Vec::new();
            with_runs(|m| {
                for id in &ids {
                    let Some(r) = m.get_mut(id) else { continue };
                    if r.running() {
                        busy.push(format!(
                            "{id} ({}, {}, {:.0}s)",
                            r.role.name,
                            r.state.as_str(),
                            r.elapsed().as_secs_f64()
                        ));
                    } else {
                        r.delivered = true;
                        done.push(r.report.clone().unwrap_or_default());
                    }
                }
            });
            let mut out = done.join("\n\n---\n\n");
            if !busy.is_empty() {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(&format!("Still running: {}", busy.join(", ")));
            }
            Ok(out)
        }
        other => Err(anyhow!("unknown action `{other}` (wait, send, stop or list)")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::tool_allowed;

    /// Mock OpenAI-compatible provider: first turn (last msg not a tool
    /// result) emits a `spawn` tool call; afterwards a plain text reply.
    /// The reply echoes whether `bash` was present in the request's tools —
    /// so callers can assert spec filtering end-to-end.
    async fn mock_spawn_llm() -> String {
        use axum::{routing::post, Router};
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|body: axum::extract::Json<Value>| async move {
                let msgs = body["messages"].as_array().cloned().unwrap_or_default();
                let last_role = msgs.last().and_then(|m| m["role"].as_str()).unwrap_or("");
                let has_bash = body["tools"]
                    .as_array()
                    .map(|ts| ts.iter().any(|t| t["function"]["name"] == "bash"))
                    .unwrap_or(false);
                let payload = if last_role != "tool" {
                    r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_sp","function":{"name":"spawn","arguments":"{\"subagent\":\"explore\",\"task\":\"inspect the tree\"}"}}]},"finish_reason":null}]}

data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}

data: [DONE]

"#
                    .to_string()
                } else {
                    let content = if has_bash { "done bash=yes" } else { "done bash=no" };
                    format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{content}\"}},\"finish_reason\":null}}]}}\n\ndata: [DONE]\n\n"
                    )
                };
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    payload,
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}/v1")
    }

    #[test]
    fn spawn_spec_shape() {
        let s = spawn_spec(&agents::builtin_subagents());
        assert_eq!(s.function.name, "spawn");
        assert_eq!(s.function.parameters["required"], json!(["subagent", "task"]));
        let names = s.function.parameters["properties"]["subagent"]["enum"].as_array().unwrap();
        let names: Vec<&str> = names.iter().filter_map(Value::as_str).collect();
        assert_eq!(names, vec!["explore", "research", "plan", "worker", "review"]);
    }

    #[tokio::test]
    async fn spawn_rejects_bad_args_and_unknown_subagent() {
        let dir = std::env::temp_dir().join(format!("ocrs-spawn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.provider.base_url = "http://127.0.0.1:9".into();
        cfg.provider.model = "stub".into();
        let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
        let s = st.db.create_session("p", None).unwrap();
        let abort = AtomicBool::new(false);

        let err = spawn_subagent(&st, &s.id, &json!({}), &abort).await.unwrap_err();
        assert!(err.to_string().contains("missing `subagent`"));
        let err = spawn_subagent(&st, &s.id, &json!({"subagent": "explore", "task": ""}), &abort).await.unwrap_err();
        assert!(err.to_string().contains("missing `task`"));
        let err = spawn_subagent(&st, &s.id, &json!({"subagent": "nope", "task": "t"}), &abort).await.unwrap_err();
        assert!(err.to_string().contains("unknown subagent"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// End-to-end: parent run spawns `explore`; child runs the shared loop
    /// with a restricted toolset; parent gets the summary as a tool result.
    #[tokio::test]
    async fn parent_spawn_runs_child_session_and_returns_summary() {
        let dir = std::env::temp_dir().join(format!(
            "ocrs-spawn-e2e-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.permissions.defaults.insert("bash".into(), "allow".into());
        cfg.permissions.defaults.insert("spawn".into(), "allow".into());
        cfg.permissions.approval_timeout_secs = 2;
        cfg.provider.base_url = mock_spawn_llm().await;
        cfg.provider.model = "mock".into();

        let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
        let s = st.db.create_session("main", None).unwrap();
        let abort = AtomicBool::new(false);
        crate::server::run_agent(&st, &s.id, "please explore", abort.into()).await;

        let msgs = st.db.messages(&s.id).unwrap();
        // user → assistant spawn call → tool result → assistant final text.
        assert!(msgs.iter().any(|m| m.role == "assistant"
            && m.parts.iter().any(|p| matches!(p, Part::ToolCall { name, .. } if name == "spawn"))));
        let tool_msg = msgs.iter().find(|m| m.role == "tool").expect("spawn result");
        let text = match &tool_msg.parts[0] {
            Part::ToolResult { output, is_error, .. } => {
                assert!(!is_error, "spawn succeeded: {output}");
                output.clone()
            }
            other => panic!("wrong part {other:?}"),
        };
        assert!(text.contains("[subagent `explore`"), "summary wrapper: {text}");

        // Child session exists, parented, with the task as its user message.
        let all = st.db.list_sessions().unwrap();
        let child = all.iter().find(|x| x.parent_id.as_deref() == Some(s.id.as_str())).expect("child session created");
        assert!(child.title.starts_with("sub:"));
        let child_msgs = st.db.messages(&child.id).unwrap();
        assert!(child_msgs.iter().any(|m| m.role == "user"
            && m.parts.iter().any(|p| matches!(p, Part::Text { text } if text == "inspect the tree"))));

        // Spec filtering proven end-to-end: the PARENT ran with base tools
        // (bash present → its final text echoes that)…
        let parent_final = msgs
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .and_then(|m| m.parts.first())
            .and_then(|p| match p {
                Part::Text { text } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default();
        assert_eq!(parent_final, "done bash=yes");
        // …while the explore CHILD ran read-only (bash absent in its specs).
        let child_final = st
            .db
            .messages(&child.id)
            .unwrap()
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .and_then(|m| m.parts.first())
            .and_then(|p| match p {
                Part::Text { text } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default();
        assert_eq!(child_final, "done bash=no");
        assert!(text.contains("done bash=no"), "summary carries child output");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Plan mode: no `spawn` tool in specs, and direct calls are blocked.
    #[tokio::test]
    async fn plan_mode_has_no_spawn_tool() {
        let dir = std::env::temp_dir().join(format!("ocrs-spawn-plan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.provider.base_url = "http://127.0.0.1:9".into();
        let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
        let s = st.db.create_session("plan", None).unwrap();
        st.set_mode(&s.id, crate::agents::AgentMode::Plan);

        // Build the same spec list run_loop builds, via the public pieces.
        let mut specs = crate::tools::tool_specs();
        specs.extend(st.mcp.lock().await.specs());
        specs.push(spawn_spec(&agents::builtin_subagents()));
        let kept: Vec<String> =
            crate::agents::AgentMode::Plan.filter_specs(specs).into_iter().map(|x| x.function.name).collect();
        assert!(!kept.contains(&"spawn".to_string()));
        assert!(!kept.contains(&"bash".to_string()));
        assert!(kept.contains(&"read".to_string()));

        // And the mode gate blocks a direct call, even with can_spawn.
        let opts = LoopOpts {
            model: None,
            max_steps: None,
            system: "s".into(),
            emit_activity: false,
            allow: None,
            can_spawn: true,
            workspace: None,
            agent: None,
        };
        assert!(!tool_allowed(crate::agents::AgentMode::Plan, &opts, "spawn"));
        assert!(!tool_allowed(crate::agents::AgentMode::Plan, &opts, "bash"));
        assert!(tool_allowed(crate::agents::AgentMode::Plan, &opts, "read"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// M7: two spawn calls in one turn run CONCURRENTLY — both "starting…"
    /// statuses land before either finishes — tool results are recorded in
    /// call order, and the agents panel gets live status for both agents.
    #[tokio::test]
    async fn parallel_spawns_run_together_and_report_agent_status() {
        use axum::{routing::post, Router};
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|body: axum::extract::Json<Value>| async move {
                let msgs = body["messages"].as_array().cloned().unwrap_or_default();
                let last_role = msgs.last().and_then(|m| m["role"].as_str()).unwrap_or("");
                let payload = if last_role != "tool" {
                    r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_sp1","function":{"name":"spawn","arguments":"{\"subagent\":\"explore\",\"task\":\"task one\"}"}},{"index":1,"id":"call_sp2","function":{"name":"spawn","arguments":"{\"subagent\":\"worker\",\"task\":\"task two\"}"}}]},"finish_reason":null}]}
data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}
data: [DONE]

"#
                        .to_string()
                } else {
                    "data: {\"choices\":[{\"delta\":{\"content\":\"all done\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n"
                        .to_string()
                };
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    payload,
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!(
            "ocrs-spawn-par-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.permissions.defaults.insert("bash".into(), "allow".into());
        cfg.permissions.defaults.insert("spawn".into(), "allow".into());
        cfg.permissions.approval_timeout_secs = 2;
        cfg.provider.base_url = format!("http://{addr}/v1");
        cfg.provider.model = "mock".into();

        let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
        let s = st.db.create_session("main", None).unwrap();
        let mut rx = st.events.subscribe();
        let abort = AtomicBool::new(false);
        crate::server::run_agent(&st, &s.id, "split the work", abort.into()).await;

        // Both children ran, parented to the main session.
        let all = st.db.list_sessions().unwrap();
        let kids: Vec<_> = all.iter().filter(|x| x.parent_id.as_deref() == Some(s.id.as_str())).collect();
        assert_eq!(kids.len(), 2, "one child session per spawn");

        // Tool results recorded in call order, with each subagent's summary.
        let msgs = st.db.messages(&s.id).unwrap();
        let results: Vec<String> = msgs
            .iter()
            .filter_map(|m| match m.parts.first() {
                Some(Part::ToolResult { tool_id, output, .. }) => Some(format!("{tool_id}:{output}")),
                _ => None,
            })
            .collect();
        assert!(results.len() >= 2, "two spawn results, got {results:?}");
        assert!(results[0].starts_with("call_sp1:"), "call order: {}", results[0]);
        assert!(results[1].starts_with("call_sp2:"), "call order: {}", results[1]);
        assert!(results[0].contains("[subagent `explore`"), "{}", results[0]);
        assert!(results[1].contains("[subagent `worker`"), "{}", results[1]);

        // Agents panel statuses: both agents started before the first one
        // finished (they really ran in parallel), and each reached `done`.
        let mut evs = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let crate::server::ServerEvent::AgentStatus { agent_id, state, .. } = ev {
                evs.push((agent_id, state));
            }
        }
        let first_done = evs.iter().position(|(_, state)| state == "done").expect("a done event");
        let started: std::collections::HashSet<&str> = evs[..first_done].iter().map(|(id, _)| id.as_str()).collect();
        assert!(started.len() >= 2, "both agents started before the first finish: {evs:?}");
        let done: std::collections::HashSet<&String> =
            evs.iter().filter(|(_, state)| state == "done").map(|(id, _)| id).collect();
        assert_eq!(done.len(), 2, "both agents reached done: {evs:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// F-05: with `agent.isolate_workers`, a `worker` edits its own git
    /// worktree. The real workspace stays untouched, the summary carries a
    /// patch that applies, and no worktree is left behind.
    #[tokio::test]
    async fn isolated_worker_returns_a_patch_and_leaves_the_workspace_alone() {
        use axum::{routing::post, Router};
        // The worker's model: a `write` call first, then (after the result) text.
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|body: axum::extract::Json<Value>| async move {
                let msgs = body["messages"].as_array().cloned().unwrap_or_default();
                let last_role = msgs.last().and_then(|m| m["role"].as_str()).unwrap_or("");
                let payload = if last_role == "tool" {
                    "data: {\"choices\":[{\"delta\":{\"content\":\"wrote it\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
                        .to_string()
                } else {
                    let args = json!({"path": "from_worker.txt", "content": "hi\n"}).to_string();
                    let frame = json!({"choices": [{"delta": {"tool_calls": [{
                        "index": 0,
                        "id": "call_w",
                        "function": {"name": "write", "arguments": args}
                    }]}, "finish_reason": null}]});
                    format!(
                        "data: {frame}\n\n\
                         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
                         data: [DONE]\n\n"
                    )
                };
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    payload,
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let dir = std::env::temp_dir().join(format!("ocrs-iso-worker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| crate::gitsnap::git(&dir, args).unwrap();
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        git(&["config", "commit.gpgsign", "false"]);
        git(&["config", "core.autocrlf", "false"]); // exact bytes on Windows too
        std::fs::write(dir.join("readme.txt"), "base\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);

        let mut cfg = crate::config::Config::default();
        cfg.agent.isolate_workers = true;
        cfg.permissions.defaults.insert("write".into(), "allow".into());
        cfg.permissions.approval_timeout_secs = 2;
        cfg.provider.base_url = format!("http://{addr}/v1");
        cfg.provider.model = "mock".into();
        let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
        let s = st.db.create_session("main", None).unwrap();
        let args = json!({"subagent": "worker", "task": "write the file"});
        let out = spawn_subagent(&st, &s.id, &args, &AtomicBool::new(false)).await.unwrap();

        assert!(!dir.join("from_worker.txt").exists(), "the real workspace is untouched");
        assert!(out.contains("[isolated worktree]") && out.contains("from_worker.txt"), "{out}");
        let patch = out.lines().find_map(|l| l.strip_prefix("Patch: ")).expect("patch path in the summary").to_string();
        git(&["apply", &patch]);
        assert_eq!(std::fs::read_to_string(dir.join("from_worker.txt")).unwrap(), "hi\n");
        let list = git(&["worktree", "list", "--porcelain"]);
        let count = list.lines().filter(|l| l.starts_with("worktree ")).count();
        assert_eq!(count, 1, "only the main worktree is left: {list}");
        let _ = std::fs::remove_file(&patch);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod b27_tests {
    use super::*;

    /// Mock provider: waits `delay_ms`, then answers "got: <last user text>".
    async fn echo_llm(delay_ms: u64) -> String {
        use axum::{routing::post, Router};
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |body: axum::extract::Json<Value>| async move {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                let msgs = body["messages"].as_array().cloned().unwrap_or_default();
                let last = msgs
                    .iter()
                    .rev()
                    .find(|m| m["role"] == "user")
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or("")
                    .lines()
                    .last()
                    .unwrap_or("")
                    .to_string();
                let frame =
                    json!({"choices": [{"delta": {"content": format!("got: {last}")}, "finish_reason": "stop"}]});
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    format!("data: {frame}\n\ndata: [DONE]\n\n"),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}/v1")
    }

    async fn state_with(delay_ms: u64, max: usize, tag: &str) -> (Shared, String, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("ocrs-a3-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.provider.base_url = echo_llm(delay_ms).await;
        cfg.provider.model = "mock".into();
        cfg.agent.max_subagents = max;
        let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
        let parent = st.db.create_session("p", None).unwrap().id;
        (st, parent, dir)
    }

    fn states(parent: &str) -> Vec<&'static str> {
        let mut v: Vec<_> =
            with_runs(|m| m.values().filter(|r| r.parent == parent).map(|r| r.state.as_str()).collect());
        v.sort();
        v
    }

    async fn bg(st: &Shared, parent: &str, task: &str) -> String {
        let args = json!({"subagent": "explore", "task": task, "background": true});
        let out = spawn_subagent(st, parent, &args, &AtomicBool::new(false)).await.unwrap();
        assert!(out.contains("started in the background"), "{out}");
        out.split("session ").nth(1).unwrap().split(' ').next().unwrap().to_string()
    }

    fn finished_run(parent: &str, delivered: bool) -> Run {
        Run {
            parent: parent.into(),
            role: agents::builtin_subagents().remove(0),
            task: "t".into(),
            state: RunState::Done,
            started: Instant::now(),
            ended: Some(Instant::now()),
            report: Some("r".into()),
            text: None,
            abort: Arc::new(AtomicBool::new(false)),
            inbox: Vec::new(),
            background: true,
            delivered,
        }
    }

    /// Finished, read runs are forgotten beyond the cap; running ones and
    /// unread reports never are.
    #[test]
    fn finished_runs_are_pruned_but_unread_and_running_ones_stay() {
        let mut m = HashMap::new();
        for i in 0..MAX_FINISHED_RUNS + 10 {
            m.insert(format!("read{i:03}"), finished_run("p", true));
        }
        m.insert("unread".into(), finished_run("p", false));
        let mut busy = finished_run("p", true);
        busy.state = RunState::Working;
        m.insert("busy".into(), busy);
        prune_finished(&mut m);
        assert_eq!(m.len(), MAX_FINISHED_RUNS + 2);
        assert!(m.contains_key("unread") && m.contains_key("busy"));
        assert!(m.contains_key(&format!("read{:03}", MAX_FINISHED_RUNS + 9)), "the newest stay");
    }

    /// A changed `max_subagents` applies to the parent's next spawn, and an
    /// idle parent's entry is dropped.
    #[test]
    fn slots_follow_the_configured_limit() {
        let parent = format!("slots-{}", std::process::id());
        let a = slots(&parent, 2);
        assert_eq!(a.available_permits(), 2);
        let b = slots(&parent, 3);
        assert!(Arc::ptr_eq(&a, &b), "same chat, same places");
        assert_eq!(b.available_permits(), 3, "a higher limit adds places");
        let c = slots(&parent, 1);
        assert_eq!(c.available_permits(), 1, "a lower limit takes free places away");
        drop((a, b, c));
        let d = slots(&parent, 4);
        assert_eq!(d.available_permits(), 4, "an idle chat starts fresh");
    }

    #[tokio::test]
    async fn extra_spawns_wait_in_line_instead_of_failing() {
        let (st, parent, dir) = state_with(400, 1, "queue").await;
        let a = bg(&st, &parent, "first").await;
        let b = bg(&st, &parent, "second").await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(states(&parent), ["queued", "working"], "one place: the second waits");
        let no = AtomicBool::new(false);
        let (out, ok) = agent_tool(&st, &parent, &json!({"action": "wait"}), &no).await;
        assert!(ok, "{out}");
        assert!(out.contains(&format!("session {a} · done")) && out.contains("got: first"), "{out}");
        assert!(out.contains(&format!("session {b} · done")) && out.contains("got: second"), "{out}");
        assert!(out.contains("1 tool call") || out.contains("0 tool calls"), "structured header: {out}");
        let (out, _) = agent_tool(&st, &parent, &json!({"action": "wait"}), &no).await;
        assert!(out.contains("every report has been read"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn background_agents_take_messages_and_report_to_the_parent() {
        let (st, parent, dir) = state_with(50, 4, "send").await;
        let id = bg(&st, &parent, "look around").await;
        let no = AtomicBool::new(false);
        wait_for(std::slice::from_ref(&id), Some(Duration::from_secs(10)), &no).await;
        // Not collected with agent_wait: it arrives as mail before the
        // parent's next step, once.
        let mail = take_mail(&parent).expect("finished background report");
        assert!(mail.contains("got: look around"), "{mail}");
        assert!(take_mail(&parent).is_none(), "delivered once");

        // A finished agent starts again with the new message.
        let (out, ok) =
            agent_tool(&st, &parent, &json!({"action": "send", "id": id, "message": "now check tests"}), &no).await;
        assert!(ok && out.contains("started again"), "{out}");
        let (out, _) = agent_tool(&st, &parent, &json!({"action": "wait", "ids": [id]}), &no).await;
        assert!(out.contains("got: now check tests"), "{out}");
        let (list, _) = agent_tool(&st, &parent, &json!({"action": "list"}), &no).await;
        assert!(list.contains(&id) && list.contains("explore · done"), "{list}");
        let (out, _) = agent_tool(&st, &parent, &json!({"action": "stop", "id": id}), &no).await;
        assert!(out.contains("is not running"), "{out}");
        // Another chat cannot reach this chat's agents.
        let (out, ok) = agent_tool(&st, "ses_other", &json!({"action": "stop", "id": id}), &no).await;
        assert!(!ok && out.contains("no agent"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_finished_review_agent_counts_as_this_runs_review() {
        let (st, parent, dir) = state_with(10, 4, "reviewed").await;
        let started = Instant::now();
        assert!(!reviewed_since(&parent, started));
        let args = json!({"subagent": "review", "task": "check the change"});
        spawn_subagent(&st, &parent, &args, &AtomicBool::new(false)).await.unwrap();
        assert!(reviewed_since(&parent, started), "the automatic review is skipped");
        assert!(!reviewed_since(&parent, Instant::now()), "a later run is reviewed again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stopping_the_parent_stops_its_agents() {
        let (st, parent, dir) = state_with(3000, 4, "stop").await;
        let id = bg(&st, &parent, "slow work").await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        st.abort_run(&parent).await;
        let no = AtomicBool::new(false);
        let (out, _) = agent_tool(&st, &parent, &json!({"action": "wait", "timeout_secs": 10}), &no).await;
        assert!(out.contains(&format!("session {id} · stopped")), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B-report-cap: a pipeline gets the agent's whole final reply, while the
    /// report (what a model reads) stays clipped. Seen in company mode: a
    /// director's 6-order JSON passed 4000 characters, was cut, parsed to no
    /// orders, and the run fell back to one order.
    #[tokio::test]
    async fn a_pipeline_gets_the_whole_final_reply() {
        let (st, parent, dir) = state_with(10, 4, "text").await;
        let role = agents::find_subagent("worker").expect("built in");
        let long = format!("[{}]", vec!["\"order\""; 900].join(","));
        assert!(long.chars().count() > MAX_REPORT_CHARS);
        let no = AtomicBool::new(false);
        let ended = run_role(&st, &parent, role.clone(), &format!("plan it\n{long}"), &no).await.unwrap();
        assert!(ended.done);
        assert_eq!(ended.text, format!("got: {long}"), "uncut");
        assert!(ended.report.ends_with('…') && !ended.report.contains(&long), "the report stays clipped");
        // A runaway reply is still bounded.
        let huge = "y".repeat(MAX_TEXT_CHARS + 500);
        let ended = run_role(&st, &parent, role, &format!("say it\n{huge}"), &no).await.unwrap();
        assert_eq!(ended.text.chars().count(), MAX_TEXT_CHARS + 1, "capped, with the … mark");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn working_seen(rx: &mut tokio::sync::broadcast::Receiver<crate::server::ServerEvent>, id: &str) -> bool {
        let mut seen = false;
        while let Ok(ev) = rx.try_recv() {
            if let crate::server::ServerEvent::AgentStatus { agent_id, state, .. } = ev {
                seen |= agent_id == id && state == "working";
            }
        }
        seen
    }

    /// B-stop-race: an agent whose run panics still ends (failed, with a
    /// status), so nobody waits for it forever.
    #[tokio::test]
    async fn a_crashed_agent_run_still_ends() {
        let (st, parent, dir) = state_with(10, 4, "crash").await;
        let mut run = finished_run(&parent, false);
        run.state = RunState::Working;
        run.ended = None;
        let id = format!("crash-{}", std::process::id());
        with_runs(|m| m.insert(id.clone(), run));
        let mut rx = st.events.subscribe();
        spawn_guarded(st.clone(), id.clone(), async { panic!("a bug in the agent's run") });
        wait_for(std::slice::from_ref(&id), Some(Duration::from_secs(30)), &AtomicBool::new(false)).await;
        assert_eq!(with_runs(|m| m.get(&id).map(|r| r.state)), Some(RunState::Failed), "not left working");
        let mut states = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let crate::server::ServerEvent::AgentStatus { agent_id, state, .. } = ev {
                if agent_id == id {
                    states.push(state);
                }
            }
        }
        assert_eq!(states, ["failed"], "the panel is told");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B-stop-race: Stop came before the spawn or `agent send` call was
    /// carried out. The agent must not start working; it ends stopped.
    #[tokio::test]
    async fn nothing_starts_after_stop() {
        let (st, parent, dir) = state_with(10, 4, "after-stop").await;
        let mut rx = st.events.subscribe();
        let stopped = AtomicBool::new(true);
        let args = json!({"subagent": "explore", "task": "look", "background": true});
        let out = spawn_subagent(&st, &parent, &args, &stopped).await.unwrap();
        let id = out.split("session ").nth(1).unwrap().split(' ').next().unwrap().to_string();
        wait_for(std::slice::from_ref(&id), Some(Duration::from_secs(30)), &AtomicBool::new(false)).await;
        assert_eq!(with_runs(|m| m.get(&id).map(|r| r.state)), Some(RunState::Stopped));
        assert!(!working_seen(&mut rx, &id), "never worked");

        // A finished agent messaged after Stop.
        let done = bg(&st, &parent, "first").await;
        wait_for(std::slice::from_ref(&done), Some(Duration::from_secs(30)), &AtomicBool::new(false)).await;
        let _ = working_seen(&mut rx, &done);
        let input = json!({"action": "send", "id": done, "message": "more"});
        agent_tool(&st, &parent, &input, &stopped).await;
        wait_for(std::slice::from_ref(&done), Some(Duration::from_secs(30)), &AtomicBool::new(false)).await;
        assert_eq!(with_runs(|m| m.get(&done).map(|r| r.state)), Some(RunState::Stopped));
        assert!(!working_seen(&mut rx, &done), "not started again");

        // A pipeline that was stopped starts nobody.
        let role = agents::find_subagent("worker").unwrap();
        let kids = || st.db.list_sessions().unwrap().iter().filter(|x| x.parent_id.as_deref() == Some(&parent)).count();
        let before = kids();
        assert!(run_role(&st, &parent, role, "work", &stopped).await.is_err());
        assert!(ask_again(&st, &parent, &done, "again", &stopped).await.is_err());
        assert_eq!(kids(), before, "no new agent");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B-stop-race: Stop between a start's first await and its registering
    /// is seen through the parent's stop count.
    #[test]
    fn a_stop_while_starting_is_seen() {
        let parent = format!("stops-{}", std::process::id());
        let seen = stops_of(&parent);
        let flag = AtomicBool::new(false);
        stop_if_stopped_meanwhile(&parent, seen, &AtomicBool::new(false), Some(&flag));
        assert!(!flag.load(Ordering::SeqCst), "no stop, no abort");
        stop_children(&parent);
        stop_if_stopped_meanwhile(&parent, seen, &AtomicBool::new(false), Some(&flag));
        assert!(flag.load(Ordering::SeqCst), "Stop came while it started");
    }

    #[tokio::test]
    async fn a_failed_agent_tells_the_parent_how_to_go_on() {
        let dir = std::env::temp_dir().join(format!("ocrs-a3-failed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.provider.base_url = "http://127.0.0.1:9".into(); // nothing listens
        cfg.provider.max_retries = 0;
        let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
        let parent = st.db.create_session("p", None).unwrap();
        let args = json!({"subagent": "explore", "task": "look around"});
        let err = spawn_subagent(&st, &parent.id, &args, &AtomicBool::new(false)).await.unwrap_err();
        let err = err.to_string();
        assert!(err.contains("· failed ·") && err.contains("\"action\": \"send\""), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn aborted_subagent_is_not_reported_done() {
        let dir = std::env::temp_dir().join(format!("ocrs-b27-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.provider.base_url = "http://127.0.0.1:9".into();
        let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
        let parent = st.db.create_session("p", None).unwrap();
        let mut rx = st.events.subscribe();
        let abort = AtomicBool::new(true);
        let args = json!({"subagent": "explore", "task": "look around"});
        let err = spawn_subagent(&st, &parent.id, &args, &abort).await.unwrap_err();
        assert!(err.to_string().contains("aborted"), "{err}");
        let mut states = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let crate::server::ServerEvent::AgentStatus { state, .. } = ev {
                states.push(state);
            }
        }
        assert!(!states.iter().any(|s| s == "done"), "{states:?}");
        assert_eq!(states.last().map(String::as_str), Some("failed"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
