//! Ghost run: the agent starts before Enter.
//!
//! While the user types (desktop app), every pause asks the decision model
//! what the message is (build, fix, run, question, chat), whether it gets a
//! plan and which skill fits, and picks the files the message names. The
//! guess shows under the message box, so a misunderstanding is visible and
//! fixable before it costs a request. Sending the same text then:
//! - reuses the decision instead of asking again (seen 2026-11-14: the
//!   decision took 23 s before a reply could start, on a slow network);
//! - hands the model the named files, read at send time, so it does not
//!   spend a whole request on each `read` first.
//!
//! Only read-only work happens early: one decision call and a look at the
//! project map. Nothing is edited, no command runs, the main model is not
//! called. A guess about other text is dropped, never used.

use crate::decide::{Decision, Kind};
use crate::server::{Shared, TraceSpan};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Files the guess may name (and the note may carry).
pub const MAX_FILES: usize = 4;
/// Characters of one file in the note; a longer file is cut, with a pointer
/// to `read` for the rest.
const FILE_CHARS: usize = 24_000;
/// Characters of all files in the note together (~12k tokens).
const NOTE_CHARS: usize = 48_000;
/// A guess older than this is not reused: the project may have changed.
const FRESH: Duration = Duration::from_secs(600);

/// What the composer shows under the message box.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Preview {
    /// The draft the guess is about (whitespace collapsed).
    pub text: String,
    /// build / fix / run / question / chat; `None` when no decision model
    /// answered (off, no key, offline).
    pub kind: Option<String>,
    /// The run will write a short plan first (build and fix work).
    pub plan: bool,
    pub skill: Option<String>,
    /// Files the message names, best first (paths from the project folder).
    pub files: Vec<String>,
    /// How long the guess took, in ms.
    pub ms: u64,
    /// The user picked the kind themselves.
    pub chosen: bool,
}

/// A guess as kept until the message is sent.
#[derive(Debug, Clone)]
struct Entry {
    key: String,
    /// The last reply when the guess was made: the decision depends on it.
    context: Option<String>,
    decision: Option<Decision>,
    files: Vec<String>,
    started: Instant,
    ms: u64,
    chosen: Option<Kind>,
}

/// What a sent message gets from its guess.
#[derive(Debug, Clone)]
pub struct Ghost {
    pub decision: Option<Decision>,
    pub files: Vec<String>,
}

fn guesses() -> &'static Mutex<HashMap<String, Entry>> {
    static MAP: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    MAP.get_or_init(Default::default)
}

fn with_map<T>(f: impl FnOnce(&mut HashMap<String, Entry>) -> T) -> T {
    f(&mut guesses().lock().unwrap_or_else(|e| e.into_inner()))
}

