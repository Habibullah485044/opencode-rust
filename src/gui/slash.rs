//! Built-in `/` commands the desktop app runs itself.

use super::*;

/// Built-in commands the desktop app runs itself (name, arguments, help),
/// also offered by the composer's `/` autocomplete.
pub const GUI_COMMANDS: &[(&str, &str, &str)] = &[
    ("help", "", "List these commands"),
    ("new", "", "Start a new chat in this project"),
    ("clear", "", "Clear the view (the chat's history is kept)"),
    ("plan", "", "Plan mode: read-only, the agent proposes a plan"),
    ("build", "", "Build mode: the agent changes files (default)"),
    ("model", "[id]", "Show the model, or switch to another one"),
    ("usage", "", "Tokens used, and how much came from the cache"),
    ("gaps", "", "Tasks no skill covered, most asked first"),
    ("permissions", "[revoke <n> | clear]", "List or take back saved \"always allow\" answers"),
    ("compact", "", "Summarize old messages to make room"),
    ("review", "", "Review the uncommitted changes"),
    ("deep", "[n] <task>", "Try the task n times (default 3) in separate copies, keep the best checked one"),
    (
        "mission",
        "<goal> | status | stop | resume",
        "Mission mode: works on the goal step by step, on its own, until it is done",
    ),
    ("undo", "", "Put the files back as they were before the last run"),
    ("redo", "", "Re-apply what /undo put back"),
    ("init", "", "Write a starter AGENTS.md for this project"),
    ("export", "[path]", "Save this chat as Markdown in the project"),
    ("stop", "", "Stop the run (same as the Stop button)"),
    ("parallel", "<task>", "Same as /deep 2 <task>"),
    ("team", "<goal>", "Plan, run workers in parallel, review, sum up"),
    ("company", "<goal>", "A CEO, directors and workers on one large task"),
    ("turbo", "[prompt]", "Full access, no approvals, keeps working on its own"),
    ("todos", "", "Show this chat's todo list"),
    ("debt", "", "Laziness Meter: lines added and deleted, reuse hints"),
    ("ponytail", "[level]", "Ponytail rules: show, or set lite / full / ultra / off"),
    ("skills", "", "List the loaded skills"),
    ("skill", "install <path|url>", "Vet, install and bake in a skill"),
    ("sessions", "", "List the chats (/resume <n> opens one)"),
    ("resume", "<id|n>", "Open another chat"),
    ("fork", "", "Copy this chat and continue in the copy"),
    ("diff", "[id|n]", "Compare this chat with its parent or another chat"),
    ("edit", "<file> <what>", "Terminal app only; here, ask the agent in the chat"),
    ("quit", "", "Close the window to quit"),
];

