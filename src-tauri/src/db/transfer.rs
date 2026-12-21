//! Export (CSV, JSON, Excel, INSERT statements), CSV import and running `.sql` files.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::config::Engine;
use super::dialect::{self, literal};
use super::edit::{self, ROWID};
use super::model::{Column, RowEdit, TableRef};
use super::sql::SqlConn;
use super::sqltext;
use super::value::Param;

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Csv,
    Tsv,
    Json,
    Xlsx,
    Sql,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ExportOptions {
    pub format: Format,
    /// CSV: a UTF-8 BOM, so that Excel reads the encoding right.
    #[serde(default)]
    pub bom: bool,
    #[serde(default = "yes")]
    pub header: bool,
    /// Text written for NULL in CSV.
    #[serde(default)]
    pub null_text: String,
    /// The table name in INSERT statements.
    #[serde(default)]
    pub table_name: String,
    /// At most this many rows (0: all of them).
    #[serde(default)]
    pub max_rows: u64,
}

/// Rows to read in the next page of a table export: `page`, fewer near `max_rows`, 0 when done.
pub fn next_page(done: u64, max_rows: u64, page: u64) -> u64 {
    if max_rows == 0 {
        page
    } else {
        max_rows.saturating_sub(done).min(page)
    }
}

fn yes() -> bool {
    true
}

