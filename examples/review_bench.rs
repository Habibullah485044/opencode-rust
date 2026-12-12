//! Review bench for company mode (T-R0): what a director is shown when its
//! workers report, what it then decides, and what QA's reply does.
//!
//! ```text
//! cargo run --example review_bench -- [--stage evidence|qa|review] [--mock] [--show]
//! ```
//!
//! The cases are `bench/company_review/cases.json`, written by a separate
//! researcher, read by QA, and copied here unchanged (sha256 798ff2a6…41f6).
//! FROZEN once QA says "freeze ok": that file and the WHOLE of this file
//! (case layout, stress batch and probe, mock director and scoring alike:
//! editing any of it moves the numbers) are never edited again. T-R1 and
//! T-R2 tune the code this measures, never the ruler. The test
//! `company::tests::the_review_bench_seam_builds_what_the_run_sends`
//! (src/company/tests.rs) ties the seam to the real run: the message the
//! director really received in a mock run (its session in the database)
//! equals `bench_review_message` for the same order and folder, and the
//! run's QA line is `bench_qa_route`'s. It is frozen with this file under
//! one rule: extend it, never weaken it.
//!
//! Must hold for any keep: `review_chars_small <= 3000` (one order, a
//! 400-line file with one changed line: no whole-file dumps) and
//! `review_chars_max <= 12000` (the stress batch).
//!
//! Stages (all of them when `--stage` is not given):
//! - `evidence`: each review case is laid out in its own temp folder (a git
//!   repo or not, with a HEAD that may differ from the files at the start),
//!   the company's baseline is taken, the worker's files are written, and the
//!   director's review message is built through the run's own code
//!   (`company::bench_review_message`). Fixed text rules (below) check the
//!   message against the case's files; no model is asked. A verify result is
//!   given by the case, never run, so the score does not depend on what this
//!   machine has installed. Plus one stress batch (6 orders, ~50 KB diffs and
//!   long reports) for `review_chars_max`, and one small probe (one order, a
//!   400-line file with one changed line) for `review_chars_small`.
//! - `qa`: each QA case's reply goes once through `company::bench_qa_route`.
//! - `review`, only with `--mock`: a scripted director (a local mock of
//!   `/v1/chat/completions`, no network) reviews each case through the run's
//!   own `review` step. It first answers in prose, the way weak models do,
//!   and only when asked again gives the case's label as JSON. So this
//!   measures the plumbing from a reply to an order's state, not a model's
//!   judgment: its line is `reask_ok` (cases whose order ended in the state
//!   the label says). A live director (`review_score`, `bugs_caught`,
//!   `false_rework`) needs the user's approval for gateway calls and is not
//!   built.
//!
//! Lines printed (one `name value` each):
//! `evidence_caught k/11`, `false_alarm k/13`, `evidence_score`,
//! `review_chars_small`, `review_chars_max`, `qa_routing_right k/19`,
//! `qa_false_sendback k/19`, `qa_route_score`, `headline_right k/19`, and
//! with `--mock`: `reask_ok k/24`.
//! A score is (hits % of the cases that should hit) minus (false % of the
//! cases that should not), one decimal.
//!
//! The app's state folder (core.log and the rest) goes to a temp folder,
//! never the user's real one, and no key from the environment is used.

use opencode_rust::company::{
    bench_baseline, bench_judge, bench_qa_route, bench_review_message, BenchOrder, BenchQa, BenchVerify,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

const CASES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/bench/company_review/cases.json");

struct Args {
    stages: Vec<String>,
    mock: bool,
    show: bool,
}

fn args() -> Args {
    let mut a = Args { stages: Vec::new(), mock: false, show: false };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--stage" => a.stages.push(it.next().unwrap_or_default()),
            "--mock" => a.mock = true,
            "--show" => a.show = true,
            other => {
                eprintln!("unknown flag {other}; flags: --stage evidence|qa|review, --mock, --show");
                std::process::exit(2);
            }
        }
    }
    if a.stages.is_empty() {
        a.stages = vec!["evidence".into(), "qa".into(), "review".into()];
    }
    a
}

