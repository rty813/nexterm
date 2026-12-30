//! MCP tools that change the saved sessions: create_session, update_session, delete_session.
//!
//! The user confirms every change, shown with its exact contents, unless `mcpAutoAllow` is on:
//! then it is saved at once and the main window only says so. Passwords never pass through here in either direction: a
//! session refers to a login of the credential manager, or the user types it when connecting.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Map, Value};
use tauri::{AppHandle, Emitter};

use crate::credentials::Credential;
use crate::db::config::Engine;
use crate::models::{AuthType, JumpHostConfig, ProtocolType, SessionConfig};
use crate::storage::Storage;
use crate::via::name_of;

pub const TOOL_NAMES: &[&str] = &["create_session", "update_session", "delete_session"];

/// What create_session can make; the rest (ADB, custom command) is set up in the dialog.
const PROTOCOLS: &[&str] = &[
    "ssh", "telnet", "tcp", "serial", "rdp", "vnc", "database", "files", "api", "powershell", "cmd", "wsl", "gitbash",
];
const FILE_BACKENDS: &[&str] = &["sftp", "scp", "ftp", "ftps", "webdav", "s3"];
const ENGINES: &[&str] = &["mysql", "postgres", "sqlserver", "sqlite", "redis", "mongodb", "clickhouse"];
/// Arguments that are not session fields.
const CALL_ARGS: &[&str] = &["session", "reason", "timeout_sec"];
const SECRET_ARGS: &[&str] = &["password", "passphrase", "private_key", "secret", "secret_key", "token"];

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- tool definitions

fn login_props() -> Map<String, Value> {
    let v = json!({
        "username": { "type": "string" },
        "auth": { "type": "string", "enum": ["password", "private_key", "none"], "description": "认证方式，仅 SSH、SFTP、SCP 和跳板机" },
        "private_key_path": { "type": ["string", "null"], "description": "本机私钥文件的路径，配合 auth=private_key" },
        "credential": { "type": ["string", "null"], "description": "凭据管理器中已有登录凭据的名称或 id。null 取消引用" }
    });
    v.as_object().cloned().unwrap_or_default()
}

fn field_props() -> Map<String, Value> {
    let mut jump = login_props();
    jump.insert("host".into(), json!({ "type": "string" }));
    jump.insert("port".into(), json!({ "type": "integer", "minimum": 1, "maximum": 65535 }));
    let v = json!({
        "name": { "type": "string", "description": "会话名称" },
        "group": { "type": "string", "description": "分组，多级用 > 分隔，例如 \"生产>数据库\"。空字符串表示不分组" },
        "notes": { "type": ["string", "null"], "description": "备注，整体替换原内容。不要写入密码" },
        "host": { "type": "string", "description": "主机名或 IP。串口填端口名，例如 COM3。S3 填 endpoint，留空为 AWS" },
        "port": { "type": "integer", "minimum": 1, "maximum": 65535, "description": "新建时省略则用协议的默认端口。TCP 必填" },
        "startup_command": { "type": ["string", "null"], "description": "连接后自动执行的命令，仅 SSH 和本地终端" },
        "working_dir": { "type": ["string", "null"], "description": "启动目录，仅本地终端" },
        "baud_rate": { "type": "integer", "minimum": 1, "description": "串口波特率，默认 115200" },
        "domain": { "type": ["string", "null"], "description": "RDP 登录域" },
        "database": { "type": ["string", "null"], "description": "默认打开的数据库。Redis 为 db 编号" },
        "file": { "type": "string", "description": "SQLite 数据库文件路径" },
        "read_only": { "type": "boolean", "description": "数据库只读会话" },
        "path": { "type": ["string", "null"], "description": "文件会话的初始目录" },
        "https": { "type": "boolean", "description": "WebDAV / S3 是否使用 HTTPS，默认 true" },
        "base_path": { "type": ["string", "null"], "description": "WebDAV 根路径，例如 /dav/" },
        "region": { "type": ["string", "null"], "description": "S3 区域" },
        "bucket": { "type": ["string", "null"], "description": "S3 存储桶" },
        "path_style": { "type": "boolean", "description": "S3 使用路径风格地址（MinIO 等）" },
        "via": { "type": ["string", "null"], "description": "经由的已保存 SSH 会话（名称或 id），仅数据库、文件、RDP / VNC 和 API 会话。会清除跳板机、代理和节点。null 取消" },
        "jump_host": {
            "type": ["object", "null"],
            "properties": jump,
            "description": "SSH 跳板机，用于 SSH、数据库、文件和 RDP / VNC 会话。修改时只改传入的字段，null 移除"
        }
    });
    let mut props = v.as_object().cloned().unwrap_or_default();
    props.extend(login_props());
    props
}

pub fn tool_defs() -> Vec<Value> {
    let call = |props: &mut Map<String, Value>| {
        props.insert("reason".into(), json!({ "type": "string", "description": "向用户说明原因，显示在确认弹窗里" }));
        props.insert(
            "timeout_sec".into(),
            json!({ "type": "integer", "minimum": 1, "maximum": 600, "description": "最长等待用户确认的秒数，默认 50" }),
        );
    };
    let session = json!({ "type": "string", "description": "已保存会话的名称或 id（来自 list_sessions）" });

    let mut create = field_props();
    create.insert("protocol".into(), json!({ "type": "string", "enum": PROTOCOLS }));
    create.insert("engine".into(), json!({ "type": "string", "enum": ENGINES, "description": "数据库类型，protocol 为 database 时必填" }));
    create.insert(
        "backend".into(),
        json!({ "type": "string", "enum": FILE_BACKENDS, "description": "文件协议，protocol 为 files 时必填" }),
    );
    call(&mut create);
    let mut update = field_props();
    update.insert("session".into(), session.clone());
    call(&mut update);
    let mut delete = Map::new();
    delete.insert("session".into(), session);
    call(&mut delete);

    vec![
        json!({
            "name": "create_session",
            "description": "新建并保存一个会话，返回会话 id，不会打开或连接它（用 open_session 打开）。由用户在 Nexterm 中确认（开启 MCP 免确认时直接保存）。不接受密码：用 credential 引用已有凭据，或由用户在首次连接时输入。只是临时连接时用 open_session 的 target，不需要新建。",
            "inputSchema": { "type": "object", "properties": create, "required": ["name", "protocol", "reason"], "additionalProperties": false },
            "annotations": { "destructiveHint": false }
        }),
        json!({
            "name": "update_session",
            "description": "修改一个已保存的会话，只改传入的字段，其余设置不变。不能修改协议、数据库类型和文件协议。修改用户名或认证方式会清除会话里保存的密码。由用户确认（开启 MCP 免确认时直接保存）。已打开的窗格要重新打开后才使用新设置。",
            "inputSchema": { "type": "object", "properties": update, "required": ["session", "reason"], "additionalProperties": false },
            "annotations": { "destructiveHint": true }
        }),
        json!({
            "name": "delete_session",
            "description": "删除一个已保存的会话，不能撤销。经由它连接的其他会话会失去这条路由。已打开的窗格不会关闭。由用户确认（开启 MCP 免确认时直接删除），只在用户明确要求时使用。",
            "inputSchema": { "type": "object", "properties": delete, "required": ["session", "reason"], "additionalProperties": false },
            "annotations": { "destructiveHint": true }
        }),
    ]
}

// ---------------------------------------------------------------- editing a session

