//! The departments, the CEO's staffing step and the automatic start
//! (`auto`). Moved from `company.rs` (H-company-split, no logic change).

use super::report::say;
use super::text::first_json;
use super::{run_company_as, Outcome};
use crate::agents::{self, AgentMode, SubagentDef};
use crate::db::Part;
use crate::server::{core_log, one_shot, tagged, Shared};
use anyhow::Result;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dept {
    Product,
    Research,
    Engineering,
    Design,
    Qa,
}

impl Dept {
    /// In the order they act: what done means and the facts, then the
    /// plans, then the check.
    pub(super) const ALL: [Dept; 5] = [Dept::Product, Dept::Research, Dept::Engineering, Dept::Design, Dept::Qa];

    pub fn name(self) -> &'static str {
        match self {
            Dept::Product => "product",
            Dept::Research => "research",
            Dept::Engineering => "engineering",
            Dept::Design => "design",
            Dept::Qa => "qa",
        }
    }

    fn parse(s: &str) -> Option<Dept> {
        let s = s.trim().to_ascii_lowercase();
        Dept::ALL.into_iter().find(|d| d.name() == s || (*d == Dept::Qa && s == "quality"))
    }

    /// Its director writes work orders and reviews the workers.
    pub(super) fn plans_work(self) -> bool {
        matches!(self, Dept::Engineering | Dept::Design)
    }

    /// The director's role. Not in the `spawn` tool's list: only this
    /// pipeline starts it. `read_only` is false although it cannot edit:
    /// that flag would move it to `provider.small_model`, and a director's
    /// plan decides the whole run.
    pub(super) fn director(self) -> SubagentDef {
        let (system, tools): (&str, &[&str]) = match self {
            Dept::Product => (PRODUCT_DIRECTOR, agents::READ_TOOLS),
            Dept::Research => (RESEARCH_DIRECTOR, agents::READ_TOOLS),
            Dept::Engineering => (ENGINEERING_DIRECTOR, agents::READ_TOOLS),
            Dept::Design => (DESIGN_DIRECTOR, agents::READ_TOOLS),
            Dept::Qa => (QA_DIRECTOR, QA_TOOLS),
        };
        SubagentDef::builtin(&format!("{}-director", self.name()), "", system, Some(tools), false)
    }

    /// A worker of this department: the built-in `worker`, named after its
    /// department so the agents panel and the reports show who it works
    /// for. Always in the shared folder, never an isolated worktree: the
    /// directors and QA must see the change, and an order that follows
    /// another builds on it. File ownership and waves keep workers apart.
    pub(super) fn worker(self) -> SubagentDef {
        let mut role = agents::find_subagent("worker").expect("`worker` is built in");
        role.name = format!("{}-worker", self.name());
        role.isolate = Some(false);
        role
    }
}

/// QA reads, runs the tests and looks at pages; it does not edit.
const QA_TOOLS: &[&str] = &["read", "list", "glob", "grep", "bash", "check_page"];

pub const CEO_STAFFING: &str = "You are the CEO of a small software company. Decide how to staff the user's task. \
Reply ONLY with JSON: {\"company\": true or false, \"departments\": [names], \"why\": \"one line\"}.\n\
company is false when one agent can do it in one go: a question, a small fix, a change to one file. \
Departments: \"product\" (says what done means; for almost every task), \"research\" (only when facts \
from documentation or the web are needed), \"engineering\" (code), \"design\" (only when the task has \
a page or a screen), \"qa\" (always).";

const PRODUCT_DIRECTOR: &str = "You are the Product director of a software company. You decide what \
\"done\" means for the task. Read the code the task is about, then reply with the acceptance list \
only: at most 8 numbered points, each something that can be checked (a command to run, a test, \
something to look at). You cannot modify files.";

const RESEARCH_DIRECTOR: &str = "You are the Research director of a software company. Find the facts \
the task depends on, in the documentation, on the web and in the code. Reply with at most 10 facts, \
each with where you found it (URL or file:line). Say clearly what you could not confirm. You \
cannot modify files.";

const ENGINEERING_DIRECTOR: &str = "You are the Engineering director of a software company. You do \
not write code: you split the work into work orders for your workers, and later you check their \
work. Read the code first. You cannot modify files.";

const DESIGN_DIRECTOR: &str = "You are the Design director of a software company. You own what the \
user sees: layout, wording, states, how it looks on a phone. You do not write code: you split the \
interface work into work orders for your workers, and later you check their work. Read the \
existing pages and styles first. You cannot modify files.";

const QA_DIRECTOR: &str = "You are the QA director of a software company. You are independent of \
the people who did the work. Check the finished work against the acceptance list: read the changed \
files, run the tests or the build when you can, try to break it. Start with exactly \
\"VERDICT: PASS\" or \"VERDICT: FAIL\", then at most 5 short points, each real problem with \
file:line. Do not edit files.";

/// What the CEO decided about a task.
#[derive(Debug, PartialEq)]
pub struct Staffing {
    pub company: bool,
    pub depts: Vec<Dept>,
    pub why: String,
}