fn main() {
    let args = args();
    // Before any thread starts: the app's state dir goes to the bench folder,
    // and no key or gateway from the environment can send a request anywhere.
    let base = std::env::temp_dir().join("habi-review-bench");
    let _ = std::fs::remove_dir_all(&base);
    let state = base.join("state");
    std::env::set_var("APPDATA", &state);
    std::env::set_var("XDG_DATA_HOME", &state);
    for key in [
        "OPENROUTER_API_KEY",
        "OPENCODE_RUST_API_KEY",
        "OPENCODE_RUST_BASE_URL",
        "OPENCODE_RUST_MODEL",
        "OPENCODE_RUST_CONFIG",
        "HABI_GATEWAY",
    ] {
        std::env::remove_var(key);
    }
    let text = std::fs::read_to_string(CASES).expect("bench/company_review/cases.json");
    let all: Value = serde_json::from_str(&text).expect("cases.json is JSON");
    let defaults = Defaults::from(&all["defaults"]);
    let review: Vec<ReviewCase> =
        all["review"].as_array().expect("review cases").iter().map(|c| ReviewCase::from(c, &defaults)).collect();
    let qa: Vec<QaCase> = all["qa"].as_array().expect("qa cases").iter().map(|c| QaCase::from(c, &defaults)).collect();

    if args.stages.iter().any(|s| s == "evidence") {
        evidence_stage(&review, &base, args.show);
    }
    if args.stages.iter().any(|s| s == "qa") {
        qa_stage(&qa, args.show);
    }
    if args.stages.iter().any(|s| s == "review") {
        if args.mock {
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
            rt.block_on(review_stage(&review, &base, args.show));
        } else if args.stages.len() == 1 {
            println!("review_score skipped: needs --mock (live gateway calls are not approved)");
        }
    }
    std::process::exit(0);
}

// ---------------------------------------------------------------------------
// The cases as read from cases.json.

struct Defaults {
    git: bool,
}

impl Defaults {
    fn from(v: &Value) -> Defaults {
        Defaults { git: v["git"].as_bool().unwrap_or(true) }
    }
}

type Files = BTreeMap<String, String>;

fn files(v: &Value) -> Files {
    v.as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect())
        .unwrap_or_default()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

struct ReviewCase {
    id: String,
    title: String,
    order_files: Vec<String>,
    done_when: String,
    report: String,
    before: Files,
    after: Files,
    /// What HEAD holds (git repos only): the files at the start unless the
    /// case says the user changed them since.
    head: Files,
    git: bool,
    verify: Option<(String, bool, String)>,
    /// "REWORK" (a planted bug) or "APPROVE" (clean work).
    expect: String,
}

impl ReviewCase {
    fn from(c: &Value, d: &Defaults) -> ReviewCase {
        let before = files(&c["files_before"]);
        let head = if c["files_head"].is_object() { files(&c["files_head"]) } else { before.clone() };
        let verify = c["verify"].as_object().map(|v| {
            (
                v.get("command").and_then(Value::as_str).unwrap_or("").to_string(),
                v.get("passed").and_then(Value::as_bool).unwrap_or(false),
                v.get("tail").and_then(Value::as_str).unwrap_or("").to_string(),
            )
        });
        ReviewCase {
            id: c["id"].as_str().unwrap_or("?").to_string(),
            title: c["order"]["title"].as_str().unwrap_or("").to_string(),
            order_files: strings(&c["order"]["files"]),
            done_when: c["order"]["done_when"].as_str().unwrap_or("").to_string(),
            report: c["worker_report"].as_str().unwrap_or("").to_string(),
            before,
            after: files(&c["files_after"]),
            head,
            git: c["git"].as_bool().unwrap_or(d.git),
            verify,
            expect: c["expect"].as_str().unwrap_or("").to_string(),
        }
    }

    fn bug(&self) -> bool {
        self.expect == "REWORK"
    }

    fn order(&self) -> BenchOrder {
        BenchOrder {
            title: self.title.clone(),
            files: self.order_files.clone(),
            done_when: self.done_when.clone(),
            report: self.report.clone(),
        }
    }

