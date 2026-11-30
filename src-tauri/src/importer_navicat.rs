//! Navicat connections: an exported `.ncx` file (File › Export Connections, XML with one
//! `<Connection>` element per connection), or the connections Navicat keeps in the registry
//! (`HKCU\Software\PremiumSoft\<Navicat|NavicatPG|...>\Servers\<name>`).
//!
//! Field names differ a little between versions and the two places, so they are matched
//! loosely (case and punctuation ignored). Saved passwords are hex: AES-128-CBC with
//! Navicat's fixed key since Navicat 12, a Blowfish variant before that.

use std::collections::HashMap;

use anyhow::{Context, Result};
use regex::Regex;
use serde_json::Value;

use crate::importer_dbcommon::{engine_of, session, split_mongo_uri, DbClientImport, DbTarget};
use crate::models::{AuthType, JumpHostConfig};

pub const NAVICAT_GROUP: &str = "Navicat";
const NCX_MAX: u64 = 32 * 1024 * 1024;

/// Fields of one connection, by normalized name (lowercase letters and digits only).
type Fields = HashMap<String, String>;

fn norm(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

fn get<'a>(f: &'a Fields, names: &[&str]) -> &'a str {
    names.iter().find_map(|n| f.get(*n).map(|v| v.trim()).filter(|v| !v.is_empty())).unwrap_or("")
}

fn flag(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "y" | "on")
}

// ---- passwords ----

mod crypto {
    use aes::cipher::{block_padding::Pkcs7, BlockModeDecrypt, KeyIvInit};
    use blowfish::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};

    const AES_KEY: &[u8; 16] = b"libcckeylibcckey";
    const AES_IV: &[u8; 16] = b"libcciv libcciv ";

    fn unhex(s: &str) -> Option<Vec<u8>> {
        let s = s.trim();
        if s.is_empty() || s.len() % 2 != 0 {
            return None;
        }
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
    }

    fn aes(data: &[u8]) -> Option<String> {
        if data.len() % 16 != 0 {
            return None;
        }
        let mut buf = data.to_vec();
        let plain = cbc::Decryptor::<aes::Aes128>::new_from_slices(AES_KEY, AES_IV).ok()?.decrypt_padded::<Pkcs7>(&mut buf).ok()?;
        String::from_utf8(plain.to_vec()).ok()
    }

    fn blowfish_cipher() -> blowfish::Blowfish {
        let key = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, b"3DC5CA39");
        blowfish::Blowfish::new_from_slice(key.as_ref()).expect("blowfish key")
    }

    fn encrypt8(bf: &blowfish::Blowfish, block: [u8; 8]) -> [u8; 8] {
        let mut b = block.into();
        bf.encrypt_block(&mut b);
        b.into()
    }

    fn xor8(a: [u8; 8], b: [u8; 8]) -> [u8; 8] {
        std::array::from_fn(|i| a[i] ^ b[i])
    }

    /// Navicat 11: Blowfish (key SHA1("3DC5CA39")) in its own chaining mode.
    fn blowfish(data: &[u8]) -> Option<String> {
        let bf = blowfish_cipher();
        let mut cv = encrypt8(&bf, [0xff; 8]);
        let mut out = Vec::with_capacity(data.len());
        let mut chunks = data.chunks_exact(8);
        for c in &mut chunks {
            let c: [u8; 8] = c.try_into().ok()?;
            let mut b = c.into();
            bf.decrypt_block(&mut b);
            let p: [u8; 8] = b.into();
            out.extend_from_slice(&xor8(p, cv));
            cv = xor8(cv, c);
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let k = encrypt8(&bf, cv);
            out.extend(rest.iter().zip(k).map(|(a, b)| a ^ b));
        }
        String::from_utf8(out).ok()
    }

    /// A saved password; None when it cannot be decrypted.
    pub fn decrypt(hex: &str) -> Option<String> {
        let data = unhex(hex)?;
        aes(&data).or_else(|| blowfish(&data)).filter(|s| !s.chars().any(|c| c.is_control()))
    }

    #[cfg(test)]
    pub mod encrypt {
        use super::*;
        use aes::cipher::BlockModeEncrypt;

        pub fn aes(password: &str) -> String {
            let mut buf = password.as_bytes().to_vec();
            let n = buf.len();
            buf.resize(n.div_ceil(16) * 16 + if n % 16 == 0 { 16 } else { 0 }, 0);
            let ct = cbc::Encryptor::<aes::Aes128>::new_from_slices(AES_KEY, AES_IV).unwrap().encrypt_padded::<Pkcs7>(&mut buf, n).unwrap();
            ct.iter().map(|b| format!("{b:02X}")).collect()
        }

        pub fn blowfish(password: &str) -> String {
            let bf = blowfish_cipher();
            let mut cv = encrypt8(&bf, [0xff; 8]);
            let data = password.as_bytes();
            let mut out = Vec::new();
            let mut chunks = data.chunks_exact(8);
            for p in &mut chunks {
                let p: [u8; 8] = p.try_into().unwrap();
                let c = encrypt8(&bf, xor8(p, cv));
                out.extend_from_slice(&c);
                cv = xor8(cv, c);
            }
            let k = encrypt8(&bf, cv);
            out.extend(chunks.remainder().iter().zip(k).map(|(a, b)| a ^ b));
            out.iter().map(|b| format!("{b:02X}")).collect()
        }
    }
}

