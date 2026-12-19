//! Keeps the remote node programs installed next to nexterm.exe (`nexterm-node.exe`,
//! `nexterm-node-gui.exe`, see `tauri.bundle.json`) online across an in-app update.
//!
//! Before the setup / MSI runs, [`stop_for_update`] stops the node programs started from the
//! install folder (their files would be in use otherwise) and writes what ran with which
//! arguments to `<data>/node-relaunch.json`. The new version calls [`relaunch_after_update`] at
//! startup and starts them again: the node GUI in the tray (`--minimized`), the command-line node
//! hidden. Processes in session 0 (services) are stopped but not started again: their service
//! manager does that. Manual installs are handled by the NSIS hooks (`windows/node-hooks.nsh`).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const FILE: &str = "node-relaunch.json";
const NODE_EXES: [&str; 2] = ["nexterm-node.exe", "nexterm-node-gui.exe"];
const GUI_EXE: &str = "nexterm-node-gui.exe";
const MINIMIZED_ARG: &str = "--minimized";
/// A record older than this (the update never finished, the app was not started for days) is dropped.
const MAX_AGE_MS: u64 = 24 * 60 * 60 * 1000;

/// One running process, as `Get-CimInstance Win32_Process` reports it.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct ProcInfo {
    pub process_id: u32,
    pub name: String,
    #[serde(default)]
    pub executable_path: Option<String>,
    #[serde(default)]
    pub command_line: Option<String>,
    #[serde(default)]
    pub session_id: u32,
}

/// A node program to start again after the update.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Relaunch {
    pub exe: PathBuf,
    /// The original arguments, unparsed (passed back verbatim).
    pub args: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    created_ms: u64,
    items: Vec<Relaunch>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn record_path() -> PathBuf {
    crate::app_paths::data_dir().join(FILE)
}

/// The arguments of a Windows command line: everything after the program (quoted or not).
pub fn args_after_exe(cmdline: &str) -> String {
    let s = cmdline.trim_start();
    let rest = if let Some(q) = s.strip_prefix('"') {
        match q.find('"') {
            Some(i) => &q[i + 1..],
            None => "",
        }
    } else {
        match s.find(char::is_whitespace) {
            Some(i) => &s[i..],
            None => "",
        }
    };
    rest.trim().to_string()
}

/// The node programs started from `install_dir` (case-insensitive, as Windows paths are).
pub fn node_processes(procs: &[ProcInfo], install_dir: &Path) -> Vec<ProcInfo> {
    let dir = install_dir.to_string_lossy().to_lowercase().trim_end_matches(['\\', '/']).to_string();
    procs
        .iter()
        .filter(|p| NODE_EXES.iter().any(|n| p.name.eq_ignore_ascii_case(n)))
        .filter(|p| {
            p.executable_path
                .as_deref()
                .map(|e| e.to_lowercase())
                .and_then(|e| Path::new(&e).parent().map(|d| d.to_string_lossy().trim_end_matches(['\\', '/']).to_string()))
                .is_some_and(|d| d == dir)
        })
        .cloned()
        .collect()
}

/// What to start again: user-session processes only, the GUI always in the tray. One entry per
/// program (a second instance would only bring the first one's window up, or fail its lock).
pub fn plan(stopped: &[ProcInfo]) -> Vec<Relaunch> {
    let mut out: Vec<Relaunch> = Vec::new();
    for p in stopped.iter().filter(|p| p.session_id != 0) {
        let Some(exe) = p.executable_path.as_deref() else { continue };
        let mut args = args_after_exe(p.command_line.as_deref().unwrap_or(""));
        // Desktop workers only live for one authorized stream. Never resume
        // them or let one displace the actual parent in the deduplicated list.
        if args.split_whitespace().next().is_some_and(|a| a.trim_matches('"') == "--nexterm-desktop-worker") {
            continue;
        }
        if p.name.eq_ignore_ascii_case(GUI_EXE) {
            // The PID and nonce are one-shot handoff data. A later upgrade must
            // start the GUI normally, keeping only the quoted data directory.
            if args.split_whitespace().next().is_some_and(|a| a.trim_matches('"') == "--nexterm-node-restart") {
                let Some(profile) = gui_restart_profile(&args) else { continue };
                args = profile.to_owned();
            }
            if !args.split_whitespace().any(|a| a == MINIMIZED_ARG) {
                args = if args.is_empty() { MINIMIZED_ARG.to_string() } else { format!("{args} {MINIMIZED_ARG}") };
            }
        }
        let exe = PathBuf::from(exe);
        if !out.iter().any(|r| r.exe.to_string_lossy().eq_ignore_ascii_case(&exe.to_string_lossy())) {
            out.push(Relaunch { exe, args });
        }
    }
    out
}