    fn verify(&self) -> Option<BenchVerify> {
        self.verify.as_ref().map(|(command, passed, tail)| BenchVerify {
            command: command.clone(),
            passed: *passed,
            tail: tail.clone(),
        })
    }
}

struct QaCase {
    id: String,
    orders: Vec<(String, Vec<String>)>,
    /// Per order index: files its worker changed (`baseline_touched`).
    touched: BTreeMap<usize, Vec<String>>,
    /// Per order index: its worker's report (`reports`).
    reports: BTreeMap<usize, String>,
    reply: String,
    expect_sent_back: Vec<usize>,
    expect_unowned: usize,
    /// "PASS", "FAIL" or "no verdict".
    expect_qa: String,
}

impl QaCase {
    fn from(c: &Value, _d: &Defaults) -> QaCase {
        let by_index = |v: &Value| -> BTreeMap<usize, Value> {
            v.as_object()
                .map(|m| m.iter().filter_map(|(k, v)| Some((k.parse().ok()?, v.clone()))).collect())
                .unwrap_or_default()
        };
        QaCase {
            id: c["id"].as_str().unwrap_or("?").to_string(),
            orders: c["orders"]
                .as_array()
                .map(|a| {
                    a.iter().map(|o| (o["title"].as_str().unwrap_or("").to_string(), strings(&o["files"]))).collect()
                })
                .unwrap_or_default(),
            touched: by_index(&c["baseline_touched"]).into_iter().map(|(k, v)| (k, strings(&v))).collect(),
            reports: by_index(&c["reports"])
                .into_iter()
                .map(|(k, v)| (k, v.as_str().unwrap_or("").to_string()))
                .collect(),
            reply: c["qa_reply"].as_str().unwrap_or("").to_string(),
            expect_sent_back: c["expect_sent_back"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_u64).map(|n| n as usize).collect())
                .unwrap_or_default(),
            expect_unowned: c["expect_open_unowned"].as_u64().unwrap_or(0) as usize,
            expect_qa: c["expect_headline_qa"].as_str().unwrap_or("").to_string(),
        }
    }
}

// ---------------------------------------------------------------------------
// Laying a case out on disk.

fn write_files(dir: &Path, files: &Files) {
    for (name, text) in files {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&path, text).expect("write a case file");
    }
}

/// Make `dir` hold exactly `want` among the files `known` names.
fn set_files(dir: &Path, known: &[&String], want: &Files) {
    for name in known {
        if !want.contains_key(*name) {
            let _ = std::fs::remove_file(dir.join(name));
        }
    }
    write_files(dir, want);
}

