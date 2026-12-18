//! M2: builtin slash-command classification, shared by the TUI (busy-state
//! decision) and the headless path. Unknown slash lines are NOT commands
//! here — they may be user-defined command templates (`skills::resolve_
//! command`) or plain text for the model.
//!
//! M6 adds [`builtins`] — the one place that knows every command's name,
//! argument shape and one-line purpose. The TUI's command palette, the
//! `/help` overlay and headless `--help` all read from it, so a new command
//! becomes discoverable the moment it is registered here.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Team(String),
    /// `/company <goal>`: company mode (crate::company).
    Company(String),
    Plan,
    Build,
    Compact,
    Undo,
    /// `/undo force`: undo even over work done outside Habi since the run.
    UndoForce,
    Redo,
    Fork,
    Resume(String),
    Diff(Option<String>),
    Skills,
    Quit,
    /// M3: inline edit — one completion, diff preview, accept (no agent loop).
    Edit {
        path: String,
        instruction: String,
    },
    /// Ponytail review: senior-dev review of the uncommitted changes,
    /// including callers OUTSIDE the diff.
    Review,
    /// Laziness Meter report: lines added/deleted/reuse hints this session.
    Debt,
    /// Deep mode: try the task in isolated git worktrees, check each attempt
    /// and keep the best. `attempts: None` = `agent.deep_attempts`.
    /// `/parallel <task>` is `/deep 2 <task>`.
    Deep {
        attempts: Option<usize>,
        task: String,
    },
    /// Assign a mission: `kind` preselected or `None` (open the picker).
    /// The goal is expanded into a well-worded briefing before the run.
    Mission {
        kind: Option<crate::mission::MissionKind>,
        goal: String,
    },
    /// `/mission status`, `/mission stop`, `/mission resume`.
    MissionCtl(String),
    /// Turbo mode: toggle (no prompt) or enable + run `prompt` immediately.
    Turbo {
        prompt: Option<String>,
    },
    /// Install a skill from a local path or URL: vet it, then bake it in.
    SkillInstall(String),
    /// M6: show the command/key reference overlay.
    Help,
    /// M6: list sessions and switch to one.
    Sessions,
    /// M6: clear the transcript view (session history is untouched).
    Clear,
    /// M6: show this session's todo list.
    Todos,
    /// Token usage and how much the prompt cache saved.
    Usage,
    /// Tasks no skill covered, most asked first (`/gaps`).
    Gaps,
    /// M6: show the active model (None) or switch to it (Some).
    Model(Option<String>),
    /// M6: write the transcript to markdown (default path when None).
    Export(Option<String>),
    /// M6: start a fresh session.
    New,
    /// M6: create a starter AGENTS.md when the repo has none.
    Init,
    /// P-05: show the ponytail level (None) or set it (Some).
    Ponytail(Option<crate::agents::PonytailLevel>),
    /// Stop the chat's run (and the agents it started). Esc does the same.
    Stop,
    /// `/permissions [revoke <n> | clear]`: the saved "always allow"
    /// answers (the arguments are checked by the core).
    Permissions(String),
    /// Focus Code: `/reset` — clear saved auth/limit state so the free
    /// tier can be used again (crate::focuscode::reset_auth).
    Reset,
    /// Focus Code: `/autoreset [on|off|status]` — reset automatically
    /// when a free-limit error comes back. Empty = status.
    Autoreset(String),
    /// Focus Code: `/pack` (alias `/jailbreak`) instruction packs:
    /// `status|list|use <name>|on|off|init`. Empty = status.
    Pack(String),
    /// Focus Code: `/free [id]` (also `/models free`) — list free
    /// models, or switch to the named one.
    FreeModels(Option<String>),
}

/// One registered command: how it is typed, what it takes, what it does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Builtin {
    /// Command verb without the slash.
    pub name: &'static str,
    /// Argument shape for the help/palette line ("" = takes none).
    pub args: &'static str,
    /// One-line purpose.
    pub help: &'static str,
}