fn gui_restart_profile(args: &str) -> Option<&str> {
    let (_, rest) = args.split_once(char::is_whitespace)?;
    let (parent, rest) = rest.trim_start().split_once(char::is_whitespace)?;
    parent.parse::<u32>().ok()?;
    let (nonce, rest) = rest.trim_start().split_once(char::is_whitespace)?;
    if nonce.len() != 32 || !nonce.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let profile = rest.trim();
    let path = profile.strip_prefix("--data-dir \"")?.strip_suffix('"')?;
    (!path.is_empty() && !path.contains('"')).then_some(profile)
}

#[cfg(windows)]
fn hidden(cmd: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
}

#[cfg(not(windows))]
fn hidden(cmd: &mut std::process::Command) -> &mut std::process::Command {
    cmd
}

/// Every process with its path and command line (PowerShell / CIM: the command line of another
/// process is not available through a plain API).
fn list_processes() -> Result<Vec<ProcInfo>, String> {
    let names = NODE_EXES.iter().map(|n| format!("Name='{n}'")).collect::<Vec<_>>().join(" OR ");
    let script = format!(
        "Get-CimInstance Win32_Process -Filter \"{names}\" | \
         Select-Object ProcessId,Name,ExecutablePath,CommandLine,SessionId | ConvertTo-Json -Compress"
    );
    let out = hidden(std::process::Command::new("powershell.exe").args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &script,
    ]))
    .output()
    .map_err(|e| format!("无法列出进程：{e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    // One process is an object, several an array.
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("进程列表格式无效：{e}"))?;
    let list = if value.is_array() { value } else { serde_json::Value::Array(vec![value]) };
    serde_json::from_value(list).map_err(|e| format!("进程列表格式无效：{e}"))
}

fn kill(pid: u32) {
    let _ = hidden(std::process::Command::new("taskkill.exe").args(["/PID", &pid.to_string(), "/F"])).status();
}

/// Stops the node programs of this installation and remembers which to start again. Errors are
/// only logged: the installer's own hook stops them as well, and an update must not fail on this.
pub fn stop_for_update() {
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        stop_in(&dir);
    }
}

/// [`stop_for_update`] for the node programs started from `dir`.
pub fn stop_in(dir: &Path) {
    let procs = match list_processes() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("升级前检查节点程序失败：{e}");
            return;
        }
    };
    let running = node_processes(&procs, dir);
    if running.is_empty() {
        return;
    }
    let items = plan(&running);
    if !items.is_empty() {
        let record = Record { created_ms: now_ms(), items };
        match serde_json::to_vec(&record) {
            Ok(bytes) => {
                if let Err(e) = std::fs::write(record_path(), bytes) {
                    eprintln!("保存节点程序的重启记录失败：{e}");
                }
            }
            Err(e) => eprintln!("保存节点程序的重启记录失败：{e}"),
        }
    }
    for p in &running {
        eprintln!("升级前结束节点程序 {} (pid {})", p.name, p.process_id);
        kill(p.process_id);
    }
}

