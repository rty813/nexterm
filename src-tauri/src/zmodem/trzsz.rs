//! Terminal transport for the interoperable trzsz v1 protocol. Request zlib/base64
//! frames even on binary-capable links, so the same path also works through tmux.
use super::{
    valid_receive_name, AskConflict, Direction, Progress, ReceiveTarget, Transfer, ZError, ZResult,
};
use crate::transfer::Policy;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

const MAGIC: &[u8] = b"::TRZSZ:TRANSFER:";
const MAX_HEADER: usize = 96;
const MAX_DATA: usize = 16 * 1024 * 1024;
const MAX_META: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub direction: Direction,
    pub directory: bool,
    windows: bool,
}

impl Request {
    fn parse(line: &[u8]) -> Option<Self> {
        let line = std::str::from_utf8(line).ok()?.trim_end_matches('\r');
        let mut fields = line.split(':');
        let mode = fields.next()?;
        let direction = match mode {
            "S" => Direction::Receive,
            "R" | "D" => Direction::Send,
            _ => return None,
        };
        let mut version = fields.next()?.split('.');
        for _ in 0..3 {
            version.next()?.parse::<u16>().ok()?;
        }
        if version.next().is_some() {
            return None;
        }
        let id = fields.next().unwrap_or("");
        if !id.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if let Some(port) = fields.next() {
            port.parse::<u16>().ok()?;
        }
        if fields.next().is_some() {
            return None;
        }
        let windows = id == "1" || (id.len() == 13 && id.ends_with("10"));
        Some(Self {
            direction,
            directory: mode == "D",
            windows,
        })
    }

    fn newline(self) -> &'static str {
        if self.windows {
            "!\n"
        } else {
            "\n"
        }
    }

    pub fn action(self, confirm: bool) -> Vec<u8> {
        let mut action = serde_json::json!({
            "lang":"rust", "version":"1.0.0", "protocol":1, "confirm":confirm,
            "binary":false, "support_dir":true
        });
        if self.windows {
            action["newline"] = self.newline().into();
        }
        frame("ACT", action.to_string().as_bytes(), self.newline())
    }
}

/// Keep just the suffix that could still become a marker. Ordinary terminal
/// output is scanned in place. The peer waits for ACT before sending any CFG.
#[derive(Default)]
pub struct Detector {
    tail: Vec<u8>,
}

impl Detector {
    pub fn feed(&mut self, data: &[u8]) -> Option<(usize, Request)> {
        let carried = self.tail.len();
        if carried == 0 && !data.contains(&b':') {
            return None;
        }
        if carried > 0 {
            self.tail
                .extend_from_slice(&data[..data.len().min(MAX_HEADER)]);
            if let Some((pos, request)) = detect(&self.tail) {
                return Some((pos.saturating_sub(carried), request));
            }
        }
        if let Some(found) = detect(data) {
            return Some(found);
        }
        if data.len() >= MAX_HEADER {
            self.tail.clear();
            self.tail
                .extend_from_slice(&data[data.len() - MAX_HEADER..]);
        } else if carried == 0 {
            self.tail.extend_from_slice(data);
        }
        // A partial match must begin at a colon in the final unterminated line.
        let n = self.tail.len().saturating_sub(MAX_HEADER);
        let start = memchr::memrchr(b'\n', &self.tail[n..]).map_or(n, |i| n + i + 1);
        if let Some(i) = memchr::memchr(b':', &self.tail[start..]) {
            self.tail.drain(..start + i);
        } else {
            self.tail.clear();
        }
        None
    }
}

fn detect(bytes: &[u8]) -> Option<(usize, Request)> {
    for pos in memchr::memmem::find_iter(bytes, MAGIC) {
        let line = &bytes[pos + MAGIC.len()..];
        let Some(end) = memchr::memchr(b'\n', &line[..line.len().min(MAX_HEADER - MAGIC.len())])
        else {
            continue;
        };
        if let Some(request) = Request::parse(&line[..end]) {
            return Some((pos, request));
        }
    }
    None
}

fn frame(kind: &str, data: &[u8], newline: &str) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(data).expect("in-memory encoder");
    let payload = B64.encode(enc.finish().expect("in-memory encoder"));
    format!("#{kind}:{payload}{newline}").into_bytes()
}

fn decode(data: &[u8], limit: usize) -> ZResult<Vec<u8>> {
    let bytes = B64.decode(data).map_err(|_| error("无效的 Base64 数据"))?;
    let mut out = Vec::new();
    ZlibDecoder::new(&bytes[..])
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| error("无效的压缩数据"))?;
    if out.len() > limit {
        return Err(error("数据超过长度限制"));
    }
    Ok(out)
}

