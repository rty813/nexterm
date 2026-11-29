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

use tokio_util::sync::CancellationToken;

use super::model::{ColKind, Column, TreeNode};
use super::transfer::Exporter;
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

// ---- JSON with its keys in order ----
//
// serde_json's `Value` keeps object keys sorted (no `preserve_order` here). For MongoDB the
// order matters: a sort document sorts by its first key first, a command's name is its first
// key, and a saved document keeps the order of its fields. Text is read into, and documents are
// written out through, this type instead.

/// JSON whose objects keep their keys in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Ordered {
    Leaf(Value),
    Array(Vec<Ordered>),
    Object(Vec<(String, Ordered)>),
}

impl Serialize for Ordered {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap, SerializeSeq};
        match self {
            Ordered::Leaf(v) => v.serialize(s),
            Ordered::Array(a) => {
                let mut seq = s.serialize_seq(Some(a.len()))?;
                for x in a {
                    seq.serialize_element(x)?;
                }
                seq.end()
            }
            Ordered::Object(o) => {
                let mut map = s.serialize_map(Some(o.len()))?;
                for (k, v) in o {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Ordered;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_bool<E>(self, v: bool) -> std::result::Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> std::result::Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> std::result::Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> std::result::Result<Ordered, E> {
                Ok(Ordered::Leaf(serde_json::Number::from_f64(v).map(Value::Number).unwrap_or(Value::Null)))
            }
            fn visit_str<E>(self, v: &str) -> std::result::Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_string<E>(self, v: String) -> std::result::Result<Ordered, E> {
                Ok(Ordered::Leaf(v.into()))
            }
            fn visit_unit<E>(self) -> std::result::Result<Ordered, E> {
                Ok(Ordered::Leaf(Value::Null))
            }
            fn visit_none<E>(self) -> std::result::Result<Ordered, E> {
                Ok(Ordered::Leaf(Value::Null))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Ordered, A::Error> {
                let mut out = Vec::new();
                while let Some(x) = seq.next_element()? {
                    out.push(x);
                }
                Ok(Ordered::Array(out))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> std::result::Result<Ordered, A::Error> {
                let mut out: Vec<(String, Ordered)> = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, Ordered>()? {
                    // A repeated key keeps its first place and its last value, as JSON parsers do.
                    match out.iter_mut().find(|(x, _)| *x == k) {
                        Some(e) => e.1 = v,
                        None => out.push((k, v)),
                    }
                }
                Ok(Ordered::Object(out))
            }
        }
        d.deserialize_any(V)
    }
}

impl From<Ordered> for Value {
    fn from(o: Ordered) -> Value {
        match o {
            Ordered::Leaf(v) => v,
            Ordered::Array(a) => Value::Array(a.into_iter().map(Value::from).collect()),
            Ordered::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, Value::from(v))).collect()),
        }
    }
}

/// Keys of Extended JSON wrappers (`{"$oid": …}`): such an object is one BSON value.
const EXT_KEYS: &[&str] = &[
    "$oid", "$date", "$numberLong", "$numberInt", "$numberDouble", "$numberDecimal", "$binary", "$uuid", "$regularExpression",
    "$timestamp", "$symbol", "$code", "$scope", "$dbPointer", "$minKey", "$maxKey", "$undefined", "$regex", "$options", "$type",
];

/// Ordered JSON as BSON (Extended JSON wrappers read as their values, documents in key order).
pub fn ordered_bson(o: Ordered) -> Result<Bson> {
    Ok(match o {
        Ordered::Object(entries) if !entries.is_empty() && entries.iter().all(|(k, _)| EXT_KEYS.contains(&k.as_str())) => {
            Bson::try_from(Value::from(Ordered::Object(entries))).context("不是有效的 Extended JSON")?
        }
        Ordered::Object(entries) => {
            let mut d = Document::new();
            for (k, v) in entries {
                d.insert(k, ordered_bson(v)?);
            }
            Bson::Document(d)
        }
        Ordered::Array(a) => Bson::Array(a.into_iter().map(ordered_bson).collect::<Result<_>>()?),
        Ordered::Leaf(v) => Bson::try_from(v).context("不是有效的 Extended JSON")?,
    })
}

