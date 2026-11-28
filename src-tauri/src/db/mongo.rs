//! MongoDB: databases, collections and documents (as relaxed Extended JSON).

use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures_util::TryStreamExt;
// The same crate as `mongodb::bson`, named directly for its `serde_json-1` feature.
use bson::{doc, Bson, Document};
use mongodb::options::{ClientOptions, ServerAddress, Socks5Proxy, Tls, TlsOptions};
use mongodb::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::model::TreeNode;
use super::Ctx;

pub async fn open(ctx: &Ctx) -> Result<Client> {
    let o = &ctx.opts;
    let uri = o.opt_str("uri");
    let mut opts = if uri.is_empty() {
        let mut opts = ClientOptions::default();
        opts.hosts = o
            .host
            .split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(|h| if h.contains(':') && !h.starts_with('[') || h.contains("]:") { ServerAddress::parse(h) } else { ServerAddress::parse(format!("{h}:{}", o.port)) })
            .collect::<Result<_, _>>()
            .context("服务器地址无效")?;
        let replica = o.opt_str("replicaSet");
        if !replica.is_empty() {
            opts.repl_set_name = Some(replica);
        }
        opts.direct_connection = Some(o.opt_bool("directConnection").unwrap_or(opts.hosts.len() == 1 && opts.repl_set_name.is_none()));
        if o.tls.mode.is_on() {
            opts.tls = Some(Tls::Enabled(
                TlsOptions::builder()
                    .allow_invalid_certificates(!o.tls.mode.checks_chain())
                    .ca_file_path(o.tls.ca_file.clone())
                    .cert_key_file_path(o.tls.client_cert.clone())
                    .build(),
            ));
        }
        opts
    } else {
        ClientOptions::parse(&uri).await.context("连接字符串无效")?
    };
    if !o.user.is_empty() {
        let source = o.opt_str("authSource");
        let mut cred = opts.credential.take().unwrap_or_default();
        cred.username = Some(o.user.clone());
        cred.password = Some(o.password.clone());
        if !source.is_empty() {
            cred.source = Some(source);
        }
        opts.credential = Some(cred);
    }
    if let Some(shim) = &ctx.shim {
        opts.socks5_proxy = Some(
            Socks5Proxy::builder()
                .host("127.0.0.1".to_string())
                .port(shim.listener.port)
                .authentication((shim.user.clone(), shim.pass.clone()))
                .build(),
        );
    }
    opts.app_name = Some("Nexterm".into());
    opts.connect_timeout = Some(o.connect_timeout);
    opts.server_selection_timeout = Some(o.connect_timeout);
    let client = Client::with_options(opts)?;
    client.database("admin").run_command(doc! {"ping": 1}).await.context("无法连接 MongoDB")?;
    Ok(client)
}

pub async fn version(client: &Client) -> String {
    match client.database("admin").run_command(doc! {"buildInfo": 1}).await {
        Ok(d) => d.get_str("version").unwrap_or("").to_string(),
        Err(_) => String::new(),
    }
}

pub fn to_json(d: Document) -> Value {
    bson_json(Bson::Document(d))
}

/// Relaxed Extended JSON, except that 64-bit integers stay `{"$numberLong": "..."}`:
/// JavaScript numbers would lose digits, and saving a document back keeps their type.
pub fn bson_json(b: Bson) -> Value {
    match b {
        Bson::Document(d) => Value::Object(d.into_iter().map(|(k, v)| (k, bson_json(v))).collect()),
        Bson::Array(a) => Value::Array(a.into_iter().map(bson_json).collect()),
        Bson::Int64(i) => serde_json::json!({"$numberLong": i.to_string()}),
        other => other.into_relaxed_extjson(),
    }
}

/// A document from Extended JSON text; empty text is `{}`.
pub fn parse_doc(text: &str) -> Result<Document> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(Document::new());
    }
    let v: Value = serde_json::from_str(t).context("不是有效的 JSON")?;
    from_json(v)
}

pub fn from_json(v: Value) -> Result<Document> {
    match Bson::try_from(v).context("不是有效的 Extended JSON")? {
        Bson::Document(d) => Ok(d),
        _ => bail!("需要一个 JSON 对象"),
    }
}

