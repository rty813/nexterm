//! Importing documents into a MongoDB collection: JSON (an array, or documents one after
//! another as mongoexport writes them) and CSV (a column per field, `a.b` headers as
//! sub-documents, values read as numbers / booleans / dates / ObjectIds where they look so).

use std::path::Path;

use anyhow::{bail, Context, Result};
use bson::{Bson, Document};
use mongodb::Client;
use serde::{Deserialize, Serialize};

use super::mongo::{ordered_bson, parse_ordered, Ordered};
use super::transfer::{preview_csv, read_csv, CsvOptions};

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MongoImportOptions {
    #[serde(flatten)]
    pub csv: CsvOptions,
    /// "json", "csv", or empty: from the file's first character.
    #[serde(default)]
    pub format: String,
    /// CSV: the field each column goes to (null or empty skips it); empty list: the headers.
    #[serde(default)]
    pub fields: Vec<Option<String>>,
    /// CSV: numbers, true / false, dates, ObjectIds and JSON text read as such (else all text).
    #[serde(default = "yes")]
    pub infer: bool,
    /// CSV: an empty field is left out ("skip", the default), null ("null") or "" ("text").
    #[serde(default)]
    pub empty: String,
}

fn yes() -> bool {
    true
}

/// What the import dialog shows before importing.
#[derive(Serialize, Debug)]
#[serde(tag = "format", rename_all = "lowercase")]
pub enum ImportPreview {
    Json { total: usize, docs: Vec<Ordered> },
    Csv { delimiter: String, headers: Vec<String>, rows: Vec<Vec<String>>, total: usize },
}

fn read_text(path: &Path) -> Result<String> {
    let raw = std::fs::read(path).with_context(|| format!("无法读取 {}", path.display()))?;
    Ok(crate::importer::decode_text(&raw))
}

fn is_json(text: &str, format: &str) -> bool {
    match format {
        "json" => true,
        "csv" => false,
        _ => matches!(text.trim_start_matches('\u{feff}').trim_start().chars().next(), Some('[' | '{')),
    }
}

/// The documents of a JSON file: one array, or documents one after another (one per line or not).
fn json_docs(text: &str) -> Result<Vec<Ordered>> {
    let t = text.trim_start_matches('\u{feff}').trim();
    if t.starts_with('[') {
        return match parse_ordered(t, "文件")? {
            Ordered::Array(a) => Ok(a),
            _ => bail!("需要 JSON 数组或一个个 JSON 对象"),
        };
    }
    serde_json::Deserializer::from_str(t)
        .into_iter::<Ordered>()
        .enumerate()
        .map(|(i, d)| d.with_context(|| format!("第 {} 个文档的 JSON 格式错误", i + 1)))
        .collect()
}

/// A CSV value as BSON: what it looks like when `infer` is on, else text.
pub fn csv_value(text: &str, field: &str, infer: bool) -> Bson {
    if !infer {
        return Bson::String(text.to_string());
    }
    let t = text.trim();
    if t.eq_ignore_ascii_case("true") {
        return Bson::Boolean(true);
    }
    if t.eq_ignore_ascii_case("false") {
        return Bson::Boolean(false);
    }
    let digits = t.strip_prefix('-').unwrap_or(t);
    // Integers; numbers with a leading zero or more than 15 digits (codes, phone numbers) stay text.
    if !digits.is_empty() && digits.len() <= 15 && digits.bytes().all(|b| b.is_ascii_digit()) && !(digits.len() > 1 && digits.starts_with('0')) {
        if let Ok(n) = t.parse::<i64>() {
            return i32::try_from(n).map(Bson::Int32).unwrap_or(Bson::Int64(n));
        }
    }
    if t.bytes().any(|b| b.is_ascii_digit())
        && t.bytes().all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b))
        && (t.contains('.') || t.contains(['e', 'E']))
        && !digits.starts_with("00")
    {
        if let Ok(f) = t.parse::<f64>() {
            if f.is_finite() {
                return Bson::Double(f);
            }
        }
    }
    let leaf = field.rsplit('.').next().unwrap_or(field).to_ascii_lowercase();
    if t.len() == 24 && t.bytes().all(|b| b.is_ascii_hexdigit()) && leaf.ends_with("id") {
        if let Ok(o) = bson::oid::ObjectId::parse_str(t) {
            return Bson::ObjectId(o);
        }
    }
    if t.len() >= 20 && t.as_bytes()[4] == b'-' && t.as_bytes()[10] == b'T' {
        if let Ok(d) = bson::DateTime::parse_rfc3339_str(t) {
            return Bson::DateTime(d);
        }
    }
    // Arrays and sub-documents exported as JSON text.
    if t.starts_with('[') || t.starts_with('{') {
        if let Ok(b) = parse_ordered(t, "").and_then(ordered_bson) {
            return b;
        }
    }
    Bson::String(text.to_string())
}

