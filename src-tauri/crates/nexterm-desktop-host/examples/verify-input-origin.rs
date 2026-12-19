//! Local Windows diagnostic for the desktop worker. No desktop sharing,
//! button presses, keystrokes or cursor displacement.
#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    nexterm_desktop_host::verify_input_origin()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This check requires an unlocked Windows desktop.");
}