impl Builtin {
    /// `name args` — how the command appears in a list.
    pub fn usage(&self) -> String {
        if self.args.is_empty() {
            format!("/{}", self.name)
        } else {
            format!("/{} {}", self.name, self.args)
        }
    }
}

/// Every builtin command, alphabetically. This drives the palette, `/help`
/// and the headless help text, so it must stay in sync with [`classify`].
pub fn builtins() -> Vec<Builtin> {
    vec![
        Builtin {
            name: "autoreset",
            args: "[on|off|status]",
            help: "Auto-reset auth when the free limit hits (bare = status)",
        },
        Builtin { name: "build", args: "", help: "Normal build mode (default)" },
        Builtin { name: "clear", args: "", help: "Clear the transcript view (history kept)" },
        Builtin { name: "compact", args: "", help: "Summarize old history, keep the recent tail" },
        Builtin { name: "company", args: "<goal>", help: "CEO, directors and workers on one large task" },
        Builtin { name: "debt", args: "", help: "Laziness Meter: lines added/deleted/reuse hints" },
        Builtin {
            name: "deep",
            args: "[n] <task>",
            help: "Try the task n times (default 3), keep the best checked one",
        },
        Builtin { name: "diff", args: "[id|n]", help: "Diff against the parent or another session" },
        Builtin { name: "edit", args: "<file> <what>", help: "Inline edit: one completion, diff preview" },
        Builtin { name: "export", args: "[path]", help: "Write the transcript to markdown" },
        Builtin { name: "fork", args: "", help: "Branch this session into a child session" },
        Builtin { name: "free", args: "[id]", help: "List FREE models, or switch to free model <id>" },
        Builtin { name: "gaps", args: "", help: "Tasks no skill covered, most asked first" },
        Builtin { name: "help", args: "", help: "Show the command and key reference" },
        Builtin { name: "init", args: "", help: "Create a starter AGENTS.md when missing" },
        Builtin {
            name: "mission",
            args: "[kind] <goal> | status | stop | resume",
            help: "Mission mode: work on the goal step by step, on its own, until it is done",
        },
        Builtin { name: "model", args: "[id]", help: "Show the active model, or switch to <id>" },
        Builtin { name: "new", args: "", help: "Start a fresh session" },
        Builtin {
            name: "pack",
            args: "[status|list|use <name>|on|off|init]",
            help: "Instruction pack (/jailbreak): show, list, pick, auto-apply",
        },
        Builtin { name: "parallel", args: "<task>", help: "Same as /deep 2 <task>" },
        Builtin {
            name: "permissions",
            args: "[revoke <n> | clear]",
            help: "List or take back saved \"always allow\" answers",
        },
        Builtin { name: "plan", args: "", help: "Read-only plan mode (no writes)" },
        Builtin { name: "ponytail", args: "[level]", help: "Ponytail rules: show or set lite / full / ultra / off" },
        Builtin { name: "quit", args: "", help: "Exit" },
        Builtin { name: "redo", args: "", help: "Re-apply the last undone snapshot" },
        Builtin { name: "reset", args: "", help: "Reset saved auth/limit state (free tier again)" },
        Builtin { name: "resume", args: "<id|n>", help: "Switch to another session" },
        Builtin { name: "review", args: "", help: "Senior-dev review of the uncommitted changes" },
        Builtin { name: "sessions", args: "", help: "Browse sessions and switch to one" },
        Builtin { name: "skill", args: "install <path|url>", help: "Vet, install and bake in a skill" },
        Builtin { name: "skills", args: "", help: "List loaded skills" },
        Builtin { name: "stop", args: "", help: "Stop the run (Esc does the same)" },
        Builtin { name: "team", args: "<goal>", help: "Plan → parallel workers → review → synthesis" },
        Builtin { name: "todos", args: "", help: "Show this session's todo list" },
        Builtin { name: "turbo", args: "[prompt]", help: "Full access, no approvals, keeps working" },
        Builtin { name: "undo", args: "", help: "Restore the workspace to the last snapshot" },
        Builtin { name: "usage", args: "", help: "Token usage and prompt-cache savings" },
    ]
}

