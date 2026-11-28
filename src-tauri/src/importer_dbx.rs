//! dbx connections (https://github.com/t8y2/dbx): the `connections` table of its `dbx.db`
//! (`%APPDATA%\com.dbx.app`, or `data\` next to a portable dbx), one JSON config per row.
//!
//! Secrets live in `connection_secrets` as `dbxenc1.<nonce>.<ciphertext>` (AES-256-GCM,
//! AAD `dbx-secret-v1\0<connection id>\0<key>`). The key is the one dbx keeps for the
//! current Windows user: the Credential Manager entry
//! `local-data-encryption-key.com.dbx.app.secret-store.v1`, its DPAPI copy
//! `%APPDATA%\dbx\secret-store.key.dpapi`, or a key file (`%APPDATA%\dbx\secret.key`,
//! `<data>\.dbx\secret.key`). Without it the passwords are left out.
//!
//! The database is copied before reading: dbx may be running (WAL) and must not be touched.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use base64::Engine as _;
use serde_json::Value;

use crate::importer_dbcommon::{engine_of, session, split_mongo_uri, DbClientImport, DbTarget};
use crate::models::{AuthType, JumpHostConfig, ProxyConfig};

pub const DBX_GROUP: &str = "dbx";
const DB_FILE: &str = "dbx.db";
const KEYRING_SERVICE: &str = "com.dbx.app.secret-store.v1";
const KEYRING_USER: &str = "local-data-encryption-key";
const MIRROR_MAGIC: &[u8] = b"DBXDPAPI1";

/// `dbx.db` of an installed dbx.
pub fn db_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(d) = dirs::config_dir() {
        out.push(d.join("com.dbx.app").join(DB_FILE));
    }
    out.retain(|p| p.is_file());
    out
}

fn db_path(path: &Path) -> PathBuf {
    if path.is_dir() {
        let direct = path.join(DB_FILE);
        if direct.is_file() {
            return direct;
        }
        // A portable dbx folder: data\dbx.db.
        return path.join("data").join(DB_FILE);
    }
    path.to_path_buf()
}

/// Rows of the `connections` table (id, config) and the secrets (id, key) → stored value,
/// read from a copy of the database.
#[allow(clippy::type_complexity)]
fn read_db(file: &Path) -> Result<(Vec<(String, Value)>, HashMap<(String, String), (String, String)>)> {
    anyhow::ensure!(file.is_file(), "找不到 dbx 的数据库 {}", file.display());
    let dir = tempfile::tempdir()?;
    let copy = dir.path().join(DB_FILE);
    std::fs::copy(file, &copy).with_context(|| format!("无法读取 {}", file.display()))?;
    for ext in ["-wal", "-shm"] {
        let side = PathBuf::from(format!("{}{ext}", file.display()));
        if side.is_file() {
            let _ = std::fs::copy(&side, PathBuf::from(format!("{}{ext}", copy.display())));
        }
    }
    let conn = rusqlite::Connection::open(&copy).context("不是有效的 dbx 数据库")?;
    let mut rows = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT id, config_json FROM connections").context("这个数据库里没有 dbx 的连接表")?;
        let mut q = stmt.query([])?;
        while let Some(r) = q.next()? {
            let id: String = r.get(0)?;
            let json: String = r.get(1)?;
            if let Ok(v) = serde_json::from_str::<Value>(&json) {
                rows.push((id, v));
            }
        }
    }
    let mut secrets = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT connection_id, key, secret, COALESCE(secret_enc, '') FROM connection_secrets") {
        let mut q = stmt.query([])?;
        while let Some(r) = q.next()? {
            secrets.insert((r.get::<_, String>(0)?, r.get::<_, String>(1)?), (r.get::<_, String>(2)?, r.get::<_, String>(3)?));
        }
    }
    Ok((rows, secrets))
}

pub fn count(path: &Path) -> usize {
    read_db(&db_path(path)).map(|(rows, _)| rows.len()).unwrap_or(0)
}

// ---- the key ----

