//! Deep mode (`/deep [n] <task>`): the same task tried n times, each attempt
//! in its own git worktree made from the current files. Every attempt is run
//! through the project's checks (the verify command and the page check) and
//! the best one is applied to the project, so the checks pick the winner
//! instead of the model. `/parallel <task>` is `/deep 2 <task>`.
//!
//! Attempts run at the same time; the checks run one attempt after another
//! (a page check starts a browser, which an 8 GB laptop feels).

use super::*;
use crate::worktree::Worktree;

/// Most attempts one `/deep` may start.
pub const MAX_ATTEMPTS: usize = 5;

/// One extra line per attempt so they do not all write the same answer.
const STYLES: [&str; MAX_ATTEMPTS] = [
    "",
    "Aim for the simplest change that fully does it.",
    "Be thorough: handle edge cases and errors.",
    "Read the related code first and follow its patterns closely.",
    "Prefer reusing what the project already has over writing new code.",
];

/// The task as one attempt sees it.
fn attempt_prompt(task: &str, i: usize, can_run_commands: bool) -> String {
    let mut p = format!(
        "{task}\n\n(Deep mode: this is one of several attempts at this task, each in its own \
         copy of the project; the app checks every attempt and keeps the best. Nobody can \
         answer questions during this run: make reasonable assumptions and finish."
    );
    if let Some(style) = STYLES.get(i).filter(|s| !s.is_empty()) {
        p.push(' ');
        p.push_str(style);
    }
    if !can_run_commands {
        p.push_str(" Shell commands are not available here; the app runs the project's checks on your result.");
    }
    p.push(')');
    p
}

/// One attempt after the checks.
struct Scored {
    n: usize,
    /// The run ended with an error (rate limit, network…).
    failed: Option<String>,
    files: Vec<PathBuf>,
    lines: usize,
    problems: usize,
    /// What the checks said, one line.
    checks: String,
    answer: String,
    tokens: u64,
    /// How long the attempt worked, in seconds.
    secs: u64,
}

impl Scored {
    /// Lower is better: a finished attempt with changes first, then fewer
    /// problems, then the smaller change.
    fn rank(&self) -> (bool, usize, usize) {
        (self.failed.is_some() || self.files.is_empty(), self.problems, self.lines)
    }
}

/// Show an attempt's tool calls on its card in the agents panel.
fn forward_activity(st: &Shared, worker: &Shared, info: &AgentInfo) -> tokio::task::JoinHandle<()> {
    let mut rx = worker.events.subscribe();
    let (st, info) = (st.clone(), info.clone());
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ServerEvent::ToolStarted { tool, detail, .. }) => {
                    let line: String = format!("{tool} {detail}").chars().take(120).collect();
                    agent_status(&st, &info, "working", line);
                }
                Ok(ServerEvent::Note { text, .. }) => {
                    agent_status(&st, &info, "working", text.chars().take(120).collect());
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

/// The attempts' worktrees. Their git work (changes, patch, apply, and the
/// removal on drop) runs on blocking threads, not on the async ones.
struct Trees(Option<Arc<Vec<Worktree>>>);

impl Trees {
    fn get(&self) -> Arc<Vec<Worktree>> {
        self.0.clone().unwrap_or_default()
    }

    /// `f` on the worktrees, off the async threads.
    async fn with<T: Send + 'static>(&self, f: impl FnOnce(&[Worktree]) -> T + Send + 'static) -> Result<T> {
        let wts = self.get();
        tokio::task::spawn_blocking(move || f(&wts)).await.map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// Remove the worktrees now and wait for it.
    async fn remove(mut self) {
        if let Some(w) = self.0.take() {
            let _ = tokio::task::spawn_blocking(move || drop(w)).await;
        }
    }
}

impl Drop for Trees {
    fn drop(&mut self) {
        let Some(w) = self.0.take() else { return };
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn_blocking(move || drop(w));
            }
            Err(_) => drop(w),
        }
    }
}

