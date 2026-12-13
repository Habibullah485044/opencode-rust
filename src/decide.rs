//! The decision model: before a user message reaches the main model, one
//! cheap call to an OpenRouter decision model (Jev, Perplexity Decider and
//! the others behind `POST /api/alpha/decisions`) sorts it. A decision model
//! is not an LLM: it answers typed questions with probabilities in about
//! 200 ms and bills input tokens only (about $0.000006 a message at $0.01
//! per million).
//!
//! It answers three questions about every message:
//! - `kind`: build, fix, run, question or chat (build and fix get the spec
//!   step, a short plan, first);
//! - `output`: what the work produces (web page, bug fix, API, …), which
//!   brings the spec's output line and done-when checks ([`spec`]), so the
//!   plan needs no slow main-model call;
//! - `skill`: which of the agent's skills has the method for it, or none.
//!
//! A fourth question, "does this need a plan?", was tried and dropped: on 48
//! labelled messages (bench/decide_messages.json, 2026-11-14) Jev and
//! Perplexity Decider both gave low odds to real work such as "translate
//! the readme into urdu", while the kind alone was right 92-98% of the time.
//!
//! The main model then does the work, with the plan only when it pays and
//! the right skill named. The spec step no longer has to read every skill's
//! description to pick one. Any failure (no key, offline, a model gone)
//! falls back to the word rule in [`crate::spec::needs_spec`].

use crate::config::DecisionCfg;
use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use std::time::Duration;

/// What the user wants from the agent with this message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Build,
    Fix,
    Run,
    Question,
    Chat,
}

impl Kind {
    const ALL: [(Kind, &'static str, &'static str); 5] = [
        (Kind::Build, "build", "create or change something in their project: a website, page, feature, design, tests"),
        (Kind::Fix, "fix", "repair something that is broken: a bug, an error, a failing test, wrong behaviour"),
        (Kind::Run, "run", "do one small action now: run, start, delete, commit, open something"),
        (Kind::Question, "question", "a question that wants an explanation or an opinion, no work done"),
        (Kind::Chat, "chat", "greetings, thanks, small talk, a single word or dot"),
    ];

    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|(k, _, _)| *k == self).map_or("chat", |(_, n, _)| n)
    }

    fn from_name(name: &str) -> Option<Kind> {
        Self::ALL.iter().find(|(_, n, _)| n.eq_ignore_ascii_case(name)).map(|(k, _, _)| *k)
    }

    /// A kind by its name (`"fix"`), as the composer sends it when the user
    /// corrects the ghost run's guess.
    pub fn parse(name: &str) -> Option<Kind> {
        Self::from_name(name.trim())
    }
}

/// The answer for "no skill fits" in the skill question.
pub const NO_SKILL: &str = "none";

/// Most skills offered in one call (the choice criteria are sent each time).
pub const MAX_SKILLS: usize = 60;

/// A skill is named to the worker only when the model gives it at least
/// this probability: a weak guess would cost the worker a file read and
/// could pull it the wrong way.
pub const SKILL_MIN: f64 = 0.4;

