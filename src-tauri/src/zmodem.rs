//! ZModem file transfer, compatible with lrzsz `rz` / `sz` on the remote side.
//!
//! `sz file` on the remote sends ZRQINIT → we receive files into a folder.
//! `rz` on the remote sends ZRINIT → we send files picked by the user.

pub mod trzsz;

use crate::transfer::{decide, unix_secs, Policy, Resolution};

use std::collections::VecDeque;
use std::fs::File;
use std::io::ErrorKind;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const ZPAD: u8 = b'*';
const ZDLE: u8 = 0x18; // also CAN
const ZBIN: u8 = b'A';
const ZHEX: u8 = b'B';
const ZBIN32: u8 = b'C';

pub const ZRQINIT: u8 = 0;
pub const ZRINIT: u8 = 1;
const ZSINIT: u8 = 2;
const ZACK: u8 = 3;
const ZFILE: u8 = 4;
const ZSKIP: u8 = 5;
// ZFILE ZF1 management flags. Never offer ZMCLOB without an explicit decision.
const ZMPROT: u8 = 7;
const ZMCLOB: u8 = 4;
const ZNAK: u8 = 6;
const ZABORT: u8 = 7;
const ZFIN: u8 = 8;
const ZRPOS: u8 = 9;
const ZDATA: u8 = 10;
const ZEOF: u8 = 11;
const ZFERR: u8 = 12;
const ZCRC: u8 = 13;
const ZCAN: u8 = 16;

const ZCRCE: u8 = b'h';
const ZCRCG: u8 = b'i';
const ZCRCQ: u8 = b'j';
const ZCRCW: u8 = b'k';

const CANFDX: u8 = 0x01;
const CANOVIO: u8 = 0x02;
const CANFC32: u8 = 0x20;

const BLOCK: usize = 4096;
/// Subpackets per ZCRCW window when sending (window = 128 KiB).
const WINDOW_PACKETS: usize = 32;
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RETRIES: usize = 10;

/// What the remote asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Remote runs `sz`: it sends, we receive.
    Receive,
    /// Remote runs `rz`: it receives, we send.
    Send,
}

/// Finds the ZRQINIT / ZRINIT hex header that starts a transfer in terminal output.
#[derive(Default)]
pub struct Detector {
    pub trzsz: trzsz::Detector,
    tail: Vec<u8>,
}

impl Detector {
    /// Returns the offset in `data` where the transfer starts and its direction.
    ///
    /// Runs on every chunk of terminal output, so the chunk is searched in place (memchr)
    /// instead of being copied: only a header split across chunks needs the carried tail.
    pub fn feed(&mut self, data: &[u8]) -> Option<(usize, Direction)> {
        const PAT: &[u8] = b"**\x18B0";
        fn header(w: &[u8]) -> Option<Direction> {
            match (w.starts_with(PAT), w.get(PAT.len())) {
                (true, Some(b'0')) => Some(Direction::Receive),
                (true, Some(b'1')) => Some(Direction::Send),
                _ => None,
            }
        }
        // A header starting in the tail carried from the last chunk (at most PAT.len() bytes).
        let carried = self.tail.len();
        if carried > 0 {
            let mut joined = std::mem::take(&mut self.tail);
            joined.extend_from_slice(&data[..data.len().min(PAT.len())]);
            if let Some(dir) = (0..carried).find_map(|i| header(&joined[i..])) {
                return Some((0, dir));
            }
            joined.truncate(carried);
            self.tail = joined;
        }
        for pos in memchr::memmem::find_iter(data, PAT) {
            if let Some(dir) = header(&data[pos..]) {
                return Some((pos, dir));
            }
        }
        // Keep the last PAT.len() bytes of the stream: a header may start there.
        if data.len() >= PAT.len() {
            self.tail.clear();
            self.tail.extend_from_slice(&data[data.len() - PAT.len()..]);
        } else {
            self.tail.extend_from_slice(data);
            let excess = self.tail.len().saturating_sub(PAT.len());
            self.tail.drain(..excess);
        }
        None
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub file_name: String,
    pub file_index: usize,
    pub file_count: usize,
    pub transferred: u64,
    pub total: u64,
}

#[derive(Debug)]
pub enum ZError {
    Timeout,
    Cancelled,
    Closed,
    Protocol(String),
    Remote(String),
    Io(std::io::Error),
}

impl std::fmt::Display for ZError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ZError::Timeout => write!(f, "对方长时间无响应"),
            ZError::Cancelled => write!(f, "传输已取消"),
            ZError::Closed => write!(f, "连接已断开"),
            ZError::Protocol(m) => write!(f, "协议错误: {}", m),
            ZError::Remote(m) => write!(f, "对方终止传输: {}", m),
            ZError::Io(e) => write!(f, "文件读写失败: {}", e),
        }
    }
}

impl From<std::io::Error> for ZError {
    fn from(e: std::io::Error) -> Self {
        ZError::Io(e)
    }
}

type ZResult<T> = Result<T, ZError>;

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum ConflictAnswer {
    Overwrite,
    Rename { name: String },
    Skip,
    Cancel,
}

fn resolve_conflict(
    decision: Option<Resolution>,
    path: &Path,
    suggested: impl FnOnce() -> ZResult<String>,
    can_overwrite: bool,
    ask: &mut AskConflict<'_>,
) -> ZResult<ConflictAnswer> {
    match decision {
        None => ask(path, &suggested()?, can_overwrite),
        Some(Resolution::Overwrite) => Ok(ConflictAnswer::Overwrite),
        Some(Resolution::Rename) => Ok(ConflictAnswer::Rename { name: suggested()? }),
        Some(Resolution::Skip) => Ok(ConflictAnswer::Skip),
    }
}