/// The type a CSV value was read as (numbers are one type; 0 is text).
fn kind(b: &Bson) -> u8 {
    match b {
        Bson::Int32(_) | Bson::Int64(_) | Bson::Double(_) => 1,
        Bson::Boolean(_) => 2,
        Bson::DateTime(_) => 3,
        Bson::ObjectId(_) => 4,
        Bson::Array(_) | Bson::Document(_) => 5,
        _ => 0,
    }
}

/// Puts `v` at a dotted path (`addr.city`), adding sub-documents; a clash keeps the whole name.
fn insert_path(doc: &mut Document, path: &str, v: Bson) {
    if let Some((head, rest)) = path.split_once('.').filter(|(h, r)| !h.is_empty() && !r.is_empty()) {
        if !doc.contains_key(head) {
            doc.insert(head, Document::new());
        }
        if let Some(Bson::Document(sub)) = doc.get_mut(head) {
            insert_path(sub, rest, v);
            return;
        }
    }
    doc.insert(path, v);
}

/// The documents a file holds, as they will be inserted.
pub fn read_docs(path: &Path, opts: &MongoImportOptions) -> Result<Vec<Document>> {
    let text = read_text(path)?;
    if is_json(&text, &opts.format) {
        return json_docs(&text)?
            .into_iter()
            .enumerate()
            .map(|(i, d)| match ordered_bson(d).with_context(|| format!("第 {} 个文档", i + 1))? {
                Bson::Document(d) => Ok(d),
                _ => bail!("第 {} 项不是 JSON 对象", i + 1),
            })
            .collect();
    }
    let (_, headers, rows) = read_csv(path, &opts.csv)?;
    let fields: Vec<Option<String>> = if opts.fields.is_empty() {
        headers.iter().map(|h| Some(h.trim().to_string())).collect()
    } else {
        opts.fields.clone()
    };
    if !fields.iter().flatten().any(|f| !f.trim().is_empty()) {
        bail!("没有选择要导入的列");
    }
    // A column takes a type only when all its values have it (a phone number column with one
    // leading zero stays text throughout).
    let typed: Vec<bool> = (0..fields.len())
        .map(|i| {
            let f = fields[i].as_deref().unwrap_or("");
            let mut kinds = rows.iter().filter_map(|r| r.get(i)).filter(|v| !v.is_empty()).map(|v| kind(&csv_value(v, f, true)));
            let first = kinds.next();
            opts.infer && first.is_some_and(|k| k != 0) && kinds.all(|k| Some(k) == first)
        })
        .collect();
    Ok(rows
        .iter()
        .map(|row| {
            let mut d = Document::new();
            for (i, f) in fields.iter().enumerate() {
                let Some(f) = f.as_deref().map(str::trim).filter(|f| !f.is_empty()) else { continue };
                let v = row.get(i).map(String::as_str).unwrap_or("");
                let b = if v.is_empty() {
                    match opts.empty.as_str() {
                        "null" => Bson::Null,
                        "text" => Bson::String(String::new()),
                        _ => continue,
                    }
                } else {
                    csv_value(v, f, typed[i])
                };
                insert_path(&mut d, f, b);
            }
            d
        })
        .filter(|d| !d.is_empty())
        .collect())
}

pub fn preview(path: &Path, opts: &MongoImportOptions) -> Result<ImportPreview> {
    let text = read_text(path)?;
    if is_json(&text, &opts.format) {
        let docs = json_docs(&text)?;
        return Ok(ImportPreview::Json { total: docs.len(), docs: docs.into_iter().take(20).collect() });
    }
    let p = preview_csv(path, &opts.csv)?;
    Ok(ImportPreview::Csv { delimiter: p.delimiter, headers: p.headers, rows: p.rows, total: p.total })
}

const BATCH: usize = 1000;

