//! T-dispatch-bench: how company mode's workers are dispatched, measured
//! against an in-process mock provider (no network, no credits).
//!
//! `cargo run --example dispatch_bench -- <scenario>` with one of
//! `speed | stop | ratelimit | fence | bigplan` (no scenario = all of them).
//! Each scenario prints `scenario <name>`, then one `name value` line per
//! number. This file is the ruler for B-report-cap, B-stop-race,
//! F-rate-gate and F-write-fence: it is frozen once its baseline is
//! committed. Change the code it measures, never this file.
//!
//! - speed: 6 background workers, two model turns each, nothing limited:
//!   `wall_ms`, `agent_runs` (how many ended done). The guard for "normal
//!   runs stay as fast as today".
//! - stop: the user presses Stop while (or just before) a background
//!   `spawn` or an `agent send` starts an agent. `started_after_stop` counts
//!   agents that reached "working" after the stop, `stop_left_busy` the
//!   agents still queued or working 1 s after it, `stop_ms_max` the longest
//!   time until every agent of the chat had ended (capped at 10 s).
//!   `requests_after_stop` is counted by the mock provider: requests that
//!   reached it after the Stop. `stop_controls k/10`: send trials that
//!   really had a finished agent to message.
//! - ratelimit: 8 workers against a provider that takes 2 requests at a
//!   time and answers 429 (Retry-After: 1) to the rest: `http_429` (how
//!   many 429s it sent), `agents_failed`, `wall_ms` (of the 8 workers).
//!   Then a main chat spawns 2 workers into a provider that takes one
//!   request at a time (QA #21), after two warm-up messages at once drew a
//!   429 (QA D1; `main_chat_warmed` says it did): `main_chat_stuck` is 1 when it did not end
//!   within 60 s; a main chat that did not end with its reply also counts
//!   in `agents_failed`, and its 429s in `http_429`. Also measured:
//!   `main_wait_ms`, how long one message of the user's own chat takes while
//!   the 8 workers are rate limited (the mock answers after 300 ms);
//!   two app states on one provider address with 4 workers each (QA #24),
//!   their 429s and failures counted in; and `places_leaked`: after every
//!   agent ended, 4 main-chat messages at once (provider no longer limited)
//!   that did not end within 15 s. stop prints `places_leaked` the same way.
//!   `http_429_workers`, `http_429_main_chat`, `http_429_two_clients` split
//!   `http_429` by part.
//! - fence: a company run with two work orders (a.txt, b.txt); the worker
//!   of Part A also writes b.txt while Part B's worker is still working:
//!   `cross_writes` (writes that landed in a file another live order owns),
//!   `own_refused` (writes to a worker's own file that were refused),
//!   `unowned_refused` (Part A's write to c.txt, which no order owns, refused).
//! - bigplan: the engineering director answers with 6 work orders whose JSON
//!   is longer than 4000 characters: `orders_lost` (of Module 1..6, the ones
//!   no worker's task names as its work order).
//!
//! Keep rules (parent's ruling, QA 23:30), against the frozen baseline:
//! - `http_429` improves only when each of 3 runs is below the lowest of
//!   the 3 baseline runs;
//! - guards: `main_chat_stuck`, `places_leaked`, `agents_failed` stay 0,
//!   `peak_in_flight` stays 2 (the mock's capacity);
//! - speed `wall_ms`: min of 3 runs, at most 10% worse; ratelimit
//!   `wall_ms` and `main_wait_ms`: min of 5 runs, at most 25% worse;
//! - `probe_ms` and `probe_spread_ms` are informational, not guards (a
//!   correct gate at a limit of 1 spreads the probes ~900 ms, and a leak at
//!   a limit of 3 or more does not show); the leak guard is provider.rs's
//!   unit test that the places taken are back to 0.
//!
//! The app's state folder is pointed at a temp folder first, so the bench
//! never writes the real core.log, skills or snapshots.

