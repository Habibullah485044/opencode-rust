//! Constraint pins: "don't touch the GUI", "only edit db.rs", "no new
//! dependencies" in a message become rules the run cannot break, checked in
//! code before every write, instead of text the model may forget by step 20.
//!
//! Idea from bitrina.ru (2026-11-14): "sneakers for the gym under 12 000 ₽
//! that don't slip" is read as hard conditions (budget, use, grip) that the
//! results must meet, not as words to match.
//!
//! A pin holds for the run of the message that said it (and that run's
//! turbo rounds); the next message starts with none. Only targets that match
//! real files of the project become pins, so ordinary prose pins nothing.

use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pin {
    /// Never write here: a file, or a folder (ends with `/`).
    Keep(String),
    /// Write only these files.
    Only(Vec<String>),
    /// No new packages: no manifest edits, no `cargo add` / `npm install x`.
    NoNewDeps,
}

/// Package manifests a new dependency would land in.
const MANIFESTS: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "requirements.txt",
    "pyproject.toml",
    "go.mod",
    "Gemfile",
    "composer.json",
    "pom.xml",
];

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("valid regex"))
}

/// The pins `text` states, resolved against the project's `files` (paths
/// from its folder, `/`-separated).
pub fn extract(text: &str, files: &[String]) -> Vec<Pin> {
    static KEEP: OnceLock<Regex> = OnceLock::new();
    static ONLY: OnceLock<Regex> = OnceLock::new();
    static DEPS: OnceLock<Regex> = OnceLock::new();
    let keep = re(
        &KEEP,
        r"(?i)\b(?:don'?t|do not|never|without|avoid)\s+(?:touch|chang|edit|modif|rewrit)\w*\s+(?:the\s+|any\s+|my\s+)?([\w./-]+)",
    );
    let only = re(&ONLY, r"(?i)\bonly\s+(?:change|edit|touch|modify)\s+(?:the\s+)?([\w./-]+\.[a-z0-9]{1,6})\b");
    let deps = re(
        &DEPS,
        r"(?i)\b(?:no\s+new|without\s+(?:adding\s+)?(?:any\s+)?(?:new\s+)?|don'?t\s+add\s+(?:any\s+)?(?:new\s+)?)\s*(?:dependenc|crate|package|librar)",
    );
    let mut pins = Vec::new();
    for cap in keep.captures_iter(text) {
        for target in resolve(&cap[1], files) {
            let pin = Pin::Keep(target);
            if !pins.contains(&pin) {
                pins.push(pin);
            }
        }
    }
    let only_files: Vec<String> =
        only.captures_iter(text).flat_map(|c| resolve(&c[1], files)).filter(|t| !t.ends_with('/')).collect();
    if !only_files.is_empty() {
        pins.push(Pin::Only(only_files));
    }
    if deps.is_match(text) {
        pins.push(Pin::NoNewDeps);
    }
    pins
}

/// What a word in the message points at among the project's files: the
/// file itself, a folder of that name, or the files with that stem
/// ("gui" → `src/gui.rs`, `src/gui.html`, `src/gui/`). Nothing for a word
/// no file is called.
fn resolve(word: &str, files: &[String]) -> Vec<String> {
    let w = word.trim_matches(|c: char| c == '.' || c == '/' || c == '-').to_lowercase();
    if w.chars().count() < 3
        || matches!(w.as_str(), "file" | "files" | "code" | "anything" | "other" | "rest" | "project")
    {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut add = |p: String| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    for rel in files {
        let lower = rel.to_lowercase();
        let segs: Vec<&str> = lower.split('/').collect();
        let file = segs.last().copied().unwrap_or("");
        let stem = file.split('.').next().unwrap_or(file);
        if lower == w || lower.ends_with(&format!("/{w}")) || file == w || stem == w {
            add(rel.clone());
        }
        // A folder of that name.
        if let Some(i) = segs[..segs.len().saturating_sub(1)].iter().position(|s| *s == w) {
            let dir: Vec<&str> = rel.split('/').take(i + 1).collect();
            add(format!("{}/", dir.join("/")));
        }
    }
    out.truncate(12);
    out
}

fn pinned() -> &'static Mutex<HashMap<String, Vec<Pin>>> {
    static MAP: OnceLock<Mutex<HashMap<String, Vec<Pin>>>> = OnceLock::new();
    MAP.get_or_init(Default::default)
}

/// The pins for a chat's run (empty = none).
pub fn set(session_id: &str, pins: Vec<Pin>) {
    let mut m = pinned().lock().unwrap_or_else(|e| e.into_inner());
    if pins.is_empty() {
        m.remove(session_id);
    } else {
        m.insert(session_id.to_string(), pins);
    }
}

