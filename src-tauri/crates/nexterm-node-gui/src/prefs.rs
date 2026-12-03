//! Settings of the window itself (`<data>/node-gui.json`, never read by `nexterm-node`) and
//! start with the system login (Windows: the HKCU Run key; Linux: an XDG autostart entry).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const PREFS_FILE: &str = "node-gui.json";
/// Passed by the autostart entry: start in the tray.
pub const MINIMIZED_ARG: &str = "--minimized";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Prefs {
    /// Closing the window hides it to the tray (else it quits and stops the node).
    pub close_to_tray: bool,
    /// `zh-CN` | `en`: the tray menu and toasts follow the window's language.
    pub language: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { close_to_tray: true, language: String::new() }
    }
}

impl Prefs {
    pub fn english(&self) -> bool {
        self.language.starts_with("en")
    }
}

pub fn load(dir: &Path) -> Prefs {
    std::fs::read(dir.join(PREFS_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save(dir: &Path, prefs: &Prefs) -> Result<(), String> {
    let text = serde_json::to_vec_pretty(prefs).expect("prefs");
    nexterm_core::node::host_store::write_private(&dir.join(PREFS_FILE), &text).map_err(|e| format!("保存设置失败：{e}"))
}

/// The command line the autostart entry runs.
pub fn autostart_command(exe: &Path) -> String {
    format!("\"{}\" {MINIMIZED_ARG}", exe.display())
}

/// XDG autostart entry (Linux).
pub fn desktop_entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Nexterm Node\nExec={}\nX-GNOME-Autostart-enabled=true\nTerminal=false\n",
        autostart_command(exe)
    )
}

#[cfg(not(windows))]
fn desktop_path() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("autostart").join("nexterm-node-gui.desktop")
}

fn exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("无法获取程序路径：{e}"))
}

#[cfg(windows)]
mod run_key {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        KEY_WRITE, REG_SZ,
    };

    const KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const VALUE: &str = "Nexterm Node";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open(access: u32) -> Option<HKEY> {
        let mut key: HKEY = 0;
        // SAFETY: valid NUL-terminated strings and an out pointer; the key is closed by the caller.
        let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wide(KEY).as_ptr(), 0, access, &mut key) };
        (rc == ERROR_SUCCESS).then_some(key)
    }

    pub fn get() -> Option<String> {
        let key = open(KEY_READ)?;
        let mut buf = vec![0u16; 2048];
        let mut len = (buf.len() * 2) as u32;
        let mut kind = 0u32;
        // SAFETY: the buffer and its byte length match; the key is open.
        let rc = unsafe {
            let rc = RegQueryValueExW(key, wide(VALUE).as_ptr(), std::ptr::null(), &mut kind, buf.as_mut_ptr().cast(), &mut len);
            RegCloseKey(key);
            rc
        };
        if rc != ERROR_SUCCESS || kind != REG_SZ {
            return None;
        }
        buf.truncate(len as usize / 2);
        while buf.last() == Some(&0) {
            buf.pop();
        }
        Some(String::from_utf16_lossy(&buf))
    }

    pub fn set(cmd: Option<&str>) -> Result<(), String> {
        let key = open(KEY_WRITE).ok_or("无法打开注册表启动项")?;
        // SAFETY: the key is open; data points at a NUL-terminated UTF-16 buffer of the given size.
        let rc = unsafe {
            let rc = match cmd {
                Some(cmd) => {
                    let data = wide(cmd);
                    RegSetValueExW(key, wide(VALUE).as_ptr(), 0, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32)
                }
                None => match RegDeleteValueW(key, wide(VALUE).as_ptr()) {
                    2 => ERROR_SUCCESS, // ERROR_FILE_NOT_FOUND: already off
                    rc => rc,
                },
            };
            RegCloseKey(key);
            rc
        };
        if rc == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("写入注册表启动项失败（错误 {rc}）"))
        }
    }
}

/// Whether this program starts with the system login.
pub fn autostart_enabled() -> bool {
    #[cfg(windows)]
    {
        run_key::get().is_some()
    }
    #[cfg(not(windows))]
    {
        desktop_path().exists()
    }
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    let exe = exe()?;
    #[cfg(windows)]
    {
        run_key::set(on.then(|| autostart_command(&exe)).as_deref())
    }
    #[cfg(not(windows))]
    {
        let path = desktop_path();
        if on {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            std::fs::write(&path, desktop_entry(&exe)).map_err(|e| format!("写入 {} 失败：{e}", path.display()))
        } else {
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_defaults_and_round_trip() {
        let p: Prefs = serde_json::from_str("{}").unwrap();
        assert_eq!(p, Prefs::default());
        assert!(p.close_to_tray);
        // Older files still carry `requireConfirm` (now `[auth] require_confirm` in node.toml).
        let old: Prefs = serde_json::from_str(r#"{"requireConfirm":true,"closeToTray":false}"#).unwrap();
        assert!(!old.close_to_tray);
        let dir = std::env::temp_dir().join(format!("nexterm-node-gui-prefs-{}", std::process::id()));
        assert_eq!(load(&dir), Prefs::default());
        let p = Prefs { close_to_tray: false, language: "en".into() };
        save(&dir, &p).unwrap();
        assert_eq!(load(&dir), p);
        assert!(p.english());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn autostart_entries() {
        let exe = Path::new("/opt/nexterm/nexterm-node-gui");
        assert_eq!(autostart_command(exe), "\"/opt/nexterm/nexterm-node-gui\" --minimized");
        let d = desktop_entry(exe);
        assert!(d.starts_with("[Desktop Entry]\n") && d.contains("Exec=\"/opt/nexterm/nexterm-node-gui\" --minimized\n"));
    }
}
