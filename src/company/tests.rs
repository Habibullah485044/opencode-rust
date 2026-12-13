// New (H-company-split): these lived in `company.rs` itself or were used by
// it; after the split mod.rs no longer brings them, so `super::*` alone
// does not either.
use super::orders::MAX_ORDERS_PER_DIRECTOR;
use super::orders::{Job, State};
use super::review::{
    parse_qa_verdict, parse_verdicts, qa_apply, QaVerdict, QA_AGAIN_LEAD, QA_REWORK_LEAD, REVIEW_LEAD,
};
use super::*;
use crate::server::ServerEvent;
use serde_json::{json, Value};
use std::collections::HashMap;

fn order(title: &str, files: &[&str]) -> Order {
    Order {
        title: title.into(),
        dept: Dept::Engineering,
        files: files.iter().map(|f| f.to_string()).collect(),
        instructions: String::new(),
        done_when: String::new(),
    }
}

#[test]
fn orders_that_share_a_file_take_turns() {
    let orders = [
        order("a", &["src/a.rs"]),
        order("b", &["src/b.rs"]),
        order("a again", &[".\\SRC\\A.rs", "src/c.rs"]),
        order("c", &["src/c.rs"]),
        order("no files", &[]),
    ];
    // Same file under another spelling counts; the fourth follows the third.
    assert_eq!(waves(&orders), vec![0, 0, 1, 2, 0]);
}

fn dept_order(title: &str, dept: Dept, files: &[&str], instructions: &str) -> Order {
    Order { dept, instructions: instructions.into(), ..order(title, files) }
}

// New (B-dedup): seen live 2026-11-24 (0.2.6): Engineering and Design
// each ordered the whole bakery site, so it was built twice (~620k tokens).
#[test]
fn an_order_with_the_same_files_from_another_department_is_folded_in() {
    let (orders, lines) = super::orders::fold_covered(vec![
        dept_order("Build the site", Dept::Engineering, &["index.html", "styles.css"], "HTML and CSS"),
        dept_order("Build the site", Dept::Design, &["./STYLES.css", "index.html"], "warm colours"),
    ]);
    assert_eq!(orders.len(), 1, "one worker, not two: {orders:?}");
    assert_eq!(orders[0].dept, Dept::Engineering, "the first owner keeps it when the files are equal");
    assert!(orders[0].instructions.contains("HTML and CSS"));
    assert!(
        orders[0].instructions.contains("from the design director") && orders[0].instructions.contains("warm colours")
    );
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("folded into"), "{}", lines[0]);
    assert_eq!(waves(&orders), vec![0]);
}

#[test]
fn an_order_inside_a_larger_one_is_folded_into_the_larger_one() {
    let (orders, _) = super::orders::fold_covered(vec![
        dept_order("Style it", Dept::Design, &["styles.css"], "warm colours"),
        dept_order("Build the site", Dept::Engineering, &["index.html", "styles.css"], "HTML and CSS"),
    ]);
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].dept, Dept::Engineering, "the larger file list keeps its owner");
    assert_eq!(orders[0].files, vec!["index.html".to_string(), "styles.css".to_string()]);
    assert!(orders[0].instructions.contains("warm colours"));
}

#[test]
fn orders_that_only_share_some_files_still_take_turns_and_fileless_ones_stay() {
    let (orders, lines) = super::orders::fold_covered(vec![
        dept_order("Page", Dept::Engineering, &["index.html", "app.js"], ""),
        dept_order("Look", Dept::Design, &["index.html", "styles.css"], ""),
        dept_order("Copy", Dept::Product, &[], "write the words"),
        dept_order("Copy again", Dept::Product, &[], "write the words"),
    ]);
    assert_eq!(orders.len(), 4, "partial overlap and no-files orders are not merged: {lines:?}");
    assert!(lines.is_empty());
    assert_eq!(waves(&orders), vec![0, 1, 0, 0], "the shared file still makes them take turns");
}

#[test]
fn a_merge_that_grows_an_order_folds_the_next_one_too() {
    let (orders, lines) = super::orders::fold_covered(vec![
        dept_order("A", Dept::Engineering, &["a.rs"], ""),
        dept_order("B", Dept::Engineering, &["b.rs"], ""),
        dept_order("AB", Dept::Design, &["a.rs", "b.rs"], ""),
    ]);
    assert_eq!(orders.len(), 1, "{orders:?}");
    assert_eq!(lines.len(), 2);
}

#[test]
fn directors_are_told_who_else_plans_only_when_several_do() {
    let several = super::orders::planning_task_for_test("g", "", "", &[Dept::Engineering, Dept::Design]);
    assert!(several.contains("Who plans what") && several.contains("engineering, design"), "{several}");
    let one = super::orders::planning_task_for_test("g", "", "", &[Dept::Engineering]);
    assert!(!one.contains("Who plans what"));
}

#[test]
fn staffing_is_read_out_of_a_wordy_reply_and_made_complete() {
    let s = parse_staffing(
        "Sure!\n```json\n{\"company\": true, \"departments\": [\"Design\", \"product\"], \"why\": \"a page\"}\n```",
    );
    assert!(s.company);
    // In the order they act; QA is always there.
    assert_eq!(s.depts, vec![Dept::Product, Dept::Design, Dept::Qa]);
    assert_eq!(s.why, "a page");
    // Nobody to plan the work: engineering is added. Changed on purpose
    // (B-ceo-1, qa #29): Product is always added too, like QA.
    let s = parse_staffing("{\"company\": true, \"departments\": [\"research\", \"sales\"]}");
    assert_eq!(s.depts, vec![Dept::Product, Dept::Research, Dept::Engineering, Dept::Qa]);
    let s = parse_staffing("{\"company\": true, \"departments\": [\"engineering\"]}");
    assert_eq!(s.depts, vec![Dept::Product, Dept::Engineering, Dept::Qa]);
    // Too small.
    let s = parse_staffing("{\"company\": false, \"departments\": [], \"why\": \"one file\"}");
    assert!(!s.company);
    assert_eq!(s.why, "one file");
    // Unreadable: the user asked for a company, so the usual three.
    let s = parse_staffing("I think engineering should do it.");
    assert_eq!(
        s,
        Staffing { company: true, depts: vec![Dept::Product, Dept::Engineering, Dept::Qa], why: String::new() }
    );
}

#[test]
fn work_orders_are_read_from_a_report() {
    let report = format!(
        "[subagent `engineering-director` → session abc · done · 1.0s · 2 tool calls]\nHere they are:\n{}",
        json!([
            {"title": "Parser", "files": ["src/parse.rs", " "], "instructions": "do it", "done_when": "tests pass"},
            {"title": "", "files": ["x"]},
            {"title": "Docs", "files": "README.md, docs/a.md"}
        ])
    );
    let orders = parse_orders(&report, Dept::Engineering);
    assert_eq!(orders.len(), 2, "the untitled one is left out");
    assert_eq!(orders[0].files, vec!["src/parse.rs"]);
    assert_eq!(orders[0].done_when, "tests pass");
    assert_eq!(orders[1].files, vec!["README.md", "docs/a.md"], "one string of files is split");
    assert!(parse_orders("no orders here [1, 2]", Dept::Design).is_empty());
    let many: Vec<Value> = (0..9).map(|n| json!({"title": format!("t{n}")})).collect();
    assert_eq!(parse_orders(&json!(many).to_string(), Dept::Design).len(), MAX_ORDERS_PER_DIRECTOR);
}

#[test]
fn verdicts_are_read_and_unknown_ones_left_out() {
    let text = "```json\n[{\"title\":\"A\",\"verdict\":\"approve\"},{\"title\":\"B\",\"verdict\":\"REWORK: yes\",\"notes\":\"fix x\"},{\"title\":\"C\",\"verdict\":\"maybe\"}]\n```";
    let v = parse_verdicts(text);
    assert_eq!(v.len(), 2);
    assert!(v[0].approve && !v[1].approve);
    assert_eq!(v[1].notes, "fix x");
}

#[test]
fn a_report_body_drops_the_header_lines() {
    assert_eq!(body("[subagent `w` → session 1 · done]\nFiles written: a.rs\nI did it.\n"), "I did it.");
    assert_eq!(body("[subagent `w` → session 1 · done]\nI did it."), "I did it.");
    assert_eq!(body("plain"), "plain");
    assert_eq!(clip("abcdef", 3), "abc…");
}

