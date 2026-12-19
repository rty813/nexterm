//! Two private, noninteractive Window Stations, each with its own clipboard.
//! Both endpoints use the production WinClipboard / OLE / CLIPRDR stack.
//! Run with: cargo test -p nexterm-clipboard --test isolated -- --ignored --nocapture
#![cfg(windows)]

use std::{
    fs,
    io::{self, BufRead, Read, Write},
    mem::size_of,
    os::windows::ffi::OsStrExt,
    os::windows::process::CommandExt,
    path::Path,
    process::{Child, Command},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use ironrdp_cliprdr::{
    backend::{ClipboardMessage as Message, CliprdrBackendFactory},
    pdu::{ClipboardFileAttributes, PackedFileList},
    Client, Cliprdr, Role, Server,
};
use ironrdp_svc::{SvcMessage, SvcProcessor};
use nexterm_clipboard::{Node, NodeAccess};
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        Foundation::{GENERIC_ALL, HANDLE, HGLOBAL, HWND},
        System::{
            Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL, TYMED_ISTREAM},
            DataExchange::*,
            Memory::*,
            Ole::{
                OleGetClipboard, OleInitialize, OleUninitialize, ReleaseStgMedium, CF_HDROP,
                CF_UNICODETEXT,
            },
            StationsAndDesktops::*,
        },
        UI::{Shell::DROPFILES, WindowsAndMessaging::*},
    },
};

const ROLE: &str = "NEXTERM_CLIPBOARD_TEST_ROLE";
const SIZE: usize = (3 << 20) + 37;
const FILE: &str = "中文 test.bin";
const DEADLINE: Duration = Duration::from_secs(35);
const WAIT: Duration = Duration::from_millis(15);

fn start(role: &str, input: io::PipeReader, output: io::PipeWriter, work: &Path) -> Result<Child> {
    Ok(Command::new(std::env::current_exe()?)
        .args(["--ignored", "--exact", "isolated_copy_paste", "--nocapture"])
        .env(ROLE, role)
        .env("NEXTERM_CLIPBOARD_TEST_DIR", work)
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .stdin(input)
        .stdout(output)
        .spawn()?)
}

#[test]
#[ignore = "creates private noninteractive Windows clipboard stations in two isolated child processes"]
fn isolated_copy_paste() -> Result<()> {
    if let Ok(role) = std::env::var(ROLE) {
        return match role.as_str() {
            "host" => exercise::<Server>(),
            "controller" => exercise::<Client>(),
            _ => anyhow::bail!("unknown test role"),
        };
    }
    let (a, b) = io::pipe()?;
    let (c, d) = io::pipe()?;
    // Keep the pipe read ends alive for libtest's trailing summary, even if
    // the other test process has already read the final protocol message.
    let work = tempfile::tempdir_in(std::env::current_exe()?.parent().unwrap())?;
    let mut host = start("host", a.try_clone()?, d, work.path())?;
    let mut viewer = start("controller", c.try_clone()?, b, work.path())?;
    let end = Instant::now() + DEADLINE + Duration::from_secs(5);
    while Instant::now() < end {
        match (host.try_wait()?, viewer.try_wait()?) {
            (Some(x), Some(y)) if x.success() && y.success() => return Ok(()),
            (Some(x), _) if !x.success() => break,
            (_, Some(y)) if !y.success() => break,
            _ => thread::sleep(WAIT),
        }
    }
    for child in [&mut host, &mut viewer] {
        let _ = child.kill();
        let _ = child.wait();
    }
    anyhow::bail!("isolated clipboard workers did not finish successfully")
}

/// This can only be constructed after switching the child process to a
/// freshly created, nonvisible station. Never switch the input desktop.
struct PrivateStation(HWINSTA);

impl PrivateStation {
    fn create() -> Result<Self> {
        let name = HSTRING::from(format!("NextermClipTest{}", std::process::id()));
        // SAFETY: dedicated child process, before creating any windows or OLE.
        // The process owns these handles until it exits.
        unsafe {
            let old = GetProcessWindowStation()?;
            let station = Self(CreateWindowStationW(
                &name,
                CWF_CREATE_ONLY,
                GENERIC_ALL.0,
                None,
            )?);
            ensure!(old != station.0);
            SetProcessWindowStation(station.0)?;
            let desk = CreateDesktopW(
                w!("Default"),
                PCWSTR::null(),
                None,
                Default::default(),
                GENERIC_ALL.0,
                None,
            )?;
            SetThreadDesktop(desk)?;
            station.verify()?;
            Ok(station)
        }
    }

