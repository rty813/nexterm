//! A minimal RESP2 client (Redis serialization protocol) over any byte stream.

use anyhow::{bail, Context, Result};
use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufStream};

use super::value;
use crate::net::BoxedStream;

#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Nil,
    Status(String),
    Error(String),
    Int(i64),
    Bulk(Vec<u8>),
    Array(Vec<Reply>),
}

impl Reply {
    pub fn into_result(self) -> Result<Reply> {
        match self {
            Reply::Error(e) => bail!("{e}"),
            r => Ok(r),
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Reply::Bulk(b) => Some(b),
            Reply::Status(s) => Some(s.as_bytes()),
            _ => None,
        }
    }

    pub fn as_text(&self) -> String {
        match self {
            Reply::Int(i) => i.to_string(),
            r => r.as_bytes().map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default(),
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Reply::Int(i) => Some(*i),
            r => r.as_bytes().and_then(|b| std::str::from_utf8(b).ok()?.trim().parse().ok()),
        }
    }

    pub fn into_array(self) -> Vec<Reply> {
        match self {
            Reply::Array(a) => a,
            _ => Vec::new(),
        }
    }

    /// The reply as a cell tree for the console.
    pub fn to_json(&self) -> Value {
        match self {
            Reply::Nil => Value::Null,
            Reply::Status(s) => serde_json::json!({"$status": s}),
            Reply::Error(e) => serde_json::json!({"$error": e}),
            Reply::Int(i) => value::int(*i),
            Reply::Bulk(b) => value::text_bytes(b),
            Reply::Array(a) => Value::Array(a.iter().map(Reply::to_json).collect()),
        }
    }
}

pub fn encode(args: &[&[u8]]) -> Vec<u8> {
    let mut out = format!("*{}\r\n", args.len()).into_bytes();
    for a in args {
        out.extend_from_slice(format!("${}\r\n", a.len()).as_bytes());
        out.extend_from_slice(a);
        out.extend_from_slice(b"\r\n");
    }
    out
}

pub struct Resp {
    io: BufStream<BoxedStream>,
}

/// Largest bulk string accepted (512 MB is Redis' own limit).
const MAX_BULK: i64 = 512 << 20;

impl Resp {
    pub fn new(stream: BoxedStream) -> Self {
        Self { io: BufStream::new(stream) }
    }

    /// Send several commands, then read their replies (a pipeline).
    pub async fn pipeline(&mut self, cmds: &[Vec<&[u8]>]) -> Result<Vec<Reply>> {
        let mut buf = Vec::new();
        for c in cmds {
            buf.extend_from_slice(&encode(c));
        }
        self.io.write_all(&buf).await?;
        self.io.flush().await?;
        let mut out = Vec::with_capacity(cmds.len());
        for _ in cmds {
            out.push(self.read().await?);
        }
        Ok(out)
    }

    pub async fn cmd(&mut self, args: &[&[u8]]) -> Result<Reply> {
        Ok(self.pipeline(&[args.to_vec()]).await?.remove(0))
    }

    async fn line(&mut self) -> Result<String> {
        let mut line = Vec::new();
        let n = self.io.read_until(b'\n', &mut line).await?;
        if n == 0 {
            bail!("Redis 连接已关闭");
        }
        while line.last().is_some_and(|c| *c == b'\n' || *c == b'\r') {
            line.pop();
        }
        Ok(String::from_utf8_lossy(&line).into_owned())
    }

