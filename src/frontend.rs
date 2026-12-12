//! Command steps that the frontends (headless runner, TUI runner, desktop
//! app) do the same way; only how each reports the outcome differs.

use crate::{agents::AgentMode, gitsnap::Manifest, mission::Mission, server};
use std::path::PathBuf;
use std::sync::Arc;

/// `/undo`, `/undo --force` (`force`) or `/redo` (`redo`): restore a git
/// snapshot off the async runtime (it runs subprocesses).
pub async fn run_snapshot(
    ws: PathBuf,
    sd: PathBuf,
    redo: bool,
    force: bool,
) -> Result<anyhow::Result<Option<Manifest>>, tokio::task::JoinError> {
    tokio::task::spawn_blocking(move || {
        if redo {
            crate::gitsnap::redo(&ws, &sd)
        } else if force {
            crate::gitsnap::undo_anyway(&ws, &sd)
        } else {
            crate::gitsnap::undo(&ws, &sd)
        }
    })
    .await
}

/// `/turbo`: a prompt with it forces turbo ON; bare `/turbo` toggles.
/// The core is the authority. Returns whether turbo is now on.
pub fn switch_turbo(st: &server::AppState, with_prompt: bool) -> bool {
    if with_prompt {
        st.set_perm_mode(server::PermissionMode::Turbo);
        true
    } else {
        st.toggle_turbo()
    }
}

/// `/team <goal>`: registered in `busy` (New B-06), so a new prompt or an
/// abort stops it instead of running in parallel. Ends with RunFinished.
pub async fn kick_team(st: &Arc<server::AppState>, sid: String, goal: String) {
    st.kick_task(sid, move |st2, sid2, abort| async move {
        let (ok, message) = match crate::team::run_team(&st2, &sid2, &goal, abort).await {
            Ok(s) => (true, Some(s.lines().last().unwrap_or("team done").to_string())),
            Err(e) => (false, Some(format!("team failed: {e}"))),
        };
        let _ = st2.events.send(server::ServerEvent::RunFinished { session_id: sid2, ok, message });
    })
    .await;
}

/// `/company <goal>` and the Company button: company mode (crate::company),
/// registered in `busy` like /team. New (F-ceo-5): the CEO first asks the
/// owner a few questions (`company::intake`); then this run ends, and the
/// answer, the owner's next message, starts the company
/// (`intake::resume` in `server::run_agent`).
pub async fn kick_company(st: &Arc<server::AppState>, sid: String, goal: String) {
    kick_company_with(st, sid, goal, true).await
}

/// [`kick_company`] without the intake: for headless runs, where nobody
/// can answer a question (New, F-ceo-5).
pub async fn kick_company_now(st: &Arc<server::AppState>, sid: String, goal: String) {
    kick_company_with(st, sid, goal, false).await
}

async fn kick_company_with(st: &Arc<server::AppState>, sid: String, goal: String, intake: bool) {
    st.kick_task(sid, move |st2, sid2, abort| async move {
        // New (QA M1, second route): the request is saved before anything
        // can stop or refuse it, and that closes an older open intake.
        // Saved later, a Stop during this intake call, the plan-mode refusal
        // or a failed CEO call left the old intake open, and the owner's
        // next plain message started a company on the old goal.
        let (s, said) = (sid2.clone(), format!("/company {goal}"));
        let saved = st2.db.run(move |db| db.add_message(&s, "user", &[crate::db::Part::Text { text: said }])).await;
        if let Err(e) = saved {
            st2.finish_run(&sid2, &abort, Err(format!("company failed: {e:#}"))).await;
            return;
        }
        if intake {
            match crate::company::intake::start(&st2, &sid2, &goal, &abort).await {
                Ok(crate::company::intake::Start::Go) => {}
                Ok(crate::company::intake::Start::Asked) => {
                    st2.finish_run(&sid2, &abort, Ok(None)).await;
                    return;
                }
                // Only a Stop ends the intake with an error.
                Err(_) => {
                    st2.finish_run(&sid2, &abort, Err(server::RUN_STOPPED.to_string())).await;
                    return;
                }
            }
        }
        let (ok, message) = match crate::company::intake::run_saved(&st2, &sid2, &goal, abort.clone()).await {
            Ok(crate::company::Outcome::Small(why)) => {
                let why = if why.is_empty() { String::new() } else { format!(" ({why})") };
                let text = format!("[company] one agent is enough for this{why}: running it as a normal message\n");
                let _ = st2.events.send(server::ServerEvent::AssistantDelta { session_id: sid2.clone(), text });
                return server::run_agent(&st2, &sid2, &goal, abort).await;
            }
            // New (T-R2): the run's headline (`company::take_headline`, made
            // by `report::headline`, the same line the automatic path in
            // server::run ends with). Before, this was the summary's
            // "[company] QA: <QA's first line>", which said nothing about
            // open or unreviewed work.
            Ok(crate::company::Outcome::Done(_)) => {
                let headline = crate::company::take_headline(&sid2).unwrap_or_else(|| "company done".to_string());
                (true, Some(headline))
            }
            Err(e) => (false, Some(format!("company failed: {e}"))),
        };
        let _ = st2.events.send(server::ServerEvent::RunFinished { session_id: sid2, ok, message });
    })
    .await;
}

/// `/skill install <path|url>`: vet, install and bake a skill, as the
/// chat's current run (so it can be stopped). The report streams into the chat.
pub async fn kick_skill_install(st: &Arc<server::AppState>, sid: String, src: String) {
    st.kick_task(sid, move |st2, sid2, abort| async move {
        match server::install_skill_flow(&st2, &src, &abort).await {
            Ok(report) => {
                let _ = st2.events.send(server::ServerEvent::AssistantDelta { session_id: sid2, text: report });
            }
            Err(e) => {
                let _ = st2.events.send(server::ServerEvent::RunFinished {
                    session_id: sid2,
                    ok: false,
                    message: Some(format!("skill install failed: {e:#}")),
                });
            }
        }
    })
    .await;
}

/// `/diff [id|n]`: this chat against its parent or another chat. Blocking
/// (DB reads): call it off the async threads.
pub fn diff_report(st: &server::AppState, sid: &str, arg: Option<&str>) -> String {
    let target = match arg {
        Some(a) => crate::sessions::resolve_session(&st.db, a),
        None => st
            .db
            .get_session(sid)
            .ok()
            .flatten()
            .and_then(|s| s.parent_id)
            .ok_or_else(|| anyhow::anyhow!("no parent session - pass one: /diff <id|index>")),
    };
    match target.and_then(|t| crate::sessions::diff_sessions(&st.db, sid, &t)) {
        Ok(d) => d,
        Err(e) => format!("[error] diff: {e:#}"),
    }
}

/// Start a mission. An explore (read-only) mission reads and reports: one
/// run in plan mode (`announce_plan` tells the chat plan mode is now on).
/// Any other kind runs in mission mode: step by step until the goal is met.
pub async fn start_mission(st: &Arc<server::AppState>, sid: String, mission: Mission, announce_plan: bool) {
    if mission.kind.read_only() {
        st.set_mode(&sid, AgentMode::Plan);
        if announce_plan {
            let _ = st.events.send(server::ServerEvent::Note {
                session_id: sid.clone(),
                text: "explore mission: plan mode (read-only) is on; /build switches back".into(),
            });
        }
        st.kick_run(sid, mission.briefing()).await;
    } else {
        st.kick_mission(sid, Some(mission.goal_for_mission_mode())).await;
    }
}
