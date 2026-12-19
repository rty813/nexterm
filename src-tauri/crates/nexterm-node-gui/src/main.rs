#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    if let Some(code) = nexterm_node_desktop::worker_entry() {
        return code;
    }
    nexterm_node_gui::run();
    std::process::ExitCode::SUCCESS
}
