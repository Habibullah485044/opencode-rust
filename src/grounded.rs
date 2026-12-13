//! Grounded answers: a question about the project is answered from its
//! code, with `file:line` for each claim, and an answer that talks about the
//! project's files without pointing at a single line says so.
//!
//! Idea from bitrina.ru (2026-11-14): its widget answers "only from your
//! catalog's product cards", never from general knowledge. Here the cards
//! are the files: a claim with a line number can be checked by opening it.

use regex::Regex;
use std::sync::OnceLock;

/// The note a question gets before the model answers.
pub const RULE: &str = "[grounded] This is a question about the project. Answer from its code: read the files \
    that matter, and give `path:line` for each claim about this code (e.g. `src/db.rs:120`). If something was not \
    read, say so instead of guessing.";

fn citation() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // `src/db.rs:120`, `db.rs:12-40`, `app/page.tsx#L33`
    // The extension starts with a letter: "version 1.2:3" is not a file.
    RE.get_or_init(|| Regex::new(r"[\w./\\-]+\.[A-Za-z][A-Za-z0-9]{0,5}(?::\d+|#L\d+)").expect("valid regex"))
}

/// Does the text point at a line of a file?
pub fn cites(text: &str) -> bool {
    citation().is_match(text)
}

/// The project files an answer names (by file name), at most a few.
fn named<'a>(answer: &str, files: &'a [String]) -> Vec<&'a str> {
    let lower = answer.to_lowercase();
    let mut out: Vec<&str> = files
        .iter()
        .filter(|rel| {
            let name = rel.rsplit('/').next().unwrap_or(rel).to_lowercase();
            // Short names ("a.rs", "mod.rs") match too much prose.
            name.len() >= 6 && lower.contains(&name)
        })
        .map(String::as_str)
        .collect();
    out.truncate(3);
    out
}

/// The flag for an answer about the project's code that cites no line, or
/// `None`. Short answers and answers that name no project file pass.
pub fn flag(answer: &str, files: &[String]) -> Option<String> {
    if answer.chars().count() < 300 || cites(answer) {
        return None;
    }
    let names = named(answer, files);
    if names.is_empty() {
        return None;
    }
    Some(format!(
        "[grounded] This answer talks about {} but points at no line, so it was not checked against the code. \
         Ask \"show me the lines\" to have it cite them.",
        names.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn citations_are_recognised() {
        assert!(cites("see src/db.rs:120 for the query"));
        assert!(cites("it is in `app/page.tsx#L33`"));
        assert!(cites("db.rs:12-40"));
        assert!(!cites("the db.rs file opens the database"));
        assert!(!cites("version 1.2:3 of the thing"), "no file extension of letters");
    }

    #[test]
    fn an_uncited_answer_about_project_files_is_flagged() {
        let files = vec!["src/server.rs".to_string(), "src/a.rs".to_string()];
        let long = "The heartbeat in server.rs asks the provider for its models every ten seconds and ".repeat(5);
        let f = flag(&long, &files).expect("flagged");
        assert!(f.contains("talks about src/server.rs but points at no line"), "{f}");
        assert!(flag(&format!("{long} (src/server.rs:960)"), &files).is_none(), "cited");
        assert!(flag("server.rs does it.", &files).is_none(), "short");
        assert!(
            flag(&"Rust is a language with ownership and borrowing rules. ".repeat(8), &files).is_none(),
            "no project file"
        );
    }
}
