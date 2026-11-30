//! What the database-client importers (`importer_navicat.rs`, `importer_dbx.rs`) share:
//! the engine names they use, and turning a connection into a `database` session.

use serde_json::{Map, Value};
use uuid::Uuid;

use crate::models::{AuthType, DbConfig, DbTls, JumpHostConfig, ProtocolType, ProxyConfig, SessionConfig};

#[derive(Debug, Default, Clone)]
pub struct DbClientImport {
    pub sessions: Vec<SessionConfig>,
    /// Connections of a database Nexterm does not support (Oracle, DM, ...).
    pub skipped: usize,
    /// Connections whose saved password could not be decrypted.
    pub passwords_skipped: usize,
}

/// Nexterm's engine and server variant for another client's database type name
/// ("MYSQL", "MariaDB", "postgresql", "redshift", ...). None: not supported.
pub fn engine_of(kind: &str) -> Option<(&'static str, &'static str)> {
    let k: String = kind.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    Some(match k.as_str() {
        "mysql" | "1" => ("mysql", ""),
        "mariadb" | "5" => ("mysql", "mariadb"),
        "tidb" => ("mysql", "tidb"),
        "oceanbase" | "oceanbasemysql" => ("mysql", "oceanbase"),
        "doris" => ("mysql", "doris"),
        "starrocks" => ("mysql", "starrocks"),
        "postgres" | "postgresql" | "pg" | "2" => ("postgres", ""),
        "redshift" => ("postgres", "redshift"),
        "opengauss" | "gaussdb" => ("postgres", "opengauss"),
        "greenplum" | "cloudberry" => ("postgres", "greenplum"),
        "sqlite" | "sqlite3" | "3" => ("sqlite", ""),
        "sqlserver" | "mssql" | "7" => ("sqlserver", ""),
        "redis" | "9" => ("redis", ""),
        "mongodb" | "mongo" | "8" => ("mongodb", ""),
        "clickhouse" => ("clickhouse", ""),
        _ => return None,
    })
}

/// A connection read from another client.
#[derive(Debug, Default, Clone)]
pub struct DbTarget {
    pub label: String,
    pub group: String,
    pub engine: &'static str,
    pub variant: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<String>,
    pub database: String,
    /// SQLite file.
    pub file: String,
    pub read_only: bool,
    /// "" (the engine's default), "require", "verify-ca", ...
    pub tls_mode: String,
    pub ca_file: String,
    pub client_cert: String,
    pub client_key: String,
    pub options: Map<String, Value>,
    pub jump: Option<JumpHostConfig>,
    pub proxy: Option<ProxyConfig>,
}

fn default_port(engine: &str) -> u16 {
    match engine {
        "mysql" => 3306,
        "postgres" => 5432,
        "sqlserver" => 1433,
        "redis" => 6379,
        "mongodb" => 27017,
        "clickhouse" => 8123,
        _ => 0,
    }
}

pub fn session(t: DbTarget) -> SessionConfig {
    let sqlite = t.engine == "sqlite";
    let port = if sqlite { 0 } else if t.port == 0 { default_port(t.engine) } else { t.port };
    let tls = (!t.tls_mode.is_empty() || !t.ca_file.is_empty() || !t.client_cert.is_empty()).then(|| DbTls {
        mode: t.tls_mode.clone(),
        ca_file: t.ca_file.clone(),
        client_cert: t.client_cert.clone(),
        client_key: t.client_key.clone(),
    });
    let label = if !t.label.trim().is_empty() {
        t.label.trim().to_string()
    } else if sqlite {
        t.file.rsplit(['\\', '/']).next().unwrap_or("SQLite").to_string()
    } else {
        format!("{} {}", t.engine, t.host)
    };
    SessionConfig {
        id: Uuid::new_v4().to_string(),
        label,
        group: t.group,
        protocol: ProtocolType::Database,
        host: if sqlite { String::new() } else { t.host.trim().to_string() },
        port,
        username: if sqlite { String::new() } else { t.username },
        auth_type: AuthType::Password,
        password: t.password.filter(|p| !p.is_empty()),
        jump_host: t.jump,
        proxy: if sqlite { None } else { t.proxy },
        term: "xterm-256color".into(),
        keep_alive_secs: 60,
        db: Some(DbConfig {
            engine: t.engine.into(),
            variant: t.variant,
            database: if sqlite { String::new() } else { t.database },
            file: if sqlite { t.file } else { String::new() },
            read_only: t.read_only,
            tls,
            options: (!t.options.is_empty()).then_some(Value::Object(t.options)),
            view: None,
        }),
        ..Default::default()
    }
}

/// A MongoDB connection string without its password (stored apart, like every login),
/// plus the user name and password it held.
pub fn split_mongo_uri(uri: &str) -> (String, Option<String>, Option<String>) {
    let Some((scheme, rest)) = uri.split_once("://") else { return (uri.to_string(), None, None) };
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let Some((userinfo, hosts)) = authority.rsplit_once('@') else { return (uri.to_string(), None, None) };
    let decode = |s: &str| percent_decode(s);
    let (user, pass) = match userinfo.split_once(':') {
        Some((u, p)) => (decode(u), Some(decode(p))),
        None => (decode(userinfo), None),
    };
    let user_part = if user.is_empty() { String::new() } else { format!("{}@", percent_encode(&user)) };
    (format!("{scheme}://{user_part}{hosts}{tail}"), (!user.is_empty()).then_some(user), pass)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_and_mongo_uris() {
        assert_eq!(engine_of("MYSQL"), Some(("mysql", "")));
        assert_eq!(engine_of("MariaDB"), Some(("mysql", "mariadb")));
        assert_eq!(engine_of("PostgreSQL"), Some(("postgres", "")));
        assert_eq!(engine_of("cloudflare-d1"), None);
        assert_eq!(engine_of("ORACLE"), None);
        let (uri, user, pass) = split_mongo_uri("mongodb://bob:p%40ss@h1:27017,h2/app?replicaSet=rs0");
        assert_eq!(uri, "mongodb://bob@h1:27017,h2/app?replicaSet=rs0");
        assert_eq!((user.as_deref(), pass.as_deref()), (Some("bob"), Some("p@ss")));
        assert_eq!(split_mongo_uri("mongodb://h/x").0, "mongodb://h/x");
        let s = session(DbTarget { engine: "sqlite", file: r"C:\d\shop.db".into(), host: "x".into(), ..Default::default() });
        assert_eq!((s.label.as_str(), s.host.as_str(), s.port), ("shop.db", "", 0));
        let s = session(DbTarget { engine: "redis", host: "h".into(), password: Some(String::new()), ..Default::default() });
        assert_eq!((s.port, s.password.is_none()), (6379, true));
    }
}