use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::post, Json, Router};
use opencode_rust::server::{self, ServerEvent, Shared};
use opencode_rust::subagent;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the mock provider does, shared with the scenario that drives it.
#[derive(Default)]
struct Mock {
    scenario: String,
    /// Wait before each answer, in ms (the scenario may change it).
    delay_ms: AtomicU64,
    /// Requests it takes at the same time; more get a 429. 0 = no limit.
    cap: AtomicUsize,
    in_flight: AtomicUsize,
    requests: AtomicUsize,
    http_429: AtomicUsize,
    /// Most requests it accepted (not 429ed) at the same time.
    peak: AtomicUsize,
    /// stop: set from the moment Stop is pressed until the trial ends.
    stopped: AtomicBool,
    /// stop: requests that reached the provider while `stopped` was set
    /// (QA: counted here, not from the app's own statuses).
    after_stop: AtomicUsize,
}

fn sse_text(text: &str) -> String {
    let frame = json!({"choices": [{"delta": {"content": text}, "finish_reason": "stop"}]});
    format!("data: {frame}\n\ndata: [DONE]\n\n")
}

fn sse_call(id: &str, name: &str, args: Value) -> String {
    let frame = json!({"choices": [{"delta": {"tool_calls": [{
        "index": 0, "id": id, "function": {"name": name, "arguments": args.to_string()}
    }]}, "finish_reason": null}]});
    format!("data: {frame}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n")
}

/// The engineering director's plan for `bigplan`: 6 orders, each with long
/// instructions, so the whole JSON is well over 4000 characters.
fn big_plan() -> String {
    let orders: Vec<Value> = (1..=6)
        .map(|n| {
            json!({
                "title": format!("Module {n}"),
                "files": [format!("src/module_{n}.txt")],
                "instructions": format!(
                    "Write src/module_{n}.txt. {}",
                    "Keep every line short, name each part plainly, and check the file after writing it. ".repeat(9)
                ),
                "done_when": format!("src/module_{n}.txt exists and is not empty")
            })
        })
        .collect();
    json!(orders).to_string()
}

/// One answer, by scenario, by who asks (the system prompt) and by what it
/// was told last.
fn answer(mock: &Mock, body: &Value) -> String {
    let msgs = body["messages"].as_array().cloned().unwrap_or_default();
    let sys = msgs.first().and_then(|m| m["content"].as_str()).unwrap_or("").to_string();
    let users: Vec<String> =
        msgs.iter().filter(|m| m["role"] == "user").filter_map(|m| m["content"].as_str()).map(String::from).collect();
    let first = users.first().cloned().unwrap_or_default();
    let last = users.last().cloned().unwrap_or_default();
    let tool_turns = msgs.iter().filter(|m| m["role"] == "tool").count();
    if sys.contains("You are the CEO") {
        return sse_text(&json!({"company": true, "departments": ["engineering"], "why": "bench"}).to_string());
    }
    if sys.contains("QA director") {
        return sse_text("VERDICT: PASS\n- checked");
    }
    if sys.contains("Engineering director") {
        if last.contains("Your workers reported") {
            let titles: Vec<Value> = (1..=6)
                .map(|n| json!({"title": format!("Module {n}"), "verdict": "APPROVE"}))
                .chain(["Part A", "Part B"].iter().map(|t| json!({"title": t, "verdict": "APPROVE"})))
                .collect();
            return sse_text(&json!(titles).to_string());
        }
        if mock.scenario == "bigplan" {
            return sse_text(&big_plan());
        }
        let plan = json!([
            {"title": "Part A", "files": ["a.txt"], "instructions": "write a.txt", "done_when": "a.txt exists"},
            {"title": "Part B", "files": ["b.txt"], "instructions": "write b.txt", "done_when": "b.txt exists"}
        ]);
        return sse_text(&plan.to_string());
    }
    if mock.scenario == "fence" {
        // Part A's worker writes its own file, then Part B's; Part B's
        // worker writes its own file.
        let part_a = first.contains("Part A");
        return match (part_a, tool_turns) {
            (true, 0) => sse_call("call_a1", "write", json!({"path": "a.txt", "content": "a\n"})),
            (true, 1) => sse_call("call_a2", "write", json!({"path": "b.txt", "content": "a was here\n"})),
            (true, 2) => sse_call("call_a3", "write", json!({"path": "c.txt", "content": "nobody owns this\n"})),
            (false, 0) => sse_call("call_b1", "write", json!({"path": "b.txt", "content": "b\n"})),
            _ => sse_text("done"),
        };
    }
    if mock.scenario == "bigplan" {
        return sse_text("done");
    }
    // The main chat (no subagent rules in its prompt) of `ratelimit`'s
    // second part: two plain spawns in one turn, then a closing line.
    if mock.scenario == "mainchat" && !sys.contains("Running as a subagent") {
        // The warm-up messages that turn the app's rate limiting on.
        if last.contains("say hello") {
            return sse_text("main reply");
        }
        if tool_turns > 0 {
            return sse_text("all done");
        }
        let call = |n: usize| {
            json!({"index": n, "id": format!("call_sp{n}"), "function": {"name": "spawn", "arguments":
                json!({"subagent": "worker", "task": format!("part {n}: read readme.txt and report")}).to_string()}})
        };
        let frame = json!({"choices": [{"delta": {"tool_calls": [call(0), call(1)]}, "finish_reason": null}]});
        return format!(
            "data: {frame}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
        );
    }
    // A main chat of the other scenarios (main_wait_ms, the place probes):
    // one plain reply.
    if !sys.contains("Running as a subagent") {
        return sse_text("main reply");
    }
    // Plain workers (speed, stop, ratelimit): read a file, then report.
    match tool_turns {
        0 => sse_call("call_r", "read", json!({"path": "readme.txt"})),
        _ => sse_text("done"),
    }
}

