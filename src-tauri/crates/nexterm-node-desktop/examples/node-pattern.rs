//! Synthetic worker for the Node desktop acceptance tests. It has no display,
//! keyboard, clipboard or sound access and uses the same IPC as the real worker.
fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    if let Some(code) = nexterm_node_desktop::pattern_entry() {
        return code;
    }
    std::process::ExitCode::FAILURE
}
