//! `nexterm-node`: runs a Nexterm remote node (docs/design/remote-node.zh-CN.md, section 9.3).
//! `init` and `run` work on the data directory; the other commands talk to the running node
//! through its local control endpoint, and a few of them also work while it is stopped.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use nexterm_core::node::host::{ApprovalHook, ApprovalRequest, DirectState, HostStatus, NodeHost, RelayState};
use nexterm_core::node::host_store::{default_data_dir, NodeConfig, NodeStore};
use nexterm_core::node::id::NodeId;
use serde_json::Value;

use nexterm_core::node::control::{self, CallError, Request};

#[derive(Parser)]
#[command(
    name = "nexterm-node",
    version,
    about = "Nexterm 远程节点：让信任的 Nexterm 客户端经中继使用本机的网络和设备",
    after_help = "新连接默认需要确认（node.toml [auth] require_confirm）。Windows 桌面共享默认关闭，启用后的确认弹窗同样由 require_confirm 控制。资源权限可在 node.toml 的 [default_policy] 中配置。"
)]
struct Cli {
    /// 数据目录（默认：Windows 为 %ProgramData%\Nexterm Node，不可写时用 %LOCALAPPDATA%\Nexterm Node；
    /// Linux 上 root 为 /var/lib/nexterm-node，其他用户为 $XDG_DATA_HOME/nexterm-node 或
    /// ~/.local/share/nexterm-node；环境变量 NEXTERM_NODE_DIR 优先）
    #[arg(long, global = true, value_name = "DIR")]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 写入 node.toml，生成身份密钥，向中继登记并打印节点 ID
    Init {
        /// 中继地址，例如 https://relay.example.com（只在本机局域网使用时可以不给，但要加 --lan）
        #[arg(long, value_name = "URL")]
        relay: Option<String>,
        /// 中继的 HOST_TOKEN
        #[arg(long, value_name = "T")]
        token: Option<String>,
        /// 节点名称（默认为计算机名）
        #[arg(long, value_name = "N")]
        name: Option<String>,
        /// 开启局域网直连（端口；不给中继时用这个，另一台电脑填本机地址即可连接）
        #[arg(long, value_name = "PORT")]
        lan: Option<u16>,
    },
    /// 前台运行节点（日志输出到 stderr）
    Run,
    /// 显示节点 ID
    Id {
        /// 更换身份和 ID（所有信任设备和永久密码失效）
        #[arg(long)]
        reset: bool,
    },
    /// 显示当前一次性密码
    Code {
        /// 立即更换一次性密码
        #[arg(long)]
        new: bool,
    },
    /// 设置或清除永久密码
    Password {
        #[command(subcommand)]
        action: PasswordCmd,
    },
    /// 列出信任设备
    Devices,
    /// 撤销信任设备（同时断开它的连接）
    Revoke {
        /// 设备 ID（devices 显示的 32 位十六进制）
        id: String,
    },
    /// 显示运行状态：在线状态、当前连接、活动流、最近失败的尝试
    Status,
    /// 断开一个连接、一个流或一台设备的全部连接
    Kill {
        /// 连接编号、连接编号/流编号（见 status），或设备 ID
        target: String,
    },
    /// 列出等待确认的连接
    Pending,
    /// 允许一个等待确认的节点登录
    Approve {
        /// 请求编号（见 pending）
        id: u64,
    },
    /// 按 pending 显示的权限和有效期确认一次桌面共享
    ApproveDesktop {
        id: u64,
        expires_at: u64,
        #[arg(long)]
        control: bool,
        #[arg(long)]
        clipboard: bool,
        #[arg(long, requires = "clipboard")]
        clipboard_files: bool,
        #[arg(long)]
        audio: bool,
    },
    /// 拒绝一个等待确认的连接
    Deny {
        /// 请求编号（见 pending）
        id: u64,
    },
}