    fn read(&mut self) -> BoxFuture<'_, Result<Reply>> {
        Box::pin(async move {
            let line = self.line().await?;
            let (kind, rest) = line.split_at(line.len().min(1));
            Ok(match kind {
                "+" => Reply::Status(rest.to_string()),
                "-" => Reply::Error(rest.to_string()),
                ":" => Reply::Int(rest.trim().parse().context("bad integer reply")?),
                "$" => {
                    let len: i64 = rest.trim().parse().context("bad bulk length")?;
                    if len < 0 {
                        return Ok(Reply::Nil);
                    }
                    if len > MAX_BULK {
                        bail!("reply too large");
                    }
                    let mut buf = vec![0u8; len as usize + 2];
                    self.io.read_exact(&mut buf).await?;
                    buf.truncate(len as usize);
                    Reply::Bulk(buf)
                }
                "*" => {
                    let n: i64 = rest.trim().parse().context("bad array length")?;
                    if n < 0 {
                        return Ok(Reply::Nil);
                    }
                    let mut items = Vec::with_capacity((n as usize).min(4096));
                    for _ in 0..n {
                        items.push(self.read().await?);
                    }
                    Reply::Array(items)
                }
                _ => bail!("不是 Redis 服务器的回复：{line}"),
            })
        })
    }
}

/// Split a console line into arguments: whitespace separated, "double" and 'single'
/// quotes, and in double quotes the escapes \n \r \t \\ \" \xHH (like redis-cli).
pub fn split_args(line: &str) -> Result<Vec<Vec<u8>>, String> {
    let mut out = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let Some(&first) = chars.peek() else { break };
        let mut arg: Vec<u8> = Vec::new();
        if first == '"' || first == '\'' {
            chars.next();
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == first {
                    closed = true;
                    break;
                }
                if c == '\\' && first == '"' {
                    match chars.next() {
                        Some('n') => arg.push(b'\n'),
                        Some('r') => arg.push(b'\r'),
                        Some('t') => arg.push(b'\t'),
                        Some('x') => {
                            let h: String = [chars.next(), chars.next()].iter().flatten().collect();
                            arg.push(u8::from_str_radix(&h, 16).map_err(|_| "无效的 \\x 转义")?);
                        }
                        Some(o) => arg.extend_from_slice(o.to_string().as_bytes()),
                        None => break,
                    }
                } else if c == '\\' && first == '\'' && chars.peek() == Some(&'\'') {
                    chars.next();
                    arg.push(b'\'');
                } else {
                    let mut b = [0u8; 4];
                    arg.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
                }
            }
            if !closed {
                return Err("引号没有闭合".into());
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                chars.next();
                let mut b = [0u8; 4];
                arg.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            }
        }
        out.push(arg);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn parses_replies() {
        let (client, mut server) = tokio::io::duplex(1024);
        let mut r = Resp::new(Box::new(client));
        server.write_all(b"+OK\r\n:-3\r\n$3\r\na\r\n\r\n$-1\r\n*2\r\n$1\r\nx\r\n*1\r\n-ERR no\r\n").await.unwrap();
        let cmds: Vec<Vec<&[u8]>> = (0..5).map(|_| vec![&b"PING"[..]]).collect();
        let replies = r.pipeline(&cmds).await.unwrap();
        assert_eq!(replies[0], Reply::Status("OK".into()));
        assert_eq!(replies[1], Reply::Int(-3));
        assert_eq!(replies[2], Reply::Bulk(b"a\r\n".to_vec()));
        assert_eq!(replies[3], Reply::Nil);
        assert_eq!(replies[4], Reply::Array(vec![Reply::Bulk(b"x".to_vec()), Reply::Array(vec![Reply::Error("ERR no".into())])]));
        let mut sent = vec![0u8; 14];
        server.read_exact(&mut sent).await.unwrap();
        assert_eq!(&sent, b"*1\r\n$4\r\nPING\r\n");
    }

    #[test]
    fn splits_console_lines() {
        let args = split_args(r#"set "a b" 'it\'s' "x\x41\n" plain"#).unwrap();
        assert_eq!(args, vec![b"set".to_vec(), b"a b".to_vec(), b"it's".to_vec(), b"xA\n".to_vec(), b"plain".to_vec()]);
        assert!(split_args("get \"open").is_err());
        assert_eq!(split_args("  ").unwrap().len(), 0);
    }
}
