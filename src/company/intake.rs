//! New (F-ceo-5): the owner intake. A company started by the owner (the
//! Company button or `/company`) first asks the owner a few questions, the
//! way a real company would before it starts: the user asked for "it asks
//! the user questions, then the company starts working".
//!
//! The agent loop cannot pause in the middle of a run, so the intake is two
//! runs, like `ask_user`: [`start`] asks (one model call, the questions
//! stored in the chat as an `ask_user` call carrying [`MARKER`], a
//! `Question` event) and the run ends; the owner's answer arrives as the
//! next message, and [`resume`] (hooked into `server::run_agent`) starts
//! the company with those answers. The state lives in the chat, so a
//! restart of the app between the two parts still resumes.

use super::text::{clip, first_json};
use super::{run_company_as, Outcome};
use crate::agents::AgentMode;
use crate::db::{Message, Part};
use crate::server::{ask_items, core_log, one_shot, tagged, ServerEvent, Shared, RUN_STOPPED};
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const CEO_INTAKE: &str = "You are the CEO of a small software company. The owner gave you the task below. \
Before the work starts, find out what you must know from the owner. Reply ONLY with JSON: \
{\"small\": true or false, \"why\": \"one line\", \"questions\": [{\"question\": \"...\", \"header\": \"at most 12 \
characters\", \"options\": [{\"label\": \"...\", \"description\": \"...\"}]}]}.\n\
Ask at most 4 questions, each with 2 to 4 options, only about what changes the result: who it is for, what it \
must do, the look, what to leave out. Ask nothing when the task already says enough. small is true when one \
agent can do it in one go.";

/// The key in the stored `ask_user` input that makes it a company intake.
/// Only a question with it resumes a company: an answer to a normal
/// `ask_user` question must never start a dozen agents.
pub(super) const MARKER: &str = "company_intake";
/// Added to every question: start the company without answering.
pub const SKIP: &str = "Skip, just start";
/// The answers of the "one agent would do" question.
pub const ONE_AGENT: &str = "One agent";
pub const AS_COMPANY: &str = "Company";
/// Most of the owner's answers handed to the company, in characters: every
/// director and worker reads them, and they may run on a small context.
const MAX_ANSWER_CHARS: usize = 600;
const MAX_QUESTIONS: usize = 4;
const MAX_OPTIONS: usize = 4;
const MAX_HEADER_CHARS: usize = 12;
/// How the stored intake call's id starts. New (QA M2): only a call with
/// this id counts as an intake, and [`scrub_model_call`] takes the marker
/// out of every call a model writes, so a prompt-injected model cannot fake
/// an intake and have the owner's next message start a company.
pub(super) const ID_PREFIX: &str = "company-intake-";
/// New (parent's ruling): an intake older than this is stale. The owner's
/// next message is then a normal one, and a Note says the questions expired.
pub(super) const EXPIRES_MS: i64 = 30 * 60 * 1000;

/// How [`start`] ended.
#[derive(Debug, PartialEq)]
pub enum Start {
    /// The questions are on the owner's screen; the run ends here.
    Asked,
    /// Nothing to ask (a detailed task, an unreadable reply, a failed call,
    /// plan mode): go straight to staffing.
    Go,
}

/// What the owner's answer to an open intake started.
#[derive(Debug, PartialEq)]
pub enum Resume {
    /// The company ran (or failed, or was stopped): how the run ended, as
    /// `AppState::finish_run` takes it.
    Ended(std::result::Result<Option<String>, String>),
    /// The owner picked one agent: run this request (the original one) as
    /// a normal message.
    OneAgent(String),
}