/// A document as ordered JSON (as `bson_json` writes values, fields in their order).
pub fn ordered_json(b: Bson) -> Ordered {
    match b {
        Bson::Document(d) => Ordered::Object(d.into_iter().map(|(k, v)| (k, ordered_json(v))).collect()),
        Bson::Array(a) => Ordered::Array(a.into_iter().map(ordered_json).collect()),
        other => Ordered::Leaf(bson_json(other)),
    }
}

/// Ordered JSON text (`what` names it in errors).
pub fn parse_ordered(text: &str, what: &str) -> Result<Ordered> {
    serde_json::from_str(text.trim()).with_context(|| format!("{what}不是有效的 JSON"))
}

/// A document from Extended JSON text, its keys in order; empty text is `{}`.
pub fn parse_doc(text: &str) -> Result<Document> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(Document::new());
    }
    match ordered_bson(parse_ordered(t, "")?)? {
        Bson::Document(d) => Ok(d),
        _ => bail!("需要一个 JSON 对象"),
    }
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
    pub docs: Vec<Ordered>,
    pub has_more: bool,
}

/// Most documents one find returns (also what `limit` 0, "all", keeps).
pub const FIND_MAX: u64 = 100_000;

/// A cursor over the request's filter, sort and projection, from `skip`, at most `limit` documents.
async fn cursor(client: &Client, req: &FindRequest, limit: Option<u64>) -> Result<mongodb::Cursor<Document>> {
    let coll = client.database(&req.database).collection::<Document>(&req.collection);
    let mut find = coll.find(parse_doc(&req.filter)?).skip(req.skip);
    if let Some(n) = limit {
        find = find.limit(n as i64);
    }
    let sort = parse_doc(&req.sort)?;
    if !sort.is_empty() {
        find = find.sort(sort);
    }
    let projection = parse_doc(&req.projection)?;
    if !projection.is_empty() {
        find = find.projection(projection);
    }
    Ok(find.await?)
}

pub async fn find(client: &Client, req: &FindRequest) -> Result<Docs> {
    let limit = if req.limit == 0 { FIND_MAX } else { req.limit.min(FIND_MAX) };
    let mut cur = cursor(client, req, Some(limit + 1)).await?;
    let mut docs = Vec::new();
    while let Some(d) = cur.try_next().await? {
        docs.push(ordered_json(Bson::Document(d)));
    }
    let has_more = docs.len() as u64 > limit;
    docs.truncate(limit as usize);
    Ok(Docs { docs, has_more })
}

// ---- export ----

/// Documents read before the export's columns are decided (fields seen only later are left out).
const EXPORT_HEAD: usize = 1000;

/// A BSON value as one export cell: ObjectId as hex, dates as RFC 3339 text, binary as
/// `{"$bin": hex}`, 64-bit integers beyond 2^53 and decimals as text, arrays as JSON text.
pub fn plain(v: &Bson) -> Value {
    match v {
        Bson::Null | Bson::Undefined => Value::Null,
        Bson::String(s) => Value::String(s.clone()),
        Bson::Boolean(b) => Value::Bool(*b),
        Bson::Int32(i) => (*i).into(),
        Bson::Int64(i) if i.unsigned_abs() <= 1 << 53 => (*i).into(),
        Bson::Int64(i) => Value::String(i.to_string()),
        Bson::Double(f) => serde_json::Number::from_f64(*f).map(Value::Number).unwrap_or_else(|| Value::String(f.to_string())),
        Bson::ObjectId(o) => Value::String(o.to_hex()),
        Bson::DateTime(t) => Value::String(t.try_to_rfc3339_string().unwrap_or_else(|_| t.timestamp_millis().to_string())),
        Bson::Binary(b) => serde_json::json!({"$bin": b.bytes.iter().map(|x| format!("{x:02x}")).collect::<String>(), "len": b.bytes.len()}),
        other => match bson_json(other.clone()) {
            Value::Object(o) if o.len() == 1 && o.contains_key("$numberDecimal") => o["$numberDecimal"].clone(),
            j => Value::String(j.to_string()),
        },
    }
}

/// A document's cells: sub-documents flattened to `a.b` fields.
pub fn flat_cells(d: &Document) -> Vec<(String, Bson)> {
    fn walk(d: &Document, prefix: &str, out: &mut Vec<(String, Bson)>) {
        for (k, v) in d {
            let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
            match v {
                Bson::Document(sub) if !sub.is_empty() => walk(sub, &path, out),
                v => out.push((path, v.clone())),
            }
        }
    }
    let mut out = Vec::new();
    walk(d, "", &mut out);
    out
}

