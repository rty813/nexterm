# 远程节点

如果串口设备接在实验室的电脑上，可以在那台电脑上运行 **Nexterm Node**，再从自己的电脑连接这个节点。节点还可以访问它所在的内网、ADB 设备和本地 Shell。

## 选择连接方式

| 情况 | 连接方式 | 添加时填写 |
| --- | --- | --- |
| 电脑之间可以直接互访 | 局域网直连 | 节点的 IP 或主机名，必要时加端口 |
| 两台电脑不能直连 | [自建中继](/guide/relay) | 节点登记后显示的 10 位 ID |

<DocImage src="/media/remote-node-diagram.zh.png" alt="控制端经中继或局域网连接节点，节点访问另一侧的内网与硬件" width="2285" height="1125" />

## 在节点电脑上启动

Windows 安装包包含图形界面 `nexterm-node-gui` 和命令行程序 `nexterm-node`。打开图形界面，选择局域网直连或填写中继地址。要通过中继连接，记下窗口显示的节点 ID。

<DocImage src="/media/remote-node.jpg" alt="Nexterm Node 窗口中的节点 ID、密码和连接状态" width="722" height="552" />

Linux 可从 [GitHub Releases](https://github.com/rty813/nexterm/releases) 获取 x86_64 或 aarch64 版本的命令行程序，压缩包中附有 `nexterm-node.service`。

### 使用命令行

首次运行时，按连接方式选择一条初始化命令。只在局域网内使用时，例如监听 7590 端口，可以运行以下命令。

```powershell
nexterm-node init --lan 7590 --name lab-pc
```

通过中继登记时，将示例地址换成自己的中继地址。中继要求主机令牌时，使用 `--token` 指定对应值。

```powershell
nexterm-node init --relay https://relay.example.com --name lab-pc
```

初始化后，运行以下命令。需要连接期间请保持节点程序运行。

```powershell
nexterm-node run
```

## 在控制端添加节点

1. 打开 **设置 → 远程节点 → 添加节点**，填写节点 ID 或地址，例如 `lab-pc:7590`。
2. 按提示输入一次性密码或永久密码。默认情况下，节点端需要在 30 秒内确认新连接。信任设备后可以使用设备公钥重连。
3. 在会话设置中选择该节点。SSH、Telnet 和 TCP 还支持在快速连接栏末尾加空格和 `@节点名`，例如 `ssh dev@server.example.com @lab-pc`。

RDP、VNC、数据库和文件会话也可以在会话配置中选择节点。连接采用端到端加密，目标服务的协议和身份验证由控制端处理。

## 限制节点可用的资源

在节点数据目录的 `node.toml` 中限制可访问的网段、端口和串口，或禁用 Shell。配置支持热重载。节点把握手和连接的打开、关闭记录写入轮转日志 `node_audit.log`。