/// Starts what [`stop_for_update`] stopped (at startup of the new version, or of the old one
/// when the update was cancelled). Runs once: the record is removed first.
pub fn relaunch_after_update() {
    let path = record_path();
    let Ok(bytes) = std::fs::read(&path) else { return };
    let _ = std::fs::remove_file(&path);
    let Ok(record) = serde_json::from_slice::<Record>(&bytes) else { return };
    if now_ms().saturating_sub(record.created_ms) > MAX_AGE_MS {
        return;
    }
    for r in record.items {
        if !r.exe.is_file() {
            continue;
        }
        // The command-line node had a console; without one it runs hidden (approvals then go
        // through the node GUI or `nexterm-node approve`). The GUI hides itself (`--minimized`).
        let gui = r.exe.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(GUI_EXE));
        match start_detached(&r.exe, &r.args, !gui) {
            Ok(()) => eprintln!("升级后重新启动 {}", r.exe.display()),
            Err(e) => eprintln!("升级后重新启动 {} 失败：{e}", r.exe.display()),
        }
    }
}

/// Starts a program like Explorer does: unlike `Command::spawn`, which on Windows lets the
/// child inherit every inheritable handle of this process (pipes of whoever started nexterm),
/// the node starts with nothing of ours and outlives us cleanly.
#[cfg(windows)]
fn start_detached(exe: &Path, args: &str, hide: bool) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (verb, file, params) = (wide("open"), wide(&exe.to_string_lossy()), wide(args));
    let dir = exe.parent().map(|d| wide(&d.to_string_lossy()));
    let show = if hide { SW_HIDE } else { SW_SHOWNORMAL };
    // SAFETY: every pointer is a NUL-terminated UTF-16 buffer alive for the call.
    let code = unsafe {
        ShellExecuteW(
            0,
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            dir.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            show as i32,
        )
    };
    if code as isize <= 32 {
        return Err(format!("错误 {}", code as isize));
    }
    Ok(())
}

