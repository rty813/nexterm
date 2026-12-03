//! Windows toasts ("a device connected", "confirm a connection"). The exe is not packaged, so it
//! registers its own AppUserModelID under HKCU, like the main app's `notify.rs`.

pub const AUMID: &str = "Nexterm.Node";

fn xml_escape(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            '\'' => "&apos;".to_string(),
            c if (c as u32) < 0x20 => " ".to_string(),
            c => c.to_string(),
        })
        .collect()
}

pub fn toast_xml(title: &str, body: &str) -> String {
    format!(
        r#"<toast activationType="foreground"><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual></toast>"#,
        xml_escape(title),
        xml_escape(body)
    )
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::core::HSTRING;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn register(icon: Option<&std::path::Path>) {
        use windows_sys::Win32::System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
        };
        let set = |key: HKEY, name: &str, value: &str| {
            let v = wide(value);
            // SAFETY: the key is open and the buffer is NUL-terminated UTF-16 of the given size.
            unsafe { RegSetValueExW(key, wide(name).as_ptr(), 0, REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32) };
        };
        let path = wide(&format!("Software\\Classes\\AppUserModelId\\{AUMID}"));
        let mut key: HKEY = 0;
        // SAFETY: valid strings and out pointer; the key is closed below.
        unsafe {
            if RegCreateKeyExW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                std::ptr::null(),
                &mut key,
                std::ptr::null_mut(),
            ) == 0
            {
                set(key, "DisplayName", "Nexterm Node");
                if let Some(icon) = icon {
                    set(key, "IconUri", &icon.to_string_lossy());
                }
                RegCloseKey(key);
            }
            windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(wide(AUMID).as_ptr());
        }
    }

    pub fn show(title: &str, body: &str) -> windows::core::Result<()> {
        let xml = XmlDocument::new()?;
        xml.LoadXml(&HSTRING::from(toast_xml(title, body)))?;
        let toast = ToastNotification::CreateToastNotification(&xml)?;
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?.Show(&toast)
    }
}

/// Registers the AppUserModelID (once at start-up; the icon is written next to the data).
pub fn init(icon_dir: &std::path::Path) {
    #[cfg(windows)]
    {
        let icon = icon_dir.join("nexterm-node-icon.png");
        let ok = std::fs::write(&icon, include_bytes!("../icons/128x128.png")).is_ok();
        imp::register(ok.then_some(icon.as_path()));
    }
    #[cfg(not(windows))]
    let _ = icon_dir;
}

/// Shows a toast; call on the main thread (COM).
pub fn show(title: &str, body: &str) {
    #[cfg(windows)]
    if let Err(e) = imp::show(title, body) {
        eprintln!("toast failed: {e}");
    }
    #[cfg(not(windows))]
    let _ = (title, body);
}

#[cfg(test)]
mod tests {
    #[test]
    fn xml_is_escaped() {
        let x = super::toast_xml("a<b", "c&\"d\"\n");
        assert!(x.contains("<text>a&lt;b</text><text>c&amp;&quot;d&quot; </text>"), "{x}");
    }
}