/// Run Deep mode in chat `session_id`. Returns the text for the chat.
pub(super) async fn run_deep(
    st: &Shared,
    session_id: &str,
    task: &str,
    attempts: usize,
    abort: &Arc<AtomicBool>,
) -> Result<String> {
    st.require_build(session_id, "/deep")?;
    let n = attempts.clamp(1, MAX_ATTEMPTS);
    let note = |text: String| {
        let _ = st.events.send(ServerEvent::Note { session_id: session_id.to_string(), text });
    };
    let ws = st.workspace_for_async(session_id).await;
    save_message(st, session_id, "user", vec![Part::Text { text: format!("[deep mode, {n} attempts] {task}") }])
        .await?;
    let started_at = std::time::SystemTime::now() - std::time::Duration::from_secs(1);

    let trees = Trees(Some(Arc::new(create_worktrees(&ws, &st.state_dir, n).await?)));
    let wts = trees.get();

    // The chat's mode: a mission's step runs as turbo.
    let mode = st.perm_mode_for_async(session_id).await;
    let can_run_commands = mode == PermissionMode::Turbo;
    let cfg = attempt_config(st, can_run_commands).await;
    let infos = attempt_infos(session_id, task, n);
    note(format!("deep mode: {n} attempts at the same time, each in its own copy of the project"));
    let runs = futures::future::join_all(wts.iter().zip(&infos).enumerate().map(|(i, (wt, info))| {
        let prompt = attempt_prompt(task, i, can_run_commands);
        run_attempt(st, session_id, cfg.clone(), mode, wt.workspace(), info, prompt, abort)
    }))
    .await;
    if abort.load(Ordering::SeqCst) {
        for info in &infos {
            agent_status(st, info, "failed", "stopped".into());
        }
        anyhow::bail!("aborted");
    }

    // Check the attempts one after the other.
    let changes = trees.with(|wts| wts.iter().map(|wt| wt.changes().unwrap_or_default()).collect::<Vec<_>>()).await?;
    let mut checks = AttemptChecks {
        timeout: std::time::Duration::from_secs(st.cfg.agent.verify_timeout_secs.max(1)),
        expect: crate::pagecheck::expected_texts(task),
        verify_ok: HashMap::new(),
    };
    let mut scored = Vec::new();
    for (i, ((wt, (res, tokens, secs)), (files, lines))) in wts.iter().zip(runs).zip(changes).enumerate() {
        let info = &infos[i];
        let (failed, answer) = match res {
            Ok(LoopEnd::Aborted) => (Some("stopped".to_string()), String::new()),
            Ok(LoopEnd::Done(a)) => (None, a),
            Err(e) => (Some(e), String::new()),
        };
        let mut s = Scored { n: i + 1, failed, files, lines, problems: 0, checks: String::new(), answer, tokens, secs };
        checks.check(st, session_id, info, &wt.workspace(), &mut s, &note, abort).await;
        let state = if s.failed.is_some() { "failed" } else { "done" };
        agent_status(st, info, state, s.checks.clone());
        scored.push(s);
    }

    // Keep the best attempt.
    let best = scored.iter().min_by_key(|s| s.rank()).filter(|s| !s.rank().0).map(|s| s.n);
    let mut out = attempts_table(n, task, &scored, best);
    let Some(best) = best else {
        out.push_str(no_winner_note(&scored));
        // A question (or any task that needs no edits) changes no files: the
        // answer is the result, so show it instead of dropping it.
        if let Some((n, answer)) = answer_without_changes(&scored) {
            let said: String = answer.chars().take(6000).collect();
            out.push_str(&format!("\n\nAttempt {n} answered:\n\n{said}"));
        }
        return Ok(out);
    };
    let winner = &scored[best - 1];
    let patch_dir = st.state_dir.join("deep-patches");
    let patch = trees.with(move |wts| wts[best - 1].write_patch(&patch_dir)).await??;
    let Some(patch) = patch else {
        out.push_str("\nThe kept attempt has no changes after all; nothing was applied.");
        return Ok(out);
    };
    // A snapshot first, so `/undo` takes the applied attempt back.
    let (w, sd) = (ws.clone(), st.state_dir.clone());
    let _ = tokio::task::spawn_blocking(move || crate::gitsnap::record_before_run(&w, &sd, "pre-deep")).await;
    let to_apply = patch.clone();
    match trees.with(move |wts| wts[best - 1].apply_to_repo(&to_apply)).await? {
        Ok(()) => out.push_str(&format!("\nApplied attempt {best} to the project (`/undo` takes it back).\n")),
        Err(e) => {
            out.push_str(&format!(
                "\nCould not apply attempt {best} ({e:#}); the files changed while it ran. \
                 Its changes are saved in {}.",
                patch.display()
            ));
            return Ok(out);
        }
    }
    if !winner.answer.trim().is_empty() {
        let said: String = winner.answer.trim().chars().take(1500).collect();
        out.push_str(&format!("\nAttempt {best} said:\n\n{said}"));
    }
    // The worktrees go now (other exit paths: when `trees` is dropped). The
    // kept attempt still had problems: the normal fix rounds take over.
    drop(wts);
    trees.remove().await;
    if winner.problems > 0 {
        save_message(st, session_id, "assistant", vec![Part::Text { text: out.clone() }]).await?;
        let _ = st.events.send(ServerEvent::AssistantDelta { session_id: session_id.to_string(), text: out.clone() });
        check_after_run(st, session_id, task, started_at, true, abort, None).await;
        return Ok(String::new());
    }
    Ok(out)
}