/// Export columns of the first documents: time fields first, then `_id`, then the others as seen.
pub fn export_columns(docs: &[Document]) -> Vec<Column> {
    let mut seen: Vec<(String, bool)> = Vec::new();
    for d in docs {
        for (path, v) in flat_cells(d) {
            let time = matches!(v, Bson::DateTime(_));
            match seen.iter_mut().find(|(p, _)| *p == path) {
                Some(e) => e.1 |= time,
                None => seen.push((path, time)),
            }
        }
    }
    let rank = |(p, time): &(String, bool)| if *time { 0 } else if p == "_id" { 1 } else { 2 };
    seen.sort_by_key(rank);
    seen.into_iter().map(|(p, time)| Column::new(&p, if time { "date" } else { "" }, if time { ColKind::Time } else { ColKind::Other })).collect()
}

fn export_row(exp: &mut Exporter, columns: &[Column], d: &Document) -> Result<()> {
    let mut cells: std::collections::HashMap<String, Bson> = flat_cells(d).into_iter().collect();
    let row: Vec<Value> = columns.iter().map(|c| cells.remove(&c.name).map(|v| plain(&v)).unwrap_or(Value::Null)).collect();
    exp.row(columns, &row)
}

/// Writes what the request finds (at most `max_rows`, 0 for all) to `exp`: whole documents
/// for JSON, one row per document with sub-document fields as `a.b` columns otherwise.
pub async fn export(client: &Client, req: &FindRequest, max_rows: u64, token: &CancellationToken, exp: &mut Exporter, progress: &mut (dyn FnMut(u64) + Send)) -> Result<()> {
    let mut cur = cursor(client, req, (max_rows > 0).then_some(max_rows)).await?;
    let whole = exp.whole_documents();
    let mut head: Vec<Document> = Vec::new();
    let mut columns: Option<Vec<Column>> = None;
    loop {
        let next = tokio::select! {
            d = cur.try_next() => d?,
            _ = token.cancelled() => bail!("已取消"),
        };
        let Some(d) = next else { break };
        if whole {
            exp.document(&ordered_json(Bson::Document(d)))?;
        } else if let Some(cols) = &columns {
            export_row(exp, cols, &d)?;
        } else {
            head.push(d);
            if head.len() >= EXPORT_HEAD {
                let cols = export_columns(&head);
                exp.columns(&cols)?;
                for d in head.drain(..) {
                    export_row(exp, &cols, &d)?;
                }
                columns = Some(cols);
            }
        }
        if exp.rows > 0 && exp.rows % 2000 == 0 {
            progress(exp.rows);
        }
    }
    if columns.is_none() && !whole {
        let cols = export_columns(&head);
        exp.columns(&cols)?;
        for d in &head {
            export_row(exp, &cols, d)?;
        }
    }
    Ok(())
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
    let Ordered::Array(stages) = parse_ordered(pipeline, "管道")? else { bail!("管道需要是 JSON 数组") };
    let stages: Vec<Document> = stages
        .into_iter()
        .map(|s| match ordered_bson(s)? {
            Bson::Document(d) => Ok(d),
            _ => bail!("管道的每一步需要是 JSON 对象"),
        })
        .collect::<Result<_>>()?;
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
        docs.push(ordered_json(Bson::Document(d)));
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
    /// Set one field (a dotted path) of the document whose `_id` is `id`; `value` is Extended JSON text.
    Set { id: Value, field: String, value: String },
    /// Set several fields of one document: `set` is Extended JSON text of { "a.b": value, … }.
    Update { id: Value, set: String },
    DropCollection,
}