fn key_from_material(s: &str) -> Option<[u8; 32]> {
    let s = s.trim();
    if let Ok(b) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s) {
        if let Ok(k) = <[u8; 32]>::try_from(b.as_slice()) {
            return Some(k);
        }
    }
    if s.len() == 64 && s.is_ascii() {
        let mut k = [0u8; 32];
        for (i, slot) in k.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
        }
        return Some(k);
    }
    None
}

#[cfg(windows)]
fn credential_manager() -> Option<String> {
    use windows_sys::Win32::Security::Credentials::{CredFree, CredReadW, CRED_TYPE_GENERIC};
    let target: Vec<u16> = format!("{KEYRING_USER}.{KEYRING_SERVICE}").encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut cred = std::ptr::null_mut();
        if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) == 0 {
            return None;
        }
        let c = &*cred;
        let bytes = if c.CredentialBlob.is_null() { Vec::new() } else { std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec() };
        CredFree(cred.cast());
        // The keyring crate stores the password as UTF-16; older writers as UTF-8.
        let utf16 = (bytes.len() % 2 == 0).then(|| {
            let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16(&units).ok()
        });
        utf16.flatten().filter(|s| key_from_material(s).is_some()).or_else(|| String::from_utf8(bytes).ok())
    }
}

#[cfg(not(windows))]
fn credential_manager() -> Option<String> {
    None
}

fn dpapi_mirror(path: &Path) -> Option<String> {
    let raw = std::fs::read(path).ok()?;
    let blob = raw.strip_prefix(MIRROR_MAGIC)?;
    let entropy: Vec<u8> = KEYRING_SERVICE.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let plain = crate::local_secrets::dpapi(blob, &entropy, false).ok()?;
    String::from_utf8(plain.to_vec()).ok()
}

/// dbx's key for this user (and this data folder), if one can be found.
fn find_key(data_dir: &Path) -> Option<[u8; 32]> {
    let user_dir = dirs::config_dir().map(|d| d.join("dbx"));
    let mut candidates: Vec<Option<String>> = vec![credential_manager()];
    if let Some(d) = &user_dir {
        candidates.push(dpapi_mirror(&d.join("secret-store.key.dpapi")));
        candidates.push(std::fs::read_to_string(d.join("secret.key")).ok());
    }
    candidates.push(std::fs::read_to_string(data_dir.join(".dbx").join("secret.key")).ok());
    candidates.into_iter().flatten().find_map(|m| key_from_material(&m))
}

fn open_envelope(key: &[u8; 32], connection_id: &str, name: &str, envelope: &str) -> Option<String> {
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
    let mut parts = envelope.split('.');
    if parts.next()? != "dbxenc1" {
        return None;
    }
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let nonce = b64.decode(parts.next()?).ok()?;
    let mut data = b64.decode(parts.next()?).ok()?;
    if parts.next().is_some() {
        return None;
    }
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
    let aad = format!("dbx-secret-v1\0{connection_id}\0{name}");
    let plain = key.open_in_place(Nonce::try_assume_unique_for_key(&nonce).ok()?, Aad::from(aad.as_bytes()), &mut data).ok()?;
    String::from_utf8(plain.to_vec()).ok()
}

// ---- connections ----

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).map(str::trim).unwrap_or("")
}

struct Secrets<'a> {
    id: &'a str,
    stored: &'a HashMap<(String, String), (String, String)>,
    key: Option<[u8; 32]>,
    /// A secret existed but could not be read.
    missed: bool,
}

impl Secrets<'_> {
    /// The secret `name`, else the value inline in the config (older dbx).
    fn get(&mut self, name: &str, inline: &str) -> Option<String> {
        if let Some((plain, enc)) = self.stored.get(&(self.id.to_string(), name.to_string())) {
            if !plain.is_empty() {
                return Some(plain.clone());
            }
            if !enc.is_empty() {
                let opened = self.key.as_ref().and_then(|k| open_envelope(k, self.id, name, enc));
                if opened.is_none() {
                    self.missed = true;
                }
                return opened;
            }
        }
        (!inline.is_empty()).then(|| inline.to_string())
    }
}