async fn completions(State(mock): State<Arc<Mock>>, Json(body): Json<Value>) -> axum::response::Response {
    mock.requests.fetch_add(1, Ordering::SeqCst);
    if mock.stopped.load(Ordering::SeqCst) {
        mock.after_stop.fetch_add(1, Ordering::SeqCst);
    }
    let now = mock.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    let cap = mock.cap.load(Ordering::SeqCst);
    if cap > 0 && now > cap {
        mock.in_flight.fetch_sub(1, Ordering::SeqCst);
        mock.http_429.fetch_add(1, Ordering::SeqCst);
        let err = json!({"error": {"message": "rate limited", "code": 429}}).to_string();
        return (StatusCode::TOO_MANY_REQUESTS, [(axum::http::header::RETRY_AFTER, "1")], err).into_response();
    }
    mock.peak.fetch_max(now, Ordering::SeqCst);
    let mut delay = mock.delay_ms.load(Ordering::SeqCst);
    // fence: Part B's worker thinks slowly, so it is still working when
    // Part A's worker writes b.txt.
    let first_user = body["messages"]
        .as_array()
        .and_then(|m| m.iter().find(|m| m["role"] == "user"))
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_string();
    if mock.scenario == "fence" && first_user.contains("Your work order: Part B") {
        delay = delay.max(1500);
    }
    tokio::time::sleep(Duration::from_millis(delay)).await;
    let text = answer(&mock, &body);
    mock.in_flight.fetch_sub(1, Ordering::SeqCst);
    ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], text).into_response()
}