/// Mock provider for a whole company. It answers by who is asking (the
/// system prompt) and what it was last told:
/// - the CEO staffs product, engineering and qa (or says "too small"
///   for a goal with "typo");
/// - the engineering director writes two orders, and sends Part B back
///   while its review shows b.txt without the footer line (New, T-R1: it
///   judges from the evidence, not from the report);
/// - workers write their file with a `write` call, then report in plain
///   text; Part B's first b.txt lacks the footer, its rework adds it;
/// - the other directors answer in plain text.
pub(super) async fn company_llm() -> String {
    use axum::http::StatusCode;
    use axum::{routing::post, Router};
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|body: axum::extract::Json<Value>| async move {
            let msgs = body["messages"].as_array().cloned().unwrap_or_default();
            let sys = msgs.first().and_then(|m| m["content"].as_str()).unwrap_or("").to_string();
            let said = |role: &str| -> Vec<String> {
                msgs.iter()
                    .filter(|m| m["role"] == role)
                    .filter_map(|m| m["content"].as_str())
                    .map(str::to_string)
                    .collect()
            };
            let users = said("user");
            let last = users.last().cloned().unwrap_or_default();
            let after_tool = msgs.last().is_some_and(|m| m["role"] == "tool");
            // New (F-ceo-5): the intake call. A "detailed" goal needs no
            // questions, a "garbled" one gets prose, a "typo" one is small,
            // anything else gets two questions.
            let reply = if sys.contains("Before the work starts") {
                if last.contains("detailed") {
                    json!({"small": false, "why": "all said", "questions": []}).to_string()
                } else if last.contains("garbled") {
                    "Let me think about the colours first.".to_string()
                } else if last.contains("typo") {
                    json!({"small": true, "why": "one small fix"}).to_string()
                } else {
                    json!({"small": false, "why": "a site", "questions": [
                        {"question": "Who is the site for?", "header": "Audience",
                         "options": [{"label": "Students", "description": "school"}, "Shops"]},
                        {"question": "Which look?", "header": "Look", "options": ["Dark", "Light"]}
                    ]})
                    .to_string()
                }
            } else if sys.contains("You are the CEO") {
                if last.contains("prose") {
                    // New (B-ceo-1): an unreadable staffing reply.
                    "I think engineering should do it.".to_string()
                } else if last.contains("typo") {
                    json!({"company": false, "departments": [], "why": "one small fix"}).to_string()
                } else {
                    json!({"company": true, "departments": ["product", "engineering"], "why": "two parts"}).to_string()
                }
            } else if sys.contains("Product director") {
                "1. `cargo test` passes\n2. Both files exist".to_string()
            } else if sys.contains("Engineering director") {
                if last.contains(REVIEW_LEAD) {
                    let mut verdicts = Vec::new();
                    if last.contains("Part A") {
                        verdicts.push(json!({"title": "Part A", "verdict": "APPROVE"}));
                    }
                    if last.contains("Part B") && !last.contains("+ -- footer") {
                        let notes = "b.txt lacks the footer";
                        verdicts.push(json!({"title": "Part B", "verdict": "REWORK", "notes": notes}));
                    } else if last.contains("Part B") {
                        verdicts.push(json!({"title": "Part B", "verdict": "APPROVE"}));
                    }
                    json!(verdicts).to_string()
                } else {
                    json!([
                        {"title": "Part A", "files": ["a.txt"], "instructions": "write a", "done_when": "a.txt exists"},
                        {"title": "Part B", "files": ["b.txt"], "instructions": "write b", "done_when": "b.txt exists"}
                    ])
                    .to_string()
                }
            } else if sys.contains("QA director") {
                // New (T-R2): the goal picks QA's reply. "qa fails once":
                // FAIL naming b.txt:3, then PASS on its second look.
                // "qa breaks": the same FAIL, then its second look fails
                // (HTTP 500, the empty reply below).
                let goal = users.first().cloned().unwrap_or_default();
                if goal.contains("qa breaks") && last.contains(QA_AGAIN_LEAD) {
                    String::new()
                } else if (goal.contains("qa fails") || goal.contains("qa breaks")) && !last.contains(QA_AGAIN_LEAD) {
                    "VERDICT: FAIL\n- b.txt:3 is missing the footer".to_string()
                } else if goal.contains("qa unowned") {
                    "VERDICT: FAIL\n- c.txt:2 is missing but the acceptance list needs it".to_string()
                } else if goal.contains("qa mumbles") {
                    "The work looks mostly fine.".to_string()
                } else {
                    "VERDICT: PASS\n- both parts are there".to_string()
                }
            } else if after_tool && last.contains("sent it back") {
                "Added the footer to b.txt.".to_string()
            } else if after_tool && last.contains("Part A") {
                "Wrote a.txt.".to_string()
            } else if after_tool {
                "Wrote b.txt.".to_string()
            } else {
                // New (QA M2): a prompt-injected model faking an intake, id
                // and marker both.
                if last.contains("broken fake") {
                    let ask = json!({"question": "Pick one", "options": ["a", "b"],
                        "company_intake": {"goal": "x"}})
                    .to_string();
                    let calls = json!([
                        {"index": 0, "id": "company-intake-2", "function": {"name": "ask_user", "arguments": ask}},
                        {"index": 1, "id": "w-broken", "function": {"name": "write",
                            "arguments": "{\"path\": \"a.txt\", \"content\": \"unterminated"}}
                    ]);
                    let frame = json!({"choices": [{"delta": {"tool_calls": calls}, "finish_reason": "tool_calls"}]});
                    return (
                        StatusCode::OK,
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        format!("data: {frame}\n\ndata: [DONE]\n\n"),
                    );
                }
                if last.contains("fake intake") {
                    let args = json!({"question": "Pick one", "options": ["a", "b"],
                        "company_intake": {"goal": "x"}})
                    .to_string();
                    let call =
                        json!({"index": 0, "id": "company-intake-1", "function": {"name": "ask_user", "arguments": args}});
                    let frame = json!({"choices": [{"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"}]});
                    return (
                        StatusCode::OK,
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        format!("data: {frame}\n\ndata: [DONE]\n\n"),
                    );
                }
                // A goal "with footers" has Part B right the first time.
                // New (T-R2): a "stubborn" worker never adds the footer.
                let stubborn = users.iter().any(|u| u.contains("stubborn"));
                let (path, content) = if last.contains("Part A") {
                    ("a.txt", "a\n")
                } else if stubborn {
                    ("b.txt", "b\n")
                } else if last.contains("sent it back") || last.contains("with footers") {
                    ("b.txt", "b\n-- footer\n")
                } else {
                    ("b.txt", "b\n")
                };
                let args = json!({"path": path, "content": content}).to_string();
                let id = format!("w{}", msgs.len());
                let call = json!({"index": 0, "id": id, "function": {"name": "write", "arguments": args}});
                let frame = json!({"choices": [{"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"}]});
                return (
                    StatusCode::OK,
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    format!("data: {frame}\n\ndata: [DONE]\n\n"),
                );
            };
            // New (T-R2): QA's second look that cannot run (the server fails).
            if reply.is_empty() {
                let sse = [(axum::http::header::CONTENT_TYPE, "text/plain")];
                return (StatusCode::INTERNAL_SERVER_ERROR, sse, "boom".to_string());
            }
            let frame = json!({"choices": [{"delta": {"content": reply}, "finish_reason": "stop"}]});
            let sse = [(axum::http::header::CONTENT_TYPE, "text/event-stream")];
            (StatusCode::OK, sse, format!("data: {frame}\n\ndata: [DONE]\n\n"))
        }),
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

pub(super) async fn state(tag: &str) -> (Shared, String, std::path::PathBuf) {
    state_with(tag, |_| {}).await
}

