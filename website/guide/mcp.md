# AI 编程工具与 MCP

如果只想知道 Claude Code、Codex 或 Antigravity CLI（`agy`）是否在等待确认，看标签页的状态就够了。需要它们读取终端输出或操作会话时，再接入 Nexterm 的 MCP 服务器。

## 连接编程工具

1. 在 Nexterm 中打开 **设置 → 常规**，或右键目标窗格，选择 **AI 控制**。
2. 复制对应编程工具的接入命令，在运行该工具的环境中执行。使用期间保持 Nexterm 打开。
3. 先试一个结果容易核对的任务，例如「用 Nexterm 打开 WSL，查看磁盘占用，列出结果」。收到请求后，核对工具和目标会话，再决定是否允许。

<VideoDemo src="/media/mcp-demo.mp4" poster="/media/mcp-demo.jpg" caption="Claude Code 通过 MCP 打开 WSL，查看磁盘占用。" width="1728" height="834" />

客户端通过 `nexterm.exe mcp` 与正在运行的 Nexterm 通信。这个程序会读取当前连接信息，端口变化后无需手动更新客户端配置。

## 审批、暂停和收回控制

默认情况下，工具可以列出窗格。要操作已有窗格或打开一个新会话时，Nexterm 会弹窗确认。**批准的是本次控制请求**，工具取得控制权后，可以连续执行多条命令。

<DocImage src="/media/diagrams/mcp-sequence.zh.png" alt="从申请控制到归还窗格的操作顺序" width="2285" height="1449" />

- **暂停**会把键盘暂时交还给你。操作完后点「继续」让工具接着处理。
- **收回控制**会结束本次授权，并尝试用 `Ctrl+C` 中断正在运行的终端命令。已经完成的修改不会自动撤销。
- 在「设置 → 常规」开启「MCP 控制无需确认」后，工具申请控制普通窗格时会自动获准。手动暂停的窗格仍需确认。只在信任的环境中使用该选项。

<VideoDemo src="/media/ai-mcp.mp4" poster="/media/ai-mcp.jpg" caption="Claude Code 取得已有 SSH 会话的控制权，检查 502 错误的日志与配置，随后归还窗格。" width="1124" height="680" />

## 标签页状态与通知

标签页会显示「工作中」「待审批」「已完成」或「出错」。后台任务需要确认、完成或报错时，点击桌面通知可以回到对应窗格。

本机、SSH 和 WSL 都可以安装状态 Hooks。没有安装时，Nexterm 会根据窗格内容推断状态。

## 远程桌面

工具可以在已授权的 RDP 或 VNC 窗格里查看画面并操作鼠标和键盘。托管期间，本地输入和远程分辨率调整会暂停。窗格里会标出工具的鼠标位置。

<DocImage src="/media/mcp-rdp.jpg" alt="左侧是远程桌面，右侧是通过 MCP 操作该桌面的 Codex" width="1553" height="775" />

`desktop_screenshot` 从后端画面生成 PNG，支持 `region` 局部截图。`desktop_action` 支持点击、拖拽、滚动、文本输入和组合键。坐标以最近一张完整截图为准。遇到登录、UAC 等需要人工处理的界面，先暂停托管。

## 工具索引

| 用途 | 工具 |
| --- | --- |
| 列出会话和窗格 | `list_sessions`、`list_panes` |
| 打开会话、关闭自己打开的窗格 | `open_session`、`close_pane` |
| 申请和归还控制 | `request_control`、`release_control` |
| 运行命令、操作交互程序、等待结果 | `run_command`、`send_keys`、`wait_for` |
| 查看当前屏幕或历史记录 | `read_screen`、`read_history`、`search_history` |
| 浏览目录、传输文件或文件夹 | `list_files`、`upload_file`、`download_file`、`transfer_status` |
| 检查数据库结构、执行查询 | `db_list_objects`、`db_describe`、`db_query` |

[Shell 集成](/guide/protocols#shell)可提供命令对应的输出和退出码。文件工具适用于 SSH 文件浏览器和独立文件会话。

数据库工具通过独立连接执行 SQL、MongoDB 和 Redis 查询，仍遵守[只读会话](/guide/database)的限制。执行删表、清空表或没有筛选条件的修改前，工具必须明确声明这次操作。收回控制会取消正在运行的查询。
