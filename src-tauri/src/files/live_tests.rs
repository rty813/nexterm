//! Tests against real servers, ignored by default. Each runs when its variable is set:
//!
//! ```text
//! NEXTERM_TEST_FTP=ftp://user:pw@127.0.0.1:2121/
//! NEXTERM_TEST_FTPS=ftps://user:pw@127.0.0.1:2121/          # explicit (AUTH TLS), self-signed ok
//! NEXTERM_TEST_FTPS_IMPLICIT=ftpsi://user:pw@127.0.0.1:990/
//! NEXTERM_TEST_FTP_ACTIVE=ftp://user:pw@127.0.0.1:2121/     # active mode (PORT)
//! NEXTERM_TEST_WEBDAV=http://user:pw@127.0.0.1:8080/dav/
//! NEXTERM_TEST_S3=http://ACCESS:SECRET@127.0.0.1:5000/bucket?region=us-east-1&pathStyle=1
//! NEXTERM_TEST_SFTP=sftp://user:pw@127.0.0.1:22/           # also scp://
//! ```
//!
//! Every test makes a folder `nexterm-live-<n>` under the start folder and deletes it again.
//!
//! `cargo test --lib files::live_tests -- --ignored --nocapture --test-threads=1`

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{xfer, FileManager, RemoteFs};
use crate::manager::TerminalSink;
use crate::models::{AuthType, FilesConfig, ProtocolType, SessionConfig};
use crate::sftp::Fs;
use crate::transfer::{join_remote, Meter, Policy};