#[derive(Subcommand)]
enum PasswordCmd {
    /// 设置永久密码（从终端读取，不回显）
    Set {
        /// 保留现有的信任设备（默认同时撤销所有信任设备）
        #[arg(long)]
        keep_devices: bool,
    },
    /// 清除永久密码
    Clear,
}

fn main() -> ExitCode {
    #[cfg(windows)]
    if let Some(code) = nexterm_node_desktop::worker_entry() {
        return code;
    }
    let cli = Cli::parse();
    let dir = cli.data_dir.clone().unwrap_or_else(default_data_dir);
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    match rt.block_on(run_cmd(cli.cmd, &dir)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("错误：{e}");
            ExitCode::FAILURE
        }
    }
}

fn id_str(v: &Value) -> String {
    v.get("id")
        .and_then(Value::as_str)
        .and_then(|s| NodeId::parse(s).ok())
        .map(|id| id.display())
        .unwrap_or_else(|| "（尚未登记）".into())
}

/// Sends to the running node; `offline` handles the command against the data directory when
/// no node is running (None: the command needs a running node).
async fn remote_or_offline(dir: &Path, req: Request, offline: bool) -> Result<Value, String> {
    match control::call(dir, req.clone()).await {
        Ok(v) => Ok(v),
        Err(CallError::Failed(e)) => Err(e),
        Err(CallError::NotRunning) if offline => {
            let store = NodeStore::new(dir);
            let _lock = store.lock()?;
            let host = NodeHost::open(store)?;
            control::dispatch(&host, &req)
        }
        Err(CallError::NotRunning) => Err(format!("节点没有运行（数据目录 {}）；请先运行 nexterm-node run", dir.display())),
    }
}

async fn run_cmd(cmd: Cmd, dir: &Path) -> Result<(), String> {
    match cmd {
        Cmd::Init { relay, token, name, lan } => init(dir, relay, token, name, lan).await,
        Cmd::Run => run(dir).await,
        Cmd::Id { reset } => {
            if reset {
                remote_or_offline(dir, Request::new("id_reset"), true).await?;
                println!("已生成新的身份；下次连上中继时会登记新的节点 ID，原来的信任设备和永久密码已失效。");
                return Ok(());
            }
            let v = remote_or_offline(dir, Request::new("id"), true).await?;
            println!("{}", id_str(&v));
            Ok(())
        }
        Cmd::Code { new } => {
            let v = remote_or_offline(dir, Request::new(if new { "code_new" } else { "code" }), false).await?;
            println!("节点 ID      {}", id_str(&v));
            match v.get("code").and_then(Value::as_str) {
                Some(c) => println!("一次性密码   {c}"),
                None => println!("一次性密码   已关闭"),
            }
            Ok(())
        }
        Cmd::Password { action } => match action {
            PasswordCmd::Set { keep_devices } => {
                let pw = rpassword::prompt_password("新的永久密码（至少 8 位）：").map_err(|e| format!("读取密码失败：{e}"))?;
                nexterm_core::node::password::validate_permanent(&pw)?;
                let again = rpassword::prompt_password("再输入一次：").map_err(|e| format!("读取密码失败：{e}"))?;
                if pw != again {
                    return Err("两次输入的密码不一致".into());
                }
                let req = Request { password: Some(pw), flag: !keep_devices, ..Request::new("password_set") };
                remote_or_offline(dir, req, true).await?;
                println!("已设置永久密码{}。", if keep_devices { "" } else { "，并撤销了所有信任设备" });
                Ok(())
            }
            PasswordCmd::Clear => {
                remote_or_offline(dir, Request::new("password_clear"), true).await?;
                println!("已清除永久密码。");
                Ok(())
            }
        },
        Cmd::Devices => {
            let v = remote_or_offline(dir, Request::new("devices"), true).await?;
            print_devices(&v);
            Ok(())
        }
        Cmd::Revoke { id } => {
            remote_or_offline(dir, Request { arg: Some(id.clone()), ..Request::new("revoke") }, true).await?;
            println!("已撤销设备 {id}。");
            Ok(())
        }
        Cmd::Status => {
            let v = remote_or_offline(dir, Request::new("status"), false).await?;
            let st: HostStatus = serde_json::from_value(v).map_err(|e| format!("状态格式无效：{e}"))?;
            print_status(&st);
            Ok(())
        }
        Cmd::Kill { target } => {
            let v = remote_or_offline(dir, Request { arg: Some(target), ..Request::new("kill") }, false).await?;
            println!("{}", v.get("message").and_then(Value::as_str).unwrap_or("完成"));
            Ok(())
        }
        Cmd::Pending => {
            let v = remote_or_offline(dir, Request::new("pending"), false).await?;
            let list: Vec<ApprovalRequest> = serde_json::from_value(v).map_err(|e| format!("格式无效：{e}"))?;
            print_pending(&list);
            Ok(())
        }
        Cmd::ApproveDesktop { id, expires_at, control, clipboard, clipboard_files, audio } => {
            let access = nexterm_core::node::desktop::Access { view_only: !control, clipboard, clipboard_files, audio };
            let req = Request {
                arg: Some(id.to_string()),
                desktop: Some(access),
                expires_at: Some(expires_at),
                ..Request::new("approve_desktop")
            };
            remote_or_offline(dir, req, false).await?;
            println!("已允许本次{}。", access.label(false));
            Ok(())
        }
        Cmd::Approve { id } | Cmd::Deny { id } => {
            let allow = matches!(cmd, Cmd::Approve { .. });
            let req = Request { arg: Some(id.to_string()), ..Request::new(if allow { "approve" } else { "deny" }) };
            remote_or_offline(dir, req, false).await?;
            println!("{}连接请求 {id}。", if allow { "已允许" } else { "已拒绝" });
            Ok(())
        }
    }
}

