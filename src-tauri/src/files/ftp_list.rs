//! FTP listing formats: MLSD / MLST facts (RFC 3659), Unix `ls -l` lines and DOS / IIS
//! lines from LIST, and the reply payloads of PASV / EPSV. Pure functions.

use chrono::{Datelike, NaiveDate, NaiveDateTime, TimeZone, Utc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    /// "dir" | "file" | "link"
    pub kind: &'static str,
    pub size: u64,
    pub mtime: Option<u64>,
    pub mode: Option<u32>,
    pub user: Option<String>,
    pub group: Option<String>,
    pub link_target: Option<String>,
}

impl Item {
    fn new(name: &str, kind: &'static str) -> Self {
        Self { name: name.to_string(), kind, size: 0, mtime: None, mode: None, user: None, group: None, link_target: None }
    }
}

/// "20241203080000" or "20241203080000.123" (UTC) as Unix seconds.
pub fn fact_time(s: &str) -> Option<u64> {
    let s = s.trim();
    let main = s.split('.').next()?;
    if main.len() != 14 || !main.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let t = NaiveDateTime::parse_from_str(main, "%Y%m%d%H%M%S").ok()?;
    Some(Utc.from_utc_datetime(&t).timestamp().max(0) as u64)
}

/// The value of MFMT / MDTM: Unix seconds as "YYYYMMDDHHMMSS" (UTC).
pub fn fact_time_string(secs: u64) -> String {
    Utc.timestamp_opt(secs as i64, 0).single().map(|t| t.format("%Y%m%d%H%M%S").to_string()).unwrap_or_default()
}