/// The `/help` overlay body: every command with its usage and purpose.
pub fn help_text() -> String {
    let mut out = String::from("Commands\n");
    for b in builtins() {
        out.push_str(&format!("  {:<26} {}\n", b.usage(), b.help));
    }
    out.push_str(
        "\nKeys\n  Enter        send the message\n  Ctrl+C       quit\n  Tab          \
         complete a command · jump to the next accepted edit\n  Shift+Tab    jump \
         back\n  Esc          stop the run · close the palette / overlay\n  ↑ ↓          \
         scroll transcript (or move in a list)\n  F1 / /help   this reference\n\n\
         Anything not starting with a known command is sent to the agent.",
    );
    out
}

/// A builtin verb with missing or invalid arguments (bare `/resume`,
/// `/ponytail max`, …) is a usage mistake: the message to show instead of
/// handing the line to the model as chat. `None` for a valid builtin, plain
/// text, or an unknown verb (user command templates go through).
pub fn usage_error(input: &str) -> Option<String> {
    if classify(input).is_some() {
        return None;
    }
    let verb = input.trim().strip_prefix('/')?.split_whitespace().next()?;
    // `/jailbreak` is the alias of `/pack`, which is the registered name.
    let verb = if verb == "jailbreak" { "pack" } else { verb };
    let b = builtins().into_iter().find(|b| b.name == verb)?;
    Some(format!("usage: {} — see /help for all commands", b.usage()))
}