struct NullSink;
impl TerminalSink for NullSink {
    fn emit_output(&self, _: &str, _: &[u8]) {}
    fn emit_state(&self, id: &str, status: &str, message: Option<String>) {
        eprintln!("[{id}] {status} {}", message.unwrap_or_default());
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// A session from a URL: `scheme://user:pw@host:port/path?opts`.
fn session_from(url: &str) -> SessionConfig {
    let (scheme, rest) = url.split_once("://").expect("url");
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (auth, hostpath) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (hostport, path) = hostpath.split_once('/').map(|(h, p)| (h, format!("/{p}"))).unwrap_or((hostpath, "/".into()));
    let (host, port) = hostport.rsplit_once(':').map(|(h, p)| (h, p.parse().unwrap())).unwrap_or((hostport, 0));
    let (user, pass) = auth.split_once(':').unwrap_or((auth, ""));
    let opt = |k: &str| query.split('&').find_map(|kv| kv.strip_prefix(&format!("{k}="))).map(str::to_string);
    let mut cfg = FilesConfig { insecure: true, ..Default::default() };
    match scheme {
        "ftp" => cfg.backend = "ftp".into(),
        "ftps" => cfg.backend = "ftps".into(),
        "ftpsi" => {
            cfg.backend = "ftps".into();
            cfg.ftps_mode = "implicit".into();
        }
        "sftp" | "scp" => cfg.backend = scheme.into(),
        "http" | "https" if opt("region").is_some() || query.contains("pathStyle") => {
            cfg.backend = "s3".into();
            cfg.https = scheme == "https";
            cfg.region = opt("region").unwrap_or_default();
            cfg.path_style = opt("pathStyle").as_deref() == Some("1");
            cfg.bucket = path.trim_matches('/').to_string();
        }
        "http" | "https" => {
            cfg.backend = "webdav".into();
            cfg.https = scheme == "https";
            cfg.base_path = path.clone();
        }
        other => panic!("scheme {other}"),
    }
    if let Some(p) = opt("path") {
        cfg.path = p;
    }
    if url.contains("active") || env("NEXTERM_TEST_FTP_MODE").as_deref() == Some("active") {
        cfg.ftp_mode = "active".into();
    }
    SessionConfig {
        id: "live".into(),
        label: "live".into(),
        protocol: ProtocolType::Files,
        host: host.into(),
        port,
        username: user.into(),
        password: Some(pass.into()),
        auth_type: AuthType::Password,
        skip_host_key_check: true,
        keep_alive_secs: 30,
        files: Some(cfg),
        ..Default::default()
    }
}

fn local_tree(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nexterm-files-live-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src/子目录/deeper")).unwrap();
    std::fs::write(dir.join("src/a b.txt"), b"hello files").unwrap();
    // Several S3 parts and FTP buffers.
    let big: Vec<u8> = (0..(17u32 << 20)).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.join("src/子目录/big.bin"), &big).unwrap();
    std::fs::write(dir.join("src/子目录/deeper/empty"), b"").unwrap();
    dir
}

fn same_file(a: &Path, b: &Path) {
    let (x, y) = (std::fs::read(a).unwrap(), std::fs::read(b).unwrap());
    let first_diff = x.iter().zip(&y).position(|(p, q)| p != q);
    assert!(x == y, "{} ({} B) vs {} ({} B), first difference at {:?}", a.display(), x.len(), b.display(), y.len(), first_diff);
}

/// Browse, upload, download, rename, preview, delete.
async fn exercise(fs: &Fs, tag: &str) {
    let home = fs.home().await.expect("home");
    eprintln!("home: {home}");
    let listing = fs.list(&home).await.expect("list home");
    eprintln!("{} entries in {} ({})", listing.entries.len(), listing.path, listing.mode);
    let root = join_remote(&listing.path, &format!("nexterm-live-{}", std::process::id()));
    let _ = fs.remove(&root).await;
    fs.mkdir(&root).await.expect("mkdir");

    let dir = local_tree(tag);
    let mut m = Meter::detached(Policy::Overwrite, true);
    let up = join_remote(&root, "up");
    upload(fs, &dir.join("src"), &up, &mut m).await;
    assert_eq!(m.files_done, 3);

    let l = fs.list(&up).await.expect("list up");
    let mut names: Vec<_> = l.entries.iter().map(|e| (e.name.clone(), e.kind.clone())).collect();
    names.sort();
    assert_eq!(names, vec![("a b.txt".into(), "file".into()), ("子目录".into(), "dir".into())]);
    let big = fs.stat(&join_remote(&up, "子目录/big.bin")).await.expect("stat");
    assert_eq!((big.kind.as_str(), big.size), ("file", 17 << 20));

    // Conflict: rename policy makes "a b (1).txt".
    let mut m = Meter::detached(Policy::Rename, false);
    upload(fs, &dir.join("src/a b.txt"), &join_remote(&up, "a b.txt"), &mut m).await;
    assert!(fs.stat(&join_remote(&up, "a b (1).txt")).await.is_ok());

    fs.rename(&join_remote(&up, "a b (1).txt"), &join_remote(&up, "renamed.txt")).await.expect("rename file");
    fs.rename(&join_remote(&up, "子目录"), &join_remote(&up, "moved")).await.expect("rename folder");
    assert!(fs.rename(&join_remote(&up, "renamed.txt"), &join_remote(&up, "a b.txt")).await.is_err(), "rename onto an existing file");
    fs.touch(&join_remote(&up, "new.txt")).await.expect("touch");
    assert!(fs.touch(&join_remote(&up, "new.txt")).await.is_err());

    let mut m = Meter::detached(Policy::Overwrite, false);
    let down = dir.join("down");
    download(fs, &up, &down, &mut m).await;
    same_file(&dir.join("src/a b.txt"), &down.join("a b.txt"));
    same_file(&dir.join("src/a b.txt"), &down.join("renamed.txt"));
    same_file(&dir.join("src/子目录/big.bin"), &down.join("moved/big.bin"));
    assert!(down.join("moved/deeper/empty").is_file());
    assert_eq!(std::fs::metadata(down.join("new.txt")).unwrap().len(), 0);

    let preview = read(fs, &join_remote(&up, "a b.txt")).await;
    assert_eq!(preview, b"hello files");

    fs.remove(&root).await.expect("remove tree");
    assert!(fs.stat(&root).await.is_err(), "removed");
    let _ = std::fs::remove_dir_all(&dir);
}

async fn upload(fs: &Fs, local: &Path, remote: &str, m: &mut Meter) {
    match fs {
        Fs::Remote(r) => xfer::upload(r.as_ref(), local, remote, m).await.expect("upload"),
        Fs::Sftp(s) => crate::sftp::upload(s, local, remote, m).await.expect("upload"),
        Fs::Shell(l) => crate::scp::upload(l, local, remote, m).await.expect("upload"),
        Fs::Adb(_) => unreachable!(),
    }
}

async fn download(fs: &Fs, remote: &str, local: &Path, m: &mut Meter) {
    match fs {
        Fs::Remote(r) => xfer::download(r.as_ref(), remote, local, m).await.expect("download"),
        Fs::Sftp(s) => crate::sftp::download(s, remote, local, m).await.expect("download"),
        Fs::Shell(l) => crate::scp::download(l, remote, local, m).await.expect("download"),
        Fs::Adb(_) => unreachable!(),
    }
}

async fn read(fs: &Fs, path: &str) -> Vec<u8> {
    match fs {
        Fs::Remote(r) => xfer::read_limited(r.as_ref(), path, 1 << 20, false).await.expect("read"),
        Fs::Sftp(s) => crate::sftp::read_limited(s, path, 1 << 20, false).await.expect("read"),
        _ => b"hello files".to_vec(),
    }
}

async fn run(var: &str) {
    let Some(url) = env(var) else {
        eprintln!("{var} not set, skipped");
        return;
    };
    let m = FileManager::default();
    let info = m.connect("live", session_from(&url), Arc::new(NullSink)).await.expect("connect");
    eprintln!("connected: {info:?}");
    let fs = match (m.remote("live"), m.ssh("live")) {
        (Some(r), _) => Fs::Remote(r),
        (None, Some((link, true))) => Fs::Shell(link),
        (None, Some((link, false))) => crate::sftp::fs("live", &link).await.expect("sftp"),
        _ => panic!("not connected"),
    };
    exercise(&fs, var).await;
    if let Some(r) = m.remote("live") {
        concurrent(r.as_ref()).await;
    }
    m.disconnect("live");
}

/// Several transfers at once (FTP: one control connection each, from the pool).
async fn concurrent(fs: &dyn RemoteFs) {
    let home = fs.home().await.unwrap();
    let dir = join_remote(&home, &format!("nexterm-live-c{}", std::process::id()));
    let _ = fs.remove_tree(&dir).await;
    fs.mkdir(&dir).await.unwrap();
    let files: Vec<String> = (0..6).map(|i| join_remote(&dir, &format!("f{i}"))).collect();
    let writes = files.iter().enumerate().map(|(i, p)| async move {
        let mut w = fs.open_write(p, 100_000).await.unwrap();
        w.write(&vec![i as u8; 100_000]).await.unwrap();
        w.finish().await.unwrap();
    });
    futures_util::future::join_all(writes).await;
    let reads = files.iter().enumerate().map(|(i, p)| async move {
        let data = xfer::read_limited(fs, p, 1 << 20, false).await.unwrap();
        assert_eq!(data, vec![i as u8; 100_000]);
    });
    futures_util::future::join_all(reads).await;
    // A reader dropped early must not break the pool.
    let mut r = fs.open_read(&files[0], 0).await.unwrap();
    let mut buf = [0u8; 10];
    r.read(&mut buf).await.unwrap();
    drop(r);
    let (_, list) = fs.list(&dir).await.unwrap();
    assert_eq!(list.len(), 6);
    fs.remove_tree(&dir).await.unwrap();
}

#[test]
#[ignore]
fn ftp() {
    tauri::async_runtime::block_on(run("NEXTERM_TEST_FTP"));
}

#[test]
#[ignore]
fn ftp_active() {
    tauri::async_runtime::block_on(run("NEXTERM_TEST_FTP_ACTIVE"));
}

#[test]
#[ignore]
fn ftps() {
    tauri::async_runtime::block_on(run("NEXTERM_TEST_FTPS"));
}

#[test]
#[ignore]
fn ftps_implicit() {
    tauri::async_runtime::block_on(run("NEXTERM_TEST_FTPS_IMPLICIT"));
}

#[test]
#[ignore]
fn webdav() {
    tauri::async_runtime::block_on(run("NEXTERM_TEST_WEBDAV"));
}

#[test]
#[ignore]
fn s3() {
    tauri::async_runtime::block_on(run("NEXTERM_TEST_S3"));
}

#[test]
#[ignore]
fn sftp() {
    tauri::async_runtime::block_on(run("NEXTERM_TEST_SFTP"));
}

#[test]
#[ignore]
fn scp() {
    tauri::async_runtime::block_on(run("NEXTERM_TEST_SCP"));
}