/// What a piece of work produces, chosen by the decision model. Each kind
/// carries the output line and the done-when checks of its spec, so the
/// spec needs no main-model call (that call took 74 s to 300 s+ live, or
/// hung on a slow provider). (name, what it is, output line, checks).
pub const OUTPUTS: &[(&str, &str, &str, &[&str])] = &[
    (
        "web_page",
        "a website, landing page, web app screen or UI that people look at in a browser, or a redesign of one",
        "a working page in the project's own stack, designed for this product, on phones and desktops",
        &[
            "check_page shows the page with no problems at phone (375px) and desktop (1440px) width",
            "every section, control and piece of content the user asked for is on the page and works when used",
            "the page has a visual direction chosen for this product, not a default template look",
        ],
    ),
    (
        "app_feature",
        "a new feature, setting or changed behaviour in an existing program's code (not mainly a web page)",
        "the change in the project's existing code, in its own style",
        &[
            "the new behaviour works when the program runs, shown with a tool call (run it, call it, or a test)",
            "the project's own check (build, tests or lint) passes after the change",
        ],
    ),
    (
        "bug_fix",
        "code fixed so a broken behaviour, an error or a failing test works again",
        "a fix of the cause in the existing code, not a workaround around the symptom",
        &[
            "the problem the user described is reproduced or its cause is shown with a tool call before the fix",
            "the same steps show it working after the fix",
            "the project's own check (build, tests or lint) passes after the change",
        ],
    ),
    (
        "api",
        "a server, REST or HTTP API, backend endpoint or service",
        "a server that starts, with the endpoints the user asked for",
        &[
            "the server builds and starts without errors",
            "each endpoint the user asked for answers a real request (curl or a test) with the right status and body",
        ],
    ),
    (
        "script_cli",
        "a script, command-line tool or small program run from a terminal",
        "a script or program that runs from the terminal",
        &[
            "running it with a sample input prints the expected output, shown with a tool call",
            "bad input gives a clear error message instead of a crash",
        ],
    ),
    (
        "image_file",
        "an image, picture, icon or graphic saved as a file",
        "an image file (PNG or SVG unless the user named a format) in the project folder",
        &[
            "the file exists and is a real image of that format (check its header or open it)",
            "the image shows what the user asked for (open or render it and look)",
        ],
    ),
    (
        "document",
        "a written document: README, docs, notes, a translation or other text file",
        "a text document in the project folder",
        &[
            "the file exists and covers every point the user asked for",
            "names, commands and paths in it match the project (checked against the files)",
        ],
    ),
    (
        "tests",
        "automated tests for existing code",
        "tests in the project's test setup",
        &[
            "the new tests run and pass with the project's test command",
            "the tests check real behaviour: they would fail if the code they test were broken",
        ],
    ),
];

/// A kind counts only when the model gives it at least this probability.
/// Below it the model is torn between kinds (often "question" and "fix",
/// as with "why is this error coming?"), and the message is taken as no
/// task: a missed plan costs a little, a question planned as work sends
/// the model off building what nobody asked for.
///
/// Measured 2026-11-21 on bench/decide_messages.json (55 messages,
/// pplx-decider-flash-v1.3): the 22 real build or fix messages scored 70%
/// to 99%, so 60% drops none of them. It is a safety net only: the two
/// questions it read as fixes scored 69% and 94% ("what does this error
/// mean", "ye error kyu aa raha hai"), and the word rule is what stops
/// those. `cargo run --example decide_check -- --show` prints the scores.
pub const KIND_MIN: f64 = 0.6;

/// How much work a task is: what decides whether company mode takes it
/// (`Decision::company_worthy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Small,
    Medium,
    Large,
}

impl Size {
    const ALL: [(Size, &'static str, &'static str); 3] = [
        (Size::Small, "small", "a question, a quick fix, or a change to one file"),
        (Size::Medium, "medium", "one feature, page, script, game or fix that touches a few files"),
        (
            Size::Large,
            "large",
            "a whole app, website or system with several separate parts (for example pages, a backend, a \
             database, an admin area, payments, tests) that a team would split between people",
        ),
    ];

    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|(s, _, _)| *s == self).map_or("small", |(_, n, _)| n)
    }

    fn from_name(name: &str) -> Option<Size> {
        Self::ALL.iter().find(|(_, n, _)| n.eq_ignore_ascii_case(name)).map(|(s, _, _)| *s)
    }
}

/// A task goes to company mode only when the model gives "large" at least
/// this probability (`Decision::company_worthy`).
///
/// Measured 2026-11-22 on bench/decide_messages.json (67 messages,
/// pplx-decider-flash-v1.3): the 6 whole-app projects scored 99%; two smaller
/// requests it also called large scored 68% ("a real time website that shows
/// what my tool is doing") and 87% ("mere shoes ke liye website bana do").
/// A wrong company costs many times the tokens of one agent and a missed one
/// only means one agent does the work, so the line sits above both. The CEO's
/// staffing step is the last check either way.
pub const SIZE_MIN: f64 = 0.9;

/// The decision about one message.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub kind: Kind,
    /// How sure the model is of `kind` (0 to 1). `None` when the reply
    /// gave no probability, or the user chose the kind: then it counts.
    pub kind_p: Option<f64>,
    /// How much work it is, and how sure the model is of that.
    pub size: Option<Size>,
    pub size_p: Option<f64>,
    /// The skill that fits, when the model was sure enough.
    pub skill: Option<String>,
    /// What the work produces, a name from [`OUTPUTS`].
    pub output: Option<String>,
    /// The model that answered (a dated snapshot, from the response).
    pub model: String,
    /// What the call cost in USD, when the response says.
    pub cost: Option<f64>,
}