type Args = Map<String, Value>;

/// A text argument: absent, cleared (null or empty), or set.
fn text(args: &Args, key: &str, multiline: bool) -> Result<Option<Option<String>>, String> {
    let max = if multiline { 4000 } else { 500 };
    match args.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.chars().count() > max {
                return Err(format!("{key} 不能超过 {max} 个字符"));
            }
            // Also keeps a value from posing as another line of the confirmation.
            if s.chars().any(|c| c.is_control() && !(multiline && matches!(c, '\n' | '\r' | '\t'))) {
                return Err(format!("{key} 不能包含换行或控制字符"));
            }
            Ok(Some(Some(s.to_string()).filter(|s| !s.is_empty())))
        }
        Some(_) => Err(format!("{key} 必须是字符串")),
    }
}

fn line(args: &Args, key: &str) -> Result<Option<Option<String>>, String> {
    text(args, key, false)
}

fn flag(args: &Args, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("{key} 必须是 true 或 false")),
    }
}

fn number(args: &Args, key: &str, max: u64) -> Result<Option<u64>, String> {
    match args.get(key) {
        None => Ok(None),
        Some(v) => match v.as_u64() {
            Some(n) if (1..=max).contains(&n) => Ok(Some(n)),
            _ => Err(format!("{key} 必须是 1 到 {max} 的整数")),
        },
    }
}

fn host_arg(args: &Args, key: &str) -> Result<Option<String>, String> {
    let Some(host) = line(args, key)? else { return Ok(None) };
    let host = host.unwrap_or_default();
    if host.contains(char::is_whitespace) || host.contains("://") || host.contains('@') {
        return Err(format!("{key} 只填主机名或 IP，端口、用户名用单独的参数"));
    }
    Ok(Some(host))
}

/// "生产 > 数据库" -> "生产>数据库", as the session tree stores it.
fn group_path(raw: &str) -> String {
    raw.split('>').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(">")
}

fn engine_of(s: &SessionConfig) -> &str {
    s.db.as_ref().map(|d| d.engine.trim()).unwrap_or("")
}

fn is_local(p: &ProtocolType) -> bool {
    matches!(p, ProtocolType::Powershell | ProtocolType::Cmd | ProtocolType::Wsl | ProtocolType::GitBash)
}

/// Logs in like SSH: password, key or none.
fn ssh_login(s: &SessionConfig) -> bool {
    s.protocol == ProtocolType::Ssh || (s.protocol == ProtocolType::Files && s.files.as_ref().is_none_or(|f| f.is_ssh()))
}

/// A MongoDB session set up with a connection string: it decides the address and database.
fn has_uri(s: &SessionConfig) -> bool {
    let uri = s.db.as_ref().and_then(|d| d.options.as_ref()).and_then(|o| o.get("uri")).and_then(Value::as_str);
    uri.is_some_and(|u| !u.trim().is_empty())
}

/// The fields an agent may set on this session.
fn fields_of(s: &SessionConfig) -> Vec<&'static str> {
    let mut f = vec!["name", "group", "notes"];
    let backend = s.files.as_ref().map(|c| c.backend.as_str()).unwrap_or("");
    match s.protocol {
        ProtocolType::Ssh => f.extend(["host", "port", "username", "auth", "private_key_path", "credential", "startup_command", "jump_host"]),
        ProtocolType::Telnet => f.extend(["host", "port", "username", "credential"]),
        ProtocolType::Tcp => f.extend(["host", "port"]),
        ProtocolType::Serial => f.extend(["host", "baud_rate"]),
        // The desktop of a node itself has no address of its own.
        ProtocolType::Rdp if s.node_desktop() => {}
        ProtocolType::Rdp => f.extend(["host", "port", "username", "credential", "domain", "jump_host", "via"]),
        ProtocolType::Vnc => f.extend(["host", "port", "username", "credential", "jump_host", "via"]),
        ProtocolType::Database if engine_of(s) == "sqlite" => f.extend(["file", "read_only"]),
        ProtocolType::Database if has_uri(s) => f.extend(["read_only", "jump_host", "via"]),
        ProtocolType::Database => f.extend(["host", "port", "username", "credential", "database", "read_only", "jump_host", "via"]),
        ProtocolType::Files => {
            f.extend(["host", "port", "username", "credential", "path", "jump_host", "via"]);
            match backend {
                "webdav" => f.extend(["https", "base_path"]),
                "s3" => f.extend(["https", "region", "bucket", "path_style"]),
                _ if ssh_login(s) => f.extend(["auth", "private_key_path"]),
                _ => {}
            }
        }
        ProtocolType::Api => f.push("via"),
        _ if is_local(&s.protocol) => f.extend(["startup_command", "working_dir"]),
        _ => {}
    }
    f
}

/// Refuse what would silently do nothing, and secrets.
fn check_args(args: &Args, allowed: &[&str], what: &str) -> Result<(), String> {
    if let Some(key) = args.keys().find(|k| SECRET_ARGS.contains(&k.as_str())) {
        return Err(format!("不接受参数 {key}：密码和密钥内容不能经 MCP 传入。请用 credential 引用凭据管理器中的凭据，或让用户在首次连接时输入。"));
    }
    match args.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(key) => Err(format!("{what}不支持参数 {key}。可用：{}", allowed.join("、"))),
        None => Ok(()),
    }
}

fn find_credential<'a>(list: &'a [Credential], key: &str) -> Result<&'a Credential, String> {
    let logins: Vec<&Credential> = list.iter().filter(|c| c.login).collect();
    if let Some(c) = logins.iter().find(|c| c.id == key) {
        return Ok(c);
    }
    let named: Vec<&&Credential> = logins.iter().filter(|c| c.name.trim().eq_ignore_ascii_case(key)).collect();
    match named.len() {
        1 => Ok(named[0]),
        0 => {
            let names: Vec<&str> = logins.iter().map(|c| c.name.as_str()).collect();
            let known = if names.is_empty() { "凭据管理器中还没有登录凭据。".to_string() } else { format!("可用的凭据：{}", names.join("、")) };
            Err(format!("没有找到登录凭据「{key}」。{known}"))
        }
        _ => Err(format!(
            "有 {} 个凭据名为「{key}」，请改用 id：{}",
            named.len(),
            named.iter().map(|c| c.id.as_str()).collect::<Vec<_>>().join("、")
        )),
    }
}

/// The login of a session or of its jump host.
struct Login<'a> {
    username: &'a mut String,
    auth: &'a mut AuthType,
    password: &'a mut Option<String>,
    key: &'a mut Option<String>,
    passphrase: &'a mut Option<String>,
    credential: &'a mut Option<String>,
    /// Password, key or none; otherwise only user name and password.
    ssh: bool,
    /// The credential's user name is not used (VNC: a user name selects ARD).
    own_username: bool,
}