/// Parse a builtin command from a typed line. `None` = not a builtin
/// (prompt, user command template, or bare `/verb` we don't know).
pub fn classify(input: &str) -> Option<Command> {
    let rest = input.trim().strip_prefix('/')?;
    let (verb, arg) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    match verb {
        "quit" | "q" if arg.is_empty() => Some(Command::Quit),
        "help" | "?" if arg.is_empty() => Some(Command::Help),
        "sessions" if arg.is_empty() => Some(Command::Sessions),
        "new" if arg.is_empty() => Some(Command::New),
        "clear" if arg.is_empty() => Some(Command::Clear),
        "todos" if arg.is_empty() => Some(Command::Todos),
        "usage" if arg.is_empty() => Some(Command::Usage),
        "gaps" if arg.is_empty() => Some(Command::Gaps),
        "stop" if arg.is_empty() => Some(Command::Stop),
        "permissions" => Some(Command::Permissions(arg.to_string())),
        "init" if arg.is_empty() => Some(Command::Init),
        "model" | "models" if arg == "free" => Some(Command::FreeModels(None)),
        "model" | "models" => Some(Command::Model(if arg.is_empty() { None } else { Some(arg.to_string()) })),
        "export" => Some(Command::Export(if arg.is_empty() { None } else { Some(arg.to_string()) })),
        "team" if !arg.is_empty() => Some(Command::Team(arg.to_string())),
        "company" if !arg.is_empty() => Some(Command::Company(arg.to_string())),
        "plan" if arg.is_empty() => Some(Command::Plan),
        "build" if arg.is_empty() => Some(Command::Build),
        "compact" if arg.is_empty() => Some(Command::Compact),
        "undo" if arg.is_empty() => Some(Command::Undo),
        "undo" if arg == "force" => Some(Command::UndoForce),
        "redo" if arg.is_empty() => Some(Command::Redo),
        "fork" if arg.is_empty() => Some(Command::Fork),
        "resume" if !arg.is_empty() => Some(Command::Resume(arg.to_string())),
        "diff" => Some(Command::Diff(if arg.is_empty() { None } else { Some(arg.to_string()) })),
        "skills" if arg.is_empty() => Some(Command::Skills),
        "review" if arg.is_empty() => Some(Command::Review),
        "debt" if arg.is_empty() => Some(Command::Debt),
        "parallel" if !arg.is_empty() => Some(Command::Deep { attempts: Some(2), task: arg.to_string() }),
        "deep" if !arg.is_empty() => {
            // `/deep 4 <task>` sets the number of attempts; `/deep <task>` uses the config.
            let mut it = arg.splitn(2, char::is_whitespace);
            let first = it.next().unwrap_or("");
            let rest = it.next().unwrap_or("").trim();
            match first.parse::<usize>() {
                Ok(n) if (1..=5).contains(&n) && !rest.is_empty() => {
                    Some(Command::Deep { attempts: Some(n), task: rest.to_string() })
                }
                Ok(_) => None,
                Err(_) => Some(Command::Deep { attempts: None, task: arg.to_string() }),
            }
        }
        "mission" if matches!(arg, "status" | "stop" | "resume") => Some(Command::MissionCtl(arg.to_string())),
        "mission" if !arg.is_empty() => {
            // `/mission <kind> <goal>` runs with the kind preselected;
            // `/mission <goal>` opens the mission picker with the goal filled.
            let mut it = arg.splitn(2, char::is_whitespace);
            let first = it.next().unwrap_or("").trim();
            let rest = it.next().unwrap_or("").trim();
            match (crate::mission::MissionKind::parse(first), rest) {
                (Some(_), "") => None, // kind without a goal
                (Some(kind), goal) => Some(Command::Mission { kind: Some(kind), goal: goal.to_string() }),
                (None, _) => Some(Command::Mission { kind: None, goal: arg.to_string() }),
            }
        }
        "turbo" => Some(Command::Turbo { prompt: if arg.is_empty() { None } else { Some(arg.to_string()) } }),
        // P-05: bare `/ponytail` shows the level; an unknown level is a usage error.
        "ponytail" if arg.is_empty() => Some(Command::Ponytail(None)),
        "ponytail" => crate::agents::PonytailLevel::parse(arg).map(|l| Command::Ponytail(Some(l))),
        "skill" => {
            // `/skill install <path|url>` — the only subcommand.
            let src = arg.strip_prefix("install ")?.trim();
            if src.is_empty() {
                return None;
            }
            Some(Command::SkillInstall(src.to_string()))
        }
        "edit" => {
            // `/edit <path> <instruction…>` — both parts required.
            let mut it = arg.splitn(2, char::is_whitespace);
            let path = it.next().unwrap_or("").trim();
            let instruction = it.next().unwrap_or("").trim();
            if path.is_empty() || instruction.is_empty() {
                return None;
            }
            Some(Command::Edit { path: path.to_string(), instruction: instruction.to_string() })
        }
        "reset" if arg.is_empty() => Some(Command::Reset),
        "autoreset" if matches!(arg, "" | "on" | "off" | "status") => Some(Command::Autoreset(arg.to_string())),
        "pack" | "jailbreak" => {
            // status|list|on|off|init, or `use <name>`; bare = status.
            let ok = matches!(arg, "" | "status" | "list" | "on" | "off" | "init")
                || arg.strip_prefix("use ").is_some_and(|n| !n.trim().is_empty());
            ok.then(|| Command::Pack(arg.to_string()))
        }
        "free" => Some(Command::FreeModels(if arg.is_empty() { None } else { Some(arg.to_string()) })),
        _ => None,
    }
}

// ---- Focus Code command bodies, shared by the TUI and headless paths ----
// All `crate::focuscode` calls for these commands live here, so the two
// front-ends only print the returned text (and switch the model for
// `/free <id>`). Err = the message to show instead.

/// `/reset`: clear saved auth/limit state; report what was removed.
pub fn reset_text() -> Result<String, String> {
    match crate::focuscode::reset_auth() {
        Ok(report) if report.removed.is_empty() => {
            Ok("[reset] nothing to remove — already reset, free tier is fresh".to_string())
        }
        Ok(report) => {
            let mut out = String::from("[reset] removed:");
            for item in &report.removed {
                out.push_str(&format!("\n  - {item}"));
            }
            out.push_str("\n[reset] done — free tier should work again (see /free)");
            Ok(out)
        }
        Err(e) => Err(format!("[reset] failed: {e:#}")),
    }
}