impl Decision {
    /// A decision of `kind` with no model behind it (the user chose it).
    pub fn chosen(kind: Kind, model: &str) -> Decision {
        Decision {
            kind,
            kind_p: None,
            size: None,
            size_p: None,
            skill: None,
            output: None,
            model: model.into(),
            cost: None,
        }
    }

    /// Big enough to run as a company without `/company`: build work the
    /// model is sure of, judged large with confidence, in words that ask for
    /// work. A question about a big thing ("how would you build a store?"),
    /// a greeting or a small job never is: they go to one agent, as before.
    pub fn company_worthy(&self, request: &str) -> bool {
        self.kind == Kind::Build
            && self.sure()
            && self.size == Some(Size::Large)
            && self.size_p.is_none_or(|p| p >= SIZE_MIN)
            && !crate::spec::wants_an_answer(request)
    }

    /// The model is sure enough of the kind to act on it (see [`KIND_MIN`]).
    pub fn sure(&self) -> bool {
        self.kind_p.is_none_or(|p| p >= KIND_MIN)
    }

    /// Work in the project (not a question or chat), and the model is sure.
    pub fn is_task(&self) -> bool {
        matches!(self.kind, Kind::Build | Kind::Fix | Kind::Run) && self.sure()
    }

    /// Worth the spec call: build or fix work the model is sure of (a run,
    /// a question or chat is not).
    pub fn needs_spec(&self) -> bool {
        matches!(self.kind, Kind::Build | Kind::Fix) && self.sure()
    }

    /// One line for the brain view's trace.
    pub fn summary(&self) -> String {
        let mut s = self.kind.name().to_string();
        if let Some(p) = self.kind_p {
            s.push_str(&format!(" {:.0}%", p * 100.0));
            if !self.sure() {
                s.push_str(" (unsure: no task)");
            }
        }
        if let Some(o) = self.output.as_ref().filter(|_| self.needs_spec()) {
            s.push_str(&format!(" · {o}"));
        }
        if let Some(size) = self.size.filter(|_| self.is_task()) {
            s.push_str(&format!(" · {}", size.name()));
            if let Some(p) = self.size_p {
                s.push_str(&format!(" {:.0}%", p * 100.0));
            }
        }
        if let Some(k) = &self.skill {
            s.push_str(&format!(" · skill {k}"));
        }
        s.push_str(&format!(" · {}", self.model));
        if let Some(c) = self.cost {
            s.push_str(&format!(" · ${c:.6}"));
        }
        s
    }
}

/// Is this message one to decide about? Slash commands and the app's own
/// messages (`[final check]`, `TURBO-CONTINUE:` …) are not the user asking.
pub fn wanted(message: &str) -> bool {
    let t = message.trim();
    !(t.is_empty() || t.starts_with('/') || t.starts_with('[') || t.starts_with("TURBO-CONTINUE:"))
}

fn clip(s: &str, n: usize) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(n).collect()
}

/// The request body. `context` is the agent's last reply (a follow-up like
/// "do it" means nothing alone); `skills` are (name, description) pairs.
pub fn body(model: &str, message: &str, context: Option<&str>, skills: &[(String, String)]) -> Value {
    let mut state = Map::new();
    state.insert("message".into(), json!(clip(message, 4000)));
    if let Some(c) = context.map(str::trim).filter(|c| !c.is_empty()) {
        state.insert("agent_last_reply".into(), json!(clip(c, 1500)));
    }
    let kinds: Map<String, Value> = Kind::ALL.iter().map(|(_, n, d)| (n.to_string(), json!(d))).collect();
    let mut questions = Map::new();
    questions.insert(
        "kind".into(),
        json!({
            "type": "choice",
            "instructions": "What does the user want from a coding agent with this message? Read `message`; `agent_last_reply` is what the agent said before it.",
            "criteria": kinds,
        }),
    );
    let outputs: Map<String, Value> = OUTPUTS.iter().map(|(n, d, _, _)| (n.to_string(), json!(d))).collect();
    questions.insert(
        "output".into(),
        json!({
            "type": "choice",
            "instructions": "If the message asks for work, what does the finished work produce? (For chat or a question, pick the closest.)",
            "criteria": outputs,
        }),
    );
    let sizes: Map<String, Value> = Size::ALL.iter().map(|(_, n, d)| (n.to_string(), json!(d))).collect();
    questions.insert(
        "size".into(),
        json!({
            "type": "choice",
            "instructions": "If the message asks for work, how much work is it? (For chat or a question, pick small.)",
            "criteria": sizes,
        }),
    );
    let offered: Vec<&(String, String)> =
        skills.iter().filter(|(n, _)| !n.eq_ignore_ascii_case(NO_SKILL)).take(MAX_SKILLS).collect();
    if !offered.is_empty() {
        let mut criteria: Map<String, Value> = offered.iter().map(|(n, d)| (n.clone(), json!(clip(d, 220)))).collect();
        criteria.insert(NO_SKILL.into(), json!("no skill fits, or the message is chat or a question"));
        questions.insert(
            "skill".into(),
            json!({
                "type": "choice",
                "instructions": "Which of the agent's skills has the method for the work this message asks for?",
                "criteria": criteria,
            }),
        );
    }
    json!({ "model": model, "state": state, "questions": questions })
}