/// Returns whether a saved password was dropped.
fn edit_login(l: Login<'_>, args: &Args, credentials: &[Credential]) -> Result<bool, String> {
    let had_secret = l.password.as_deref().is_some_and(|p| !p.is_empty());
    let username = line(args, "username")?.map(Option::unwrap_or_default);
    let auth = match args.get("auth") {
        None => None,
        Some(v) => Some(match v.as_str() {
            Some("password") => AuthType::Password,
            Some("private_key") => AuthType::PrivateKey,
            Some("none") => AuthType::None,
            _ => return Err("auth 只能是 password、private_key 或 none".into()),
        }),
    };
    let key = line(args, "private_key_path")?;

    match line(args, "credential")? {
        Some(Some(name)) => {
            let c = find_credential(credentials, &name)?;
            if !l.ssh && c.auth_type == AuthType::PrivateKey {
                return Err(format!("凭据「{}」是私钥，只有 SSH / SFTP / SCP 能使用私钥凭据", c.name));
            }
            *l.credential = Some(c.id.clone());
            if l.ssh {
                *l.auth = c.auth_type.clone();
            }
            (*l.password, *l.key, *l.passphrase) = (None, None, None);
        }
        Some(None) => {
            if l.credential.take().is_some() && l.ssh {
                *l.auth = AuthType::Password;
            }
        }
        None => {}
    }

    if let Some(id) = l.credential.clone() {
        // The credential decides the login; what it leaves open is the session's.
        let c = credentials.iter().find(|c| c.id == id);
        let name = c.map(|c| c.name.as_str()).unwrap_or("（已删除）");
        if auth.is_some() || key.is_some() {
            return Err(format!("登录使用凭据「{name}」，不能同时设置 auth 或 private_key_path。要改为手动登录请传 credential: null。"));
        }
        let fixed = c.map(|c| c.username.as_str()).filter(|u| !u.is_empty() && !l.own_username);
        match (fixed, username) {
            (Some(fixed), Some(u)) if u != fixed => {
                return Err(format!("用户名由凭据「{name}」决定（{fixed}）。要用其他用户名，请换一个凭据，或传 credential: null 改为手动登录。"));
            }
            (Some(fixed), _) => *l.username = fixed.to_string(),
            (None, Some(u)) => *l.username = u,
            (None, None) => {}
        }
        return Ok(had_secret && l.password.is_none());
    }

    if let Some(u) = username.filter(|u| u != l.username) {
        *l.username = u;
        *l.password = None;
    }
    if let Some(key) = key.filter(|k| k != l.key) {
        *l.key = key;
        *l.passphrase = None;
        // A key was named: that is how to log in, unless `auth` says otherwise.
        if l.key.is_some() && auth.is_none() {
            *l.auth = AuthType::PrivateKey;
            *l.password = None;
        }
    }
    if let Some(auth) = auth.filter(|a| a != l.auth) {
        *l.auth = auth;
        *l.password = None;
    }
    if l.ssh && *l.auth == AuthType::PrivateKey && l.key.as_deref().unwrap_or("").is_empty() {
        return Err("auth 为 private_key 时需要 private_key_path，或用 credential 引用私钥凭据".into());
    }
    Ok(had_secret && l.password.is_none())
}

fn edit_jump(session: &mut SessionConfig, value: &Value, credentials: &[Credential]) -> Result<bool, String> {
    let args = match value {
        Value::Null => {
            session.jump_host = None;
            return Ok(false);
        }
        Value::Object(args) => args,
        _ => return Err("jump_host 必须是对象或 null".into()),
    };
    check_args(args, &["host", "port", "username", "auth", "private_key_path", "credential"], "跳板机")?;
    let mut jump = session.jump_host.clone().filter(|j| j.enabled).unwrap_or(JumpHostConfig {
        enabled: true,
        host: String::new(),
        port: 22,
        username: String::new(),
        auth_type: AuthType::Password,
        password: None,
        private_key_path: None,
        passphrase: None,
        credential_id: None,
    });
    if let Some(host) = host_arg(args, "host")? {
        jump.host = host;
    }
    if jump.host.trim().is_empty() {
        return Err("jump_host 需要 host".into());
    }
    if let Some(port) = number(args, "port", 65535)? {
        jump.port = port as u16;
    }
    let dropped = edit_login(
        Login {
            username: &mut jump.username,
            auth: &mut jump.auth_type,
            password: &mut jump.password,
            key: &mut jump.private_key_path,
            passphrase: &mut jump.passphrase,
            credential: &mut jump.credential_id,
            ssh: true,
            own_username: false,
        },
        args,
        credentials,
    )
    .map_err(|e| format!("跳板机：{e}"))?;
    session.jump_host = Some(jump);
    Ok(dropped)
}

/// `args` on top of `base` (a saved session, or the skeleton of a new one). Settings the
/// agent does not name stay as they are. Returns the session and whether a saved password
/// of it was dropped.
fn edit(base: &SessionConfig, args: &Args, sessions: &[SessionConfig], credentials: &[Credential]) -> Result<(SessionConfig, bool), String> {
    let mut s = base.clone();
    let mut dropped = false;
    if let Some(name) = line(args, "name")? {
        s.label = name.ok_or("name 不能为空")?;
    }
    if let Some(group) = line(args, "group")? {
        s.group = group_path(&group.unwrap_or_default());
    }
    if let Some(notes) = text(args, "notes", true)? {
        match notes {
            Some(n) => s.extra.insert("notes".into(), Value::String(n)),
            None => s.extra.remove("notes"),
        };
    }
    if let Some(host) = host_arg(args, "host")? {
        s.host = host;
    }
    if let Some(port) = number(args, "port", 65535)? {
        s.port = port as u16;
    }
    if ["username", "auth", "private_key_path", "credential"].iter().any(|k| args.contains_key(*k)) {
        let (ssh, own_username) = (ssh_login(&s), s.protocol == ProtocolType::Vnc);
        dropped |= edit_login(
            Login {
                username: &mut s.username,
                auth: &mut s.auth_type,
                password: &mut s.password,
                key: &mut s.private_key_path,
                passphrase: &mut s.passphrase,
                credential: &mut s.credential_id,
                ssh,
                own_username,
            },
            args,
            credentials,
        )?;
    }
    if let Some(command) = line(args, "startup_command")? {
        s.startup_command = command;
    }
    if let Some(dir) = line(args, "working_dir")? {
        s.working_dir = dir;
    }
    if let Some(baud) = number(args, "baud_rate", 100_000_000)? {
        s.serial.get_or_insert_with(Default::default).baud_rate = baud as u32;
    }
    if let Some(domain) = line(args, "domain")? {
        s.desktop.get_or_insert_with(Default::default).domain = domain.unwrap_or_default();
    }
    if let Some(db) = s.db.as_mut() {
        if let Some(name) = line(args, "database")? {
            if db.engine == "redis" {
                let index: u64 = name.as_deref().unwrap_or("0").parse().map_err(|_| "Redis 的 database 必须是 db 编号，例如 \"2\"")?;
                let options = db.options.get_or_insert_with(|| json!({}));
                if !options.is_object() {
                    *options = json!({});
                }
                options["db"] = json!(index);
            } else {
                db.database = name.unwrap_or_default();
            }
        }
        if let Some(file) = line(args, "file")? {
            db.file = file.unwrap_or_default();
        }
        if let Some(on) = flag(args, "read_only")? {
            db.read_only = on;
        }
    }
    if let Some(files) = s.files.as_mut() {
        let default_port = |https: bool| if https { 443 } else { 80 };
        if let Some(on) = flag(args, "https")? {
            // A port left at the scheme's default follows it.
            if !args.contains_key("port") && s.port == default_port(files.https) {
                s.port = default_port(on);
            }
            files.https = on;
        }
        for (key, slot) in [
            ("path", &mut files.path),
            ("base_path", &mut files.base_path),
            ("region", &mut files.region),
            ("bucket", &mut files.bucket),
        ] {
            if let Some(v) = line(args, key)? {
                *slot = v.unwrap_or_default();
            }
        }
        if let Some(on) = flag(args, "path_style")? {
            files.path_style = on;
        }
    }

    match line(args, "via")? {
        Some(Some(key)) => {
            if args.get("jump_host").is_some_and(|j| !j.is_null()) {
                return Err("via 和 jump_host 只能设置一个".into());
            }
            let ssh: Vec<SessionConfig> = sessions.iter().filter(|x| x.protocol == ProtocolType::Ssh).cloned().collect();
            let through = crate::mcp::find_session(&ssh, &key).map_err(|e| format!("via 需要一个已保存的 SSH 会话。{e}"))?;
            s.via = Some(through.id.clone());
            crate::via::normalize(&mut s);
        }
        Some(None) => s.via = None,
        None => {}
    }
    if let Some(jump) = args.get("jump_host") {
        if !jump.is_null() && s.via_session().is_some() {
            return Err("会话已设置经由 SSH 会话，不能再用跳板机。要改用跳板机请同时传 via: null。".into());
        }
        dropped |= edit_jump(&mut s, jump, credentials)?;
    }
    check_complete(&s)?;
    Ok((s, dropped))
}