pub async fn write(client: &Client, db: &str, coll: &str, op: WriteOp) -> Result<Value> {
    let c = client.database(db).collection::<Document>(coll);
    let id = |v: Value| Bson::try_from(v).context("_id 无效");
    // The editor sends the text of the document, so that its fields keep their order.
    let doc_of = |v: Value| match v {
        Value::String(text) => parse_doc(&text),
        v => from_json(v),
    };
    Ok(match op {
        WriteOp::Insert { doc } => {
            let r = c.insert_one(doc_of(doc)?).await?;
            bson_json(r.inserted_id)
        }
        WriteOp::Replace { id: i, doc } => {
            let mut d = doc_of(doc)?;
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
        WriteOp::Set { id: i, field, value } => {
            if field.is_empty() || field == "_id" || field.starts_with("_id.") {
                bail!("不能修改 _id");
            }
            let v = ordered_bson(parse_ordered(&value, "值")?)?;
            let r = c.update_one(doc! {"_id": id(i)?}, doc! {"$set": {field: v}}).await?;
            if r.matched_count != 1 {
                bail!("文档已不存在（可能已被删除）");
            }
            Value::from(r.modified_count)
        }
        WriteOp::Update { id: i, set } => {
            let fields = parse_doc(&set)?;
            if fields.keys().any(|k| k.is_empty() || k == "_id" || k.starts_with("_id.")) {
                bail!("不能修改 _id");
            }
            if fields.is_empty() {
                return Ok(Value::from(0));
            }
            let r = c.update_one(doc! {"_id": id(i)?}, doc! {"$set": fields}).await?;
            if r.matched_count != 1 {
                bail!("文档已不存在（可能已被删除）");
            }
            Value::from(r.modified_count)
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

pub async fn command(client: &Client, db: &str, text: &str, read_only: bool) -> Result<Ordered> {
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
    Ok(ordered_json(Bson::Document(client.database(db).run_command(cmd).await?)))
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

    #[test]
    fn keeps_the_order_of_keys() {
        let d = parse_doc(r#"{"insert": "c", "documents": [{"z": 1, "a": {"$oid": "65a1b2c3d4e5f60718293a4b"}}], "b": {"y": 1, "x": -1}}"#).unwrap();
        assert_eq!(d.keys().collect::<Vec<_>>(), ["insert", "documents", "b"]);
        assert_eq!(d.get_document("b").unwrap().keys().collect::<Vec<_>>(), ["y", "x"]);
        let first = d.get_array("documents").unwrap()[0].as_document().unwrap().clone();
        assert_eq!(first.keys().collect::<Vec<_>>(), ["z", "a"]);
        assert!(matches!(first.get("a"), Some(Bson::ObjectId(_))));
        // Query operators stay documents; date wrappers become dates.
        let q = parse_doc(r#"{"t": {"$gte": {"$date": "2026-11-28T00:00:00Z"}, "$lt": 5}}"#).unwrap();
        let t = q.get_document("t").unwrap();
        assert_eq!(t.keys().collect::<Vec<_>>(), ["$gte", "$lt"]);
        assert!(matches!(t.get("$gte"), Some(Bson::DateTime(_))));
        let out = serde_json::to_string(&ordered_json(Bson::Document(first))).unwrap();
        assert_eq!(out, r#"{"z":1,"a":{"$oid":"65a1b2c3d4e5f60718293a4b"}}"#);
        assert!(parse_doc("[1]").is_err());
        assert!(parse_doc("{bad").is_err());
    }

    #[test]
    fn flattens_documents_for_export() {
        let a = parse_doc(r#"{"_id": {"$oid": "65a1b2c3d4e5f60718293a4b"}, "v": 1.5, "geo": {"lat": 1, "lng": {"$numberLong": "9007199254740993"}}, "tags": ["x"], "at": {"$date": "2026-11-28T10:00:00Z"}}"#).unwrap();
        let b = parse_doc(r#"{"_id": 2, "extra": null, "bin": {"$binary": {"base64": "AQI=", "subType": "00"}}}"#).unwrap();
        let cols: Vec<String> = export_columns(&[a.clone(), b.clone()]).into_iter().map(|c| c.name).collect();
        assert_eq!(cols, ["at", "_id", "v", "geo.lat", "geo.lng", "tags", "extra", "bin"]);
        let cells: std::collections::HashMap<String, Value> = flat_cells(&a).iter().map(|(k, v)| (k.clone(), plain(v))).collect();
        assert_eq!(cells["_id"], "65a1b2c3d4e5f60718293a4b");
        assert_eq!(cells["geo.lng"], "9007199254740993");
        assert_eq!(cells["geo.lat"], 1);
        assert_eq!(cells["tags"], r#"["x"]"#);
        assert!(cells["at"].as_str().unwrap().starts_with("2026-11-28T10:00:00"));
        assert_eq!(plain(b.get("bin").unwrap()), serde_json::json!({"$bin": "0102", "len": 2}));
    }
}