pub fn valid_receive_name(name: &str) -> bool {
    let device = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    !name.is_empty() && !name.ends_with([' ', '.'])
        && !name.chars().any(|ch| ch.is_control() || r#"/\<>:"|?*"#.contains(ch))
        && !matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        && !device.strip_prefix("COM").or_else(|| device.strip_prefix("LPT"))
            .is_some_and(|suffix| matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
}

pub(crate) type AskConflict<'a> = dyn FnMut(&Path, &str, bool) -> ZResult<ConflictAnswer> + 'a;

pub(crate) struct ReceiveTarget {
    pub(crate) path: PathBuf,
    overwrite: bool,
    source_mtime: Option<u64>,
    conflict: Policy,
}

impl ReceiveTarget {
    pub(crate) fn choose(
        dir: &Path, mut name: String, source_mtime: Option<u64>, conflict: Policy, ask: &mut AskConflict<'_>,
    ) -> ZResult<Option<Self>> {
        loop {
            if !valid_receive_name(&name) {
                return Err(ZError::Protocol("无效的接收文件名".into()));
            }
            let path = dir.join(&name);
            let metadata = match path.symlink_metadata() {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    return Ok(Some(Self { path, overwrite: false, source_mtime, conflict }));
                }
                Err(error) => return Err(error.into()),
            };
            let dest_mtime = unix_secs(metadata.modified());
            let can_overwrite = metadata.is_file();
            let decision = match (conflict, source_mtime, dest_mtime, can_overwrite) {
                (Policy::Newer, None, _, _) | (Policy::Newer, _, None, _) | (Policy::Newer, _, _, false) => None,
                _ => decide(conflict, source_mtime, dest_mtime),
            };
            match resolve_conflict(decision, &path, || Ok(suggested_name(dir, &name)?), can_overwrite, ask)? {
                ConflictAnswer::Overwrite if can_overwrite => {
                    return Ok(Some(Self { path, overwrite: true, source_mtime, conflict }));
                }
                ConflictAnswer::Overwrite => return Err(ZError::Protocol("只能覆盖普通文件".into())),
                ConflictAnswer::Rename { name: new_name } => name = new_name,
                ConflictAnswer::Skip => return Ok(None),
                ConflictAnswer::Cancel => return Err(ZError::Cancelled),
            }
        }
    }

    pub(crate) fn save(mut self, file: tempfile::NamedTempFile, ask: &mut AskConflict<'_>) -> ZResult<Option<PathBuf>> {
        let mut temp = file.into_temp_path();
        loop {
            if self.overwrite {
                temp.persist(&self.path).map_err(|err| err.error)?;
                return Ok(Some(self.path));
            }
            match temp.persist_noclobber(&self.path) {
                Ok(()) => return Ok(Some(self.path)),
                Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {
                    temp = err.path;
                    let name = self.path.file_name().unwrap().to_string_lossy().into_owned();
                    let Some(target) = Self::choose(self.path.parent().unwrap(), name, self.source_mtime, self.conflict, ask)? else { return Ok(None); };
                    self = target;
                }
                Err(err) => return Err(err.error.into()),
            }
        }
    }
}

// ---------------------------------------------------------------- CRC

pub(crate) fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

// ---------------------------------------------------------------- encoding

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    kind: u8,
    data: [u8; 4],
}

impl Header {
    fn new(kind: u8, data: [u8; 4]) -> Self {
        Self { kind, data }
    }
    fn pos(kind: u8, pos: u32) -> Self {
        Self { kind, data: pos.to_le_bytes() }
    }
    fn position(&self) -> u32 {
        u32::from_le_bytes(self.data)
    }
    /// ZF0 flags byte.
    fn zf0(&self) -> u8 {
        self.data[3]
    }
}

fn push_escaped(out: &mut Vec<u8>, b: u8) {
    match b {
        ZDLE | 0x10 | 0x90 | 0x11 | 0x91 | 0x13 | 0x93 | 0x0d | 0x8d => {
            out.push(ZDLE);
            out.push(b ^ 0x40);
        }
        0x7f => {
            out.push(ZDLE);
            out.push(b'l');
        }
        0xff => {
            out.push(ZDLE);
            out.push(b'm');
        }
        _ => out.push(b),
    }
}

fn hex_header(h: Header) -> Vec<u8> {
    let mut raw = vec![h.kind];
    raw.extend_from_slice(&h.data);
    let crc = crc16(&raw);
    raw.extend_from_slice(&crc.to_be_bytes());
    let mut out = vec![ZPAD, ZPAD, ZDLE, ZHEX];
    for b in raw {
        out.extend_from_slice(format!("{:02x}", b).as_bytes());
    }
    out.extend_from_slice(b"\r\x8a");
    if h.kind != ZFIN && h.kind != ZACK {
        out.push(0x11);
    }
    out
}

fn bin_header(h: Header, use_crc32: bool) -> Vec<u8> {
    let mut raw = vec![h.kind];
    raw.extend_from_slice(&h.data);
    let mut out = vec![ZPAD, ZDLE, if use_crc32 { ZBIN32 } else { ZBIN }];
    for &b in &raw {
        push_escaped(&mut out, b);
    }
    if use_crc32 {
        for b in crc32(&raw).to_le_bytes() {
            push_escaped(&mut out, b);
        }
    } else {
        for b in crc16(&raw).to_be_bytes() {
            push_escaped(&mut out, b);
        }
    }
    out
}

fn subpacket(data: &[u8], end: u8, use_crc32: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() * 11 / 10 + 12);
    for &b in data {
        push_escaped(&mut out, b);
    }
    out.push(ZDLE);
    out.push(end);
    let mut covered = data.to_vec();
    covered.push(end);
    if use_crc32 {
        for b in crc32(&covered).to_le_bytes() {
            push_escaped(&mut out, b);
        }
    } else {
        for b in crc16(&covered).to_be_bytes() {
            push_escaped(&mut out, b);
        }
    }
    if end == ZCRCW {
        out.push(0x11);
    }
    out
}

/// Bytes that make the remote `rz` / `sz` abort.
pub fn cancel_sequence() -> Vec<u8> {
    let mut v = vec![ZDLE; 8];
    v.extend_from_slice(&[0x08; 8]);
    v
}

// ---------------------------------------------------------------- transport

/// One ZModem transfer: raw bytes from the remote arrive on `rx`, replies go out via `write`.
pub struct Transfer {
    rx: Receiver<Vec<u8>>,
    buf: VecDeque<u8>,
    write: Box<dyn Fn(&[u8]) + Send>,
    cancel: Arc<AtomicBool>,
    progress: Box<dyn FnMut(&Progress) + Send>,
    last_progress: Instant,
}

