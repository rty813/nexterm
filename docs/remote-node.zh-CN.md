# 远程节点（Remote Node）

远程节点让你经由自建中继连接到另一台电脑，并**由那台电脑代为发起网络连接或使用其本地硬件与 Shell**。适合远程访问公司/实验室/机房内网设备、调试插在另一台电脑上的串口或 Android 设备，无需公网 IP，也无需配置 VPN 或端口映射。

```text
控制端 Nexterm ──wss──▶ 自建中继服务器 ◀──wss── 远程节点（nexterm-node / nexterm-node-gui）
               └──── SPAKE2 / X25519 + AES-256-GCM 端到端加密 ────┘
                                                       │
                      ┌────────────────────────────────┴───────────────────────────────┐
                      ▼                                                                ▼
        代为发起 TCP 连接（内网资源）                                   直接使用节点机本地资源
  SSH / Telnet / Raw TCP / RDP / VNC / 数据库                          串口 / ADB 设备 / 本地 Shell
```

## 架构与安全设计

- **协议与凭据留在控制端**：节点只提供底层通道（TCP 拨号、串口、ADB server、伪终端）。SSH、RDP、VNC、数据库等协议仍在控制端运行，**账号密码和私钥不会离开控制端**。
- **端到端加密，中继不可见**：控制端与节点之间使用 SPAKE2（密码）或设备密钥 + X25519 握手，并校验节点的 Ed25519 身份公钥，后续流量全程 AES-256-GCM 加密。中继仅负责 10 位节点 ID 登记、挑战防抢占与密文转发（详见 [relay/README.md](../relay/README.md#远程节点)）。
- **多路复用与流控**：控制端对同一节点只维持一条加密连接，所有窗口与标签页共用，按需建立，全部流关闭 5 分钟后自动断开；单流 256 KB、单连接 4 MB 信用流控。
- **连接确认与信任设备**：
  - 节点支持 **6 位一次性密码**（默认每次连接后轮换，可改为按间隔、手动或关闭）和 **永久密码**（至少 8 位）。
  - **新连接默认需要节点端确认**（30 秒内未答复自动拒绝）；控制端勾选「信任此设备」后，后续重连使用设备密钥免输密码且默认免打扰确认。
  - 节点端可随时查看当前连接与活动流、踢断单个流或设备、撤销信任设备，所有握手与开关流均写入轮转审计日志 `node_audit.log`。

## 节点端部署与运行

安装包会将 `nexterm-node.exe`（命令行版）和 `nexterm-node-gui.exe`（图形界面版）作为随附组件安装到 `nexterm.exe` 同目录，并在开始菜单创建 **Nexterm Node** 快捷方式。两者共用同一份数据目录与节点身份。

### 方式一：图形界面（Nexterm Node）

适合日常有桌面环境的 Windows 电脑：

<p align="center">
  <img src="media/remote-node.jpg" alt="Nexterm Node 图形界面：显示本机 10 位节点 ID、一次性密码、永久密码状态与当前连接" width="640" />
</p>

1. 从开始菜单打开 **Nexterm Node**，或在 Nexterm 主程序 **设置 → 远程节点** 中点击 **把本机设为节点**。
2. 首次启动按向导填写自建中继地址（与远程访问共用同一中继）、`HOST_TOKEN`（如中继已设置）和节点名称，登记后获得一个 **10 位节点 ID**。
3. 在「概览」页查看节点 ID、一次性密码（可更换或设置永久密码）、当前连接与活动流；在「信任设备」页管理或撤销已信任的控制端；在「设置」页可开启开机自启、关闭到托盘、调整连接确认策略或更换节点 ID；在「日志」页查看审计记录。

> 如果节点已通过命令行 `nexterm-node run` 运行，打开图形界面会自动通过本机控制端口连接并管理该进程，无需重复启动。

### 方式二：命令行（`nexterm-node`）

适合无界面环境、服务器或配合系统服务后台运行：

```powershell
# 1. 初始化并向中继登记（输出 10 位节点 ID）
nexterm-node init --relay https://relay.example.com --token <HOST_TOKEN> --name lab-pc

# 2. 前台运行节点（交互终端下有新连接时会直接提示 y/N 确认）
nexterm-node run
```

常用管理命令（多数命令在节点运行时通过本机控制端口生效，部分命令也支持离线执行）：

| 命令 | 说明 |
| --- | --- |
| `nexterm-node id [--reset]` | 查看节点 ID；`--reset` 更换身份与 ID（旧信任设备和永久密码失效） |
| `nexterm-node code [--new]` | 查看或立即更换 6 位一次性密码 |
| `nexterm-node password set [--keep-devices]` / `clear` | 设置或清除永久密码（默认同时撤销所有信任设备） |
| `nexterm-node devices` / `revoke <设备ID>` | 列出或撤销信任设备（同时断开连接） |
| `nexterm-node status` | 查看在线状态、当前连接、活动流与近期失败尝试 |
| `nexterm-node kill <目标>` | 断开指定连接（`<连接ID>`）、单个流（`<连接ID>/<流ID>`）或整台设备 |
| `nexterm-node pending` / `approve <编号>` / `deny <编号>` | 查看、允许或拒绝等待确认的连接请求（后台服务模式适用） |

默认数据目录（可用 `--data-dir <DIR>` 或环境变量 `NEXTERM_NODE_DIR` 覆盖）：

- **Windows**：`%ProgramData%\Nexterm Node`（不可写时回退 `%LOCALAPPDATA%\Nexterm Node`）
- **Linux**：root 为 `/var/lib/nexterm-node`；其他用户为 `$XDG_DATA_HOME/nexterm-node` 或 `~/.local/share/nexterm-node`

### 方式三：Linux（命令行 + systemd）

适合服务器、树莓派、工控机等 Linux 设备。GitHub Release 提供静态编译的 `nexterm-node-linux-x86_64.tar.gz` 和 `nexterm-node-linux-aarch64.tar.gz`（musl，不依赖系统 OpenSSL / glibc 版本），包内有 `nexterm-node` 和 systemd 服务文件 `nexterm-node.service`。

```bash
tar -xzf nexterm-node-linux-x86_64.tar.gz
sudo install -m 755 nexterm-node /usr/local/bin/
sudo install -m 644 nexterm-node.service /etc/systemd/system/

# 登记节点（数据目录 /var/lib/nexterm-node，输出 10 位节点 ID）
sudo nexterm-node init --relay https://relay.example.com --token <HOST_TOKEN> --name lab-server

sudo systemctl enable --now nexterm-node
journalctl -u nexterm-node -f          # 查看日志

sudo nexterm-node code                 # 一次性密码
sudo nexterm-node pending              # 等待确认的连接
sudo nexterm-node approve <编号>
```

- 服务以 root 运行，**经节点打开的 Shell 也是 root Shell**。如果只想给控制端一个普通账号，可以在服务文件里设 `User=<用户>` 和 `Environment=NEXTERM_NODE_DIR=/var/lib/nexterm-node`，之后用该用户执行管理命令；或在 `node.toml` 里设置 `pty = false` 关闭 Shell。
- 作为服务运行时新连接仍默认需要确认，用 `pending` / `approve` 答复；不需要时在 `node.toml` 设 `require_confirm = false`（建议同时使用永久密码 + 信任设备）。
- 串口一般是 `/dev/ttyUSB*`、`/dev/ttyACM*`，非 root 运行时用户需要在 `dialout` 组；ADB 需要节点机上装有 `adb`（加入 PATH，或放到数据目录的 `platform-tools/` 下）。
- 节点的身份密钥和密码校验值在 Linux 上以文件保存（权限 0600，目录 0700），没有 Windows DPAPI 那样的额外加密，请保护好数据目录。
- 控制端连接 Linux 节点的本地 Shell 时，会话类型选 **自定义**、命令留空，即打开节点用户的登录 Shell（`$SHELL -l`，bash / zsh / fish 会自动加载 Shell 集成）；也可以填写具体命令。

## 控制端使用

1. **添加节点**：打开 **设置 → 远程节点 → 添加节点**，输入节点主人提供的 **10 位节点 ID** 与密码（一次性密码或永久密码），按需勾选 **信任此设备**。如该节点使用独立中继，可在「高级」中填写中继地址（留空则复用「远程访问」的中继）。
2. **在会话中指定「经由」**：新建或编辑会话时，在 **经由** 下拉框中选择目标节点（或直接输入未保存的 10 位节点 ID，首次连接时弹窗输入密码）。
3. **快速连接 `@节点` 后缀**：在快速连接栏末尾追加 `@节点名` 或 `@节点ID`（适用于 SSH / Telnet / TCP），例如：
   - `ssh root@10.0.0.5 @lab`
   - `telnet 10.0.0.1 @123 456 7890`
4. **视觉标识**：经远程节点连接的会话在侧边栏会话树、会话管理器与标签页上都会显示节点角标。

### 各协议支持情况

| 协议 / 功能 | 经由远程节点时的行为 |
| --- | --- |
| **SSH（含跳板机第一跳）、Telnet、Raw TCP** | 由节点代为发起出站 TCP 连接（暂不支持 `ProxyCommand`） |
| **RDP / VNC** | 由节点代为拨出桌面连接 |
| **数据库（MySQL / PostgreSQL / SQL Server / ClickHouse / Redis / MongoDB）** | 由节点代为发起网络连接；**SQLite 为本地文件，不支持经节点连接** |
| **串口（Serial）** | 列出并打开节点机上的串口设备 |
| **Android（ADB）** | 连接节点机上的 `adb server`，支持无线配对、Shell、文件、Logcat 与 scrcpy 镜像 |
| **本地 Shell** | 在节点机上启动伪终端（PowerShell / CMD / WSL / Git Bash；Linux 节点用「自定义」会话、命令留空打开登录 Shell） |

## 进阶：手动限制权限策略（`node.toml`）

默认情况下，连接授权通过即开放全部能力（TCP / 串口 / ADB / Shell），界面不暴露细粒度策略。如需收紧节点权限，可手动编辑数据目录中的 `node.toml`（修改后节点自动重载）：

```toml
[auth]
one_time = "after_each"     # after_each | interval | manual | off
one_time_interval = "30m"   # one_time = "interval" 时生效，如 30m、2h
trust_with_one_time = true  # 是否允许用一次性密码登录时信任设备
require_confirm = true      # 新连接需要确认
confirm_trusted = false     # 信任设备重连是否也需要确认

[default_policy]
tcp = "private"             # any | private | list | off
tcp_allow = ["db.internal:3306", "*.corp.local:22"]
tcp_deny = ["169.254.169.254:*"]
serial = ["COM3"]           # "all" | "off" | ["COM3", "/dev/ttyUSB*"]
adb = true
pty = false
pty_custom = false
max_streams = 64

# 可选：为未信任的密码登录单独设置更严格的策略
# [password_policy]
# tcp = "list"
# tcp_allow = ["10.0.0.5:22"]
# serial = "off"
# adb = false
# pty = false
```

- TCP 规则支持 `IP/CIDR:端口`、`主机名:端口`、`*.后缀:端口`、`*:端口` 与端口范围（如 `8000-8100`）；`tcp_deny` 优先级始终高于 `tcp_allow` 和 `tcp` 模式，先解析地址再校验并直连已校验地址。
- 审计日志位于数据目录下的 `node_audit.log`（JSON Lines 格式，满 10 MB 自动轮转，最多保留 5 份历史文件）。