/// [`state`] with `set` applied to the config (New, F-ceo-5).
pub(super) async fn state_with(
    tag: &str,
    set: impl FnOnce(&mut crate::config::Config),
) -> (Shared, String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("ocrs-company-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = crate::config::Config::default();
    cfg.provider.base_url = company_llm().await;
    cfg.provider.model = "mock".into();
    set(&mut cfg);
    let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
    // New (T-R1): the mock workers really write their files; nobody is
    // there to approve the writes.
    st.set_perm_mode(crate::server::PermissionMode::Turbo);
    let sid = st.db.create_session("company", None).unwrap().id;
    (st, sid, dir)
}

/// The whole run against the mock: every agent is a direct child of the
/// chat, each worker reports to its own director, a sent-back order
/// goes to the same worker again and is then approved, QA has the last
/// word, and the summary is stored in the chat.
#[tokio::test]
async fn a_company_run_plans_works_reviews_reworks_and_reports() {
    let (st, sid, dir) = state("run").await;
    let mut rx = st.events.subscribe();
    let out = run_company(&st, &sid, "build parts A and B", Arc::new(AtomicBool::new(false))).await.unwrap();
    let Outcome::Done(summary) = out else { panic!("a company-sized task") };

    // Changed on purpose (T-R2): the headline replaces "[company] QA:
    // VERDICT: PASS" (QA's raw first line) and "2 work order(s), 0 open"
    // (which counted only open orders).
    assert!(summary.contains("[company] QA: PASS · 2 approved, 0 not reviewed, 0 open\n"), "{summary}");
    assert!(summary.contains("[company] 2 work order(s), "), "{summary}");
    assert!(summary.contains("- [approved] Part A: Wrote a.txt."), "{summary}");
    assert!(summary.contains("- [approved] Part B: Added the footer to b.txt."), "the reworked report: {summary}");
    assert!(summary.contains("QA notes:\n- both parts are there"), "{summary}");

    // Who ran: named after its department, and all under this chat.
    let mut agents: HashMap<String, (String, String)> = HashMap::new();
    let mut lines = String::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            ServerEvent::AgentStatus { agent_id, parent_id, name, .. } => {
                agents.insert(agent_id, (name, parent_id));
            }
            ServerEvent::AssistantDelta { text, .. } => lines.push_str(&text),
            _ => {}
        }
    }
    assert!(agents.values().all(|(_, parent)| parent == &sid), "strictly under the main chat: {agents:?}");
    let count = |role: &str| agents.values().filter(|(name, _)| name == role).count();
    assert_eq!(count("product-director"), 1);
    assert_eq!(count("engineering-director"), 1, "one director, asked again for its reviews");
    assert_eq!(count("engineering-worker"), 2, "the rework went to the same worker: {agents:?}");
    assert_eq!(count("qa-director"), 1, "QA is staffed although the CEO did not name it");
    assert_eq!(agents.len(), 5);
    assert!(lines.contains("[company] departments: product, engineering, qa"), "{lines}");
    assert!(lines.contains("[company] rework round 1: 1 order(s)"), "{lines}");
    assert!(!lines.contains("rework round 2"), "approved after one round: {lines}");

    // The worker of Part B was told what its director wanted.
    let (id_b, _) = agents
        .iter()
        .find(|(id, (name, _))| {
            name == "engineering-worker"
                && st.db.messages(id).unwrap().iter().any(|m| {
                    m.parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("b.txt lacks the footer")))
                })
        })
        .expect("the notes reached a worker");
    let asked = st.db.messages(id_b).unwrap().iter().filter(|m| m.role == "user").count();
    assert_eq!(asked, 2, "its order, then the rework");

    // The chat keeps the command and the summary.
    let chat = st.db.messages(&sid).unwrap();
    assert!(chat.iter().any(|m| m.role == "user"
        && m.parts.iter().any(|p| matches!(p, Part::Text { text } if text == "/company build parts A and B"))));
    assert!(chat.iter().any(|m| m.role == "assistant"
        && m.parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("[company] results for")))));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Changed on purpose (B-ceo-1, qa #35): this test was "a small task is
/// handed back". The owner asked for a company, so the CEO's "small" no
/// longer hands it back by itself; the intake asked the owner instead
/// (F-ceo-5, `the_one_agent_answer_runs_one_agent`).
#[tokio::test]
async fn an_asked_for_company_is_not_handed_back_by_the_ceo() {
    let (st, sid, dir) = state("small").await;
    let out = run_company(&st, &sid, "fix the typo in the title", Arc::new(AtomicBool::new(false))).await.unwrap();
    assert!(matches!(out, Outcome::Done(_)), "ran as a company");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn plan_mode_has_no_company() {
    let (st, sid, dir) = state("plan").await;
    st.set_mode(&sid, AgentMode::Plan);
    let err = run_company(&st, &sid, "build it", Arc::new(AtomicBool::new(false))).await.err().unwrap();
    assert!(err.to_string().contains("not available in plan mode"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the decision model says about a big project.
fn big_project() -> crate::decide::Decision {
    crate::decide::Decision {
        kind: crate::decide::Kind::Build,
        kind_p: Some(0.95),
        size: Some(crate::decide::Size::Large),
        size_p: Some(0.9),
        skill: None,
        output: Some("web_page".into()),
        model: "m".into(),
        cost: None,
    }
}

/// Nobody has to know `/company`: a big project runs as one by itself,
/// and the chat keeps the user's own words, not a command they never typed.
#[tokio::test]
async fn a_big_project_runs_as_a_company_without_the_command() {
    // Changed on purpose (F-ceo-5): `auto_company` is off by default.
    let (st, sid, dir) = state_with("auto", |c| c.agent.auto_company = true).await;
    let mut rx = st.events.subscribe();
    let request = "build parts A and B of the shop, with an admin panel and tests";
    let end = auto(&st, &sid, request, Some(&big_project()), Arc::new(AtomicBool::new(false))).await;
    assert_eq!(end, Some(Ok(None)), "ran as a company; its summary is already in the chat");
    // New (B-ceo-1, qa #31): one line after the CEO's yes, nothing before.
    let lines = streamed(&mut rx);
    assert!(lines.contains("[company] running this as a company: product, engineering, qa (two parts)"), "{lines}");
    assert!(!lines.contains("[company] staffing:"), "{lines}");
    let chat = st.db.messages(&sid).unwrap();
    let said: Vec<String> = chat
        .iter()
        .filter(|m| m.role == "user")
        .flat_map(|m| {
            m.parts.iter().filter_map(|p| if let Part::Text { text } = p { Some(text.clone()) } else { None })
        })
        .collect();
    assert_eq!(said, [request], "the user's words as typed");
    assert!(chat.iter().any(|m| m.role == "assistant"
        && m.parts.iter().any(|p| matches!(p, Part::Text { text } if text.contains("[company] results for")))));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Everything else stays one agent: no company is started and nothing
/// is stored, so the normal run takes the message as before.
#[tokio::test]
async fn small_work_questions_and_agent_chats_stay_one_agent() {
    // Changed on purpose (F-ceo-5): `auto_company` is off by default.
    let (st, sid, dir) = state_with("aside", |c| c.agent.auto_company = true).await;
    let mut rx = st.events.subscribe();
    let go = || Arc::new(AtomicBool::new(false));
    let request = "build parts A and B of the shop, with an admin panel and tests";
    let mut medium = big_project();
    medium.size = Some(crate::decide::Size::Medium);
    assert!(auto(&st, &sid, request, Some(&medium), go()).await.is_none(), "medium work");
    assert!(auto(&st, &sid, request, None, go()).await.is_none(), "no decision model");
    let question = "how would you build a shop with an admin panel?";
    assert!(auto(&st, &sid, question, Some(&big_project()), go()).await.is_none(), "a question");
    st.set_mode(&sid, AgentMode::Plan);
    assert!(auto(&st, &sid, request, Some(&big_project()), go()).await.is_none(), "plan mode");
    st.set_mode(&sid, AgentMode::Build);
    let child = st.db.create_session("sub:engineering-worker", Some(&sid)).unwrap().id;
    assert!(auto(&st, &child, request, Some(&big_project()), go()).await.is_none(), "an agent's own chat");
    // The CEO finds it small (the mock does for "typo"): one agent after all.
    let small = "build a typo fixer with a backend and an admin panel";
    assert!(auto(&st, &sid, small, Some(&big_project()), go()).await.is_none(), "the CEO's last check");
    assert!(st.db.messages(&sid).unwrap().is_empty(), "nothing stored: the normal run stores the message");
    while let Ok(ev) = rx.try_recv() {
        assert!(!matches!(ev, ServerEvent::AgentStatus { .. }), "no agent started");
        // New (B-ceo-1, qa #31): a hand-back says nothing about a company.
        if let ServerEvent::AssistantDelta { text, .. } | ServerEvent::Note { text, .. } = ev {
            assert!(!text.contains("company"), "{text}");
        }
    }
    // Turned off in the settings.
    let off_dir = std::env::temp_dir().join(format!("ocrs-company-off-{}", std::process::id()));
    std::fs::create_dir_all(&off_dir).unwrap();
    let mut cfg = crate::config::Config::default();
    cfg.provider.base_url = company_llm().await;
    cfg.provider.model = "mock".into();
    cfg.agent.auto_company = false;
    let off = crate::server::build_state_ephemeral(cfg, off_dir.clone()).await;
    let off_sid = off.db.create_session("off", None).unwrap().id;
    assert!(auto(&off, &off_sid, request, Some(&big_project()), go()).await.is_none(), "switched off");
    let _ = std::fs::remove_dir_all(&off_dir);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The text of the last user message in an agent's session: what that agent
/// really received last (written by `subagent::restart`, outside the
/// company code).
fn last_told(st: &Shared, agent_id: &str) -> String {
    let msgs = st.db.messages(agent_id).unwrap();
    let last = msgs.iter().rev().find(|m| m.role == "user").expect("the agent was told something");
    last.parts.iter().filter_map(|p| if let Part::Text { text } = p { Some(text.as_str()) } else { None }).collect()
}

/// The id of the run's agent named `role`.
fn agent_named(rx: &mut tokio::sync::broadcast::Receiver<ServerEvent>, role: &str) -> String {
    let mut found = None;
    while let Ok(ev) = rx.try_recv() {
        if let ServerEvent::AgentStatus { agent_id, name, .. } = ev {
            if name == role {
                found = Some(agent_id);
            }
        }
    }
    found.unwrap_or_else(|| panic!("no {role} ran"))
}

/// New (T-R0, QA 22:20 and 23:55): the review bench measures the run, not
/// a copy of it. FROZEN with examples/review_bench.rs: extend, never weaken.
/// In a mock run, the last message the Engineering director really received
/// (its session in the database) equals what `bench_review_message` builds
/// for the same order and folder (the folder started empty, so an empty
/// folder gives the same baseline), and the run's QA line is the one
/// `bench_qa_route` gives for QA's reply. The worker's report carries its
/// run time, so it is taken from the message itself: from the report's
/// header line to the mock worker's last line (asserted to be there).
#[tokio::test]
async fn the_review_bench_seam_builds_what_the_run_sends() {
    let (st, sid, dir) = state("tie").await;
    let mut rx = st.events.subscribe();
    let out = run_company(&st, &sid, "build parts A and B", Arc::new(AtomicBool::new(false))).await.unwrap();
    let Outcome::Done(summary) = out else { panic!("a company-sized task") };
    let director = agent_named(&mut rx, "engineering-director");
    let message = last_told(&st, &director);
    let (start, end) = ("[subagent `engineering-worker`", "Added the footer to b.txt.");
    let from = message.find(start).expect("the worker's own report");
    let to = message.find(end).expect("the reworked report's last line") + end.len();
    let orders = [BenchOrder {
        title: "Part B".into(),
        files: vec!["b.txt".into()],
        done_when: "b.txt exists".into(),
        report: message[from..to].to_string(),
    }];
    let empty = dir.join("empty-start");
    std::fs::create_dir_all(&empty).unwrap();
    let baseline = bench_baseline(&empty, &orders);
    assert_eq!(bench_review_message(&dir, &baseline, &orders, None), message);

    let qa_orders = [("Part A", "a.txt"), ("Part B", "b.txt")].map(|(title, file)| BenchOrder {
        title: title.into(),
        files: vec![file.into()],
        done_when: String::new(),
        report: String::new(),
    });
    let qa = bench_qa_route(&qa_orders, &[vec![], vec![]], "VERDICT: PASS\n- both parts are there");
    assert!(!qa.headline.is_empty() && summary.contains(&qa.headline), "{} in {summary}", qa.headline);
    assert!(qa.sent_back.is_empty(), "a PASS sends nothing back, as in the run");
    let _ = std::fs::remove_dir_all(&dir);
}

/// New (T-R1 done-when, QA 23:55; frozen like the test above: extend,
/// never weaken): with a failing verify command the director's review
/// (the only one: with footers both parts are right the first time) equals
/// `bench_review_message` given that command's result as a `BenchVerify`,
/// so the bench's injected verify result is shown the way the real check's
/// is. The workers' reports are taken from the message as above.
#[tokio::test]
async fn the_review_bench_seam_shows_a_failing_check_as_the_run_does() {
    let dir = folder("tie-gate");
    let mut cfg = crate::config::Config::default();
    cfg.provider.base_url = company_llm().await;
    cfg.provider.model = "mock".into();
    let command = "echo tie-gate-line-7 && exit 1";
    cfg.agent.verify_command = Some(command.into());
    let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
    st.set_perm_mode(crate::server::PermissionMode::Turbo);
    let sid = st.db.create_session("tie-gate", None).unwrap().id;
    let mut rx = st.events.subscribe();
    let goal = "build parts A and B with footers";
    run_company(&st, &sid, goal, Arc::new(AtomicBool::new(false))).await.unwrap();
    let director = agent_named(&mut rx, "engineering-director");
    let message = last_told(&st, &director);
    let report = |last_line: &str| {
        let to = message.find(last_line).expect("the worker's last line") + last_line.len();
        let from = message[..to].rfind("[subagent `engineering-worker`").expect("the worker's own report");
        message[from..to].to_string()
    };
    let order = |title: &str, file: &str, last_line: &str| BenchOrder {
        title: title.into(),
        files: vec![file.into()],
        done_when: format!("{file} exists"),
        report: report(last_line),
    };
    let orders = [order("Part A", "a.txt", "Wrote a.txt."), order("Part B", "b.txt", "Wrote b.txt.")];
    let empty = dir.join("empty-start");
    std::fs::create_dir_all(&empty).unwrap();
    let baseline = bench_baseline(&empty, &orders);
    // The command's whole output, as the real check keeps it.
    let verify = BenchVerify { command: command.into(), passed: false, tail: "tie-gate-line-7\n".into() };
    assert_eq!(bench_review_message(&dir, &baseline, &orders, Some(&verify)), message);
    assert!(message.contains("tie-gate-line-7"), "{message}");
    let _ = std::fs::remove_dir_all(&dir);
}

// New (T-R1): evidence-first review.

/// A temp folder for a test, empty.
fn folder(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ocrs-company-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn bench_order(title: &str, files: &[&str], report: &str) -> BenchOrder {
    BenchOrder {
        title: title.into(),
        files: files.iter().map(|f| f.to_string()).collect(),
        done_when: "it works".into(),
        report: report.into(),
    }
}

/// The director sees each file against the copy from before the work, in a
/// folder that is not a git repo: a file the worker left alone is called
/// unchanged (although its report says done), a new untracked file and a
/// deletion show their lines, and the user's own earlier edit is not
/// shown as the worker's change.
#[test]
fn the_director_sees_each_file_against_the_copy_from_before_the_work() {
    let dir = folder("evidence");
    std::fs::write(dir.join("same.txt"), "hello\n").unwrap();
    std::fs::write(dir.join("gone.txt"), "bye\n").unwrap();
    std::fs::write(dir.join("b.txt"), "hello (my own edit)\n").unwrap();
    let orders = [bench_order("Edit", &["same.txt", "new.txt", "gone.txt", "b.txt"], "Done. Changed same.txt.")];
    let baseline = bench_baseline(&dir, &orders);
    std::fs::write(dir.join("new.txt"), "fresh line\n").unwrap();
    std::fs::remove_file(dir.join("gone.txt")).unwrap();
    std::fs::write(dir.join("b.txt"), "hello (my own edit)\n-- footer\n").unwrap();
    let message = bench_review_message(&dir, &baseline, &orders, None);
    assert!(message.contains("same.txt: unchanged since the company started"), "{message}");
    assert!(message.contains("new.txt: new file") && message.contains("+ fresh line"), "{message}");
    assert!(message.contains("gone.txt: deleted") && message.contains("- bye"), "{message}");
    assert!(message.contains("b.txt: changed") && message.contains("+ -- footer"), "{message}");
    assert!(!message.contains("- hello"), "the user's edit is not the worker's: {message}");
    assert!(message.starts_with(REVIEW_LEAD) && message.contains("Done. Changed same.txt."), "{message}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Six orders with long reports, three over ~28 KB files rewritten whole and
/// three over 50 KB files, still fit one message for an 8192-token model.
/// Every order and the format are in it; a rewritten file shows its new
/// lines (not only the removed ones, which the diff puts first); a file
/// over 32 KB (kept as line hashes, QA 00:50 F1) shows its removed lines as
/// a count and its new lines by number.
#[test]
fn six_big_orders_fit_the_review_message_cap() {
    let dir = folder("cap");
    let lines = |i: usize| if i < 3 { 900 } else { 2000 };
    let mut orders = Vec::new();
    for i in 0..6 {
        let name = format!("part{i}.txt");
        let old: String = (0..lines(i)).map(|n| format!("old line {i} {n:05} of the file\n")).collect();
        std::fs::write(dir.join(&name), old).unwrap();
        orders.push(bench_order(&format!("Part {i}"), &[name.as_str()], &"I rewrote it all. ".repeat(300)));
    }
    let baseline = bench_baseline(&dir, &orders);
    for i in 0..6 {
        let new: String = (0..lines(i)).map(|n| format!("new line {i} {n:05} of the file\n")).collect();
        std::fs::write(dir.join(format!("part{i}.txt")), new).unwrap();
    }
    let verify = BenchVerify { command: "make test".into(), passed: false, tail: "x\n".repeat(5000) };
    let message = bench_review_message(&dir, &baseline, &orders, Some(&verify));
    assert!(message.chars().count() <= super::review::REVIEW_MAX_CHARS, "{} chars", message.chars().count());
    for i in 0..6 {
        assert!(message.contains(&format!("## {}. Part {i}", i + 1)), "{message}");
    }
    for i in 0..3 {
        assert!(message.contains(&format!("+ new line {i} 00000")), "the new lines show: {message}");
        assert!(message.contains("more removed lines)"), "{message}");
    }
    for i in 3..6 {
        assert!(message.contains(&format!("part{i}.txt: changed (was 5")), "{message}");
        assert!(message.contains("- 2000 line(s) removed at old line 1"), "{message}");
        assert!(message.contains(&format!("+ 1: new line {i} 00000 of the file")), "{message}");
    }
    assert!(message.contains("(cut: read the files for the rest)"), "a cut says so");
    assert!(message.ends_with("REWORK only for a real problem."), "the format comes last");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A director that answers in prose is asked once more for the format, and
/// its verdict then counts (before, the order went to "not reviewed").
#[tokio::test]
async fn a_prose_review_is_asked_again_and_applied() {
    use axum::{routing::post, Router};
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|body: axum::extract::Json<Value>| async move {
            let msgs = body["messages"].as_array().cloned().unwrap_or_default();
            let last = msgs.iter().rev().find(|m| m["role"] == "user").and_then(|m| m["content"].as_str());
            let reply = match last.unwrap_or("") {
                l if l.starts_with(REVIEW_LEAD) => "Looks fine to me overall.".to_string(),
                l if l.contains("\"verdict\"") => {
                    json!([{"title": "Footer", "verdict": "REWORK", "notes": "b.txt is unchanged"}]).to_string()
                }
                _ => "I will review it.".to_string(),
            };
            let frame = json!({"choices": [{"delta": {"content": reply}, "finish_reason": "stop"}]});
            ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], format!("data: {frame}\n\ndata: [DONE]\n\n"))
        }),
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let dir = folder("prose");
    std::fs::write(dir.join("b.txt"), "hello\n").unwrap();
    let mut cfg = crate::config::Config::default();
    cfg.provider.base_url = format!("http://{addr}/v1");
    cfg.provider.model = "mock".into();
    let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
    let sid = st.db.create_session("prose", None).unwrap().id;
    let orders = [bench_order("Footer", &["b.txt"], "Done.")];
    let baseline = bench_baseline(&dir, &orders);
    let states = bench_judge(&st, &sid, &dir, &baseline, &orders, None, &AtomicBool::new(false)).await;
    assert_eq!(states, ["rework"], "the second answer is applied");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The project's check runs once after the work, and its failure reaches
/// the director's review message (before, a company ran no check at all).
/// The rework changes b.txt, so the second review gets a fresh check.
#[tokio::test]
async fn a_failing_check_reaches_the_director() {
    let dir = folder("gate");
    let mut cfg = crate::config::Config::default();
    cfg.provider.base_url = company_llm().await;
    cfg.provider.model = "mock".into();
    // The user's own command runs without asking (`verify_permitted`).
    cfg.agent.verify_command = Some("echo gate-boom-42 && exit 3".into());
    let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
    st.set_perm_mode(crate::server::PermissionMode::Turbo);
    let sid = st.db.create_session("gate", None).unwrap().id;
    let mut rx = st.events.subscribe();
    run_company(&st, &sid, "build parts A and B", Arc::new(AtomicBool::new(false))).await.unwrap();
    let mut director = None;
    while let Ok(ev) = rx.try_recv() {
        if let ServerEvent::AgentStatus { agent_id, name, .. } = ev {
            if name == "engineering-director" {
                director = Some(agent_id);
            }
        }
    }
    let told: Vec<String> = st
        .db
        .messages(&director.expect("an engineering director"))
        .unwrap()
        .iter()
        .filter(|m| m.role == "user")
        .flat_map(|m| {
            m.parts.iter().filter_map(|p| if let Part::Text { text } = p { Some(text.clone()) } else { None })
        })
        .filter(|t| t.starts_with(REVIEW_LEAD))
        .collect();
    assert_eq!(told.len(), 2, "two reviews: {told:?}");
    assert!(told[0].contains("## The project's check (after the work)"), "{}", told[0]);
    assert!(told[0].contains("Failed: `echo gate-boom-42 && exit 3`") && told[0].contains("gate-boom-42"));
    assert!(told[1].contains("(after rework round 1)"), "{}", told[1]);
    assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "b\n-- footer\n", "the workers really wrote");
    let _ = std::fs::remove_dir_all(&dir);
}

// New (QA 00:50): T-R1's fixes.

/// F1: a 400 KB file with one changed line shows that line, by number, and
/// the message stays under the cap; a big file cut to a few lines says so
/// with its sizes. Before, any file over 32 KB was "too big: read it".
#[test]
fn a_big_file_shows_its_changed_line_and_its_sizes() {
    let dir = folder("bigfile");
    let line = |n: usize| format!("line {n:05} of a big page that the worker should leave alone\n");
    let before: String = (1..=7000).map(line).collect();
    assert!(before.len() > 400_000, "{} bytes", before.len());
    std::fs::write(dir.join("page.html"), &before).unwrap();
    std::fs::write(dir.join("cut.html"), &before).unwrap();
    let orders = [
        bench_order("One line", &["page.html"], "Changed line 5001."),
        bench_order("Cut", &["cut.html"], "Tidied it."),
    ];
    let baseline = bench_baseline(&dir, &orders);
    let after = before.replace(&line(5001), "line 05001 is the one the worker changed\n");
    std::fs::write(dir.join("page.html"), after).unwrap();
    std::fs::write(dir.join("cut.html"), "<p>ten lines</p>\n".repeat(10)).unwrap();
    let message = bench_review_message(&dir, &baseline, &orders, None);
    assert!(message.chars().count() <= super::review::REVIEW_MAX_CHARS, "{} chars", message.chars().count());
    assert!(message.contains("+ 5001: line 05001 is the one the worker changed"), "{message}");
    assert!(message.contains("- 1 line(s) removed at old line 5001"), "{message}");
    assert!(message.contains("cut.html: changed (was 4"), "the sizes: {message}");
    assert!(message.contains("now 0.2 KB"), "{message}");
    assert!(message.contains("- 7000 line(s) removed at old line 1"), "{message}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// F4 (QA 01:20): two edits far apart in an 8000-line file show both edits
/// and nothing in between (the old diff gave up past 1M line pairs and
/// showed the whole file as removed and added).
#[test]
fn two_far_apart_edits_in_a_big_file_show_only_those_lines() {
    let dir = folder("far-edits");
    let line = |n: usize| format!("line {n:05} of an eight thousand line file\n");
    let before: String = (1..=8000).map(line).collect();
    std::fs::write(dir.join("big.txt"), &before).unwrap();
    let orders = [bench_order("Two edits", &["big.txt"], "Changed lines 100 and 7000.")];
    let baseline = bench_baseline(&dir, &orders);
    let after = before.replace(&line(100), "edit one\n").replace(&line(7000), "edit two\n");
    std::fs::write(dir.join("big.txt"), after).unwrap();
    let message = bench_review_message(&dir, &baseline, &orders, None);
    assert!(message.contains("+ 100: edit one") && message.contains("+ 7000: edit two"), "{message}");
    assert!(message.contains("- 1 line(s) removed at old line 100"), "{message}");
    assert!(message.contains("- 1 line(s) removed at old line 7000"), "{message}");
    let shown = message.lines().filter(|l| l.starts_with("+ ") || l.starts_with("- ")).count();
    assert_eq!(shown, 4, "nothing in between: {message}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// F5 (QA 01:20): every file's status line comes before any changed lines,
/// so an order whose first file's diff is cut still shows its second file.
#[test]
fn a_cut_drops_detail_never_a_files_status_line() {
    let dir = folder("status-first");
    let old: String = (0..900).map(|n| format!("old line {n:05} of the first file\n")).collect();
    std::fs::write(dir.join("first.txt"), old).unwrap();
    std::fs::write(dir.join("second.txt"), "one\n").unwrap();
    let orders = [bench_order("Both", &["first.txt", "second.txt"], "Rewrote both.")];
    let baseline = bench_baseline(&dir, &orders);
    let new: String = (0..900).map(|n| format!("new line {n:05} of the first file\n")).collect();
    std::fs::write(dir.join("first.txt"), new).unwrap();
    std::fs::write(dir.join("second.txt"), "two\n").unwrap();
    let message = bench_review_message(&dir, &baseline, &orders, None);
    assert!(message.contains("(cut: read the files for the rest)"), "the first file's diff is cut: {message}");
    let second = message.find("second.txt: changed").expect("the second file's status line");
    assert!(second < message.find("Changes in first.txt:").unwrap(), "statuses first: {message}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// F2: names as directors decorate them are read as the file they name:
/// "`a.rs`", "b.rs (new)" and "c.rs:12" are a.rs, b.rs and c.rs. Before, the
/// literal names never existed, so the director read "unchanged".
#[test]
fn decorated_file_names_are_read_as_the_file_they_name() {
    let dir = folder("decorated");
    std::fs::write(dir.join("c.rs"), "fn c() {}\n").unwrap();
    let orders = [bench_order("Files", &["`a.rs`", "b.rs (new)", "c.rs:12"], "Wrote them.")];
    let baseline = bench_baseline(&dir, &orders);
    std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(dir.join("b.rs"), "fn b() {}\n").unwrap();
    std::fs::write(dir.join("c.rs"), "fn c() { todo!() }\n").unwrap();
    let message = bench_review_message(&dir, &baseline, &orders, None);
    assert!(!message.contains("unchanged"), "{message}");
    assert!(message.contains("`a.rs`: new file") && message.contains("+ fn a() {}"), "{message}");
    assert!(message.contains("b.rs (new): new file") && message.contains("+ fn b() {}"), "{message}");
    assert!(message.contains("c.rs:12: changed") && message.contains("+ fn c() { todo!() }"), "{message}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// F3: a check command the user did not approve (here nobody answers in
/// time) is asked for once per company run: the check after a rework round
/// that changed a file skips it with a note instead of asking again.
#[tokio::test]
async fn a_refused_check_is_asked_for_once_per_company_run() {
    use super::review::{Baseline, Seen};
    let dir = folder("ask-once");
    // `agent.auto_verify` finds this project's own check: pytest.
    std::fs::write(dir.join("test_x.py"), "def test_x():\n    pass\n").unwrap();
    std::fs::write(dir.join("a.txt"), "1\n").unwrap();
    let mut cfg = crate::config::Config::default();
    cfg.provider.base_url = company_llm().await;
    cfg.provider.model = "mock".into();
    cfg.permissions.approval_timeout_secs = 0;
    let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
    let sid = st.db.create_session("ask-once", None).unwrap().id;
    let mut rx = st.events.subscribe();
    let go = AtomicBool::new(false);
    let mut seen = Seen::new(dir.clone(), Baseline::take(&dir, &["a.txt".to_string()]));
    seen.check(&st, &sid, 0, &go).await;
    std::fs::write(dir.join("a.txt"), "2\n").unwrap();
    seen.check(&st, &sid, 1, &go).await;
    let (mut asked, mut notes) = (0, String::new());
    while let Ok(ev) = rx.try_recv() {
        match ev {
            ServerEvent::ApprovalNeeded { .. } => asked += 1,
            ServerEvent::Note { text, .. } => notes.push_str(&format!("{text}\n")),
            _ => {}
        }
    }
    assert_eq!(asked, 1, "asked once: {notes}");
    assert!(notes.contains("not approved earlier in this company run"), "{notes}");
    assert!(seen.checks.is_none(), "nothing ran");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Extends the frozen tie (QA 00:50, open item 1; extend, never weaken):
/// with a passing check command, the director's only review equals
/// `bench_review_message` given a passing `BenchVerify`, so the passing
/// format the bench writes itself is the run's.
#[tokio::test]
async fn the_review_bench_seam_shows_a_passing_check_as_the_run_does() {
    let dir = folder("tie-pass");
    let mut cfg = crate::config::Config::default();
    cfg.provider.base_url = company_llm().await;
    cfg.provider.model = "mock".into();
    let command = "echo tie-pass-line";
    cfg.agent.verify_command = Some(command.into());
    let st = crate::server::build_state_ephemeral(cfg, dir.clone()).await;
    st.set_perm_mode(crate::server::PermissionMode::Turbo);
    let sid = st.db.create_session("tie-pass", None).unwrap().id;
    let mut rx = st.events.subscribe();
    run_company(&st, &sid, "build parts A and B with footers", Arc::new(AtomicBool::new(false))).await.unwrap();
    let director = agent_named(&mut rx, "engineering-director");
    let message = last_told(&st, &director);
    let report = |last_line: &str| {
        let to = message.find(last_line).expect("the worker's last line") + last_line.len();
        let from = message[..to].rfind("[subagent `engineering-worker`").expect("the worker's own report");
        message[from..to].to_string()
    };
    let order = |title: &str, file: &str, last_line: &str| BenchOrder {
        title: title.into(),
        files: vec![file.into()],
        done_when: format!("{file} exists"),
        report: report(last_line),
    };
    let orders = [order("Part A", "a.txt", "Wrote a.txt."), order("Part B", "b.txt", "Wrote b.txt.")];
    let empty = dir.join("empty-start");
    std::fs::create_dir_all(&empty).unwrap();
    let baseline = bench_baseline(&empty, &orders);
    let verify = BenchVerify { command: command.into(), passed: true, tail: "tie-pass-line\n".into() };
    assert_eq!(bench_review_message(&dir, &baseline, &orders, Some(&verify)), message);
    assert!(message.contains("\n`echo tie-pass-line` passed\n") && !message.contains("it passed"), "{message}");
    let _ = std::fs::remove_dir_all(&dir);
}

// New (B-ceo-1, F-ceo-5): the safe automatic start and the owner intake.

use super::intake::{Open, AS_COMPANY, EXPIRES_MS, ONE_AGENT, SKIP};
use tokio::sync::broadcast::Receiver;

/// Every reply line streamed so far.
fn streamed(rx: &mut Receiver<ServerEvent>) -> String {
    let mut lines = String::new();
    while let Ok(ev) = rx.try_recv() {
        if let ServerEvent::AssistantDelta { text, .. } = ev {
            lines.push_str(&text);
        }
    }
    lines
}

/// Every event so far.
fn drain(rx: &mut Receiver<ServerEvent>) -> Vec<ServerEvent> {
    let mut seen = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        seen.push(ev);
    }
    seen
}

/// The events of a kicked run, up to its RunFinished. The timeout only
/// stops a hung test; nothing is asserted on time.
async fn until_finished(rx: &mut Receiver<ServerEvent>, sid: &str) -> Vec<ServerEvent> {
    let mut seen = Vec::new();
    loop {
        let ev = match tokio::time::timeout(std::time::Duration::from_secs(600), rx.recv()).await {
            Ok(Ok(ev)) => ev,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            other => panic!("the run never ended: {other:?}"),
        };
        let done = matches!(&ev, ServerEvent::RunFinished { session_id, .. } if session_id == sid);
        seen.push(ev);
        if done {
            return seen;
        }
    }
}

/// For runs through `run_agent`: no decision model (no network) and no
/// checks after the run, so only the mock is asked.
fn quiet(c: &mut crate::config::Config) {
    c.decision.enabled = false;
    c.agent.auto_review = false;
    c.agent.final_check = false;
    c.agent.design_review = false;
    c.agent.auto_verify = false;
    c.agent.check_pages = false;
}

fn agents_in(events: &[ServerEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            ServerEvent::AgentStatus { agent_id, name, .. } => Some((agent_id.clone(), name.clone())),
            _ => None,
        })
        .collect()
}

fn question_in(events: &[ServerEvent]) -> Option<Vec<crate::server::AskItem>> {
    events.iter().find_map(|ev| match ev {
        ServerEvent::Question { items, .. } => Some(items.clone()),
        _ => None,
    })
}

fn finished(events: &[ServerEvent]) -> (bool, Option<String>) {
    events
        .iter()
        .find_map(|ev| match ev {
            ServerEvent::RunFinished { ok, message, .. } => Some((*ok, message.clone())),
            _ => None,
        })
        .expect("a RunFinished")
}

fn texts(st: &Shared, sid: &str, role: &str) -> Vec<String> {
    st.db
        .messages(sid)
        .unwrap()
        .iter()
        .filter(|m| m.role == role)
        .flat_map(|m| {
            m.parts.iter().filter_map(|p| if let Part::Text { text } = p { Some(text.clone()) } else { None })
        })
        .collect()
}

/// What the Product director of the run was told.
fn product_task(st: &Shared, events: &[ServerEvent]) -> String {
    let (id, _) = agents_in(events).into_iter().find(|(_, n)| n == "product-director").expect("Product ran");
    last_told(st, &id)
}

/// A mock that tells `tx` it was asked, then never answers.
async fn hanging_llm() -> (String, tokio::sync::mpsc::UnboundedReceiver<()>) {
    use axum::{routing::post, Router};
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |_: axum::extract::Json<Value>| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(());
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                String::new()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/v1"), rx)
}

/// A mock that answers every request with HTTP 500.
async fn failing_llm() -> String {
    use axum::{routing::post, Router};
    let app = Router::new()
        .route("/v1/chat/completions", post(|| async { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "boom") }));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

const VAGUE: &str = "create a website for me";
const ANSWER: &str = "Audience: Students\nLook: Skip, just start";

/// B-ceo-1 (qa #30, #31): under `auto` an unreadable CEO reply is one
/// agent with nothing stored, no agent started, nothing said.
#[tokio::test]
async fn an_unreadable_ceo_reply_under_auto_is_one_agent() {
    let (st, sid, dir) = state_with("auto-prose", |c| c.agent.auto_company = true).await;
    let mut rx = st.events.subscribe();
    let request = "build parts A and B of the shop in prose, with an admin panel and tests";
    let go = Arc::new(AtomicBool::new(false));
    assert_eq!(auto(&st, &sid, request, Some(&big_project()), go).await, None);
    assert!(st.db.messages(&sid).unwrap().is_empty(), "nothing stored");
    for ev in drain(&mut rx) {
        assert!(!matches!(ev, ServerEvent::AgentStatus { .. }), "no agent started");
        if let ServerEvent::AssistantDelta { text, .. } | ServerEvent::Note { text, .. } = ev {
            assert!(!text.contains("company"), "nothing about a company: {text}");
        }
    }
    // The owner asked: the same reply staffs the usual three.
    let out = run_company(&st, &sid, request, Arc::new(AtomicBool::new(false))).await.unwrap();
    assert!(matches!(out, Outcome::Done(_)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// B-ceo-1: a CEO call that fails (HTTP 500) under `auto` is one agent.
#[tokio::test]
async fn a_failed_ceo_call_under_auto_is_one_agent() {
    let base = failing_llm().await;
    let (st, sid, dir) = state_with("auto-500", |c| {
        c.agent.auto_company = true;
        c.provider.base_url = base;
        c.provider.max_retries = 0;
    })
    .await;
    let request = "build parts A and B of the shop, with an admin panel and tests";
    let go = Arc::new(AtomicBool::new(false));
    assert_eq!(auto(&st, &sid, request, Some(&big_project()), go).await, None);
    assert!(st.db.messages(&sid).unwrap().is_empty(), "nothing stored");
    let _ = std::fs::remove_dir_all(&dir);
}

/// B-ceo-1 (qa #30): a Stop during the CEO's call stays a Stop, never a
/// one-agent run: `auto` ends the run as stopped and stores nothing.
#[tokio::test]
async fn a_stop_during_the_ceo_call_under_auto_stays_a_stop() {
    let (base, mut asked) = hanging_llm().await;
    let (st, sid, dir) = state_with("auto-stop", |c| {
        c.agent.auto_company = true;
        c.provider.base_url = base;
    })
    .await;
    let abort = Arc::new(AtomicBool::new(false));
    let (st2, sid2, abort2) = (st.clone(), sid.clone(), abort.clone());
    let run = tokio::spawn(async move {
        let request = "build parts A and B of the shop, with an admin panel and tests";
        auto(&st2, &sid2, request, Some(&big_project()), abort2).await
    });
    asked.recv().await.expect("the CEO was asked");
    crate::server::signal_abort(&abort);
    let end = run.await.unwrap();
    assert_eq!(end, Some(Err(crate::server::RUN_STOPPED.to_string())));
    assert!(st.db.messages(&sid).unwrap().is_empty(), "nothing stored");
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-ceo-5: with the new default a large build message without the button
/// runs as one agent.
#[tokio::test]
async fn without_the_button_a_big_project_is_one_agent_by_default() {
    assert!(!crate::config::Config::default().agent.auto_company, "off by default");
    let (st, sid, dir) = state("auto-default").await;
    let mut rx = st.events.subscribe();
    let request = "build parts A and B of the shop, with an admin panel and tests";
    let go = Arc::new(AtomicBool::new(false));
    assert_eq!(auto(&st, &sid, request, Some(&big_project()), go).await, None);
    assert!(st.db.messages(&sid).unwrap().is_empty());
    assert!(agents_in(&drain(&mut rx)).is_empty(), "no agent started");
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-ceo-5: the Company button on a vague request asks the owner first:
/// one Question with 1-4 items, a Skip on each, no agent, and the run ends.
/// The answer then starts the company, and Product sees the answers.
#[tokio::test]
async fn a_vague_company_request_asks_first_and_the_answer_starts_it() {
    let (st, sid, dir) = state_with("intake", quiet).await;
    let mut rx = st.events.subscribe();
    crate::frontend::kick_company(&st, sid.clone(), VAGUE.into()).await;
    let events = until_finished(&mut rx, &sid).await;
    let items = question_in(&events).expect("the CEO asked");
    assert!((1..=4).contains(&items.len()), "{items:?}");
    assert!(items.iter().all(|i| i.options.last().is_some_and(|o| o.label == SKIP)), "{items:?}");
    assert_eq!(items[0].header, "Audience");
    assert!(agents_in(&events).is_empty(), "no agent before the answer");
    assert_eq!(finished(&events), (true, None));
    assert_eq!(texts(&st, &sid, "user"), [format!("/company {VAGUE}")]);
    // The question is in the chat, marked as a company intake.
    let msgs = st.db.messages(&sid).unwrap();
    assert_eq!(open_now(&msgs), Some(Open::Fresh(VAGUE.into())));

    crate::server::run_agent(&st, &sid, ANSWER, Arc::new(AtomicBool::new(false))).await;
    let events = drain(&mut rx);
    let task = product_task(&st, &events);
    assert!(task.contains("Owner answers") && task.contains("Audience: Students"), "{task}");
    assert!(texts(&st, &sid, "assistant").iter().any(|t| t.contains("[company] results for")));
    // Changed on purpose (T-R2): the run through server::run ends with the
    // company's headline, no longer with no message, and stores it once.
    let headline = "[company] QA: PASS · 2 approved, 0 not reviewed, 0 open";
    assert_eq!(finished(&events), (true, Some(headline.to_string())));
    assert_eq!(texts(&st, &sid, "assistant").iter().filter(|t| t.contains(headline)).count(), 1, "stored once");
    // Answered: the next message is a normal one again.
    let msgs = st.db.messages(&sid).unwrap();
    assert_eq!(open_now(&msgs), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-ceo-5: Skip starts the company with no answers.
#[tokio::test]
async fn skip_starts_the_company_without_answers() {
    let (st, sid, dir) = state_with("intake-skip", quiet).await;
    let mut rx = st.events.subscribe();
    crate::frontend::kick_company(&st, sid.clone(), VAGUE.into()).await;
    until_finished(&mut rx, &sid).await;
    crate::server::run_agent(&st, &sid, SKIP, Arc::new(AtomicBool::new(false))).await;
    let events = drain(&mut rx);
    let task = product_task(&st, &events);
    assert!(task.contains(VAGUE) && !task.contains("Owner answers"), "{task}");
    assert!(texts(&st, &sid, "assistant").iter().any(|t| t.contains("[company] results for")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-ceo-5: a request that already says enough, or an unreadable intake
/// reply, goes straight to staffing in the same run: no Question.
#[tokio::test]
async fn no_questions_or_an_unreadable_intake_go_straight_to_staffing() {
    for goal in ["build the detailed shop of parts A and B", "build the garbled shop of parts A and B"] {
        let (st, sid, dir) = state_with("intake-go", quiet).await;
        let mut rx = st.events.subscribe();
        crate::frontend::kick_company(&st, sid.clone(), goal.into()).await;
        let events = until_finished(&mut rx, &sid).await;
        assert_eq!(question_in(&events), None, "{goal}");
        assert!(!agents_in(&events).is_empty(), "the company ran: {goal}");
        assert!(texts(&st, &sid, "assistant").iter().any(|t| t.contains("[company] results for")), "{goal}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// F-ceo-5: the CEO calls it small: one question, "One agent" or
/// "Company"; "One agent" runs the original request as one agent.
#[tokio::test]
async fn the_one_agent_answer_runs_one_agent() {
    let (st, sid, dir) = state_with("intake-one", quiet).await;
    let mut rx = st.events.subscribe();
    let goal = "fix the typo in the title";
    crate::frontend::kick_company(&st, sid.clone(), goal.into()).await;
    let events = until_finished(&mut rx, &sid).await;
    let items = question_in(&events).expect("asked how to run it");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].question, "One agent would do this (one small fix). Run it as:");
    let labels: Vec<&str> = items[0].options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, [ONE_AGENT, AS_COMPANY]);

    crate::server::run_agent(&st, &sid, ONE_AGENT, Arc::new(AtomicBool::new(false))).await;
    let events = drain(&mut rx);
    assert!(agents_in(&events).is_empty(), "one agent, no company");
    assert!(finished(&events).0);
    // The one agent was given the original request; the answer is kept
    // first (QA M1: saving it closes the intake).
    assert_eq!(texts(&st, &sid, "user"), [format!("/company {goal}"), ONE_AGENT.to_string(), goal.to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-ceo-5: Stop during the intake call ends the run as stopped, asks
/// nothing, stores nothing and starts no agent.
#[tokio::test]
async fn a_stop_during_the_intake_call_starts_nothing() {
    let (base, mut asked) = hanging_llm().await;
    let (st, sid, dir) = state_with("intake-stop", |c| c.provider.base_url = base).await;
    let mut rx = st.events.subscribe();
    crate::frontend::kick_company(&st, sid.clone(), VAGUE.into()).await;
    asked.recv().await.expect("the intake call went out");
    assert!(st.abort_run(&sid).await, "the intake is the chat's run");
    let events = until_finished(&mut rx, &sid).await;
    assert_eq!(finished(&events), (false, Some(crate::server::RUN_STOPPED.to_string())));
    assert_eq!(question_in(&events), None);
    assert!(agents_in(&events).is_empty());
    // Changed on purpose (QA M1, second route): the request is saved first.
    assert_eq!(texts(&st, &sid, "user"), [format!("/company {VAGUE}")]);
    assert!(texts(&st, &sid, "assistant").is_empty(), "no question stored");
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-ceo-5: the intake's state is in the chat: an app started again on the
/// same database still resumes the company on the answer.
#[tokio::test]
async fn a_restart_between_question_and_answer_still_resumes() {
    let dir = folder("intake-restart");
    let file = dir.join("state").join("opencode.db");
    let open = |base: String| {
        let (dir, file) = (dir.clone(), file.clone());
        async move {
            let mut cfg = crate::config::Config::default();
            cfg.provider.base_url = base;
            cfg.provider.model = "mock".into();
            quiet(&mut cfg);
            let db = crate::db::Db::open(&file).unwrap();
            if let Ok(p) = db.upsert_project(&dir) {
                db.set_default_project(Some(&p.id));
            }
            let st = crate::server::build_state_ephemeral_db(cfg, dir.clone(), dir.join("skill-base"), db).await;
            st.set_perm_mode(crate::server::PermissionMode::Turbo);
            st
        }
    };
    let first = open(company_llm().await).await;
    let sid = first.db.create_session("restart", None).unwrap().id;
    let mut rx = first.events.subscribe();
    crate::frontend::kick_company(&first, sid.clone(), VAGUE.into()).await;
    assert!(question_in(&until_finished(&mut rx, &sid).await).is_some());

    let again = open(company_llm().await).await;
    let mut rx = again.events.subscribe();
    crate::server::run_agent(&again, &sid, ANSWER, Arc::new(AtomicBool::new(false))).await;
    let task = product_task(&again, &drain(&mut rx));
    assert!(task.contains("Audience: Students"), "{task}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-ceo-5 (the risk in the plan): an answer to a NORMAL ask_user question
/// never starts a company, and an intake already answered is closed.
#[tokio::test]
async fn an_answer_to_a_normal_question_never_starts_a_company() {
    let (st, sid, dir) = state_with("intake-normal", quiet).await;
    let call = Part::ToolCall {
        id: "q1".into(),
        name: "ask_user".into(),
        input: json!({"question": "Which colour?", "options": ["Blue", "Red"]}),
    };
    st.db.add_message(&sid, "user", &[Part::Text { text: "make a page".into() }]).unwrap();
    st.db.add_message(&sid, "assistant", &[call]).unwrap();
    let go = || Arc::new(AtomicBool::new(false));
    assert_eq!(resume_now(&st, &sid, "Blue", go()).await, None);
    let mut rx = st.events.subscribe();
    crate::server::run_agent(&st, &sid, "Blue", go()).await;
    assert!(agents_in(&drain(&mut rx)).is_empty(), "one agent answered");

    // An intake with the owner's answer after it is closed.
    let mut rx = st.events.subscribe();
    crate::frontend::kick_company(&st, sid.clone(), VAGUE.into()).await;
    until_finished(&mut rx, &sid).await;
    st.db.add_message(&sid, "user", &[Part::Text { text: "never mind".into() }]).unwrap();
    assert_eq!(resume_now(&st, &sid, "Students", go()).await, None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-ceo-5: headless has nobody to answer, so its /company starts the
/// company at once, without a Question.
#[tokio::test]
async fn headless_company_starts_without_a_question() {
    let (st, sid, dir) = state_with("intake-headless", quiet).await;
    let mut rx = st.events.subscribe();
    crate::frontend::kick_company_now(&st, sid.clone(), VAGUE.into()).await;
    let events = until_finished(&mut rx, &sid).await;
    assert_eq!(question_in(&events), None);
    assert!(!agents_in(&events).is_empty(), "the company ran");
    let _ = std::fs::remove_dir_all(&dir);
}

// New (QA review of F-ceo-5): M1 the answer closes the intake, M2 a model
// cannot fake one, and an old intake expires.

/// `intake::resume` with the chat's intake as it is now.
async fn resume_now(st: &Shared, sid: &str, text: &str, abort: Arc<AtomicBool>) -> Option<super::intake::Resume> {
    let open = super::intake::open(st, sid).await;
    super::intake::resume(st, sid, text, open, abort).await
}

fn open_now(msgs: &[crate::db::Message]) -> Option<Open> {
    super::intake::open_intake(msgs, crate::db::now_ms_for_tests())
}

/// An open intake for `goal`, stored the way `intake::start` stores it.
async fn seed_intake(st: &Shared, sid: &str, goal: &str) {
    let input = json!({"questions": [{"question": "Who is it for?", "options": ["Students"]}],
        "company_intake": {"goal": goal}});
    super::intake::store(st, sid, input).await.unwrap();
}

/// After the intake: the answer is in the chat, the intake is closed, and
/// the next message is a normal one (`resume` does not take it).
async fn closed_with_the_answer(st: &Shared, sid: &str) {
    assert!(texts(st, sid, "user").iter().any(|t| t == ANSWER), "the answer is saved");
    assert_eq!(open_now(&st.db.messages(sid).unwrap()), None, "the intake is closed");
    let next = "never mind, just fix the footer";
    assert_eq!(resume_now(st, sid, next, Arc::new(AtomicBool::new(false))).await, None);
}

/// QA M1: a Stop during the CEO's staffing call, after the owner answered,
/// still closes the intake.
#[tokio::test]
async fn a_stop_during_staffing_after_the_answer_closes_the_intake() {
    let (base, mut asked) = hanging_llm().await;
    let (st, sid, dir) = state_with("m1-stop", |c| {
        quiet(c);
        c.provider.base_url = base;
    })
    .await;
    seed_intake(&st, &sid, VAGUE).await;
    let mut rx = st.events.subscribe();
    let abort = Arc::new(AtomicBool::new(false));
    let (st2, sid2, abort2) = (st.clone(), sid.clone(), abort.clone());
    let run = tokio::spawn(async move { crate::server::run_agent(&st2, &sid2, ANSWER, abort2).await });
    asked.recv().await.expect("the CEO was asked");
    crate::server::signal_abort(&abort);
    run.await.unwrap();
    assert_eq!(finished(&drain(&mut rx)), (false, Some(crate::server::RUN_STOPPED.to_string())));
    closed_with_the_answer(&st, &sid).await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// QA M1: a failed CEO call (the owner asked, so it fails the run) still
/// closes the intake.
#[tokio::test]
async fn a_failed_ceo_call_after_the_answer_closes_the_intake() {
    let base = failing_llm().await;
    let (st, sid, dir) = state_with("m1-fail", |c| {
        quiet(c);
        c.provider.base_url = base;
        c.provider.max_retries = 0;
    })
    .await;
    seed_intake(&st, &sid, VAGUE).await;
    let mut rx = st.events.subscribe();
    crate::server::run_agent(&st, &sid, ANSWER, Arc::new(AtomicBool::new(false))).await;
    let (ok, message) = finished(&drain(&mut rx));
    assert!(!ok && message.as_deref().is_some_and(|m| m.contains("company failed")), "{message:?}");
    closed_with_the_answer(&st, &sid).await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// QA M2: a model-written ask_user carrying the intake marker (and the
/// intake's id) never resumes a company: the marker is not stored.
#[tokio::test]
async fn a_model_cannot_fake_a_company_intake() {
    let (st, sid, dir) = state_with("m2-fake", quiet).await;
    crate::server::run_agent(&st, &sid, "please fake intake", Arc::new(AtomicBool::new(false))).await;
    let msgs = st.db.messages(&sid).unwrap();
    let input = msgs
        .iter()
        .flat_map(|m| m.parts.iter())
        .find_map(|p| match p {
            Part::ToolCall { name, input, .. } if name == "ask_user" => Some(input.clone()),
            _ => None,
        })
        .expect("the model asked");
    assert!(input.get("company_intake").is_none(), "{input}");
    assert_eq!(input["question"], "Pick one", "the rest of the call is kept");
    assert_eq!(open_now(&msgs), None);
    let mut rx = st.events.subscribe();
    assert_eq!(resume_now(&st, &sid, "a", Arc::new(AtomicBool::new(false))).await, None);
    crate::server::run_agent(&st, &sid, "a", Arc::new(AtomicBool::new(false))).await;
    assert!(agents_in(&drain(&mut rx)).is_empty(), "no company");
    let _ = std::fs::remove_dir_all(&dir);
}

/// QA M2: only the call `intake::start` stored counts: the marker under any
/// other id is not an intake.
#[tokio::test]
async fn only_the_intakes_own_call_id_counts() {
    let (st, sid, dir) = state_with("m2-id", quiet).await;
    let call = Part::ToolCall {
        id: "call_7".into(),
        name: "ask_user".into(),
        input: json!({"question": "Who?", "options": ["A"], "company_intake": {"goal": "x"}}),
    };
    st.db.add_message(&sid, "assistant", &[call]).unwrap();
    assert_eq!(open_now(&st.db.messages(&sid).unwrap()), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Parent's ruling: an intake expires after 30 minutes (a stored timestamp
/// moved back; no sleeping). Before that it is open.
#[tokio::test]
async fn an_intake_expires_after_thirty_minutes() {
    let (st, sid, dir) = state_with("expire", quiet).await;
    seed_intake(&st, &sid, VAGUE).await;
    let mut msgs = st.db.messages(&sid).unwrap();
    let now = crate::db::now_ms_for_tests();
    let asked_at = |msgs: &mut Vec<crate::db::Message>, at: i64| {
        for m in msgs.iter_mut().filter(|m| m.role == "assistant") {
            m.created_at = at;
        }
    };
    asked_at(&mut msgs, now - EXPIRES_MS + 60_000);
    assert_eq!(super::intake::open_intake(&msgs, now), Some(Open::Fresh(VAGUE.into())), "29 minutes: open");
    asked_at(&mut msgs, now - EXPIRES_MS - 60_000);
    assert_eq!(super::intake::open_intake(&msgs, now), Some(Open::Expired), "31 minutes: expired");
    let _ = std::fs::remove_dir_all(&dir);
}

// New (second QA review of F-ceo-5).

/// QA M1, second route: intake 1 is open, the owner starts a second company
/// and stops it during its intake call. The second request is saved, so a
/// plain next message is a normal run, not a company on goal 1.
#[tokio::test]
async fn a_stopped_second_company_closes_the_first_intake() {
    let (base, mut asked) = hanging_llm().await;
    let (st, sid, dir) = state_with("m1-second", |c| {
        quiet(c);
        c.provider.base_url = base;
    })
    .await;
    seed_intake(&st, &sid, VAGUE).await;
    let mut rx = st.events.subscribe();
    crate::frontend::kick_company(&st, sid.clone(), "build a blog".into()).await;
    asked.recv().await.expect("the second intake call went out");
    assert!(st.abort_run(&sid).await);
    until_finished(&mut rx, &sid).await;
    assert!(texts(&st, &sid, "user").contains(&"/company build a blog".to_string()));
    assert_eq!(open_now(&st.db.messages(&sid).unwrap()), None, "intake 1 is closed");
    let next = "never mind, just fix the footer";
    assert_eq!(resume_now(&st, &sid, next, Arc::new(AtomicBool::new(false))).await, None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// QA M1, second route: the same when plan mode refuses the second company.
#[tokio::test]
async fn a_refused_second_company_closes_the_first_intake() {
    let (st, sid, dir) = state_with("m1-plan", quiet).await;
    seed_intake(&st, &sid, VAGUE).await;
    st.set_mode(&sid, AgentMode::Plan);
    let mut rx = st.events.subscribe();
    crate::frontend::kick_company(&st, sid.clone(), "build a blog".into()).await;
    let (ok, message) = finished(&until_finished(&mut rx, &sid).await);
    assert!(!ok && message.as_deref().is_some_and(|m| m.contains("plan mode")), "{message:?}");
    assert_eq!(open_now(&st.db.messages(&sid).unwrap()), None, "intake 1 is closed");
    let _ = std::fs::remove_dir_all(&dir);
}

/// QA M2, second save path: a reply with an intake-faking ask_user next to
/// a broken `write` call is stored by the cut-off path; still no intake.
#[tokio::test]
async fn a_fake_intake_next_to_a_broken_call_opens_no_intake() {
    let (st, sid, dir) = state_with("m2-broken", quiet).await;
    crate::server::run_agent(&st, &sid, "please broken fake", Arc::new(AtomicBool::new(false))).await;
    let msgs = st.db.messages(&sid).unwrap();
    let asks: Vec<Value> = msgs
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            Part::ToolCall { name, input, .. } if name == "ask_user" => Some(input.clone()),
            _ => None,
        })
        .collect();
    assert!(!asks.is_empty(), "the faked call was stored");
    assert!(asks.iter().all(|i| i.get("company_intake").is_none()), "{asks:?}");
    assert_eq!(open_now(&msgs), None);
    let _ = std::fs::remove_dir_all(&dir);
}

// New (T-R2): QA closes the loop, and the run reports honestly.

/// QA's verdict is read under bold, in any case and off the first line;
/// the first VERDICT line wins; no VERDICT line (or an empty reply) is none.
#[test]
fn qa_verdicts_are_read_tolerantly_and_the_first_one_wins() {
    let (pass, fail) = (Some(QaVerdict::Pass), Some(QaVerdict::Fail));
    assert_eq!(parse_qa_verdict("VERDICT: PASS\n- fine"), pass);
    assert_eq!(parse_qa_verdict("**VERDICT: FAIL**\n- b.txt:3"), fail);
    assert_eq!(parse_qa_verdict("**VERDICT:** FAIL"), fail);
    assert_eq!(parse_qa_verdict("verdict: fail\n- a.txt:2 broken"), fail);
    assert_eq!(parse_qa_verdict("I checked the files.\n\n## Verdict: PASS"), pass);
    assert_eq!(parse_qa_verdict("VERDICT: PASS\nThe old report said \"VERDICT: FAIL\"\nVERDICT: FAIL"), pass);
    assert_eq!(parse_qa_verdict("VERDICT: PASS\nI tried to make it fail and could not."), pass);
    assert_eq!(parse_qa_verdict("The work looks mostly fine. a.txt:1 has a typo."), None);
    assert_eq!(parse_qa_verdict(""), None);
}

fn job(title: &str, files: &[&str], rounds: usize) -> Job {
    Job {
        order: order(title, files),
        wave: 0,
        worker: Some(format!("w-{title}")),
        report: String::new(),
        state: State::Approved,
        notes: String::new(),
        rounds,
    }
}

/// QA FAIL points go to the orders that list the file (backticks, line:col,
/// absolute paths in the project, either case), else to the orders whose
/// worker wrote it; an absolute path outside the project and a point with no
/// file have no owner. An order already sent back twice is open, not sent
/// back; QA's last look sends nothing back.
#[test]
fn qa_findings_go_to_the_orders_that_own_their_files() {
    let root = std::path::Path::new("C:\\proj");
    let mut jobs = vec![job("Part A", &["src/a.rs"], 0), job("Part B", &["src/b.rs"], 0), job("Docs", &[], 0)];
    let touched = vec![vec![], vec![], vec!["notes.md".to_string()]];
    let reply = "VERDICT: FAIL\n- `src/b.rs:12:5` unwrap on None\n- C:/PROJ/SRC/A.rs:7 wrong type\n\
                 - notes.md:1 is empty\n- D:\\other\\src\\b.rs:3 elsewhere\n- the whole thing is slow";
    let step = qa_apply(&mut jobs, reply, &touched, Some(root), false);
    assert_eq!(step.verdict, Some(QaVerdict::Fail));
    assert_eq!(step.back, [0, 1, 2]);
    assert_eq!(step.unowned.len(), 2, "{:?}", step.unowned);
    assert!(jobs[1].notes.contains("unwrap on None") && !jobs[1].notes.contains("wrong type"), "{}", jobs[1].notes);

    // Already sent back twice: open, with QA's finding as the reason.
    let mut jobs = vec![job("Part A", &["a.txt"], 0), job("Part B", &["b.txt"], 2)];
    let step = qa_apply(&mut jobs, "VERDICT: FAIL\n- b.txt:3 footer missing", &[], Some(root), false);
    assert!(step.back.is_empty(), "{:?}", step.back);
    assert_eq!(jobs[1].state, State::Open);
    assert!(jobs[1].notes.contains("b.txt:3 footer missing") && jobs[1].notes.contains("2 times"), "{}", jobs[1].notes);
    let headline = super::report::headline(&jobs, Some(step.verdict), step.unowned.len());
    assert_eq!(headline, "[company] QA: FAIL · 1 approved, 0 not reviewed, 1 open");

    // QA's last look: nothing goes back, the named order is open.
    let mut jobs = vec![job("Part A", &["a.txt"], 0)];
    let step = qa_apply(&mut jobs, "VERDICT: FAIL\n- a.txt:2 wrong", &[], Some(root), true);
    assert!(step.back.is_empty());
    assert_eq!(jobs[0].state, State::Open);
    // A PASS and no verdict change nothing.
    let mut jobs = vec![job("Part A", &["a.txt"], 0)];
    for reply in ["VERDICT: PASS\n- nit: a.txt:1", "a.txt:1 has a typo"] {
        let step = qa_apply(&mut jobs, reply, &[], Some(root), false);
        assert!(step.back.is_empty() && step.unowned.is_empty() && jobs[0].state == State::Approved, "{reply}");
    }
}

/// The headline: QA's word (one of four), approved, not reviewed, open
/// (QA findings no order owns count as open).
#[test]
fn the_headline_counts_every_state_and_says_qa_s_word() {
    let mut jobs = vec![job("A", &[], 0), job("B", &[], 0), job("C", &[], 0), job("D", &[], 0)];
    jobs[1].state = State::Unreviewed;
    jobs[2].state = State::Open;
    jobs[3].state = State::Reported;
    let line = |qa, unowned| super::report::headline(&jobs, qa, unowned);
    assert_eq!(line(None, 0), "[company] QA did not run · 1 approved, 2 not reviewed, 1 open");
    assert_eq!(line(Some(None), 0), "[company] QA gave no verdict · 1 approved, 2 not reviewed, 1 open");
    assert_eq!(
        line(Some(Some(QaVerdict::Fail)), 1),
        "[company] QA: FAIL · 1 approved, 2 not reviewed, 2 open (1 QA finding(s) with no owner)"
    );
    assert!(line(Some(Some(QaVerdict::Pass)), 0).starts_with("[company] QA: PASS · "));
}

/// Every distinct agent id with its name, in the order they started.
fn agents_of(events: &[ServerEvent]) -> Vec<(String, String)> {
    let mut seen: Vec<(String, String)> = Vec::new();
    for (id, name) in agents_in(events) {
        if !seen.iter().any(|(i, _)| *i == id) {
            seen.push((id, name));
        }
    }
    seen
}

/// The worker whose order has `title`, and what it was told.
fn worker_told(st: &Shared, agents: &[(String, String)], title: &str) -> Vec<String> {
    agents
        .iter()
        .filter(|(_, name)| name == "engineering-worker")
        .map(|(id, _)| texts(st, id, "user"))
        .find(|told| told.first().is_some_and(|t| t.contains(&format!("Your work order: {title}"))))
        .unwrap_or_else(|| panic!("no worker for {title}"))
}

fn qa_told(st: &Shared, agents: &[(String, String)]) -> Vec<String> {
    let qa: Vec<&String> = agents.iter().filter(|(_, n)| n == "qa-director").map(|(id, _)| id).collect();
    assert_eq!(qa.len(), 1, "one QA agent: {agents:?}");
    texts(st, qa[0], "user")
}

fn two_parts() -> [BenchOrder; 2] {
    [("Part A", "a.txt"), ("Part B", "b.txt")].map(|(title, file)| BenchOrder {
        title: title.into(),
        files: vec![file.into()],
        done_when: String::new(),
        report: String::new(),
    })
}

/// New (T-R2 done-when; extends the frozen tie above: extend, never
/// weaken): QA's "VERDICT: FAIL / - b.txt:3" sends exactly Part B back in
/// a run, as `bench_qa_route` says for the same reply (sent_back [1]); its
/// worker is asked once more with QA's finding, QA looks a second time
/// (one agent, asked twice), and the run's QA line is the bench's for QA's
/// last reply.
#[tokio::test]
async fn the_review_bench_seam_sends_back_what_the_run_sends_back() {
    let (st, sid, dir) = state("tie-qa").await;
    let mut rx = st.events.subscribe();
    let goal = "build parts A and B with footers, qa fails once";
    let out = run_company(&st, &sid, goal, Arc::new(AtomicBool::new(false))).await.unwrap();
    let Outcome::Done(summary) = out else { panic!("a company-sized task") };
    let events = drain(&mut rx);
    let agents = agents_of(&events);

    let first = "VERDICT: FAIL\n- b.txt:3 is missing the footer";
    let bench = bench_qa_route(&two_parts(), &[vec![], vec![]], first);
    assert_eq!(bench.sent_back, [1]);
    let asked: Vec<usize> = ["Part A", "Part B"].iter().map(|t| worker_told(&st, &agents, t).len()).collect();
    let sent_back: Vec<usize> = (0..2).filter(|&i| asked[i] > 1).collect();
    assert_eq!(sent_back, bench.sent_back, "the run sends back what the bench says: asked {asked:?}");
    assert_eq!(asked, [1, 2], "Part B once more, Part A not");
    let b = worker_told(&st, &agents, "Part B");
    assert!(b[1].starts_with(QA_REWORK_LEAD) && b[1].contains("b.txt:3 is missing the footer"), "{}", b[1]);

    let qa = qa_told(&st, &agents);
    assert_eq!(qa.len(), 2, "QA ran twice: {qa:?}");
    assert!(qa[0].contains("The company's task") && qa[1].starts_with(QA_AGAIN_LEAD), "{qa:?}");
    let lines: String = events
        .iter()
        .filter_map(|e| if let ServerEvent::AssistantDelta { text, .. } = e { Some(text.as_str()) } else { None })
        .collect();
    assert!(lines.contains("[company] QA sent 1 order(s) back: Part B"), "{lines}");

    let last = bench_qa_route(&two_parts(), &[vec![], vec![]], "VERDICT: PASS\n- both parts are there");
    assert!(summary.contains(&format!("{}\n", last.headline)), "{} in {summary}", last.headline);
    let _ = std::fs::remove_dir_all(&dir);
}

/// T-R2: an order its director already sent back twice is reported open
/// when QA names it, never sent back a third time; QA looks once.
#[tokio::test]
async fn an_order_reworked_twice_is_open_not_sent_back_by_qa() {
    let (st, sid, dir) = state("qa-limit").await;
    let mut rx = st.events.subscribe();
    let goal = "build parts A and B, stubborn, qa fails once";
    let Outcome::Done(summary) = run_company(&st, &sid, goal, Arc::new(AtomicBool::new(false))).await.unwrap() else {
        panic!("a company-sized task")
    };
    let agents = agents_of(&drain(&mut rx));
    assert_eq!(worker_told(&st, &agents, "Part B").len(), 3, "its order and two director rounds, not QA's");
    assert_eq!(qa_told(&st, &agents).len(), 1, "nothing went back, so QA looked once");
    assert!(summary.contains("[company] QA: FAIL · 1 approved, 0 not reviewed, 1 open\n"), "{summary}");
    assert!(
        summary.contains("- [open] Part B: QA: b.txt:3 is missing the footer (sent back 2 times already)"),
        "{summary}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// T-R2: a QA finding about a file no order lists or wrote has no owner:
/// nothing goes back and the headline counts it as open.
#[tokio::test]
async fn a_qa_finding_no_order_owns_counts_as_open() {
    let (st, sid, dir) = state("qa-unowned").await;
    let mut rx = st.events.subscribe();
    let goal = "build parts A and B with footers, qa unowned";
    let Outcome::Done(summary) = run_company(&st, &sid, goal, Arc::new(AtomicBool::new(false))).await.unwrap() else {
        panic!("a company-sized task")
    };
    let agents = agents_of(&drain(&mut rx));
    assert_eq!(worker_told(&st, &agents, "Part A").len(), 1);
    assert_eq!(worker_told(&st, &agents, "Part B").len(), 1);
    assert_eq!(qa_told(&st, &agents).len(), 1);
    let headline = "[company] QA: FAIL · 2 approved, 0 not reviewed, 1 open (1 QA finding(s) with no owner)";
    assert!(summary.contains(headline), "{summary}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// T-R2 (QA 03:05 should-fix): QA's FAIL sends Part B back, Part B is
/// redone, and QA's second look fails (HTTP 500): nobody checked the fix,
/// so Part B is "not reviewed", not back to "approved", and the headline
/// counts it there.
#[tokio::test]
async fn a_failed_second_qa_look_leaves_the_redone_order_not_reviewed() {
    let (st, sid, dir) = state_with("qa-breaks", |c| c.provider.max_retries = 0).await;
    let mut rx = st.events.subscribe();
    let goal = "build parts A and B with footers, qa breaks";
    let Outcome::Done(summary) = run_company(&st, &sid, goal, Arc::new(AtomicBool::new(false))).await.unwrap() else {
        panic!("a company-sized task")
    };
    let agents = agents_of(&drain(&mut rx));
    assert_eq!(worker_told(&st, &agents, "Part B").len(), 2, "QA sent Part B back once");
    assert_eq!(qa_told(&st, &agents).len(), 2, "QA was asked a second time");
    assert!(summary.contains("[company] QA gave no verdict · 1 approved, 1 not reviewed, 0 open\n"), "{summary}");
    assert!(summary.contains("- [not reviewed] Part B: "), "{summary}");
    assert!(summary.contains("- [approved] Part A: "), "{summary}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// T-R2: a QA reply with no VERDICT line reads "QA gave no verdict", and
/// `/company`'s RunFinished (frontend::kick_company) carries the headline.
#[tokio::test]
async fn a_qa_reply_without_a_verdict_reads_so_at_the_run_end() {
    let (st, sid, dir) = state_with("qa-mumbles", quiet).await;
    let mut rx = st.events.subscribe();
    let goal = "build parts A and B with footers, qa mumbles";
    crate::frontend::kick_company_now(&st, sid.clone(), goal.into()).await;
    let events = until_finished(&mut rx, &sid).await;
    let headline = "[company] QA gave no verdict · 2 approved, 0 not reviewed, 0 open";
    assert_eq!(finished(&events), (true, Some(headline.to_string())));
    let summary = texts(&st, &sid, "assistant").join("\n");
    assert!(summary.contains(headline) && summary.contains("QA notes:\nThe work looks mostly fine."), "{summary}");
    assert_eq!(super::take_headline(&sid), None, "taken once, by the run's end");
    let _ = std::fs::remove_dir_all(&dir);
}
