//! "Usually changed together": after a run changes files, git history says
//! which other files normally change in the same commit, and the ones this
//! run left alone are named. No model call: a count over `git log`.
//!
//! Idea from bitrina.ru (2026-11-14): "for this jacket, add a scarf and
//! boots from your catalog". Here the basket is a change, and the history
//! is what earlier changes to the same file also needed (tests, docs,
//! a migration, the other half of an API).

use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Commits looked at, newest first.
const COMMITS: &str = "400";
/// A commit that touched more files than this is a bulk change (format,
/// rename, vendoring): it says nothing about which files belong together.
const BULK: usize = 40;
/// A file needs this many commits before its partners mean anything.
const MIN_COMMITS: usize = 4;
/// And a partner must be in this share of them.
const MIN_SHARE: f64 = 0.6;

#[derive(Debug, Clone, PartialEq)]
pub struct Hint {
    pub file: String,
    pub partner: String,
    /// Commits with both files, of the commits with `file`.
    pub together: usize,
    pub of: usize,
}

/// The commits' file lists (paths from the repository root), newest first.
fn history(root: &Path) -> Vec<Vec<String>> {
    let Ok(log) = crate::gitsnap::git(
        root,
        &["log", "-n", COMMITS, "--no-merges", "--name-only", "--pretty=format:%x1e"],
    ) else {
        return Vec::new();
    };
    log.split('\u{1e}')
        .map(|c| c.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect::<Vec<_>>())
        .filter(|c| !c.is_empty() && c.len() <= BULK)
        .collect()
}

/// For each changed file with enough history, the files that came with it
/// in most of its commits but are not among `changed`. Best first, at most 3.
pub fn hints(history: &[Vec<String>], changed: &[String], exists: impl Fn(&str) -> bool) -> Vec<Hint> {
    let changed_set: HashSet<&str> = changed.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    for file in changed {
        let with: Vec<&Vec<String>> = history.iter().filter(|c| c.iter().any(|f| f == file)).collect();
        if with.len() < MIN_COMMITS {
            continue;
        }
        let mut partners: HashMap<&str, usize> = HashMap::new();
        for c in &with {
            for f in c.iter().filter(|f| *f != file) {
                *partners.entry(f.as_str()).or_default() += 1;
            }
        }
        for (partner, n) in partners {
            if n as f64 / with.len() as f64 >= MIN_SHARE && !changed_set.contains(partner) && exists(partner) {
                out.push(Hint { file: file.clone(), partner: partner.to_string(), together: n, of: with.len() });
            }
        }
    }
    out.sort_by(|a, b| {
        let (ra, rb) = (a.together as f64 / a.of as f64, b.together as f64 / b.of as f64);
        rb.total_cmp(&ra).then(b.together.cmp(&a.together)).then_with(|| a.partner.cmp(&b.partner))
    });
    // One hint per partner: two changed files pointing at the same test is one gap.
    let mut seen = HashSet::new();
    out.retain(|h| seen.insert(h.partner.clone()));
    out.truncate(3);
    out
}

/// The note after a run in `ws`: files this run changed (uncommitted and
/// modified since `since`) whose usual partners it did not touch. `None`
/// when there is nothing to say (no git, no history, nothing missing).
pub fn note_after_run(ws: &Path, since: std::time::SystemTime) -> Option<String> {
    let top = crate::gitsnap::git(ws, &["rev-parse", "--show-toplevel"]).ok()?;
    let top = std::path::PathBuf::from(top.trim());
    // Porcelain v1 paths are always from the repository root.
    let status = crate::gitsnap::git(&top, &["status", "--porcelain", "--untracked-files=no"]).ok()?;
    let changed: Vec<String> = status
        .lines()
        .filter_map(|l| l.get(3..))
        .map(|p| p.rsplit(" -> ").next().unwrap_or(p).trim_matches('"').to_string())
        .filter(|p| {
            std::fs::metadata(top.join(p)).and_then(|m| m.modified()).is_ok_and(|t| t >= since)
        })
        .collect();
    if changed.is_empty() {
        return None;
    }
    let found = hints(&history(&top), &changed, |p| top.join(p).exists());
    if found.is_empty() {
        return None;
    }
    let lines: Vec<String> = found
        .iter()
        .map(|h| format!("- `{}` changed with `{}` in {} of its last {} commits", h.file, h.partner, h.together, h.of))
        .collect();
    Some(format!(
        "Usually changed together (git history), not touched this time:\n{}\nWorth a look if the change is not complete without them.",
        lines.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(files: &[&str]) -> Vec<String> {
        files.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn partners_left_out_are_named_best_first() {
        let history = vec![
            c(&["src/server.rs", "src/server/tests.rs"]),
            c(&["src/server.rs", "src/server/tests.rs", "README.md"]),
            c(&["src/server.rs", "src/server/tests.rs"]),
            c(&["src/server.rs"]),
            c(&["src/server.rs", "src/server/tests.rs", "docs/api.md"]),
            c(&["src/db.rs", "migrations/1.sql"]),
            c(&["src/db.rs", "migrations/2.sql"]),
        ];
        let all = |_: &str| true;
        let h = hints(&history, &c(&["src/server.rs"]), all);
        assert_eq!(h, vec![Hint { file: "src/server.rs".into(), partner: "src/server/tests.rs".into(), together: 4, of: 5 }]);
        // Already changed in this run: nothing to say.
        assert!(hints(&history, &c(&["src/server.rs", "src/server/tests.rs"]), all).is_empty());
        // Too little history for db.rs (2 commits).
        assert!(hints(&history, &c(&["src/db.rs"]), all).is_empty());
        // A partner that was deleted since is not suggested.
        assert!(hints(&history, &c(&["src/server.rs"]), |p| p != "src/server/tests.rs").is_empty());
    }
}