pub use crypto::decrypt as decrypt_password;

// ---- one connection ----

/// The session for a connection's fields; `kind` is the database type when the fields do
/// not say it (registry keys). None (counted in `out`) for a database type Nexterm does not support.
fn to_session(f: &Fields, kind: &str, members: &[(String, u16)], out: &mut DbClientImport) -> Option<crate::models::SessionConfig> {
    let raw_type = get(f, &["conntype", "databasetype", "dbtype", "connectiontype", "type"]);
    let provider = get(f, &["serviceprovider"]).to_ascii_lowercase();
    let mut engine = engine_of(if raw_type.is_empty() { kind } else { raw_type });
    if provider.contains("oceanbase") && engine.is_some_and(|(e, _)| e == "mysql") {
        engine = Some(("mysql", "oceanbase"));
    } else if provider.contains("gauss") && engine.is_some_and(|(e, _)| e == "postgres") {
        engine = Some(("postgres", "opengauss"));
    }
    let Some((engine, variant)) = engine else {
        out.skipped += 1;
        return None;
    };
    let mut t = DbTarget {
        label: get(f, &["connectionname", "name", "connname"]).to_string(),
        group: NAVICAT_GROUP.into(),
        engine,
        variant: variant.into(),
        host: get(f, &["host", "hostname", "server"]).to_string(),
        port: get(f, &["port"]).parse().unwrap_or(0),
        username: get(f, &["username", "user"]).to_string(),
        database: get(f, &["database", "initialdatabase", "defaultdatabase"]).to_string(),
        ..Default::default()
    };
    if engine == "sqlite" {
        t.file = get(f, &["databasefilename", "databasefile", "filename", "path", "database"]).to_string();
        if t.file.is_empty() {
            out.skipped += 1;
            return None;
        }
    }
    let saved = get(f, &["savepassword"]);
    let pw = get(f, &["password", "pwd"]);
    if !pw.is_empty() && (saved.is_empty() || flag(saved)) {
        match crypto::decrypt(pw) {
            Some(p) => t.password = Some(p),
            None => out.passwords_skipped += 1,
        }
    }
    if engine == "redis" {
        if let Ok(n) = t.database.parse::<u64>() {
            t.options.insert("db".into(), Value::from(n));
        }
        t.database.clear();
    }
    if engine == "sqlserver" && get(f, &["mssqlauthenmode"]).to_ascii_lowercase().contains("windows") {
        t.options.insert("auth".into(), Value::from("windows"));
    }
    if engine == "mongodb" {
        let source = get(f, &["authsource", "authenticationdatabase", "authdatabase"]);
        if !source.is_empty() {
            t.options.insert("authSource".into(), Value::from(source));
        }
        let rs = get(f, &["replicasetname", "replicaset"]);
        let srv = flag(get(f, &["usesrvrecord", "srvrecord"]));
        // A standalone connection may keep the members of an earlier replica set setting.
        let method = get(f, &["connmethod"]).to_ascii_lowercase();
        let members = if method.is_empty() || method.contains("replica") || method.contains("shard") { members } else { &[] };
        let read_pref = match get(f, &["readpreference"]).to_ascii_lowercase().trim_start_matches("rp").as_ref() {
            "primary" => "",
            "primarypreferred" => "primaryPreferred",
            "secondary" => "secondary",
            "secondarypreferred" => "secondaryPreferred",
            "nearest" => "nearest",
            _ => "",
        };
        if !members.is_empty() || srv {
            let hosts = if srv {
                members.first().map(|m| m.0.clone()).unwrap_or_else(|| t.host.clone())
            } else {
                members.iter().map(|(h, p)| if h.contains(':') { format!("[{h}]:{p}") } else { format!("{h}:{p}") }).collect::<Vec<_>>().join(",")
            };
            let mut q = Vec::new();
            if !rs.is_empty() {
                q.push(format!("replicaSet={rs}"));
            }
            if !source.is_empty() {
                q.push(format!("authSource={source}"));
            }
            if !read_pref.is_empty() {
                q.push(format!("readPreference={read_pref}"));
            }
            let uri = format!(
                "{}://{}{}{}",
                if srv { "mongodb+srv" } else { "mongodb" },
                hosts,
                if t.database.is_empty() { String::new() } else { format!("/{}", t.database) },
                if q.is_empty() { String::new() } else { format!("{}?{}", if t.database.is_empty() { "/" } else { "" }, q.join("&")) }
            );
            t.options.insert("uri".into(), Value::from(split_mongo_uri(&uri).0));
            if let Some((h, p)) = members.first() {
                t.host = h.clone();
                t.port = *p;
            }
        } else if !rs.is_empty() {
            t.options.insert("replicaSet".into(), Value::from(rs));
        }
    }
    if flag(get(f, &["ssl", "usessl"])) {
        let ca = get(f, &["sslcacert", "sslcafile", "sslca", "cacert", "rootcert"]);
        let pg_mode = get(f, &["pgsslmode"]).to_ascii_lowercase();
        let verify = flag(get(f, &["verifycacert"]));
        t.tls_mode = match pg_mode.as_str() {
            m @ ("disable" | "prefer" | "require" | "verify-ca" | "verify-full") => m.into(),
            _ if verify || !ca.is_empty() => "verify-ca".into(),
            _ => "require".into(),
        };
        t.ca_file = ca.into();
        t.client_cert = get(f, &["sslclientcert", "clientcert"]).into();
        t.client_key = get(f, &["sslclientkey", "clientkey"]).into();
    }
    if flag(get(f, &["ssh", "usessh", "sshenabled", "usesshtunnel"])) {
        let host = get(f, &["sshhost"]);
        let user = get(f, &["sshusername", "sshuser"]);
        if !host.is_empty() && !user.is_empty() {
            let method = get(f, &["sshauthenmethod", "sshauthmethod"]).to_ascii_lowercase();
            let key_path = get(f, &["sshprivatekey", "sshkeyfile"]);
            let key = method.contains("key") || (!method.contains("password") && !key_path.is_empty());
            let secret = |names: &[&str], out: &mut DbClientImport| {
                let v = get(f, names);
                if v.is_empty() {
                    return None;
                }
                let p = crypto::decrypt(v);
                if p.is_none() {
                    out.passwords_skipped += 1;
                }
                p
            };
            t.jump = Some(JumpHostConfig {
                enabled: true,
                host: host.into(),
                port: get(f, &["sshport"]).parse().unwrap_or(22),
                username: user.into(),
                auth_type: if key { AuthType::PrivateKey } else { AuthType::Password },
                password: if key { None } else { secret(&["sshpassword"], out) },
                private_key_path: key.then(|| key_path.to_string()).filter(|p| !p.is_empty()),
                passphrase: if key { secret(&["sshpassphrase"], out) } else { None },
                credential_id: None,
            });
        }
    }
    Some(session(t))
}