/// The text a guess is about: whitespace does not make it another message.
pub fn key(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Worth a guess: a request of two words or more, not a slash command or
/// one of the app's own messages.
pub fn worth(text: &str) -> bool {
    let t = text.trim();
    crate::decide::wanted(t) && !t.starts_with('$') && t.split_whitespace().count() >= 2 && t.chars().count() >= 8
}

/// Drop the guess for a chat (the box was cleared).
pub fn forget(session_id: &str) {
    with_map(|m| m.remove(session_id));
}

/// The guess for this draft: from the cache when the text is the same,
/// else one decision call and a look at the project map. `None` when the
/// draft is not worth a guess or the ghost run is off.
pub async fn preview(st: &Shared, session_id: &str, text: &str) -> Option<Preview> {
    if !st.cfg.decision.while_typing || !worth(text) {
        forget(session_id);
        return None;
    }
    let k = key(text);
    if let Some(e) = with_map(|m| m.get(session_id).filter(|e| e.key == k).cloned()) {
        return Some(preview_of(&e));
    }
    let started = Instant::now();
    let span = TraceSpan::start(st, session_id, "ghost", "ghost run", "reading ahead while you type".into());
    let inputs = crate::server::decide_inputs(st, session_id, text).await;
    let context = inputs.as_ref().and_then(|i| i.3.clone());
    let decision = match inputs {
        Some((route, api_key, skills, ctx)) => {
            crate::decide::decide(&route, &api_key, text, ctx.as_deref(), &skills).await.ok()
        }
        None => None,
    };
    let ws = st.workspace_for_async(session_id).await;
    let state_dir = st.state_dir.clone();
    let draft = text.to_string();
    let files = tokio::task::spawn_blocking(move || {
        let entries = crate::repomap::scan(&ws, &state_dir);
        crate::repomap::likely_files(&entries, &draft, MAX_FILES)
    })
    .await
    .unwrap_or_default();
    let entry = Entry {
        key: k,
        context,
        decision,
        files,
        started,
        ms: started.elapsed().as_millis() as u64,
        chosen: None,
    };
    let preview = preview_of(&entry);
    span.done(summary(&preview));
    // A slower guess about older text must not replace a newer one.
    with_map(|m| {
        if m.get(session_id).is_none_or(|old| old.started <= entry.started) {
            m.insert(session_id.to_string(), entry);
        }
    });
    Some(preview)
}

/// The user corrected the kind ("not a fix"): the guess keeps the rest, and
/// the run uses this kind.
pub fn choose_kind(session_id: &str, kind: &str) -> Option<Preview> {
    let kind = Kind::parse(kind)?;
    with_map(|m| {
        let e = m.get_mut(session_id)?;
        e.chosen = Some(kind);
        Some(preview_of(e))
    })
}

/// The guess for the message being sent, when it is about exactly this
/// text, still fresh, and the chat has not moved on since (`context` = the
/// last reply now). The guess is used up either way. A draft typed in a
/// new chat is kept under `""` until the chat exists, so that is tried too.
pub fn take(session_id: &str, text: &str, context: Option<&str>) -> Option<Ghost> {
    let k = key(text);
    let entry = with_map(|m| {
        let own = m.remove(session_id).filter(|e| e.key == k);
        // The new-chat draft is only used up by the message it was about.
        own.or_else(|| m.get("").filter(|e| e.key == k).is_some().then(|| m.remove("")).flatten())
    })?;
    if entry.started.elapsed() > FRESH {
        return None;
    }
    // The decision read the last reply; a reply since then can change it.
    let decision = if entry.context.as_deref() == context { entry.decision } else { None };
    let decision = match (decision, entry.chosen) {
        (Some(mut d), Some(k)) => {
            d.kind = k;
            // The user chose it: the model's doubt about its own guess is gone.
            d.kind_p = None;
            Some(d)
        }
        (None, Some(k)) => Some(Decision::chosen(k, "chosen by you")),
        (d, None) => d,
    };
    Some(Ghost { decision, files: entry.files })
}

fn preview_of(e: &Entry) -> Preview {
    let kind = e.chosen.or(e.decision.as_ref().map(|d| d.kind));
    Preview {
        text: e.key.clone(),
        kind: kind.map(|k| k.name().to_string()),
        plan: kind.is_some_and(|k| matches!(k, Kind::Build | Kind::Fix)),
        skill: e.decision.as_ref().and_then(|d| d.skill.clone()),
        files: e.files.clone(),
        ms: e.ms,
        chosen: e.chosen.is_some(),
    }
}

/// One line for the brain view and the log.
pub fn summary(p: &Preview) -> String {
    let mut s = p.kind.clone().unwrap_or_else(|| "no decision".into());
    if p.plan {
        s.push_str(" · plan first");
    }
    if let Some(k) = &p.skill {
        s.push_str(&format!(" · skill {k}"));
    }
    if !p.files.is_empty() {
        s.push_str(&format!(" · will read {}", p.files.join(", ")));
    }
    s
}

/// The named files, read now (at send time, so they are current), as one
/// note for the first request. `None` when there is nothing to read.
pub fn files_note(ws: &Path, files: &[String]) -> Option<String> {
    let mut out = String::new();
    let mut names = Vec::new();
    for rel in files.iter().take(MAX_FILES) {
        let path = ws.join(rel);
        // Only files inside the project, as `read` would allow.
        let inside = path.canonicalize().ok().zip(ws.canonicalize().ok()).is_some_and(|(p, w)| p.starts_with(w));
        let Some(text) = inside.then(|| std::fs::read(&path).ok()).flatten() else { continue };
        if text.contains(&0) {
            continue; // binary
        }
        let text = String::from_utf8_lossy(&text);
        let room = NOTE_CHARS.saturating_sub(out.len()).min(FILE_CHARS);
        if room < 500 {
            break;
        }
        let total = text.lines().count();
        let (body, cut) = if text.chars().count() > room {
            let body: String = text.chars().take(room).collect();
            let shown = body.lines().count();
            (body, Some(format!("(first {shown} of {total} lines; `read` it for the rest)")))
        } else {
            (text.into_owned(), None)
        };
        let lang = rel.rsplit('.').next().filter(|e| e.len() <= 5 && *e != rel.as_str()).unwrap_or("");
        out.push_str(&format!("\n### {rel}{}\n```{lang}\n{}\n```\n", cut.map(|c| format!(" {c}")).unwrap_or_default(), body.trim_end()));
        names.push(rel.as_str());
    }
    if names.is_empty() {
        return None;
    }
    Some(format!(
        "[ghost run] The request names these files; they were read just now, so you need not `read` them \
         again before working on them:\n{out}"
    ))
}

/// How the start of the files note reads ([`files_note`]).
const NOTE_HEAD: &str = "[ghost run] The request names these files";

/// A saved note as the transcript shows it: the files the ghost run handed
/// over are one line, not their whole text (that is for the model).
pub fn shown_note(text: &str) -> std::borrow::Cow<'_, str> {
    let Some(at) = text.find(NOTE_HEAD) else { return text.into() };
    // Each file starts with `### path`; the transcript may have joined the
    // lines, so the path is the word after the marker either way.
    let names: Vec<&str> = text[at..]
        .split("### ")
        .skip(1)
        .filter_map(|chunk| chunk.split_whitespace().next())
        .collect();
    let line = format!("[ghost run] The model got {} up front, read when you sent the message.", names.join(", "));
    let before = text[..at].trim_end();
    if before.is_empty() {
        line.into()
    } else {
        format!("{before}\n\n{line}").into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transcript_shows_the_files_note_as_one_line() {
        let ws = std::env::temp_dir().join(format!("ocrs-ghost-shown-{}", std::process::id()));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("a.rs"), "fn a() {}\n").unwrap();
        let note = files_note(&ws, &["a.rs".into()]).unwrap();
        assert_eq!(shown_note(&note), "[ghost run] The model got a.rs up front, read when you sent the message.");
        let with_spec = format!("Spec: do it\n\n{note}");
        assert!(shown_note(&with_spec).starts_with("Spec: do it\n\n[ghost run] The model got a.rs"));
        assert_eq!(shown_note("plain note"), "plain note");
        let _ = std::fs::remove_dir_all(&ws);
    }

    fn entry(key: &str, kind: Option<Kind>) -> Entry {
        Entry {
            key: super::key(key),
            context: None,
            decision: kind.map(|k| Decision::chosen(k, "m")),
            files: vec!["src/db.rs".into()],
            started: Instant::now(),
            ms: 5,
            chosen: None,
        }
    }

    #[test]
    fn a_guess_is_used_only_for_the_text_it_was_about() {
        with_map(|m| m.insert("ghost-t1".into(), entry("fix the bug in db.rs", Some(Kind::Fix))));
        assert!(take("ghost-t1", "fix the bug in server.rs", None).is_none(), "other text: not used");
        assert!(take("ghost-t1", "fix the bug in db.rs", None).is_none(), "used up by the first take");

        with_map(|m| m.insert("ghost-t2".into(), entry("fix  the bug\nin db.rs", Some(Kind::Fix))));
        let g = take("ghost-t2", "fix the bug in db.rs ", None).expect("whitespace does not matter");
        assert_eq!(g.decision.unwrap().kind, Kind::Fix);
        assert_eq!(g.files, ["src/db.rs"]);
    }

    #[test]
    fn a_reply_since_the_guess_drops_the_decision_but_keeps_the_files() {
        with_map(|m| m.insert("ghost-t3".into(), entry("why is this error coming", Some(Kind::Fix))));
        let g = take("ghost-t3", "why is this error coming", Some("a new reply")).unwrap();
        assert!(g.decision.is_none(), "the context changed: decide again");
        assert_eq!(g.files.len(), 1);
    }

    #[test]
    fn the_user_can_correct_the_kind() {
        // Both decision models read "why is this error coming?" as a fix.
        with_map(|m| m.insert("ghost-t4".into(), entry("why is this error coming", Some(Kind::Fix))));
        let p = choose_kind("ghost-t4", "question").unwrap();
        assert_eq!((p.kind.as_deref(), p.plan, p.chosen), (Some("question"), false, true));
        let g = take("ghost-t4", "why is this error coming", None).unwrap();
        assert_eq!(g.decision.unwrap().kind, Kind::Question);
        // A kind with no decision behind it still reaches the run.
        with_map(|m| m.insert("ghost-t5".into(), entry("make the page blue please", None)));
        choose_kind("ghost-t5", "build");
        assert_eq!(take("ghost-t5", "make the page blue please", None).unwrap().decision.unwrap().kind, Kind::Build);
    }

    #[test]
    fn a_draft_from_a_new_chat_reaches_the_chat_it_created() {
        with_map(|m| m.insert(String::new(), entry("add a dark mode toggle", Some(Kind::Build))));
        assert!(take("ses_new", "add a dark mode toggle", None).is_some());
    }

    #[test]
    fn only_requests_are_worth_a_guess() {
        assert!(worth("fix the login bug"));
        for no in ["hi", "/resume", "[verify] x", "$ cargo test", "thanks"] {
            assert!(!worth(no), "{no}");
        }
    }

    #[test]
    fn the_note_carries_named_files_from_inside_the_project_only() {
        let ws = std::env::temp_dir().join(format!("ocrs-ghost-{}", std::process::id()));
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::write(ws.join("src/db.rs"), "fn open() {}\n").unwrap();
        std::fs::write(ws.join("big.txt"), "x\n".repeat(30_000)).unwrap();
        std::fs::write(ws.join("logo.png"), [0u8, 159, 146, 150]).unwrap();
        let note = files_note(&ws, &["src/db.rs".into(), "../outside.rs".into(), "logo.png".into()]).unwrap();
        assert!(note.contains("### src/db.rs\n```rs\nfn open() {}\n```"), "{note}");
        assert!(!note.contains("outside") && !note.contains("logo.png"), "{note}");
        let big = files_note(&ws, &["big.txt".into()]).unwrap();
        assert!(big.contains("of 30000 lines; `read` it for the rest"), "{}", &big[..200]);
        assert!(big.len() < FILE_CHARS + 500);
        assert!(files_note(&ws, &["missing.rs".into()]).is_none());
        let _ = std::fs::remove_dir_all(&ws);
    }
}