/// Run `line` when it is one of `GUI_COMMANDS`. False = not one of them:
/// it goes to the agent (project commands are resolved by the core).
pub(super) fn gui_command(
    gs: &mut GuiState,
    st: &Arc<server::AppState>,
    rt: &tokio::runtime::Handle,
    line: &str,
) -> bool {
    let Some(rest) = line.trim().strip_prefix('/') else { return false };
    let (name, arg) = rest.split_once(char::is_whitespace).map_or((rest, ""), |(n, a)| (n, a.trim()));
    if !GUI_COMMANDS.iter().any(|(n, _, _)| *n == name) {
        return false;
    }
    let sid = gs.session.clone().unwrap_or_default();
    let root = chat_root(gs, st);
    let say = |gs: &mut GuiState, text: String| gs.push(EntryKind::System, text);
    gs.push(EntryKind::User, format!("\u{203a} /{rest}"));
    match name {
        "help" => {
            let list: Vec<String> = GUI_COMMANDS
                .iter()
                .map(|(n, a, h)| format!("/{n}{}{a} — {h}", if a.is_empty() { "" } else { " " }))
                .collect();
            say(gs, format!("Commands:\n{}\nProject commands from .opencode/commands work too.", list.join("\n")));
        }
        "new" => {
            let project = gs.current_project();
            open_new_chat(gs, st, project);
        }
        "clear" => {
            gs.entries.clear();
            say(gs, "View cleared — the chat's history is kept.".into());
        }
        "plan" | "build" => {
            let mode = if name == "plan" { crate::agents::AgentMode::Plan } else { crate::agents::AgentMode::Build };
            st.set_mode(&sid, mode);
            say(gs, format!("{} mode for this chat.", if name == "plan" { "Plan" } else { "Build" }));
        }
        "model" if arg.is_empty() => {
            let current = gs.settings.model.clone();
            say(gs, format!("Model: {current}. Switch with /model <id>, or open Settings (Ctrl+,)."));
        }
        "model" => {
            let (st2, model) = (st.clone(), arg.to_string());
            rt.spawn(async move { st2.set_model(&model).await });
            gs.settings.model = arg.to_string();
            say(gs, format!("Model switched to {arg} (until restart; Settings keeps it)."));
        }
        // A few quick DB queries: answered right here.
        "permissions" => {
            let text = st.permissions_command(&sid, arg);
            say(gs, text);
        }
        "gaps" => {
            let text = crate::gaps::report(&st.state_dir);
            say(gs, text);
        }
        "usage" => {
            // T-070: the report builds the whole system prompt (repo map,
            // skills) and runs three queries — not on the GUI thread. It
            // comes back as a note, like /compact's.
            let (st2, sid2) = (st.clone(), sid.clone());
            rt.spawn_blocking(move || {
                let text = st2.usage_report(&sid2);
                let _ = st2.events.send(ServerEvent::Note { session_id: sid2, text });
            });
        }
        "compact" => {
            let st2 = st.clone();
            let sid2 = sid.clone();
            rt.spawn(async move {
                let abort = std::sync::atomic::AtomicBool::new(false);
                let text = match crate::compact::compact(&st2, &sid2, &abort).await {
                    Ok(o) => format!("Compacted: {} old message(s) summarized, {} kept.", o.removed, o.kept),
                    Err(e) => format!("Not compacted: {e:#}"),
                };
                let _ = st2.events.send(ServerEvent::Note { session_id: sid2, text });
            });
            say(gs, "Compacting…".into());
        }
        "review" => {
            let st2 = st.clone();
            let sid2 = sid.clone();
            rt.spawn(async move { st2.kick_review(sid2).await });
            gs.busy = true;
        }
        "mission" => match crate::commands::classify(line) {
            Some(crate::commands::Command::MissionCtl(what)) if what == "status" => {
                // T-147: read off this thread; it comes back as a note.
                let (st2, sid2) = (st.clone(), sid.clone());
                rt.spawn(async move {
                    let text = server::mission_report(&st2, &sid2).await;
                    let _ = st2.events.send(ServerEvent::Note { session_id: sid2, text });
                });
            }
            Some(crate::commands::Command::MissionCtl(what)) if what == "stop" => {
                let (st2, sid2) = (st.clone(), sid.clone());
                rt.spawn(async move { st2.abort_run(&sid2).await });
                say(gs, "Stopping the mission — /mission resume carries on.".into());
            }
            Some(crate::commands::Command::MissionCtl(_)) => {
                let (st2, sid2) = (st.clone(), sid.clone());
                rt.spawn(async move { st2.kick_mission(sid2, None).await });
                gs.busy = true;
            }
            Some(crate::commands::Command::Mission { kind, goal }) => {
                let (effort, goal) = crate::mission::split_effort(&goal);
                let mission =
                    crate::mission::Mission { kind: kind.unwrap_or(crate::mission::MissionKind::Custom), effort, goal };
                if gs.title() == NEW_CHAT {
                    let _ = st.db.set_session_title(&sid, &clip(&mission.goal, 40));
                    refresh_sessions(gs, st);
                }
                // T-143: started the way the TUI and headless runs start it.
                let (st2, sid2) = (st.clone(), sid.clone());
                rt.spawn(async move { crate::frontend::start_mission(&st2, sid2, mission, false).await });
                gs.busy = true;
            }
            _ => say(gs, "Usage: /mission <goal>, or /mission status | stop | resume.".into()),
        },
        "deep" | "parallel" => match crate::commands::classify(line) {
            Some(crate::commands::Command::Deep { attempts, task }) => {
                if gs.title() == NEW_CHAT {
                    let _ = st.db.set_session_title(&sid, &clip(&task, 40));
                    refresh_sessions(gs, st);
                }
                let st2 = st.clone();
                let sid2 = sid.clone();
                rt.spawn(async move { st2.kick_deep(sid2, task, attempts).await });
                gs.busy = true;
            }
            _ => say(gs, "Usage: /deep [n] <task> (n from 1 to 5, default 3), or /parallel <task>.".into()),
        },
        "undo" | "redo" => {
            // T-143: the shared snapshot step (git runs off this thread);
            // the outcome comes back as a note.
            let (redo, force) = (name == "redo", name == "undo" && arg == "force");
            let (st2, sid2, name) = (st.clone(), sid.clone(), name.to_string());
            rt.spawn(async move {
                let text = match crate::frontend::run_snapshot(root, st2.state_dir.clone(), redo, force).await {
                    Ok(Ok(Some(m))) => {
                        format!("{} done: files are back as of snapshot {}.", if redo { "Redo" } else { "Undo" }, m.id)
                    }
                    Ok(Ok(None)) => format!("Nothing to {name} (or this project is not a git repository)."),
                    Ok(Err(e)) => format!("{name} failed: {e:#}"),
                    Err(e) => format!("{name} failed: {e}"),
                };
                let _ = st2.events.send(ServerEvent::Note { session_id: sid2, text });
            });
        }
        "init" => {
            let text = match crate::skills::init_agents_md(&root) {
                Ok(Some(p)) => format!("Wrote {} — edit it to tell agents how this project works.", p.display()),
                Ok(None) => "This project already has an AGENTS.md.".into(),
                Err(e) => format!("init failed: {e:#}"),
            };
            say(gs, text);
        }
        "export" => {
            let text = match st.export_transcript(&sid, (!arg.is_empty()).then_some(arg)) {
                Ok(path) => format!("Chat exported to {}", path.display()),
                Err(e) => format!("Export failed: {e:#}"),
            };
            say(gs, text);
        }
        "stop" => {
            // Same as the Stop button: the run and the agents it started.
            let (st2, sid2) = (st.clone(), sid.clone());
            rt.spawn(async move {
                let text = if request_stop(&st2, &sid2).await { "Stopping…" } else { "Nothing is running." };
                let _ = st2.events.send(ServerEvent::Note { session_id: sid2, text: text.into() });
            });
        }
        "company" if !arg.is_empty() => {
            name_chat(gs, st, &sid, arg);
            let (st2, sid2, goal) = (st.clone(), sid.clone(), arg.to_string());
            rt.spawn(async move { crate::frontend::kick_company(&st2, sid2, goal).await });
            gs.busy = true;
        }
        "team" if !arg.is_empty() => {
            name_chat(gs, st, &sid, arg);
            let (st2, sid2, goal) = (st.clone(), sid.clone(), arg.to_string());
            rt.spawn(async move { crate::frontend::kick_team(&st2, sid2, goal).await });
            gs.busy = true;
        }
        "turbo" => {
            let on = crate::frontend::switch_turbo(st, !arg.is_empty());
            say(
                gs,
                if on {
                    "Turbo on: full access, no approvals; I keep working on my own.".into()
                } else {
                    "Turbo off: I ask again before anything risky.".into()
                },
            );
            if !arg.is_empty() {
                name_chat(gs, st, &sid, arg);
                gs.push(EntryKind::User, format!("\u{203a} {arg}"));
                let (st2, sid2, prompt) = (st.clone(), sid.clone(), arg.to_string());
                rt.spawn(async move { st2.kick_run(sid2, prompt).await });
                gs.busy = true;
            }
        }
        "todos" => {
            let text = st.todos_report(&sid);
            say(gs, text);
        }
        "debt" => {
            let text = st.debt_report(&sid);
            say(gs, text);
        }
        "ponytail" => match crate::commands::classify(line) {
            Some(crate::commands::Command::Ponytail(level)) => {
                if let Some(level) = level {
                    st.set_ponytail_level(&sid, level);
                }
                let level = st.ponytail_level(&sid).as_str();
                say(gs, format!("Ponytail level: {level}. Choose with /ponytail lite | full | ultra | off."));
            }
            _ => say(gs, "Usage: /ponytail [lite | full | ultra | off].".into()),
        },
        "skills" => {
            let skills = crate::skills::load_skills(&root);
            say(
                gs,
                if skills.is_empty() {
                    "No skills found in .opencode/skills or ~/.config/opencode-rust/skills.".into()
                } else {
                    format!("Skills:\n{}", crate::skills::skill_menu(&skills))
                },
            );
        }
        "skill" => match crate::commands::classify(line) {
            Some(crate::commands::Command::SkillInstall(src)) => {
                let (st2, sid2) = (st.clone(), sid.clone());
                rt.spawn(async move { crate::frontend::kick_skill_install(&st2, sid2, src).await });
                gs.busy = true;
            }
            _ => say(gs, "Usage: /skill install <path|url>.".into()),
        },
        "sessions" => {
            let list: Vec<String> = st
                .session_list()
                .iter()
                .enumerate()
                .map(|(i, s)| format!("  {}. {}  {}", i + 1, s.title, s.id))
                .collect();
            say(
                gs,
                if list.is_empty() {
                    "No chats yet.".into()
                } else {
                    format!("Chats:\n{}\nOpen one with /resume <n>.", list.join("\n"))
                },
            );
        }
        "resume" if !arg.is_empty() => match crate::sessions::resolve_session(&st.db, arg) {
            Ok(id) => {
                load_session(gs, st, &id);
                refresh_sessions(gs, st);
            }
            Err(e) => say(gs, format!("Could not open that chat: {e:#}")),
        },
        "fork" => {
            let forked = st
                .db
                .get_session(&sid)
                .ok()
                .flatten()
                .map(|s| st.db.fork_session(&s.id, &format!("{} (fork)", s.title)));
            match forked {
                Some(Ok(new)) => {
                    load_session(gs, st, &new.id);
                    refresh_sessions(gs, st);
                    say(gs, "Forked: you are in the copy now; the original chat is unchanged.".into());
                }
                Some(Err(e)) => say(gs, format!("Fork failed: {e:#}")),
                None => say(gs, "Fork failed: this chat is not saved yet.".into()),
            }
        }
        "diff" => {
            // Reads two chats' histories: off this thread, back as a note.
            let (st2, sid2, target) = (st.clone(), sid.clone(), (!arg.is_empty()).then(|| arg.to_string()));
            rt.spawn_blocking(move || {
                let text = crate::frontend::diff_report(&st2, &sid2, target.as_deref());
                let _ = st2.events.send(ServerEvent::Note { session_id: sid2, text });
            });
        }
        "edit" => say(
            gs,
            "/edit is the terminal app's quick-edit preview. Here, ask the agent in the chat, e.g. \
             \"in src/app.js, add a log line\"."
                .into(),
        ),
        "quit" => say(gs, "Close the window to quit.".into()),
        // A command that needs its argument, typed without it.
        "team" | "company" | "resume" => {
            let usage = GUI_COMMANDS.iter().find(|(n, _, _)| *n == name).map_or("", |(_, a, _)| *a);
            say(gs, format!("Usage: /{name} {usage}."));
        }
        _ => return false,
    }
    true
}