/// The decision in a response, or `None` when it is not in the documented
/// shape. A skill the request did not offer is dropped (never trusted).
pub fn parse(v: &Value, skills: &[(String, String)]) -> Option<Decision> {
    let answers = v.get("answers")?;
    let kind_name = answers.pointer("/kind/choice")?.as_str()?;
    let kind = Kind::from_name(kind_name)?;
    // A question's chosen answer's own probability, else its confidence.
    let chosen_p = |question: &str, choice: &str| {
        answers
            .pointer(&format!("/{question}/probabilities/{}", choice.replace('~', "~0").replace('/', "~1")))
            .and_then(Value::as_f64)
            .or_else(|| answers.pointer(&format!("/{question}/confidence")).and_then(Value::as_f64))
    };
    let kind_p = chosen_p("kind", kind_name);
    let size_name = answers.pointer("/size/choice").and_then(Value::as_str);
    let size = size_name.and_then(Size::from_name);
    let size_p = size_name.filter(|_| size.is_some()).and_then(|n| chosen_p("size", n));
    let skill = answers.get("skill").and_then(|s| {
        let name = s.get("choice")?.as_str()?;
        let p = s
            .pointer(&format!("/probabilities/{}", name.replace('~', "~0").replace('/', "~1")))
            .and_then(Value::as_f64)
            .or_else(|| s.get("confidence").and_then(Value::as_f64))
            .unwrap_or(0.0);
        let known = skills.iter().find(|(n, _)| n == name)?;
        (p >= SKILL_MIN && !name.eq_ignore_ascii_case(NO_SKILL)).then(|| known.0.clone())
    });
    let output = answers
        .pointer("/output/choice")
        .and_then(Value::as_str)
        .and_then(|o| OUTPUTS.iter().find(|(n, ..)| *n == o))
        .map(|(n, ..)| n.to_string());
    Some(Decision {
        kind,
        kind_p,
        size,
        size_p,
        skill,
        output,
        model: v.get("model").and_then(Value::as_str).unwrap_or_default().to_string(),
        cost: v.pointer("/usage/cost").and_then(Value::as_f64),
    })
}

fn http() -> &'static reqwest::Client {
    static HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    HTTP.get_or_init(|| reqwest::Client::builder().build().unwrap_or_default())
}

/// Ask the decision model about one message: `cfg.model` first, then each
/// of `cfg.fallback_models` when the one before fails. Each try waits at
/// most `cfg.timeout_ms`.
pub async fn decide(
    cfg: &DecisionCfg,
    key: &str,
    message: &str,
    context: Option<&str>,
    skills: &[(String, String)],
) -> Result<Decision> {
    let url = format!("{}/decisions", cfg.base_url.trim().trim_end_matches('/'));
    let timeout = Duration::from_millis(cfg.timeout_ms.max(200));
    let models = std::iter::once(&cfg.model).chain(&cfg.fallback_models).map(|m| m.trim()).filter(|m| !m.is_empty());
    let mut last = anyhow::anyhow!("no decision model configured");
    for model in models {
        match ask(&url, key, timeout, &body(model, message, context, skills), skills).await {
            Ok(d) => return Ok(d),
            Err(e) => last = e.context(format!("decision model {model}")),
        }
    }
    Err(last)
}

