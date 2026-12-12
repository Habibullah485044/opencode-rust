//! The open chat's project folder: where plain chats work, its git state,
//! its files (`@` autocomplete) and opening it in a code editor.

use super::*;

pub use crate::project_folder::chat_home;

/// The folder of the open chat's project (the start folder without one).
pub(super) fn chat_root(gs: &GuiState, st: &server::AppState) -> std::path::PathBuf {
    gs.current_project()
        .and_then(|id| gs.projects.iter().find(|p| p.id == id).map(|p| std::path::PathBuf::from(&p.root)))
        .unwrap_or_else(|| st.workspace.clone())
}

/// Branch name and number of changed files, when `root` is in a git repo.
pub(super) fn git_state(root: &std::path::Path) -> Option<(String, usize)> {
    let branch = crate::gitsnap::git(root, &["branch", "--show-current"]).ok()?;
    let branch = branch.trim();
    let branch = if branch.is_empty() { "detached".to_string() } else { branch.to_string() };
    let changed = crate::gitsnap::git(root, &["status", "--porcelain", "--", "."])
        .map(|s| s.lines().filter(|l| !l[3.min(l.len())..].starts_with(".opencode/")).count())
        .unwrap_or(0);
    Some((branch, changed))
}

/// T-042: why `name` cannot be a new branch, following git's ref-format
/// rules (`git check-ref-format --branch`; `@`, `~`, `^`, `:`, spaces and
/// the like fail the character check), so the user gets our message
/// instead of git's stderr. `None` = usable.
pub(super) fn branch_name_problem(name: &str) -> Option<String> {
    let why = if name.is_empty() {
        "it is empty"
    } else if !name.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '/' | '.')) {
        "use only letters, digits, - _ / ."
    } else if name.starts_with('-') {
        "it cannot start with -"
    } else if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        "it cannot start or end with /, or have // in it"
    } else if name.contains("..") {
        "it cannot contain .."
    } else if name.ends_with('.') {
        "it cannot end with ."
    } else if name.split('/').any(|part| part.starts_with('.') || part.ends_with(".lock")) {
        "no part between / may start with . or end with .lock"
    } else {
        return None;
    };
    Some(format!("\"{name}\" is not a usable branch name: {why}."))
}

/// Files of the project whose path contains `query` (case-insensitive),
/// shortest paths first; `.gitignore` is respected.
pub(super) fn find_project_files(root: &std::path::Path, query: &str, max: usize) -> Vec<String> {
    let q = query.to_lowercase().replace('\\', "/");
    let mut hits: Vec<String> = Vec::new();
    let walk = ignore::WalkBuilder::new(root).hidden(true).max_depth(Some(12)).build();
    for entry in walk.flatten().take(20_000) {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else { continue };
        let rel = rel.to_string_lossy().replace('\\', "/");
        if q.is_empty() || rel.to_lowercase().contains(&q) {
            hits.push(rel);
        }
    }
    hits.sort_by_key(|p| (p.len(), p.clone()));
    hits.truncate(max);
    hits
}

/// Code editors that can open a folder, found on this machine: (name, program).
pub(super) fn find_editors() -> Vec<(&'static str, std::path::PathBuf)> {
    let mut found = Vec::new();
    let candidates: &[(&str, &[&str])] =
        &[("VS Code", &["code.cmd", "code"]), ("Cursor", &["cursor.cmd", "cursor"]), ("Zed", &["zed.exe", "zed"])];
    let path = std::env::var_os("PATH").unwrap_or_default();
    for (name, files) in candidates {
        let hit = std::env::split_paths(&path).find_map(|dir| files.iter().map(|f| dir.join(f)).find(|p| p.is_file()));
        if let Some(p) = hit {
            found.push((*name, p));
        }
    }
    found
}

/// Open `folder` in the editor called `name` (or the first one found).
pub(super) fn open_in_editor(name: Option<&str>, folder: &std::path::Path) -> Result<&'static str, String> {
    let editors = find_editors();
    let (label, program) = editors
        .iter()
        .find(|(n, _)| name.is_none_or(|want| want == *n))
        .or(editors.first())
        .ok_or("no VS Code, Cursor or Zed found on PATH")?;
    let mut cmd = if program.extension().is_some_and(|e| e == "cmd") {
        // A .cmd launcher runs through cmd.exe.
        let mut c = std::process::Command::new("cmd");
        c.arg("/C").arg(program).arg(folder);
        c
    } else {
        let mut c = std::process::Command::new(program);
        c.arg(folder);
        c
    };
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flash
    }
    cmd.spawn().map(|_| *label).map_err(|e| format!("could not start {label}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T-042: names git refuses get our own message, not git's stderr.
    #[test]
    fn branch_names_follow_gits_rules() {
        for ok in ["feature/login", "fix-1.2", "v1.0_rc", "a/b/c"] {
            assert_eq!(branch_name_problem(ok), None, "{ok}");
        }
        for bad in [
            "",
            "a..b",
            "x.lock",
            "a/x.lock/b",
            ".hidden",
            "a/.b",
            "/lead",
            "trail/",
            "a//b",
            "a@{1}",
            "-x",
            "end.",
            "has space",
            "a~1",
            "a:b",
        ] {
            let why = branch_name_problem(bad).unwrap_or_else(|| panic!("{bad:?} accepted"));
            assert!(why.contains("is not a usable branch name"), "{why}");
        }
    }
}