/// A chat still called "New chat" is named after what it was asked to do.
fn name_chat(gs: &mut GuiState, st: &server::AppState, sid: &str, what: &str) {
    if gs.title() == NEW_CHAT {
        let _ = st.db.set_session_title(sid, &clip(what, 40));
        refresh_sessions(gs, st);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Built-in commands run in the app; anything else goes to the agent;
    /// `@` finds project files.
    #[tokio::test]
    async fn desktop_commands_run_here_and_others_go_to_the_agent() {
        let dir = std::env::temp_dir().join(format!("habi-cmds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src").join("app.js"), "x").unwrap();
        std::fs::write(dir.join("readme.md"), "x").unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.provider.base_url = "http://127.0.0.1:9/v1".into();
        let st = server::build_state_ephemeral(cfg, dir.clone()).await;
        let s = st.db.create_session("c", None).unwrap();
        let mut gs = GuiState { session: Some(s.id.clone()), ..Default::default() };
        let rt = tokio::runtime::Handle::current();
        assert!(gui_command(&mut gs, &st, &rt, "/help"));
        assert!(gs.entries.last().unwrap().1.contains("/export [path]"));
        assert!(gui_command(&mut gs, &st, &rt, "/init"));
        assert!(dir.join("AGENTS.md").is_file(), "/init wrote the starter file");
        assert!(gui_command(&mut gs, &st, &rt, "/plan"));
        assert_eq!(st.mode_for(&s.id), crate::agents::AgentMode::Plan);
        assert!(gui_command(&mut gs, &st, &rt, "/clear"));
        assert_eq!(gs.entries.len(), 1, "only the 'cleared' note is left");
        // T-070: /usage is built off this thread and comes back as a note.
        let mut events = st.events.subscribe();
        assert!(gui_command(&mut gs, &st, &rt, "/usage"));
        let note = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Ok(ServerEvent::Note { session_id, text }) = events.recv().await {
                    break (session_id, text);
                }
            }
        })
        .await
        .expect("the usage note arrived");
        assert_eq!(note.0, s.id);
        assert!(!note.1.is_empty());
        // T-147: so is /mission status.
        assert!(gui_command(&mut gs, &st, &rt, "/mission status"));
        let note = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Ok(ServerEvent::Note { text, .. }) = events.recv().await {
                    break text;
                }
            }
        })
        .await
        .expect("the mission note arrived");
        assert!(note.contains("This chat has no mission"), "{note}");
        // T-143: /undo runs the shared snapshot step; no snapshot here.
        assert!(gui_command(&mut gs, &st, &rt, "/undo"));
        let note = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Ok(ServerEvent::Note { text, .. }) = events.recv().await {
                    break text;
                }
            }
        })
        .await
        .expect("the undo note arrived");
        assert!(note.starts_with("Nothing to undo") || note.starts_with("undo failed"), "{note}");
        assert!(!gui_command(&mut gs, &st, &rt, "/deploy staging"), "a project command goes to the core");
        assert!(!gui_command(&mut gs, &st, &rt, "fix the bug"));
        assert_eq!(find_project_files(&dir, "APP", 5), vec!["src/app.js".to_string()]);
        assert_eq!(find_project_files(&dir, "", 1).len(), 1, "capped");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every built-in command of the terminal app is one here too: a
    /// missing one used to reach the model as chat text.
    #[test]
    fn the_desktop_knows_every_builtin_command() {
        for b in crate::commands::builtins() {
            assert!(GUI_COMMANDS.iter().any(|(n, _, _)| *n == b.name), "/{} is not a desktop command", b.name);
        }
    }

    #[tokio::test]
    async fn terminal_commands_run_in_the_desktop_app() {
        let dir = std::env::temp_dir().join(format!("habi-cmds2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.provider.base_url = "http://127.0.0.1:9/v1".into();
        let st = server::build_state_ephemeral(cfg, dir.clone()).await;
        let first = st.db.create_session("first chat", None).unwrap();
        let s = st.db.create_session("c", None).unwrap();
        let mut gs = GuiState { session: Some(s.id.clone()), ..Default::default() };
        let rt = tokio::runtime::Handle::current();
        let mut events = st.events.subscribe();
        for cmd in ["/todos", "/debt", "/skills", "/sessions", "/ponytail", "/edit a.rs x", "/quit", "/team"] {
            let before = gs.entries.len();
            assert!(gui_command(&mut gs, &st, &rt, cmd), "{cmd} runs here");
            assert!(gs.entries.len() >= before + 2, "{cmd}: echoed and answered");
        }
        assert!(gs.entries.iter().any(|(_, t)| t.contains("Usage: /team <goal>")));
        assert!(gs.entries.iter().any(|(_, t)| t.starts_with("Chats:") && t.contains("first chat")));
        assert!(gui_command(&mut gs, &st, &rt, "/stop"));
        let note = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(ServerEvent::Note { text, .. }) = events.recv().await {
                    break text;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(note, "Nothing is running.");
        // /resume <id> and /fork switch chats in the window.
        assert!(gui_command(&mut gs, &st, &rt, &format!("/resume {}", first.id)));
        assert_eq!(gs.session.as_deref(), Some(first.id.as_str()));
        assert!(gui_command(&mut gs, &st, &rt, "/fork"));
        let fork = gs.session.clone().unwrap();
        assert_ne!(fork, first.id);
        assert_eq!(st.db.get_session(&fork).unwrap().unwrap().parent_id.as_deref(), Some(first.id.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
