# Connections and protocols

Type a connection in the Quick Connect bar at the top. For hosts you visit often, save the session in the session manager and double-click it to connect again.

## Quick Connect examples

Replace the sample user, host and port with your own values.

| Type | Example |
| --- | --- |
| Local shells | `powershell`, `cmd`, `wsl`, `gitbash` |
| SSH | `ssh dev@server.example.com:2222` |
| Remote desktop | `rdp://desktop.example.com` or `vnc://desktop.example.com` |
| Telnet or TCP | `telnet host.example.com 2323` or `tcp://127.0.0.1:8000` |
| [Android devices](/en/guide/adb) | `adb` or `adb SERIAL` |

## SSH

Verify the host key before signing in for the first time. The `russh` client accepts passwords, keyboard-interactive authentication and OpenSSH or PEM keys (Ed25519 or RSA). You can reuse entries from the credential manager.

- Configure post-login scripts, keep-alives and anti-idle separately. Anti-idle skips full-screen programs and running commands.
- Use local (`-L`), remote (`-R`) or dynamic (`-D`) forwarding. X11 forwarding uses the bundled VcXsrv to display remote applications locally.
- Transfer files through the [file browser](/en/guide/file-manager) or use ZMODEM, XMODEM and YMODEM with progress and name conflict handling.

## Jump hosts, proxies and nodes

Configure `ProxyJump` for one or more SSH hops or supply a `ProxyCommand`. SSH, desktop, database and file sessions support SOCKS5, SOCKS4(a) and HTTP CONNECT proxies, as well as [remote nodes](/en/guide/remote-node).

<DocImage src="/media/diagrams/connection-paths.en.png" alt="Direct, proxy, jump host and remote node connection paths" width="2285" height="1045" />

## Serial and hex view {#serial}

Match the baud rate, data bits, parity and flow control to your device. Both serial and raw TCP panes can switch between text and hexadecimal views.

Select a byte to see 8–64 bit integers, floats and individual bits in the data interpreter. Switch endianness and click a value to copy it. Send hex data once or at an interval.

<DocImage src="/media/data-interpreter.jpg" alt="Serial data and the little-endian data interpreter" width="796" height="749" />

## Remote desktops (RDP and VNC) {#desktop}

Open a desktop in a tab or a split pane. RDP supports NLA and first-use certificate checks, resizes with its pane, plays audio locally and shares text, files and folders through the clipboard. VNC supports standard servers and macOS Screen Sharing.

<DocImage src="/media/mcp-rdp.jpg" alt="An RDP desktop and terminal side by side" width="1553" height="775" />

## Shell integration {#shell}

Shell integration tracks the current directory and command completion. The file browser uses this to follow `cd`, and Nexterm can notify you when commands finish.

Nexterm sets up integration automatically for bash, zsh and fish over SSH, WSL and local PowerShell using OSC 133, 633 and 7. For a nested shell or serial console, use the pane’s context menu. Automatic loading lasts for the connection. Manual installation updates the current user’s shell startup file. Local terminals use the bundled OpenConsole (ConPTY).
