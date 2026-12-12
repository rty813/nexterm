# Nexterm

[简体中文](README.zh-CN.md) | English

**Nexterm** is a Windows terminal and remote operations client. It puts SSH, WSL, local shells, serial ports, Android devices, RDP/VNC, databases, and remote files in one workspace, with AI agent integration and browser-based remote access.

Windows 10 / 11 · Rust + Tauri v2 + React · [Download](https://github.com/rty813/nexterm/releases) · [Documentation](https://rty813.github.io/nexterm/en/)

![Nexterm main window with split terminal panes, a session tree and the file browser](docs/media/screenshot.jpg)

## What it covers

- **Terminals and remote desktops**. SSH, WSL, PowerShell, CMD, serial, Telnet, raw TCP, ADB, RDP and VNC in the same workspace, with nested panes, session search, quick commands and port forwarding.
- **Database work**. SQL editing, table browsing and editing, visual filters, import/export, Redis keys, MongoDB documents, TLS, proxies and SSH jump hosts.
- **Remote files**. SFTP, SCP, FTP, FTPS, WebDAV and S3 with an Explorer-style file manager, previews, concurrent transfers and local editing with automatic upload on save.
- **AI agent workflows**. Status and notifications for Claude Code, Codex and Antigravity CLI, plus a built-in approval-based MCP server for terminals, files, databases and RDP/VNC desktops.
- **Remote access**. Remote Nodes, a self-hosted relay, end-to-end encrypted browser and phone access, and one-off session sharing.
- **History and extensions**. Full scrollback with whole-history search, migration from other terminal clients, themes, synchronized settings and experimental plugins.

## Start here

- [Documentation home](https://rty813.github.io/nexterm/en/)
- [Install and connect](https://rty813.github.io/nexterm/en/guide/getting-started)
- [Connections and protocols](https://rty813.github.io/nexterm/en/guide/protocols)
- [AI agents and MCP](https://rty813.github.io/nexterm/en/guide/mcp)
- [Remote nodes](https://rty813.github.io/nexterm/en/guide/remote-node)
- [Build from source](https://rty813.github.io/nexterm/en/guide/building)
- [Performance and benchmarks](https://rty813.github.io/nexterm/en/guide/benchmark)

The documentation site contains the feature guides, screenshots, videos, connection examples and troubleshooting notes.

## Quick connect

Type one of these entries in the Quick Connect bar and press Enter.

```text
powershell
wsl
ssh user@example.com
ssh user@example.com:2222
rdp://desktop.example.com
```

Use the welcome screen's **Import** action to bring in sessions from WindTerm, Xshell, MobaXterm, SecureCRT, FinalShell and `~/.ssh/config`.

## Build from source

Requirements include Node.js 20 or newer, stable Rust with the MSVC toolchain and the [Tauri v2 Windows prerequisites](https://tauri.app/start/prerequisites/).

```powershell
git clone https://github.com/rty813/nexterm.git
cd nexterm
npm install

npm run tauri:dev
npm run tauri:build
```

Run the available test suites with `npm test`, `cargo test --manifest-path src-tauri/Cargo.toml --lib` and `cd relay; npm test`.

## Contributing

Issues and pull requests are welcome. Please include English and Simplified Chinese UI text when adding user-facing features. See the [online documentation](https://rty813.github.io/nexterm/en/) for the current usage and development guides.

## License

Nexterm is available under the [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) license. Bundled VcXsrv and scrcpy components keep their own licenses.
