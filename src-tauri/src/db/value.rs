//! Driver values as grid cells, and grid cells back as statement parameters.
//!
//! A cell is JSON: null, a boolean, a number, a string, or an object for what JSON cannot
//! hold as such:
//! - integers outside ±(2^53 − 1), DECIMAL and other exact numbers are strings;
//! - binary is `{"$bin": "<hex>", "len": n}`;
//! - text or binary larger than [`MAX_CELL`] is cut, with `"cut": true`
//!   (`{"$text": "...", "len": n, "cut": true}` for text).

use serde_json::{json, Value};

/// Largest cell sent whole.
pub const MAX_CELL: usize = 1 << 20;
const SAFE_INT: i64 = (1 << 53) - 1;

pub fn int(i: i64) -> Value {
    if (-SAFE_INT..=SAFE_INT).contains(&i) { Value::from(i) } else { Value::String(i.to_string()) }
}

pub fn uint(u: u64) -> Value {
    if u <= SAFE_INT as u64 { Value::from(u) } else { Value::String(u.to_string()) }
}

pub fn float(f: f64) -> Value {
    serde_json::Number::from_f64(f).map(Value::Number).unwrap_or_else(|| Value::String(f.to_string()))
}

pub fn text(s: String) -> Value {
    if s.len() <= MAX_CELL {
        return Value::String(s);
    }
    let mut end = MAX_CELL;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    json!({"$text": &s[..end], "len": s.len(), "cut": true})
}

/// Text from bytes that should be UTF-8; binary when they are not.
pub fn text_bytes(b: &[u8]) -> Value {
    match std::str::from_utf8(b) {
        Ok(s) => text(s.to_string()),
        Err(_) => bytes(b),
    }
}

pub fn bytes(b: &[u8]) -> Value {
    let cut = b.len() > MAX_CELL;
    let hex = hex(&b[..b.len().min(MAX_CELL)]);
    if cut { json!({"$bin": hex, "len": b.len(), "cut": true}) } else { json!({"$bin": hex, "len": b.len()}) }
}

pub fn hex(b: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(b.len() * 2);
    for &x in b {
        out.push(DIGITS[(x >> 4) as usize] as char);
        out.push(DIGITS[(x & 15) as usize] as char);
    }
    out
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    let s = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// A number from integer-looking text: exact when it fits, else the text.
pub fn int_text(s: &str) -> Value {
    match s.parse::<i64>() {
        Ok(i) => int(i),
        Err(_) => match s.parse::<u64>() {
            Ok(u) => uint(u),
            Err(_) => Value::String(s.to_string()),
        },
    }
}

pub fn float_text(s: &str) -> Value {
    match s.parse::<f64>() {
        Ok(f) if f.is_finite() => float(f),
        _ => Value::String(s.to_string()),
    }
}

/// A statement parameter.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub enum Param {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
}

impl Param {
    /// The parameter for a cell the grid sends back. A cut cell cannot be written back.
    pub fn from_cell(v: &Value) -> Result<Self, String> {
        Ok(match v {
            Value::Null => Param::Null,
            Value::Bool(b) => Param::Bool(*b),
            Value::Number(n) => match (n.as_i64(), n.as_f64()) {
                (Some(i), _) => Param::Int(i),
                (None, Some(f)) => Param::Float(f),
                _ => Param::Text(n.to_string()),
            },
            Value::String(s) => Param::Text(s.clone()),
            Value::Object(o) if o.get("cut").and_then(Value::as_bool) == Some(true) => {
                return Err("值过大（只读取了一部分），不能写回".into())
            }
            Value::Object(o) => match (o.get("$bin").and_then(Value::as_str), o.get("$text").and_then(Value::as_str)) {
                (Some(h), _) => Param::Bytes(unhex(h).ok_or("二进制值不是有效的十六进制")?),
                (_, Some(t)) => Param::Text(t.to_string()),
                _ => Param::Text(v.to_string()),
            },
            Value::Array(_) => Param::Text(v.to_string()),
        })
    }

    /// The value as text (PostgreSQL text parameters, SQL Server, previews).
    pub fn as_text(&self) -> Option<String> {
        match self {
            Param::Null => None,
            Param::Bool(b) => Some(if *b { "true".into() } else { "false".into() }),
            Param::Int(i) => Some(i.to_string()),
            Param::Float(f) => Some(f.to_string()),
            Param::Text(s) => Some(s.clone()),
            Param::Bytes(b) => Some(format!("\\x{}", hex(b))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_keep_exact_values() {
        assert_eq!(int(42), json!(42));
        assert_eq!(int(i64::MAX), json!("9223372036854775807"));
        assert_eq!(uint(u64::MAX), json!("18446744073709551615"));
        assert_eq!(float(f64::NAN), json!("NaN"));
        assert_eq!(int_text("12345678901234567890"), json!("12345678901234567890"));
        assert_eq!(int_text("-7"), json!(-7));
        assert_eq!(bytes(&[0xde, 0xad]), json!({"$bin": "dead", "len": 2}));
        assert_eq!(text_bytes(&[0xff]), json!({"$bin": "ff", "len": 1}));
        let long = text("é".repeat(MAX_CELL));
        assert_eq!(long["cut"], json!(true));
        assert!(long["$text"].as_str().unwrap().len() <= MAX_CELL);
    }

    #[test]
    fn cells_become_parameters() {
        assert_eq!(Param::from_cell(&json!(null)).unwrap(), Param::Null);
        assert_eq!(Param::from_cell(&json!(3)).unwrap(), Param::Int(3));
        assert_eq!(Param::from_cell(&json!(1.5)).unwrap(), Param::Float(1.5));
        assert_eq!(Param::from_cell(&json!("x")).unwrap(), Param::Text("x".into()));
        assert_eq!(Param::from_cell(&json!({"$bin": "0aFF"})).unwrap(), Param::Bytes(vec![10, 255]));
        assert!(Param::from_cell(&json!({"$text": "a", "cut": true})).is_err());
        assert_eq!(Param::Bytes(vec![1]).as_text().unwrap(), "\\x01");
        assert_eq!(unhex("0x0a"), Some(vec![10]));
        assert_eq!(unhex("abc"), None);
    }
}