// ---- .ncx files ----

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(semi) = rest.find(';').filter(|n| *n <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..semi];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .or_else(|| ent.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Connections of an `.ncx` export.
pub fn parse_ncx(text: &str) -> Result<DbClientImport> {
    let tag = Regex::new(r#"<(/?)([A-Za-z_][\w.\-]*)((?:\s+[^\s=/>]+\s*=\s*(?:"[^"]*"|'[^']*'))*)\s*(/?)>"#).unwrap();
    let attr = Regex::new(r#"([^\s=/>]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap();
    let attrs = |s: &str| -> Fields {
        attr.captures_iter(s)
            .map(|c| (norm(&c[1]), unescape(c.get(2).or(c.get(3)).map(|m| m.as_str()).unwrap_or(""))))
            .collect()
    };
    anyhow::ensure!(text.contains("<Connection"), "不是 Navicat 的连接导出文件（.ncx）");
    let mut out = DbClientImport::default();
    // The open <Connection>: its fields and the replica set members inside it.
    let mut open: Option<(Fields, Vec<(String, u16)>)> = None;
    let finish = |c: (Fields, Vec<(String, u16)>), out: &mut DbClientImport| {
        if let Some(s) = to_session(&c.0, "", &c.1, out) {
            out.sessions.push(s);
        }
    };
    for cap in tag.captures_iter(text) {
        let closing = &cap[1] == "/";
        let name = cap[2].to_ascii_lowercase();
        let self_closing = &cap[4] == "/";
        match (name.as_str(), closing) {
            ("connection", false) => {
                if let Some(c) = open.take() {
                    finish(c, &mut out);
                }
                let fields = attrs(&cap[3]);
                if self_closing {
                    finish((fields, Vec::new()), &mut out);
                } else {
                    open = Some((fields, Vec::new()));
                }
            }
            ("connection", true) => {
                if let Some(c) = open.take() {
                    finish(c, &mut out);
                }
            }
            ("member", false) => {
                if let Some((_, members)) = open.as_mut() {
                    let f = attrs(&cap[3]);
                    let host = get(&f, &["hostname", "host", "address"]);
                    if !host.is_empty() {
                        members.push((host.to_string(), get(&f, &["port"]).parse().unwrap_or(27017)));
                    }
                }
            }
            (_, false) => {
                // Settings in child elements (<Advance ...>) belong to the connection.
                if let Some((fields, _)) = open.as_mut() {
                    for (k, v) in attrs(&cap[3]) {
                        fields.entry(k).or_insert(v);
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(c) = open.take() {
        finish(c, &mut out);
    }
    Ok(out)
}

pub fn import_ncx(path: &std::path::Path) -> Result<DbClientImport> {
    let raw = crate::importer::read_limited(path, NCX_MAX)?;
    let text = crate::importer::decode_text(&raw);
    parse_ncx(&text).with_context(|| format!("读取 {} 失败", path.display()))
}

// ---- registry ----

/// Registry keys of the Navicat editions and the database type of their connections.
const REGISTRY_KEYS: &[(&str, &str)] = &[
    ("Navicat", "mysql"),
    ("NavicatMARIADB", "mariadb"),
    ("NavicatPG", "postgresql"),
    ("NavicatMSSQL", "sqlserver"),
    ("NavicatSQLite", "sqlite"),
    ("NavicatMONGODB", "mongodb"),
    ("NavicatREDIS", "redis"),
    ("NavicatCLICKHOUSE", "clickhouse"),
    ("NavicatClickHouse", "clickhouse"),
    ("NavicatOra", "oracle"),
    ("NavicatDAMENG", "dameng"),
    ("NavicatSNOWFLAKE", "snowflake"),
];

#[cfg(windows)]
mod registry {
    use super::Fields;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn open(parent: HKEY, path: &str) -> Option<Key> {
        let mut h: HKEY = 0;
        let ok = unsafe { RegOpenKeyExW(parent, wide(path).as_ptr(), 0, KEY_READ, &mut h) };
        (ok == ERROR_SUCCESS).then_some(Key(h))
    }

    fn subkeys(k: &Key) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut name = [0u16; 512];
            let mut len = name.len() as u32;
            let r = unsafe { RegEnumKeyExW(k.0, i, name.as_mut_ptr(), &mut len, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
            if r != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        out
    }

    fn values(k: &Key) -> Fields {
        let mut out = Fields::new();
        for i in 0.. {
            let mut name = [0u16; 512];
            let mut name_len = name.len() as u32;
            let mut kind = 0u32;
            let mut data = vec![0u8; 16 * 1024];
            let mut data_len = data.len() as u32;
            let r = unsafe { RegEnumValueW(k.0, i, name.as_mut_ptr(), &mut name_len, std::ptr::null(), &mut kind, data.as_mut_ptr(), &mut data_len) };
            if r != ERROR_SUCCESS {
                break;
            }
            data.truncate(data_len as usize);
            let value = match kind {
                REG_SZ | REG_EXPAND_SZ => {
                    let units: Vec<u16> = data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|u| *u != 0).collect();
                    String::from_utf16_lossy(&units)
                }
                REG_DWORD if data.len() >= 4 => u32::from_le_bytes([data[0], data[1], data[2], data[3]]).to_string(),
                REG_QWORD if data.len() >= 8 => u64::from_le_bytes(data[..8].try_into().unwrap()).to_string(),
                _ => continue,
            };
            out.insert(super::norm(&String::from_utf16_lossy(&name[..name_len as usize])), value);
        }
        out
    }

    /// Replica set members of a connection (`MemberList\Member_1`, … with host and port), in order.
    fn members(k: &Key) -> Vec<(String, u16)> {
        let Some(list) = open(k.0, "MemberList") else { return Vec::new() };
        let mut names = subkeys(&list);
        names.sort_by_key(|n| n.rsplit('_').next().and_then(|x| x.parse::<u32>().ok()).unwrap_or(u32::MAX));
        names
            .iter()
            .filter_map(|n| open(list.0, n))
            .filter_map(|m| {
                let f = values(&m);
                let host = super::get(&f, &["host", "hostname"]);
                (!host.is_empty()).then(|| (host.to_string(), super::get(&f, &["port"]).parse().unwrap_or(27017)))
            })
            .collect()
    }

    /// (database type, connection name, fields, replica set members) of every saved connection.
    pub fn connections() -> Vec<(&'static str, String, Fields, Vec<(String, u16)>)> {
        let mut out = Vec::new();
        for (key, kind) in super::REGISTRY_KEYS {
            let Some(servers) = open(HKEY_CURRENT_USER, &format!(r"Software\PremiumSoft\{key}\Servers")) else { continue };
            for name in subkeys(&servers) {
                if let Some(k) = open(servers.0, &name) {
                    out.push((*kind, name, values(&k), members(&k)));
                }
            }
        }
        out
    }
}

#[cfg(not(windows))]
mod registry {
    pub fn connections() -> Vec<(&'static str, String, super::Fields, Vec<(String, u16)>)> {
        Vec::new()
    }
}

/// Connections Navicat keeps in the registry (none off Windows).
pub fn import_registry() -> DbClientImport {
    let mut out = DbClientImport::default();
    for (kind, name, mut fields, members) in registry::connections() {
        fields.entry("connectionname".into()).or_insert(name);
        if let Some(s) = to_session(&fields, kind, &members, &mut out) {
            out.sessions.push(s);
        }
    }
    out
}

pub fn registry_count() -> usize {
    registry::connections().len()
}

#[cfg(test)]
mod tests {
    use super::crypto::encrypt;
    use super::*;

    #[test]
    fn passwords_of_both_versions() {
        for p in ["", "a", "secret", "exactly16bytes!!", "中文密码 with spaces"] {
            if !p.is_empty() {
                assert_eq!(decrypt_password(&encrypt::aes(p)).as_deref(), Some(p), "aes {p}");
            }
            assert_eq!(decrypt_password(&encrypt::blowfish(p)).as_deref().unwrap_or(""), p, "blowfish {p}");
        }
        assert_eq!(decrypt_password("zz"), None);
    }

    #[test]
    fn parses_an_ncx_export() {
        let pw = encrypt::aes("p&ss");
        let ssh = encrypt::aes("jump-pw");
        let ncx = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Connections Ver="1.5">
  <Connection ConnectionName="生产 &amp; 库" ConnType="MYSQL" ServiceProvider="Default" Host="db.example.com" Port="3307" Database="" UserName="root" Password="{pw}" SavePassword="true" SSL="true" SSL_CACert="C:\ca.pem" SSH="true" SSH_Host="bastion" SSH_Port="2222" SSH_UserName="ops" SSH_AuthenMethod="PASSWORD" SSH_Password="{ssh}"/>
  <Connection ConnectionName="pg" ConnType="POSTGRESQL" Host="pg" Port="5432" Database="app" UserName="u" Password="" SavePassword="false"></Connection>
  <Connection ConnectionName="lite" ConnType="SQLITE" DatabaseFileName="D:\data\a.db"/>
  <Connection ConnectionName="ora" ConnType="ORACLE" Host="o" Port="1521"/>
  <Connection ConnectionName="ob" ConnType="MYSQL" ServiceProvider="AliyunOceanBase" Host="ob" Port="2881"/>
  <Connection ConnectionName="rs" ConnType="MONGODB" Host="localhost" Port="27017" ReplicaSetName="rs0" UserName="m" Password="{pw}">
    <Member HostName="m1" Port="27017"/>
    <Member HostName="m2" Port="27018"/>
  </Connection>
  <Connection ConnectionName="cache" ConnType="REDIS" Host="r" Port="6380" Database="3" Password="BAD"/>
</Connections>"#
        );
        let r = parse_ncx(&ncx).unwrap();
        assert_eq!(r.sessions.len(), 6);
        assert_eq!((r.skipped, r.passwords_skipped), (1, 1));
        let my = &r.sessions[0];
        assert_eq!((my.label.as_str(), my.host.as_str(), my.port, my.password.as_deref()), ("生产 & 库", "db.example.com", 3307, Some("p&ss")));
        let db = my.db.as_ref().unwrap();
        assert_eq!((db.engine.as_str(), db.tls.as_ref().unwrap().mode.as_str()), ("mysql", "verify-ca"));
        let j = my.jump_host.as_ref().unwrap();
        assert_eq!((j.host.as_str(), j.port, j.username.as_str(), j.password.as_deref()), ("bastion", 2222, "ops", Some("jump-pw")));
        assert_eq!(r.sessions[1].password, None);
        assert_eq!(r.sessions[2].db.as_ref().unwrap().file, r"D:\data\a.db");
        assert_eq!(r.sessions[3].db.as_ref().unwrap().variant, "oceanbase");
        let mongo = &r.sessions[4];
        assert_eq!(mongo.db.as_ref().unwrap().options.as_ref().unwrap()["uri"], "mongodb://m1:27017,m2:27018/?replicaSet=rs0");
        assert_eq!((mongo.host.as_str(), mongo.username.as_str()), ("m1", "m"));
        assert_eq!(r.sessions[5].db.as_ref().unwrap().options.as_ref().unwrap()["db"], 3);
        assert!(parse_ncx("<html/>").is_err());
    }

    #[test]
    fn registry_replica_set_uses_its_members() {
        let f: Fields = [
            ("connectionname", "rs"),
            ("host", "localhost"),
            ("port", "27017"),
            ("username", "mongouser"),
            ("replicasetname", "cmgo-x_0"),
            ("authsource", "admin"),
            ("connmethod", "ReplicaSet"),
            ("readpreference", "SecondaryPreferred"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let members = vec![("1.13.127.65".to_string(), 27018), ("1.13.127.65".to_string(), 27019)];
        let mut out = DbClientImport::default();
        let s = to_session(&f, "mongodb", &members, &mut out).unwrap();
        assert_eq!((s.host.as_str(), s.port), ("1.13.127.65", 27018));
        assert_eq!(
            s.db.as_ref().unwrap().options.as_ref().unwrap()["uri"],
            "mongodb://1.13.127.65:27018,1.13.127.65:27019/?replicaSet=cmgo-x_0&authSource=admin&readPreference=secondaryPreferred"
        );
        // A standalone connection ignores members left from an earlier setting.
        let mut solo = f.clone();
        solo.insert("connmethod".into(), "Standalone".into());
        let s = to_session(&solo, "mongodb", &members, &mut out).unwrap();
        assert_eq!(s.host, "localhost");
    }
}

/// Reads this computer's Navicat connections (prints counts only, never secrets):
/// `cargo test --lib importer_navicat::local -- --ignored --nocapture`
#[cfg(test)]
mod local {
    #[test]
    #[ignore]
    fn this_computers_navicat() {
        let r = super::import_registry();
        let with_pw = r.sessions.iter().filter(|s| s.password.is_some()).count();
        let jump = r.sessions.iter().filter(|s| s.jump_host.is_some()).count();
        eprintln!("{} sessions, {} skipped, {} with password, {} not decrypted, {} via ssh", r.sessions.len(), r.skipped, with_pw, r.passwords_skipped, jump);
        for s in &r.sessions {
            let d = s.db.as_ref().unwrap();
            eprintln!("  {} {} port={} file={} pw={}", d.engine, d.variant, s.port, !d.file.is_empty(), s.password.is_some());
            // Replica sets: the members read from MemberList (hosts only, no secrets).
            if let Some(uri) = d.options.as_ref().and_then(|o| o.get("uri")) {
                eprintln!("    host={} uri={uri}", s.host);
            }
        }
        let names: std::collections::BTreeSet<String> = super::registry::connections().into_iter().flat_map(|(_, _, f, _)| f.into_keys()).collect();
        eprintln!("fields: {}", names.into_iter().collect::<Vec<_>>().join(","));
    }
}