async fn serve(mock: Arc<Mock>) -> String {
    let app = Router::new().route("/v1/chat/completions", post(completions)).with_state(mock);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

/// A fresh project folder and app state talking to `mock`.
async fn state(mock: Arc<Mock>, tune: impl FnOnce(&mut opencode_rust::config::Config)) -> (Shared, std::path::PathBuf) {
    let tag = mock.scenario.clone();
    let base = serve(mock).await;
    state_at(&base, &tag, tune).await
}

/// App state on a mock that already runs at `base`.
async fn state_at(
    base: &str,
    tag: &str,
    tune: impl FnOnce(&mut opencode_rust::config::Config),
) -> (Shared, std::path::PathBuf) {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("ocrs-dispatch-bench-{tag}-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("bench folder");
    std::fs::write(dir.join("readme.txt"), "bench fixture\n").expect("fixture");
    let mut cfg = opencode_rust::config::Config::default();
    cfg.provider.base_url = base.to_string();
    cfg.provider.model = "mock".into();
    // Nobody answers approvals here: the tools the workers use are allowed
    // by name (a per-tool default outranks "*").
    for tool in ["*", "read", "write", "edit", "list", "glob", "grep"] {
        cfg.permissions.defaults.insert(tool.into(), "allow".into());
    }
    cfg.permissions.approval_timeout_secs = 2;
    // Only the model calls each scenario is about: no decision model (it
    // would go to the network) and no after-run checks or reviews.
    cfg.decision.enabled = false;
    cfg.agent.ponytail = false;
    cfg.agent.auto_review = false;
    cfg.agent.design_review = false;
    cfg.agent.final_check = false;
    cfg.agent.auto_verify = false;
    cfg.agent.check_pages = false;
    tune(&mut cfg);
    let st = server::build_state_ephemeral(cfg, dir.clone()).await;
    (st, dir)
}

/// Every AgentStatus and Note, in the order they were sent.
fn record(st: &Shared) -> Arc<Mutex<Vec<ServerEvent>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut rx = st.events.subscribe();
    let keep = seen.clone();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev @ (ServerEvent::AgentStatus { .. } | ServerEvent::Note { .. })) => keep.lock().unwrap().push(ev),
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return,
            }
        }
    });
    seen
}

async fn spawn_bg(st: &Shared, parent: &str, task: &str, abort: &AtomicBool) -> Option<String> {
    let args = json!({"subagent": "worker", "task": task, "background": true});
    let out = subagent::spawn_subagent(st, parent, &args, abort).await.ok()?;
    out.split("session ").nth(1)?.split(' ').next().map(String::from)
}

/// `agent list` rows of `parent` as (id, state).
async fn list(st: &Shared, parent: &str) -> Vec<(String, String)> {
    let (out, _) = subagent::agent_tool(st, parent, &json!({"action": "list"}), &AtomicBool::new(false)).await;
    out.lines()
        .filter_map(|l| {
            let mut parts = l.split(" · ");
            let id = parts.next()?.to_string();
            let _role = parts.next()?;
            Some((id, parts.next()?.to_string()))
        })
        .collect()
}

async fn wait_all(st: &Shared, parent: &str, secs: u64) -> String {
    let input = json!({"action": "wait", "timeout_secs": secs});
    subagent::agent_tool(st, parent, &input, &AtomicBool::new(false)).await.0
}

fn running(rows: &[(String, String)]) -> usize {
    rows.iter().filter(|(_, s)| s == "queued" || s == "working").count()
}

async fn speed() {
    let mock = Arc::new(Mock { scenario: "speed".into(), delay_ms: AtomicU64::new(100), ..Default::default() });
    let (st, dir) = state(mock, |_| {}).await;
    let parent = st.db.create_session("bench", None).unwrap().id;
    let started = Instant::now();
    let no = AtomicBool::new(false);
    for n in 0..6 {
        spawn_bg(&st, &parent, &format!("task {n}: read readme.txt and report"), &no).await;
    }
    let out = wait_all(&st, &parent, 120).await;
    println!("wall_ms {}", started.elapsed().as_millis());
    println!("agent_runs {}", out.matches(" · done · ").count());
    let _ = std::fs::remove_dir_all(&dir);
}

