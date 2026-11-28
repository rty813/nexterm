//! Redis: key browser and console (standalone servers; RESP2).

use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::model::TreeNode;
use super::resp::{Reply, Resp};
use super::transport::tls_stream;
use super::value::{self, Param};
use super::Ctx;

pub struct Conn {
    io: Resp,
    db: i64,
}

/// Items of a hash / list / set / sorted set / stream read at once.
const PAGE: usize = 500;

pub async fn open(ctx: &Ctx) -> Result<Conn> {
    let o = &ctx.opts;
    let work = async {
        let mut stream = ctx.dialer.dial(&o.host, o.port).await?;
        if o.tls.mode.is_on() {
            stream = tls_stream(stream, o.tls.connector()?, &o.host).await?;
        }
        let mut io = Resp::new(stream);
        if !o.password.is_empty() {
            let r = if o.user.is_empty() {
                io.cmd(&[b"AUTH", o.password.as_bytes()]).await?
            } else {
                io.cmd(&[b"AUTH", o.user.as_bytes(), o.password.as_bytes()]).await?
            };
            r.into_result().context("Redis 认证失败")?;
        }
        io.cmd(&[b"PING"]).await?.into_result()?;
        Ok::<_, anyhow::Error>(Conn { io, db: 0 })
    };
    let mut conn = tokio::time::timeout(o.connect_timeout, work).await.context("连接超时")??;
    let db = o.opt_u64("db").or_else(|| o.database.parse().ok()).unwrap_or(0) as i64;
    conn.select(db).await?;
    Ok(conn)
}

fn key_bytes(key: &Value) -> Result<Vec<u8>> {
    Ok(match Param::from_cell(key).map_err(anyhow::Error::msg)? {
        Param::Text(s) => s.into_bytes(),
        Param::Bytes(b) => b,
        Param::Int(i) => i.to_string().into_bytes(),
        Param::Float(f) => f.to_string().into_bytes(),
        Param::Bool(b) => b.to_string().into_bytes(),
        Param::Null => bail!("缺少键名"),
    })
}

