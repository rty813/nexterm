# 连接与协议

顶部的快速连接栏可以打开本地终端、SSH、远程桌面和设备会话。经常使用的连接，可以在左侧「会话管理」中保存，之后双击打开。

## 快速连接示例

将示例中的用户名、主机和端口替换为自己的连接信息。

| 类型 | 输入示例 |
| --- | --- |
| PowerShell、命令提示符、WSL、Git Bash | `powershell`、`cmd`、`wsl`、`gitbash` |
| SSH | `ssh dev@server.example.com:2222` |
| 远程桌面 | `rdp://desktop.example.com` 或 `vnc://desktop.example.com` |
| Telnet 或 TCP | `telnet host.example.com 2323` 或 `tcp://127.0.0.1:8000` |
| [Android 设备](/guide/adb) | `adb` 或 `adb 设备序列号` |

## SSH 连接

第一次连接时先核对主机密钥。SSH 客户端基于 `russh`，支持密码、交互式认证（`keyboard-interactive`）和私钥（OpenSSH / PEM，Ed25519 / RSA），也可关联凭据管理器中已有的条目。

- **登录后操作**可运行脚本。保活和防空闲可以分别配置，防空闲会避开全屏程序和正在运行的命令。
- **转发**支持本地（`-L`）、远程（`-R`）和动态（`-D`）转发。启用 X11 转发后，可通过随附的 VcXsrv 在本机显示远端图形窗口。
- **传文件**可以用[文件浏览器](/guide/file-manager)，也支持 ZMODEM、XMODEM 和 YMODEM。传输时可以查看进度并处理同名冲突。

## 跳板机、代理和远程节点

目标主机需要经过跳板机时，可以配置多级 `ProxyJump` 或 `ProxyCommand`。SSH、远程桌面、数据库和文件会话支持 SOCKS5、SOCKS4(a) 和 HTTP CONNECT 代理，也可通过[远程节点](/guide/remote-node)连接。

<DocImage src="/media/diagrams/connection-paths.zh.png" alt="直连、代理、跳板机与远程节点的连接路径" width="2285" height="1045" />

## 串口与十六进制调试 {#serial}

新建串口会话时，按设备要求选择波特率、数据位、校验位和流控。串口和 Raw TCP 会话都可以在文本和十六进制视图间切换。

选中一个字节后，右下角的数据解释器会按大端或小端显示 8 到 64 位整数、浮点数与二进制位。点击数值可以复制。十六进制发送器支持单次和定时发送。

<DocImage src="/media/data-interpreter.jpg" alt="串口数据和右下角的小端数值解释器" width="796" height="749" />

## 远程桌面（RDP / VNC） {#desktop}

远程桌面可以在标签页或分屏窗格中打开。RDP 支持 NLA 身份验证和首次连接证书确认，分辨率会随窗格调整。可在两端复制文字、文件和文件夹，并在本机播放声音。VNC 支持标准 VNC 服务和 macOS 屏幕共享。

<DocImage src="/media/mcp-rdp.jpg" alt="RDP 远程桌面与终端并排显示" width="1553" height="775" />

## Shell 集成 {#shell}

Shell 集成让 Nexterm 知道当前目录以及命令何时结束。文件浏览器跟随 `cd`、命令完成提醒等功能会用到它。

SSH 下的 bash、zsh 和 fish，以及 WSL 和本地 PowerShell 支持自动集成（OSC 133、633 和 7）。如果进入嵌套 Shell 或使用串口控制台，可在窗格右键菜单中选择「安装 Shell 集成」。自动加载仅对本次连接生效，手动安装会写入当前用户的 Shell 启动配置。本地终端使用随附的 OpenConsole（ConPTY）。