async fn ask(url: &str, key: &str, timeout: Duration, body: &Value, skills: &[(String, String)]) -> Result<Decision> {
    let resp = http()
        .post(url)
        .bearer_auth(key)
        .timeout(timeout)
        .header("X-Title", "opencode-rust")
        .json(body)
        .send()
        .await
        .context("sending the decision request")?;
    let status = resp.status();
    let text = resp.text().await.context("reading the decision reply")?;
    if !status.is_success() {
        anyhow::bail!("HTTP {status}: {}", clip(&text, 300));
    }
    let v: Value = serde_json::from_str(&text).context("the decision reply is not JSON")?;
    parse(&v, skills).with_context(|| format!("the decision reply has no answers: {}", clip(&text, 300)))
}

/// The work spec for `request`, built from the decision with no model call:
/// the goal in the user's own words, the output and done-when checks of
/// the chosen output kind, and the skill. `None` when the decision is not
/// build or fix work, or named no output kind.
pub fn spec(d: &Decision, request: &str) -> Option<crate::spec::Spec> {
    if !d.needs_spec() {
        return None;
    }
    let (name, _, output, checks) = OUTPUTS.iter().find(|(n, ..)| Some(*n) == d.output.as_deref())?;
    let goal: String = clip(request, 300);
    Some(crate::spec::Spec {
        goal: if goal.chars().count() == 300 { format!("{goal}…") } else { goal },
        output: output.to_string(),
        done_when: checks.iter().map(|c| c.to_string()).collect(),
        assuming: Vec::new(),
        design: (*name == "web_page").then(|| {
            "before building, choose who it is for, the mood and a visual direction (palette, type, \
             layout) that fits this product; follow the skill's method when one is named"
                .to_string()
        }),
        skills: d.skill.iter().cloned().collect(),
    })
}