pub async fn databases(client: &Client) -> Result<Vec<TreeNode>> {
    let names = client.list_database_names().await?;
    Ok(names.into_iter().map(|n| TreeNode::new(n, "database", false)).collect())
}

pub async fn collections(client: &Client, db: &str) -> Result<Vec<TreeNode>> {
    let mut cur = client.database(db).list_collections().await?;
    let mut out = Vec::new();
    while let Some(spec) = cur.try_next().await? {
        let view = matches!(spec.collection_type, mongodb::results::CollectionType::View);
        out.push(TreeNode::new(spec.name, if view { "view" } else { "collection" }, true));
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct FindRequest {
    pub database: String,
    pub collection: String,
    #[serde(default)]
    pub filter: String,
    #[serde(default)]
    pub sort: String,
    #[serde(default)]
    pub projection: String,
    #[serde(default)]
    pub skip: u64,
    #[serde(default)]
    pub limit: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Docs {
    pub docs: Vec<Value>,
    pub has_more: bool,
}

/// Most documents one find returns (also what `limit` 0, "all", keeps).
pub const FIND_MAX: u64 = 100_000;

pub async fn find(client: &Client, req: &FindRequest) -> Result<Docs> {
    let coll = client.database(&req.database).collection::<Document>(&req.collection);
    let limit = if req.limit == 0 { FIND_MAX } else { req.limit.min(FIND_MAX) };
    let mut find = coll.find(parse_doc(&req.filter)?).skip(req.skip).limit(limit as i64 + 1);
    let sort = parse_doc(&req.sort)?;
    if !sort.is_empty() {
        find = find.sort(sort);
    }
    let projection = parse_doc(&req.projection)?;
    if !projection.is_empty() {
        find = find.projection(projection);
    }
    let mut cur = find.await?;
    let mut docs = Vec::new();
    while let Some(d) = cur.try_next().await? {
        docs.push(to_json(d));
    }
    let has_more = docs.len() as u64 > limit;
    docs.truncate(limit as usize);
    Ok(Docs { docs, has_more })
}

/// Values of a field for the filter editor: distinct, not null, those whose text contains
/// `search` (case-insensitive), sorted, at most `limit` (as Extended JSON).
pub async fn distinct(client: &Client, db: &str, coll: &str, field: &str, search: &str, limit: u64) -> Result<Vec<Value>> {
    let path = format!("${field}");
    let mut pipeline = vec![doc! {"$match": {field: {"$ne": Bson::Null, "$exists": true}}}];
    let s = search.trim();
    if !s.is_empty() {
        let escaped: String = s.chars().flat_map(|c| if ".*+?^${}()|[]\\".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
        pipeline.push(doc! {"$match": {"$expr": {"$regexMatch": {
            "input": {"$convert": {"input": path.clone(), "to": "string", "onError": "", "onNull": ""}},
            "regex": escaped, "options": "i",
        }}}});
    }
    pipeline.push(doc! {"$group": {"_id": path}});
    pipeline.push(doc! {"$sort": {"_id": 1}});
    pipeline.push(doc! {"$limit": limit.clamp(1, 1000) as i64});
    let mut cur = client.database(db).collection::<Document>(coll).aggregate(pipeline).await?;
    let mut out = Vec::new();
    while let Some(d) = cur.try_next().await? {
        if let Some(v) = d.get("_id") {
            out.push(bson_json(v.clone()));
        }
    }
    Ok(out)
}

pub async fn count(client: &Client, db: &str, coll: &str, filter: &str) -> Result<u64> {
    let c = client.database(db).collection::<Document>(coll);
    let f = parse_doc(filter)?;
    if f.is_empty() {
        Ok(c.estimated_document_count().await?)
    } else {
        Ok(c.count_documents(f).max_time(Duration::from_secs(30)).await?)
    }
}

pub async fn aggregate(client: &Client, db: &str, coll: &str, pipeline: &str, limit: u64, read_only: bool) -> Result<Docs> {
    let v: Value = serde_json::from_str(pipeline.trim()).context("管道需要是 JSON 数组")?;
    let Value::Array(stages) = v else { bail!("管道需要是 JSON 数组") };
    let stages: Vec<Document> = stages.into_iter().map(from_json).collect::<Result<_>>()?;
    if read_only && stages.iter().any(|s| s.contains_key("$out") || s.contains_key("$merge")) {
        bail!("只读会话不能使用 $out / $merge");
    }
    let mut cur = client.database(db).collection::<Document>(coll).aggregate(stages).await?;
    let limit = limit.clamp(1, 10_000) as usize;
    let mut docs = Vec::new();
    let mut has_more = false;
    while let Some(d) = cur.try_next().await? {
        if docs.len() >= limit {
            has_more = true;
            break;
        }
        docs.push(to_json(d));
    }
    Ok(Docs { docs, has_more })
}

#[derive(Deserialize, Debug)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum WriteOp {
    Insert { doc: Value },
    /// Replace the document whose `_id` is `id` (Extended JSON).
    Replace { id: Value, doc: Value },
    Delete { id: Value },
    DropCollection,
}

pub async fn write(client: &Client, db: &str, coll: &str, op: WriteOp) -> Result<Value> {
    let c = client.database(db).collection::<Document>(coll);
    let id = |v: Value| Bson::try_from(v).context("_id 无效");
    Ok(match op {
        WriteOp::Insert { doc } => {
            let r = c.insert_one(from_json(doc)?).await?;
            bson_json(r.inserted_id)
        }
        WriteOp::Replace { id: i, doc } => {
            let mut d = from_json(doc)?;
            let key = id(i)?;
            d.insert("_id", key.clone());
            let r = c.replace_one(doc! {"_id": key}, d).await?;
            if r.matched_count != 1 {
                bail!("文档已不存在（可能已被删除）");
            }
            Value::from(r.modified_count)
        }
        WriteOp::Delete { id: i } => {
            let r = c.delete_one(doc! {"_id": id(i)?}).await?;
            if r.deleted_count != 1 {
                bail!("文档已不存在（可能已被删除）");
            }
            Value::from(r.deleted_count)
        }
        WriteOp::DropCollection => {
            c.drop().await?;
            Value::Null
        }
    })
}

/// Commands a read-only session may run.
const READ_COMMANDS: &[&str] = &[
    "find", "aggregate", "count", "distinct", "listCollections", "listDatabases", "listIndexes", "dbStats", "collStats",
    "serverStatus", "buildInfo", "ping", "hello", "isMaster", "ismaster", "explain", "connectionStatus", "hostInfo", "getLog",
    "currentOp", "replSetGetStatus", "getCmdLineOpts", "usersInfo", "rolesInfo", "dataSize", "validate",
];

pub async fn command(client: &Client, db: &str, text: &str, read_only: bool) -> Result<Value> {
    let cmd = parse_doc(text)?;
    let Some(name) = cmd.keys().next().cloned() else { bail!("请输入命令，例如 {{\"ping\": 1}}") };
    if read_only {
        let pipeline_writes = cmd.get_array("pipeline").is_ok_and(|p| {
            p.iter().any(|s| s.as_document().is_some_and(|d| d.contains_key("$out") || d.contains_key("$merge")))
        });
        if !READ_COMMANDS.contains(&name.as_str()) || pipeline_writes {
            bail!("只读会话不能执行 {name}");
        }
    }
    Ok(to_json(client.database(db).run_command(cmd).await?))
}

pub async fn indexes(client: &Client, db: &str, coll: &str) -> Result<Vec<Value>> {
    let mut cur = client.database(db).collection::<Document>(coll).list_indexes().await?;
    let mut out = Vec::new();
    while let Some(ix) = cur.try_next().await? {
        out.push(serde_json::json!({
            "keys": to_json(ix.keys),
            "name": ix.options.as_ref().and_then(|o| o.name.clone()),
            "unique": ix.options.as_ref().and_then(|o| o.unique).unwrap_or(false),
        }));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_json_round_trip() {
        let d = parse_doc(r#"{"_id": {"$oid": "65a1b2c3d4e5f60718293a4b"}, "n": {"$numberLong": "9007199254740993"}, "s": "x"}"#).unwrap();
        assert!(matches!(d.get("_id"), Some(Bson::ObjectId(_))));
        let back = to_json(d);
        assert_eq!(back["_id"]["$oid"], "65a1b2c3d4e5f60718293a4b");
        assert_eq!(back["n"]["$numberLong"], "9007199254740993");
        assert!(parse_doc("").unwrap().is_empty());
        assert!(parse_doc("[1]").is_err());
    }
}