/// Company mode without `/company` (`agent.auto_company`): run `request` as
/// a company when the decision model judged it large build work
/// (`Decision::company_worthy`) and the chat may: a top-level chat (not an
/// agent's own chat), build mode, Habi's own prompt. The CEO's staffing step
/// is the last check. How the run ended, or `None`: run the message as a
/// normal one after all (nothing was stored or started).
pub async fn auto(
    st: &Shared,
    session_id: &str,
    request: &str,
    decision: Option<&crate::decide::Decision>,
    abort: Arc<AtomicBool>,
) -> Option<std::result::Result<Option<String>, String>> {
    decision.filter(|d| d.company_worthy(request))?;
    if !st.cfg.agent.auto_company || st.own_prompt_only() || st.mode_for(session_id) == AgentMode::Plan {
        return None;
    }
    // A message typed in an agent's own chat is a follow-up for that agent,
    // not a new project.
    let sid = session_id.to_string();
    let parent = st.db.run(move |db| Ok(db.get_session(&sid)?.and_then(|s| s.parent_id))).await.ok().flatten();
    if parent.is_some() {
        return None;
    }
    // New (B-ceo-1, qa #31): nothing about a company is said before the
    // CEO says yes (the "big project" Note went): `decide` says one line
    // after the yes, and a hand-back says nothing in the chat.
    match run_company_as(st, session_id, request, request, false, abort.clone()).await {
        Ok(Outcome::Done(_)) => Some(Ok(None)),
        Ok(Outcome::Small(_)) => None,
        Err(_) if abort.load(Ordering::SeqCst) => Some(Err(crate::server::RUN_STOPPED.to_string())),
        Err(e) => Some(Err(format!("company failed: {e:#}"))),
    }
}

/// Step 1 of a run, extracted from `run_company_as` (H-company-split): the
/// CEO sizes the task and picks the departments. `Err` with the CEO's
/// reason when one agent is enough (nothing was stored); otherwise `said`
/// is stored as the user's message and the departments are streamed.
///
/// New (B-ceo-1, qa #30 #35): `asked` is true when the owner asked for a
/// company (`/company`, the Company button, an intake answer). Then the CEO
/// calling it small does not hand it back (the intake asked the owner
/// instead, F-ceo-5) and an unreadable reply staffs the usual three. Under
/// `auto` (`asked` false) an unreadable reply or a failed CEO call means one
/// agent with nothing stored: a guess must never start a dozen agents. A
/// Stop is checked first and stays a Stop: it never becomes a one-agent run.
pub(super) async fn decide(
    st: &Shared,
    session_id: &str,
    goal: &str,
    said: &str,
    asked: bool,
    abort: &AtomicBool,
) -> Result<std::result::Result<Staffing, String>> {
    if abort.load(Ordering::SeqCst) {
        anyhow::bail!("stopped");
    }
    // 1. STAFFING — the CEO sizes the task and picks the departments.
    if asked {
        say(st, session_id, format!("[company] staffing: {goal}\n"));
    }
    let reply = match tagged("company", session_id, one_shot(st, CEO_STAFFING, goal, abort, false)).await {
        Ok(reply) => reply,
        Err(e) if asked || abort.load(Ordering::SeqCst) => return Err(e),
        Err(e) => {
            core_log(&format!("[company] CEO call failed ({e:#}): one agent"));
            return Ok(Err(String::new()));
        }
    };
    let staffing = match read_staffing(&reply) {
        Some(staffing) => staffing,
        None if asked => parse_staffing(&reply),
        None => {
            core_log("[company] CEO reply unreadable: one agent");
            return Ok(Err(String::new()));
        }
    };
    if !staffing.company && !asked {
        core_log(&format!("[company] CEO: one agent ({})", staffing.why));
        return Ok(Err(staffing.why));
    }
    // New (QA M1): an empty `said` was already stored (the intake saves
    // the owner's answer before the company starts).
    if !said.is_empty() {
        let (sid, text) = (session_id.to_string(), said.to_string());
        st.db.run(move |db| db.add_message(&sid, "user", &[Part::Text { text }])).await?;
    }
    let names: Vec<&str> = staffing.depts.iter().map(|d| d.name()).collect();
    if asked {
        say(st, session_id, format!("[company] departments: {}\n", names.join(", ")));
    } else {
        let why = if staffing.why.is_empty() { String::new() } else { format!(" ({})", staffing.why) };
        say(st, session_id, format!("[company] running this as a company: {}{why}\n", names.join(", ")));
    }
    Ok(Ok(staffing))
}

/// The CEO's decision. A reply that cannot be read staffs the usual three:
/// the user asked for a company. Someone always plans the work, Product
/// always says what done means, and QA always checks it.
pub fn parse_staffing(text: &str) -> Staffing {
    read_staffing(text).unwrap_or_else(|| Staffing {
        company: true,
        depts: vec![Dept::Product, Dept::Engineering, Dept::Qa],
        why: String::new(),
    })
}

/// [`parse_staffing`], or `None` when the reply holds no staffing JSON.
/// New (B-ceo-1): `auto` must tell "unreadable" from "yes".
pub(super) fn read_staffing(text: &str) -> Option<Staffing> {
    let reply = first_json(text, '{', |v| v.get("company").is_some() || v.get("departments").is_some())?;
    let named: Vec<Dept> = reply
        .get("departments")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).filter_map(Dept::parse).collect())
        .unwrap_or_default();
    let mut depts: Vec<Dept> = Dept::ALL.into_iter().filter(|d| named.contains(d)).collect();
    if !depts.iter().any(|d| d.plans_work()) {
        depts.push(Dept::Engineering);
    }
    // New (B-ceo-1, qa #29): Product writes the acceptance list that the
    // workers read and QA checks; without it QA checks against nothing. A
    // code rule like QA's, so a CEO prompt change can never drop it.
    for always in [Dept::Product, Dept::Qa] {
        if !depts.contains(&always) {
            depts.push(always);
        }
    }
    depts.sort_by_key(|d| Dept::ALL.iter().position(|a| a == d));
    Some(Staffing {
        company: reply.get("company").and_then(Value::as_bool).unwrap_or(true),
        depts,
        why: reply.get("why").and_then(Value::as_str).unwrap_or("").trim().to_string(),
    })
}