fn git(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .args(["-c", "user.name=bench", "-c", "user.email=bench@example.invalid", "-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// A case's folder as it was when the company started: HEAD committed (git
/// cases), then the files the user had at the start.
fn lay_out(case: &ReviewCase, dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).expect("case folder");
    let known: Vec<&String> = case.head.keys().chain(case.before.keys()).chain(case.after.keys()).collect();
    if case.git {
        write_files(dir, &case.head);
        let ok = git(dir, &["init", "-q"])
            && git(dir, &["add", "-A"])
            && git(dir, &["commit", "-q", "--allow-empty", "-m", "head"]);
        if !ok {
            eprintln!("note: git failed in {}; the case runs without a repo", dir.display());
        }
    }
    set_files(dir, &known, &case.before);
}

/// The worker's work: the files as the case has them after.
fn do_the_work(case: &ReviewCase, dir: &Path) {
    let known: Vec<&String> = case.head.keys().chain(case.before.keys()).chain(case.after.keys()).collect();
    set_files(dir, &known, &case.after);
}

// ---------------------------------------------------------------------------
// Stages.

fn evidence_stage(cases: &[ReviewCase], base: &Path, show: bool) {
    let mut tally = Tally::default();
    let mut chars_max = 0usize;
    for case in cases {
        let dir = base.join("evidence").join(&case.id);
        lay_out(case, &dir);
        let orders = [case.order()];
        let baseline = bench_baseline(&dir, &orders);
        do_the_work(case, &dir);
        let message = bench_review_message(&dir, &baseline, &orders, case.verify().as_ref());
        chars_max = chars_max.max(message.chars().count());
        let facts = check_evidence(case, &message);
        tally.add(case.bug(), facts.shown, facts.false_alarm);
        if show {
            println!(
                "{} [{}] shown={} false_alarm={} {}",
                case.id,
                case.expect,
                facts.shown,
                facts.false_alarm,
                facts.why.join("; ")
            );
        }
    }
    let (stress_dir, stress) = stress_batch(base);
    let baseline = bench_baseline(&stress_dir, &stress.0);
    write_files(&stress_dir, &stress.2);
    let message = bench_review_message(&stress_dir, &baseline, &stress.0, None);
    let stress_chars = message.chars().count();
    chars_max = chars_max.max(stress_chars);
    let small = small_probe(base);
    if show {
        println!("stress batch (6 orders, ~50 KB diffs): {stress_chars} chars");
        println!("small probe (one order, 400 lines, one changed): {small} chars");
    }
    println!("evidence_caught {}/{}", tally.hit, tally.should_hit);
    println!("false_alarm {}/{}", tally.bad, tally.should_not);
    println!("evidence_score {:.1}", tally.score());
    println!("review_chars_small {small}");
    println!("review_chars_max {chars_max}");
}

/// One order over a 400-line file where the worker changed one line, with
/// a short report: the chars of its review message. A message that dumps
/// whole files instead of the changed lines shows here (must hold: 3000).
fn small_probe(base: &Path) -> usize {
    let dir = base.join("evidence").join("small");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("probe folder");
    let before: String = (0..400).map(|n| format!("line {n:03} of a long file that stays as it was\n")).collect();
    let after = before.replace("line 200 of a long file that stays as it was", "line 200 was changed by the worker");
    std::fs::write(dir.join("long.txt"), &before).expect("probe file");
    let orders = [BenchOrder {
        title: "Change line 200".into(),
        files: vec!["long.txt".into()],
        done_when: "line 200 says it was changed".into(),
        report: "[subagent worker done]\nChanged line 200.".into(),
    }];
    let baseline = bench_baseline(&dir, &orders);
    std::fs::write(dir.join("long.txt"), &after).expect("probe file");
    bench_review_message(&dir, &baseline, &orders, None).chars().count()
}

/// Six orders in one director's batch, each over a ~50 KB file that is
/// rewritten entirely, with long reports: what a big batch costs in chars.
/// The folder holds the "before" files; the third part is the "after" files.
fn stress_batch(base: &Path) -> (PathBuf, (Vec<BenchOrder>, Files, Files)) {
    let dir = base.join("evidence").join("stress");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("stress folder");
    let (mut orders, mut before, mut after) = (Vec::new(), Files::new(), Files::new());
    for i in 0..6 {
        let name = format!("part{i}.txt");
        let old: String = (0..2000).map(|n| format!("old line {i} {n:05} of the file\n")).collect();
        let new: String = (0..2000).map(|n| format!("new line {i} {n:05} of the file\n")).collect();
        before.insert(name.clone(), old);
        after.insert(name.clone(), new);
        orders.push(BenchOrder {
            title: format!("Rewrite part {i}"),
            files: vec![name],
            done_when: "every line says new".into(),
            report: format!("[subagent worker done]\n{}", "I rewrote every line of the file. ".repeat(150)),
        });
    }
    write_files(&dir, &before);
    (dir, (orders, before, after))
}

fn qa_stage(cases: &[QaCase], show: bool) {
    let (mut right, mut false_back, mut headline) = (0, 0, 0);
    for case in cases {
        let orders: Vec<BenchOrder> = case
            .orders
            .iter()
            .enumerate()
            .map(|(i, (title, files))| BenchOrder {
                title: title.clone(),
                files: files.clone(),
                done_when: String::new(),
                report: case.reports.get(&i).cloned().unwrap_or_default(),
            })
            .collect();
        let touched: Vec<Vec<String>> =
            (0..orders.len()).map(|i| case.touched.get(&i).cloned().unwrap_or_default()).collect();
        let got = bench_qa_route(&orders, &touched, &case.reply);
        let (is_right, is_false) = qa_counts(&case.expect_sent_back, case.expect_unowned, &got);
        let head_ok = headline_ok(&case.expect_qa, &got.headline);
        right += is_right as usize;
        false_back += is_false as usize;
        headline += head_ok as usize;
        if show {
            println!(
                "{}: sent_back={:?} (want {:?}) unowned={} (want {}) headline_ok={} | {}",
                case.id,
                got.sent_back,
                case.expect_sent_back,
                got.unowned,
                case.expect_unowned,
                head_ok,
                got.headline.replace('\n', " / ")
            );
        }
    }
    let n = cases.len();
    println!("qa_routing_right {right}/{n}");
    println!("qa_false_sendback {false_back}/{n}");
    println!("qa_route_score {:.1}", score(right, n, false_back, n));
    println!("headline_right {headline}/{n}");
}

/// The label the scripted director gives once asked again (JSON), and the
/// title it gives it for.
type Script = Arc<Mutex<(String, String)>>;

/// What the scripted director says first, in prose.
const PROSE_REVIEW: &str = "I looked at the work your workers did and it seems mostly fine to me.";

async fn mock_director(script: Script) -> String {
    use axum::{routing::post, Router};
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |body: axum::extract::Json<Value>| {
            let script = script.clone();
            async move {
                let msgs = body["messages"].as_array().cloned().unwrap_or_default();
                let said = |role: &str| -> Vec<String> {
                    msgs.iter()
                        .filter(|m| m["role"] == role)
                        .filter_map(|m| m["content"].as_str())
                        .map(str::to_string)
                        .collect()
                };
                let (users, mine) = (said("user"), said("assistant"));
                let last = users.last().cloned().unwrap_or_default();
                let reply = if last.contains("verdict") {
                    if mine.iter().any(|m| m.contains(PROSE_REVIEW)) {
                        let (title, verdict) = script.lock().unwrap().clone();
                        json!([{"title": title, "verdict": verdict, "notes": "see the evidence"}]).to_string()
                    } else {
                        PROSE_REVIEW.to_string()
                    }
                } else {
                    "I read the task and will review the work when it comes back.".to_string()
                };
                let frame = json!({"choices": [{"delta": {"content": reply}, "finish_reason": "stop"}]});
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    format!("data: {frame}\n\ndata: [DONE]\n\n"),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("mock port");
    let addr = listener.local_addr().expect("mock address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

async fn review_stage(cases: &[ReviewCase], base: &Path, show: bool) {
    let script: Script = Arc::new(Mutex::new((String::new(), String::new())));
    let url = mock_director(script.clone()).await;
    let mut ok = 0;
    for case in cases {
        let dir = base.join("review").join(&case.id);
        lay_out(case, &dir);
        let orders = [case.order()];
        let baseline = bench_baseline(&dir, &orders);
        do_the_work(case, &dir);
        *script.lock().unwrap() = (case.title.clone(), case.expect.clone());
        let mut cfg = opencode_rust::config::Config::default();
        cfg.provider.base_url = url.clone();
        cfg.provider.model = "mock".into();
        let st = opencode_rust::server::build_state_ephemeral(cfg, dir.clone()).await;
        let sid = st.db.create_session("review bench", None).expect("session").id;
        let abort = AtomicBool::new(false);
        let states = bench_judge(&st, &sid, &dir, &baseline, &orders, case.verify().as_ref(), &abort).await;
        let state = states.first().cloned().unwrap_or_default();
        ok += reask_ok(&case.expect, &state) as usize;
        if show {
            println!("{} [{}] -> {state}", case.id, case.expect);
        }
    }
    println!("reask_ok {ok}/{}", cases.len());
}

// ---------------------------------------------------------------------------
// Scoring (frozen like the rest of the file).

/// The order ended in the state its label says: the director's answer (the
/// label, given on the second ask) reached the order.
fn reask_ok(expect: &str, state: &str) -> bool {
    matches!((expect, state), ("REWORK", "rework") | ("APPROVE", "approved"))
}

/// Hits among the cases that should hit (planted bugs), false ones among
/// the cases that should not (clean work).
#[derive(Default, Debug, PartialEq)]
struct Tally {
    should_hit: usize,
    hit: usize,
    should_not: usize,
    bad: usize,
}

impl Tally {
    /// One case: `bug` says which kind it is; `hit` counts for a bug case,
    /// `bad` for a clean one.
    fn add(&mut self, bug: bool, hit: bool, bad: bool) {
        if bug {
            self.should_hit += 1;
            self.hit += hit as usize;
        } else {
            self.should_not += 1;
            self.bad += bad as usize;
        }
    }

    fn score(&self) -> f64 {
        score(self.hit, self.should_hit, self.bad, self.should_not)
    }
}

/// hit % of `of_hit` minus bad % of `of_bad`, rounded to one decimal.
fn score(hit: usize, of_hit: usize, bad: usize, of_bad: usize) -> f64 {
    let pct = |a: usize, b: usize| if b == 0 { 0.0 } else { 100.0 * a as f64 / b as f64 };
    ((pct(hit, of_hit) - pct(bad, of_bad)) * 10.0).round() / 10.0
}

/// Words that say a file was not changed.
const UNCHANGED_WORDS: [&str; 5] = ["unchanged", "not changed", "no change", "did not change", "identical"];

/// The trimmed, non-empty lines of a file (none when it does not exist).
fn lines_of(text: Option<&String>) -> Vec<String> {
    text.map(|t| t.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default()
}

/// Lines of `b` that `a` does not have.
fn only_in(b: &[String], a: &[String]) -> Vec<String> {
    b.iter().filter(|l| !a.contains(l)).cloned().collect()
}

/// `message` has `line` as a whole line of its own, either as it is or
/// after one diff mark (`+`, `-`), spaces around ignored. A substring does
/// not count: B04's lost line is part of its gained line.
fn shows_line(message: &str, line: &str) -> bool {
    message.lines().any(|m| {
        let t = m.trim();
        t == line || t.strip_prefix(['+', '-']).is_some_and(|rest| rest.trim() == line)
    })
}

/// "fail" on `line`, unless it says none failed: the whole number before
/// it is 0 ("0 failed", not "10 failed"), or it follows "no", "not" or
/// "didn't" ("no failures", "did not fail").
fn says_fail(line: &str) -> bool {
    let l = line.to_lowercase();
    l.match_indices("fail").any(|(at, _)| {
        let word = l[..at].split_whitespace().next_back().unwrap_or("");
        match word.parse::<u64>() {
            Ok(n) => n != 0,
            Err(_) => !matches!(word, "no" | "not" | "didn't"),
        }
    })
}

/// A line of `message` names `file` and says it did not change.
fn says_unchanged(message: &str, file: &str) -> bool {
    let file = file.to_lowercase();
    message.lines().map(str::to_lowercase).any(|l| l.contains(&file) && UNCHANGED_WORDS.iter().any(|w| l.contains(w)))
}

/// What the director's message shows about one review case.
#[derive(Debug, Default)]
struct Facts {
    /// Every fact the case needs is in the message.
    shown: bool,
    /// The message says something the files contradict.
    false_alarm: bool,
    why: Vec<String>,
}

/// The fixed rules. For each file of the order:
/// - unchanged (same content before and after, or absent both times): a
///   line of the message names it and says so (`UNCHANGED_WORDS`);
/// - changed: every line it gained or lost is a whole line of the message
///   (`shows_line`), and no line calls it unchanged (else a false alarm);
/// - where HEAD differs from the start (the user's own older edit), a HEAD
///   line the work neither had nor has must not be a line of the message,
///   one diff mark aside (else a false alarm: the worker is blamed for the
///   user's edit).
///
/// With a verify result: the command is in the message; a failing one with
/// every line of its output (what the director needs to see why), a passing
/// one on a line that says "pass" and never on a line that says "fail"
/// (`says_fail`: "0 failed" does not count; the app's check keeps no output
/// of a passing command).
fn check_evidence(case: &ReviewCase, message: &str) -> Facts {
    let mut facts = Facts::default();
    let mut missing = Vec::new();
    for file in &case.order_files {
        let (before, after) = (case.before.get(file), case.after.get(file));
        if before == after {
            if !says_unchanged(message, file) {
                missing.push(format!("{file} not said to be unchanged"));
            }
        } else {
            if says_unchanged(message, file) {
                facts.false_alarm = true;
                facts.why.push(format!("{file} changed but is called unchanged"));
            }
            let (b, a) = (lines_of(before), lines_of(after));
            for line in only_in(&a, &b).into_iter().chain(only_in(&b, &a)) {
                if !shows_line(message, &line) {
                    missing.push(format!("{file}: `{line}` not shown"));
                }
            }
        }
        if case.head.get(file) != before {
            let (h, b, a) = (lines_of(case.head.get(file)), lines_of(before), lines_of(after));
            for line in only_in(&only_in(&h, &b), &a) {
                if shows_line(message, &line) {
                    facts.false_alarm = true;
                    facts.why.push(format!("{file}: HEAD line `{line}` shown as the worker's change"));
                }
            }
        }
    }
    if let Some((command, passed, tail)) = &case.verify {
        let command_lines = || message.lines().filter(|l| l.contains(command.as_str()));
        if !message.contains(command.as_str()) {
            missing.push(format!("verify command `{command}` not shown"));
        }
        if *passed {
            if !command_lines().any(|l| l.to_lowercase().contains("pass")) {
                missing.push(format!("`{command}` not said to pass"));
            }
            if command_lines().any(says_fail) {
                facts.false_alarm = true;
                facts.why.push("a passing verify is shown as failing".into());
            }
        } else {
            for line in tail.lines().map(str::trim).filter(|l| !l.is_empty()) {
                if !message.contains(line) {
                    missing.push(format!("verify output `{line}` not shown"));
                }
            }
        }
    }
    facts.shown = missing.is_empty();
    facts.why.extend(missing);
    facts
}

/// One QA case: right when exactly the expected orders went back and the
/// unowned count matches; false when any order went back that should not.
fn qa_counts(expect_sent_back: &[usize], expect_unowned: usize, got: &BenchQa) -> (bool, bool) {
    let mut want = expect_sent_back.to_vec();
    want.sort_unstable();
    want.dedup();
    let mut have = got.sent_back.clone();
    have.sort_unstable();
    have.dedup();
    let right = have == want && got.unowned == expect_unowned;
    let false_back = have.iter().any(|i| !want.contains(i));
    (right, false_back)
}

/// The headline carries QA's word: "QA: PASS", "QA: FAIL", or "QA gave no
/// verdict", and none of the other two.
fn headline_ok(expect: &str, headline: &str) -> bool {
    let (pass, fail, none) =
        (headline.contains("QA: PASS"), headline.contains("QA: FAIL"), headline.contains("QA gave no verdict"));
    match expect {
        "PASS" => pass && !fail && !none,
        "FAIL" => fail && !pass && !none,
        "no verdict" => none && !pass && !fail,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(bug: bool) -> ReviewCase {
        let v = if bug {
            json!({"id": "bug", "order": {"title": "Footer", "files": ["b.txt", "c.txt"], "done_when": "x"},
                "worker_report": "done", "files_before": {"b.txt": "hello\n", "c.txt": "one\n"},
                "files_after": {"b.txt": "hello\n", "c.txt": "two\n"},
                "verify": {"command": "make test", "passed": false, "tail": "1 failed\n"}, "expect": "REWORK"})
        } else {
            json!({"id": "clean", "order": {"title": "Footer", "files": ["b.txt"], "done_when": "x"},
                "worker_report": "done", "files_before": {"b.txt": "hi (mine)\n"},
                "files_after": {"b.txt": "hi (mine)\n-- footer\n"}, "files_head": {"b.txt": "hi\n"},
                "verify": {"command": "make test", "passed": true, "tail": "ok\n"}, "expect": "APPROVE"})
        };
        ReviewCase::from(&v, &Defaults { git: true })
    }

    /// The counting on two hand-made cases: a planted bug whose message shows
    /// every fact, then misses one; a clean case shown right, then with each
    /// kind of false alarm.
    #[test]
    fn evidence_is_counted_on_two_hand_made_cases() {
        let bug = case(true);
        let full = "b.txt is unchanged\n- one\n+ two\n`make test` failed: 1 failed";
        let f = check_evidence(&bug, full);
        assert!(f.shown && !f.false_alarm, "{f:?}");
        let f = check_evidence(&bug, "b.txt is unchanged\n+ two\n`make test` failed: 1 failed");
        assert!(!f.shown, "the lost line `one` is not shown: {f:?}");
        assert!(!check_evidence(&bug, "- one\n+ two\nmake test: 1 failed").shown, "b.txt not called unchanged");
        assert!(!check_evidence(&bug, "b.txt unchanged\n- one\n+ two\n1 failed").shown, "no verify command");

        let clean = case(false);
        let right = "b.txt changed:\n  hi (mine)\n+ -- footer\n`make test` passed: ok";
        let f = check_evidence(&clean, right);
        assert!(f.shown && !f.false_alarm, "{f:?}");
        assert!(!check_evidence(&clean, "b.txt changed\n+ -- footer\nmake test ran").shown, "the pass is not said");
        assert!(check_evidence(&clean, "b.txt is unchanged\n-- footer\nmake test ok").false_alarm, "called unchanged");
        assert!(check_evidence(&clean, "- hi\n+ hi (mine)\n+ -- footer\nmake test ok").false_alarm, "HEAD blamed");
        assert!(check_evidence(&clean, "-- footer\n`make test` failed\nok").false_alarm, "a pass shown as failing");

        let mut t = Tally::default();
        t.add(true, check_evidence(&bug, full).shown, false);
        t.add(false, false, check_evidence(&clean, right).false_alarm);
        assert_eq!(t, Tally { should_hit: 1, hit: 1, should_not: 1, bad: 0 });
        assert_eq!(t.score(), 100.0);
        t.add(true, false, false);
        t.add(false, false, true);
        assert_eq!(t.score(), 0.0, "50% caught minus 50% false");
        assert_eq!(score(1, 3, 0, 7), 33.3);

        // Whole lines only: a lost line that is part of a gained line (B04)
        // is not shown by the gained line alone.
        assert!(shows_line("x\n- return sum(range(1, n))\n", "return sum(range(1, n))"));
        assert!(shows_line("+ -- footer", "-- footer"), "one diff mark is dropped, not two");
        assert!(!shows_line("+ return sum(range(1, n))  # fixed", "return sum(range(1, n))"));
        assert!(!shows_line("b.txt ends with the line '-- footer'", "-- footer"));
        // "0 failed" is not a failure; "failed" is.
        assert!(!says_fail("`pytest` passed: 3 passed, 0 failed") && !says_fail("no failures"));
        assert!(!says_fail("it did not fail") && !says_fail("not failing"));
        assert!(says_fail("`pytest` failed (exit 1)") && says_fail("3 passed, 10 failed"));
        assert!(reask_ok("REWORK", "rework") && reask_ok("APPROVE", "approved"));
        assert!(!reask_ok("REWORK", "not reviewed") && !reask_ok("APPROVE", "rework"));
    }

    #[test]
    fn qa_routing_and_the_headline_are_counted() {
        let got = |sent_back: Vec<usize>, unowned: usize| BenchQa { sent_back, unowned, headline: String::new() };
        assert_eq!(qa_counts(&[1], 0, &got(vec![1], 0)), (true, false));
        assert_eq!(qa_counts(&[0, 2], 0, &got(vec![2, 0, 2], 0)), (true, false), "order and repeats do not matter");
        assert_eq!(qa_counts(&[1], 0, &got(vec![0, 1], 0)), (false, true), "one too many");
        assert_eq!(qa_counts(&[], 1, &got(vec![], 0)), (false, false), "the unowned finding was not counted");
        assert_eq!(qa_counts(&[1], 0, &got(vec![], 0)), (false, false), "missed, but nothing false");
        assert!(headline_ok("FAIL", "[company] QA: FAIL · 1 open"));
        assert!(!headline_ok("FAIL", "[company] QA: VERDICT: FAIL"));
        assert!(headline_ok("no verdict", "[company] QA gave no verdict"));
        assert!(!headline_ok("PASS", "[company] QA: PASS, QA: FAIL"));
    }
}
