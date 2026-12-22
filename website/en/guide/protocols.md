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
| Windows Node desktop | `rdp @lab-pc` or `rdp @192.168.1.20:7590` |
| [Android devices](/en/guide/adb) | `adb` or `adb SERIAL` |

## SSH

Verify the host key before signing in for the first time. The `russh` client accepts passwords, keyboard-interactive authentication and OpenSSH or PEM keys (Ed25519 or RSA). You can reuse entries from the credential manager.

- Configure post-login scripts, keep-alives and anti-idle separately. Anti-idle skips full-screen programs and running commands.
- Use local (`-L`), remote (`-R`) or dynamic (`-D`) forwarding. X11 forwarding uses the bundled VcXsrv to display remote applications locally.
- Transfer files through the [file browser](/en/guide/file-manager) or use ZMODEM, XMODEM, YMODEM and [trzsz](/en/guide/file-manager#terminal-transfer) with progress and name conflict handling.

## Jump hosts, proxies and nodes

Configure `ProxyJump` for one or more SSH hops or supply a `ProxyCommand`. SSH, desktop, database and file sessions support SOCKS5, SOCKS4(a) and HTTP CONNECT proxies, as well as [remote nodes](/en/guide/remote-node).

For a regular RDP or VNC session, open **More settings** and choose a proxy type. Select **Save as profile** to name those settings and reuse them in other sessions. To update the address, port or authentication once for every linked session, go to **Settings → General → Session proxy profiles**. Changes apply on the next connection. An unavailable proxy or a missing profile stops the connection with an error.

With an SSH jump host, the proxy is used to reach the jump host. With **Via session**, the selected SSH session provides the route. A shared Node desktop uses its own connection path. Proxy profiles travel with **Sessions** in configuration exports and sync, and the receiving version of Nexterm must support them.

<DocImage src="/media/diagrams/connection-paths.en.png" alt="Direct, proxy, jump host and remote node connection paths" width="2285" height="1045" />

## Serial and hex view {#serial}

Match the baud rate, data bits, parity and flow control to your device. Both serial and raw TCP panes can switch between text and hexadecimal views.

Select a byte to see 8–64 bit integers, floats and individual bits in the data interpreter. Switch endianness and click a value to copy it. Send hex data once or at an interval.

<DocImage src="/media/data-interpreter.jpg" alt="Serial data and the little-endian data interpreter" width="796" height="749" />

## Remote desktops (RDP and VNC) {#desktop}

Open a desktop in a tab or a split pane. RDP defaults to TLS with Network Level Authentication (NLA) and prompts you to verify the certificate on first use. It resizes with its pane, plays audio locally and shares text, files and folders through the clipboard. VNC supports standard servers and macOS Screen Sharing.

If a legacy gateway returns `server selected STANDARD_RDP_SECURITY`, edit that RDP host session and choose **Standard RDP Security (legacy)** under **Security mode**. **TLS (NLA off)** still requires TLS. Nexterm never switches to the legacy mode automatically or changes other sessions.

::: warning Use legacy mode only on a trusted network or through a secure tunnel
This mode uses neither TLS nor NLA and cannot verify the server’s identity. Keystrokes, screen contents and clipboard data may use weak encryption or none at all. Sign in on the remote screen. Nexterm does not send saved login credentials automatically.
:::

A Windows Node can also share its currently signed-in and unlocked desktop. Type `rdp @lab-pc` in Quick Connect or choose **RDP → Node desktop**. See the [Windows Node desktop guide](/en/guide/node-desktop) for setup, permissions and controls.

<DocImage src="/media/mcp-rdp.jpg" alt="An RDP desktop and terminal side by side" width="1553" height="775" />

### Quality and performance {#desktop-quality}

Ordinary RDP always follows the pane size, including connections routed through a node. Servers without live resizing may require a reconnect. The picture keeps its aspect ratio while the server adjusts.

For Node desktops and VNC, choose a view mode in **Display settings** for this connection. Edit the session to save a default.

- **Dynamic resolution** is available for controllable VNC sessions with a single screen and server support. Enabling it may resize the shared desktop.
- **Fit to window** is the default for Node desktops and VNC. It keeps the current remote size and displays the entire picture, leaving margins if needed.
- **Actual size** pans when the picture exceeds the window. VNC uses its current framebuffer size. Node desktops use the selected monitor's original resolution. If a quality preset reduces the Node stream, it is enlarged to that original size and may look softer. Neither mode changes the Windows display settings.

All three connections share a floating toolbar. Open **Display settings → Stream statistics** to show a corner panel or a centered top bar. Display FPS and its graph count visible canvas refreshes with new content. The rate can drop to zero when the desktop is still. Expand the overlay to see resolution, codec and bandwidth. Under **Quality** in the same menu, choose **Automatic**, **Prefer speed**, **Prefer quality** or **Sharp text**. Screenshots contain only the remote picture.

- **RDP** applies a preset when you confirm reconnection. This ends the current login and any linked terminal. The server decides the actual encoding and bitrate.
- **VNC** applies presets immediately. Text mode withdraws the JPEG hint, prioritizes lossless updates and requests a full repaint. The server may ignore encoding preferences and determine its own data rate. Update wait includes time the server spends waiting for changes.
- **[Node desktops](./remote-node)** apply presets immediately and adjust the frame rate and bandwidth automatically. Local input pauses remote control. Scaling changes only the transmitted picture and preserves the local monitor settings.

### PowerShell over RDP {#rdp-powershell}

Select **Start terminal channel** on the RDP toolbar to use the remote Windows PowerShell in its own terminal tab. It runs over a dynamic virtual channel of the existing RDP connection: nothing to install on the remote PC, no ports to open, and the remote window does not need focus. Shell integration, command history and scrollback work as in other terminals.

To start it, Nexterm mounts a temporary read-only drive over RDP and runs its script hidden from the remote Run dialog. The desktop pauses and ignores input for a few seconds, and the drive is removed once the terminal connects. The remote side prefers the bundled Microsoft ConPTY and falls back to the system one. Hover the PowerShell button to see which is in use.

The tab belongs to the current RDP login. It ends when the login or host changes, is never restored or reconnected on its own, and stays out of input broadcast. Closing the tab leaves PowerShell running so you can reopen it. **Close terminal channel** ends it.

The remote PC needs Windows 10 1809 or Windows Server 2019 or later, with RDP drive redirection allowed. If the terminal has not connected after about 20 seconds, the toolbar shows **Start manually**. The help next to the button shows the command to enter in the remote Run dialog. The bundled script is unsigned, so it cannot run where scripts must be signed (for example under AppLocker or WDAC).

## Shell integration {#shell}

Shell integration tracks the current directory and command completion. The file browser uses this to follow `cd`, and Nexterm can notify you when commands finish.

Nexterm sets up integration automatically for bash, zsh and fish over SSH, WSL and local PowerShell using OSC 133, 633 and 7. For a nested shell or serial console, use the pane’s context menu. Automatic loading lasts for the connection. Manual installation updates the current user’s shell startup file. Local terminals use the bundled OpenConsole (ConPTY).