/// The SSH and proxy hops of a config (`transport_layers`, or the fields of older dbx).
fn layers(c: &Value) -> Vec<Value> {
    if let Some(l) = c.get("transport_layers").and_then(Value::as_array).filter(|l| !l.is_empty()) {
        return l.iter().filter(|l| l.get("enabled").and_then(Value::as_bool) != Some(false)).cloned().collect();
    }
    let mut out = Vec::new();
    if c.get("ssh_enabled").and_then(Value::as_bool) == Some(true) && !s(c, "ssh_host").is_empty() {
        out.push(serde_json::json!({
            "type": "ssh", "host": s(c, "ssh_host"), "port": c.get("ssh_port").cloned().unwrap_or(Value::from(22)),
            "user": s(c, "ssh_user"), "password": s(c, "ssh_password"), "key_path": s(c, "ssh_key_path"),
            "key_passphrase": s(c, "ssh_key_passphrase"),
        }));
    }
    if c.get("proxy_enabled").and_then(Value::as_bool) == Some(true) && !s(c, "proxy_host").is_empty() {
        out.push(serde_json::json!({
            "type": "proxy", "proxy_type": s(c, "proxy_type"), "host": s(c, "proxy_host"),
            "port": c.get("proxy_port").cloned().unwrap_or(Value::from(1080)), "username": s(c, "proxy_username"),
            "password": s(c, "proxy_password"),
        }));
    }
    out
}

fn to_target(c: &Value, secrets: &mut Secrets) -> Option<DbTarget> {
    let kind = s(c, "db_type");
    let profile = s(c, "driver_profile");
    // A MySQL / PostgreSQL profile names the server (mariadb, tidb, greenplum, ...).
    let (engine, mut variant) = engine_of(kind)?;
    if variant.is_empty() && !profile.is_empty() {
        if let Some((e, v)) = engine_of(profile) {
            if e == engine {
                variant = v;
            }
        }
    }
    let port = c.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
    let mut t = DbTarget {
        label: s(c, "name").to_string(),
        group: DBX_GROUP.into(),
        engine,
        variant: variant.into(),
        host: s(c, "host").to_string(),
        port,
        username: s(c, "username").to_string(),
        database: s(c, "database").to_string(),
        read_only: c.get("read_only").and_then(Value::as_bool).unwrap_or(false),
        ..Default::default()
    };
    t.password = secrets.get("password", s(c, "password"));
    if engine == "sqlite" {
        t.file = if t.host.is_empty() { t.database.clone() } else { t.host.clone() };
    }
    if engine == "redis" {
        if let Ok(n) = t.database.parse::<u64>() {
            t.options.insert("db".into(), Value::from(n));
        }
        t.database.clear();
    }
    if engine == "mongodb" {
        if let Some(uri) = secrets.get("connection_string", s(c, "connection_string")).filter(|u| u.contains("://")) {
            let (clean, user, pass) = split_mongo_uri(&uri);
            t.options.insert("uri".into(), Value::from(clean));
            if t.username.is_empty() {
                t.username = user.unwrap_or_default();
            }
            if t.password.is_none() {
                t.password = pass;
            }
        }
    }
    if c.get("ssl").and_then(Value::as_bool) == Some(true) {
        t.ca_file = s(c, "ca_cert_path").into();
        t.client_cert = s(c, "client_cert_path").into();
        t.client_key = s(c, "client_key_path").into();
        t.tls_mode = if t.ca_file.is_empty() { "require".into() } else { "verify-ca".into() };
    }
    for layer in layers(c) {
        match s(&layer, "type") {
            "ssh" if t.jump.is_none() && !s(&layer, "host").is_empty() => {
                let key_path = s(&layer, "key_path");
                let key = s(&layer, "auth_method") == "key" || (!key_path.is_empty() && s(&layer, "auth_method") != "password");
                t.jump = Some(JumpHostConfig {
                    enabled: true,
                    host: s(&layer, "host").into(),
                    port: layer.get("port").and_then(Value::as_u64).unwrap_or(22) as u16,
                    username: s(&layer, "user").into(),
                    auth_type: if key { AuthType::PrivateKey } else { AuthType::Password },
                    password: if key { None } else { secrets.get("ssh_password", s(&layer, "password")) },
                    private_key_path: key.then(|| key_path.to_string()).filter(|p| !p.is_empty()),
                    passphrase: if key { secrets.get("ssh_key_passphrase", s(&layer, "key_passphrase")) } else { None },
                    credential_id: None,
                });
            }
            "proxy" if t.proxy.is_none() && !s(&layer, "host").is_empty() => {
                let kind = match s(&layer, "proxy_type").to_ascii_lowercase().as_str() {
                    "http" | "https" => "http",
                    "socks4" => "socks4",
                    _ => "socks5",
                };
                t.proxy = Some(ProxyConfig {
                    kind: kind.into(),
                    host: s(&layer, "host").into(),
                    port: layer.get("port").and_then(Value::as_u64).unwrap_or(1080) as u16,
                    username: Some(s(&layer, "username").to_string()).filter(|u| !u.is_empty()),
                    password: secrets.get("proxy_password", s(&layer, "password")),
                    command: None,
                });
            }
            _ => {}
        }
    }
    Some(t)
}

