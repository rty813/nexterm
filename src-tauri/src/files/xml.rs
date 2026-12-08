//! A small XML reader for WebDAV PROPFIND and S3 responses: a tree of elements by local name
//! (namespace prefixes dropped, `D:href` and `d:href` are both "href"), with text and the
//! standard entities decoded. Not a validating parser; malformed input fails.

use anyhow::{bail, Result};

#[derive(Debug, Default, Clone)]
pub struct Element {
    /// Local name (no prefix).
    pub name: String,
    pub children: Vec<Element>,
    pub text: String,
}

impl Element {
    pub fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name.eq_ignore_ascii_case(name))
    }

    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |c| c.name.eq_ignore_ascii_case(name))
    }

    /// Text of the first descendant called `name` (depth first).
    pub fn find_text(&self, name: &str) -> Option<&str> {
        self.find(name).map(|e| e.text.trim())
    }

    pub fn find(&self, name: &str) -> Option<&Element> {
        for c in &self.children {
            if c.name.eq_ignore_ascii_case(name) {
                return Some(c);
            }
            if let Some(e) = c.find(name) {
                return Some(e);
            }
        }
        None
    }

    pub fn text_of(&self, name: &str) -> Option<&str> {
        self.child(name).map(|e| e.text.trim())
    }
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|&e| e <= 12) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The document's root element.
pub fn parse(doc: &str) -> Result<Element> {
    let mut stack: Vec<Element> = vec![Element::default()];
    let mut rest = doc;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&decode_entities(rest));
            }
            break;
        };
        if lt > 0 {
            let text = &rest[..lt];
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&decode_entities(text));
            }
        }
        rest = &rest[lt..];
        if let Some(r) = rest.strip_prefix("<!--") {
            let Some(end) = r.find("-->") else { bail!("XML 注释未结束") };
            rest = &r[end + 3..];
        } else if let Some(r) = rest.strip_prefix("<![CDATA[") {
            let Some(end) = r.find("]]>") else { bail!("XML CDATA 未结束") };
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&r[..end]);
            }
            rest = &r[end + 3..];
        } else if rest.starts_with("<?") || rest.starts_with("<!") {
            let Some(end) = rest.find('>') else { bail!("XML 声明未结束") };
            rest = &rest[end + 1..];
        } else if let Some(r) = rest.strip_prefix("</") {
            let Some(end) = r.find('>') else { bail!("XML 结束标签未结束") };
            let name = local(r[..end].trim());
            rest = &r[end + 1..];
            if stack.len() < 2 {
                bail!("XML 多余的结束标签 {name}");
            }
            let done = stack.pop().unwrap_or_default();
            if !done.name.eq_ignore_ascii_case(name) {
                bail!("XML 标签不匹配：{} / {}", done.name, name);
            }
            if let Some(parent) = stack.last_mut() {
                parent.children.push(done);
            }
        } else {
            // Start tag: find its end outside quoted attribute values.
            let bytes = rest.as_bytes();
            let mut i = 1;
            let mut quote = 0u8;
            while i < bytes.len() {
                let b = bytes[i];
                if quote != 0 {
                    if b == quote {
                        quote = 0;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = b;
                } else if b == b'>' {
                    break;
                }
                i += 1;
            }
            if i >= bytes.len() {
                bail!("XML 标签未结束");
            }
            let inner = &rest[1..i];
            let self_closing = inner.ends_with('/');
            let inner = inner.trim_end_matches('/');
            let name = local(inner.split(|c: char| c.is_whitespace()).next().unwrap_or("")).to_string();
            rest = &rest[i + 1..];
            let el = Element { name, ..Default::default() };
            if self_closing {
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(el);
                }
            } else {
                stack.push(el);
            }
        }
    }
    if stack.len() != 1 {
        bail!("XML 文档不完整");
    }
    let doc = stack.pop().unwrap_or_default();
    doc.children.into_iter().next().ok_or_else(|| anyhow::anyhow!("XML 文档为空"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_namespaced_documents() {
        let doc = r#"<?xml version="1.0" encoding="utf-8"?>
<!-- note -->
<D:multistatus xmlns:D="DAV:"><D:response><D:href>/dav/a%20b/</D:href>
<D:propstat><D:prop><lp1:resourcetype><D:collection/></lp1:resourcetype>
<D:displayname><![CDATA[a <b>]]></D:displayname><D:getcontentlength>12</D:getcontentlength>
<x attr="1>2">t &amp; &#x4e2d;&#25991;</x></D:prop></D:propstat></D:response></D:multistatus>"#;
        let root = parse(doc).unwrap();
        assert_eq!(root.name, "multistatus");
        let r = root.child("response").unwrap();
        assert_eq!(r.text_of("href"), Some("/dav/a%20b/"));
        assert!(r.find("collection").is_some());
        assert_eq!(r.find_text("displayname"), Some("a <b>"));
        assert_eq!(r.find_text("getcontentlength"), Some("12"));
        assert_eq!(r.find_text("x"), Some("t & 中文"));
    }

    #[test]
    fn rejects_broken_documents() {
        assert!(parse("<a><b></a>").is_err());
        assert!(parse("<a>").is_err());
        assert!(parse("").is_err());
        assert_eq!(decode_entities("a&b;&lt;"), "a&b;<");
    }
}
