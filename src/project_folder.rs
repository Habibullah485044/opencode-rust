//! Which start folders are a real project. Used by the server (what goes on
//! the project list) and the desktop app (where plain chats work).

use std::path::{Path, PathBuf};

fn canon(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// Where plain chats work. The start folder, unless it is no project: Habi's
/// own source (`cargo run` there put a user's mission into this code), the
/// folder the program sits in, the home folder, a system folder or a drive
/// root (a double-clicked app starts in one of those). Then `~/Habi Projects`.
pub fn chat_home(start: &Path) -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    let fallback = home.clone().unwrap_or_else(std::env::temp_dir).join("Habi Projects");
    let start_c = canon(start);
    let is_habi_source =
        std::fs::read_to_string(start.join("Cargo.toml")).is_ok_and(|t| t.contains("name = \"opencode-rust\""));
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(canon));
    // A whole folder name, not a prefix: "WindowsFormsApp1" is a project.
    let system = start_c.components().any(|c| {
        let name = c.as_os_str().to_string_lossy().to_lowercase();
        matches!(name.as_str(), "windows" | "program files" | "program files (x86)" | "programdata")
    });
    let unsuitable = is_habi_source
        || start_c.parent().is_none()
        || exe_dir.as_deref() == Some(start_c.as_path())
        || home.as_deref().map(canon).as_deref() == Some(start_c.as_path())
        || system;
    if unsuitable {
        fallback
    } else {
        start.to_path_buf()
    }
}

/// Whether `folder` belongs in the project list. Not a folder that is no
/// project (see [`chat_home`]), and not one inside the temp folder: test runs
/// and scripts start Habi there, and each one stayed in the sidebar as an
/// empty project. Chats started there still work in that folder; they are
/// just not filed under it.
pub fn is_listed_project(folder: &Path) -> bool {
    if chat_home(folder) != folder {
        return false;
    }
    let temp = canon(&std::env::temp_dir());
    // With TMP/TEMP unset Windows gives the profile folder (or a drive
    // root); then "under temp" would hide every real project.
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(|h| canon(Path::new(&h)));
    let temp_is_real = temp.parent().is_some() && !home.as_deref().is_some_and(|h| h.starts_with(&temp));
    !(temp_is_real && canon(folder).starts_with(&temp))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder outside the temp folder for the "normal project" cases.
    fn normal_folder(tag: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("ocrs-project-folder-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn chats_never_work_in_habis_own_source_or_system_folders() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(chat_home(src).ends_with("Habi Projects"), "Habi's own source is no project");
        let home = PathBuf::from(std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap());
        assert!(chat_home(&home).ends_with("Habi Projects"), "the home folder is no project");
        if cfg!(windows) {
            assert!(chat_home(Path::new("C:\\Windows\\System32")).ends_with("Habi Projects"));
            assert!(chat_home(Path::new("C:\\")).ends_with("Habi Projects"));
        }
        let project = normal_folder("home");
        assert_eq!(chat_home(&project), project, "a normal folder is the project");
        let _ = std::fs::remove_dir_all(&project);
    }

    #[test]
    fn temp_install_and_source_folders_are_not_listed() {
        let temp = std::env::temp_dir().join(format!("e2e-listed-{}", std::process::id()));
        std::fs::create_dir_all(&temp).unwrap();
        assert!(!is_listed_project(&temp), "a test run's temp folder is not a project");
        if chat_home(&std::env::temp_dir()) == std::env::temp_dir() {
            assert_eq!(chat_home(&temp), temp, "but chats started there still work there");
        }
        let _ = std::fs::remove_dir_all(&temp);

        let exe_dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        assert!(!is_listed_project(&exe_dir), "the folder Habi is installed in is not a project");
        assert!(!is_listed_project(Path::new(env!("CARGO_MANIFEST_DIR"))), "Habi's own source is not a project");

        let project = normal_folder("listed");
        if !canon(&project).starts_with(canon(&std::env::temp_dir())) {
            assert!(is_listed_project(&project), "a normal folder is listed");
        }
        let _ = std::fs::remove_dir_all(&project);
    }

    #[test]
    fn a_folder_whose_name_starts_with_windows_is_a_project() {
        let project = normal_folder("WindowsFormsApp1");
        assert_eq!(chat_home(&project), project, "only the Windows folder itself is a system folder");
        let _ = std::fs::remove_dir_all(&project);
    }
}