fn bulk(r: &Reply) -> Value {
    match r.as_bytes() {
        Some(b) => value::text_bytes(b),
        None => r.to_json(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyEntry {
    key: Value,
    #[serde(rename = "type")]
    kind: String,
    /// Milliseconds; -1 none.
    ttl: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanPage {
    cursor: String,
    keys: Vec<KeyEntry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyValue {
    #[serde(rename = "type")]
    kind: String,
    ttl: i64,
    /// Length of the whole value (string bytes, items).
    len: i64,
    /// string: a cell; hash: [[field, value]]; list / set: [item]; zset: [[member, score]];
    /// stream: [[id, {field: value}]].
    value: Value,
    /// Only the first items are in `value`.
    truncated: bool,
}

#[derive(Deserialize, Debug)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum WriteOp {
    Set { key: Value, value: Value, #[serde(default)] ttl: Option<i64> },
    Hset { key: Value, field: Value, value: Value },
    Hdel { key: Value, field: Value },
    Lset { key: Value, index: i64, value: Value },
    Rpush { key: Value, value: Value },
    Lrem { key: Value, value: Value },
    Sadd { key: Value, member: Value },
    Srem { key: Value, member: Value },
    Zadd { key: Value, member: Value, score: f64 },
    Zrem { key: Value, member: Value },
    Xadd { key: Value, fields: Vec<(Value, Value)> },
    Xdel { key: Value, id: String },
    Del { key: Value },
    Rename { key: Value, to: Value },
    /// Seconds; negative removes the expiry.
    Expire { key: Value, ttl: i64 },
}

/// Commands the console runs on a read-only connection.
const READ_COMMANDS: &[&str] = &[
    "GET", "MGET", "STRLEN", "GETRANGE", "EXISTS", "TYPE", "TTL", "PTTL", "EXPIRETIME", "KEYS", "SCAN", "HGET", "HMGET",
    "HGETALL", "HKEYS", "HVALS", "HLEN", "HSCAN", "HEXISTS", "HSTRLEN", "HRANDFIELD", "LRANGE", "LLEN", "LINDEX", "LPOS",
    "SMEMBERS", "SISMEMBER", "SMISMEMBER", "SCARD", "SSCAN", "SRANDMEMBER", "SINTER", "SUNION", "SDIFF", "ZRANGE",
    "ZREVRANGE", "ZRANGEBYSCORE", "ZREVRANGEBYSCORE", "ZRANGEBYLEX", "ZSCORE", "ZMSCORE", "ZCARD", "ZCOUNT", "ZLEXCOUNT",
    "ZRANK", "ZREVRANK", "ZSCAN", "XRANGE", "XREVRANGE", "XLEN", "XINFO", "XPENDING", "INFO", "DBSIZE", "PING", "ECHO",
    "TIME", "MEMORY", "OBJECT", "COMMAND", "DUMP", "RANDOMKEY", "BITCOUNT", "BITPOS", "GETBIT", "PFCOUNT", "GEOPOS",
    "GEODIST", "GEOHASH", "GEOSEARCH", "LASTSAVE", "ROLE", "SLOWLOG", "LATENCY", "CLUSTER", "TOUCH", "JSON.GET", "JSON.TYPE",
    "FT.SEARCH", "FT.INFO", "TS.RANGE", "TS.GET", "TS.INFO",
];

/// Commands the console refuses: they would take over the connection.
const REFUSED: &[&str] = &["SUBSCRIBE", "PSUBSCRIBE", "SSUBSCRIBE", "MONITOR", "SYNC", "PSYNC", "SELECT", "QUIT", "RESET", "HELLO", "CLIENT"];

impl Conn {
    pub async fn select(&mut self, db: i64) -> Result<()> {
        if db != self.db {
            self.io.cmd(&[b"SELECT", db.to_string().as_bytes()]).await?.into_result()?;
            self.db = db;
        }
        Ok(())
    }

    /// db0..dbN with their key counts (only the ones with keys when the count is unknown).
    pub async fn databases(&mut self) -> Result<Vec<TreeNode>> {
        let info = self.io.cmd(&[b"INFO", b"keyspace"]).await?.into_result()?.as_text();
        let mut counts = std::collections::HashMap::new();
        for line in info.lines() {
            if let Some((db, rest)) = line.split_once(':') {
                if let (Some(n), Some(keys)) = (db.strip_prefix("db").and_then(|n| n.parse::<i64>().ok()), rest.split(',').next()) {
                    counts.insert(n, keys.trim_start_matches("keys=").to_string());
                }
            }
        }
        let total = match self.io.cmd(&[b"CONFIG", b"GET", b"databases"]).await?.into_array().get(1) {
            Some(r) => r.as_int().unwrap_or(16),
            None => counts.keys().max().map(|m| m + 1).unwrap_or(16).max(16),
        };
        Ok((0..total.clamp(1, 1024))
            .map(|i| {
                let mut n = TreeNode::new(format!("db{i}"), "database", true);
                n.detail = Some(counts.get(&i).cloned().unwrap_or_else(|| "0".into()));
                n
            })
            .collect())
    }

    pub async fn scan(&mut self, db: i64, cursor: &str, pattern: &str, kind: &str, count: u32) -> Result<ScanPage> {
        self.select(db).await?;
        let count_s = count.clamp(10, 10_000).to_string();
        let pat = if pattern.is_empty() { "*" } else { pattern };
        let mut args: Vec<&[u8]> = vec![b"SCAN", cursor.as_bytes(), b"MATCH", pat.as_bytes(), b"COUNT", count_s.as_bytes()];
        if !kind.is_empty() {
            args.push(b"TYPE");
            args.push(kind.as_bytes());
        }
        let mut reply = self.io.cmd(&args).await?.into_result()?.into_array();
        if reply.len() != 2 {
            bail!("SCAN 回复格式不对");
        }
        let keys = reply.pop().unwrap().into_array();
        let next = reply.pop().unwrap().as_text();
        let names: Vec<Vec<u8>> = keys.iter().filter_map(|k| k.as_bytes().map(<[u8]>::to_vec)).collect();
        let mut cmds: Vec<Vec<&[u8]>> = Vec::new();
        for k in &names {
            cmds.push(vec![b"TYPE", k]);
            cmds.push(vec![b"PTTL", k]);
        }
        let meta = if cmds.is_empty() { Vec::new() } else { self.io.pipeline(&cmds).await? };
        let entries = names
            .iter()
            .enumerate()
            .map(|(i, k)| KeyEntry {
                key: value::text_bytes(k),
                kind: meta.get(i * 2).map(Reply::as_text).unwrap_or_default(),
                ttl: meta.get(i * 2 + 1).and_then(Reply::as_int).unwrap_or(-1),
            })
            .collect();
        Ok(ScanPage { cursor: next, keys: entries })
    }

    pub async fn key(&mut self, db: i64, key: &Value) -> Result<KeyValue> {
        self.select(db).await?;
        let k = key_bytes(key)?;
        let head = self.io.pipeline(&[vec![b"TYPE", &k], vec![b"PTTL", &k]]).await?;
        let kind = head[0].as_text();
        let ttl = head[1].as_int().unwrap_or(-1);
        let page = PAGE.to_string();
        let last = (PAGE - 1).to_string();
        let (len, value, truncated) = match kind.as_str() {
            "none" => bail!("键不存在（可能已过期或被删除）"),
            "string" => {
                let len = self.io.cmd(&[b"STRLEN", &k]).await?.as_int().unwrap_or(0);
                let end = (value::MAX_CELL - 1).to_string();
                let v = self.io.cmd(&[b"GETRANGE", &k, b"0", end.as_bytes()]).await?.into_result()?;
                (len, bulk(&v), len as usize > value::MAX_CELL)
            }
            "hash" => {
                let len = self.io.cmd(&[b"HLEN", &k]).await?.as_int().unwrap_or(0);
                let items = self.scan_items(b"HSCAN", &k).await?;
                let pairs: Vec<Value> = items.chunks(2).map(|p| json!([bulk(&p[0]), p.get(1).map(bulk).unwrap_or(Value::Null)])).collect();
                let t = (pairs.len() as i64) < len;
                (len, Value::Array(pairs), t)
            }
            "set" => {
                let len = self.io.cmd(&[b"SCARD", &k]).await?.as_int().unwrap_or(0);
                let items = self.scan_items(b"SSCAN", &k).await?;
                let t = (items.len() as i64) < len;
                (len, Value::Array(items.iter().map(bulk).collect()), t)
            }
            "list" => {
                let len = self.io.cmd(&[b"LLEN", &k]).await?.as_int().unwrap_or(0);
                let items = self.io.cmd(&[b"LRANGE", &k, b"0", last.as_bytes()]).await?.into_result()?.into_array();
                (len, Value::Array(items.iter().map(bulk).collect()), len > PAGE as i64)
            }
            "zset" => {
                let len = self.io.cmd(&[b"ZCARD", &k]).await?.as_int().unwrap_or(0);
                let items = self.io.cmd(&[b"ZRANGE", &k, b"0", last.as_bytes(), b"WITHSCORES"]).await?.into_result()?.into_array();
                let pairs: Vec<Value> = items
                    .chunks(2)
                    .map(|p| json!([bulk(&p[0]), p.get(1).map(|s| value::float_text(&s.as_text())).unwrap_or(Value::Null)]))
                    .collect();
                (len, Value::Array(pairs), len > PAGE as i64)
            }
            "stream" => {
                let len = self.io.cmd(&[b"XLEN", &k]).await?.as_int().unwrap_or(0);
                let items = self.io.cmd(&[b"XREVRANGE", &k, b"+", b"-", b"COUNT", page.as_bytes()]).await?.into_result()?.into_array();
                let entries: Vec<Value> = items
                    .into_iter()
                    .map(|e| {
                        let mut parts = e.into_array().into_iter();
                        let id = parts.next().map(|r| r.as_text()).unwrap_or_default();
                        let fields = parts.next().map(Reply::into_array).unwrap_or_default();
                        let obj: serde_json::Map<String, Value> = fields.chunks(2).map(|p| (p[0].as_text(), p.get(1).map(bulk).unwrap_or(Value::Null))).collect();
                        json!([id, obj])
                    })
                    .collect();
                (len, Value::Array(entries), len > PAGE as i64)
            }
            other => (0, json!(format!("（{other} 类型请在命令行中查看）")), false),
        };
        Ok(KeyValue { kind, ttl, len, value, truncated })
    }

    /// HSCAN / SSCAN until `PAGE` items or the end.
    async fn scan_items(&mut self, cmd: &[u8], k: &[u8]) -> Result<Vec<Reply>> {
        let mut cursor = "0".to_string();
        let mut out = Vec::new();
        loop {
            let mut r = self.io.cmd(&[cmd, k, cursor.as_bytes(), b"COUNT", b"200"]).await?.into_result()?.into_array();
            if r.len() != 2 {
                bail!("SCAN 回复格式不对");
            }
            out.extend(r.pop().unwrap().into_array());
            cursor = r.pop().unwrap().as_text();
            if cursor == "0" || out.len() >= PAGE * if cmd == b"HSCAN" { 2 } else { 1 } {
                return Ok(out);
            }
        }
    }

    pub async fn write(&mut self, db: i64, op: WriteOp) -> Result<()> {
        self.select(db).await?;
        let b = |v: &Value| key_bytes(v);
        let reply = match &op {
            WriteOp::Set { key, value, ttl } => {
                let (k, v) = (b(key)?, b(value)?);
                match ttl.filter(|t| *t > 0) {
                    Some(t) => self.io.cmd(&[b"SET", &k, &v, b"EX", t.to_string().as_bytes()]).await?,
                    None => self.io.cmd(&[b"SET", &k, &v, b"KEEPTTL"]).await?,
                }
            }
            WriteOp::Hset { key, field, value } => self.io.cmd(&[b"HSET", &b(key)?, &b(field)?, &b(value)?]).await?,
            WriteOp::Hdel { key, field } => self.io.cmd(&[b"HDEL", &b(key)?, &b(field)?]).await?,
            WriteOp::Lset { key, index, value } => self.io.cmd(&[b"LSET", &b(key)?, index.to_string().as_bytes(), &b(value)?]).await?,
            WriteOp::Rpush { key, value } => self.io.cmd(&[b"RPUSH", &b(key)?, &b(value)?]).await?,
            WriteOp::Lrem { key, value } => self.io.cmd(&[b"LREM", &b(key)?, b"1", &b(value)?]).await?,
            WriteOp::Sadd { key, member } => self.io.cmd(&[b"SADD", &b(key)?, &b(member)?]).await?,
            WriteOp::Srem { key, member } => self.io.cmd(&[b"SREM", &b(key)?, &b(member)?]).await?,
            WriteOp::Zadd { key, member, score } => self.io.cmd(&[b"ZADD", &b(key)?, score.to_string().as_bytes(), &b(member)?]).await?,
            WriteOp::Zrem { key, member } => self.io.cmd(&[b"ZREM", &b(key)?, &b(member)?]).await?,
            WriteOp::Xadd { key, fields } => {
                let k = b(key)?;
                let mut owned: Vec<Vec<u8>> = Vec::new();
                for (f, v) in fields {
                    owned.push(b(f)?);
                    owned.push(b(v)?);
                }
                if owned.is_empty() {
                    bail!("至少需要一个字段");
                }
                let mut args: Vec<&[u8]> = vec![b"XADD", &k, b"*"];
                args.extend(owned.iter().map(Vec::as_slice));
                self.io.cmd(&args).await?
            }
            WriteOp::Xdel { key, id } => self.io.cmd(&[b"XDEL", &b(key)?, id.as_bytes()]).await?,
            WriteOp::Del { key } => self.io.cmd(&[b"UNLINK", &b(key)?]).await?,
            WriteOp::Rename { key, to } => self.io.cmd(&[b"RENAMENX", &b(key)?, &b(to)?]).await.and_then(|r| {
                if r == Reply::Int(0) {
                    bail!("新键名已存在")
                }
                Ok(r)
            })?,
            WriteOp::Expire { key, ttl } if *ttl < 0 => self.io.cmd(&[b"PERSIST", &b(key)?]).await?,
            WriteOp::Expire { key, ttl } => self.io.cmd(&[b"EXPIRE", &b(key)?, ttl.to_string().as_bytes()]).await?,
        };
        reply.into_result()?;
        Ok(())
    }

    /// A console command. `read_only`: only reading commands run.
    pub async fn command(&mut self, db: i64, args: &[Vec<u8>], read_only: bool, timeout: Duration) -> Result<Value> {
        self.select(db).await?;
        let Some(name) = args.first() else { bail!("请输入命令") };
        let name = String::from_utf8_lossy(name).to_ascii_uppercase();
        if REFUSED.contains(&name.as_str()) {
            bail!("命令行里不能使用 {name}（会占用连接）；切换数据库请用左侧的列表");
        }
        let config_get = name == "CONFIG" && args.get(1).is_some_and(|a| a.eq_ignore_ascii_case(b"GET"));
        if read_only && !READ_COMMANDS.contains(&name.as_str()) && !config_get {
            bail!("只读会话不能执行 {name}");
        }
        let refs: Vec<&[u8]> = args.iter().map(Vec::as_slice).collect();
        let reply = tokio::time::timeout(timeout, self.io.cmd(&refs)).await.context("命令超时，连接已重置")??;
        Ok(reply.to_json())
    }

    pub async fn info(&mut self) -> Result<String> {
        let text = self.io.cmd(&[b"INFO", b"server"]).await?.into_result()?.as_text();
        Ok(text.lines().find_map(|l| l.strip_prefix("redis_version:")).unwrap_or("").to_string())
    }
}
