# Windows Node desktops

Share a Windows Node's unlocked desktop in an RDP pane over its existing encrypted connection.

<DocImage src="/media/node-desktop-flow.en.svg" alt="Nexterm Node on a Windows PC sends its desktop to the Nexterm controller over an encrypted connection" width="1200" height="320" />

::: tip Already added the Node?
Type `rdp @lab-pc` in Quick Connect, or choose **RDP → Node desktop**. A relay Node can also be selected by ID, as in `rdp @123 456 7890`. For a direct IP, use `rdp @192.168.1.20:7590`. This opens the PC running Node. To reach a different RDP server through it, use `rdp 10.0.0.20 @lab-pc`.
:::

## Get connected in three steps

1. **On the Windows PC**, start Nexterm Node and sign in to an unlocked desktop. Under **Settings → Share this desktop**, choose **View only** or **View and control**, then save. Sharing is off by default.
2. **In Nexterm**, open **Settings → Remote Nodes → Add Node**. Enter the Node ID or LAN address, then sign in with the Node credentials. If the computers cannot connect directly, use a [self-hosted relay](/en/guide/relay).
3. **Open the desktop** from the desktop button under **Settings → Remote Nodes**, or type `rdp @node-name` in Quick Connect.

Whether a new share asks for approval follows **Confirm new connections** on the Node. It is on by default. The person at the PC can review a request within 30 seconds and stop sharing from the Node overview or tray menu.

## Choose viewing or control

| Permission | What you can do |
| --- | --- |
| View only | See the current desktop without sending keyboard or mouse input. |
| View and control | Use applications available to the signed-in Windows account. |

The Node decides which desktop permissions are available. Clipboard and audio access can be granted separately. Enable file clipboard on both applications to copy files and folders between File Explorer windows.

::: warning Local input always takes priority
Keyboard or mouse activity at the PC pauses remote input while the picture continues to update. Remote control resumes after local keys and buttons are released and the desktop has been idle for three seconds. Clicks and keys during the pause are discarded.
:::

## Common controls

::: details Show display, quality and session controls
- **Displays** Select a single monitor in the toolbar, or choose **All displays**. This changes the view at the controller and leaves the monitor settings on the PC intact. The next connection restores the previous selection.
- **View and quality** Under **Display settings**, choose **Fit to window** or **Actual size**, then a quality preset. Actual size uses the selected monitor's original resolution. If Automatic or Prefer speed lowers the transmitted size, the picture is enlarged to that original size and may look softer. Pan with the pointer. Windows resolution stays unchanged.
- **Audio, screenshots and session actions** Adjust playback volume or capture the selected monitor in the toolbar. **Session actions** opens Task Manager or locks or restarts the PC.
- **Privacy mode** On Windows 10 version 2004 or later, show a controlled-desktop notice on each local monitor while the controller keeps viewing. Local activity or ending the share removes the notice.
:::

To reach another RDP server on the Node's network, use `rdp host @lab-pc`. Node desktop sharing uses no Windows Remote Desktop service or additional RDP port. See [connections and protocols](/en/guide/protocols#desktop) for other options.

::: details Locking, administrator access and troubleshooting
With both applications updated, locking Windows or switching to the UAC secure desktop pauses the share and hides the last frame. Audio, clipboard and remote input also pause. If the connection remains open, sharing resumes when the person at the PC returns to the unlocked desktop. A new share requires an unlocked desktop.

To use elevated applications, choose **Nexterm Node → Settings → Program → Run as administrator** on the PC and approve the Windows prompt locally. Restarting preserves Node data. During that run, permitted terminal, file and desktop access also has administrator rights. Node desktop cannot remotely unlock Windows or operate on the UAC secure desktop.

If only the Node window responds, check which Node process provides the share and check its run permissions. If Windows restricts the program location, place Node under a regular application directory such as `%LOCALAPPDATA%` and preserve its existing data folder.

**Confirm new connections** is on by default. Turn it off and save to allow authenticated connections to share according to Node desktop permissions. If upgrading with `require_confirm = false`, check which devices can connect and what desktop permissions they have. Changing this setting cancels pending requests and leaves active shares connected.
:::
