//! "Asked but not found": every task the decision model found no skill for
//! is noted, and `/gaps` groups them, so the next skill to write is the one
//! people keep asking for.
//!
//! Idea from bitrina.ru (2026-11-14): its store dashboard's best screen is
//! "what shoppers search for but do not find". Here the shoppers are the
//! user's own messages and the catalog is the skills folder.

use crate::decide::Decision;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Only the newest part of the log is kept once it passes this size.
const MAX_BYTES: u64 = 512 * 1024;
/// `/gaps` looks this far back.
const WINDOW_SECS: i64 = 30 * 24 * 3600;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Gap {
    ts: i64,
    kind: String,
    /// What the work produces (`web_page`, `bug_fix` …), when the decision
    /// model named it.
    #[serde(default)]
    output: Option<String>,
    project: String,
    text: String,
}

fn log_path(state_dir: &Path) -> PathBuf {
    state_dir.join("gaps.jsonl")
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Note `request` when it asks for work and no skill fits. Chat and
/// questions are not gaps; nor is a task with a skill. Never fails the run.
pub fn record(state_dir: &Path, project: &Path, d: &Decision, request: &str) {
    if !d.is_task() || d.skill.is_some() {
        return;
    }
    let text: String = request.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(240).collect();
    let gap = Gap {
        ts: now(),
        kind: d.kind.name().to_string(),
        output: d.output.clone(),
        project: project.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        text,
    };
    let _ = append(&log_path(state_dir), &gap);
}

fn append(path: &Path, gap: &Gap) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let keep: Vec<&str> = text.lines().collect();
        let half = keep[keep.len() / 2..].join("\n");
        std::fs::write(path, format!("{half}\n"))?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(f, "{}", serde_json::to_string(gap).unwrap_or_default())
}

/// The `/gaps` report: the last 30 days of tasks with no skill, grouped by
/// what they produce, most asked first.
pub fn report(state_dir: &Path) -> String {
    report_at(&log_path(state_dir), now())
}

fn report_at(path: &Path, now: i64) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let gaps: Vec<Gap> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Gap>(l).ok())
        .filter(|g| now - g.ts <= WINDOW_SECS)
        .collect();
    if gaps.is_empty() {
        return "No gaps in the last 30 days: every task had a skill, or the decision model was off \
                (it needs [decision] api_key or $OPENROUTER_API_KEY)."
            .to_string();
    }
    let mut groups: HashMap<String, Vec<&Gap>> = HashMap::new();
    for g in &gaps {
        let name = g.output.clone().unwrap_or_else(|| format!("{} work", g.kind));
        groups.entry(name).or_default().push(g);
    }
    let mut groups: Vec<(String, Vec<&Gap>)> = groups.into_iter().collect();
    groups.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    let mut out = format!(
        "Asked for, but no skill covered it — {} task{} in the last 30 days:\n",
        gaps.len(),
        if gaps.len() == 1 { "" } else { "s" }
    );
    for (name, list) in groups.iter().take(8) {
        let words = common_words(list);
        let about = if words.is_empty() { String::new() } else { format!(" — about {}", words.join(", ")) };
        out.push_str(&format!("\n  {} × {name}{about}\n", list.len()));
        for g in list.iter().rev().take(2) {
            let where_ = if g.project.is_empty() { String::new() } else { format!(" ({})", g.project) };
            out.push_str(&format!("      \"{}\"{where_}\n", g.text));
        }
    }
    let top = &groups[0].0;
    out.push_str(&format!(
        "\nThe top one is the skill worth writing next: ask \"write a skill for {top}\", or add one with \
         /skill install <path|url>."
    ));
    out
}

/// Words that recur across a group's requests (at least twice), most first.
fn common_words(list: &[&Gap]) -> Vec<String> {
    const SKIP: &[&str] = &[
        "the", "and", "for", "with", "this", "that", "from", "into", "make", "create", "build", "add", "fix", "please",
        "can", "you", "want", "need", "should", "will", "have", "are", "our", "my", "new", "page", "all", "its", "but",
        "not", "use", "using", "like", "then", "also", "some", "just", "about", "kar", "karo", "hai", "mein", "ke",
    ];
    let mut count: HashMap<String, usize> = HashMap::new();
    for g in list {
        let mut seen = std::collections::HashSet::new();
        for w in g.text.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
            if w.chars().count() >= 3 && !SKIP.contains(&w) && seen.insert(w.to_string()) {
                *count.entry(w.to_string()).or_default() += 1;
            }
        }
    }
    let mut v: Vec<(String, usize)> = count.into_iter().filter(|(_, n)| *n >= 2).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.into_iter().take(3).map(|(w, _)| w).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decide::Kind;

    fn d(kind: Kind, output: Option<&str>, skill: Option<&str>) -> Decision {
        Decision {
            kind,
            kind_p: None,
            size: None,
            size_p: None,
            skill: skill.map(str::to_string),
            output: output.map(str::to_string),
            model: "m".into(),
            cost: None,
        }
    }

    #[test]
    fn only_tasks_without_a_skill_are_gaps_and_the_most_asked_comes_first() {
        let dir = std::env::temp_dir().join(format!("ocrs-gaps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let proj = Path::new("/work/shop");
        record(&dir, proj, &d(Kind::Build, Some("web_page"), None), "make a landing page for the shoes store");
        record(&dir, proj, &d(Kind::Build, Some("web_page"), None), "landing page for winter shoes sale");
        record(&dir, proj, &d(Kind::Fix, Some("bug_fix"), None), "the cart total is wrong");
        record(&dir, proj, &d(Kind::Build, Some("web_page"), Some("frontend-design")), "has a skill");
        record(&dir, proj, &d(Kind::Question, None, None), "why is the sky blue");
        record(&dir, proj, &d(Kind::Chat, None, None), "hi");
        let r = report(&dir);
        assert!(r.contains("3 tasks in the last 30 days"), "{r}");
        let web = r.find("2 × web_page").expect(&r);
        let bug = r.find("1 × bug_fix").expect(&r);
        assert!(web < bug, "most asked first: {r}");
        assert!(r.contains("about landing, shoes"), "{r}");
        assert!(r.contains("\"landing page for winter shoes sale\" (shop)"), "{r}");
        assert!(!r.contains("has a skill") && !r.contains("sky"), "{r}");
        assert!(r.contains("write a skill for web_page"), "{r}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_gaps_and_an_empty_log_say_so() {
        let dir = std::env::temp_dir().join(format!("ocrs-gaps-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(report(&dir).starts_with("No gaps"));
        let old = Gap { ts: 1, kind: "build".into(), output: None, project: String::new(), text: "x".into() };
        append(&log_path(&dir), &old).unwrap();
        assert!(report_at(&log_path(&dir), now()).starts_with("No gaps"), "older than 30 days");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