pub fn import_path(path: &Path) -> Result<DbClientImport> {
    let file = db_path(path);
    let (rows, stored) = read_db(&file)?;
    if rows.is_empty() {
        bail!("dbx 里没有保存的连接");
    }
    let key = find_key(file.parent().unwrap_or(Path::new(".")));
    let mut out = DbClientImport::default();
    for (id, c) in &rows {
        let mut secrets = Secrets { id, stored: &stored, key, missed: false };
        match to_target(c, &mut secrets) {
            Some(t) => {
                if secrets.missed {
                    out.passwords_skipped += 1;
                }
                out.sessions.push(session(t));
            }
            None => out.skipped += 1,
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn seal(key: &[u8; 32], id: &str, name: &str, plain: &str) -> String {
        use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
        let k = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).unwrap());
        let nonce = [7u8; 12];
        let mut data = plain.as_bytes().to_vec();
        let aad = format!("dbx-secret-v1\0{id}\0{name}");
        k.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(aad.as_bytes()), &mut data).unwrap();
        let b = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        format!("dbxenc1.{}.{}", b.encode(nonce), b.encode(data))
    }

    #[test]
    fn reads_connections_and_secrets() {
        let key = [3u8; 32];
        assert_eq!(key_from_material(&base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key)), Some(key));
        assert_eq!(key_from_material(&"03".repeat(32)), Some(key));
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(DB_FILE);
        let conn = rusqlite::Connection::open(&file).unwrap();
        conn.execute_batch(
            "CREATE TABLE connections (id TEXT PRIMARY KEY, config_json TEXT NOT NULL);
             CREATE TABLE connection_secrets (connection_id TEXT NOT NULL, key TEXT NOT NULL, secret TEXT NOT NULL, secret_enc TEXT, PRIMARY KEY (connection_id, key));",
        )
        .unwrap();
        let configs = [
            ("a", json!({"name": "maria", "db_type": "mysql", "driver_profile": "mariadb", "host": "h", "port": 13306, "username": "root", "password": "",
                "transport_layers": [{"type": "ssh", "host": "jump", "port": 2222, "user": "ops", "auth_method": "password"},
                                     {"type": "proxy", "proxy_type": "http", "host": "px", "port": 8080}]})),
            ("b", json!({"name": "mongo", "db_type": "mongodb", "host": "m", "port": 27017, "username": "", "password": ""})),
            ("c", json!({"name": "ora", "db_type": "oracle", "host": "o"})),
            ("d", json!({"name": "cache", "db_type": "redis", "host": "r", "port": 6379, "database": "4", "ssl": true})),
        ];
        for (id, c) in &configs {
            conn.execute("INSERT INTO connections VALUES (?1, ?2)", (id, c.to_string())).unwrap();
        }
        let enc = |id: &str, name: &str, v: &str| seal(&key, id, name, v);
        for (id, name, plain, sealed) in [
            ("a", "password", "", enc("a", "password", "maria-pw")),
            ("a", "ssh_password", "", enc("a", "ssh_password", "jump-pw")),
            ("b", "connection_string", "", enc("b", "connection_string", "mongodb://bob:s3cr%40t@m1,m2/app?replicaSet=rs0")),
            ("d", "password", "plain-old", String::new()),
        ] {
            conn.execute("INSERT INTO connection_secrets VALUES (?1, ?2, ?3, ?4)", (id, name, plain, sealed)).unwrap();
        }
        drop(conn);
        std::fs::create_dir_all(dir.path().join(".dbx")).unwrap();
        std::fs::write(dir.path().join(".dbx").join("secret.key"), base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key)).unwrap();
        assert_eq!(count(dir.path()), 4);

        let (rows, stored) = read_db(&file).unwrap();
        let mut out = DbClientImport::default();
        for (id, c) in &rows {
            let mut sec = Secrets { id, stored: &stored, key: Some(key), missed: false };
            match to_target(c, &mut sec) {
                Some(t) => out.sessions.push(session(t)),
                None => out.skipped += 1,
            }
        }
        assert_eq!((out.sessions.len(), out.skipped), (3, 1));
        let m = &out.sessions[0];
        assert_eq!((m.password.as_deref(), m.db.as_ref().unwrap().variant.as_str()), (Some("maria-pw"), "mariadb"));
        assert_eq!(m.jump_host.as_ref().unwrap().password.as_deref(), Some("jump-pw"));
        assert_eq!(m.proxy.as_ref().unwrap().kind, "http");
        let mongo = &out.sessions[1];
        assert_eq!(mongo.db.as_ref().unwrap().options.as_ref().unwrap()["uri"], "mongodb://bob@m1,m2/app?replicaSet=rs0");
        assert_eq!((mongo.username.as_str(), mongo.password.as_deref()), ("bob", Some("s3cr@t")));
        let redis = &out.sessions[2];
        assert_eq!(redis.password.as_deref(), Some("plain-old"));
        assert_eq!(redis.db.as_ref().unwrap().options.as_ref().unwrap()["db"], 4);
        assert_eq!(redis.db.as_ref().unwrap().tls.as_ref().unwrap().mode, "require");

        // Without the key the passwords are left out (and counted).
        let mut sec = Secrets { id: "a", stored: &stored, key: Some([9u8; 32]), missed: false };
        let t = to_target(&configs[0].1, &mut sec).unwrap();
        assert!(t.password.is_none() && sec.missed);
    }
}

/// Reads this computer's own dbx data (prints counts only, never secrets):
/// `cargo test --lib importer_dbx::local -- --ignored --nocapture`
#[cfg(test)]
mod local {
    #[test]
    #[ignore]
    fn this_computers_dbx() {
        for file in super::db_files() {
            let r = super::import_path(&file).unwrap();
            let with_pw = r.sessions.iter().filter(|s| s.password.is_some()).count();
            let mongo_uri = r.sessions.iter().filter(|s| s.db.as_ref().and_then(|d| d.options.as_ref()).is_some_and(|o| o.get("uri").is_some())).count();
            eprintln!("{}: {} sessions, {} skipped, {} with password, {} passwords not read, {} mongo uri", file.display(), r.sessions.len(), r.skipped, with_pw, r.passwords_skipped, mongo_uri);
            for s in &r.sessions {
                let d = s.db.as_ref().unwrap();
                eprintln!("  {} {} port={} db={:?}", d.engine, d.variant, s.port, !d.database.is_empty());
            }
        }
        eprintln!("navicat registry: {}", super::super::importer_navicat::registry_count());
    }
}