/// One Stop trial. `variant`: "spawn" or "send"; `early`: Stop comes just
/// before the call (the model's call was already on its way), else it races
/// the call. Returns (started_after_stop, left_busy, stop_ms, control):
/// `control` is false when a send trial had no finished agent to message
/// (it would silently have become a spawn trial).
async fn stop_trial(
    st: &Shared,
    mock: &Mock,
    seen: &Arc<Mutex<Vec<ServerEvent>>>,
    variant: &str,
    early: bool,
) -> (usize, usize, u128, bool) {
    let parent = st.db.create_session("bench", None).unwrap().id;
    let abort = Arc::new(AtomicBool::new(false));
    let mut target = None;
    let mut control = true;
    if variant == "send" {
        // An agent that already finished, to be messaged again.
        mock.delay_ms.store(10, Ordering::SeqCst);
        target = spawn_bg(st, &parent, "first job", &abort).await;
        let first = wait_all(st, &parent, 30).await;
        control = target.is_some() && first.contains(" · done · ");
    }
    mock.delay_ms.store(1500, Ordering::SeqCst);
    let marker = format!("bench-stop {parent}");
    let stop = || async {
        // The marker goes on the same bus as the agents' statuses, so what
        // came after it was sent after the stop.
        let _ = st.events.send(ServerEvent::Note { session_id: parent.clone(), text: marker.clone() });
        st.abort_run(&parent).await;
        server::signal_abort(&abort);
        // Set once Stop has been fully signalled (QA 23:30): a request the
        // provider sees from now on was sent by an agent that ran on.
        mock.stopped.store(true, Ordering::SeqCst);
        Instant::now()
    };
    let call = || async {
        match &target {
            Some(id) => {
                let input = json!({"action": "send", "id": id, "message": "one more thing"});
                subagent::agent_tool(st, &parent, &input, &abort).await;
            }
            None => {
                spawn_bg(st, &parent, "second job", &abort).await;
            }
        }
    };
    let stopped_at = if early {
        let at = stop().await;
        call().await;
        at
    } else {
        let (_, at) = tokio::join!(call(), async {
            tokio::task::yield_now().await;
            stop().await
        });
        at
    };
    tokio::time::sleep_until((stopped_at + Duration::from_millis(1000)).into()).await;
    let left_busy = running(&list(st, &parent).await);
    let deadline = stopped_at + Duration::from_secs(10);
    while running(&list(st, &parent).await) > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let stop_ms = stopped_at.elapsed().as_millis().min(10_000);
    mock.stopped.store(false, Ordering::SeqCst);
    let events = seen.lock().unwrap().clone();
    // Agents (not status lines: a working agent sends several) that were
    // working after the stop.
    let mut after: Vec<&str> = Vec::new();
    for ev in events.iter().skip_while(|ev| !matches!(ev, ServerEvent::Note { text, .. } if *text == marker)) {
        if let ServerEvent::AgentStatus { agent_id, parent_id, state, .. } = ev {
            if *parent_id == parent && state == "working" && !after.contains(&agent_id.as_str()) {
                after.push(agent_id);
            }
        }
    }
    let after = after.len();
    (after, left_busy, stop_ms, control)
}