    fn verify(&self) -> Result<()> {
        let mut flags = USEROBJECTFLAGS::default();
        // SAFETY: query only this child's station, with an output buffer of the required size.
        unsafe {
            ensure!(GetProcessWindowStation()? == self.0);
            GetUserObjectInformationW(
                HANDLE(self.0 .0),
                UOI_FLAGS,
                Some(std::ptr::addr_of_mut!(flags).cast()),
                size_of::<USEROBJECTFLAGS>() as u32,
                None,
            )?;
        }
        ensure!(
            flags.dwFlags & WSF_VISIBLE as u32 == 0,
            "interactive clipboard refused"
        );
        Ok(())
    }

    fn copy(&self, owner: HWND, path: Option<&Path>, label: &str) -> Result<()> {
        self.verify()?;
        let mut bytes = Vec::new();
        let format = if let Some(path) = path {
            let mut header = [0u8; size_of::<DROPFILES>()];
            header[..4].copy_from_slice(&(size_of::<DROPFILES>() as u32).to_le_bytes());
            header[16..].copy_from_slice(&1u32.to_le_bytes());
            bytes.extend_from_slice(&header);
            bytes.extend(
                path.as_os_str()
                    .encode_wide()
                    .chain([0, 0])
                    .flat_map(u16::to_le_bytes),
            );
            CF_HDROP
        } else {
            bytes.extend(label.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
            CF_UNICODETEXT
        };
        // SAFETY: the private station was verified above. Allocating exactly
        // bytes.len(), transferring ownership of the buffer to that clipboard.
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
            let ptr = GlobalLock(mem).cast::<u8>();
            ensure!(!ptr.is_null());
            ptr.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            let _ = GlobalUnlock(mem);
            OpenClipboard(Some(owner))?;
            EmptyClipboard()?;
            SetClipboardData(format.0.into(), Some(HANDLE(mem.0)))?;
            CloseClipboard()?;
        }
        Ok(())
    }
}

fn contents(seed: u8) -> Vec<u8> {
    (0..SIZE).map(|i| (i as u8).wrapping_add(seed)).collect()
}

fn wait_until(mut ready: impl FnMut() -> bool) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        // Windows notifies the previous clipboard owner synchronously. Keep
        // processing these messages while the native STA publishes its offer.
        // SAFETY: this test thread owns the queue and message buffer.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        if ready() {
            return Ok(());
        }
        thread::sleep(WAIT);
    }
    anyhow::bail!("timeout waiting for private clipboard")
}

fn wait_for_format(owner: HWND, format: u32) -> Result<()> {
    // SAFETY: this process has a verified noninteractive station. Wait for
    // the other STA to take ownership, even when both offers contain text.
    wait_until(|| unsafe {
        GetClipboardOwner().is_ok_and(|current| current != owner)
            && IsClipboardFormatAvailable(format).is_ok()
    })
}

fn read_global(mem: HGLOBAL) -> Result<Vec<u8>> {
    // SAFETY: the caller keeps the clipboard or STGMEDIUM alive until unlock.
    unsafe {
        let len = GlobalSize(mem);
        ensure!(len > 0 && len < 65536);
        let ptr = GlobalLock(mem).cast::<u8>();
        ensure!(!ptr.is_null());
        let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
        let _ = GlobalUnlock(mem);
        Ok(bytes)
    }
}

fn paste_files(owner: HWND, seed: u8) -> Result<()> {
    // SAFETY: OLE was initialized by this test thread. The object belongs to
    // the isolated station. Release each medium after copying its data.
    unsafe {
        let names = RegisterClipboardFormatW(w!("FileGroupDescriptorW"));
        let data = RegisterClipboardFormatW(w!("FileContents"));
        wait_for_format(owner, names)?;
        ensure!(IsClipboardFormatAvailable(CF_HDROP.0.into()).is_err());
        let object = OleGetClipboard()?;
        let mut format = FORMATETC {
            cfFormat: names as u16,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
            ..Default::default()
        };
        let mut medium = object.GetData(&format).context("FileGroupDescriptorW")?;
        ensure!(medium.tymed == format.tymed);
        let raw = read_global(medium.u.hGlobal)?;
        ReleaseStgMedium(&mut medium);
        let list: PackedFileList = ironrdp_core::decode(&raw)?;
        ensure!(list.files.len() == 3, "missing file or folder");
        ensure!(list.files[0]
            .attributes
            .unwrap()
            .contains(ClipboardFileAttributes::DIRECTORY));
        let index = list
            .files
            .iter()
            .position(|f| f.name == format!("目录{seed}\\{FILE}"))
            .context("relative UTF-16 file name")?;
        ensure!(list.files[index].file_size == Some(SIZE as u64));
        ensure!(list
            .files
            .iter()
            .any(|f| f.name == format!("目录{seed}\\empty") && f.file_size == Some(0)));
        format.cfFormat = data as u16;
        format.lindex = index as i32;
        format.tymed = TYMED_ISTREAM.0 as u32;
        let mut medium = object.GetData(&format).context("FileContents")?;
        ensure!(medium.tymed == format.tymed);
        let stream = medium.u.pstm.as_ref().context("missing stream")?;
        let expected = contents(seed);
        let mut buffer = [0; 64 * 1024];
        let mut offset = 0;
        while offset < expected.len() {
            let mut n = 0;
            stream
                .Read(
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    Some(&mut n),
                )
                .ok()?;
            ensure!(n > 0 && n as usize <= buffer.len());
            let end = offset + n as usize;
            ensure!(buffer[..n as usize] == expected[offset..end]);
            offset = end;
        }
        ReleaseStgMedium(&mut medium);
        eprintln!("OLE paste verified folder {seed}, empty file, {offset} exact bytes");
    }
    Ok(())
}