fn describe_request(r: &ApprovalRequest) -> String {
    let who = if r.device_name.is_empty() { r.peer.clone() } else { format!("{}（{}）", r.device_name, r.peer) };
    let auth = match r.auth.as_str() {
        "one_time" => "一次性密码",
        "permanent" => "永久密码",
        "device" => "信任设备",
        other => other,
    };
    if let Some(access) = r.desktop {
        format!("{who}，{auth}，请求{}", access.label(false))
    } else {
        format!("{who}，{auth}")
    }
}

fn print_pending(list: &[ApprovalRequest]) {
    if list.is_empty() {
        println!("没有等待确认的连接。");
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    for r in list {
        let left = r.expires_at.saturating_sub(now) / 1000;
        println!("  [{}] {}，剩 {left} 秒", r.id, describe_request(r));
        if let Some(access) = r.desktop {
            println!("    nexterm-node approve-desktop {} {}{}{}{}{}", r.id, r.expires_at,
                if access.view_only { "" } else { " --control" },
                if access.clipboard { " --clipboard" } else { "" },
                if access.clipboard_files { " --clipboard-files" } else { "" },
                if access.audio { " --audio" } else { "" });
        }
    }
    println!("节点登录用 approve <编号>，桌面共享请核对上方的授权范围。用 deny <编号> 拒绝任一请求。");
}

/// "新连接需要确认" for `run`: asks on the terminal when there is one; otherwise the owner
/// answers with `nexterm-node approve / deny` from another shell (the host logs how).
fn terminal_approval(host: NodeHost) -> ApprovalHook {
    // One question at a time on the terminal: a reader thread takes "y" / "n" lines.
    let (tx, rx) = std::sync::mpsc::channel::<ApprovalRequest>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        while let Ok(req) = rx.recv() {
            let left = req
                .expires_at
                .saturating_sub(
                    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
                )
                / 1000;
            eprintln!("\n[node] 新连接请求 [{}]：{}。允许吗？(y/N，{left} 秒内回答)", req.id, describe_request(&req));
            let mut line = String::new();
            if stdin.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let allow = matches!(line.trim(), "y" | "Y" | "yes" | "是");
            let accepted = match (allow, req.desktop) {
                (true, Some(scope)) => host.approve_desktop(req.id, scope, req.expires_at),
                _ => host.answer_approval(req.id, allow),
            };
            if accepted {
                eprintln!("[node] {}连接请求 [{}]", if allow { "已允许" } else { "已拒绝" }, req.id);
            } else {
                eprintln!("[node] 连接请求 [{}] 已结束（超时或对方已断开）", req.id);
            }
        }
    });
    Arc::new(move |req| {
        let _ = tx.send(req);
    })
}