fn error(message: &str) -> ZError {
    ZError::Protocol(message.into())
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Config {
    binary: bool,
    directory: bool,
    bufsize: usize,
    tmux_output_junk: bool,
}

#[derive(Serialize, Deserialize)]
struct Name {
    path_id: usize,
    path_name: Vec<String>,
    is_dir: bool,
}

/// tmux can interleave pairs of status updates with a protocol frame.
fn strip_status(line: &mut Vec<u8>) {
    const START: &[u8] = b"\x1bP=";
    let mut from = 0;
    let mut to = 0;
    while let Some(n) = memchr::memmem::find(&line[from..], START) {
        line.copy_within(from..from + n, to);
        to += n;
        from += n + START.len();
        let Some(mid) = memchr::memmem::find(&line[from..], START) else {
            line.truncate(to);
            return;
        };
        from += mid + START.len();
        let Some(end) = memchr::memmem::find(&line[from..], b"\x1b\\") else {
            line.truncate(to);
            return;
        };
        from += end + 2;
    }
    if from != 0 {
        line.copy_within(from.., to);
        line.truncate(to + line.len() - from);
    }
}

struct Session<'a> {
    io: &'a mut Transfer,
    request: Request,
    config: Config,
}

impl Session<'_> {
    fn send(&self, kind: &str, data: &[u8]) {
        self.io.send(&frame(kind, data, self.request.newline()));
    }

    fn number(&self, kind: &str, n: u64) {
        self.io
            .send(format!("#{kind}:{n}{}", self.request.newline()).as_bytes());
    }

    fn read(&mut self, expected: &str, limit: usize) -> ZResult<Vec<u8>> {
        let mut line = Vec::new();
        let mut total = 0;
        let junk = self.config.tmux_output_junk || self.request.windows || expected == "CFG";
        let delimiter = if self.request.windows { b'!' } else { b'\n' };
        loop {
            if self.io.cancel.load(Ordering::Acquire) {
                return Err(ZError::Cancelled);
            }
            // Search a whole contiguous slice at a time. Large DATA frames must
            // not pay for a clock read and a timeout per byte.
            if self.io.buf.is_empty() {
                let first = self.io.next(Duration::from_secs(30))?;
                self.io.buf.push_front(first);
            }
            let (head, tail) = self.io.buf.as_slices();
            let buf = if head.is_empty() { tail } else { head };
            let end = memchr::memchr2(delimiter, 3, buf);
            let n = end.unwrap_or(buf.len());
            if end.is_some() && buf[n] == 3 {
                return Err(ZError::Cancelled);
            }
            total += n + 1;
            if total > limit * 2 + MAX_META {
                return Err(error("数据帧过长"));
            }
            line.extend_from_slice(&buf[..n]);
            self.io.buf.drain(..n + usize::from(end.is_some()));
            if end.is_none() {
                continue;
            }
            if line.last() == Some(&b'\r') {
                line.pop();
                if self.config.tmux_output_junk {
                    continue;
                }
            }
            if junk {
                strip_status(&mut line);
                let Some(i) = memchr::memrchr(b'#', &line) else {
                    line.clear();
                    continue;
                };
                line.drain(..i);
            }
            break;
        }
        let colon = memchr::memchr(b':', &line).ok_or_else(|| error("无效的数据帧"))?;
        let (kind, data) = (&line[..colon], &line[colon + 1..]);
        let kind = kind.strip_prefix(b"#").ok_or_else(|| error("缺少帧头"))?;
        if matches!(kind, b"fail" | b"FAIL" | b"EXIT") {
            let message = decode(data, MAX_META)?;
            return Err(ZError::Remote(
                String::from_utf8_lossy(&message).into_owned(),
            ));
        }
        if kind != expected.as_bytes() {
            return Err(error(&format!("未收到 {expected} 帧")));
        }
        Ok(data.to_vec())
    }

    fn bytes(&mut self, kind: &str, max: usize) -> ZResult<Vec<u8>> {
        decode(&self.read(kind, max)?, max)
    }

    fn integer(&mut self, kind: &str) -> ZResult<u64> {
        let value = self.read(kind, 20)?;
        std::str::from_utf8(&value)
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| error("无效的数值"))
    }

    fn ack(&mut self, expected: u64) -> ZResult<()> {
        if self.integer("SUCC")? != expected {
            return Err(error("确认长度不符"));
        }
        Ok(())
    }

    fn upload(&mut self, paths: &[PathBuf]) -> ZResult<Vec<PathBuf>> {
        let mut entries = Vec::new();
        for (id, path) in paths.iter().enumerate() {
            add_entry(&mut entries, path, id, &[], self.config.directory)?;
        }
        let count = entries.len();
        self.number("NUM", count as u64);
        self.ack(count as u64)?;
        let chunk = match self.config.bufsize {
            0 => 256 * 1024,
            n => n.min(256 * 1024),
        };
        let mut buf = vec![0; chunk];
        let mut sent = Vec::new();
        for (i, (path, name)) in entries.into_iter().enumerate() {
            let file_name = name.path_name.last().unwrap().clone();
            if self.config.directory {
                self.send("NAME", &serde_json::to_vec(&name).unwrap());
            } else {
                self.send("NAME", file_name.as_bytes());
            }
            let _remote_name = self.bytes("SUCC", MAX_META)?;
            if name.is_dir {
                continue;
            }
            let mut file = File::open(&path)?;
            let size = file.metadata()?.len();
            self.number("SIZE", size);
            self.ack(size)?;
            let mut progress = Progress {
                file_name,
                file_count: count,
                file_index: i + 1,
                total: size,
                transferred: 0,
            };
            self.io.report(progress.clone(), true);
            let mut md5 = Md5::new();
            while progress.transferred < size {
                let n = (size - progress.transferred).min(chunk as u64) as usize;
                file.read_exact(&mut buf[..n])?;
                self.send("DATA", &buf[..n]);
                md5.update(&buf[..n]);
                self.ack(n as u64)?;
                progress.transferred += n as u64;
                self.io.report(progress.clone(), false);
            }
            let digest = md5.finalize();
            self.send("MD5", &digest);
            if self.bytes("SUCC", 16)?[..] != digest[..] {
                return Err(error("MD5 校验失败"));
            }
            self.io.report(progress, true);
            sent.push(path);
        }
        Ok(sent)
    }

    fn download(&mut self, dir: &Path, conflict: Policy, ask: &mut AskConflict<'_>) -> ZResult<Vec<PathBuf>> {
        fs::create_dir_all(dir)?;
        let count = self.integer("NUM")?;
        if count > 1_000_000 {
            return Err(error("文件数量超限"));
        }
        self.number("SUCC", count);
        let mut saved = Vec::new();
        for i in 0..count as usize {
            let raw = self.bytes("NAME", MAX_META)?;
            let name: Name = if self.config.directory {
                serde_json::from_slice(&raw).map_err(|_| error("无效的目录信息"))?
            } else {
                Name {
                    path_id: i,
                    path_name: vec![String::from_utf8(raw).map_err(|_| error("无效的文件名"))?],
                    is_dir: false,
                }
            };
            let parts = &name.path_name;
            if parts.is_empty()
                || parts.len() > 128
                || !parts.iter().all(|part| valid_receive_name(part))
            {
                return Err(error("无效的接收路径"));
            }
            let mut parent = dir.to_path_buf();
            for component in &parts[..parts.len() - usize::from(!name.is_dir)] {
                parent.push(component);
                match fs::create_dir(&parent) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        if !plain_dir(&parent.symlink_metadata()?) {
                            return Err(error("目标路径不是普通目录"));
                        }
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            if name.is_dir {
                self.send("SUCC", parts[0].as_bytes());
                continue;
            }
            let file_name = parts.last().unwrap().clone();
            let target = ReceiveTarget::choose(&parent, file_name.clone(), None, conflict, ask)?;
            // v1 has no per-file skip. Drain and verify it without creating a file.
            let mut temp = target
                .as_ref()
                .map(|_| tempfile::NamedTempFile::new_in(&parent))
                .transpose()?;
            let local = target
                .as_ref()
                .and_then(|t| t.path.file_name()?.to_str())
                .unwrap_or(&file_name);
            self.send(
                "SUCC",
                if parts.len() == 1 { local } else { &parts[0] }.as_bytes(),
            );
            let size = self.integer("SIZE")?;
            self.number("SUCC", size);
            let mut progress = Progress {
                file_name: local.to_owned(),
                file_count: count as usize,
                file_index: i + 1,
                total: size,
                transferred: 0,
            };
            self.io.report(progress.clone(), true);
            let mut md5 = Md5::new();
            while progress.transferred < size {
                let max = (size - progress.transferred).min(MAX_DATA as u64) as usize;
                let data = self.bytes("DATA", max)?;
                if data.is_empty() {
                    return Err(error("空数据块"));
                }
                if let Some(f) = &mut temp {
                    f.write_all(&data)?;
                }
                md5.update(&data);
                self.number("SUCC", data.len() as u64);
                progress.transferred += data.len() as u64;
                self.io.report(progress.clone(), false);
            }
            let digest = md5.finalize();
            if self.bytes("MD5", 16)?[..] != digest[..] {
                return Err(error("MD5 校验失败"));
            }
            if let (Some(target), Some(mut file)) = (target, temp) {
                file.flush()?;
                if let Some(path) = target.save(file, ask)? {
                    saved.push(path);
                }
            }
            self.io.report(progress, true);
            self.send("SUCC", &digest);
        }
        Ok(saved)
    }
}