/// The worktrees, one after the other (git locks the repository).
/// T-023: the whole loop runs on one blocking thread, so when worktree `i`
/// fails, the ones made before it are removed (git, in `Worktree::drop`)
/// there too, never on a tokio worker.
async fn create_worktrees(ws: &std::path::Path, state_dir: &std::path::Path, n: usize) -> Result<Vec<Worktree>> {
    let (w, sd) = (ws.to_path_buf(), state_dir.to_path_buf());
    tokio::task::spawn_blocking(move || {
        (1..=n)
            .map(|i| {
                Worktree::create(&w, &sd, &format!("deep{i}"))
                    .map_err(|e| anyhow::anyhow!("Deep mode needs a git repository with at least one commit: {e:#}"))
            })
            .collect::<Result<Vec<_>>>()
    })
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?
}

/// Attempt settings: no reviews inside an attempt, the model the chat
/// uses now, and no approval waits (nobody can answer them). Writes stay
/// inside the attempt's own copy, so they need no approval; commands do,
/// so outside turbo they are off and the app runs the checks instead.
async fn attempt_config(st: &Shared, can_run_commands: bool) -> Config {
    let mut cfg = st.cfg.clone();
    cfg.agent.auto_review = false;
    cfg.provider.model = st.current_model().await;
    cfg.permissions.approval_timeout_secs = 0;
    // MCP servers act on the real project, not on an attempt's copy (and
    // each attempt would start them again).
    cfg.mcp.servers.clear();
    // Nobody can answer approval prompts during an attempt: web reads are
    // safe, so they stay allowed (otherwise every web lookup is denied on
    // the spot); questions are denied so attempts decide for themselves.
    for (tool, action) in [("write", "allow"), ("edit", "allow"), ("webfetch", "allow"), ("ask_user", "deny")] {
        cfg.permissions.defaults.insert(tool.into(), action.into());
    }
    if !can_run_commands {
        cfg.permissions.defaults.insert("bash".into(), "deny".into());
    }
    cfg
}

