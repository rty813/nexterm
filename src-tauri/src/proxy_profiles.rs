//! Named SOCKS / HTTP proxies. Only the reference is stored in a session.
//! Passwords stay in the protected file and are resolved just before dialing.
use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter, State};
use uuid::Uuid;

use crate::local_secrets::{self, Kind};
use crate::models::{ProxyConfig, SessionConfig};
use crate::storage::Storage;

#[derive(Serialize, Deserialize)]
struct Profile {
    id: String,
    name: String,
    proxy: ProxyConfig,
}

#[derive(Deserialize)]
pub struct ProfileInput {
    id: Option<String>,
    name: String,
    /// An omitted password keeps the current one. An empty string clears it.
    proxy: ProxyConfig,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSummary {
    id: String,
    name: String,
    kind: String,
    host: String,
    port: u16,
    username: Option<String>,
    has_password: bool,
    used_by: usize,
}

fn valid_proxy(p: &ProxyConfig) -> bool {
    matches!(p.kind.as_str(), "socks4" | "socks5" | "http") && crate::net::is_enabled(p)
}

pub(crate) fn validate(value: &Value) -> Result<(), String> {
    let list: Vec<Profile> = serde_json::from_value(value.clone()).map_err(|_| "invalidProxy")?;
    let mut ids = HashSet::new();
    for p in list {
        if p.id.trim().is_empty()
            || !ids.insert(p.id)
            || p.name.trim().is_empty()
            || !valid_proxy(&p.proxy)
        {
            return Err("invalidProxy".into());
        }
    }
    Ok(())
}

fn load(storage: &Storage) -> Result<Vec<Profile>, String> {
    let path = storage.base_dir().join("proxy_profiles.json");
    let value = Kind::ProxyProfiles
        .read(&path, true)
        .map_err(|e| e.to_string())?;
    value
        .map(serde_json::from_value)
        .transpose()
        .map(Option::unwrap_or_default)
        .map_err(|_| "invalidProxy".into())
}

fn write(storage: &Storage, list: &[Profile]) -> Result<(), String> {
    let path = storage.base_dir().join("proxy_profiles.json");
    let data = serde_json::to_value(list).map_err(|e| e.to_string())?;
    let sealed = Kind::ProxyProfiles
        .protect(data)
        .map_err(|e| e.to_string())?;
    local_secrets::write_atomic(&path, &sealed).map_err(|e| e.to_string())
}

/// Resolve before the TCP layer, which treats an empty host or port as no proxy.
pub fn resolve(storage: &Storage, session: &mut SessionConfig) -> Result<(), String> {
    if let Some(id) = &session.proxy_profile_id {
        let list = load(storage).map_err(|_| "无法读取代理配置，请检查代理管理器。连接已取消。")?;
        let saved = list
            .into_iter()
            .find(|p| p.id == *id)
            .ok_or("会话引用的代理配置不存在或已删除，请在会话设置中重新选择。连接已取消。")?;
        session.proxy = Some(saved.proxy);
    } else if session.protocol.is_desktop() {
        if let Some(p) = &mut session.proxy {
            p.kind.make_ascii_lowercase();
            if p.kind != "none" && !valid_proxy(p) {
                return Err(
                    "远程桌面的代理类型、地址或端口无效，请检查会话设置。连接已取消。".into(),
                );
            }
        }
    }
    Ok(())
}

fn upsert(list: &mut Vec<Profile>, input: ProfileInput) -> Result<String, String> {
    let ProfileInput {
        id,
        name,
        mut proxy,
    } = input;
    let name = name.trim().to_owned();
    proxy.host = proxy.host.trim().to_owned();
    proxy.command = None;
    if name.is_empty() || !valid_proxy(&proxy) {
        return Err("invalidProxy".into());
    }
    if list
        .iter()
        .any(|p| Some(&p.id) != id.as_ref() && p.name.to_lowercase() == name.to_lowercase())
    {
        return Err("duplicateProxy".into());
    }
    let existing = id
        .map(|id| list.iter().position(|p| p.id == id).ok_or("missingProxy"))
        .transpose()?;
    if proxy.kind == "socks4" {
        proxy.password = None;
    } else if proxy.password.is_none() {
        proxy.password = existing.and_then(|i| list[i].proxy.password.clone());
    } else if proxy.password.as_deref() == Some("") {
        proxy.password = None;
    }
    let id = existing
        .map(|i| list[i].id.clone())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let p = Profile {
        id: id.clone(),
        name,
        proxy,
    };
    match existing {
        Some(i) => list[i] = p,
        None => list.push(p),
    }
    Ok(id)
}

fn usage(sessions: &[SessionConfig], id: &str) -> usize {
    sessions
        .iter()
        .filter(|s| s.proxy_profile_id.as_deref() == Some(id))
        .count()
}

fn summaries(storage: &Storage) -> Result<Vec<ProfileSummary>, String> {
    let list = load(storage)?;
    if list.is_empty() {
        return Ok(Vec::new());
    }
    let sessions = storage.load_sessions().map_err(|e| e.to_string())?;
    Ok(list
        .into_iter()
        .map(|p| ProfileSummary {
            used_by: usage(&sessions, &p.id),
            id: p.id,
            name: p.name,
            kind: p.proxy.kind,
            host: p.proxy.host,
            port: p.proxy.port,
            username: p.proxy.username,
            has_password: p.proxy.password.is_some_and(|v| !v.is_empty()),
        })
        .collect())
}

fn remove(storage: &Storage, id: &str) -> Result<(), String> {
    let mut list = load(storage)?;
    let i = list.iter().position(|p| p.id == id).ok_or("missingProxy")?;
    let sessions = storage.load_sessions().map_err(|e| e.to_string())?;
    if usage(&sessions, id) > 0 {
        return Err("proxyInUse".into());
    }
    list.remove(i);
    write(storage, &list)
}

#[tauri::command]
pub fn list_proxy_profiles(
    ctx: State<'_, crate::AppContext>,
) -> Result<Vec<ProfileSummary>, String> {
    let storage = ctx.storage.lock().map_err(|e| e.to_string())?;
    summaries(&storage)
}

#[tauri::command]
pub fn save_proxy_profile(
    app: AppHandle,
    ctx: State<'_, crate::AppContext>,
    profile: ProfileInput,
) -> Result<String, String> {
    let id = {
        let storage = ctx.storage.lock().map_err(|e| e.to_string())?;
        let mut list = load(&storage)?;
        let id = upsert(&mut list, profile)?;
        write(&storage, &list)?;
        id
    };
    let _ = app.emit("proxy-profiles-changed", ());
    Ok(id)
}

#[tauri::command]
pub fn delete_proxy_profile(
    app: AppHandle,
    ctx: State<'_, crate::AppContext>,
    id: String,
) -> Result<(), String> {
    {
        let storage = ctx.storage.lock().map_err(|e| e.to_string())?;
        remove(&storage, &id)?;
    }
    let _ = app.emit("proxy-profiles-changed", ());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ProtocolType;
    use serde_json::json;

    fn input(id: Option<&str>, port: u16, password: Option<&str>) -> ProfileInput {
        ProfileInput {
            id: id.map(str::to_owned),
            name: " Office ".into(),
            proxy: ProxyConfig {
                kind: "socks5".into(),
                host: "127.0.0.1".into(),
                port,
                username: Some("user".into()),
                password: password.map(str::to_owned),
                ..Default::default()
            },
        }
    }

    #[test]
    fn only_named_tcp_proxies_with_valid_endpoints_and_unique_ids() {
        let mut list = vec![];
        assert!(upsert(&mut list, input(None, 0, None)).is_err());
        let id = upsert(&mut list, input(None, 1080, Some("old"))).unwrap();
        assert!(upsert(&mut list, input(None, 8080, None)).is_err());
        assert!(upsert(&mut list, input(Some("deleted"), 8080, None)).is_err());
        let mut edit = input(Some(&id), 8080, Some(""));
        edit.proxy.kind = "http".into();
        upsert(&mut list, edit).unwrap();
        assert!(list[0].proxy.password.is_none());
        let mut edit = input(Some(&id), 1080, Some("unused"));
        edit.proxy.kind = "socks4".into();
        upsert(&mut list, edit).unwrap();
        assert!(list[0].proxy.password.is_none());
        let p = json!(list[0]);
        assert!(validate(&json!([p, p])).is_err());
        for kind in ["command", "none", "unknown"] {
            let mut bad = input(Some(&id), 1080, None);
            bad.proxy.kind = kind.into();
            assert!(upsert(&mut list, bad).is_err());
        }
    }

    #[test]
    fn shared_proxy_is_resolved_again_and_never_falls_back_to_inline_or_direct() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path().to_owned()).unwrap();
        let mut list = vec![];
        let id = upsert(&mut list, input(None, 1080, Some("private-proxy-password"))).unwrap();
        write(&storage, &list).unwrap();
        let sessions: Vec<_> = [ProtocolType::Rdp, ProtocolType::Vnc]
            .into_iter()
            .enumerate()
            .map(|(i, protocol)| SessionConfig {
                protocol,
                id: i.to_string(),
                proxy_profile_id: Some(id.clone()),
                ..Default::default()
            })
            .collect();
        storage.save_sessions(&sessions).unwrap();
        let saved = storage.load_sessions().unwrap();
        let summary = json!(summaries(&storage).unwrap());
        assert_eq!(summary[0]["usedBy"], 2);
        assert_eq!(summary[0]["hasPassword"], true);
        assert!(!summary.to_string().contains("private-proxy-password"));
        assert!(
            !std::fs::read_to_string(dir.path().join("proxy_profiles.json"))
                .unwrap()
                .contains("private-proxy-password")
        );
        assert_eq!(remove(&storage, &id).unwrap_err(), "proxyInUse");
        for port in [1080, 2080] {
            upsert(&mut list, input(Some(&id), port, None)).unwrap();
            write(&storage, &list).unwrap();
            for mut session in saved.clone() {
                assert!(session.proxy.is_none());
                storage.resolve_session(&mut session).unwrap();
                let proxy = session.proxy.unwrap();
                assert_eq!(proxy.port, port);
                assert_eq!(proxy.password.as_deref(), Some("private-proxy-password"));
            }
        }
        storage.save_sessions(&[]).unwrap();
        remove(&storage, &id).unwrap();
        for mut session in saved {
            session.proxy = Some(input(None, 9000, None).proxy);
            assert!(storage
                .resolve_session(&mut session)
                .unwrap_err()
                .contains("已删除"));
            session.proxy_profile_id = None;
            session.proxy = Some(input(None, 0, None).proxy);
            assert!(storage.resolve_session(&mut session).is_err());
        }
    }

    #[test]
    fn profiles_sync_with_sessions_and_require_an_encrypted_bundle() {
        use crate::sync::{self, ImportMode};
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path().to_owned()).unwrap();
        let mut list = vec![];
        let id = upsert(&mut list, input(None, 1080, Some("test-secret"))).unwrap();
        write(&storage, &list).unwrap();
        let categories = vec!["sessions".into()];
        let data = sync::collect(dir.path(), &categories).unwrap();
        assert_eq!(sync::seal(&data, "").unwrap_err(), "exportPasswordRequired");
        let bundle: Value = serde_json::from_slice(&sync::seal(&data, "test").unwrap()).unwrap();
        assert_eq!(bundle["version"], 3);
        let other = tempfile::tempdir().unwrap();
        sync::apply(other.path(), &data, &categories, ImportMode::Replace).unwrap();
        assert_eq!(
            load(&Storage::new(other.path().to_owned()).unwrap()).unwrap()[0].id,
            id
        );
        assert!(
            !std::fs::read_to_string(other.path().join("proxy_profiles.json"))
                .unwrap()
                .contains("test-secret")
        );
    }
}