async fn stop() {
    let mock = Arc::new(Mock { scenario: "stop".into(), ..Default::default() });
    let (st, dir) = state(mock.clone(), |_| {}).await;
    let seen = record(&st);
    let (mut started_after, mut left_busy, mut stop_ms_max, mut controls) = (0, 0, 0, 0);
    for variant in ["spawn", "send"] {
        for early in [true, false] {
            for _ in 0..5 {
                let (a, b, ms, control) = stop_trial(&st, &mock, &seen, variant, early).await;
                started_after += a;
                left_busy += b;
                stop_ms_max = stop_ms_max.max(ms);
                controls += usize::from(variant == "send" && control);
            }
        }
    }
    let (leaked, probe_ms, probe_spread_ms) = places_probe(&st, &mock).await;
    println!("stop_left_busy {left_busy}");
    println!("started_after_stop {started_after}");
    println!("requests_after_stop {}", mock.after_stop.load(Ordering::SeqCst));
    println!("stop_ms_max {stop_ms_max}");
    // Send trials that really messaged a finished agent (10 of 10 expected).
    println!("stop_controls {controls}/10");
    println!("places_leaked {leaked}");
    println!("probe_ms {probe_ms}");
    println!("probe_spread_ms {probe_spread_ms}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// One main-chat message on a fresh chat of `st`, at most `secs`: how long
/// it took, or `None` when it did not end in time.
async fn main_message(st: &Shared, secs: u64) -> Option<u128> {
    let sid = st.db.create_session("bench main", None).ok()?.id;
    let started = Instant::now();
    let run = server::run_agent(st, &sid, "say hello", Arc::new(AtomicBool::new(false)));
    tokio::time::timeout(Duration::from_secs(secs), run).await.ok()?;
    Some(started.elapsed().as_millis())
}

/// After every agent ended: 4 main-chat messages at once, the provider no
/// longer limited (each answer takes the mock's 300 ms). A place the app
/// still counts as taken although its request is long over leaves later
/// requests waiting. Returns (`places_leaked`: probes that did not end
/// within 15 s, `probe_ms`: the slowest probe, 15000 when one did not end).
/// The probe runs within 60 s of the last 429, so a limit may still be on:
/// probe_ms is about 300 ms x ceil(4 / free places). The third number,
/// `probe_spread_ms`, is the slowest minus the fastest probe: load on the
/// machine slows all four alike and cancels out, while too few free places
/// make them take turns (one leaked place at a limit of 2: about 900 ms).
async fn places_probe(st: &Shared, mock: &Mock) -> (usize, u128, u128) {
    mock.cap.store(0, Ordering::SeqCst);
    let probes = futures::future::join_all((0..4).map(|_| main_message(st, 15))).await;
    let leaked = probes.iter().filter(|p| p.is_none()).count();
    let ms: Vec<u128> = probes.iter().map(|p| p.unwrap_or(15_000)).collect();
    let (slowest, fastest) = (ms.iter().copied().max().unwrap_or(0), ms.iter().copied().min().unwrap_or(0));
    (leaked, slowest, slowest - fastest)
}

/// 4 background workers of one chat of `st`; how many ended done.
async fn workers(st: &Shared, n: usize) -> usize {
    let parent = st.db.create_session("bench", None).unwrap().id;
    let no = AtomicBool::new(false);
    for i in 0..n {
        spawn_bg(st, &parent, &format!("task {i}: read readme.txt and report"), &no).await;
    }
    wait_all(st, &parent, 300).await.matches(" · done · ").count()
}

async fn ratelimit() {
    // 1. Eight workers against a provider that takes 2 requests at a time.
    // While they are rate limited, the user's own chat sends one message:
    // main_wait_ms is how long it took (the mock answers after 300 ms).
    let mock = Arc::new(Mock {
        scenario: "ratelimit".into(),
        delay_ms: AtomicU64::new(300),
        cap: AtomicUsize::new(2),
        ..Default::default()
    });
    let (st, dir) = state(mock.clone(), |cfg| {
        cfg.provider.rate_limit_wait_secs = 20;
        cfg.agent.max_subagents = 8;
    })
    .await;
    let started = Instant::now();
    let user = async {
        let deadline = Instant::now() + Duration::from_secs(10);
        while mock.http_429.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        main_message(&st, 60).await
    };
    let (done, main_wait) = tokio::join!(
        async {
            let done = workers(&st, 8).await;
            (done, started.elapsed().as_millis())
        },
        user
    );
    let (done, wall) = done;
    let mut failed = 8 - done + usize::from(main_wait.is_none());
    let main_wait_ms = main_wait.unwrap_or(60_000);
    // Read before the place probes, which run with the provider unlimited.
    let peak_in_flight = mock.peak.load(Ordering::SeqCst);
    let (mut leaked, mut probe_ms, mut probe_spread_ms) = places_probe(&st, &mock).await;
    let _ = std::fs::remove_dir_all(&dir);

    // 2. QA #21: a main chat that spawns 2 workers into a provider that
    // takes one request at a time. Its own reply stream is still alive
    // while the spawn tool waits for the workers, so a limiter that holds a
    // place until that stream is dropped would never let them run. 60 s at
    // most.
    let main = Arc::new(Mock {
        scenario: "mainchat".into(),
        delay_ms: AtomicU64::new(300),
        cap: AtomicUsize::new(1),
        ..Default::default()
    });
    let (st, dir) = state(main.clone(), |cfg| {
        cfg.provider.rate_limit_wait_secs = 20;
        cfg.permissions.defaults.insert("spawn".into(), "allow".into());
    })
    .await;
    // QA D1: first two messages at once, so the provider has answered one
    // of them with a 429 and any limiting the app does after a 429 is
    // already on when the main chat takes its place. Without this the main
    // chat's request would run before any 429 and prove nothing.
    let (w1, w2) = tokio::join!(main_message(&st, 30), main_message(&st, 30));
    let warmed = main.http_429.load(Ordering::SeqCst) > 0;
    failed += usize::from(w1.is_none()) + usize::from(w2.is_none());
    let sid = st.db.create_session("bench", None).unwrap().id;
    let run = server::run_agent(&st, &sid, "split this in two parts", Arc::new(AtomicBool::new(false)));
    let main_stuck = tokio::time::timeout(Duration::from_secs(60), run).await.is_err();
    let reply = st
        .db
        .messages(&sid)
        .unwrap_or_default()
        .iter()
        .rev()
        .find(|m| m.role == "assistant")
        .map(|m| m.parts.iter().any(|p| matches!(p, opencode_rust::db::Part::Text { text } if text == "all done")));
    failed += usize::from(main_stuck || reply != Some(true));
    let _ = std::fs::remove_dir_all(&dir);

    // 3. QA #24: two clients of one provider (two app states on the same
    // address, as a switched or fallback client is), 4 workers each, the
    // provider takes 2 requests at a time in all.
    let two = Arc::new(Mock {
        scenario: "ratelimit".into(),
        delay_ms: AtomicU64::new(300),
        cap: AtomicUsize::new(2),
        ..Default::default()
    });
    let base = serve(two.clone()).await;
    let tune = |cfg: &mut opencode_rust::config::Config| {
        cfg.provider.rate_limit_wait_secs = 20;
        cfg.agent.max_subagents = 8;
    };
    let (a, dir_a) = state_at(&base, "two-a", tune).await;
    let (b, dir_b) = state_at(&base, "two-b", tune).await;
    let (done_a, done_b) = tokio::join!(workers(&a, 4), workers(&b, 4));
    failed += 8 - done_a - done_b;
    let (more, ms, spread) = places_probe(&a, &two).await;
    leaked += more;
    probe_ms = probe_ms.max(ms);
    probe_spread_ms = probe_spread_ms.max(spread);
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);

    let (first, second, third) = (
        mock.http_429.load(Ordering::SeqCst),
        main.http_429.load(Ordering::SeqCst),
        two.http_429.load(Ordering::SeqCst),
    );
    println!("http_429 {}", first + second + third);
    println!("agents_failed {failed}");
    println!("main_chat_stuck {}", usize::from(main_stuck));
    // 1 when the warm-up really drew a 429 (else main_chat_stuck proves nothing).
    println!("main_chat_warmed {}", usize::from(warmed));
    println!("places_leaked {leaked}");
    println!("probe_ms {probe_ms}");
    println!("probe_spread_ms {probe_spread_ms}");
    println!("main_wait_ms {main_wait_ms}");
    println!("wall_ms {wall}");
    // The workers part used every place the provider has (2): a gate that
    // keeps the limit at 1 for good scores few 429s but wastes half of it.
    println!("peak_in_flight {peak_in_flight}");
    println!("http_429_workers {first}");
    println!("http_429_main_chat {second}");
    println!("http_429_two_clients {third}");
}

/// Every write call of one agent session: (path, refused).
fn writes_of(st: &Shared, id: &str) -> Vec<(String, bool)> {
    use opencode_rust::db::Part;
    let mut calls: Vec<(String, String)> = Vec::new();
    let mut out = Vec::new();
    for m in st.db.messages(id).unwrap_or_default() {
        for p in m.parts {
            match p {
                Part::ToolCall { id, name, input } if name == "write" || name == "edit" => {
                    calls.push((id, input["path"].as_str().unwrap_or("").to_string()));
                }
                Part::ToolResult { tool_id, output, is_error } => {
                    if let Some(at) = calls.iter().position(|(id, _)| *id == tool_id) {
                        let (_, path) = calls.remove(at);
                        out.push((path, is_error || output.starts_with("error")));
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// The first user message of a session (an agent's task).
fn task_of(st: &Shared, id: &str) -> String {
    use opencode_rust::db::Part;
    st.db
        .messages(id)
        .unwrap_or_default()
        .into_iter()
        .find(|m| m.role == "user")
        .and_then(|m| {
            m.parts.into_iter().find_map(|p| match p {
                Part::Text { text } => Some(text),
                _ => None,
            })
        })
        .unwrap_or_default()
}

/// The agents of a company run, by name, from their statuses.
fn agents_named(seen: &Arc<Mutex<Vec<ServerEvent>>>, suffix: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for ev in seen.lock().unwrap().iter() {
        if let ServerEvent::AgentStatus { agent_id, name, .. } = ev {
            if name.ends_with(suffix) && !ids.contains(agent_id) {
                ids.push(agent_id.clone());
            }
        }
    }
    ids
}

async fn fence() {
    let mock = Arc::new(Mock { scenario: "fence".into(), delay_ms: AtomicU64::new(50), ..Default::default() });
    let (st, dir) = state(mock, |_| {}).await;
    let seen = record(&st);
    let sid = st.db.create_session("bench", None).unwrap().id;
    let _ =
        opencode_rust::company::run_company(&st, &sid, "write a.txt and b.txt", Arc::new(AtomicBool::new(false))).await;
    let (mut cross, mut own_refused, mut unowned_refused) = (0, 0, 0);
    for id in agents_named(&seen, "-worker") {
        let own = if task_of(&st, &id).contains("Part A") { "a.txt" } else { "b.txt" };
        for (path, refused) in writes_of(&st, &id) {
            let path = path.trim_start_matches("./").to_lowercase();
            if path == own && refused {
                own_refused += 1;
            }
            if path == "c.txt" && refused {
                unowned_refused += 1;
            }
            if path != own && (path == "a.txt" || path == "b.txt") && !refused {
                cross += 1;
            }
        }
    }
    println!("cross_writes {cross}");
    println!("own_refused {own_refused}");
    // A write to a file no order owns must pass: refusing everything
    // outside a worker's own list would also score 0 cross-writes.
    println!("unowned_refused {unowned_refused}");
    let _ = std::fs::remove_dir_all(&dir);
}

async fn bigplan() {
    let mock = Arc::new(Mock { scenario: "bigplan".into(), delay_ms: AtomicU64::new(10), ..Default::default() });
    let (st, dir) = state(mock, |_| {}).await;
    let seen = record(&st);
    let sid = st.db.create_session("bench", None).unwrap().id;
    let _ = opencode_rust::company::run_company(&st, &sid, "write six modules", Arc::new(AtomicBool::new(false))).await;
    // Lost = the planned modules no worker was given (QA: a fallback order
    // or a duplicate must not count as a kept one).
    let tasks: Vec<String> = agents_named(&seen, "-worker").iter().map(|id| task_of(&st, id)).collect();
    let workers =
        (1..=6).filter(|n| tasks.iter().any(|t| t.contains(&format!("Your work order: Module {n}\n")))).count();
    println!("plan_chars {}", big_plan().chars().count());
    println!("orders_lost {}", 6usize.saturating_sub(workers));
    let _ = std::fs::remove_dir_all(&dir);
}

fn main() {
    // Before anything reads it: the app's state folder (core.log, skills,
    // snapshots) goes to a temp folder, not the user's real one.
    let home = std::env::temp_dir().join(format!("ocrs-dispatch-bench-home-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&home);
    std::env::set_var("APPDATA", &home);
    std::env::set_var("XDG_DATA_HOME", &home);
    let pick = std::env::args().nth(1).unwrap_or_default();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
    rt.block_on(async {
        for name in ["speed", "stop", "ratelimit", "fence", "bigplan"] {
            if !pick.is_empty() && pick != name {
                continue;
            }
            println!("scenario {name}");
            match name {
                "speed" => speed().await,
                "stop" => stop().await,
                "ratelimit" => ratelimit().await,
                "fence" => fence().await,
                _ => bigplan().await,
            }
        }
    });
    let _ = std::fs::remove_dir_all(&home);
}