/// The attempts' cards in the agents panel.
fn attempt_infos(session_id: &str, task: &str, n: usize) -> Vec<AgentInfo> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    (1..=n)
        .map(|i| AgentInfo {
            id: format!("deep-{stamp}-{i}"),
            parent: session_id.to_string(),
            name: format!("attempt {i}"),
            task: task.to_string(),
        })
        .collect()
}

/// Run one attempt in its own worktree. Returns how it ended and the
/// tokens it used.
#[allow(clippy::too_many_arguments)]
async fn run_attempt(
    st: &Shared,
    session_id: &str,
    cfg: Config,
    mode: PermissionMode,
    workspace: PathBuf,
    info: &AgentInfo,
    prompt: String,
    abort: &Arc<AtomicBool>,
) -> (std::result::Result<LoopEnd, String>, u64, u64) {
    let started = std::time::Instant::now();
    agent_status(st, info, "working", "starting…".into());
    let worker = build_state_ephemeral(cfg, workspace).await;
    let _ = worker.set_perm_mode(mode);
    let fwd = forward_activity(st, &worker, info);
    // T-148: the worker's database calls go through the blocking pool too.
    let name = info.name.clone();
    let res = match worker.db.run(move |db| db.create_session(&name, None)).await {
        Ok(s) => agent_inner(&worker, &s.id, &prompt, abort).await.map_err(|e| format!("{e:#}")),
        Err(e) => Err(format!("{e:#}")),
    };
    fwd.abort();
    // The attempt's tokens count for this chat too (`/usage`).
    let u = worker.db.run(|db| db.usage_totals(None, None)).await.unwrap_or_default();
    if u.input + u.output > 0 {
        let usage =
            crate::provider::Usage { input: u.input, cached: u.cached, cache_write: u.cache_write, output: u.output };
        st.record_usage_as_async("deep attempt", session_id, &st.current_model().await, &usage).await;
    }
    (res, u.input + u.output, started.elapsed().as_secs())
}

/// What checking the attempts shares between them.
struct AttemptChecks {
    timeout: std::time::Duration,
    expect: Vec<String>,
    /// Asked once per command, not once per attempt: the attempts are copies
    /// of one project, and a prompt per attempt would ask the same thing n times.
    verify_ok: HashMap<String, bool>,
}

impl AttemptChecks {
    /// Run the checks on attempt `s` (when it finished with changes) and
    /// fill in its problems and check line.
    #[allow(clippy::too_many_arguments)]
    async fn check(
        &mut self,
        st: &Shared,
        session_id: &str,
        info: &AgentInfo,
        attempt_ws: &std::path::Path,
        s: &mut Scored,
        note: &impl Fn(String),
        abort: &Arc<AtomicBool>,
    ) {
        if let Some(e) = &s.failed {
            s.checks = format!("did not finish: {}", e.chars().take(120).collect::<String>());
            return;
        }
        if s.files.is_empty() {
            s.checks = "changed no files".into();
            return;
        }
        agent_status(st, info, "working", "checking the result…".into());
        let n = s.n;
        let prefixed = |t: String| note(format!("attempt {n}: {t}"));
        let pages =
            if st.cfg.agent.check_pages { crate::pagecheck::pages_for(attempt_ws, &s.files, 3) } else { Vec::new() };
        // The check runs the attempt's code: only with the same
        // permission any `bash` call needs (skipped when it is denied).
        let cmd = match verify_command_for(st, attempt_ws, &prefixed) {
            Some(c) => {
                let ok = match self.verify_ok.get(&c) {
                    Some(ok) => *ok,
                    None => {
                        let ok = verify_permitted(st, session_id, &c, &prefixed, abort).await;
                        self.verify_ok.insert(c.clone(), ok);
                        ok
                    }
                };
                ok.then_some(c)
            }
            None => None,
        };
        let mut gate = Gate { cmd, pages, expect: self.expect.clone() };
        match run_gate(st, attempt_ws, &mut gate, self.timeout, &prefixed, abort).await {
            Some(r) => {
                s.problems = r.problems;
                s.checks = if r.problems == 0 { format!("passed: {}", r.summary) } else { r.summary };
            }
            None => s.checks = "no checks to run".into(),
        }
    }
}

