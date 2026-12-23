//! Splitting SQL scripts into statements and telling what a statement does.
//!
//! Pure text functions, shared by the editor (`db_split_sql`), `.sql` files and read-only
//! checks. Quotes, comments, PostgreSQL `$tag$` bodies, MySQL `DELIMITER` lines, SQLite
//! trigger bodies and SQL Server `GO` batches are understood.

use serde::Serialize;

use super::config::Engine;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tok {
    Word,
    /// A string or quoted identifier.
    Quoted,
    Comment,
    Punct(u8),
    Space,
}

pub(super) struct Lexer<'a> {
    s: &'a [u8],
    i: usize,
    engine: Engine,
}

impl<'a> Lexer<'a> {
    pub(super) fn new(s: &'a str, engine: Engine) -> Self {
        Self { s: s.as_bytes(), i: 0, engine }
    }

    fn peek(&self, k: usize) -> u8 {
        self.s.get(self.i + k).copied().unwrap_or(0)
    }

    /// The token at the current position: (kind, start, end).
    pub(super) fn next(&mut self) -> Option<(Tok, usize, usize)> {
        let start = self.i;
        let c = *self.s.get(self.i)?;
        let mysql = self.engine == Engine::Mysql;
        let kind = match c {
            b'-' if self.peek(1) == b'-' => {
                self.to_eol();
                Tok::Comment
            }
            b'#' if mysql => {
                self.to_eol();
                Tok::Comment
            }
            b'/' if self.peek(1) == b'*' => {
                self.i += 2;
                while self.i < self.s.len() && !(self.s[self.i] == b'*' && self.peek(1) == b'/') {
                    self.i += 1;
                }
                self.i = (self.i + 2).min(self.s.len());
                Tok::Comment
            }
            b'\'' => {
                self.quoted(b'\'', mysql || self.engine == Engine::Clickhouse);
                Tok::Quoted
            }
            b'"' => {
                self.quoted(b'"', mysql);
                Tok::Quoted
            }
            b'`' => {
                self.quoted(b'`', false);
                Tok::Quoted
            }
            b'[' if matches!(self.engine, Engine::Sqlserver | Engine::Sqlite) => {
                self.i += 1;
                while self.i < self.s.len() && self.s[self.i] != b']' {
                    self.i += 1;
                }
                self.i = (self.i + 1).min(self.s.len());
                Tok::Quoted
            }
            b'$' if self.engine == Engine::Postgres && self.dollar() => Tok::Quoted,
            c if c.is_ascii_whitespace() => {
                while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
                    self.i += 1;
                }
                Tok::Space
            }
            c if c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 => {
                while self.i < self.s.len() && {
                    let c = self.s[self.i];
                    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
                } {
                    self.i += 1;
                }
                Tok::Word
            }
            c => {
                self.i += 1;
                Tok::Punct(c)
            }
        };
        Some((kind, start, self.i))
    }

    fn to_eol(&mut self) {
        while self.i < self.s.len() && self.s[self.i] != b'\n' {
            self.i += 1;
        }
    }

    /// A quoted run; a doubled quote is part of it, and with `backslash` so is `\x`.
    fn quoted(&mut self, q: u8, backslash: bool) {
        self.i += 1;
        while self.i < self.s.len() {
            let c = self.s[self.i];
            if backslash && c == b'\\' {
                self.i += 2;
                continue;
            }
            self.i += 1;
            if c == q {
                if self.s.get(self.i) == Some(&q) {
                    self.i += 1;
                } else {
                    return;
                }
            }
        }
        self.i = self.s.len();
    }

    /// `$tag$ ... $tag$`. False (nothing consumed) when this `$` does not open one.
    fn dollar(&mut self) -> bool {
        let rest = &self.s[self.i + 1..];
        let Some(len) = rest.iter().position(|&c| c == b'$') else { return false };
        let tag = &rest[..len];
        if !tag.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_') || tag.first().is_some_and(u8::is_ascii_digit) {
            return false;
        }
        let open = len + 2;
        let delim = &self.s[self.i..self.i + open];
        let body = self.i + open;
        match self.s[body..].windows(open).position(|w| w == delim) {
            Some(p) => self.i = body + p + open,
            None => self.i = self.s.len(),
        }
        true
    }
}