/// Why this tool call breaks a pin of the chat, or `None`. `rel` turns a
/// tool's path into a path from the project folder.
pub fn blocks(session_id: &str, tool: &str, input: &Value, rel: impl Fn(&str) -> String) -> Option<String> {
    let pins = pinned().lock().unwrap_or_else(|e| e.into_inner()).get(session_id).cloned()?;
    if tool == "bash" {
        static ADD: OnceLock<Regex> = OnceLock::new();
        let add = re(
            &ADD,
            r"(?i)\b(?:cargo\s+add|npm\s+(?:i|install|add)\s+[^-\s]|pnpm\s+add|yarn\s+add|pip3?\s+install\s+[^-\s]|poetry\s+add|go\s+get|composer\s+require|gem\s+install)",
        );
        let cmd = input.get("command").and_then(Value::as_str).unwrap_or("");
        return (pins.contains(&Pin::NoNewDeps) && add.is_match(cmd))
            .then(|| "blocked by a pin: the user said no new dependencies for this task. Do it with what the project already has.".into());
    }
    if !matches!(tool, "write" | "edit") {
        return None;
    }
    let path = rel(input.get("path").and_then(Value::as_str)?).replace('\\', "/");
    let lower = path.to_lowercase();
    for pin in &pins {
        match pin {
            Pin::Keep(t) => {
                let t = t.to_lowercase();
                let hit = if t.ends_with('/') { lower.starts_with(&t) } else { lower == t };
                if hit {
                    return Some(format!(
                        "blocked by a pin: the user said not to change {t} in this task. Leave it as it is and do \
                         the work elsewhere, or say why it cannot be done without it."
                    ));
                }
            }
            Pin::Only(list) if !list.iter().any(|f| f.eq_ignore_ascii_case(&path)) => {
                return Some(format!(
                    "blocked by a pin: the user said to change only {} in this task, not {path}.",
                    list.join(", ")
                ));
            }
            Pin::NoNewDeps if MANIFESTS.iter().any(|m| lower.rsplit('/').next() == Some(&m.to_lowercase())) => {
                return Some(format!(
                    "blocked by a pin: the user said no new dependencies, and {path} is where they would go."
                ));
            }
            _ => {}
        }
    }
    None
}

/// The note that tells the user what was pinned.
pub fn describe(pins: &[Pin]) -> String {
    let parts: Vec<String> = pins
        .iter()
        .map(|p| match p {
            Pin::Keep(t) => format!("no changes to {t}"),
            Pin::Only(l) => format!("changes only in {}", l.join(", ")),
            Pin::NoNewDeps => "no new dependencies".to_string(),
        })
        .collect();
    format!("Pinned for this task (checked before every write): {}.", parts.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn files() -> Vec<String> {
        ["src/gui.html", "src/gui.rs", "src/gui/app.rs", "src/db.rs", "src/server/tests.rs", "Cargo.toml", "README.md"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn pins_come_from_the_words_and_match_real_files() {
        let p = extract("Fix the cart total but don't touch the gui, and no new dependencies please", &files());
        assert!(p.contains(&Pin::Keep("src/gui.html".into())), "{p:?}");
        assert!(p.contains(&Pin::Keep("src/gui/".into())), "{p:?}");
        assert!(p.contains(&Pin::NoNewDeps), "{p:?}");
        assert_eq!(extract("only edit db.rs for this", &files()), vec![Pin::Only(vec!["src/db.rs".into()])]);
        // Prose that names no file pins nothing.
        assert!(extract("don't change anything else, just be careful", &files()).is_empty());
        assert!(extract("never touch the moon", &files()).is_empty());
    }

    #[test]
    fn writes_that_break_a_pin_are_blocked_with_the_reason() {
        let sid = "pins-t1";
        set(sid, extract("don't touch the gui. no new crates", &files()));
        let rel = |p: &str| p.trim_start_matches("F:/ws/").to_string();
        let why = blocks(sid, "edit", &json!({"path": "F:/ws/src/gui/app.rs"}), rel).unwrap();
        assert!(why.contains("not to change src/gui/"), "{why}");
        assert!(blocks(sid, "write", &json!({"path": "src/db.rs"}), rel).is_none());
        assert!(blocks(sid, "edit", &json!({"path": "Cargo.toml"}), rel).unwrap().contains("no new dependencies"));
        assert!(blocks(sid, "bash", &json!({"command": "cargo add serde"}), rel).is_some());
        assert!(blocks(sid, "bash", &json!({"command": "cargo test"}), rel).is_none());
        assert!(
            blocks(sid, "bash", &json!({"command": "npm install"}), rel).is_none(),
            "installing what is listed is fine"
        );
        assert!(blocks(sid, "read", &json!({"path": "src/gui.rs"}), rel).is_none(), "reading is never pinned");
        set(sid, Vec::new());
        assert!(blocks(sid, "edit", &json!({"path": "src/gui.rs"}), rel).is_none(), "the next message starts clean");

        set(sid, vec![Pin::Only(vec!["src/db.rs".into()])]);
        assert!(blocks(sid, "edit", &json!({"path": "src/server/tests.rs"}), rel)
            .unwrap()
            .contains("change only src/db.rs"));
        assert!(blocks(sid, "edit", &json!({"path": "src/db.rs"}), rel).is_none());
        set(sid, Vec::new());
    }
}
