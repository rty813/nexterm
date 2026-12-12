# Remote nodes

Run **Nexterm Node** on the computer attached to a serial device, then connect to it from your PC. The node also provides access to its local network, ADB devices and shell.

## Choose a connection

| Situation | Method | Enter on the controller |
| --- | --- | --- |
| The computers can reach each other | Direct LAN | IP address or host name and optional port |
| There is no direct route | [Self-hosted relay](/en/guide/relay) | The registered 10-digit node ID |

<DocImage src="/media/remote-node-diagram.en.png" alt="The controller reaches the node directly or through a relay, then uses devices or services on the node’s network" width="2285" height="1125" />

## Start the node

The Windows installer includes `nexterm-node-gui` and `nexterm-node`. In the graphical app, choose direct LAN access or enter the relay URL. For relay access, note the node ID.

<DocImage src="/media/remote-node.jpg" alt="Node ID and connection status in Nexterm Node" width="722" height="552" />

Linux command-line releases for x86_64 and aarch64 include a `nexterm-node.service` unit. Download them from [GitHub Releases](https://github.com/rty813/nexterm/releases).

### Use the command line

Initialize once using **one** of the following options. For LAN access on port 7590, run this command.

```sh
nexterm-node init --lan 7590 --name lab-pc
```

For a relay, substitute its address below. If the relay requires a host token, supply it with `--token`.

```sh
nexterm-node init --relay https://relay.example.com --name lab-pc
```

Start the node and leave it running while you use it.

```sh
nexterm-node run
```

## Add the node in Nexterm

1. Open **Settings → Remote Nodes → Add Node** and enter its ID or address, such as `lab-pc:7590`.
2. Supply the one-time or permanent password. By default the node asks for approval within 30 seconds. Trusted devices can reconnect using their device public key.
3. Choose the node in the session settings. For SSH, Telnet and TCP, Quick Connect also accepts a space and an `@node` suffix, as in `ssh dev@server.example.com @lab-pc`.

RDP, VNC, database and file sessions can also select a node in their connection settings. The channel is end-to-end encrypted. The controller handles the destination protocol and authentication.

## Limit access

Edit `node.toml` in the node data folder to restrict network ranges, ports and serial devices or disable shell access. The node reloads this configuration automatically. Handshakes and connection events appear in the rotating `node_audit.log`.