/// Inserts `docs`, `BATCH` at a time; stops at the first batch that fails. Returns the documents inserted.
pub async fn insert(client: &Client, db: &str, coll: &str, docs: Vec<Document>, mut progress: impl FnMut(u64)) -> Result<u64> {
    if docs.is_empty() {
        bail!("文件里没有文档");
    }
    let c = client.database(db).collection::<Document>(coll);
    let mut done = 0u64;
    for (b, batch) in docs.chunks(BATCH).enumerate() {
        c.insert_many(batch.to_vec()).await.with_context(|| {
            format!("导入第 {}–{} 个文档时出错（之前的 {done} 个已导入，这一批中出错之前的也已写入）", b * BATCH + 1, b * BATCH + batch.len())
        })?;
        done += batch.len() as u64;
        progress(done);
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_values_read_as_what_they_look_like() {
        assert_eq!(csv_value("42", "n", true), Bson::Int32(42));
        assert_eq!(csv_value("9007199254740993", "n", true), Bson::String("9007199254740993".into()));
        assert_eq!(csv_value("5000000000", "n", true), Bson::Int64(5_000_000_000));
        assert_eq!(csv_value("007", "code", true), Bson::String("007".into()));
        assert_eq!(csv_value("-1.5", "x", true), Bson::Double(-1.5));
        assert_eq!(csv_value("TRUE", "b", true), Bson::Boolean(true));
        assert!(matches!(csv_value("6b0c3f87f8875edd3172a9dd", "_id", true), Bson::ObjectId(_)));
        assert!(matches!(csv_value("6b0c3f87f8875edd3172a9dd", "name", true), Bson::String(_)));
        assert!(matches!(csv_value("2026-11-01T08:00:00Z", "ts", true), Bson::DateTime(_)));
        assert!(matches!(csv_value(r#"["a", 1]"#, "tags", true), Bson::Array(_)));
        assert_eq!(csv_value("42", "n", false), Bson::String("42".into()));
        assert_eq!(csv_value("1.2.3", "v", true), Bson::String("1.2.3".into()));
    }

    #[test]
    fn reads_json_and_csv_files() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.json");
        std::fs::write(&p, "{\"b\": 1, \"a\": {\"$oid\": \"6b0c3f87f8875edd3172a9dd\"}}\n{\"b\": 2}\n").unwrap();
        let opts = MongoImportOptions { csv: CsvOptions { delimiter: String::new(), header: true }, format: String::new(), fields: vec![], infer: true, empty: String::new() };
        let docs = read_docs(&p, &opts).unwrap();
        assert_eq!(docs.len(), 2);
        assert_eq!(docs[0].keys().collect::<Vec<_>>(), vec!["b", "a"]);
        assert!(matches!(docs[0].get("a"), Some(Bson::ObjectId(_))));
        std::fs::write(&p, "[{\"x\": 1}, {\"x\": 2}, {\"x\": 3}]").unwrap();
        assert_eq!(read_docs(&p, &opts).unwrap().len(), 3);

        let c = dir.path().join("a.csv");
        std::fs::write(&c, "phone,n\n013800138000,1\n13900139000,2.5\n").unwrap();
        let docs = read_docs(&c, &opts).unwrap();
        assert_eq!(docs[1].get("phone"), Some(&Bson::String("13900139000".into())));
        assert_eq!(docs[1].get("n"), Some(&Bson::Double(2.5)));
        std::fs::write(&c, "name,age,addr.city,addr.zip,note\n张三,31,上海,200000,\n李四,,北京,,x\n").unwrap();
        let docs = read_docs(&c, &opts).unwrap();
        assert_eq!(docs[0].get_i32("age").unwrap(), 31);
        assert_eq!(docs[0].get_document("addr").unwrap().get_str("city").unwrap(), "上海");
        assert!(!docs[0].contains_key("note"));
        assert!(!docs[1].contains_key("age"));
        let skip_note = MongoImportOptions { fields: vec![Some("name".into()), None, None, None, Some("remark".into())], empty: "null".into(), ..opts.clone() };
        let docs = read_docs(&c, &skip_note).unwrap();
        assert_eq!(docs[0].keys().collect::<Vec<_>>(), vec!["name", "remark"]);
        assert_eq!(docs[0].get("remark"), Some(&Bson::Null));
        assert!(matches!(preview(&c, &opts).unwrap(), ImportPreview::Csv { total: 2, .. }));
    }
}
