# Nexterm

[English](README.md) | 简体中文

**Nexterm** 是 Windows 上的终端与远程运维客户端。它把 SSH、WSL、本地 Shell、串口、Android 设备、RDP/VNC、数据库和远程文件放进同一个工作区，并提供 AI Agent 协同与手机 / 浏览器远程访问。

Windows 10 / 11 · Rust + Tauri v2 + React · [下载](https://github.com/rty813/nexterm/releases) · [使用文档](https://rty813.github.io/nexterm/)

![Nexterm 主界面，包含分屏终端、会话树和文件浏览器](docs/media/screenshot.jpg)

## 主要能力

- **终端与远程桌面**：SSH、WSL、PowerShell、CMD、串口、Telnet、Raw TCP、ADB、RDP 和 VNC 共用一个工作区，支持嵌套分屏、会话搜索、快捷命令和端口转发。
- **数据库工作流**：SQL 编辑、表浏览与编辑、可视化筛选、导入导出、Redis 键管理、MongoDB 文档、TLS、代理和 SSH 跳板机。
- **远程文件**：SFTP、SCP、FTP、FTPS、WebDAV 和 S3，提供资源管理器式文件管理器、预览、并发传输，以及本地编辑后自动回传。
- **AI Agent 协同**：显示 Claude Code、Codex 和 Antigravity CLI 的状态并发送通知，内置带审批的 MCP 服务器，可操作终端、文件、数据库和 RDP/VNC 桌面。
- **远程访问**：远程节点、自建中继、端到端加密的手机 / 浏览器访问，以及一次性会话分享。
- **历史与扩展**：完整终端回滚和全历史搜索，支持从其他终端迁移、主题、自定义同步设置和实验性插件。

## 从这里开始

- [文档首页](https://rty813.github.io/nexterm/)
- [安装与首次连接](https://rty813.github.io/nexterm/guide/getting-started)
- [连接与协议](https://rty813.github.io/nexterm/guide/protocols)
- [AI Agent 与 MCP](https://rty813.github.io/nexterm/guide/mcp)
- [远程节点](https://rty813.github.io/nexterm/guide/remote-node)
- [从源码构建](https://rty813.github.io/nexterm/guide/building)
- [性能对比](https://rty813.github.io/nexterm/guide/benchmark)

功能说明、截图、视频、连接示例和故障排查都放在文档站中，README 只保留项目入口信息。

## 快速连接

在顶部快速连接栏输入以下内容之一，然后按回车。

```text
powershell
wsl
ssh user@example.com
ssh user@example.com:2222
rdp://desktop.example.com
```

如果已有 WindTerm、Xshell、MobaXterm、SecureCRT、FinalShell 或 `~/.ssh/config` 中的会话，可以在欢迎页点击 **导入**。

## 从源码构建

环境要求包括 Node.js 20 或更新版本、带 MSVC 工具链的 stable Rust，以及 [Tauri v2 Windows 依赖](https://tauri.app/start/prerequisites/)。

```powershell
git clone https://github.com/rty813/nexterm.git
cd nexterm
npm install

npm run tauri:dev
npm run tauri:build
```

运行测试可以使用 `npm test`、`cargo test --manifest-path src-tauri/Cargo.toml --lib` 和 `cd relay; npm test`。

## 参与贡献

欢迎提交 Issue 和 Pull Request。新增面向用户的功能时，请同时提供英文和简体中文界面文案。当前的使用与开发说明请参考[在线文档](https://rty813.github.io/nexterm/)。

## 许可证

Nexterm 采用 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 许可证。随包附带的 VcXsrv 和 scrcpy 组件继续遵循各自许可证。