/// Text of a cell for CSV and Excel.
pub fn cell_text(v: &Value, null_text: &str) -> String {
    match v {
        Value::Null => null_text.to_string(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Object(o) => match (o.get("$bin").and_then(Value::as_str), o.get("$text").and_then(Value::as_str)) {
            (Some(h), _) => format!("0x{h}"),
            (_, Some(t)) => t.to_string(),
            _ => v.to_string(),
        },
        Value::Array(_) => v.to_string(),
    }
}

/// A cell for JSON export: binary as "0x…" text, cut text as its text.
fn json_cell(v: &Value) -> Value {
    match v {
        Value::Object(_) => Value::String(cell_text(v, "")),
        v => v.clone(),
    }
}

const XLSX_MAX_ROWS: u32 = 1_048_576;
const XLSX_MAX_TEXT: usize = 32_767;

enum Sink {
    Csv(csv::Writer<BufWriter<File>>),
    Json { out: BufWriter<File>, first: bool },
    Sql { out: BufWriter<File> },
    Xlsx { book: Box<rust_xlsxwriter::Workbook>, row: u32, sheets: u32 },
}

/// Writes rows to `<path>.part`, renamed to `path` by [`Exporter::finish`].
pub struct Exporter {
    sink: Sink,
    opts: ExportOptions,
    engine: Engine,
    columns: Vec<Column>,
    path: PathBuf,
    part: PathBuf,
    pub rows: u64,
}

impl Exporter {
    pub fn new(path: &Path, opts: ExportOptions, engine: Engine) -> Result<Self> {
        let part = PathBuf::from(format!("{}.part", path.display()));
        let open = || -> Result<BufWriter<File>> {
            Ok(BufWriter::with_capacity(1 << 16, File::create(&part).with_context(|| format!("无法写入 {}", path.display()))?))
        };
        let sink = match opts.format {
            Format::Csv | Format::Tsv => {
                let mut out = open()?;
                if opts.bom {
                    out.write_all(b"\xEF\xBB\xBF")?;
                }
                let delim = if opts.format == Format::Tsv { b'\t' } else { b',' };
                Sink::Csv(csv::WriterBuilder::new().delimiter(delim).from_writer(out))
            }
            Format::Json => {
                let mut out = open()?;
                out.write_all(b"[")?;
                Sink::Json { out, first: true }
            }
            Format::Sql => Sink::Sql { out: open()? },
            Format::Xlsx => Sink::Xlsx { book: Box::new(rust_xlsxwriter::Workbook::new()), row: 0, sheets: 0 },
        };
        Ok(Self { sink, opts, engine, columns: Vec::new(), path: path.to_path_buf(), part, rows: 0 })
    }

    /// JSON keeps documents whole (MongoDB); the other formats need columns.
    pub fn whole_documents(&self) -> bool {
        self.opts.format == Format::Json
    }

    /// One whole document (JSON export only).
    pub fn document(&mut self, doc: &impl serde::Serialize) -> Result<()> {
        let Sink::Json { out, first } = &mut self.sink else { anyhow::bail!("只有 JSON 能写入整个文档") };
        out.write_all(if *first { b"\n  " } else { b",\n  " })?;
        serde_json::to_writer(&mut *out, doc)?;
        *first = false;
        self.rows += 1;
        Ok(())
    }

    pub fn columns(&mut self, columns: &[Column]) -> Result<()> {
        if !self.columns.is_empty() {
            return Ok(());
        }
        self.columns = columns.iter().filter(|c| c.name != ROWID).cloned().collect();
        if let Sink::Csv(w) = &mut self.sink {
            if self.opts.header {
                w.write_record(self.columns.iter().map(|c| c.name.as_str()))?;
            }
        }
        Ok(())
    }

    fn xlsx_sheet(book: &mut rust_xlsxwriter::Workbook, sheets: &mut u32, columns: &[Column], header: bool) -> Result<u32> {
        *sheets += 1;
        let sheet = book.add_worksheet_with_constant_memory()?;
        sheet.set_name(format!("Sheet{sheets}"))?;
        if header {
            let bold = rust_xlsxwriter::Format::new().set_bold();
            for (i, c) in columns.iter().enumerate() {
                sheet.write_string_with_format(0, i as u16, &c.name, &bold)?;
            }
            Ok(1)
        } else {
            Ok(0)
        }
    }

    pub fn row(&mut self, all: &[Column], row: &[Value]) -> Result<()> {
        let cells: Vec<&Value> = all.iter().zip(row).filter(|(c, _)| c.name != ROWID).map(|(_, v)| v).collect();
        match &mut self.sink {
            Sink::Csv(w) => w.write_record(cells.iter().map(|v| cell_text(v, &self.opts.null_text)))?,
            Sink::Json { out, first } => {
                let obj: serde_json::Map<String, Value> = self.columns.iter().zip(&cells).map(|(c, v)| (c.name.clone(), json_cell(v))).collect();
                out.write_all(if *first { b"\n  " } else { b",\n  " })?;
                serde_json::to_writer(&mut *out, &obj)?;
                *first = false;
            }
            Sink::Sql { out } => {
                if cells.iter().any(|v| v.get("cut").and_then(Value::as_bool) == Some(true)) {
                    bail!("tools:truncated");
                }
                let name = if self.opts.table_name.trim().is_empty() { "exported".to_string() } else { self.opts.table_name.trim().to_string() };
                let cols = self.columns.iter().map(|c| dialect::ident(self.engine, &c.name)).collect::<Vec<_>>().join(", ");
                let vals = cells
                    .iter()
                    .map(|v| Param::from_cell(v).map(|p| literal(self.engine, &p)).unwrap_or_else(|_| literal(self.engine, &Param::Text(cell_text(v, "")))))
                    .collect::<Vec<_>>()
                    .join(", ");
                writeln!(out, "INSERT INTO {name} ({cols}) VALUES ({vals});")?;
            }
            Sink::Xlsx { book, row: r, sheets } => {
                if *sheets == 0 || *r >= XLSX_MAX_ROWS {
                    *r = Self::xlsx_sheet(book, sheets, &self.columns, self.opts.header)?;
                }
                let idx = (*sheets - 1) as usize;
                let sheet = book.worksheet_from_index(idx)?;
                for (i, v) in cells.iter().enumerate() {
                    let col = i as u16;
                    match v {
                        Value::Null => {}
                        Value::Bool(b) => {
                            sheet.write_boolean(*r, col, *b)?;
                        }
                        Value::Number(n) => match n.as_f64() {
                            Some(f) => {
                                sheet.write_number(*r, col, f)?;
                            }
                            None => {
                                sheet.write_string(*r, col, n.to_string())?;
                            }
                        },
                        v => {
                            let mut s = cell_text(v, "");
                            if s.len() > XLSX_MAX_TEXT {
                                let mut end = XLSX_MAX_TEXT;
                                while !s.is_char_boundary(end) {
                                    end -= 1;
                                }
                                s.truncate(end);
                            }
                            sheet.write_string(*r, col, s)?;
                        }
                    }
                }
                *r += 1;
            }
        }
        self.rows += 1;
        Ok(())
    }

    pub fn finish(self) -> Result<u64> {
        match self.sink {
            Sink::Csv(mut w) => w.flush()?,
            Sink::Json { mut out, first } => {
                out.write_all(if first { b"]\n" } else { b"\n]\n" })?;
                out.flush()?;
            }
            Sink::Sql { mut out } => out.flush()?,
            Sink::Xlsx { mut book, sheets, .. } => {
                if sheets == 0 {
                    let mut s = 0;
                    Self::xlsx_sheet(&mut book, &mut s, &self.columns, self.opts.header)?;
                }
                book.save(&self.part)?;
            }
        }
        if self.path.exists() {
            std::fs::remove_file(&self.path).with_context(|| format!("无法替换 {}（可能被其他程序打开）", self.path.display()))?;
        }
        std::fs::rename(&self.part, &self.path)?;
        Ok(self.rows)
    }

    /// Remove the partial file after a failure.
    pub fn abandon(self) {
        let part = self.part.clone();
        drop(self);
        let _ = std::fs::remove_file(part);
    }
}

// ---- CSV import ----

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CsvOptions {
    /// Empty: guess from the first line (`,` `;` tab `|`).
    #[serde(default)]
    pub delimiter: String,
    #[serde(default = "yes")]
    pub header: bool,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CsvPreview {
    pub delimiter: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// Data rows in the file.
    pub total: usize,
}

fn guess_delimiter(text: &str) -> u8 {
    let first = text.lines().next().unwrap_or("");
    [b',', b'\t', b';', b'|']
        .into_iter()
        .max_by_key(|d| first.bytes().filter(|c| c == d).count())
        .filter(|d| first.as_bytes().contains(d))
        .unwrap_or(b',')
}

pub(crate) fn read_csv(path: &Path, opts: &CsvOptions) -> Result<(u8, Vec<String>, Vec<Vec<String>>)> {
    let raw = std::fs::read(path).with_context(|| format!("无法读取 {}", path.display()))?;
    let text = crate::importer::decode_text(&raw);
    let delim = match opts.delimiter.as_str() {
        "" => guess_delimiter(&text),
        "\\t" | "tab" => b'\t',
        d => *d.as_bytes().first().unwrap_or(&b','),
    };
    let mut r = csv::ReaderBuilder::new().delimiter(delim).has_headers(false).flexible(true).from_reader(text.as_bytes());
    let mut rows: Vec<Vec<String>> = Vec::new();
    for rec in r.records() {
        rows.push(rec?.iter().map(str::to_string).collect());
    }
    let headers = if opts.header && !rows.is_empty() {
        rows.remove(0)
    } else {
        (1..=rows.iter().map(Vec::len).max().unwrap_or(0)).map(|i| format!("column{i}")).collect()
    };
    Ok((delim, headers, rows))
}

pub fn preview_csv(path: &Path, opts: &CsvOptions) -> Result<CsvPreview> {
    let (delim, headers, rows) = read_csv(path, opts)?;
    let total = rows.len();
    Ok(CsvPreview {
        delimiter: if delim == b'\t' { "\\t".into() } else { (delim as char).to_string() },
        headers,
        rows: rows.into_iter().take(20).collect(),
        total,
    })
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ImportOptions {
    #[serde(flatten)]
    pub csv: CsvOptions,
    /// For each CSV column: the table column it goes to, or null to skip it.
    pub mapping: Vec<Option<String>>,
    /// Empty fields become NULL (else empty text).
    #[serde(default)]
    pub empty_null: bool,
}

const BATCH: usize = 500;

/// Insert the CSV's rows into `table`, `BATCH` rows per transaction. Stops at the first row
/// that fails (its batch is rolled back; earlier batches stay). Returns the rows inserted.
pub async fn import_csv(
    conn: &mut SqlConn,
    engine: Engine,
    table: &TableRef,
    types: &HashMap<String, String>,
    path: &Path,
    opts: &ImportOptions,
    mut progress: impl FnMut(u64),
) -> Result<u64> {
    if !engine.editable("") {
        bail!("这种数据库不支持导入");
    }
    let (_, _, rows) = read_csv(path, &opts.csv)?;
    if !opts.mapping.iter().any(Option::is_some) {
        bail!("没有选择要导入的列");
    }
    let mut done = 0u64;
    for (b, batch) in rows.chunks(BATCH).enumerate() {
        let edits: Vec<RowEdit> = batch
            .iter()
            .map(|row| {
                let values = opts
                    .mapping
                    .iter()
                    .enumerate()
                    .filter_map(|(i, col)| {
                        let col = col.as_ref()?;
                        let v = row.get(i).map(String::as_str).unwrap_or("");
                        Some((col.clone(), if v.is_empty() && opts.empty_null { Value::Null } else { Value::String(v.to_string()) }))
                    })
                    .collect();
                RowEdit::Insert { values }
            })
            .collect();
        let planned = edit::plan(engine, table, types, &edits)?;
        edit::apply(conn, engine, &planned)
            .await
            .with_context(|| format!("导入第 {}–{} 行时出错，已导入 {done} 行", b * BATCH + 1, b * BATCH + batch.len()))?;
        done += batch.len() as u64;
        progress(done);
    }
    Ok(done)
}

/// A `.sql` file, split into statements.
pub fn read_script(path: &Path, engine: Engine) -> Result<(String, Vec<sqltext::Stmt>)> {
    let raw = std::fs::read(path).with_context(|| format!("无法读取 {}", path.display()))?;
    let text = crate::importer::decode_text(&raw);
    let stmts = sqltext::split(&text, engine);
    Ok((text, stmts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::model::ColKind;
    use serde_json::json;

    fn cols() -> Vec<Column> {
        vec![Column::new("__rowid__", "", ColKind::Number), Column::new("id", "int", ColKind::Number), Column::new("name", "text", ColKind::Text)]
    }

    fn export(format: Format) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out");
        let opts = ExportOptions { format, bom: false, header: true, null_text: "NULL".into(), table_name: "t".into(), max_rows: 0 };
        let mut e = Exporter::new(&path, opts, Engine::Mysql).unwrap();
        e.columns(&cols()).unwrap();
        e.row(&cols(), &[json!(1), json!(1), json!("a,\"b\"")]).unwrap();
        e.row(&cols(), &[json!(2), json!(2), json!(null)]).unwrap();
        assert_eq!(e.finish().unwrap(), 2);
        std::fs::read_to_string(&path).unwrap()
    }

    #[test]
    fn pages_up_to_the_row_limit() {
        assert_eq!(next_page(0, 0, 5000), 5000);
        assert_eq!(next_page(10_000, 0, 5000), 5000);
        assert_eq!(next_page(0, 1200, 5000), 1200);
        assert_eq!(next_page(5000, 7000, 5000), 2000);
        assert_eq!(next_page(7000, 7000, 5000), 0);
    }

    #[test]
    fn exports_text_formats() {
        assert_eq!(export(Format::Csv), "id,name\n1,\"a,\"\"b\"\"\"\n2,NULL\n");
        let json: Value = serde_json::from_str(&export(Format::Json)).unwrap();
        assert_eq!(json, json!([{"id": 1, "name": "a,\"b\""}, {"id": 2, "name": null}]));
        assert_eq!(export(Format::Sql), "INSERT INTO t (`id`, `name`) VALUES (1, 'a,\"b\"');\nINSERT INTO t (`id`, `name`) VALUES (2, NULL);\n");
        assert_eq!(cell_text(&json!({"$bin": "0a", "len": 1}), ""), "0x0a");
    }

    #[test]
    fn sql_export_refuses_truncated_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.sql");
        std::fs::write(&path,"existing").unwrap();
        let opts = ExportOptions { format: Format::Sql, bom: false, header: true, null_text: String::new(), table_name: "t".into(), max_rows: 0 };
        let mut e = Exporter::new(&path,opts,Engine::Sqlite).unwrap();
        e.columns(&cols()).unwrap();
        assert!(e.row(&cols(), &[json!(1),json!(2),json!({"$bin":"ff","cut":true})]).is_err());
        e.abandon();
        assert_eq!(std::fs::read_to_string(&path).unwrap(),"existing");
    }

    #[test]
    fn exports_excel() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.xlsx");
        let opts = ExportOptions { format: Format::Xlsx, bom: false, header: true, null_text: String::new(), table_name: String::new(), max_rows: 0 };
        let mut e = Exporter::new(&path, opts, Engine::Mysql).unwrap();
        e.columns(&cols()).unwrap();
        e.row(&cols(), &[json!(1), json!(1), json!("a")]).unwrap();
        e.finish().unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(b"PK"));
    }

    #[tokio::test]
    async fn imports_csv() {
        let dir = tempfile::tempdir().unwrap();
        let csv = dir.path().join("in.csv");
        std::fs::write(&csv, "\u{feff}name;id\n\"a;b\";1\n;2\n").unwrap();
        let o = CsvOptions { delimiter: String::new(), header: true };
        let p = preview_csv(&csv, &o).unwrap();
        assert_eq!((p.delimiter.as_str(), p.headers.clone(), p.total), (";", vec!["name".to_string(), "id".to_string()], 2));
        let db = crate::db::sqlite::tests::opts(&dir.path().join("i.db"), true);
        let mut conn = SqlConn::Sqlite(crate::db::sqlite::open(&db).await.unwrap());
        conn.run("create table t (id integer primary key, name text)", 0).await.unwrap();
        let t = TableRef { database: "main".into(), schema: String::new(), name: "t".into(), kind: String::new() };
        let opts = ImportOptions { csv: o, mapping: vec![Some("name".into()), Some("id".into())], empty_null: true };
        let n = import_csv(&mut conn, Engine::Sqlite, &t, &HashMap::new(), &csv, &opts, |_| {}).await.unwrap();
        assert_eq!(n, 2);
        let rows = conn.query("select name is null, name from t order by id").await.unwrap();
        assert_eq!(rows.rows[0][1], json!("a;b"));
        assert_eq!(rows.rows[1][0], json!(1));
    }
}