/// A statement of a script; `start..end` are byte offsets of its text (trimmed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stmt {
    pub start: usize,
    pub end: usize,
}

impl Stmt {
    pub fn text<'a>(&self, sql: &'a str) -> &'a str {
        &sql[self.start..self.end]
    }
}

/// Split a script into statements. Empty and comment-only statements are left out.
pub fn split(sql: &str, engine: Engine) -> Vec<Stmt> {
    if engine == Engine::Sqlserver {
        return split_batches(sql);
    }
    let mut out = Vec::new();
    let mut delim: Vec<u8> = b";".to_vec();
    let mut lx = Lexer::new(sql, engine);
    let mut stmt_start = 0;
    let mut line_start = true;
    // SQLite trigger bodies: `;` inside BEGIN ... END does not end the statement.
    let mut words: Vec<String> = Vec::new();
    let mut in_trigger_body = false;
    while lx.i < sql.len() {
        if engine == Engine::Mysql && line_start {
            if let Some((new, next)) = delimiter_line(sql, lx.i) {
                push(&mut out, sql, stmt_start, lx.i, engine);
                delim = new.into_bytes();
                lx.i = next;
                stmt_start = next;
                continue;
            }
        }
        if delim != b";" && sql.as_bytes()[lx.i..].starts_with(&delim) {
            push(&mut out, sql, stmt_start, lx.i, engine);
            lx.i += delim.len();
            stmt_start = lx.i;
            line_start = false;
            continue;
        }
        let Some((tok, s, e)) = lx.next() else { break };
        line_start = match tok {
            Tok::Space => sql[s..e].contains('\n'),
            Tok::Comment => sql[s..e].starts_with("--") || sql[s..e].starts_with('#'),
            _ => false,
        };
        match tok {
            Tok::Word if engine == Engine::Sqlite => {
                let w = sql[s..e].to_ascii_uppercase();
                if words.len() < 4 {
                    words.push(w.clone());
                }
                let trigger = words.first().is_some_and(|f| f == "CREATE") && words.iter().take(4).any(|w| w == "TRIGGER");
                if trigger && w == "BEGIN" {
                    in_trigger_body = true;
                } else if in_trigger_body && w == "END" {
                    in_trigger_body = false;
                }
            }
            Tok::Punct(b';') if delim == b";" && !in_trigger_body => {
                push(&mut out, sql, stmt_start, s, engine);
                stmt_start = e;
                words.clear();
            }
            _ => {}
        }
    }
    push(&mut out, sql, stmt_start, sql.len(), engine);
    out
}

/// `DELIMITER x` at `at` (a line start): the new delimiter and where the next line starts.
fn delimiter_line(sql: &str, at: usize) -> Option<(String, usize)> {
    let rest = &sql[at..];
    let line_end = rest.find('\n').map(|n| at + n + 1).unwrap_or(sql.len());
    let line = sql[at..line_end].trim();
    let mut parts = line.split_whitespace();
    if !parts.next()?.eq_ignore_ascii_case("delimiter") {
        return None;
    }
    let d = parts.next()?.to_string();
    Some((d, line_end))
}

/// SQL Server: batches separated by lines holding only `GO` (as SSMS and sqlcmd do).
fn split_batches(sql: &str) -> Vec<Stmt> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut lx = Lexer::new(sql, Engine::Sqlserver);
    let mut line_start = 0;
    let mut only_go = true;
    let mut seen_go = false;
    while let Some((tok, s, e)) = lx.next() {
        match tok {
            Tok::Space => {
                for (k, ch) in sql[s..e].char_indices() {
                    if ch == '\n' {
                        if only_go && seen_go {
                            push(&mut out, sql, start, line_start, Engine::Sqlserver);
                            start = s + k + 1;
                        }
                        line_start = s + k + 1;
                        only_go = true;
                        seen_go = false;
                    }
                }
            }
            Tok::Word if only_go && !seen_go && sql[s..e].eq_ignore_ascii_case("go") => seen_go = true,
            Tok::Comment if sql[s..e].starts_with("--") => {}
            _ => only_go = false,
        }
    }
    if only_go && seen_go {
        push(&mut out, sql, start, line_start, Engine::Sqlserver);
    } else {
        push(&mut out, sql, start, sql.len(), Engine::Sqlserver);
    }
    out
}