/// The report's head: the attempts side by side on the same columns, the
/// kept one marked, and why it was kept. Idea from bitrina.ru (2026-11-14):
/// "compares for the shopper: a summary across six characteristics", so the
/// choice is made on one screen instead of by reading every attempt.
fn attempts_table(n: usize, task: &str, scored: &[Scored], best: Option<usize>) -> String {
    let mut out = format!("**Deep mode** — {n} attempts at: {task}\n\n");
    out.push_str("| Attempt | Checks | Problems | Files | Lines | Time | Tokens |\n");
    out.push_str("|---|---|---|---|---|---|---|\n");
    for s in scored {
        let name = if Some(s.n) == best { format!("**{} ← kept**", s.n) } else { s.n.to_string() };
        let checks = s.checks.replace('|', "/").replace('\n', " ");
        let checks: String = checks.chars().take(90).collect();
        let problems =
            if s.failed.is_some() || s.files.is_empty() { "–".to_string() } else { s.problems.to_string() };
        out.push_str(&format!(
            "| {name} | {checks} | {problems} | {} | {} | {} | {} |\n",
            s.files.len(),
            s.lines,
            short_secs(s.secs),
            s.tokens
        ));
    }
    if let Some(why) = best.and_then(|b| why_kept(scored, b)) {
        out.push_str(&format!("\n{why}\n"));
    }
    out
}

/// "1m 05s", "42s".
fn short_secs(secs: u64) -> String {
    if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// One sentence on why `best` won, from the same order `rank` sorts by.
fn why_kept(scored: &[Scored], best: usize) -> Option<String> {
    let w = scored.iter().find(|s| s.n == best)?;
    let finished: Vec<&Scored> = scored.iter().filter(|s| !s.rank().0).collect();
    if finished.len() <= 1 {
        return Some(format!("Kept attempt {best}: the only one that finished with changes."));
    }
    let fewest = finished.iter().map(|s| s.problems).min().unwrap_or(0);
    let tied = finished.iter().filter(|s| s.problems == w.problems).count();
    let problems =
        if w.problems == 0 { "no problems left".to_string() } else { format!("{} problem(s) left", w.problems) };
    Some(if tied > 1 && w.problems == fewest {
        format!(
            "Kept attempt {best}: {problems}, like {} other(s), and the smallest change ({} lines).",
            tied - 1,
            w.lines
        )
    } else {
        format!("Kept attempt {best}: {problems}, the fewest of the {} that finished.", finished.len())
    })
}

/// Why nothing was applied when no attempt is worth keeping.
fn no_winner_note(scored: &[Scored]) -> &'static str {
    // Every attempt hit the provider's door, not the task: say that.
    let unreachable = scored.iter().all(|s| s.failed.as_deref().is_some_and(|e| e.contains("provider request to")));
    if unreachable {
        "\nThe provider could not be reached during the attempts (the network or the endpoint was down), \
         so nothing was tried and nothing was applied. Send it again once the header says API Connected."
    } else {
        "\nNo attempt changed any files, so there was nothing to apply."
    }
}