fn plain_dir(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Reject junctions as well as symlinks.
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_dir()
}

fn add_entry(
    entries: &mut Vec<(PathBuf, Name)>,
    path: &Path,
    id: usize,
    parents: &[String],
    directory: bool,
) -> ZResult<()> {
    let meta = path.symlink_metadata()?;
    let is_dir = directory && plain_dir(&meta);
    if !meta.is_file() && !is_dir {
        return Err(error("请选择普通文件或目录"));
    }
    let mut parts = parents.to_vec();
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| error("无效的上传文件名"))?;
    parts.push(name.into());
    if parts.len() > 128 || !valid_receive_name(name) {
        return Err(error("无效的上传路径"));
    }
    entries.push((
        path.to_owned(),
        Name {
            path_id: id,
            path_name: parts.clone(),
            is_dir,
        },
    ));
    if is_dir {
        for child in fs::read_dir(path)? {
            add_entry(entries, &child?.path(), id, &parts, directory)?;
        }
    }
    Ok(())
}

pub fn run(
    io: &mut Transfer,
    request: Request,
    files: &[PathBuf],
    dir: &Path,
    conflict: Policy,
    ask: &mut AskConflict<'_>,
) -> ZResult<Vec<PathBuf>> {
    let mut session = Session {
        io,
        request,
        config: Config::default(),
    };
    session.io.send(&request.action(true));
    let result = (|| {
        session.config = serde_json::from_slice(&session.bytes("CFG", MAX_META)?)
            .map_err(|_| error("无效的传输配置"))?;
        if session.config.binary {
            return Err(error("对方未接受 Base64 模式"));
        }
        match request.direction {
            Direction::Receive => session.download(dir, conflict, ask),
            Direction::Send => session.upload(files),
        }
    })();
    match &result {
        Ok(paths) => session.send(
            "EXIT",
            format!("Transferred {} file(s)", paths.len()).as_bytes(),
        ),
        Err(ZError::Remote(_) | ZError::Closed) => {}
        Err(_) => session.send("fail", b"Transfer stopped"),
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zmodem::ConflictAnswer;
    use std::sync::{mpsc, Arc};

    #[test]
    fn fragmented_markers_and_negative_cases() {
        for (mode, direction, directory) in [
            ("S", Direction::Receive, false),
            ("R", Direction::Send, false),
            ("D", Direction::Send, true),
        ] {
            let wire =
                format!("shell\r\n\x1b7::TRZSZ:TRANSFER:{mode}:1.1.8:1234567890120:1234\r\n");
            for size in 1..=wire.len() {
                let mut detector = Detector::default();
                let (_, req) = wire
                    .as_bytes()
                    .chunks(size)
                    .find_map(|chunk| detector.feed(chunk))
                    .unwrap();
                assert_eq!(
                    req,
                    Request {
                        direction,
                        directory,
                        windows: false
                    }
                );
            }
        }
        for line in [
            "::TRZSZ:TRANSFER:F:1.1.8\n",
            "::TRZSZ:TRANSFER:R:1.2.x\n",
            "::TRZSZ:TRANSFER:S:1.1.8:abc\n",
            "::TRZSZ:TRANSFER:S:1.1.8",
        ] {
            assert!(Detector::default().feed(line.as_bytes()).is_none());
        }
        let req = Request::parse(b"R:1.1.8:1234567890110").unwrap();
        assert!(req.action(false).ends_with(b"!\n"));
    }

    fn transfer(wire: Vec<u8>) -> (Transfer, mpsc::Receiver<Vec<u8>>) {
        let (_, rx) = mpsc::channel();
        let (tx, out) = mpsc::channel();
        (
            Transfer::new(
                rx,
                wire,
                Box::new(move |b| tx.send(b.to_vec()).unwrap()),
                Arc::default(),
                Box::new(|_| {}),
            ),
            out,
        )
    }

    #[test]
    fn download_validates_before_publishing_and_skips_individual_files() {
        for valid in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let old = dir.path().join("old");
            let second = dir.path().join("second");
            fs::write(&old, "keep").unwrap();
            fs::write(&second, "original").unwrap();
            let mut wire = frame("CFG", b"{}", "\n");
            wire.extend(b"#NUM:2\n");
            for name in ["old", "second"] {
                wire.extend(frame("NAME", name.as_bytes(), "\n"));
                wire.extend(b"#SIZE:3\n");
                wire.extend(frame("DATA", b"new", "\n"));
                let digest = Md5::digest(if valid || name == "old" {
                    b"new"
                } else {
                    b"bad"
                });
                wire.extend(frame("MD5", &digest, "\n"));
            }
            let (mut io, out) = transfer(wire);
            let req = Request::parse(b"S:1.1.8").unwrap();
            let result = run(&mut io, req, &[], dir.path(), Policy::Newer, &mut |path, _, _| {
                Ok(if path == old {
                    ConflictAnswer::Skip
                } else {
                    ConflictAnswer::Overwrite
                })
            });
            assert_eq!(fs::read(old).unwrap(), b"keep");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
            let last = out.try_iter().last().unwrap();
            if valid {
                assert_eq!(result.unwrap(), [second.clone()]);
                assert_eq!(fs::read(second).unwrap(), b"new");
                assert!(last.starts_with(b"#EXIT:"));
            } else {
                assert!(matches!(result, Err(ZError::Protocol(_))));
                assert_eq!(fs::read(second).unwrap(), b"original");
                assert!(last.starts_with(b"#fail:"));
            }
        }
    }

    #[test]
    fn rejects_unsafe_paths_and_excess_data() {
        let dir = tempfile::tempdir().unwrap();
        let mut wire = frame("CFG", br#"{"directory":true}"#, "\n");
        wire.extend(b"#NUM:1\n");
        wire.extend(frame(
            "NAME",
            br#"{"path_id":0,"path_name":["..","escape"],"is_dir":false}"#,
            "\n",
        ));
        let (mut io, _out) = transfer(wire);
        let req = Request::parse(b"S:1.1.8").unwrap();
        assert!(matches!(
            run(&mut io, req, &[], dir.path(), Policy::Ask, &mut |_, _, _| panic!()),
            Err(ZError::Protocol(_))
        ));
        let encoded = frame("DATA", b"oversize", "\n");
        assert!(decode(&encoded[6..encoded.len() - 1], 3).is_err());
    }

    #[test]
    fn ignores_interleaved_tmux_status_and_wraps() {
        let (mut io, _out) =
            transfer(b"\x1b[H#SUCC:12\r\n3\x1bP=abc\x1b\\\x1bP=end\x1b\\4\n".to_vec());
        let mut session = Session {
            io: &mut io,
            request: Request::parse(b"R:1.1.8").unwrap(),
            config: Config {
                tmux_output_junk: true,
                ..Config::default()
            },
        };
        assert_eq!(session.integer("SUCC").unwrap(), 1234);
    }

    #[test]
    fn sends_empty_and_binary_files_with_acknowledgements() {
        let dir = tempfile::tempdir().unwrap();
        let files = [dir.path().join("empty"), dir.path().join("data")];
        let mut wire = frame("CFG", br#"{"bufsize":2}"#, "\n");
        wire.extend(b"#SUCC:2\n");
        for (path, data) in files.iter().zip([&b""[..], &b"\xff\0a"[..]]) {
            fs::write(path, data).unwrap();
            wire.extend(frame("SUCC", b"name", "\n"));
            wire.extend(format!("#SUCC:{}\n", data.len()).as_bytes());
            for chunk in data.chunks(2) {
                wire.extend(format!("#SUCC:{}\n", chunk.len()).as_bytes());
            }
            wire.extend(frame("SUCC", &Md5::digest(data), "\n"));
        }
        let (mut io, out) = transfer(wire);
        let req = Request::parse(b"R:1.1.8").unwrap();
        assert_eq!(
            run(&mut io, req, &files, dir.path(), Policy::Ask, &mut |_, _, _| panic!()).unwrap(),
            files
        );
        let chunks: Vec<_> = out
            .try_iter()
            .filter(|b| b.starts_with(b"#DATA:"))
            .collect();
        assert_eq!(
            chunks,
            [frame("DATA", b"\xff\0", "\n"), frame("DATA", b"a", "\n")]
        );
    }
}