/// What the worker is told when no spec is written but a skill fits. A
/// guess, with the way out for a question the word rule missed.
pub fn skill_note(skill: &str, path: &std::path::Path) -> String {
    format!(
        "The decision model picked the skill that fits this request: `{skill}`. If it asks for work, read `{}` \
         first and follow its method. If the user only asked a question, answer it and change no files.",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skills() -> Vec<(String, String)> {
        vec![
            ("frontend-design".into(), "Build pages and sites that look designed".into()),
            ("debugging".into(), "Find the cause of a bug before fixing it".into()),
        ]
    }

    #[test]
    fn the_body_has_the_documented_shape() {
        let b = body("m", "fix the  login\nbutton", Some("I made the page."), &skills());
        assert_eq!(b["model"], "m");
        assert_eq!(b["state"]["message"], "fix the login button");
        assert_eq!(b["state"]["agent_last_reply"], "I made the page.");
        assert_eq!(b["questions"]["kind"]["type"], "choice");
        assert_eq!(b["questions"]["kind"]["criteria"].as_object().unwrap().len(), 5);
        assert!(b.pointer("/questions/needs_plan").is_none());
        let sk = b["questions"]["skill"]["criteria"].as_object().unwrap();
        assert!(sk.contains_key("frontend-design") && sk.contains_key(NO_SKILL));
        // No skills: no skill question (an empty choice is not a question).
        assert!(body("m", "hi", None, &[]).pointer("/questions/skill").is_none());
        assert!(body("m", "hi", None, &[]).pointer("/state/agent_last_reply").is_none());
        let sizes = b["questions"]["size"]["criteria"].as_object().unwrap();
        assert_eq!(sizes.keys().map(String::as_str).collect::<Vec<_>>(), ["large", "medium", "small"]);
    }

    /// Company mode starts on its own only for big build work in words that
    /// ask for it: never for a greeting, a question (also one about a big
    /// thing), a small job, or when the model is unsure.
    #[test]
    fn only_large_build_work_is_company_worthy() {
        let reply = |kind: &str, kind_p: f64, size: &str, size_p: f64| {
            json!({"answers": {
                "kind": {"choice": kind, "probabilities": {kind: kind_p}},
                "size": {"choice": size, "probabilities": {size: size_p}}
            }})
        };
        let store = "build me a full online clothing store with a cart, checkout, an admin panel and order emails";
        let big = parse(&reply("build", 0.95, "large", 0.9), &[]).unwrap();
        assert_eq!((big.size, big.size_p), (Some(Size::Large), Some(0.9)));
        assert!(big.company_worthy(store));
        assert!(big.summary().contains("large 90%"), "{}", big.summary());
        // The words ask a question: one agent answers it.
        assert!(!big.company_worthy("how would you build a full online store with cart and checkout?"));
        assert!(!big.company_worthy("who are you"));
        // Smaller work, a fix, a run, or a model that is unsure: one agent.
        assert!(!parse(&reply("build", 0.95, "medium", 0.9), &[]).unwrap().company_worthy(store));
        assert!(!parse(&reply("fix", 0.95, "large", 0.9), &[]).unwrap().company_worthy(store));
        assert!(!parse(&reply("run", 0.95, "large", 0.9), &[]).unwrap().company_worthy(store));
        assert!(!parse(&reply("build", 0.95, "large", 0.5), &[]).unwrap().company_worthy(store));
        assert!(!parse(&reply("build", 0.5, "large", 0.9), &[]).unwrap().company_worthy(store));
        // No size in the reply (an older model), or one the user chose: never.
        assert!(!parse(&json!({"answers": {"kind": {"choice": "build"}}}), &[]).unwrap().company_worthy(store));
        assert!(!Decision::chosen(Kind::Build, "you").company_worthy(store));
    }

    #[test]
    fn a_reply_is_read() {
        let v = json!({
            "model": "typesafe/jev-1.14-20261001",
            "answers": {
                "kind": {"type": "choice", "choice": "build", "confidence": 0.9, "probabilities": {"build": 0.95}},
                "skill": {"type": "choice", "choice": "frontend-design", "confidence": 0.7,
                          "probabilities": {"frontend-design": 0.8, "none": 0.2}}
            },
            "usage": {"input_tokens": 600, "output_tokens": 40, "cost": 0.000006}
        });
        let d = parse(&v, &skills()).unwrap();
        assert_eq!(d.kind, Kind::Build);
        assert!(d.needs_spec() && d.is_task());
        assert_eq!(d.kind_p, Some(0.95));
        assert_eq!(d.skill.as_deref(), Some("frontend-design"));
        assert_eq!(d.cost, Some(0.000006));
        assert!(d.summary().contains("skill frontend-design"));
    }

    /// A kind the model is unsure of is no task: no plan, no skill note.
    /// A question taken for a fix at 51% used to get a plan and the final
    /// check, and the model then built what nobody asked for.
    #[test]
    fn an_unsure_kind_is_no_task() {
        let reply = |p: f64| {
            json!({"answers": {"kind": {"choice": "fix", "confidence": 0.9,
                                        "probabilities": {"fix": p, "question": 1.0 - p}}}})
        };
        let torn = parse(&reply(0.51), &[]).unwrap();
        assert_eq!(torn.kind, Kind::Fix);
        assert_eq!(torn.kind_p, Some(0.51), "the kind's own probability, not the reply's confidence");
        assert!(!torn.sure() && !torn.needs_spec() && !torn.is_task());
        assert!(torn.summary().starts_with("fix 51% (unsure: no task)"), "{}", torn.summary());
        let sure = parse(&reply(KIND_MIN), &[]).unwrap();
        assert!(sure.needs_spec() && sure.is_task());
        // Only a confidence: that is used.
        let v = json!({"answers": {"kind": {"choice": "build", "confidence": 0.3}}});
        assert!(!parse(&v, &[]).unwrap().needs_spec());
        // The user's own choice is never in doubt.
        assert!(Decision::chosen(Kind::Build, "you").needs_spec());
    }

    #[test]
    fn weak_unknown_or_none_skills_are_dropped() {
        let reply = |choice: &str, p: f64| {
            json!({"answers": {
                "kind": {"choice": "run"},
                "skill": {"choice": choice, "probabilities": {choice: p}}
            }})
        };
        assert_eq!(parse(&reply("debugging", 0.3), &skills()).unwrap().skill, None);
        assert_eq!(parse(&reply("made-up", 0.9), &skills()).unwrap().skill, None);
        assert_eq!(parse(&reply(NO_SKILL, 0.9), &skills()).unwrap().skill, None);
        let d = parse(&reply("debugging", 0.6), &skills()).unwrap();
        assert_eq!(d.skill.as_deref(), Some("debugging"));
        // A one-step action: a task, but no plan.
        assert!(d.is_task() && !d.needs_spec());
    }

    #[test]
    fn chat_and_questions_get_no_spec_and_bad_replies_are_none() {
        let v = json!({"answers": {"kind": {"choice": "chat"}}});
        let d = parse(&v, &[]).unwrap();
        assert!(!d.needs_spec() && !d.is_task());
        assert!(parse(&json!({"error": {"message": "nope"}}), &[]).is_none());
        assert!(parse(&json!({"answers": {"kind": {"choice": "dance"}}}), &[]).is_none());
    }

    #[test]
    fn the_spec_comes_from_the_output_kind() {
        let reply = |kind: &str, output: &str| {
            json!({"answers": {
                "kind": {"choice": kind}, "output": {"choice": output},
                "skill": {"choice": "frontend-design", "probabilities": {"frontend-design": 0.9}}
            }})
        };
        let d = parse(&reply("build", "web_page"), &skills()).unwrap();
        let s = spec(&d, "create a landing page for my shoe store").unwrap();
        assert_eq!(s.goal, "create a landing page for my shoe store");
        assert!(s.done_when.iter().any(|c| c.contains("check_page")));
        assert!(s.design.is_some());
        assert_eq!(s.skills, vec!["frontend-design".to_string()]);
        // The worker and the final check read it like a model-written spec.
        assert!(crate::spec::for_model(&s).contains("check_page"));
        let fix = spec(&parse(&reply("fix", "bug_fix"), &skills()).unwrap(), "the timer doesnt pause").unwrap();
        assert!(fix.done_when.iter().any(|c| c.contains("reproduced")) && fix.design.is_none());
        // No spec for a run or a question, or an output kind not offered.
        assert!(spec(&parse(&reply("run", "script_cli"), &skills()).unwrap(), "run it").is_none());
        assert!(spec(&parse(&reply("build", "poem"), &skills()).unwrap(), "x").is_none());
        // Every output kind has an output line and 2+ checks.
        assert!(OUTPUTS.iter().all(|(_, d, o, c)| !d.is_empty() && !o.is_empty() && c.len() >= 2));
        assert_eq!(
            body("m", "x", None, &[])["questions"]["output"]["criteria"].as_object().unwrap().len(),
            OUTPUTS.len()
        );
    }

    #[test]
    fn only_the_users_own_messages_are_decided() {
        assert!(wanted("build me a landing page"));
        assert!(!wanted("/review"));
        assert!(!wanted("[final check] prove each item"));
        assert!(!wanted("TURBO-CONTINUE: keep going"));
        assert!(!wanted("   "));
    }

    /// The whole call against a local stand-in of the Decisions API: the
    /// first model fails (gone), the fallback answers.
    #[tokio::test]
    async fn a_failed_model_falls_back_to_the_next() {
        use axum::{routing::post, Json, Router};
        let app = Router::new().route(
            "/api/alpha/decisions",
            post(|headers: axum::http::HeaderMap, Json(b): Json<Value>| async move {
                assert_eq!(headers.get("authorization").unwrap(), "Bearer sk-test");
                if b["model"] == "gone/model" {
                    return (axum::http::StatusCode::NOT_FOUND, Json(json!({"error": {"message": "no such model"}})));
                }
                assert_eq!(b["state"]["message"], "add a pricing page to the site");
                (
                    axum::http::StatusCode::OK,
                    Json(json!({
                        "model": b["model"],
                        "answers": {
                            "kind": {"type": "choice", "choice": "build"},
                            "skill": {"type": "choice", "choice": "frontend-design", "probabilities": {"frontend-design": 0.9}}
                        },
                        "usage": {"cost": 0.000001}
                    })),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg = DecisionCfg {
            model: "gone/model".into(),
            fallback_models: vec!["cheap/decider".into()],
            base_url: format!("http://{addr}/api/alpha"),
            ..DecisionCfg::default()
        };
        let d = decide(&cfg, "sk-test", "add a pricing page to the site", None, &skills()).await.unwrap();
        assert_eq!(d.model, "cheap/decider");
        assert!(d.needs_spec());
        assert_eq!(d.skill.as_deref(), Some("frontend-design"));

        // Every model failing is an error the caller falls back from.
        let all_gone = DecisionCfg { fallback_models: vec![], ..cfg };
        let e = decide(&all_gone, "sk-test", "x", None, &[]).await.unwrap_err();
        assert!(format!("{e:#}").contains("404"), "{e:#}");
    }
}