/// The answer to show when no attempt changed a file: the first attempt that
/// finished with something to say (attempt 1 has no extra style hint, so it
/// is the plainest answer).
fn answer_without_changes(scored: &[Scored]) -> Option<(usize, &str)> {
    scored.iter().filter(|s| s.failed.is_none()).map(|s| (s.n, s.answer.trim())).find(|(_, a)| !a.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempts_get_different_hints() {
        let a = attempt_prompt("add a button", 0, false);
        let b = attempt_prompt("add a button", 1, false);
        assert!(a.starts_with("add a button") && a != b);
        assert!(a.contains("not available"));
        assert!(!attempt_prompt("x", 2, true).contains("not available"));
    }

    #[test]
    fn rank_prefers_working_small_changes() {
        let s = |failed: bool, files: usize, problems: usize, lines: usize| Scored {
            n: 0,
            failed: failed.then(|| "x".to_string()),
            files: vec![PathBuf::from("f"); files],
            lines,
            problems,
            checks: String::new(),
            answer: String::new(),
            tokens: 0,
            secs: 0,
        };
        assert!(s(false, 1, 0, 50).rank() < s(false, 1, 1, 5).rank(), "fewer problems wins");
        assert!(s(false, 1, 0, 5).rank() < s(false, 1, 0, 50).rank(), "then the smaller change");
        assert!(s(false, 1, 3, 5).rank() < s(true, 1, 0, 5).rank(), "a failed run is last");
        assert!(s(false, 1, 3, 5).rank() < s(false, 0, 0, 0).rank(), "no change is last");
    }

    /// The attempts side by side, the kept one marked, and why.
    #[test]
    fn the_attempts_are_compared_in_one_table() {
        let s = |n: usize, problems: usize, lines: usize, secs: u64| Scored {
            n,
            failed: None,
            files: vec![PathBuf::from("f")],
            lines,
            problems,
            checks: if problems == 0 { "passed: cargo test".into() } else { format!("{problems} failing | test") },
            answer: String::new(),
            tokens: 1200,
            secs,
        };
        let scored = vec![s(1, 2, 10, 65), s(2, 0, 40, 30), s(3, 0, 12, 42)];
        let t = attempts_table(3, "fix the cart", &scored, Some(3));
        assert!(t.contains("| Attempt | Checks | Problems | Files | Lines | Time | Tokens |"), "{t}");
        assert!(
            t.contains("| 1 | 2 failing / test | 2 | 1 | 10 | 1m 05s | 1200 |"),
            "a | in the checks cannot break the row: {t}"
        );
        assert!(t.contains("| **3 ← kept** | passed: cargo test | 0 | 1 | 12 | 42s | 1200 |"), "{t}");
        assert!(
            t.contains("Kept attempt 3: no problems left, like 1 other(s), and the smallest change (12 lines)."),
            "{t}"
        );
        let one = vec![s(1, 1, 5, 3)];
        assert!(attempts_table(1, "x", &one, Some(1)).contains("the only one that finished with changes"));
    }

    /// A question changes no files: the answer is still shown, from the
    /// first attempt that finished with one.
    #[test]
    fn a_question_gets_its_answer() {
        let s = |n: usize, failed: bool, answer: &str| Scored {
            n,
            failed: failed.then(|| "rate limited".to_string()),
            files: Vec::new(),
            lines: 0,
            problems: 0,
            checks: "changed no files".into(),
            answer: answer.into(),
            tokens: 0,
            secs: 0,
        };
        let scored = vec![s(1, true, ""), s(2, false, "  "), s(3, false, "I can read and edit code.")];
        assert_eq!(answer_without_changes(&scored), Some((3, "I can read and edit code.")));
        assert_eq!(answer_without_changes(&[s(1, true, "partial")]), None, "a failed run is not an answer");
    }

    /// T-023: a folder that is not a git repository fails on the first
    /// worktree with the hint (the loop and its clean-up run off the async
    /// threads).
    #[tokio::test]
    async fn worktrees_need_a_git_repository() {
        let base = std::env::temp_dir().join(format!("ocrs-deep-nogit-{}", std::process::id()));
        let (ws, sd) = (base.join("ws"), base.join("state"));
        std::fs::create_dir_all(&ws).unwrap();
        let err = create_worktrees(&ws, &sd, 3).await.err().expect("no git, no worktrees");
        assert!(format!("{err:#}").contains("needs a git repository"), "{err:#}");
        let _ = std::fs::remove_dir_all(&base);
    }
}