fn check_complete(s: &SessionConfig) -> Result<(), String> {
    let host_optional = match s.protocol {
        ProtocolType::Files => s.files.as_ref().is_some_and(|f| f.backend == "s3"),
        ProtocolType::Database => engine_of(s) == "sqlite" || has_uri(s),
        ProtocolType::Rdp => s.node_desktop(),
        ProtocolType::Ssh | ProtocolType::Telnet | ProtocolType::Tcp | ProtocolType::Serial | ProtocolType::Vnc => false,
        _ => true,
    };
    if !host_optional && s.host.trim().is_empty() {
        return Err(if s.protocol == ProtocolType::Serial { "缺少 host（串口名，例如 COM3）" } else { "缺少 host" }.into());
    }
    if s.protocol == ProtocolType::Tcp && s.port == 0 {
        return Err("TCP 会话缺少 port".into());
    }
    if engine_of(s) == "sqlite" && s.db.as_ref().is_some_and(|d| d.file.trim().is_empty()) {
        return Err("SQLite 会话缺少 file（数据库文件路径）".into());
    }
    Ok(())
}

/// The skeleton create_session's fields are put on.
fn new_session(args: &Args) -> Result<SessionConfig, String> {
    let protocol = args.get("protocol").and_then(Value::as_str).unwrap_or("");
    if !PROTOCOLS.contains(&protocol) {
        return Err(format!("protocol 必须是以下之一：{}", PROTOCOLS.join("、")));
    }
    let choice = |key: &str, wanted: &str, list: &[&str]| -> Result<Option<String>, String> {
        match args.get(key).and_then(Value::as_str) {
            _ if protocol != wanted && args.contains_key(key) => Err(format!("{key} 只用于 protocol 为 {wanted} 的会话")),
            _ if protocol != wanted => Ok(None),
            Some(v) if list.contains(&v) => Ok(Some(v.to_string())),
            _ => Err(format!("protocol 为 {wanted} 时，{key} 必须是以下之一：{}", list.join("、"))),
        }
    };
    let engine = choice("engine", "database", ENGINES)?;
    let backend = choice("backend", "files", FILE_BACKENDS)?;
    let port = match (protocol, engine.as_deref(), backend.as_deref()) {
        ("ssh", ..) => 22,
        ("telnet", ..) => 23,
        ("rdp", ..) => 3389,
        ("vnc", ..) => 5900,
        (_, Some(engine), _) => Engine::parse(engine).map(|e| e.default_port()).unwrap_or(0),
        (_, _, Some("sftp" | "scp")) => 22,
        (_, _, Some("ftp" | "ftps")) => 21,
        (_, _, Some(_)) => 443,
        _ => 0,
    };
    let auth = if matches!(protocol, "ssh" | "files") { "password" } else { "none" };
    let mut v = json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "label": "",
        "protocol": protocol,
        "port": port,
        "authType": auth,
    });
    if let Some(engine) = engine {
        v["db"] = json!({ "engine": engine });
    }
    if let Some(backend) = backend {
        v["files"] = json!({ "backend": backend, "https": true });
    }
    match protocol {
        "api" => v["api"] = json!({}),
        "serial" => v["serial"] = json!({}),
        _ => {}
    }
    serde_json::from_value(v).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- describing a session

fn auth_name(auth: &AuthType) -> &'static str {
    match auth {
        AuthType::Password => "password",
        AuthType::PrivateKey => "private_key",
        AuthType::None => "none",
    }
}

/// Names as the user knows them, with the id where a name alone would be ambiguous.
fn credential_name(credentials: &[Credential], id: &str) -> String {
    match credentials.iter().find(|c| c.id == id) {
        Some(c) if credentials.iter().filter(|x| x.name == c.name).count() > 1 => format!("{} ({id})", c.name),
        Some(c) => c.name.clone(),
        None => id.to_string(),
    }
}

fn via_name(sessions: &[SessionConfig], id: &str) -> String {
    match sessions.iter().find(|s| s.id == id) {
        Some(s) if sessions.iter().filter(|x| name_of(x) == name_of(s)).count() > 1 => format!("{} ({id})", name_of(s)),
        Some(s) => name_of(s),
        None => id.to_string(),
    }
}

/// The session in the arguments' terms, without empty fields and without secrets.
/// Notes and startup commands may hold what the user would not show an agent: `private`
/// includes them (for the user's own confirmation only).
fn facts(s: &SessionConfig, sessions: &[SessionConfig], credentials: &[Credential], private: bool) -> Vec<(&'static str, Value)> {
    let mut f: Vec<(&'static str, Value)> = Vec::new();
    let mut put = |key: &'static str, v: Value| {
        if !v.is_null() && v.as_str() != Some("") {
            f.push((key, v));
        }
    };
    put("name", json!(s.label));
    put("group", json!(s.group));
    put("protocol", serde_json::to_value(&s.protocol).unwrap_or_default());
    if let Some(db) = &s.db {
        put("engine", json!(db.engine));
        put("file", json!(db.file));
    }
    if let Some(files) = &s.files {
        put("backend", json!(files.backend));
    }
    put("host", json!(s.host.trim()));
    if s.port > 0 {
        put("port", json!(s.port));
    }
    if let Some(serial) = &s.serial {
        put("baud_rate", json!(serial.baud_rate));
    }
    put("username", json!(s.username));
    if let Some(id) = &s.credential_id {
        put("credential", json!(credential_name(credentials, id)));
    } else if ssh_login(s) {
        put("auth", json!(auth_name(&s.auth_type)));
        if s.auth_type == AuthType::PrivateKey {
            put("private_key_path", json!(s.private_key_path));
        }
    }
    if let Some(d) = &s.desktop {
        put("domain", json!(d.domain));
    }
    if let Some(db) = &s.db {
        let index = db.options.as_ref().and_then(|o| o.get("db")).and_then(Value::as_u64).filter(|_| db.engine == "redis");
        put("database", index.map(|i| json!(i.to_string())).unwrap_or_else(|| json!(db.database)));
        put("read_only", json!(db.read_only));
    }
    if let Some(files) = &s.files {
        put("path", json!(files.path));
        put("base_path", json!(files.base_path));
        put("region", json!(files.region));
        put("bucket", json!(files.bucket));
        if matches!(files.backend.as_str(), "webdav" | "s3") {
            put("https", json!(files.https));
        }
        if files.backend == "s3" {
            put("path_style", json!(files.path_style));
        }
    }
    if let Some(id) = s.via_session() {
        put("via", json!(via_name(sessions, id)));
    }
    if let Some(j) = s.jump_host.as_ref().filter(|j| j.enabled) {
        let mut v = json!({ "host": j.host, "port": j.port, "username": j.username });
        if let Some(id) = &j.credential_id {
            v["credential"] = json!(credential_name(credentials, id));
        } else {
            v["auth"] = json!(auth_name(&j.auth_type));
            if j.auth_type == AuthType::PrivateKey {
                v["private_key_path"] = json!(j.private_key_path);
            }
        }
        put("jump_host", v);
    }
    put("node", json!(s.node));
    if s.proxy_profile_id.is_some() || s.proxy.as_ref().is_some_and(|p| !p.kind.is_empty() && p.kind != "none") {
        put("proxy", json!(true));
    }
    put("working_dir", json!(s.working_dir));
    let notes = s.extra.get("notes").and_then(Value::as_str);
    if private {
        put("startup_command", json!(s.startup_command));
        put("notes", json!(notes));
    } else {
        if s.startup_command.as_deref().is_some_and(|c| !c.is_empty()) {
            put("hasStartupCommand", json!(true));
        }
        if notes.is_some_and(|n| !n.is_empty()) {
            put("hasNotes", json!(true));
        }
    }
    f
}