fn push(out: &mut Vec<Stmt>, sql: &str, start: usize, end: usize, engine: Engine) {
    let text = &sql[start..end];
    let lead = text.len() - text.trim_start().len();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    // Comment-only text is not a statement.
    let mut lx = Lexer::new(trimmed, engine);
    let mut meaningful = false;
    while let Some((tok, _, _)) = lx.next() {
        if !matches!(tok, Tok::Comment | Tok::Space) {
            meaningful = true;
            break;
        }
    }
    if meaningful {
        out.push(Stmt { start: start + lead, end: start + lead + trimmed.len() });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    /// Reads and returns rows.
    Query,
    /// Changes rows.
    Write,
    /// Changes the schema, users or the server.
    Ddl,
    /// BEGIN / COMMIT / ROLLBACK ...
    Tx,
    /// USE / SET
    Session,
    Other,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub kind: Kind,
    /// "drop" | "truncate" | "noWhere": confirm before running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub risk: Option<&'static str>,
    /// For `Tx`: "begin" | "commit" | "rollback".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tx: Option<&'static str>,
}

/// What a statement does, from its keywords outside strings and comments.
pub fn classify(stmt: &str, engine: Engine) -> Info {
    let mut lx = Lexer::new(stmt, engine);
    let mut words: Vec<String> = Vec::new();
    let mut depth = 0i32;
    let mut has_where = false;
    let mut has_eq = false;
    // A data-changing keyword anywhere (WITH ... AS (DELETE ...) SELECT).
    let mut writes = false;
    while let Some((tok, s, e)) = lx.next() {
        match tok {
            Tok::Punct(b'(') => depth += 1,
            Tok::Punct(b')') => depth -= 1,
            Tok::Punct(b'=') => has_eq = true,
            Tok::Word => {
                let w = stmt[s..e].to_ascii_uppercase();
                if matches!(w.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE") {
                    writes = true;
                }
                if depth <= 0 {
                    if w == "WHERE" {
                        has_where = true;
                    }
                    if words.len() < 8 {
                        words.push(w);
                    }
                }
            }
            _ => {}
        }
    }
    let first = words.first().map(String::as_str).unwrap_or("");
    let second = words.get(1).map(String::as_str).unwrap_or("");
    let mut info = Info { kind: Kind::Other, risk: None, tx: None };
    info.kind = match first {
        "SELECT" | "WITH" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "VALUES" | "TABLE" | "HELP" => Kind::Query,
        "PRAGMA" if !has_eq => Kind::Query,
        "PRAGMA" => Kind::Write,
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "REPLACE" | "UPSERT" | "COPY" | "CALL" | "EXEC" | "EXECUTE" | "DO"
        | "LOAD" | "LOCK" | "HANDLER" | "BULK" => Kind::Write,
        "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" | "GRANT" | "REVOKE" | "COMMENT" | "VACUUM" | "REINDEX"
        | "CLUSTER" | "OPTIMIZE" | "ANALYZE" | "ATTACH" | "DETACH" | "KILL" | "SHUTDOWN" | "SYSTEM" | "REFRESH"
        | "DBCC" | "BACKUP" | "RESTORE" | "FLUSH" | "RESET" | "PURGE" | "INSTALL" | "UNINSTALL" | "DENY" => Kind::Ddl,
        "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "END" | "ABORT" => Kind::Tx,
        "USE" | "SET" => Kind::Session,
        _ => Kind::Other,
    };
    // SQL Server batches and T-SQL `BEGIN TRY` blocks are not transaction statements.
    if info.kind == Kind::Tx && first == "BEGIN" && !matches!(second, "" | "TRANSACTION" | "TRAN" | "WORK" | "DEFERRED" | "IMMEDIATE" | "EXCLUSIVE" | "ISOLATION" | "READ") {
        info.kind = Kind::Other;
    }
    if info.kind == Kind::Tx {
        info.tx = match first {
            "BEGIN" | "START" => Some("begin"),
            "COMMIT" | "END" => Some("commit"),
            "ROLLBACK" | "ABORT" if second != "TO" => Some("rollback"),
            _ => None,
        };
    }
    if info.kind == Kind::Query && first == "WITH" && writes {
        info.kind = Kind::Write;
    }
    info.risk = match first {
        "DROP" => Some("drop"),
        "TRUNCATE" => Some("truncate"),
        "DELETE" | "UPDATE" if !has_where => Some("noWhere"),
        _ => None,
    };
    info
}

/// Whether a statement may run on a read-only connection.
pub fn allowed_read_only(info: &Info) -> bool {
    matches!(info.kind, Kind::Query | Kind::Tx | Kind::Session)
}

/// Byte offset → UTF-16 offset (the editor's positions).
pub fn utf16_offset(s: &str, byte: usize) -> usize {
    s[..byte].encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(sql: &str, engine: Engine) -> Vec<&str> {
        split(sql, engine).iter().map(|s| &sql[s.start..s.end]).collect::<Vec<_>>()
    }

    #[test]
    fn splits_on_semicolons_outside_quotes_and_comments() {
        let sql = "select 'a;b', \"c;d\" -- x;y\n from t;\n/* ; */ insert into t values (1);  ;\n-- only a comment\n";
        // A comment before a statement stays with it.
        assert_eq!(texts(sql, Engine::Postgres), vec!["select 'a;b', \"c;d\" -- x;y\n from t", "/* ; */ insert into t values (1)"]);
        assert_eq!(texts("select 'it''s;'; select 2", Engine::Sqlite), vec!["select 'it''s;'", "select 2"]);
        assert_eq!(texts("select 'a\\';b'; select 2", Engine::Mysql), vec!["select 'a\\';b'", "select 2"]);
        assert_eq!(texts("select `a;b` # c;d\n; x", Engine::Mysql), vec!["select `a;b` # c;d", "x"]);
    }

    #[test]
    fn postgres_dollar_bodies_stay_whole() {
        let sql = "create function f() returns int as $body$ begin; return 1; end $body$ language plpgsql; select $1, 2";
        let parts = texts(sql, Engine::Postgres);
        assert_eq!(parts.len(), 2);
        assert!(parts[0].ends_with("plpgsql"));
        assert_eq!(texts("do $$ a; b $$; select 1", Engine::Postgres).len(), 2);
    }

    #[test]
    fn mysql_delimiter_lines() {
        let sql = "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END//\nDELIMITER ;\nCALL p();";
        assert_eq!(texts(sql, Engine::Mysql), vec!["CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END", "CALL p()"]);
    }

    #[test]
    fn sqlite_trigger_bodies() {
        let sql = "create trigger tr after insert on t begin update t set a = 1; delete from u; end; select 1;";
        assert_eq!(texts(sql, Engine::Sqlite).len(), 2);
    }

    #[test]
    fn sql_server_go_batches() {
        let sql = "create table t (a int);\ninsert into t values (1);\nGO\n  go  \nselect 'GO'\ngo\n";
        assert_eq!(texts(sql, Engine::Sqlserver), vec!["create table t (a int);\ninsert into t values (1);", "select 'GO'"]);
        assert_eq!(texts("select 1; select 2", Engine::Sqlserver), vec!["select 1; select 2"]);
    }

    #[test]
    fn classifies_statements() {
        let c = |s: &str| classify(s, Engine::Postgres);
        assert_eq!(c("  /* x */ SELECT 1").kind, Kind::Query);
        assert_eq!(c("with x as (delete from t returning *) select * from x").kind, Kind::Write);
        assert_eq!(c("delete from t").risk, Some("noWhere"));
        assert_eq!(c("delete from t where id in (select 1)").risk, None);
        assert_eq!(c("update t set a = (select 1 where true)").risk, Some("noWhere"));
        assert_eq!(c("DROP TABLE x").risk, Some("drop"));
        assert_eq!(c("begin").tx, Some("begin"));
        assert_eq!(c("rollback to savepoint a").tx, None);
        assert_eq!(classify("BEGIN TRY SELECT 1 END TRY", Engine::Sqlserver).kind, Kind::Other);
        assert_eq!(classify("pragma journal_mode = wal", Engine::Sqlite).kind, Kind::Write);
        assert!(allowed_read_only(&c("show tables")) && !allowed_read_only(&c("insert into t values (1)")));
        assert_eq!(utf16_offset("é😀a", "é😀".len()), 3);
    }
}