#[cfg(not(windows))]
fn start_detached(_exe: &Path, _args: &str, _hide: bool) -> Result<(), String> {
    Err("只支持 Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(id: u32, name: &str, exe: Option<&str>, cmd: &str, session: u32) -> ProcInfo {
        ProcInfo {
            process_id: id,
            name: name.into(),
            executable_path: exe.map(str::to_string),
            command_line: Some(cmd.into()),
            session_id: session,
        }
    }

    #[test]
    fn splits_arguments_off_the_program() {
        assert_eq!(args_after_exe(r#""C:\Program Files\Nexterm\nexterm-node.exe" run --data-dir "D:\n d""#), r#"run --data-dir "D:\n d""#);
        assert_eq!(args_after_exe(r"C:\Nexterm\nexterm-node.exe  run"), "run");
        assert_eq!(args_after_exe(r#""C:\a b\x.exe""#), "");
        assert_eq!(args_after_exe(r"C:\x.exe"), "");
        assert_eq!(args_after_exe(""), "");
    }

    #[test]
    fn picks_only_this_installation() {
        let dir = Path::new(r"C:\Users\u\AppData\Local\Nexterm");
        let procs = vec![
            proc(1, "nexterm-node-gui.exe", Some(r"c:\users\u\appdata\local\nexterm\nexterm-node-gui.exe"), "x", 1),
            proc(2, "nexterm-node.exe", Some(r"C:\Users\u\AppData\Local\Nexterm\nexterm-node.exe"), "x run", 1),
            proc(3, "nexterm-node.exe", Some(r"D:\tools\nexterm-node.exe"), "x run", 1),
            proc(4, "nexterm-node.exe", None, "", 1),
            proc(5, "nexterm.exe", Some(r"C:\Users\u\AppData\Local\Nexterm\nexterm.exe"), "", 1),
            proc(6, "nexterm-node.exe", Some(r"C:\Users\u\AppData\Local\Nexterm\sub\nexterm-node.exe"), "", 1),
        ];
        let ids: Vec<u32> = node_processes(&procs, dir).iter().map(|p| p.process_id).collect();
        assert_eq!(ids, vec![1, 2]);
        let with_slash: Vec<u32> = node_processes(&procs, Path::new(r"C:\Users\u\AppData\Local\Nexterm\")).iter().map(|p| p.process_id).collect();
        assert_eq!(with_slash, vec![1, 2]);
    }

    #[test]
    fn update_forgets_the_one_time_admin_handoff_but_keeps_the_profile() {
        let gui = r"C:\N\nexterm-node-gui.exe";
        let args = r#"--nexterm-node-restart 123 00000000000000000000000000000001 --data-dir "C:\N\节点 数据""#;
        let p = |args: &str| proc(1, GUI_EXE, Some(gui), &format!("\"{gui}\" {args}"), 1);
        assert_eq!(plan(&[p(args)])[0].args, r#"--data-dir "C:\N\节点 数据" --minimized"#);
        assert!(plan(&[p("--nexterm-node-restart 123")]).is_empty());
        assert!(plan(&[p(&format!("{args} --other"))]).is_empty());
    }

    #[test]
    fn relaunch_plan() {
        let gui = r"C:\N\nexterm-node-gui.exe";
        let cli = r"C:\N\nexterm-node.exe";
        let stopped = vec![
            // A worker can be listed first, but it must not displace the owner.
            proc(7, "nexterm-node-gui.exe", Some(gui), &format!("\"{gui}\" --nexterm-desktop-worker"), 1),
            proc(8, "nexterm-node.exe", Some(cli), &format!("{cli} --nexterm-desktop-worker"), 1),
            proc(1, "nexterm-node-gui.exe", Some(gui), &format!("\"{gui}\""), 1),
            proc(2, "nexterm-node-gui.exe", Some(gui), &format!("\"{gui}\" --minimized"), 1),
            proc(3, "nexterm-node.exe", Some(cli), &format!("{cli} --data-dir D:\\n run"), 1),
            // A service: its manager starts it again.
            proc(4, "nexterm-node.exe", Some(cli), &format!("{cli} run"), 0),
        ];
        let p = plan(&stopped);
        assert_eq!(
            p,
            vec![
                Relaunch { exe: gui.into(), args: "--minimized".into() },
                Relaunch { exe: cli.into(), args: r"--data-dir D:\n run".into() },
            ]
        );
        let gui_args = plan(&[proc(1, "nexterm-node-gui.exe", Some(gui), &format!("\"{gui}\" --data-dir D:\\n"), 1)]);
        assert_eq!(gui_args[0].args, r"--data-dir D:\n --minimized");
    }

    /// Real processes: copy nexterm-node.exe to a folder, `init --lan <port>` and `run` it there,
    /// then `NEXTERM_UPGRADE_DIR=<folder> cargo test --lib node_upgrade::tests::live -- --ignored --nocapture`.
    /// The node is stopped and started again (hidden) with the same arguments.
    #[test]
    #[ignore]
    fn live() {
        let dir = PathBuf::from(std::env::var("NEXTERM_UPGRADE_DIR").expect("set NEXTERM_UPGRADE_DIR"));
        let before = node_processes(&list_processes().unwrap(), &dir);
        println!("running: {before:?}");
        assert!(!before.is_empty(), "start a node program from {} first", dir.display());
        stop_in(&dir);
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(node_processes(&list_processes().unwrap(), &dir).is_empty(), "stopped");
        println!("record: {}", std::fs::read_to_string(record_path()).unwrap());
        relaunch_after_update();
        assert!(!record_path().exists(), "record is used once");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let after = node_processes(&list_processes().unwrap(), &dir);
        println!("relaunched: {after:?}");
        assert_eq!(after.len(), before.iter().filter(|p| p.session_id != 0).count());
        for (a, b) in after.iter().zip(&before) {
            assert_eq!(args_after_exe(a.command_line.as_deref().unwrap_or("")).replace(" --minimized", ""),
                       args_after_exe(b.command_line.as_deref().unwrap_or("")).replace(" --minimized", ""));
        }
    }

    #[test]
    fn parses_cim_json() {
        let one = r#"{"ProcessId":7,"Name":"nexterm-node-gui.exe","ExecutablePath":"C:\\N\\nexterm-node-gui.exe","CommandLine":null,"SessionId":1}"#;
        let v: serde_json::Value = serde_json::from_str(one).unwrap();
        let list: Vec<ProcInfo> = serde_json::from_value(serde_json::Value::Array(vec![v])).unwrap();
        assert_eq!(list[0].process_id, 7);
        assert_eq!(list[0].command_line, None);
    }
}