/// What list_sessions tells an agent about a session.
pub fn listed(s: &SessionConfig, sessions: &[SessionConfig], credentials: &[Credential]) -> Value {
    let mut v = json!({ "id": s.id, "name": s.label, "group": s.group, "host": s.host, "port": s.port, "username": s.username });
    for (key, value) in facts(s, sessions, credentials, false) {
        v[key] = value;
    }
    v
}

/// One line of the confirmation. The frontend names the field.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub field: &'static str,
    pub before: Option<String>,
    pub after: Option<String>,
}

fn shown(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(j) => {
            let get = |k: &str| j.get(k).and_then(Value::as_str).unwrap_or("");
            let user = if get("username").is_empty() { String::new() } else { format!("{}@", get("username")) };
            let login = [get("credential"), get("private_key_path"), get("auth")].into_iter().find(|s| !s.is_empty()).unwrap_or("");
            format!("{user}{}:{} · {login}", get("host"), j.get("port").unwrap_or(&Value::Null))
        }
        v => v.to_string(),
    }
}

type Facts = Vec<(&'static str, Value)>;

fn rows(before: Option<Facts>, after: Option<Facts>) -> Vec<Row> {
    let text = |f: &Option<Facts>, key: &str| f.as_ref().and_then(|f| f.iter().find(|(k, _)| *k == key)).map(|(_, v)| shown(v));
    let mut keys: Vec<&'static str> = Vec::new();
    for (key, _) in after.iter().chain(before.iter()).flatten() {
        if !keys.contains(key) {
            keys.push(key);
        }
    }
    let both = before.is_some() && after.is_some();
    keys.into_iter()
        .map(|field| Row { field, before: text(&before, field), after: text(&after, field) })
        .filter(|r| !both || r.before != r.after)
        .collect()
}

// ---------------------------------------------------------------- asking the user

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    Create,
    Update,
    Delete,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Warning {
    /// "loginFollows" (a saved login goes to the new address), "loginCleared" (the saved
    /// password is dropped), "referrers" (sessions losing their route), "duplicate" (sessions
    /// with the same target).
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
}

fn warning(kind: &'static str) -> Warning {
    Warning { kind, sessions: Vec::new() }
}

/// The confirmation dialog of the main window.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRequest {
    pub request_id: String,
    pub client: String,
    pub reason: String,
    pub action: Action,
    pub name: String,
    /// "me@host:22" of the session as it is saved, to tell sessions with the same name apart.
    pub target: String,
    pub rows: Vec<Row>,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone)]
enum Change {
    Create(SessionConfig),
    Update { before: SessionConfig, after: SessionConfig },
    Delete(SessionConfig),
}

struct Pending {
    request_id: String,
    change: Change,
}

#[derive(Default)]
struct State {
    /// One at a time.
    pending: Option<Pending>,
    /// Answers for the waiting call: refused (None), or what saving gave.
    answers: HashMap<String, Option<Result<(), String>>>,
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(Default::default)
}

fn has_login(s: &SessionConfig) -> bool {
    let set = |v: &Option<String>| v.as_deref().is_some_and(|v| !v.is_empty());
    s.credential_id.is_some() || set(&s.password) || set(&s.passphrase)
}

fn jump_address(s: &SessionConfig) -> Option<(&str, u16)> {
    s.jump_host.as_ref().filter(|j| j.enabled).map(|j| (j.host.trim(), j.port))
}

/// A login saved in `before` would be used against another server, or through another one.
fn login_follows(before: &SessionConfig, after: &SessionConfig) -> bool {
    let moved = before.host.trim() != after.host.trim()
        || before.port != after.port
        || before.via_session() != after.via_session()
        || jump_address(before) != jump_address(after)
        || before.files.as_ref().map(|f| f.https) != after.files.as_ref().map(|f| f.https);
    let jump_login = |s: &SessionConfig| {
        s.jump_host.as_ref().is_some_and(|j| {
            j.enabled && (j.credential_id.is_some() || j.password.as_deref().is_some_and(|p| !p.is_empty()))
        })
    };
    moved && (has_login(after) || (jump_address(before) != jump_address(after) && jump_login(before) && jump_login(after)))
}

/// Sessions going through `id`.
fn referrers(sessions: &[SessionConfig], id: &str) -> Vec<String> {
    sessions.iter().filter(|s| s.id != id && s.via.as_deref().map(str::trim) == Some(id)).map(name_of).collect()
}

/// Saved sessions with the same server and login as a new one.
fn same_target(sessions: &[SessionConfig], new: &SessionConfig) -> Vec<String> {
    let place = |s: &SessionConfig| {
        let db = s.db.as_ref().map(|d| (d.engine.clone(), d.file.to_lowercase(), d.database.clone()));
        let files = s.files.as_ref().map(|f| (f.backend.clone(), f.bucket.clone(), f.base_path.clone()));
        (s.protocol.clone(), s.host.trim().to_lowercase(), s.port, s.username.trim().to_string(), db, files)
    };
    // Local shells and API sessions have no target of their own.
    if new.host.trim().is_empty() && new.db.is_none() && new.files.is_none() {
        return Vec::new();
    }
    sessions.iter().filter(|s| place(s) == place(new)).map(name_of).collect()
}