/// Part 1: ask the CEO what it needs to know and, when it has questions,
/// put them on the owner's screen. `Err` only when the run was stopped.
pub async fn start(st: &Shared, session_id: &str, goal: &str, abort: &AtomicBool) -> Result<Start> {
    // A Stop is a Stop: never turned into a company or a one-agent run.
    if abort.load(Ordering::SeqCst) {
        anyhow::bail!("stopped");
    }
    // `run_company` says why plan mode has no company; asking first would
    // only waste the owner's answers.
    if st.mode_for(session_id) == AgentMode::Plan {
        return Ok(Start::Go);
    }
    let reply = match tagged("company", session_id, one_shot(st, CEO_INTAKE, goal, abort, false)).await {
        Ok(reply) => reply,
        Err(e) if abort.load(Ordering::SeqCst) => return Err(e),
        Err(e) => {
            // The intake never blocks the company the owner asked for.
            core_log(&format!("[company] intake call failed ({e:#}): straight to staffing"));
            return Ok(Start::Go);
        }
    };
    let Some(asks) = read_intake(&reply) else {
        core_log("[company] intake reply unreadable: straight to staffing");
        return Ok(Start::Go);
    };
    let input = json!({"questions": asks, MARKER: {"goal": goal}});
    let items = ask_items(&input);
    if items.is_empty() {
        return Ok(Start::Go);
    }
    let lead = store(st, session_id, input).await?;
    let _ = st.events.send(ServerEvent::AssistantDelta { session_id: session_id.to_string(), text: lead });
    let first = &items[0];
    let _ = st.events.send(ServerEvent::Question {
        session_id: session_id.to_string(),
        question: first.question.clone(),
        options: first.options.iter().map(|o| o.label.clone()).collect(),
        items,
    });
    Ok(Start::Asked)
}

/// Stores the intake in the chat the way the agent loop stores an
/// `ask_user` call (the call and its result; the request is already saved
/// by `frontend::kick_company`, QA M1), so the window finds
/// the open question after a restart (`gui::chats::open_question`) and the
/// chat's history stays a valid call/result pair for a later one-agent run.
/// `input` holds the questions and [`MARKER`]. The lead line, to stream.
pub(super) async fn store(st: &Shared, session_id: &str, input: Value) -> Result<String> {
    let lead = "[company] The CEO has a few questions before the work starts.\n".to_string();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let id = format!("{ID_PREFIX}{nanos}");
    let (sid, text) = (session_id.to_string(), lead.clone());
    st.db
        .run(move |db| {
            let call = Part::ToolCall { id: id.clone(), name: "ask_user".into(), input };
            db.add_message(&sid, "assistant", &[Part::Text { text }, call])?;
            let output = "The question is on the user's screen. Stop now; their answer comes as the next message.";
            db.add_message(&sid, "tool", &[Part::ToolResult { tool_id: id, output: output.into(), is_error: false }])?;
            Ok(())
        })
        .await?;
    Ok(lead)
}

/// New (QA M2): a tool call written by a model never carries [`MARKER`]:
/// called on every model call before it is stored (`agent_loop`).
pub fn scrub_model_call(input: &mut Value) {
    if let Some(o) = input.as_object_mut() {
        o.remove(MARKER);
    }
}

/// The questions in the CEO's intake reply, as `ask_user` questions, or
/// `None` when the reply holds no intake JSON. Empty: nothing to ask. When
/// the CEO calls the task small, the one question is how to run it: the
/// owner asked for a company, so the CEO does not hand it back by itself.
pub(super) fn read_intake(text: &str) -> Option<Vec<Value>> {
    let reply = first_json(text, '{', |v| v.get("questions").is_some() || v.get("small").is_some())?;
    if reply.get("small").and_then(Value::as_bool).unwrap_or(false) {
        let why = reply.get("why").and_then(Value::as_str).map(str::trim).unwrap_or("");
        let why = if why.is_empty() { String::new() } else { format!(" ({why})") };
        return Some(vec![json!({
            "question": format!("One agent would do this{why}. Run it as:"),
            "header": "Size",
            "options": [
                {"label": ONE_AGENT, "description": "Faster, and uses fewer tokens"},
                {"label": AS_COMPANY, "description": "A CEO, directors and workers"},
            ],
        })]);
    }
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let list = reply.get("questions").and_then(Value::as_array).cloned().unwrap_or_default();
    let asks = list
        .iter()
        .filter(|q| !s(q, "question").is_empty())
        .take(MAX_QUESTIONS)
        .map(|q| {
            let mut options: Vec<Value> = q
                .get("options")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|o| match o {
                            Value::String(l) => Some(json!({"label": l.trim(), "description": ""})),
                            Value::Object(_) => {
                                Some(json!({"label": s(o, "label"), "description": s(o, "description")}))
                            }
                            _ => None,
                        })
                        .filter(|o| o["label"].as_str().is_some_and(|l| !l.is_empty()))
                        .take(MAX_OPTIONS)
                        .collect()
                })
                .unwrap_or_default();
            options.push(json!({"label": SKIP, "description": "Start without answering this"}));
            let header: String = s(q, "header").chars().take(MAX_HEADER_CHARS).collect();
            json!({"question": s(q, "question"), "header": header, "options": options})
        })
        .collect();
    Some(asks)
}