/// `/autoreset [on|off|status]`: bare/`status` reports, `on`/`off` sets.
pub fn autoreset_text(arg: &str) -> Result<String, String> {
    match arg {
        "on" | "off" => {
            let on = arg == "on";
            crate::focuscode::set_autoreset(on).map_err(|e| format!("[autoreset] failed: {e:#}"))?;
            Ok(if on {
                "[autoreset] ON — a free-limit error now resets auth and retries by itself".to_string()
            } else {
                "[autoreset] off — use /reset by hand when the free limit hits".to_string()
            })
        }
        _ => {
            let on = crate::focuscode::autoreset_enabled();
            Ok(format!("[autoreset] {} — /autoreset on|off to change", if on { "ON" } else { "off" }))
        }
    }
}

/// The active pack's name, when one is loaded (auto-apply on + present).
fn active_pack(cfg: &crate::focuscode::FocusCfg) -> Option<(String, String)> {
    crate::focuscode::load_pack(cfg)
}

fn pack_status(cfg: &crate::focuscode::FocusCfg) -> String {
    match active_pack(cfg) {
        Some((name, body)) => format!(
            "[pack] active: {name} (auto-apply on, {} chars in every prompt) —              /pack list · /pack use <name> · /pack off",
            body.chars().count()
        ),
        None => "[pack] none active (auto-apply off, or no pack yet) —                  /pack init creates the starter pack, /pack list shows packs, /pack on re-applies"
            .to_string(),
    }
}

fn pack_list(cfg: &crate::focuscode::FocusCfg) -> String {
    let packs = crate::focuscode::list_packs();
    if packs.is_empty() {
        return "[pack] no packs yet — /pack init creates the starter pack".to_string();
    }
    let active = active_pack(cfg).map(|(name, _)| name);
    let mut out = String::from("[pack] packs (* = active):");
    for name in &packs {
        let mark = if active.as_deref() == Some(name.as_str()) { "*" } else { " " };
        out.push_str(&format!("\n  {mark} {name}"));
    }
    out.push_str("\n[pack] /pack use <name> to switch");
    out
}

/// `/pack` / `/jailbreak`: status (bare), list, use <name>, on, off, init.
pub fn pack_text(cfg: &crate::focuscode::FocusCfg, arg: &str) -> Result<String, String> {
    let fail = |e: anyhow::Error| format!("[pack] failed: {e:#}");
    match arg {
        "" | "status" => Ok(pack_status(cfg)),
        "list" => Ok(pack_list(cfg)),
        "on" => {
            crate::focuscode::set_auto_apply(true).map_err(fail)?;
            // Note: `cfg` here is the in-memory snapshot from before the
            // change, so do not re-read status from it.
            Ok("[pack] auto-apply ON — the active pack joins every prompt from the next one".to_string())
        }
        "off" => {
            crate::focuscode::set_auto_apply(false).map_err(fail)?;
            Ok("[pack] auto-apply off — prompts go out without a pack (/pack on to re-apply)".to_string())
        }
        "init" => {
            let dir = crate::focuscode::ensure_pack_placeholder().map_err(|e| format!("[pack] failed: {e}"))?;
            crate::focuscode::set_auto_apply(true).map_err(fail)?;
            Ok(format!(
                "[pack] starter pack ready in {} (auto-apply ON) — put your \
                 instructions in focus.md there\n{}",
                dir.display(),
                pack_list(cfg)
            ))
        }
        _ => match arg.strip_prefix("use ").map(str::trim).filter(|n| !n.is_empty()) {
            Some(name) => {
                crate::focuscode::set_active_pack(name).map_err(fail)?;
                // Picking a pack means applying it.
                crate::focuscode::set_auto_apply(true).map_err(fail)?;
                Ok(format!("[pack] now using: {name} (auto-apply on, from the next prompt)"))
            }
            None => Err("usage: /pack [status|list|use <name>|on|off|init]".to_string()),
        },
    }
}