async fn init(dir: &Path, relay: Option<String>, token: Option<String>, name: Option<String>, lan: Option<u16>) -> Result<(), String> {
    let relay = relay.unwrap_or_default().trim().to_string();
    if relay.is_empty() && lan.is_none() {
        return Err("请给出 --relay <中继地址>；只在本机局域网使用时用 --lan <端口>".into());
    }
    if !relay.is_empty() && nexterm_core::relay_link::relay_urls(&relay).is_none() {
        return Err(format!("中继地址无效：{relay}（应以 https:// 或 http:// 开头）"));
    }
    let store = NodeStore::new(dir);
    let _lock = store.lock()?;
    let mut cfg = if store.config_exists() { store.load_config()? } else { NodeConfig::default() };
    let relay_changed = cfg.relay.trim() != relay;
    cfg.relay = relay.clone();
    if let Some(t) = token {
        cfg.token = t;
    }
    if let Some(n) = name {
        cfg.name = n;
    }
    if let Some(port) = lan {
        if port == 0 {
            return Err("--lan 端口无效：0".into());
        }
        cfg.direct.enabled = true;
        cfg.direct.port = port;
    }
    store.save_config(&cfg)?;
    if relay_changed && store.load_node_id()?.is_some() {
        // An ID only means something on the relay that assigned it.
        store.save_node_id(None)?;
    }
    let host = NodeHost::open(store.clone())?;
    eprintln!("数据目录：{}", dir.display());
    if relay.is_empty() {
        let id = host.ensure_node_id()?;
        println!("节点 ID：{}（由身份密钥生成）", id.display());
        println!("局域网直连端口：{}，运行 `nexterm-node run` 开始监听。", cfg.direct.port);
        return Ok(());
    }
    let id = host.register().await.map_err(|e| format!("向中继登记失败：{e}（node.toml 已保存，可以稍后运行 nexterm-node run 重试）"))?;
    println!("节点 ID：{}", id.display());
    println!("运行 `nexterm-node run` 让节点上线；`nexterm-node code` 查看一次性密码。");
    Ok(())
}

async fn run(dir: &Path) -> Result<(), String> {
    let store = NodeStore::new(dir);
    let _lock = store.lock()?;
    let host = NodeHost::open(store)?;
    #[cfg(windows)]
    host.install_desktop(nexterm_node_desktop::open);
    let ctl = control::serve(host.clone(), dir).await?;
    eprintln!("[node] 数据目录：{}", dir.display());
    let interactive = std::io::stdin().is_terminal();
    if interactive {
        host.set_approval(Some(terminal_approval(host.clone())));
    }
    if host.config().auth.require_confirm {
        if interactive {
            eprintln!("[node] 新连接需要确认：有连接请求时会在这里询问（也可在另一个窗口用 nexterm-node approve <编号>）");
        } else {
            eprintln!(
                "[node] 新连接需要确认：用 nexterm-node pending 查看，nexterm-node approve <编号> 允许，或在 node.toml 设 require_confirm = false"
            );
        }
    }
    match host.node_id() {
        Some(id) => eprintln!("[node] 节点 ID：{}", id.display()),
        None => eprintln!("[node] 尚未登记，连上中继后分配节点 ID"),
    }
    if host.config().direct.enabled {
        eprintln!("[node] 局域网直连已开启，端口 {}", host.config().direct.port);
    }
    let runner = {
        let host = host.clone();
        tokio::spawn(async move { host.run().await })
    };
    stop_signal().await;
    eprintln!("[node] 正在停止…");
    host.shutdown();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), runner).await;
    ctl.abort();
    control::remove_endpoint(dir);
    Ok(())
}

