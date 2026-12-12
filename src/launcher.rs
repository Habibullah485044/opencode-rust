//! `Habi.exe`: what the Start-menu and desktop shortcuts open.
//!
//! `opencode-rust.exe` is a console program (the terminal UI and headless
//! mode need one), so a shortcut straight to `opencode-rust.exe --gui`
//! opens a black console window behind the app. This launcher is a Windows
//! (no console) program: it starts `opencode-rust.exe --gui` next to it
//! with CREATE_NO_WINDOW, which gives the app a console nobody sees. The
//! shell commands the app runs share that hidden console, so they do not
//! flash windows either. Then the launcher exits.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    let exe = std::env::current_exe().ok();
    let app = exe.as_ref().and_then(|e| e.parent()).map(|d| d.join(APP_EXE));
    let Some(app) = app.filter(|a| a.is_file()) else {
        fail(&format!("{APP_EXE} was not found next to Habi.exe. Reinstall Habi Code."));
        return;
    };
    let mut cmd = std::process::Command::new(&app);
    cmd.arg("--gui").args(std::env::args_os().skip(1));
    // Chats start in the folder the shortcut gives (the user's home); the
    // app moves them to "Habi Projects" when that folder is no project.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    if let Err(e) = cmd.spawn() {
        fail(&format!("Habi Code could not start {}: {e}", app.display()));
    }
}

const APP_EXE: &str = if cfg!(windows) { "opencode-rust.exe" } else { "opencode-rust" };

/// A message box: this program has no console to print to.
fn fail(msg: &str) {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
        }
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (text, caption) = (wide(msg), wide("Habi Code"));
        // MB_OK | MB_ICONERROR
        unsafe { MessageBoxW(0, text.as_ptr(), caption.as_ptr(), 0x10) };
    }
    #[cfg(not(windows))]
    eprintln!("{msg}");
}