enum ZByte {
    Data(u8),
    End(u8),
}

impl Transfer {
    pub fn new(
        rx: Receiver<Vec<u8>>,
        initial: Vec<u8>,
        write: Box<dyn Fn(&[u8]) + Send>,
        cancel: Arc<AtomicBool>,
        progress: Box<dyn FnMut(&Progress) + Send>,
    ) -> Self {
        Self {
            rx,
            buf: initial.into(),
            write,
            cancel,
            progress,
            last_progress: Instant::now() - Duration::from_secs(1),
        }
    }

    /// Bytes received but not consumed (e.g. the shell prompt after "OO").
    pub fn leftover(mut self) -> Vec<u8> {
        while let Ok(chunk) = self.rx.try_recv() {
            self.buf.extend(chunk);
        }
        self.buf.into_iter().collect()
    }

    fn send(&self, bytes: &[u8]) {
        (self.write)(bytes);
    }

    fn report(&mut self, p: Progress, force: bool) {
        if force || self.last_progress.elapsed() >= Duration::from_millis(150) {
            self.last_progress = Instant::now();
            (self.progress)(&p);
        }
    }

    fn next(&mut self, timeout: Duration) -> ZResult<u8> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(ZError::Cancelled);
            }
            if let Some(b) = self.buf.pop_front() {
                return Ok(b);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(ZError::Timeout);
            }
            let wait = (deadline - now).min(Duration::from_millis(200));
            match self.rx.recv_timeout(wait) {
                Ok(chunk) => self.buf.extend(chunk),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(ZError::Closed),
            }
        }
    }

    fn peek(&mut self, timeout: Duration) -> Option<u8> {
        if self.buf.is_empty() {
            if let Ok(chunk) = self.rx.recv_timeout(timeout) {
                self.buf.extend(chunk);
            }
        }
        self.buf.front().copied()
    }

    fn zdl_read(&mut self, t: Duration) -> ZResult<ZByte> {
        loop {
            let c = self.next(t)?;
            match c {
                ZDLE => {}
                0x11 | 0x13 | 0x91 | 0x93 => continue,
                _ => return Ok(ZByte::Data(c)),
            }
            let mut cans = 1;
            loop {
                let c2 = self.next(t)?;
                match c2 {
                    ZDLE => {
                        cans += 1;
                        if cans >= 5 {
                            return Err(ZError::Cancelled);
                        }
                    }
                    0x11 | 0x13 | 0x91 | 0x93 => {}
                    ZCRCE | ZCRCG | ZCRCQ | ZCRCW => return Ok(ZByte::End(c2)),
                    b'l' => return Ok(ZByte::Data(0x7f)),
                    b'm' => return Ok(ZByte::Data(0xff)),
                    _ if c2 & 0x60 == 0x40 => return Ok(ZByte::Data(c2 ^ 0x40)),
                    _ => return Err(ZError::Protocol(format!("错误的转义字节 0x{:02x}", c2))),
                }
            }
        }
    }

    fn zdl_data(&mut self, t: Duration) -> ZResult<u8> {
        match self.zdl_read(t)? {
            ZByte::Data(b) => Ok(b),
            ZByte::End(_) => Err(ZError::Protocol("帧头中出现了数据包结束符".into())),
        }
    }

    fn hex_byte(&mut self, t: Duration) -> ZResult<u8> {
        let mut v = 0u8;
        for _ in 0..2 {
            let c = self.next(t)? & 0x7f;
            let d = (c as char)
                .to_digit(16)
                .ok_or_else(|| ZError::Protocol("十六进制帧头格式错误".into()))?;
            v = (v << 4) | d as u8;
        }
        Ok(v)
    }

    /// Read the next header. Returns the header and whether it used CRC-32.
    /// Damaged headers (bad CRC) are reported as `Ok(None)`.
    fn read_header(&mut self, t: Duration) -> ZResult<Option<(Header, bool)>> {
        let mut cans = 0;
        let mut skipped = 0usize;
        loop {
            let c = self.next(t)?;
            if c == ZDLE {
                cans += 1;
                if cans >= 5 {
                    return Err(ZError::Cancelled);
                }
                continue;
            }
            cans = 0;
            if c != ZPAD && c != (ZPAD | 0x80) {
                skipped += 1;
                if skipped > 64 * 1024 {
                    return Err(ZError::Protocol("长时间收不到有效帧头".into()));
                }
                continue;
            }
            let mut c = self.next(t)?;
            while c == ZPAD || c == (ZPAD | 0x80) {
                c = self.next(t)?;
            }
            if c != ZDLE {
                continue;
            }
            let format = self.next(t)?;
            let mut raw = [0u8; 5];
            let ok = match format {
                ZHEX => {
                    for b in raw.iter_mut() {
                        *b = self.hex_byte(t)?;
                    }
                    let crc = u16::from_be_bytes([self.hex_byte(t)?, self.hex_byte(t)?]);
                    // Swallow the CR LF (XON) that follows a hex header.
                    for _ in 0..3 {
                        match self.peek(Duration::from_millis(20)) {
                            Some(b'\r') | Some(b'\n') | Some(0x8a) | Some(0x8d) | Some(0x11) => {
                                self.buf.pop_front();
                            }
                            _ => break,
                        }
                    }
                    crc16(&raw) == crc
                }
                ZBIN => {
                    for b in raw.iter_mut() {
                        *b = self.zdl_data(t)?;
                    }
                    let crc = u16::from_be_bytes([self.zdl_data(t)?, self.zdl_data(t)?]);
                    crc16(&raw) == crc
                }
                ZBIN32 => {
                    for b in raw.iter_mut() {
                        *b = self.zdl_data(t)?;
                    }
                    let mut c4 = [0u8; 4];
                    for b in c4.iter_mut() {
                        *b = self.zdl_data(t)?;
                    }
                    crc32(&raw) == u32::from_le_bytes(c4)
                }
                _ => continue,
            };
            if !ok {
                return Ok(None);
            }
            let header = Header::new(raw[0], [raw[1], raw[2], raw[3], raw[4]]);
            if header.kind == ZCAN || header.kind == ZABORT {
                return Err(ZError::Cancelled);
            }
            return Ok(Some((header, format == ZBIN32)));
        }
    }

    /// Read one data subpacket. `Ok(None)` means a CRC error.
    fn read_subpacket(&mut self, use_crc32: bool, t: Duration) -> ZResult<Option<(Vec<u8>, u8)>> {
        let mut data = Vec::with_capacity(BLOCK);
        loop {
            match self.zdl_read(t)? {
                ZByte::Data(b) => {
                    if data.len() > 64 * 1024 {
                        return Err(ZError::Protocol("数据包过长".into()));
                    }
                    data.push(b);
                }
                ZByte::End(end) => {
                    let mut covered = data.clone();
                    covered.push(end);
                    let ok = if use_crc32 {
                        let mut c4 = [0u8; 4];
                        for b in c4.iter_mut() {
                            *b = self.zdl_data(t)?;
                        }
                        crc32(&covered) == u32::from_le_bytes(c4)
                    } else {
                        let crc = u16::from_be_bytes([self.zdl_data(t)?, self.zdl_data(t)?]);
                        crc16(&covered) == crc
                    };
                    return Ok(if ok { Some((data, end)) } else { None });
                }
            }
        }
    }

    pub fn abort(&self) {
        self.send(&cancel_sequence());
    }

    // ------------------------------------------------------------ receive

    /// Receive every file the remote `sz` sends into `dir`. Returns the saved paths.
    pub fn receive(
        &mut self, dir: &Path, conflict: Policy, mut ask: impl FnMut(&Path, &str, bool) -> ZResult<ConflictAnswer>,
    ) -> ZResult<Vec<PathBuf>> {
        std::fs::create_dir_all(dir)?;
        let zrinit = hex_header(Header::new(ZRINIT, [0, 0, 0, CANFDX | CANOVIO | CANFC32]));
        self.send(&zrinit);
        let mut last_zrinit = Instant::now();
        let mut saved = Vec::new();
        let mut current: Option<(tempfile::NamedTempFile, ReceiveTarget, String, u64)> = None;
        let mut offset: u64 = 0;
        let mut index = 0usize;
        let mut retries = 0;

        loop {
            let header = match self.read_header(TIMEOUT) {
                Ok(Some(h)) => h,
                Ok(None) => {
                    self.send(&hex_header(Header::pos(ZRPOS, offset as u32)));
                    continue;
                }
                Err(ZError::Timeout) if retries < MAX_RETRIES => {
                    retries += 1;
                    if current.is_some() {
                        self.send(&hex_header(Header::pos(ZRPOS, offset as u32)));
                    } else {
                        self.send(&zrinit);
                    }
                    continue;
                }
                Err(e) => return Err(e),
            };
            retries = 0;
            let (h, crc32_frame) = header;
            match h.kind {
                ZRQINIT => {
                    if current.is_none() && last_zrinit.elapsed() > Duration::from_millis(800) {
                        self.send(&zrinit);
                        last_zrinit = Instant::now();
                    }
                }
                ZSINIT => {
                    let _ = self.read_subpacket(crc32_frame, TIMEOUT)?;
                    self.send(&hex_header(Header::new(ZACK, [0; 4])));
                }
                ZFILE => {
                    let Some((info, _)) = self.read_subpacket(crc32_frame, TIMEOUT)? else {
                        self.send(&hex_header(Header::new(ZNAK, [0; 4])));
                        continue;
                    };
                    if let Some((_, _, name, _)) = &current {
                        // Duplicate ZFILE for the file we already opened: just resync.
                        if offset == 0 && file_name_of(&info) == *name {
                            self.send(&hex_header(Header::pos(ZRPOS, 0)));
                            continue;
                        }
                    }
                    let name = file_name_of(&info);
                    let size = file_size_of(&info);
                    let Some(target) = ReceiveTarget::choose(dir, name.clone(), file_mtime_of(&info), conflict, &mut ask)? else {
                        self.send(&hex_header(Header::new(ZSKIP, [0; 4])));
                        continue;
                    };
                    let file = tempfile::NamedTempFile::new_in(dir)?;
                    index += 1;
                    current = Some((file, target, name.clone(), size));
                    offset = 0;
                    self.report(
                        Progress { file_name: name, file_index: index, file_count: 0, transferred: 0, total: size },
                        true,
                    );
                    self.send(&hex_header(Header::pos(ZRPOS, 0)));
                }
                ZDATA => {
                    let Some((file, _, name, size)) = current.as_mut() else {
                        self.send(&hex_header(Header::new(ZRINIT, [0, 0, 0, CANFDX | CANOVIO | CANFC32])));
                        continue;
                    };
                    if h.position() as u64 != offset {
                        self.send(&hex_header(Header::pos(ZRPOS, offset as u32)));
                        continue;
                    }
                    let (name, size) = (name.clone(), *size);
                    // Subpackets until a frame end that expects a header next.
                    loop {
                        let Some((data, end)) = self.read_subpacket(crc32_frame, TIMEOUT)? else {
                            self.send(&hex_header(Header::pos(ZRPOS, offset as u32)));
                            break;
                        };
                        file.write_all(&data)?;
                        offset += data.len() as u64;
                        let p = Progress { file_name: name.clone(), file_index: index, file_count: 0, transferred: offset, total: size };
                        self.report(p, false);
                        match end {
                            ZCRCG => continue,
                            ZCRCQ => {
                                self.send(&hex_header(Header::pos(ZACK, offset as u32)));
                                continue;
                            }
                            ZCRCW => {
                                self.send(&hex_header(Header::pos(ZACK, offset as u32)));
                                break;
                            }
                            _ => break, // ZCRCE
                        }
                    }
                }
                ZEOF => {
                    if current.is_some() && h.position() as u64 == offset {
                        let (mut file, target, name, size) = current.take().unwrap();
                        file.flush()?;
                        let path = target.save(file, &mut ask)?;
                        self.report(
                            Progress { file_name: name, file_index: index, file_count: 0, transferred: offset, total: size.max(offset) },
                            true,
                        );
                        if let Some(path) = path { saved.push(path); }
                        self.send(&zrinit);
                    }
                }
                ZFIN => {
                    self.send(&hex_header(Header::new(ZFIN, [0; 4])));
                    // The sender closes with "OO"; drop it if it arrives.
                    for _ in 0..2 {
                        if self.peek(Duration::from_millis(500)) == Some(b'O') {
                            self.buf.pop_front();
                        }
                    }
                    return Ok(saved);
                }
                ZFERR => return Err(ZError::Protocol("对方报告文件读写错误".into())),
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------ send

    /// Send `files` to the remote `rz`.
    pub fn send_files(
        &mut self, files: &[PathBuf], conflict: Policy, mut ask: impl FnMut(&Path, &str, bool) -> ZResult<ConflictAnswer>,
    ) -> ZResult<Vec<PathBuf>> {
        // rz does not report the target mtime and its ZMNEW also accepts equal times.
        let conflict = if conflict == Policy::Newer { Policy::Ask } else { conflict };
        // The ZRINIT that triggered us is normally already in the buffer.
        let use_crc32;
        let mut tries = 0;
        loop {
            match self.read_header(Duration::from_secs(3)) {
                Ok(Some((h, _))) if h.kind == ZRINIT => {
                    use_crc32 = h.zf0() & CANFC32 != 0;
                    break;
                }
                Ok(_) => {}
                Err(ZError::Timeout) if tries < 3 => {
                    tries += 1;
                    self.send(&hex_header(Header::new(ZRQINIT, [0; 4])));
                }
                Err(e) => return Err(e),
            }
        }

        let total_bytes: u64 = files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
        let mut bytes_left = total_bytes;
        let mut sent = Vec::new();
        for (i, path) in files.iter().enumerate() {
            let size = std::fs::metadata(path)?.len();
            if self.send_one(path, i + 1, files.len(), size, files.len() - i, bytes_left, use_crc32, conflict, &mut ask)? {
                sent.push(path.clone());
            }
            bytes_left = bytes_left.saturating_sub(size);
        }

        // Finish the session.
        for _ in 0..MAX_RETRIES {
            self.send(&hex_header(Header::new(ZFIN, [0; 4])));
            match self.read_header(Duration::from_secs(5)) {
                Ok(Some((h, _))) if h.kind == ZFIN => {
                    self.send(b"OO");
                    return Ok(sent);
                }
                Ok(_) | Err(ZError::Timeout) => continue,
                Err(e) => return Err(e),
            }
        }
        self.send(b"OO");
        Ok(sent)
    }

    #[allow(clippy::too_many_arguments)]
    fn send_one(
        &mut self,
        path: &Path,
        index: usize,
        count: usize,
        size: u64,
        files_left: usize,
        bytes_left: u64,
        crc: bool,
        conflict: Policy,
        ask: &mut AskConflict<'_>,
    ) -> ZResult<bool> {
        let original = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".into());
        let mtime = unix_secs(std::fs::metadata(path).and_then(|m| m.modified()))
            .or_else(|| unix_secs(Ok(SystemTime::now())))
            .unwrap_or(0);
        let mut file = File::open(path)?;
        let mut management = ZMPROT;
        let mut name = original.clone();
        let rename_limit = if conflict == Policy::Rename { MAX_RETRIES } else { usize::MAX };
        let mut suggestions = numbered_names(&original).take(rename_limit);
        let mut retries = 0;
        let mut pos = 'offer: loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(ZError::Cancelled);
            }
            if retries >= MAX_RETRIES {
                return Err(ZError::Timeout);
            }
            retries += 1;
            let info = format!("{name}\0{size} {mtime:o} 100644 0 {files_left} {bytes_left}\0");
            // Discard repeated ZRINITs while the user was picking a file or answering.
            self.buf.clear();
            while self.rx.try_recv().is_ok() {}
            self.report(Progress {
                file_name: name.clone(), file_index: index, file_count: count, transferred: 0, total: size,
            }, true);
            self.send(&bin_header(Header::new(ZFILE, [0, 0, management, 1]), crc));
            self.send(&subpacket(info.as_bytes(), ZCRCW, crc));
            loop {
                match self.read_header(TIMEOUT) {
                    Ok(Some((h, _))) => match h.kind {
                        ZRPOS => break 'offer h.position() as u64,
                        ZSKIP => {
                            // rz reports both a protected name and other refusals as ZSKIP.
                            let suggested = || suggestions.next()
                                .ok_or_else(|| ZError::Protocol("对方拒绝了所有自动重命名候选文件名".into()));
                            let allow = management != ZMCLOB;
                            match resolve_conflict(decide(conflict, None, None), Path::new(&name), suggested, allow, ask)? {
                                ConflictAnswer::Skip => return Ok(false),
                                ConflictAnswer::Cancel => return Err(ZError::Cancelled),
                                ConflictAnswer::Overwrite if allow => management = ZMCLOB,
                                ConflictAnswer::Overwrite => return Err(ZError::Protocol("对方拒绝覆盖".into())),
                                ConflictAnswer::Rename { name: new } => {
                                    if !valid_receive_name(&new) {
                                        return Err(ZError::Protocol("无效的上传文件名".into()));
                                    }
                                    name = new;
                                    management = ZMPROT;
                                }
                            }
                            retries = 0;
                            continue 'offer;
                        }
                        ZFERR => return Err(ZError::Protocol("对方报告文件读写错误".into())),
                        ZCRC => {
                            let mut all = Vec::new();
                            File::open(path)?.read_to_end(&mut all)?;
                            self.send(&hex_header(Header::pos(ZCRC, crc32(&all))));
                        }
                        ZNAK => continue 'offer,
                        _ => {}
                    },
                    Ok(None) | Err(ZError::Timeout) => continue 'offer,
                    Err(e) => return Err(e),
                }
            }
        };
        let progress = |t: u64| Progress { file_name: name.clone(), file_index: index, file_count: count, transferred: t, total: size };
        let mut buf = vec![0u8; BLOCK];
        'frame: loop {
            file.seek(SeekFrom::Start(pos))?;
            self.send(&bin_header(Header::pos(ZDATA, pos as u32), crc));
            let mut packets = 0;
            loop {
                if self.cancel.load(Ordering::Acquire) {
                    return Err(ZError::Cancelled);
                }
                let n = read_full(&mut file, &mut buf)?;
                let eof = n < BLOCK;
                packets += 1;
                let end = if eof {
                    ZCRCE
                } else if packets % WINDOW_PACKETS == 0 {
                    ZCRCW
                } else {
                    ZCRCG
                };
                self.send(&subpacket(&buf[..n], end, crc));
                pos += n as u64;
                self.report(progress(pos), false);

                if end == ZCRCW {
                    // Wait for the window ack before sending more.
                    match self.wait_ack(pos)? {
                        Ack::Continue => continue 'frame,
                        Ack::Reposition(p) => {
                            pos = p;
                            continue 'frame;
                        }
                    }
                }
                if eof {
                    break;
                }
            }

            // End of file: wait until the receiver confirms with ZRINIT.
            for _ in 0..MAX_RETRIES {
                self.send(&bin_header(Header::pos(ZEOF, pos as u32), crc));
                match self.read_header(TIMEOUT) {
                    Ok(Some((h, _))) => match h.kind {
                        ZRINIT => {
                            self.report(progress(pos), true);
                            return Ok(true);
                        }
                        ZRPOS => {
                            pos = h.position() as u64;
                            continue 'frame;
                        }
                        ZSKIP => return Ok(false),
                        _ => {}
                    },
                    Ok(None) | Err(ZError::Timeout) => {}
                    Err(e) => return Err(e),
                }
            }
            return Err(ZError::Timeout);
        }
    }

    fn wait_ack(&mut self, pos: u64) -> ZResult<Ack> {
        for _ in 0..MAX_RETRIES {
            match self.read_header(TIMEOUT) {
                Ok(Some((h, _))) => match h.kind {
                    ZACK if h.position() as u64 == pos => return Ok(Ack::Continue),
                    ZACK => {}
                    ZRPOS => return Ok(Ack::Reposition(h.position() as u64)),
                    _ => {}
                },
                Ok(None) => {}
                Err(ZError::Timeout) => return Ok(Ack::Reposition(pos)),
                Err(e) => return Err(e),
            }
        }
        Err(ZError::Timeout)
    }
}