/// Ctrl+C, or SIGTERM (`systemctl stop`) outside Windows.
async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn fmt_time(ms: u64) -> String {
    if ms == 0 {
        return "-".into();
    }
    let secs = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0))
        .saturating_sub(ms)
        / 1000;
    match secs {
        0..=59 => format!("{secs} 秒前"),
        60..=3599 => format!("{} 分钟前", secs / 60),
        3600..=86399 => format!("{} 小时前", secs / 3600),
        _ => format!("{} 天前", secs / 86400),
    }
}

fn fmt_bytes(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1048575 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1048576.0),
    }
}

fn print_devices(v: &Value) {
    let list = v.as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        println!("没有信任设备。");
        return;
    }
    println!("{:<32}  {:<20} {:<8} {:<10} {:<12} 连接", "设备 ID", "名称", "系统", "登录方式", "最后在线");
    for d in list {
        let s = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let n = |k: &str| d.get(k).and_then(Value::as_u64).unwrap_or(0);
        println!(
            "{:<32}  {:<20} {:<8} {:<10} {:<12} {}",
            s("id"),
            s("name"),
            s("os"),
            s("authKind"),
            fmt_time(n("lastSeen")),
            n("connections")
        );
    }
}

fn print_status(st: &HostStatus) {
    let id = st.node_id.as_deref().and_then(|s| NodeId::parse(s).ok()).map(|i| i.display());
    println!("节点 ID      {}", id.unwrap_or_else(|| "（尚未登记）".into()));
    println!("名称         {}", st.name);
    let relay = match &st.relay_state {
        RelayState::Idle => "未连接".to_string(),
        RelayState::Connecting => "正在连接".to_string(),
        RelayState::Online => "在线".to_string(),
        RelayState::Offline { error } => format!("离线（{error}）"),
    };
    println!("中继         {}  {}", st.relay, relay);
    let direct = match &st.direct {
        DirectState::Disabled => "已关闭".to_string(),
        DirectState::Listening { reach, .. } if reach.is_empty() => "正在监听".to_string(),
        DirectState::Listening { reach, .. } => format!("监听 {}", reach.join(" / ")),
        DirectState::Error { error } => format!("不可用（{error}）"),
    };
    println!("局域网直连   {direct}");
    println!("一次性密码   {}", if st.one_time_enabled { "已启用（nexterm-node code 查看）" } else { "已关闭" });
    println!("永久密码     {}", if st.permanent_set { "已设置" } else { "未设置" });
    println!("信任设备     {} 台", st.trusted_devices);
    if st.sessions.is_empty() {
        println!("当前连接     无");
    } else {
        println!("当前连接：");
        for s in &st.sessions {
            let who = if s.device_name.is_empty() { s.peer.clone() } else { format!("{}（{}）", s.device_name, s.peer) };
            let rtt = s.rtt_ms.map(|r| format!("，延迟 {r} ms")).unwrap_or_default();
            println!("  [{}] {}  {}{}，{}", s.id, who, s.auth.as_str(), rtt, fmt_time(s.since));
            for f in &s.streams {
                println!(
                    "      {}  {} {}  收 {} / 发 {}",
                    f.key,
                    f.kind,
                    f.target,
                    fmt_bytes(f.bytes_in),
                    fmt_bytes(f.bytes_out)
                );
            }
        }
    }
    println!("最近 10 分钟失败的尝试：{} 次", st.recent_failure_count);
    for f in st.recent_failures.iter().rev().take(5) {
        println!("  {}  {}  {}  {}", fmt_time(f.time), if f.auth.is_empty() { "-" } else { &f.auth }, f.peer, f.reason);
    }
}