fn paste_text(owner: HWND, expected: &str) -> Result<()> {
    wait_for_format(owner, CF_UNICODETEXT.0.into())?;
    // SAFETY: called only on the private desktop, under a clipboard lock.
    unsafe {
        OpenClipboard(None)?;
        let mem = GetClipboardData(CF_UNICODETEXT.0.into())?;
        let bytes = read_global(HGLOBAL(mem.0))?;
        CloseClipboard()?;
        let text: Vec<u8> = expected
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        ensure!(bytes.starts_with(&text), "wrong Unicode text");
        eprintln!("Unicode paste verified {expected}");
    }
    Ok(())
}

type Access = Arc<Mutex<Option<NodeAccess>>>;

/// Simulate the pause locally on the receiving side only. The other end
/// will happily return the old data, so the receiver must enforce expiry.
fn resume_after_pause(station: &PrivateStation, access: &Access) -> Result<()> {
    station.verify()?;
    *access.lock().unwrap() = None;
    *access.lock().unwrap() = Some(NodeAccess {
        media_epoch: 2,
        control_epoch: Some(6),
        clipboard_sequence: nexterm_clipboard::sequence(),
    });
    Ok(())
}

fn reject_old_text(station: &PrivateStation, owner: HWND, access: &Access) -> Result<()> {
    wait_for_format(owner, CF_UNICODETEXT.0.into())?;
    resume_after_pause(station, access)?;
    // SAFETY: this test process is attached to its own private station.
    unsafe {
        OpenClipboard(None)?;
        let result = GetClipboardData(CF_UNICODETEXT.0.into());
        CloseClipboard()?;
        ensure!(result.is_err(), "pre-lock delayed text pasted after unlock");
    }
    eprintln!("Delayed Unicode text rejected after simulated lock");
    Ok(())
}

fn reject_old_folder(station: &PrivateStation, owner: HWND, access: &Access) -> Result<()> {
    // SAFETY: OLE was initialized on this thread in a private station.
    unsafe {
        let names = RegisterClipboardFormatW(w!("FileGroupDescriptorW"));
        wait_for_format(owner, names)?;
        let object = OleGetClipboard()?;
        resume_after_pause(station, access)?;
        let format = FORMATETC {
            cfFormat: names as u16,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
            ..Default::default()
        };
        if let Ok(mut medium) = object.GetData(&format) {
            ReleaseStgMedium(&mut medium);
            anyhow::bail!("pre-lock folder pasted after unlock");
        }
    }
    eprintln!("Delayed file descriptors rejected after simulated lock");
    Ok(())
}

enum Event {
    Message(Message),
    Wire(Vec<u8>),
    Finish,
}

fn read_wire(tx: mpsc::Sender<Event>) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut line = String::new();
    loop {
        line.clear();
        ensure!(input.read_line(&mut line)? != 0, "peer closed");
        let Some(raw) = line.strip_prefix("CLIP ") else {
            continue;
        };
        let n: usize = raw.trim().parse()?;
        ensure!(n <= (1 << 20) + 256);
        if n == 0 {
            tx.send(Event::Finish).ok();
            return Ok(());
        }
        let mut packet = vec![0; n];
        input.read_exact(&mut packet)?;
        if tx.send(Event::Wire(packet)).is_err() {
            return Ok(());
        }
    }
}

fn send_wire(messages: Vec<SvcMessage>) -> Result<()> {
    let mut out = io::stdout().lock();
    for item in messages {
        let data = item.encode_unframed_pdu()?;
        writeln!(out, "\nCLIP {}", data.len())?;
        out.write_all(&data)?;
    }
    out.flush()?;
    Ok(())
}