/// `/free [id]`: the free-model list (FREE marked), plus the model id to
/// switch to when one was named and found. An empty list (offline /
/// endpoint silent) still switches to a named id, with a note.
pub async fn free_models_text(arg: Option<&str>) -> (String, Option<String>) {
    let models = crate::focuscode::fetch_free_models().await;
    let mut out = String::from("[free] free models:");
    if models.is_empty() {
        out.push_str("\n  (none listed — endpoint unreachable or no free tier right now)");
    }
    for m in &models {
        let mark = if m.free { "FREE" } else { "    " };
        if m.name.is_empty() || m.name == m.id {
            out.push_str(&format!("\n  {mark}  {}", m.id));
        } else {
            out.push_str(&format!("\n  {mark}  {}  ({})", m.id, m.name));
        }
    }
    let Some(want) = arg.map(str::trim).filter(|a| !a.is_empty()) else {
        out.push_str("\n[free] /free <id> switches to one");
        return (out, None);
    };
    let hit = models.iter().find(|m| m.id.eq_ignore_ascii_case(want) || m.name.eq_ignore_ascii_case(want));
    match hit {
        Some(m) => {
            out.push_str(&format!("\n[free] switching to {}", m.id));
            (out, Some(m.id.clone()))
        }
        None if models.is_empty() => {
            out.push_str(&format!("\n[free] switching to {want} (unverified — list was empty)"));
            (out, Some(want.to_string()))
        }
        None => {
            out.push_str(&format!("\n[free] '{want}' is not in the free list — not switched"));
            (out, None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_builtins() {
        assert_eq!(classify("/quit"), Some(Command::Quit));
        assert_eq!(classify("/q"), Some(Command::Quit));
        assert_eq!(classify("/team refactor the build"), Some(Command::Team("refactor the build".into())));
        assert_eq!(classify("/plan"), Some(Command::Plan));
        assert_eq!(classify("  /build  "), Some(Command::Build));
        assert_eq!(classify("/compact"), Some(Command::Compact));
        assert_eq!(classify("/undo"), Some(Command::Undo));
        assert_eq!(classify("/undo force"), Some(Command::UndoForce));
        assert_eq!(classify("/redo"), Some(Command::Redo));
        assert_eq!(classify("/fork"), Some(Command::Fork));
        assert_eq!(classify("/resume ses_123"), Some(Command::Resume("ses_123".into())));
        assert_eq!(classify("/resume 3"), Some(Command::Resume("3".into())));
        assert_eq!(classify("/diff"), Some(Command::Diff(None)));
        assert_eq!(classify("/diff 2"), Some(Command::Diff(Some("2".into()))));
        assert_eq!(classify("/skills"), Some(Command::Skills));
        assert_eq!(classify("/review"), Some(Command::Review));
        assert_eq!(classify("/debt"), Some(Command::Debt));
        assert_eq!(
            classify("/parallel add a date picker"),
            Some(Command::Deep { attempts: Some(2), task: "add a date picker".into() })
        );
        assert_eq!(
            classify("/mission explore the auth flow"),
            Some(Command::Mission { kind: Some(crate::mission::MissionKind::Explore), goal: "the auth flow".into() })
        );
        assert_eq!(
            classify("/mission custom fix the flaky test"),
            Some(Command::Mission {
                kind: Some(crate::mission::MissionKind::Custom),
                goal: "fix the flaky test".into()
            })
        );
        assert_eq!(
            classify("/mission fix the flaky test"),
            Some(Command::Mission { kind: None, goal: "fix the flaky test".into() }),
            "first word is not a kind → whole arg is the goal, picker decides"
        );
        assert_eq!(
            classify("/mission merge PR #12"),
            Some(Command::Mission { kind: Some(crate::mission::MissionKind::MergePr), goal: "PR #12".into() })
        );
        assert_eq!(classify("/turbo"), Some(Command::Turbo { prompt: None }));
        assert_eq!(classify("/turbo fix the build"), Some(Command::Turbo { prompt: Some("fix the build".into()) }));
        assert_eq!(
            classify("/skill install ./skills/deploy.md"),
            Some(Command::SkillInstall("./skills/deploy.md".into()))
        );
        assert_eq!(
            classify("/edit src/main.rs add logging to startup"),
            Some(Command::Edit { path: "src/main.rs".into(), instruction: "add logging to startup".into() })
        );
        assert_eq!(
            classify("/edit  docs/a b   with   spaces  "),
            Some(Command::Edit { path: "docs/a".into(), instruction: "b   with   spaces".into() })
        );
    }

    #[test]
    fn parses_m6_control_commands() {
        assert_eq!(classify("/help"), Some(Command::Help));
        assert_eq!(classify("/?"), Some(Command::Help));
        assert_eq!(classify("/sessions"), Some(Command::Sessions));
        assert_eq!(classify("/new"), Some(Command::New));
        assert_eq!(classify("/clear"), Some(Command::Clear));
        assert_eq!(classify("/todos"), Some(Command::Todos));
        assert_eq!(classify("/usage"), Some(Command::Usage));
        assert_eq!(classify("/init"), Some(Command::Init));
        assert_eq!(classify("/model"), Some(Command::Model(None)), "bare /model lists");
        assert_eq!(classify("/models"), Some(Command::Model(None)));
        assert_eq!(classify("/model gpt-5"), Some(Command::Model(Some("gpt-5".into()))));
        assert_eq!(classify("/export"), Some(Command::Export(None)));
        assert_eq!(classify("/export notes/run.md"), Some(Command::Export(Some("notes/run.md".into()))));
    }

    #[test]
    fn parses_focuscode_commands() {
        assert_eq!(classify("/reset"), Some(Command::Reset));
        assert_eq!(classify("/reset now"), None, "no stray args");
        assert_eq!(classify("/autoreset"), Some(Command::Autoreset(String::new())));
        assert_eq!(classify("/autoreset on"), Some(Command::Autoreset("on".into())));
        assert_eq!(classify("/autoreset off"), Some(Command::Autoreset("off".into())));
        assert_eq!(classify("/autoreset status"), Some(Command::Autoreset("status".into())));
        assert_eq!(classify("/autoreset maybe"), None, "unknown subcommand");
        assert!(usage_error("/autoreset maybe").is_some());
        assert_eq!(classify("/pack"), Some(Command::Pack(String::new())));
        assert_eq!(classify("/pack list"), Some(Command::Pack("list".into())));
        assert_eq!(classify("/pack use focus"), Some(Command::Pack("use focus".into())));
        assert_eq!(classify("/pack use"), None, "use needs a name");
        assert_eq!(classify("/pack bogus"), None, "unknown subcommand");
        assert_eq!(classify("/jailbreak"), Some(Command::Pack(String::new())), "alias");
        assert_eq!(classify("/jailbreak on"), Some(Command::Pack("on".into())));
        assert!(usage_error("/jailbreak bogus").is_some(), "alias gets the pack usage");
        assert_eq!(classify("/free"), Some(Command::FreeModels(None)));
        assert_eq!(classify("/free some-model"), Some(Command::FreeModels(Some("some-model".into()))));
        assert_eq!(classify("/models free"), Some(Command::FreeModels(None)));
        assert_eq!(classify("/model free"), Some(Command::FreeModels(None)));
    }

    #[test]
    fn rejects_bare_or_unknown() {
        assert_eq!(classify("plain text"), None);
        assert_eq!(classify("/"), None);
        assert_eq!(classify("/team"), None, "goal required");
        assert_eq!(classify("/company ship the shop"), Some(Command::Company("ship the shop".into())));
        assert_eq!(classify("/company"), None, "goal required");
        assert_eq!(classify("/resume"), None, "reference required");
        assert_eq!(classify("/plan extra"), None, "no stray args");
        assert_eq!(classify("/deploy staging"), None, "user command template");
        assert_eq!(classify("/unknown"), None);
        assert_eq!(classify("/edit"), None, "needs path and instruction");
        assert_eq!(classify("/edit only-a-path.md"), None, "needs an instruction");
        assert_eq!(classify("/review now"), None, "no stray args");
        assert_eq!(classify("/parallel"), None, "task required");
        assert_eq!(classify("/deep"), None, "task required");
        assert_eq!(classify("/mission resume"), Some(Command::MissionCtl("resume".into())));
        assert_eq!(classify("/mission status"), Some(Command::MissionCtl("status".into())));
        assert_eq!(
            classify("/mission resume the old app"),
            Some(Command::Mission { kind: None, goal: "resume the old app".into() }),
            "only the bare word is a control"
        );
        assert_eq!(classify("/deep 3"), None, "a number alone is no task");
        assert_eq!(classify("/deep 9 x"), None, "at most 5 attempts");
        assert_eq!(
            classify("/deep 4 fix the parser"),
            Some(Command::Deep { attempts: Some(4), task: "fix the parser".into() })
        );
        assert_eq!(
            classify("/deep fix the parser"),
            Some(Command::Deep { attempts: None, task: "fix the parser".into() })
        );
        assert_eq!(classify("/mission"), None, "goal required");
        assert_eq!(classify("/mission custom"), None, "kind without goal");
        assert_eq!(classify("/mission explore"), None, "kind without goal");
        assert_eq!(classify("/skill"), None, "needs install <src>");
        assert_eq!(classify("/skill install"), None, "needs a source");
        assert_eq!(classify("/skill list"), None, "only install is builtin");
        assert_eq!(classify("/help now"), None, "no stray args");
        assert_eq!(classify("/sessions 3"), None, "no stray args");
    }

    #[test]
    fn parses_ponytail_levels() {
        use crate::agents::PonytailLevel;
        assert_eq!(classify("/ponytail"), Some(Command::Ponytail(None)));
        assert_eq!(classify("/ponytail ultra"), Some(Command::Ponytail(Some(PonytailLevel::Ultra))));
        assert_eq!(classify("/ponytail OFF"), Some(Command::Ponytail(Some(PonytailLevel::Off))));
        assert_eq!(classify("/ponytail max"), None, "unknown level");
    }

    #[test]
    fn bad_builtin_arguments_are_usage_errors() {
        let e = usage_error("/ponytail max").expect("unknown level");
        assert!(e.contains("/ponytail [level]"), "{e}");
        assert!(usage_error("/resume").is_some(), "missing argument");
        assert_eq!(usage_error("/ponytail ultra"), None, "valid builtin");
        assert_eq!(usage_error("fix the bug"), None, "plain text");
        assert_eq!(usage_error("/mytemplate x"), None, "unknown verbs go through");
    }

    #[test]
    fn every_builtin_verb_is_classified_or_arg_gated() {
        // The registry and the parser must not drift apart: a registered
        // command must either parse on its own, or parse once given args.
        for b in builtins() {
            let typed = match b.name {
                // Two-part arguments need a real sample, not a single token.
                "edit" => "/edit src/lib.rs add a log line".to_string(),
                "skill" => "/skill install ./skills/x.md".to_string(),
                "ponytail" => "/ponytail lite".to_string(),
                "pack" => "/pack list".to_string(),
                "autoreset" => "/autoreset on".to_string(),
                _ if b.args.is_empty() => format!("/{}", b.name),
                _ => format!("/{} x", b.name),
            };
            assert!(classify(&typed).is_some(), "`{typed}` is registered but does not classify");
        }
    }

    #[test]
    fn registry_is_alphabetical_and_unique() {
        let names: Vec<&str> = builtins().iter().map(|b| b.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted, "palette order should be alphabetical");
        let mut dedup = names.clone();
        dedup.dedup();
        assert_eq!(names, dedup, "no duplicate verbs");
        assert!(builtins().iter().all(|b| !b.help.is_empty()), "every command is documented");
    }

    #[test]
    fn help_text_lists_every_command() {
        let t = help_text();
        for b in builtins() {
            assert!(t.contains(b.name), "help omits {}", b.name);
        }
        assert!(t.contains("Ctrl+C"));
        assert!(t.contains("Tab"));
    }
}