/// One MLSD / MLST line: "type=file;size=12;modify=20241203080000; name". None for "." / "..".
pub fn parse_mlsx(line: &str) -> Option<Item> {
    let line = line.trim_end_matches(['\r', '\n']);
    // MLST replies indent the line by one space.
    let line = line.strip_prefix(' ').unwrap_or(line);
    let (facts, name) = line.split_once(' ')?;
    if name.is_empty() {
        return None;
    }
    let mut item = Item::new(name, "file");
    for fact in facts.split(';').filter(|f| !f.is_empty()) {
        let (k, v) = fact.split_once('=').unwrap_or((fact, ""));
        match k.to_ascii_lowercase().as_str() {
            "type" => {
                let v = v.to_ascii_lowercase();
                if v == "cdir" || v == "pdir" {
                    return None;
                }
                item.kind = if v == "dir" {
                    "dir"
                } else if v.starts_with("os.unix=slink") || v.starts_with("os.unix=symlink") {
                    if let Some((_, target)) = fact.split_once(':') {
                        item.link_target = Some(target.to_string());
                    }
                    "link"
                } else {
                    "file"
                };
            }
            "size" | "sizd" => item.size = v.parse().unwrap_or(0),
            "modify" => item.mtime = fact_time(v),
            "unix.mode" => item.mode = u32::from_str_radix(v, 8).ok().map(|m| m & 0o7777),
            "unix.owner" | "unix.ownername" => item.user = Some(v.to_string()),
            "unix.group" | "unix.groupname" => item.group = Some(v.to_string()),
            _ => {}
        }
    }
    if item.kind == "dir" {
        item.size = 0;
    }
    (name != "." && name != "..").then_some(item)
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

fn month(s: &str) -> Option<u32> {
    let s = s.to_ascii_lowercase();
    MONTHS.iter().position(|m| s.starts_with(m)).map(|i| i as u32 + 1)
}

/// Permission bits of "rwxr-sr-t" (9 characters after the type).
fn perm_bits(p: &str) -> Option<u32> {
    let b: Vec<char> = p.chars().collect();
    if b.len() < 9 {
        return None;
    }
    let mut m = 0u32;
    for (i, who) in [(0usize, 6u32), (3, 3), (6, 0)] {
        if b[i] == 'r' {
            m |= 4 << who;
        }
        if b[i + 1] == 'w' {
            m |= 2 << who;
        }
        match b[i + 2] {
            'x' => m |= 1 << who,
            's' if who == 6 => m |= 0o4100,
            'S' if who == 6 => m |= 0o4000,
            's' if who == 3 => m |= 0o2010,
            'S' if who == 3 => m |= 0o2000,
            't' if who == 0 => m |= 0o1001,
            'T' if who == 0 => m |= 0o1000,
            _ => {}
        }
    }
    Some(m)
}

/// Byte offsets of the whitespace-separated tokens of `s`.
fn tokens(s: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices() {
        if c.is_whitespace() {
            if let Some(st) = start.take() {
                out.push((st, &s[st..i]));
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(st) = start {
        out.push((st, &s[st..]));
    }
    out
}

/// "Dec  3 08:00" (this year, or last year when that would be in the future) or "Dec  3  2023".
fn unix_time(mon: u32, day: &str, time_or_year: &str, now: NaiveDateTime) -> Option<u64> {
    let day: u32 = day.parse().ok()?;
    let (year, hour, min) = match time_or_year.split_once(':') {
        Some((h, m)) => {
            let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
            let mut y = now.year();
            let candidate = NaiveDate::from_ymd_opt(y, mon, day)?.and_hms_opt(h, m, 0)?;
            if candidate > now + chrono::Duration::days(1) {
                y -= 1;
            }
            (y, h, m)
        }
        None => (time_or_year.parse().ok()?, 0, 0),
    };
    let t = NaiveDate::from_ymd_opt(year, mon, day)?.and_hms_opt(hour, min, 0)?;
    Some(Utc.from_utc_datetime(&t).timestamp().max(0) as u64)
}

/// One Unix LIST line. Owner / group columns vary (some servers print one, some none), so
/// the date is found first and the size is the number before it.
pub fn parse_unix(line: &str, now: NaiveDateTime) -> Option<Item> {
    let line = line.trim_end_matches(['\r', '\n']);
    let first = line.chars().next()?;
    if !"-dlbcps".contains(first) || line.len() < 10 {
        return None;
    }
    let toks = tokens(line);
    // [perms, (links), (owner), (group), size, month, day, time|year, name...]
    let mi = (1..toks.len().saturating_sub(3)).find(|&i| {
        month(toks[i].1).is_some()
            && toks[i].1.len() == 3
            && toks[i + 1].1.chars().all(|c| c.is_ascii_digit())
            && (toks[i + 2].1.contains(':') || toks[i + 2].1.len() == 4)
            && toks[i - 1].1.chars().all(|c| c.is_ascii_digit())
    })?;
    let name_start = toks.get(mi + 3)?.0;
    let mut name = &line[name_start..];
    let kind = match first {
        'd' => "dir",
        'l' => "link",
        _ => "file",
    };
    let mut item = Item::new("", kind);
    if kind == "link" {
        if let Some((n, target)) = name.split_once(" -> ") {
            name = n;
            item.link_target = Some(target.to_string());
        }
    }
    if name == "." || name == ".." || name.is_empty() {
        return None;
    }
    item.name = name.to_string();
    item.size = if kind == "dir" { 0 } else { toks[mi - 1].1.parse().unwrap_or(0) };
    item.mtime = unix_time(month(toks[mi].1)?, toks[mi + 1].1, toks[mi + 2].1, now);
    item.mode = perm_bits(&toks[0].1[1..]);
    // Columns between the link count and the size: owner, group.
    let middle: Vec<&str> = toks[1..mi - 1].iter().map(|t| t.1).collect();
    let names: Vec<&str> = if middle.first().is_some_and(|m| m.chars().all(|c| c.is_ascii_digit())) { middle[1..].to_vec() } else { middle };
    item.user = names.first().map(|s| s.to_string());
    item.group = names.get(1).map(|s| s.to_string());
    Some(item)
}

/// One DOS / IIS LIST line: "12-03-24  08:00AM  <DIR>  name" or "12-03-2024  20:15  1234 name".
pub fn parse_dos(line: &str) -> Option<Item> {
    let line = line.trim_end_matches(['\r', '\n']);
    let toks = tokens(line);
    if toks.len() < 4 {
        return None;
    }
    let date: Vec<&str> = toks[0].1.split(['-', '/']).collect();
    if date.len() != 3 || !date.iter().all(|d| d.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let (m, d): (u32, u32) = (date[0].parse().ok()?, date[1].parse().ok()?);
    let mut y: i32 = date[2].parse().ok()?;
    if y < 100 {
        y += if y < 70 { 2000 } else { 1900 };
    }
    let t = toks[1].1.to_ascii_uppercase();
    let pm = t.ends_with("PM");
    let t = t.trim_end_matches("AM").trim_end_matches("PM");
    let (h, mi) = t.split_once(':')?;
    let (mut h, mi): (u32, u32) = (h.parse().ok()?, mi.parse().ok()?);
    if pm && h < 12 {
        h += 12;
    } else if !pm && h == 12 && toks[1].1.to_ascii_uppercase().ends_with("AM") {
        h = 0;
    }
    let name = &line[toks[3].0..];
    if name == "." || name == ".." {
        return None;
    }
    let dir = toks[2].1.eq_ignore_ascii_case("<DIR>");
    let mut item = Item::new(name, if dir { "dir" } else { "file" });
    if !dir {
        item.size = toks[2].1.replace(',', "").parse().ok()?;
    }
    item.mtime = NaiveDate::from_ymd_opt(y, m, d).and_then(|x| x.and_hms_opt(h, mi, 0)).map(|x| Utc.from_utc_datetime(&x).timestamp().max(0) as u64);
    Some(item)
}

/// Any LIST line ("total 12" and unknown formats give None).
pub fn parse_list_line(line: &str, now: NaiveDateTime) -> Option<Item> {
    parse_unix(line, now).or_else(|| parse_dos(line))
}

/// Port of a 229 reply: "Entering Extended Passive Mode (|||6446|)".
pub fn epsv_port(reply: &str) -> Option<u16> {
    let open = reply.find('(')?;
    let close = reply[open..].find(')')? + open;
    let inner = &reply[open + 1..close];
    let delim = inner.chars().next()?;
    let parts: Vec<&str> = inner.split(delim).collect();
    parts.get(3)?.parse().ok()
}

/// Address and port of a 227 reply: "Entering Passive Mode (192,168,1,2,19,136)".
pub fn pasv_addr(reply: &str) -> Option<(String, u16)> {
    // After the reply code; servers differ in what surrounds the numbers.
    let body = match reply.find('(') {
        Some(i) => &reply[i + 1..],
        None => reply.get(3..).unwrap_or(""),
    };
    let start = body.find(|c: char| c.is_ascii_digit())?;
    let nums: Vec<u16> = body[start..]
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .take(6)
        .map(|s| s.parse().ok())
        .collect::<Option<Vec<_>>>()?;
    if nums.len() != 6 || nums.iter().any(|&n| n > 255) {
        return None;
    }
    Some((format!("{}.{}.{}.{}", nums[0], nums[1], nums[2], nums[3]), nums[4] * 256 + nums[5]))
}

/// The quoted folder of a 257 reply: `"/home/a ""b"""` is created / is the current folder.
pub fn quoted_path(reply: &str) -> Option<String> {
    let start = reply.find('"')?;
    let rest = &reply[start + 1..];
    let mut out = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            if chars.peek() == Some(&'"') {
                out.push('"');
                chars.next();
            } else {
                return Some(out);
            }
        } else {
            out.push(c);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2024, 12, 10).unwrap().and_hms_opt(12, 0, 0).unwrap()
    }

    #[test]
    fn mlsd_lines() {
        let a = parse_mlsx("type=file;size=1234;modify=20241203080000.123;UNIX.mode=0644;UNIX.owner=root; my file.txt").unwrap();
        assert_eq!((a.name.as_str(), a.kind, a.size, a.mtime, a.mode), ("my file.txt", "file", 1234, Some(1733212800), Some(0o644)));
        assert_eq!(a.user.as_deref(), Some("root"));
        let d = parse_mlsx("Type=dir;Size=4096;Modify=20241203080000; docs").unwrap();
        assert_eq!((d.kind, d.size), ("dir", 0));
        assert!(parse_mlsx("type=cdir;modify=20241203080000; .").is_none());
        assert!(parse_mlsx("type=pdir; ..").is_none());
        let l = parse_mlsx("type=OS.unix=slink:/etc/x;size=5; link").unwrap();
        assert_eq!((l.kind, l.link_target.as_deref()), ("link", Some("/etc/x")));
        // MLST reply line, indented.
        assert_eq!(parse_mlsx(" type=file;size=3; /a/b").unwrap().name, "/a/b");
    }

    #[test]
    fn unix_lines() {
        let n = now();
        let a = parse_unix("-rw-r--r--    1 ftp      ftp          5120 Dec  3 08:00 a b.txt", n).unwrap();
        assert_eq!((a.name.as_str(), a.kind, a.size, a.mtime), ("a b.txt", "file", 5120, Some(1733212800)));
        assert_eq!((a.mode, a.user.as_deref(), a.group.as_deref()), (Some(0o644), Some("ftp"), Some("ftp")));
        // A date in the "future" belongs to last year.
        let b = parse_unix("drwxr-xr-x 2 0 0 4096 Dec 25 10:00 old", n).unwrap();
        assert_eq!((b.kind, b.size, b.mtime), ("dir", 0, Some(1703498400)));
        let c = parse_unix("-rwsr-xr-x 1 root 12 Jan  1  2023 setuid", n).unwrap();
        assert_eq!((c.mode, c.user.as_deref(), c.group), (Some(0o4755), Some("root"), None));
        let l = parse_unix("lrwxrwxrwx   1 root root  7 Nov 11  2023 bin -> usr/bin", n).unwrap();
        assert_eq!((l.name.as_str(), l.kind, l.link_target.as_deref()), ("bin", "link", Some("usr/bin")));
        // No link count column (some embedded servers), and Chinese names.
        let d = parse_unix("-rw-r--r-- user group 99 Mar  5 2020 中文 名.txt", n).unwrap();
        assert_eq!((d.name.as_str(), d.size), ("中文 名.txt", 99));
        assert!(parse_unix("total 24", n).is_none());
        assert!(parse_unix("drwxr-xr-x 2 0 0 4096 Dec 25 10:00 .", n).is_none());
    }

    #[test]
    fn dos_lines() {
        let a = parse_dos("12-03-24  08:00AM       <DIR>          My Docs").unwrap();
        assert_eq!((a.name.as_str(), a.kind, a.mtime), ("My Docs", "dir", Some(1733212800)));
        let b = parse_dos("12-03-2024  08:15PM              1,234 report.pdf").unwrap();
        assert_eq!((b.kind, b.size, b.mtime), ("file", 1234, Some(1733256900)));
        let c = parse_dos("01-01-24  12:05AM  10 midnight").unwrap();
        assert_eq!(c.mtime, Some(1704067500));
        assert!(parse_dos("not a listing line").is_none());
    }

    #[test]
    fn replies() {
        assert_eq!(epsv_port("229 Entering Extended Passive Mode (|||6446|)"), Some(6446));
        assert_eq!(pasv_addr("227 Entering Passive Mode (192,168,1,2,19,136)."), Some(("192.168.1.2".into(), 5000)));
        assert_eq!(pasv_addr("227 =10,0,0,1,0,21"), Some(("10.0.0.1".into(), 21)));
        assert_eq!(pasv_addr("227 bad (1,2,3)"), None);
        assert_eq!(quoted_path(r#"257 "/home/a ""b""" is current directory."#), Some(r#"/home/a "b""#.into()));
        assert_eq!(fact_time_string(1733212800), "20241203080000");
        assert_eq!(fact_time("2024120308000"), None);
    }
}
