//! A database session's settings, read from `SessionConfig` when connecting.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value;

use crate::models::{SessionConfig, ProtocolType};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Mysql,
    Postgres,
    Sqlite,
    Sqlserver,
    Clickhouse,
    Redis,
    Mongodb,
}

impl Engine {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s.trim().to_ascii_lowercase().as_str() {
            "mysql" | "mariadb" => Self::Mysql,
            "postgres" | "postgresql" | "pg" => Self::Postgres,
            "sqlite" => Self::Sqlite,
            "sqlserver" | "mssql" => Self::Sqlserver,
            "clickhouse" => Self::Clickhouse,
            "redis" => Self::Redis,
            "mongodb" | "mongo" => Self::Mongodb,
            "" => bail!("会话没有选择数据库类型"),
            other => bail!("不支持的数据库类型：{other}（请升级 Nexterm）"),
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Mysql => "mysql",
            Self::Postgres => "postgres",
            Self::Sqlite => "sqlite",
            Self::Sqlserver => "sqlserver",
            Self::Clickhouse => "clickhouse",
            Self::Redis => "redis",
            Self::Mongodb => "mongodb",
        }
    }

    pub fn is_sql(self) -> bool {
        !matches!(self, Self::Redis | Self::Mongodb)
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::Mysql => 3306,
            Self::Postgres => 5432,
            Self::Sqlite => 0,
            Self::Sqlserver => 1433,
            Self::Clickhouse => 8123,
            Self::Redis => 6379,
            Self::Mongodb => 27017,
        }
    }

    /// Whether this engine (or the server speaking its protocol) has transactions the grid
    /// can save edits in.
    pub fn editable(self, variant: &str) -> bool {
        match self {
            Self::Clickhouse | Self::Redis | Self::Mongodb => false,
            Self::Mysql => !matches!(variant, "doris" | "starrocks"),
            _ => true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TlsMode {
    Disable,
    /// TLS when the server offers it, without checking the certificate.
    Prefer,
    /// TLS, without checking the certificate.
    Require,
    /// TLS, certificate chain checked, host name not.
    VerifyCa,
    VerifyFull,
}

impl TlsMode {
    pub fn is_on(self) -> bool {
        self != Self::Disable
    }
    pub fn checks_chain(self) -> bool {
        matches!(self, Self::VerifyCa | Self::VerifyFull)
    }
}

#[derive(Clone, Debug)]
pub struct Tls {
    pub mode: TlsMode,
    pub ca_file: Option<PathBuf>,
    pub client_cert: Option<PathBuf>,
    pub client_key: Option<PathBuf>,
}

impl Tls {
    /// A native-tls (SChannel) connector for this mode.
    pub fn connector(&self) -> Result<native_tls::TlsConnector> {
        let mut b = native_tls::TlsConnector::builder();
        if !self.mode.checks_chain() {
            b.danger_accept_invalid_certs(true);
        }
        if self.mode != TlsMode::VerifyFull {
            b.danger_accept_invalid_hostnames(true);
        }
        if let Some(ca) = &self.ca_file {
            let pem = std::fs::read(ca).with_context(|| format!("无法读取 CA 证书 {}", ca.display()))?;
            for cert in split_pem(&pem) {
                b.add_root_certificate(native_tls::Certificate::from_pem(&cert).context("CA 证书不是有效的 PEM")?);
            }
        }
        if let (Some(cert), Some(key)) = (&self.client_cert, &self.client_key) {
            let cert = std::fs::read(cert).with_context(|| format!("无法读取客户端证书 {}", cert.display()))?;
            let key = std::fs::read(key).with_context(|| format!("无法读取客户端私钥 {}", key.display()))?;
            b.identity(native_tls::Identity::from_pkcs8(&cert, &key).context("客户端证书或私钥无效（需要 PEM，私钥为 PKCS#8）")?);
        }
        Ok(b.build()?)
    }
}

/// The certificates of a PEM bundle, each as its own PEM block.
fn split_pem(pem: &[u8]) -> Vec<Vec<u8>> {
    let text = String::from_utf8_lossy(pem);
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in text.lines() {
        if line.starts_with("-----BEGIN") {
            cur.clear();
        }
        cur.push_str(line);
        cur.push('\n');
        if line.starts_with("-----END") {
            out.push(cur.as_bytes().to_vec());
        }
    }
    if out.is_empty() {
        out.push(pem.to_vec());
    }
    out
}

/// Everything a connection needs, with the login already filled in from the credential store.
#[derive(Clone, Debug)]
pub struct Opts {
    pub engine: Engine,
    pub variant: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    pub file: String,
    pub read_only: bool,
    pub tls: Tls,
    /// Engine-specific options (`DbConfig::options`).
    pub extra: Value,
    pub connect_timeout: Duration,
}

impl Opts {
    pub fn from_session(s: &SessionConfig) -> Result<Self> {
        if s.protocol != ProtocolType::Database {
            bail!("不是数据库会话");
        }
        let db = s.db.clone().unwrap_or_default();
        let engine = Engine::parse(&db.engine)?;
        let tls_cfg = db.tls.unwrap_or_default();
        let path = |p: &str| (!p.trim().is_empty()).then(|| PathBuf::from(p.trim()));
        let mode = match tls_cfg.mode.as_str() {
            "disable" => TlsMode::Disable,
            "prefer" => TlsMode::Prefer,
            "require" => TlsMode::Require,
            "verify-ca" => TlsMode::VerifyCa,
            "verify-full" => TlsMode::VerifyFull,
            // Unset: what each server's own clients do by default.
            _ => match engine {
                Engine::Mysql | Engine::Postgres | Engine::Sqlserver => TlsMode::Prefer,
                _ => TlsMode::Disable,
            },
        };
        let extra = db.options.unwrap_or(Value::Null);
        let opts = Self {
            engine,
            variant: db.variant.trim().to_ascii_lowercase(),
            host: s.host.trim().to_string(),
            port: if s.port == 0 { engine.default_port() } else { s.port },
            user: s.username.trim().to_string(),
            password: s.password.clone().unwrap_or_default(),
            database: db.database.trim().to_string(),
            file: db.file.trim().to_string(),
            read_only: db.read_only,
            tls: Tls { mode, ca_file: path(&tls_cfg.ca_file), client_cert: path(&tls_cfg.client_cert), client_key: path(&tls_cfg.client_key) },
            connect_timeout: Duration::from_secs(extra.get("connectTimeout").and_then(Value::as_u64).unwrap_or(15).clamp(1, 300)),
            extra,
        };
        if engine == Engine::Sqlite {
            if opts.file.is_empty() {
                bail!("没有指定 SQLite 数据库文件");
            }
        } else if opts.host.is_empty() && !(engine == Engine::Mongodb && !opts.opt_str("uri").is_empty()) {
            bail!("没有填写服务器地址");
        }
        Ok(opts)
    }

    pub fn opt_str(&self, key: &str) -> String {
        self.extra.get(key).and_then(Value::as_str).unwrap_or_default().trim().to_string()
    }

    pub fn opt_bool(&self, key: &str) -> Option<bool> {
        self.extra.get(key).and_then(Value::as_bool)
    }

    pub fn opt_u64(&self, key: &str) -> Option<u64> {
        self.extra.get(key).and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
    }

    /// Statement timeout for the SQL editor; none when 0.
    pub fn query_timeout(&self) -> Option<Duration> {
        self.opt_u64("queryTimeout").filter(|s| *s > 0).map(Duration::from_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{DbConfig, DbTls};

    fn session(engine: &str) -> SessionConfig {
        SessionConfig {
            protocol: ProtocolType::Database,
            host: "db.example.com".into(),
            port: 0,
            db: Some(DbConfig { engine: engine.into(), ..Default::default() }),
            ..Default::default()
        }
    }

    #[test]
    fn reads_session_options() {
        let o = Opts::from_session(&session("postgres")).unwrap();
        assert_eq!((o.engine, o.port, o.tls.mode), (Engine::Postgres, 5432, TlsMode::Prefer));
        let mut s = session("redis");
        s.port = 7000;
        s.db.as_mut().unwrap().tls = Some(DbTls { mode: "verify-full".into(), ..Default::default() });
        let o = Opts::from_session(&s).unwrap();
        assert_eq!((o.port, o.tls.mode), (7000, TlsMode::VerifyFull));
        assert!(Opts::from_session(&session("oracle")).is_err());
        let mut s = session("sqlite");
        assert!(Opts::from_session(&s).is_err());
        s.db.as_mut().unwrap().file = "C:/a.db".into();
        assert!(Opts::from_session(&s).is_ok());
        assert!(!Engine::Mysql.editable("starrocks") && Engine::Mysql.editable("tidb"));
    }

    #[test]
    fn pem_bundles_are_split() {
        let pem = b"-----BEGIN CERTIFICATE-----\nAA\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nBB\n-----END CERTIFICATE-----\n";
        assert_eq!(split_pem(pem).len(), 2);
    }
}