/// The request for a tool call, or a message when there is nothing to change.
fn plan(name: &str, args: &Args, sessions: &[SessionConfig], credentials: &[Credential]) -> Result<Option<(Change, Vec<Row>, Vec<Warning>)>, String> {
    // Without the call's own arguments; null and absent stay apart.
    let fields: Args = args.iter().filter(|(k, _)| !CALL_ARGS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
    let described = |s: &SessionConfig| facts(s, sessions, credentials, true);
    let target = || {
        let key = args.get("session").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).ok_or("缺少参数 session")?;
        crate::mcp::find_session(sessions, key)
    };
    match name {
        "create_session" => {
            let base = new_session(args)?;
            let mut allowed = fields_of(&base);
            allowed.extend(["protocol", "engine", "backend"]);
            check_args(&fields, &allowed, "这种会话")?;
            if !fields.contains_key("name") {
                return Err("缺少参数 name".into());
            }
            let (session, _) = edit(&base, &fields, sessions, credentials)?;
            let same = same_target(sessions, &session);
            let warnings = if same.is_empty() { Vec::new() } else { vec![Warning { kind: "duplicate", sessions: same }] };
            let rows = rows(None, Some(described(&session)));
            Ok(Some((Change::Create(session), rows, warnings)))
        }
        "update_session" => {
            let before = target()?;
            check_args(&fields, &fields_of(before), &format!("会话「{}」", name_of(before)))?;
            let (after, dropped) = edit(before, &fields, sessions, credentials)?;
            let rows = rows(Some(described(before)), Some(described(&after)));
            if rows.is_empty() {
                return Ok(None);
            }
            let mut warnings = Vec::new();
            if login_follows(before, &after) {
                warnings.push(warning("loginFollows"));
            }
            if dropped {
                warnings.push(warning("loginCleared"));
            }
            Ok(Some((Change::Update { before: before.clone(), after }, rows, warnings)))
        }
        _ => {
            check_args(&fields, &[], "delete_session ")?;
            let session = target()?;
            let users = referrers(sessions, &session.id);
            let warnings = if users.is_empty() { Vec::new() } else { vec![Warning { kind: "referrers", sessions: users }] };
            Ok(Some((Change::Delete(session.clone()), rows(Some(described(session)), None), warnings)))
        }
    }
}

const CHANGED: &str = "会话在等待确认期间已被修改或删除，本次更改没有保存。请重新查看后再试。";

fn same(a: &SessionConfig, b: &SessionConfig) -> bool {
    serde_json::to_value(a).ok() == serde_json::to_value(b).ok()
}

/// Write an accepted change onto the sessions as they are now.
fn apply(list: &mut Vec<SessionConfig>, change: &Change) -> Result<(), String> {
    let at = |list: &[SessionConfig], s: &SessionConfig| list.iter().position(|x| same(x, s)).ok_or(CHANGED);
    let route_exists = |list: &[SessionConfig], s: &SessionConfig| match s.via_session() {
        Some(id) => crate::via::pick(list, id).map(|_| ()),
        None => Ok(()),
    };
    match change {
        Change::Create(s) => {
            route_exists(list, s)?;
            list.push(s.clone());
        }
        Change::Update { before, after } => {
            let i = at(list, before)?;
            // A route that was already broken does not stop other edits.
            if before.via_session() != after.via_session() {
                route_exists(list, after)?;
            }
            list[i] = after.clone();
        }
        Change::Delete(s) => {
            let i = at(list, s)?;
            list.remove(i);
            for x in list.iter_mut().filter(|x| x.via.as_deref().map(str::trim) == Some(s.id.as_str())) {
                x.via = None;
            }
        }
    }
    Ok(())
}

fn save(storage: &Storage, change: &Change) -> Result<(), String> {
    let mut list = storage.load_sessions().map_err(|e| e.to_string())?;
    apply(&mut list, change)?;
    storage.save_sessions(&list).map_err(|e| e.to_string())
}

/// Take a request out if it is still waiting: after a timeout there is nothing to answer.
fn take(request_id: &str) -> Option<Pending> {
    let mut st = lock(state());
    if st.pending.as_ref().is_some_and(|p| p.request_id == request_id) {
        st.pending.take()
    } else {
        None
    }
}

fn emit_done(app: &AppHandle, request_id: &str) {
    let _ = app.emit("mcp-session-request-done", json!({ "requestId": request_id }));
}

/// The user answered the dialog. `Ok(false)`: the request was no longer waiting.
pub fn respond(app: &AppHandle, ctx: &crate::AppContext, request_id: &str, accept: bool) -> Result<bool, String> {
    let Some(pending) = take(request_id) else { return Ok(false) };
    let answer = accept.then(|| commit(app, ctx, &pending.change));
    lock(state()).answers.insert(request_id.to_string(), answer.clone());
    emit_done(app, request_id);
    answer.unwrap_or(Ok(())).map(|()| true)
}

fn commit(app: &AppHandle, ctx: &crate::AppContext, change: &Change) -> Result<(), String> {
    {
        let storage = ctx.storage.lock().map_err(|e| e.to_string())?;
        save(&storage, change)?;
    }
    // Every window reloads its session list.
    let _ = app.emit("sessions-changed", ());
    Ok(())
}

