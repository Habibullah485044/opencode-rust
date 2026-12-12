//! Starting points for an empty chat, from the project itself: its
//! uncommitted work, a TODO in its code, a missing AGENTS.md, its last
//! commit. The generic chips ("Summarize this repo") come after these.
//!
//! Idea from bitrina.ru (2026-11-14): every store sets its own greeting and
//! `starter_queries`, so the widget opens on that shop's questions, not on
//! a generic "How can I help?".

use serde::Serialize;
use std::path::Path;

/// Files the TODO search opens at most, and their largest size.
const MAX_FILES: usize = 2_000;
const MAX_FILE_BYTES: u64 = 200_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Starter {
    /// The chip's bold line.
    pub title: String,
    /// The line under it.
    pub desc: String,
    /// What a click sends.
    pub text: String,
}

/// Up to four starting points for `root`, most useful first. Empty when
/// the folder gives nothing to go on (no git, no TODOs, AGENTS.md there).
pub fn for_project(root: &Path) -> Vec<Starter> {
    let mut out = Vec::new();
    if !root.is_dir() {
        return out;
    }
    let git = root.join(".git").exists() || crate::gitsnap::git(root, &["rev-parse", "--git-dir"]).is_ok();
    if git {
        let changed = crate::gitsnap::git(root, &["status", "--porcelain"])
            .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
            .unwrap_or(0);
        if changed > 0 {
            out.push(Starter {
                title: format!("Review {changed} changed file{}", if changed == 1 { "" } else { "s" }),
                desc: "Look over the uncommitted work before it goes in".into(),
                text: "Review the uncommitted changes in this project (git diff and new files): bugs, missing \
                       tests, anything left half done. Most serious first, with file:line."
                    .into(),
            });
        }
    }
    if let Some((rel, line, what)) = first_todo(root) {
        let file = rel.rsplit('/').next().unwrap_or(&rel).to_string();
        out.push(Starter {
            title: format!("Do the TODO in {file}:{line}"),
            desc: clip(&what, 80),
            text: format!(
                "In {rel} at line {line} there is a TODO: \"{what}\". Do it with the smallest change that fits \
                 the code around it, then run the project's check."
            ),
        });
    }
    if !root.join("AGENTS.md").exists() {
        out.push(Starter {
            title: "Write AGENTS.md".into(),
            desc: "So every chat starts knowing how this project builds and tests".into(),
            text: "/init".into(),
        });
    }
    if git {
        if let Ok(last) = crate::gitsnap::git(root, &["log", "-1", "--pretty=format:%h%x09%s"]) {
            if let Some((hash, subject)) = last.trim().split_once('\t') {
                out.push(Starter {
                    title: "Explain the last commit".into(),
                    desc: clip(subject, 80),
                    text: format!(
                        "Explain what the last commit ({hash}, \"{}\") changed and why, in plain words. Point \
                         at the files that matter.",
                        clip(subject, 120)
                    ),
                });
            }
        }
    }
    out.truncate(4);
    out
}

/// The first TODO or FIXME written in a comment: (path from `root`, line,
/// the text after the marker). Files the project ignores are skipped.
fn first_todo(root: &Path) -> Option<(String, usize, String)> {
    let walker = ignore::WalkBuilder::new(root).hidden(true).require_git(false).build();
    for entry in walker.filter_map(Result::ok).filter(|e| e.file_type().is_some_and(|t| t.is_file())).take(MAX_FILES) {
        let path = entry.path();
        if entry.metadata().map_or(true, |m| m.len() > MAX_FILE_BYTES) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        for (i, line) in text.lines().enumerate() {
            if let Some(what) = todo_in(line) {
                let rel = path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
                return Some((rel, i + 1, what));
            }
        }
    }
    None
}

/// The TODO text of a comment line, or `None`. `TODO` inside a string or a
/// name (`todo_store`) does not count.
fn todo_in(line: &str) -> Option<String> {
    let t = line.trim_start();
    let body = ["//", "#", "/*", "*", "--", "<!--", ";"].iter().find_map(|c| t.strip_prefix(c))?.trim_start();
    let body = body.trim_start_matches(['!', '/', '*']).trim_start();
    let rest = body.strip_prefix("TODO").or_else(|| body.strip_prefix("FIXME"))?;
    // "TODO:" "TODO(name):" "TODO -" or a space: a marker, not a word like TODOS.
    if rest.chars().next().is_some_and(|c| c.is_alphanumeric()) {
        return None;
    }
    let rest = rest.trim_start_matches(|c: char| c == '(' || c == ':' || c == '-' || c.is_whitespace());
    let rest = rest.split_once("):").map_or(rest, |(_, r)| r).trim().trim_end_matches(['*', '/', '-', '>']).trim();
    (rest.chars().count() >= 4).then(|| rest.to_string())
}

fn clip(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n - 1).collect::<String>())
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todo_markers_are_found_only_in_comments() {
        assert_eq!(todo_in("    // TODO: cache the map").as_deref(), Some("cache the map"));
        assert_eq!(todo_in("# FIXME handle empty input").as_deref(), Some("handle empty input"));
        assert_eq!(todo_in("/* TODO(ali): split this file */").as_deref(), Some("split this file"));
        assert_eq!(todo_in("<!-- TODO: real copy -->").as_deref(), Some("real copy"));
        assert_eq!(todo_in("let todo_store = TodoStore::open();"), None);
        assert_eq!(todo_in("println!(\"TODO list\");"), None);
        assert_eq!(todo_in("// TODOS are tracked in GitHub"), None);
        assert_eq!(todo_in("// TODO"), None, "nothing to do said");
    }

    #[test]
    fn a_project_gets_its_own_starting_points() {
        let root = std::env::temp_dir().join(format!("ocrs-starters-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "fn a() {}\n// TODO: handle the empty cart\nfn b() {}\n").unwrap();
        let got = for_project(&root);
        let titles: Vec<&str> = got.iter().map(|s| s.title.as_str()).collect();
        assert!(titles.contains(&"Do the TODO in lib.rs:2"), "{titles:?}");
        assert!(titles.contains(&"Write AGENTS.md"), "{titles:?}");
        let todo = got.iter().find(|s| s.title.starts_with("Do the TODO")).unwrap();
        assert!(todo.text.contains("src/lib.rs at line 2") && todo.text.contains("handle the empty cart"));
        std::fs::write(root.join("AGENTS.md"), "# notes\n").unwrap();
        assert!(!for_project(&root).iter().any(|s| s.title == "Write AGENTS.md"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