fn serve<R: Role>(
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    ready: mpsc::Sender<()>,
    access: Access,
) -> Result<()> {
    let send = move |m| {
        let _ = tx.send(Event::Message(m));
    };
    let active = move || *access.lock().unwrap();
    let node = if R::is_server() {
        Node::host(true, active, send)
    } else {
        Node::controller(true, active, send)
    };
    let mut channel = Cliprdr::<R>::new(node.build_cliprdr_backend());
    send_wire(channel.start()?)?;
    let mut started = false;
    let mut file_offers = 0;
    let mut ranges = 0;
    loop {
        let messages = match rx.recv_timeout(DEADLINE)? {
            Event::Wire(pdu) => channel.process(&pdu)?,
            Event::Message(message) => match message {
                Message::SendInitiateCopy(f) => channel.initiate_copy(&f)?.into(),
                Message::SendInitiateFileCopy(f) => {
                    file_offers += 1;
                    ensure!(f.len() == 3, "unexpected initial file");
                    channel.initiate_file_copy(f)?.into()
                }
                Message::SendInitiatePaste(id) => channel.initiate_paste(id)?.into(),
                Message::SendFormatData(data) => channel.submit_format_data(data)?.into(),
                Message::SendFileContentsRequest(req) => channel.request_file_contents(req)?.into(),
                Message::SendFileContentsResponse(data) => {
                    ensure!(!data.is_error());
                    ensure!(data.data().len() <= 1 << 20);
                    ranges += 1;
                    channel.submit_file_contents(data)?.into()
                }
                Message::Error(err) => anyhow::bail!("{err}"),
            },
            Event::Finish => break,
        };
        send_wire(messages)?;
        if !started && channel.is_ready() {
            started = true;
            ready.send(())?;
        }
    }
    ensure!(file_offers == if R::is_server() { 2 } else { 1 });
    ensure!(ranges >= 4);
    eprintln!(
        "{} file chunks sent: {ranges}",
        if R::is_server() { "host" } else { "controller" }
    );
    Ok(())
}

fn exercise<R: Role>() -> Result<()> {
    let station = PrivateStation::create()?;
    let seed = if R::is_server() { 1 } else { 2 };
    let root = std::env::current_exe()?;
    let work = std::path::PathBuf::from(
        std::env::var_os("NEXTERM_CLIPBOARD_TEST_DIR").context("work dir")?,
    );
    ensure!(work.parent() == root.parent());
    let dir = work.join(format!("目录{seed}"));
    fs::create_dir(&dir)?;
    fs::write(dir.join(FILE), contents(seed))?;
    fs::write(dir.join("empty"), b"")?;
    // SAFETY: the station is private and verified. Message-only test owner.
    let window = unsafe {
        OleInitialize(None)?;
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("Test"),
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )?
    };
    station.copy(window, Some(&dir.join("empty")), "")?;
    let (tx, rx) = mpsc::channel();
    let (ready, connected) = mpsc::channel();
    let access = Arc::new(Mutex::new(Some(NodeAccess {
        media_epoch: 0,
        control_epoch: Some(2),
        clipboard_sequence: 0,
    })));
    let wire = tx.clone();
    thread::spawn(move || read_wire(wire));
    let send = tx.clone();
    let current = access.clone();
    let worker = thread::spawn(move || {
        let result = serve::<R>(send, rx, ready, current);
        if let Err(err) = &result {
            eprintln!("channel error {err:#}")
        }
        result
    });
    connected.recv_timeout(DEADLINE)?;
    station.verify()?;
    if R::is_server() {
        paste_files(window, 2)?;
        station.copy(window, Some(&dir), "")?;
        paste_text(window, "客户端 🐟")?;
        station.copy(window, None, "节点端 🐬")?;
        reject_old_text(&station, window, &access)?;
        station.copy(window, Some(&dir), "")?;
        paste_text(window, "客户端已恢复")?;
        station.copy(window, None, "节点端已恢复")?;
        wait_until(|| worker.is_finished())?;
    } else {
        station.copy(window, Some(&dir), "")?;
        paste_files(window, 1)?;
        station.copy(window, None, "客户端 🐟")?;
        paste_text(window, "节点端 🐬")?;
        station.copy(window, None, "锁定前的内容")?;
        reject_old_folder(&station, window, &access)?;
        station.copy(window, None, "客户端已恢复")?;
        paste_text(window, "节点端已恢复")?;
        tx.send(Event::Finish).ok();
        writeln!(io::stdout(), "\nCLIP 0")?;
        io::stdout().flush()?;
    }
    worker.join().unwrap()?;
    // SAFETY: the private owner and this thread's OLE apartment are no longer needed.
    unsafe {
        DestroyWindow(window)?;
        OleUninitialize();
    }
    Ok(())
}
