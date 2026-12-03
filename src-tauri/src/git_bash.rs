//! Git Bash lookup lives in `nexterm_core::git_bash`; this adds the frontend command.

pub use nexterm_core::git_bash::*;

/// For the frontend: the bash.exe a Git Bash pane would start, or null when Git for
/// Windows is not installed (the menus then leave Git Bash out).
#[tauri::command]
pub fn find_git_bash() -> Option<String> {
    find().map(|p| p.to_string_lossy().into_owned())
}