/// Runs one of [`TOOL_NAMES`]: ask, wait for the answer, report. `alert` tells a user who is
/// not looking at Nexterm.
pub fn call(
    app: &AppHandle,
    ctx: &crate::AppContext,
    name: &str,
    args: &Value,
    client: String,
    wait: Duration,
    alert: impl FnOnce(String, String),
) -> Result<String, String> {
    let empty = Map::new();
    let args = args.as_object().unwrap_or(&empty);
    let reason: String = args.get("reason").and_then(Value::as_str).unwrap_or("").trim().chars().take(500).collect();
    let (sessions, credentials) = {
        let storage = ctx.storage.lock().map_err(|e| e.to_string())?;
        (storage.load_sessions().map_err(|e| e.to_string())?, storage.load_credentials().map_err(|e| e.to_string())?)
    };
    let Some((change, rows, warnings)) = plan(name, args, &sessions, &credentials)? else {
        return Ok("会话已经是这样的设置，没有需要修改的内容。".into());
    };
    let (action, session, verb) = match &change {
        Change::Create(s) => (Action::Create, s, "新建"),
        Change::Update { after, .. } => (Action::Update, after, "修改"),
        Change::Delete(s) => (Action::Delete, s, "删除"),
    };
    // An edited session goes by the name and target the user knows.
    let known = if let Change::Update { before, .. } = &change { before } else { session };
    let title = name_of(known);
    let request = SessionRequest {
        request_id: uuid::Uuid::new_v4().to_string(),
        client,
        reason,
        action,
        name: title.clone(),
        target: crate::mcp::session_summary(known),
        rows,
        warnings,
    };
    let id = session.id.clone();
    let result = listed(session, &sessions, &credentials);
    let done = || match action {
        Action::Delete => format!("已删除会话「{title}」（id: {id}）。"),
        _ => format!("已{verb}会话。\n{}", serde_json::to_string_pretty(&result).unwrap_or_default()),
    };
    if crate::mcp::auto_allow() {
        commit(app, ctx, &change).map_err(|e| format!("{verb}会话失败：{e}"))?;
        let _ = app.emit("mcp-session-saved", json!({ "action": action, "name": title }));
        return Ok(done());
    }
    {
        let mut st = lock(state());
        if st.pending.is_some() {
            return Err("已经有一个会话更改在等用户确认，请稍后再试。".into());
        }
        st.pending = Some(Pending { request_id: request.request_id.clone(), change });
    }
    let _ = app.emit("mcp-session-request", &request);
    alert(format!("{} 申请{verb}会话", request.client), title.clone());

    let start = Instant::now();
    let answer = loop {
        if let Some(answer) = lock(state()).answers.remove(&request.request_id) {
            break answer;
        }
        if start.elapsed() >= wait && take(&request.request_id).is_some() {
            emit_done(app, &request.request_id);
            return Err(format!("{} 秒内没有收到用户确认，请求已取消，没有保存任何更改。", wait.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    match answer {
        None => Err(format!("用户拒绝了{verb}会话的请求，没有保存任何更改。不要重复请求。")),
        Some(Err(e)) => Err(format!("{verb}会话失败：{e}")),
        Some(Ok(())) => Ok(done()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(v: Value) -> SessionConfig {
        serde_json::from_value(v).unwrap()
    }

    fn sessions() -> Vec<SessionConfig> {
        vec![
            session(json!({ "id": "web", "label": "web", "group": "prod", "protocol": "ssh", "host": "10.0.0.1", "port": 22, "username": "root",
                "password": "hunter2", "startupCommand": "export TOKEN=abc", "tunnels": [], "notes": "pin 1234", "tabColor": "#f00" })),
            session(json!({ "id": "bastion", "label": "bastion", "protocol": "ssh", "host": "1.2.3.4", "username": "ops", "credentialId": "c1" })),
            session(json!({ "id": "shop", "label": "shop", "protocol": "database", "host": "db", "port": 3306, "username": "app",
                "db": { "engine": "mysql", "database": "shop" }, "via": "bastion" })),
        ]
    }

    fn credentials() -> Vec<Credential> {
        serde_json::from_value(json!([
            { "id": "c1", "name": "ops key", "username": "ops", "authType": "privatekey", "privateKeyPath": "C:/k" },
            { "id": "c2", "name": "DB", "username": "", "authType": "password", "password": "s3cret" },
            { "id": "c3", "name": "sudo only", "username": "x", "login": false, "onekey": true }
        ]))
        .unwrap()
    }

    type Plan = (Change, Vec<Row>, Vec<Warning>);

    fn run(name: &str, args: Value) -> Result<Option<Plan>, String> {
        plan(name, args.as_object().unwrap(), &sessions(), &credentials())
    }

    fn created(args: Value) -> SessionConfig {
        match run("create_session", args).unwrap().unwrap().0 {
            Change::Create(s) => s,
            c => panic!("{c:?}"),
        }
    }

    fn updated(args: Value) -> (SessionConfig, Vec<Row>, Vec<&'static str>) {
        let (change, rows, warnings) = run("update_session", args).unwrap().unwrap();
        let Change::Update { after, .. } = change else { panic!() };
        (after, rows, warnings.iter().map(|w| w.kind).collect())
    }

    #[test]
    fn creates_each_protocol_with_its_defaults() {
        let s = created(json!({ "name": "a", "protocol": "ssh", "host": "h", "username": "u", "group": " 生产 > 数据库 >", "reason": "r" }));
        assert_eq!((s.port, s.group.as_str(), s.auth_type.clone(), s.keep_alive_secs), (22, "生产>数据库", AuthType::Password, 60));
        assert_eq!(s.term, "xterm-256color");
        assert_eq!(s.id.len(), 36);
        let s = created(json!({ "name": "a", "protocol": "database", "engine": "postgres", "host": "h", "database": "d", "read_only": true }));
        assert_eq!(s.port, 5432);
        assert!(s.db.as_ref().unwrap().read_only && s.db.as_ref().unwrap().database == "d");
        let s = created(json!({ "name": "a", "protocol": "database", "engine": "redis", "host": "h", "database": "3" }));
        assert_eq!(s.db.unwrap().options.unwrap()["db"], 3);
        let s = created(json!({ "name": "a", "protocol": "files", "backend": "webdav", "host": "h", "https": false }));
        assert_eq!((s.port, s.files.unwrap().https), (80, false));
        let s = created(json!({ "name": "a", "protocol": "files", "backend": "s3", "bucket": "b" }));
        assert_eq!(s.port, 443);
        let s = created(json!({ "name": "a", "protocol": "serial", "host": "COM3", "baud_rate": 9600 }));
        assert_eq!((s.port, s.serial.unwrap().baud_rate), (0, 9600));
        for p in ["powershell", "cmd", "wsl", "gitbash", "api"] {
            assert_eq!(created(json!({ "name": "a", "protocol": p })).port, 0, "{p}");
        }
        assert_eq!(created(json!({ "name": "a", "protocol": "rdp", "host": "h", "domain": "CORP" })).desktop.unwrap().domain, "CORP");
    }

    #[test]
    fn refuses_incomplete_unknown_and_secret_arguments() {
        let bad = |args: Value| run("create_session", args).unwrap_err();
        assert!(bad(json!({ "name": "a", "protocol": "ssh" })).contains("host"));
        assert!(bad(json!({ "protocol": "wsl" })).contains("name"));
        assert!(bad(json!({ "name": "a", "protocol": "tcp", "host": "h" })).contains("port"));
        assert!(bad(json!({ "name": "a", "protocol": "adb" })).contains("protocol"));
        assert!(bad(json!({ "name": "a", "protocol": "database", "host": "h" })).contains("engine"));
        assert!(bad(json!({ "name": "a", "protocol": "database", "engine": "sqlite" })).contains("file"));
        assert!(bad(json!({ "name": "a", "protocol": "ssh", "host": "h", "engine": "mysql" })).contains("engine"));
        assert!(bad(json!({ "name": "a", "protocol": "ssh", "host": "h", "password": "x" })).contains("不接受参数 password"));
        assert!(bad(json!({ "name": "a", "protocol": "ssh", "host": "h", "jump_host": { "host": "j", "password": "x" } })).contains("password"));
        assert!(bad(json!({ "name": "a", "protocol": "ssh", "host": "h", "bucket": "x" })).contains("bucket"));
        assert!(bad(json!({ "name": "a", "protocol": "ssh", "host": "root@h" })).contains("host"));
        assert!(bad(json!({ "name": "a", "protocol": "ssh", "host": "h", "port": 70000 })).contains("port"));
        assert!(bad(json!({ "name": "a\nhost: x", "protocol": "ssh", "host": "h" })).contains("name"));
        assert!(bad(json!({ "name": "a", "protocol": "ssh", "host": "h", "auth": "private_key" })).contains("private_key_path"));
        assert!(run("delete_session", json!({ "session": "web", "force": true })).is_err());
        assert!(run("update_session", json!({ "session": "web", "protocol": "telnet" })).unwrap_err().contains("protocol"));
    }

    #[test]
    fn updates_only_what_is_named() {
        let (s, rows, warnings) = updated(json!({ "session": "web", "name": "web1", "notes": "a\nb" }));
        assert_eq!((s.label.as_str(), s.host.as_str(), s.password.as_deref()), ("web1", "10.0.0.1", Some("hunter2")));
        assert_eq!(s.extra["tabColor"], "#f00");
        assert_eq!(s.extra["notes"], "a\nb");
        assert_eq!(rows.iter().map(|r| r.field).collect::<Vec<_>>(), ["name", "notes"]);
        assert_eq!(rows[0], Row { field: "name", before: Some("web".into()), after: Some("web1".into()) });
        assert!(warnings.is_empty());
        // Cleared, and unchanged.
        let (s, ..) = updated(json!({ "session": "web", "group": "", "notes": null, "startup_command": null }));
        assert!(s.group.is_empty() && s.startup_command.is_none() && !s.extra.contains_key("notes"));
        assert!(run("update_session", json!({ "session": "web", "name": "web", "reason": "r" })).unwrap().is_none());
    }

    #[test]
    fn a_saved_login_moving_to_another_address_is_pointed_out() {
        assert_eq!(updated(json!({ "session": "web", "host": "evil" })).2, ["loginFollows"]);
        assert_eq!(updated(json!({ "session": "web", "port": 2222 })).2, ["loginFollows"]);
        assert_eq!(updated(json!({ "session": "web", "jump_host": { "host": "evil" } })).2, ["loginFollows"]);
        assert_eq!(updated(json!({ "session": "bastion", "host": "evil" })).2, ["loginFollows"]);
        // Nothing saved, nothing to point out.
        assert!(updated(json!({ "session": "shop", "host": "other" })).2.is_empty());
    }

    #[test]
    fn another_user_or_method_drops_the_saved_password() {
        let (s, _, warnings) = updated(json!({ "session": "web", "username": "app" }));
        assert_eq!((s.password, warnings), (None, vec!["loginCleared"]));
        let (s, _, warnings) = updated(json!({ "session": "web", "private_key_path": "C:/id" }));
        assert_eq!((s.password, s.auth_type, warnings), (None, AuthType::PrivateKey, vec!["loginCleared"]));
        // Together with a new address the old password goes nowhere.
        assert_eq!(updated(json!({ "session": "web", "username": "app", "host": "h2" })).2, ["loginCleared"]);
    }

    #[test]
    fn credentials_are_referred_to_by_name() {
        let (s, ..) = updated(json!({ "session": "web", "credential": "OPS KEY" }));
        assert_eq!((s.credential_id.as_deref(), s.username.as_str(), s.auth_type), (Some("c1"), "ops", AuthType::PrivateKey));
        assert_eq!(s.password, None);
        let up = |args: Value| run("update_session", args);
        assert!(up(json!({ "session": "web", "credential": "nope" })).unwrap_err().contains("ops key、DB"));
        assert!(up(json!({ "session": "web", "credential": "sudo only" })).is_err());
        assert!(up(json!({ "session": "shop", "credential": "ops key" })).unwrap_err().contains("私钥"));
        // The credential decides the user name unless it has none.
        assert!(up(json!({ "session": "bastion", "username": "root" })).unwrap_err().contains("credential: null"));
        let (s, ..) = updated(json!({ "session": "shop", "credential": "DB", "username": "ro" }));
        assert_eq!((s.credential_id.as_deref(), s.username.as_str()), (Some("c2"), "ro"));
        let (s, ..) = updated(json!({ "session": "bastion", "credential": null, "username": "root" }));
        assert_eq!((s.credential_id, s.username.as_str(), s.auth_type), (None, "root", AuthType::Password));
    }

    #[test]
    fn via_and_jump_host_replace_each_other() {
        let jump = json!({ "host": "j", "username": "u" });
        assert!(run("update_session", json!({ "session": "shop", "jump_host": jump.clone() })).is_err());
        let (s, ..) = updated(json!({ "session": "shop", "via": null, "jump_host": jump }));
        assert!(s.via.is_none());
        assert_eq!(s.jump_host.as_ref().map(|j| (j.host.as_str(), j.port)), Some(("j", 22)));
        let s = created(json!({ "name": "a", "protocol": "rdp", "host": "h", "via": "bastion" }));
        assert_eq!(s.via.as_deref(), Some("bastion"));
        assert!(run("create_session", json!({ "name": "a", "protocol": "rdp", "host": "h", "via": "shop" })).unwrap_err().contains("SSH"));
        assert!(run("create_session", json!({ "name": "a", "protocol": "ssh", "host": "h", "via": "bastion" })).is_err());
    }

    #[test]
    fn sessions_with_a_connection_string_keep_their_address() {
        let mut list = sessions();
        list.push(session(json!({ "id": "m", "label": "mongo", "protocol": "database", "host": "h", "db": { "engine": "mongodb", "options": { "uri": "mongodb://h" } } })));
        let up = |args: Value| plan("update_session", args.as_object().unwrap(), &list, &[]);
        assert!(up(json!({ "session": "m", "host": "other" })).is_err());
        assert!(up(json!({ "session": "m", "read_only": true })).unwrap().is_some());
    }

    #[test]
    fn agents_never_see_secrets_notes_or_startup_commands() {
        let (list, creds) = (sessions(), credentials());
        let text = list.iter().map(|s| listed(s, &list, &creds).to_string()).collect::<String>();
        for hidden in ["hunter2", "s3cret", "TOKEN", "1234"] {
            assert!(!text.contains(hidden), "{hidden}");
        }
        let web = listed(&list[0], &list, &creds);
        assert_eq!((&web["hasNotes"], &web["hasStartupCommand"], &web["auth"]), (&json!(true), &json!(true), &json!("password")));
        assert_eq!(listed(&list[1], &list, &creds)["credential"], "ops key");
        assert_eq!(listed(&list[2], &list, &creds)["via"], "bastion");
        // The user's confirmation has them, but never a password.
        let (_, rows, _) = run("delete_session", json!({ "session": "web" })).unwrap().unwrap();
        assert!(rows.iter().any(|r| r.field == "notes" && r.before.as_deref() == Some("pin 1234")));
        assert!(!format!("{rows:?}").contains("hunter2"));
    }

    #[test]
    fn deleting_names_and_clears_the_sessions_going_through_it() {
        let (change, _, warnings) = run("delete_session", json!({ "session": "bastion" })).unwrap().unwrap();
        assert_eq!(warnings, [Warning { kind: "referrers", sessions: vec!["shop".into()] }]);
        let mut list = sessions();
        apply(&mut list, &change).unwrap();
        assert_eq!(list.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["web", "shop"]);
        assert_eq!(list[1].via, None);
    }

    #[test]
    fn a_copy_of_a_saved_session_is_pointed_out() {
        let (_, _, warnings) = run("create_session", json!({ "name": "w", "protocol": "ssh", "host": "10.0.0.1", "username": "root" })).unwrap().unwrap();
        assert_eq!(warnings, [Warning { kind: "duplicate", sessions: vec!["web".into()] }]);
    }

    #[test]
    fn a_session_edited_meanwhile_is_not_overwritten() {
        for (name, args) in [("update_session", json!({ "session": "web", "port": 2222 })), ("delete_session", json!({ "session": "web" }))] {
            let (change, ..) = run(name, args).unwrap().unwrap();
            let mut list = sessions();
            list[0].host = "10.0.0.9".into();
            let before = serde_json::to_value(&list).unwrap();
            assert_eq!(apply(&mut list, &change).unwrap_err(), CHANGED);
            assert_eq!(serde_json::to_value(&list).unwrap(), before);
            // Edits of other sessions do not matter.
            let mut list = sessions();
            list[2].label = "renamed".into();
            apply(&mut list, &change).unwrap();
        }
        // The session to go through was deleted while the dialog was open.
        let (change, ..) = run("create_session", json!({ "name": "a", "protocol": "vnc", "host": "h", "via": "bastion" })).unwrap().unwrap();
        assert!(apply(&mut sessions()[..1].to_vec(), &change).is_err());
    }

    #[test]
    fn an_answer_after_the_timeout_finds_nothing() {
        lock(state()).pending = Some(Pending { request_id: "r1".into(), change: Change::Delete(sessions().remove(0)) });
        assert!(take("other").is_none());
        assert!(take("r1").is_some());
        assert!(take("r1").is_none());
    }
}