/// An intake waiting for the owner's answer.
#[derive(Debug, PartialEq)]
pub enum Open {
    /// Its goal.
    Fresh(String),
    /// Asked more than [`EXPIRES_MS`] before `now_ms`.
    Expired,
}

/// The chat's company intake that still waits for an answer: the newest
/// `ask_user` call with no message from the user after it (the rule of
/// `gui::chats::open_question`), and only when [`start`] stored it: its id
/// starts with [`ID_PREFIX`] and it carries [`MARKER`] (QA M2). The app's
/// own "[app]" notes are not answers.
pub(super) fn open_intake(msgs: &[Message], now_ms: i64) -> Option<Open> {
    for m in msgs.iter().rev() {
        match m.role.as_str() {
            "user" if !m.parts.iter().any(|p| matches!(p, Part::Text { text } if text.starts_with("[app]"))) => {
                return None;
            }
            "assistant" => {
                for p in m.parts.iter().rev() {
                    if let Part::ToolCall { id, name, input } = p {
                        if name == "ask_user" {
                            if !id.starts_with(ID_PREFIX) {
                                return None;
                            }
                            let goal = input.get(MARKER)?.get("goal")?.as_str()?.to_string();
                            if now_ms - m.created_at > EXPIRES_MS {
                                return Some(Open::Expired);
                            }
                            return Some(Open::Fresh(goal));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// The owner's answers for the company, or `None` when every question was
/// skipped. The window sends one answer as it is and several as
/// "Header: answer" lines (`renderAsk` in gui.html).
fn answers(text: &str) -> Option<String> {
    let skipped = |line: &str| {
        let l = line.trim();
        let answer = l.rsplit_once(": ").map_or(l, |(_, a)| a).trim();
        l.is_empty() || [SKIP, AS_COMPANY, "no answer"].iter().any(|s| answer.eq_ignore_ascii_case(s))
    };
    if text.lines().all(skipped) {
        return None;
    }
    // Fenced below: a fence in the answer must not close it early.
    Some(clip(text.trim(), MAX_ANSWER_CHARS).replace("```", "'''"))
}

/// Part 2: `text` is a new message in the chat. When the chat has an open
/// company intake, the message is the owner's answer: run the company with
/// it (or hand back the original request for one agent). `None`: not an
/// intake answer, run the message as usual.
/// `open` is the chat's intake as [`open`] read it once for this message
/// (New, QA: `run_agent` uses the same read to skip the decision model, so
/// a message right at the 30-minute line cannot lose both).
pub async fn resume(
    st: &Shared,
    session_id: &str,
    text: &str,
    open: Option<Open>,
    abort: Arc<AtomicBool>,
) -> Option<Resume> {
    let goal = match open? {
        Open::Fresh(goal) => goal,
        Open::Expired => {
            let _ = st.events.send(ServerEvent::Note {
                session_id: session_id.to_string(),
                text: "The CEO's questions expired (asked over 30 minutes ago), so this message runs as a normal \
                       one. Turn on Company again to start a company."
                    .into(),
            });
            return None;
        }
    };
    // New (QA M1): the answer is saved first, and that closes the intake.
    // Saved later (after the CEO's yes), a Stop, a failed CEO call or the
    // plan-mode refusal left it open and unsaved, and the next unrelated
    // message ("never mind, just fix the footer") started a company on the
    // old goal. So the company below stores nothing more for the owner.
    let (sid, said) = (session_id.to_string(), text.to_string());
    if let Err(e) = st.db.run(move |db| db.add_message(&sid, "user", &[Part::Text { text: said }])).await {
        return Some(Resume::Ended(Err(format!("saving your answer failed: {e:#}"))));
    }
    if text.trim().eq_ignore_ascii_case(ONE_AGENT) {
        return Some(Resume::OneAgent(goal));
    }
    // The owner's own words, fenced and labelled so every agent reads them
    // as the owner's answers and not as part of the CEO's task text.
    let task = match answers(text) {
        Some(a) => format!("{goal}\n\nOwner answers (the owner's own words):\n```text\n{a}\n```"),
        None => goal.clone(),
    };
    let end = match run_company_as(st, session_id, &task, "", true, abort.clone()).await {
        Ok(Outcome::Done(_)) => Ok(None),
        // Not reached with `asked` (the CEO does not hand back by itself);
        // if it ever is, the owner still gets the work done.
        Ok(Outcome::Small(_)) => return Some(Resume::OneAgent(goal)),
        Err(_) if abort.load(Ordering::SeqCst) => Err(RUN_STOPPED.to_string()),
        Err(e) => Err(format!("company failed: {e:#}")),
    };
    Some(Resume::Ended(end))
}

/// A company the owner asked for whose request is already saved
/// (`frontend::kick_company`, QA M1): staffing stores nothing more.
pub async fn run_saved(st: &Shared, session_id: &str, goal: &str, abort: Arc<AtomicBool>) -> Result<Outcome> {
    run_company_as(st, session_id, goal, "", true, abort).await
}

/// The chat's open intake, if any (now, by the database's clock).
pub async fn open(st: &Shared, session_id: &str) -> Option<Open> {
    let sid = session_id.to_string();
    let msgs = st.db.run(move |db| db.messages(&sid)).await.ok()?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    open_intake(&msgs, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intake_questions_are_capped_and_get_a_skip() {
        let qs: Vec<Value> = (0..6)
            .map(|n| {
                json!({"question": format!("q{n}?"), "header": "A very long header",
                    "options": ["a", {"label": "b", "description": "bee"}, "c", "d", "e"]})
            })
            .collect();
        let asks = read_intake(&format!("Sure:\n{}", json!({"small": false, "questions": qs}))).unwrap();
        assert_eq!(asks.len(), MAX_QUESTIONS);
        let opts = asks[0]["options"].as_array().unwrap();
        assert_eq!(opts.len(), MAX_OPTIONS + 1, "four answers and Skip");
        assert_eq!(opts.last().unwrap()["label"], SKIP);
        assert_eq!(asks[0]["header"].as_str().unwrap().chars().count(), MAX_HEADER_CHARS);
        assert_eq!(read_intake("{\"small\": false, \"questions\": []}"), Some(vec![]), "detailed: nothing to ask");
        assert_eq!(read_intake("I would ask about colours."), None, "unreadable");
        let small = read_intake("{\"small\": true, \"why\": \"one file\"}").unwrap();
        assert_eq!(small.len(), 1);
        assert_eq!(small[0]["question"], "One agent would do this (one file). Run it as:");
    }

    #[test]
    fn skipped_answers_give_the_company_none() {
        assert_eq!(answers(SKIP), None);
        assert_eq!(answers("Company"), None);
        assert_eq!(answers("Audience: Skip, just start\nLook: no answer"), None);
        assert_eq!(answers("Audience: students\nLook: Skip, just start").unwrap().lines().count(), 2);
        assert!(answers(&"x".repeat(2000)).unwrap().chars().count() <= MAX_ANSWER_CHARS + 1);
        assert!(!answers("a ``` b").unwrap().contains("```"), "the fence cannot be closed early");
    }
}