enum Ack {
    Continue,
    Reposition(u64),
}

fn read_full(f: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

pub(crate) fn file_name_of(info: &[u8]) -> String {
    let raw = info.split(|&b| b == 0).next().unwrap_or(b"file");
    let name = String::from_utf8_lossy(raw).to_string();
    // Keep only the last path component and strip characters Windows rejects.
    let base = name.rsplit(['/', '\\']).next().unwrap_or("file");
    let clean: String = base
        .chars()
        .map(|c| if r#"<>:"|?*"#.contains(c) || c.is_control() { '_' } else { c })
        .collect();
    if clean.trim().is_empty() || clean == "." || clean == ".." {
        "file".into()
    } else {
        clean
    }
}

pub(crate) fn file_size_of(info: &[u8]) -> u64 {
    info.split(|&b| b == 0)
        .nth(1)
        .and_then(|meta| String::from_utf8_lossy(meta).split_whitespace().next().map(str::to_string))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

pub(crate) fn file_mtime_of(info: &[u8]) -> Option<u64> {
    let meta = std::str::from_utf8(info.split(|&b| b == 0).nth(1)?).ok()?;
    let mtime = u64::from_str_radix(meta.split_whitespace().nth(1)?, 8).ok()?;
    (mtime != 0).then_some(mtime)
}

fn numbered_names(name: &str) -> impl Iterator<Item = String> + '_ {
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or(name);
    let ext = path.extension().map(|ext| format!(".{}", ext.to_string_lossy())).unwrap_or_default();
    (1u64..).map(move |index| format!("{stem} ({index}){ext}"))
}

fn suggested_name(dir: &Path, name: &str) -> std::io::Result<String> {
    for candidate in numbered_names(name) {
        match dir.join(&candidate).symlink_metadata() {
            Ok(_) => continue,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(candidate),
            Err(error) => return Err(error),
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn test_known_lrzsz_headers() {
        // rz's ZRINIT and sz's ZRQINIT exactly as lrzsz prints them.
        assert_eq!(
            hex_header(Header::new(ZRINIT, [0, 0, 0, 0x23])),
            b"**\x18B0100000023be50\r\x8a\x11".to_vec()
        );
        assert_eq!(hex_header(Header::new(ZRQINIT, [0; 4])), b"**\x18B00000000000000\r\x8a\x11".to_vec());
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc16(b"123456789"), 0x31C3);
    }

    #[test]
    fn test_detector_across_chunks() {
        let mut d = Detector::default();
        assert!(d.feed(b"$ sz a.txt\r\nrz\r**\x18").is_none());
        let (off, dir) = d.feed(b"B00000000000000\r\x8a\x11").unwrap();
        assert_eq!((off, dir), (0, Direction::Receive));
        let mut d = Detector::default();
        let (off, dir) = d.feed(b"hello**\x18B0100000023be50").unwrap();
        assert_eq!((off, dir), (5, Direction::Send));
    }

    /// The same answers as a plain search over the whole stream, however it is chunked.
    #[test]
    fn test_detector_matches_whole_stream_search() {
        let reference = |s: &[u8]| {
            s.windows(6).position(|w| w.starts_with(b"**\x18B0") && matches!(w[5], b'0' | b'1')).map(|p| (p, s[p + 5]))
        };
        let streams: [&[u8]; 5] = [
            b"plain text only, no header at all\r\n",
            b"**\x18B0x then **\x18B01 the real one",
            b"****\x18B00000000",
            b"abc**\x18B",
            b"\x18B00 **\x18B0",
        ];
        for s in streams {
            for size in 1..=s.len() {
                let mut d = Detector::default();
                let mut found = None;
                for (i, c) in s.chunks(size).enumerate() {
                    if let Some((off, dir)) = d.feed(c) {
                        let at = i * size + off;
                        found = Some((at, if dir == Direction::Receive { b'0' } else { b'1' }));
                        break;
                    }
                }
                match (found, reference(s)) {
                    // Split across chunks: reported at the start of the chunk it ends in.
                    (Some((at, d1)), Some((p, d2))) => assert!(d1 == d2 && (at == p || (at > p && at <= p + 5)), "{s:?} {size}"),
                    (a, b) => assert_eq!(a.is_some(), b.is_some(), "{s:?} chunk {size}"),
                }
            }
        }
    }

    fn receive_fixture(
        dir: &Path, finish: bool, ask: impl FnMut(&Path, &str, bool) -> ZResult<ConflictAnswer>,
    ) -> ZResult<Vec<PathBuf>> {
        let mut wire = bin_header(Header::new(ZFILE, [0; 4]), true);
        wire.extend(subpacket(b"log.txt\x003", ZCRCW, true));
        wire.extend(bin_header(Header::pos(ZDATA, 0), true));
        wire.extend(subpacket(b"new", ZCRCE, true));
        if finish {
            wire.extend(bin_header(Header::pos(ZEOF, 3), true));
            wire.extend(bin_header(Header::pos(ZFIN, 0), true));
            wire.extend(b"OO");
        } else {
            wire.extend(bin_header(Header::pos(ZABORT, 0), true));
        }
        let (_, receiver) = mpsc::channel();
        Transfer::new(receiver, wire, Box::new(|_| {}), Arc::default(), Box::new(|_| {})).receive(dir, Policy::Ask, ask)
    }

    #[test]
    fn receive_overwrites_only_on_completion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        std::fs::write(&path, b"old").unwrap();
        let overwrite = |existing: &Path, _: &str, allowed: bool| {
            assert_eq!(existing, path);
            assert!(allowed);
            assert_eq!(std::fs::read(existing).unwrap(), b"old");
            Ok(ConflictAnswer::Overwrite)
        };
        assert!(matches!(receive_fixture(dir.path(), false, overwrite), Err(ZError::Cancelled)));
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
        assert_eq!(receive_fixture(dir.path(), true, overwrite).unwrap(), [path.clone()]);
        assert_eq!(std::fs::read(path).unwrap(), b"new");
    }

    #[test]
    fn receive_cancel_and_rename_preserve_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["log.txt", "log (1).txt", "taken.txt"] {
            std::fs::write(dir.path().join(name), b"old").unwrap();
        }
        assert!(matches!(receive_fixture(dir.path(), true, |_, _, _| Ok(ConflictAnswer::Cancel)), Err(ZError::Cancelled)));
        assert_eq!(dir.path().read_dir().unwrap().count(), 3);
        let saved = receive_fixture(dir.path(), true, |existing, suggested, _| {
            let name = if existing.ends_with("log.txt") {
                assert_eq!(suggested, "log (2).txt");
                "taken.txt"
            } else {
                assert!(existing.ends_with("taken.txt"));
                "my log.txt"
            };
            Ok(ConflictAnswer::Rename { name: name.into() })
        }).unwrap();
        assert_eq!(saved, [dir.path().join("my log.txt")]);
        assert_eq!(std::fs::read(&saved[0]).unwrap(), b"new");
        for name in ["log.txt", "log (1).txt", "taken.txt"] {
            assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), b"old");
        }
    }

    #[test]
    fn receive_rechecks_a_collision_at_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        let target = ReceiveTarget::choose(dir.path(), "log.txt".into(), None, Policy::Ask, &mut |_, _, _| panic!("no conflict yet")).unwrap().unwrap();
        let file = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        std::fs::write(&path, b"another transfer").unwrap();
        assert!(matches!(target.save(file, &mut |_, _, _| Ok(ConflictAnswer::Cancel)), Err(ZError::Cancelled)));
        assert_eq!(std::fs::read(path).unwrap(), b"another transfer");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn receive_names_cannot_escape_the_directory() {
        for name in ["", ".", "..", "../elsewhere", "C:\\out", "a:b", "NUL.txt", "LPT1", "a.", "a "] {
            assert!(!valid_receive_name(name), "{name}");
        }
        assert!(valid_receive_name("日志 (1).txt"));
    }

    #[test]
    fn send_protects_renames_overwrites_and_skips_per_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ["a.txt", "b.txt", "c.txt", "d.txt"].map(|name| dir.path().join(name));
        for path in &paths {
            std::fs::write(path, "test").unwrap();
        }
        let init = hex_header(Header::pos(ZRINIT, 0));
        let (to_client, rx) = mpsc::channel();
        let (to_peer, peer_rx) = mpsc::channel();
        let peer = std::thread::spawn(move || {
            let mut t = Transfer::new(peer_rx, vec![], Box::new(|_| {}), Arc::default(), Box::new(|_| {}));
            let short = Duration::from_secs(2);
            for (expected, flag, reject) in [
                ("a.txt", ZMPROT, true), ("a.txt", ZMCLOB, false),
                ("b.txt", ZMPROT, true), ("b (1).txt", ZMPROT, true), ("b (2).txt", ZMPROT, false),
                ("c.txt", ZMPROT, true), ("d.txt", ZMPROT, false),
            ] {
                let (header, crc) = t.read_header(short).unwrap().unwrap();
                assert_eq!(header, Header::new(ZFILE, [0, 0, flag, 1]));
                let (info, _) = t.read_subpacket(crc, short).unwrap().unwrap();
                assert_eq!(file_name_of(&info), expected);
                if reject {
                    to_client.send(hex_header(Header::pos(ZSKIP, 0))).unwrap();
                    continue;
                }
                to_client.send(hex_header(Header::pos(ZRPOS, 0))).unwrap();
                assert_eq!(t.read_header(short).unwrap().unwrap().0.kind, ZDATA);
                assert_eq!(t.read_subpacket(crc, short).unwrap().unwrap().0, b"test");
                assert_eq!(t.read_header(short).unwrap().unwrap().0.kind, ZEOF);
                to_client.send(hex_header(Header::pos(ZRINIT, 0))).unwrap();
            }
            assert_eq!(t.read_header(short).unwrap().unwrap().0.kind, ZFIN);
            to_client.send(hex_header(Header::pos(ZFIN, 0))).unwrap();
        });
        let mut t = Transfer::new(rx, init, Box::new(move |bytes| {
            let _ = to_peer.send(bytes.to_vec());
        }), Arc::default(), Box::new(|_| {}));
        let sent = t.send_files(&paths, Policy::Ask, |path, suggestion, allowed| {
            assert!(allowed);
            Ok(match path.to_str().unwrap() {
                "a.txt" => ConflictAnswer::Overwrite,
                "b.txt" | "b (1).txt" => ConflictAnswer::Rename { name: suggestion.into() },
                "c.txt" => ConflictAnswer::Skip,
                _ => panic!("unexpected conflict"),
            })
        }).unwrap();
        peer.join().unwrap();
        assert_eq!(sent, [paths[0].clone(), paths[1].clone(), paths[3].clone()]);
    }

    #[test]
    fn receive_skip_sends_zskip_and_keeps_the_next_file() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.txt");
        std::fs::write(&old, b"old").unwrap();
        let mut wire = Vec::new();
        for name in ["old.txt", "new.txt"] {
            wire.extend(bin_header(Header::new(ZFILE, [0; 4]), true));
            wire.extend(subpacket(format!("{name}\x003").as_bytes(), ZCRCW, true));
        }
        wire.extend(bin_header(Header::pos(ZDATA, 0), true));
        wire.extend(subpacket(b"new", ZCRCE, true));
        wire.extend(bin_header(Header::pos(ZEOF, 3), true));
        wire.extend(bin_header(Header::pos(ZFIN, 0), true));
        wire.extend(b"OO");
        let (_, receiver) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let mut t = Transfer::new(receiver, wire, Box::new(move |bytes| tx.send(bytes.to_vec()).unwrap()), Arc::default(), Box::new(|_| {}));
        let saved = t.receive(dir.path(), Policy::Ask, |_, _, _| Ok(ConflictAnswer::Skip)).unwrap();
        assert_eq!(rx.try_iter().nth(1).unwrap(), hex_header(Header::pos(ZSKIP, 0)));
        assert_eq!(saved, [dir.path().join("new.txt")]);
        assert_eq!(std::fs::read(&saved[0]).unwrap(), b"new");
        assert_eq!(std::fs::read(old).unwrap(), b"old");
    }

    /// Our sender against our receiver through lossless pipes, with bytes that need escaping.
    #[test]
    fn test_loopback_transfer() {
        let tmp = std::env::temp_dir().join(format!("wtn-zm-{}", uuid::Uuid::new_v4()));
        let src = tmp.join("src");
        let dst = tmp.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        let mut payload = Vec::new();
        for i in 0..(BLOCK * WINDOW_PACKETS * 2 + 777) {
            payload.push((i * 7 % 256) as u8);
        }
        payload.extend_from_slice(&[ZDLE, 0x11, 0x13, 0x7f, 0xff, 0x0d, 0x8d, ZDLE, ZDLE]);
        std::fs::write(src.join("blob.bin"), &payload).unwrap();
        std::fs::write(src.join("empty.txt"), b"").unwrap();

        let (to_recv_tx, to_recv_rx) = mpsc::channel::<Vec<u8>>();
        let (to_send_tx, to_send_rx) = mpsc::channel::<Vec<u8>>();
        let dst2 = dst.clone();
        let receiver = std::thread::spawn(move || {
            let mut t = Transfer::new(
                to_recv_rx,
                Vec::new(),
                Box::new(move |b: &[u8]| {
                    let _ = to_send_tx.send(b.to_vec());
                }),
                Arc::new(AtomicBool::new(false)),
                Box::new(|_| {}),
            );
            t.receive(&dst2, Policy::Ask, |_, _, _| panic!("unexpected conflict")).map_err(|e| e.to_string())
        });
        let mut sender = Transfer::new(
            to_send_rx,
            Vec::new(),
            Box::new(move |b: &[u8]| {
                let _ = to_recv_tx.send(b.to_vec());
            }),
            Arc::new(AtomicBool::new(false)),
            Box::new(|_| {}),
        );
        sender
            .send_files(&[src.join("blob.bin"), src.join("empty.txt")], Policy::Ask, |_, _, _| panic!("unexpected conflict"))
            .expect("send");
        let saved = receiver.join().unwrap().expect("receive");
        assert_eq!(saved.len(), 2);
        assert_eq!(std::fs::read(dst.join("blob.bin")).unwrap(), payload);
        assert_eq!(std::fs::read(dst.join("empty.txt")).unwrap(), b"");
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn receive_policies_use_timestamps_and_protect_concurrent_destinations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let mut unexpected = |_: &Path, _: &str, _| panic!("unexpected conflict");
        let target = ReceiveTarget::choose(dir.path(), "a.txt".into(), None, Policy::Rename, &mut unexpected)
            .unwrap().unwrap();
        let mut temp = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        temp.write_all(b"incoming").unwrap();
        std::fs::write(&path, b"existing").unwrap();
        let renamed = target.save(temp, &mut unexpected).unwrap().unwrap();
        assert_eq!(renamed, dir.path().join("a (1).txt"));
        assert_eq!(std::fs::read(renamed).unwrap(), b"incoming");
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");

        let mtime = unix_secs(path.metadata().unwrap().modified()).unwrap();
        for (source, overwrite) in [(mtime - 1, false), (mtime, false), (mtime + 1, true)] {
            let info = format!("a.txt\x008 {source:o} 100644");
            let target = ReceiveTarget::choose(dir.path(), "a.txt".into(), file_mtime_of(info.as_bytes()), Policy::Newer, &mut unexpected).unwrap();
            assert_eq!(target.is_some_and(|t| t.overwrite), overwrite);
        }
        assert!(ReceiveTarget::choose(dir.path(), "a.txt".into(), None, Policy::Newer, &mut |existing, suggested, allowed| {
            assert_eq!(existing, path);
            assert_eq!(suggested, "a (2).txt");
            assert!(allowed);
            Ok(ConflictAnswer::Skip)
        }).unwrap().is_none());
    }
}
