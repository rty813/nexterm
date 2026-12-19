# Windows 节点桌面

Nexterm 可以通过已连接的 Windows 节点查看或控制现场正在使用的桌面。默认两端看到同一个桌面。无需开启 Windows 系统远程桌面、分配另一个 RDP 端口或另建 Windows 账户。支持现有的局域网直连和自建中继。仅通过节点访问其他主机时仍使用普通 RDP。

## 第一次连接

1. 更新两端程序。在目标电脑上启动 Nexterm Node，确保当前用户已登录并解锁 Windows。按[远程节点指南](remote-node.zh-CN.md)配置局域网直连或中继。
2. 节点端打开 **设置 → 共享本机桌面**，将默认权限从关闭改为「仅查看」或「查看和控制」，选择音频、剪贴板和文件剪贴板权限，点击保存。若已有单独的密码登录策略，还要核对该策略。
3. 在控制端打开 **设置 → 远程节点**，点击该节点的桌面按钮。也可新建 **远程桌面 → RDP → 节点桌面** 会话，选择已保存的节点、输入节点 ID 或输入 IP（默认端口 7590）。快速连接可用 `rdp @lab-pc`、`rdp @1234567890`、`rdp @192.168.1.20:7590`。IPv6 加端口时用方括号包围地址。首次直连仍需完成节点登录。要通过这个节点访问另一台机器，请用 `rdp 192.168.1.20 @lab-pc`。
4. 节点默认开启「新连接需要确认」。开启时请现场用户核对请求方、查看或控制方式、剪贴板和音频选项，在 30 秒内确认本次共享。关闭并保存后，通过身份验证的连接可按节点策略直接共享。每次仅允许一个桌面请求或共享。
5. 在「显示设置」选择画质、窗口模式和质量监测样式。节点端概览、托盘菜单中的「停止共享桌面」或控制端关闭窗格均可结束共享。停止共享保留其他节点通道。

### 登录确认和桌面授权

目标电脑上的 **设置 → 节点 → 新连接需要确认** 同时控制节点登录与桌面共享的提示。勾选时，密码登录和每次新的桌面共享分别确认。「信任设备登录时也需要确认」只影响已信任设备登录时的提示。

取消勾选并保存后，已通过身份验证的连接可按已有权限直接共享，不会再出现桌面确认框。此设置也适用于已连接的控制端发起的新请求。当前还在等待答复的桌面请求会取消，请重新连接桌面。只改变确认开关不会中断已建立的共享。切换显示器与调整画质共用当前会话。

**升级提示** 如果旧配置已设 `[auth] require_confirm = false` 并允许桌面访问，更新 Node 后会直接按权限共享。升级前请核对密码登录、默认及单独设备的桌面权限。需要本地逐次确认时请勾选该项并保存。取消确认不会开启已关闭的桌面共享，也不会跳过密码或信任设备认证。

### 锁屏与恢复

已经开始共享时，Windows 锁屏或切到 UAC 安全桌面，控制端会看到「桌面共享已暂停」。只要原连接仍然在线，现场用户解锁或返回原桌面后会自动恢复，无需再次发起共享。此功能适用于「仅查看」和「查看和控制」，普通用户也可以使用。请同时更新控制端与 Node。

暂停时会遮住上次的画面，停止远程输入、音频和桌面剪贴板同步，并退出隐私模式。需要传输的内容请在恢复后重新复制。现场键鼠仍然优先。要彻底结束共享，请使用「停止共享桌面」或断开连接。注销、重启或网络断开后需要重新连接。

### 以管理员身份运行

如果只能操作 Node 窗口，先在目标电脑的 **Nexterm Node → 设置 → 程序 → 运行权限** 查看当前状态。Windows 会限制向更高完整性级别窗口发送输入。「管理员（受限）」表示当前进程虽有管理员标志，仍可能无法操作资源管理器等高权限窗口。

若提示程序位置受限，请先从托盘退出 Node，再将原始压缩包重新解压到常规应用目录，例如 %LOCALAPPDATA% 下的新文件夹。移动旧目录可能保留文件原有的限制。直接运行 EXE 的用户请沿用原来的启动方式。使用便携脚本的用户请先保留原来的 node-data 目录，切勿在两台电脑间复制节点身份。重新打开后请核对节点 ID。

在可以正常提升权限的位置，先保存设置、结束活动会话并处理待确认请求，然后点击 **以管理员身份运行**，在本机确认。若出现 Windows 授权提示，请使用当前 Windows 账户。取消或新进程未取得所需权限时，原进程继续运行。确认运行权限显示为 **管理员** 后再连接。

如果看到「当前仅管理已有节点」，当前窗口连接的是已经运行的节点。先在原节点的系统托盘菜单中退出，确认新窗口已接管后再检查运行权限。节点只会报告是否存在窗口权限差异或 Windows 拒绝输入，控制端不会收到目标窗口的程序名或标题。

这次重启会断开空闲连接，保留原来的节点数据目录、节点身份和已信任设备。**管理员权限作用于整个 Node，已授权的终端、文件和桌面操作都会受影响。** 请事先核对节点权限。退出后按普通方式重新打开即可回到普通权限。该操作不会安装服务或更改登录时的启动方式。图形界面仅在自己托管节点时提供此入口。

### 切换显示器

在连接了多台显示器的 Windows 节点上，控制端工具栏按屏幕的物理位置排列编号。例如，左边是 3 号屏、中间是 1 号主屏、右边是 2 号屏时，按钮会显示为「3  1  2」。点击编号只传输所选屏幕，点击「全部显示器」在同一窗格查看整个扩展桌面。窄窗或屏幕较多时，请打开显示器选择菜单。菜单会标出主屏和每块屏幕的实际分辨率。

- 首次共享默认显示全部。再次打开时，已保存的会话按会话和节点恢复上次确认的选择，快速连接按节点恢复。新版 Node 从首帧起只采集上次选择的显示器。找不到原屏时优先回到主屏。Node 按所选区域采集和编码，现场屏幕的分辨率与排列保持不变。
- 仅查看和现场接管期间也能切换。切换过程中先暂停远程键鼠，待新画面就绪且控制权恢复后，再重新发起点击或拖拽。现场在其他屏幕上操作时同样优先。现场指针离开所选屏幕后会从控制端隐藏。
- 拔掉所选显示器后优先回到主屏，若只剩一块屏幕则隐藏选择器。仅有一块屏幕、镜像屏幕被系统合并、旧版节点或普通 RDP/VNC 会话均不显示多屏按钮。请同时更新两端使用此功能。
- 单屏选择是查看偏好。授权范围仍是共享的 Windows 桌面，控制端可以切回全部。键盘按当前系统焦点输入，请先确认选中屏幕上的目标窗口再键入。

### 窗口、监测和会话操作

- 节点桌面默认使用 **适应窗口**，按原比例显示整个传输画面，宽高比不同时留黑边。**原始尺寸** 按所选现场显示器的物理分辨率显示，超出窗口的部分随鼠标移动。自动适应或流畅优先降低传输尺寸时，画面会放大到现场显示器的原始尺寸，细节可能变软。只读时也能移动视口，窗口模式不会改变现场显示器的分辨率。
- **质量监测** 可选择悬浮面板、顶栏或关闭。面板可放在任一角落。顶栏居中贴在窗格顶端，工具栏在它下方展开。背景半透明，除按钮外可直接操作后面的画面。
- **显示帧率** 和趋势图都按控制端可见画布的刷新周期统计。同一轮刷新收到多次更新只计一次，静止画面可能显示 0 fps。
- 在 **显示设置 → 画质** 中切换预设。帧率和带宽自动调整。
- 点击扬声器静音，再次点击恢复。旁边的下拉箭头可调当前会话的播放音量。播放音量和显示器选择保存在本机。截图保存为当前所选画面的完整 PNG，不含工具栏或监测面板。
- 控制 Windows 节点时，可从「会话操作」打开任务管理器、开启隐私模式、锁定或重启电脑。锁定会暂停共享。重启前请保存文件，Windows 可能等待应用关闭。普通 RDP 和 VNC 可发送 Ctrl+Alt+Del。节点桌面暂不支持该组合键。
- **隐私模式** 需要 Windows 10 2004 或更新版本和桌面合成支持。它在现场各屏显示受控提示，控制端继续查看共享画面。现场操作会解除遮挡并暂停远程输入。关闭共享时遮挡也会撤销。该模式不会阻止其他应用截屏，不能代替 Windows 锁屏。

### 现场操作优先

Node 会识别本次共享自身的远程输入回送。现场用户移动鼠标、点击、滚轮滚动或使用键盘时，Node 会暂停远程键鼠，并尝试释放远端此前按住的键和鼠标按钮。双方仍能看见桌面。控制端会看到暂停提示和现场指针，仍然可以调整画质、断开或结束共享。仅查看时也会显示现场指针。

所有按键和鼠标按钮松开，并且现场连续空闲 3 秒后，Node 会在确认旧输入已处理完毕时恢复远程控制。网络积压可能让提示或实际恢复稍晚一些。长按、拖拽和持续移动都会延长暂停。远程用户需要重新按键或发起拖拽。暂停期间的点击、键盘输入和过期的远程剪贴板写入会被丢弃。现场优先始终开启，没有允许两端同时控制的选项。

请把控制端和被控端一起更新。旧版桌面客户端或节点不具备现场优先能力时，控制请求会被拒绝。可以在会话里明确勾选「仅查看」再连接支持桌面共享的旧预览节点。

### 权限

节点默认关闭桌面共享。控制端请求的范围还会受节点限制。节点仅允许查看时，即使控制端选择了控制，最终也只能查看。仅查看会关闭双向剪贴板。新建节点桌面会话默认请求在本机播放音频和同步剪贴板，已保存的关闭选项会保留。首次在 Node 界面开启控制时，默认选中音频和文本剪贴板。文件剪贴板需要节点端单独勾选。手动编辑时，在已有的 `node.toml` 策略表中修改对应键，保留现有版本和其他配置。

```toml
[default_policy]
desktop = "view"          # off | view | control
desktop_clipboard = false
desktop_clipboard_files = false
desktop_audio = false
```

`[password_policy]` 存在时是独立策略，字段缺失会取内置默认值。没有该表时，密码登录采用默认策略。修改会影响当前桌面授权的策略后，已有共享会断开，重新连接时按当前设置处理。桌面访问记录写入节点数据目录的 `node_audit.log`。日志不包含临时桌面密码、屏幕、剪贴板或按键内容。

开启「新连接需要确认」并使用命令行版 `nexterm-node run` 时，可以在交互终端中查看并回复本次请求，也可以在目标机上执行 `nexterm-node pending`。核对权限后，使用它为本次申请显示的完整 `approve-desktop` 命令。参数绑定请求编号、到期时间及本次授权范围。普通 `approve` 不能批准桌面。可用 `deny <编号>` 拒绝请求，或用 `status` 找到流编号，再用 `kill <连接编号>/<流编号>` 停止共享。对于自定义数据目录，这些命令应使用相同的 `--data-dir`。

请只向可信的人开放控制。控制者可以操作当前账户能访问的应用，也可以发起锁定和重启。仅查看限制的是这一条桌面通道，Shell、文件、TCP 等权限需要另外设置。共享前请先关闭含有敏感信息的窗口。在 Windows 两端更新后，控制端勾选「同步剪贴板」和「复制粘贴文件」，节点端勾选「同步剪贴板」和「文件剪贴板」，即可在文件资源管理器间复制粘贴文件或文件夹。请在建立共享后再复制文件。仅允许文本时，文件可通过已授权的节点文件浏览器传输。节点桌面没有 RDP 驱动器重定向或关联 PowerShell，请直接打开节点的 PowerShell 会话。

如果这个节点只供查看桌面，可以在已有的 `[default_policy]` 表内更新以下键。这样会同时关闭该策略的其他远程功能。请先确认没有人在使用它们，保留 `node.toml` 顶层的 `version = 2` 和现有连接设置，避免重复声明表或键。另有密码登录或单独的设备策略时，也要分别核对。

```toml
desktop = "view"
desktop_clipboard = false
desktop_clipboard_files = false
desktop_audio = false
tcp = "off"
serial = "off"
adb = false
pty = false
pty_custom = false
files = "off"
```

### 画质与带宽

| 选项 | 适用场景 |
| --- | --- |
| 自动适应 | 日常默认。根据画面更新、帧确认和排队情况自动调节。持续拥塞时可降低传输分辨率，稳定后再恢复。 |
| 流畅优先 | 适合视频和滚动。较大画面按比例缩小到横屏 1920 × 1080 或竖屏 1080 × 1920 以内。 |
| 画质优先 | 希望保留原始桌面尺寸和更多图像细节。 |
| 文字清晰 | 侧重较低帧率和静止时的细节修复。保留原始桌面尺寸。 |

桌面工具栏的修改只影响当前连接。需要保留时请编辑保存的会话。旧会话中保存的自定义画质在连接时按自动适应处理，不再沿用手动帧率或带宽上限。更换硬件编码偏好需要新建连接。帧确认往返时间包括接收端解码、处理和等待，不等同于网络延迟或从操作到显示的完整耗时。

带宽统计以桌面通道为准。Node 封装、TCP 和其他通道还会占用带宽。关闭音频能为画面留出更多空间。自动适应和流畅优先可在网络拥塞时按比例降低传输分辨率，稳定后逐步恢复。缩放不修改 Windows 显示设置。

超宽屏播放视频时，若大面积画面持续变化且多帧确认较慢，自动适应可将传输画面缩至横屏 2560 × 1200 或竖屏 1200 × 2560 以内。以 3440 × 1440 为例，自动适应可调整到 2560 × 1072，流畅优先使用 1920 × 804。停止大面积运动约 6 秒、排队清空后，自动适应会恢复细节。切换时须等待新画面，上一尺寸的点击不会重放。需要持续查看原始像素时请选择画质优先或文字清晰。

### 普通 RDP 和 VNC 的画质选项

普通 RDP、节点桌面和 VNC 共用悬浮工具栏。点 **显示设置 → 画质** 切换预设，点 **显示设置 → 质量监测** 查看显示帧率、分辨率、编码和带宽。普通 RDP 的终端通道和节点桌面的多屏选择位于工具栏左端。桌面字节统计包括协议消息，不含外层 SSH、Node 或 TCP/IP 封装。

| 会话 | 如何调整 | 生效方式 |
| --- | --- | --- |
| 节点桌面 | 自动适应、流畅优先、画质优先、文字清晰 | 在线调整 |
| 普通 RDP | 自动请求服务端检测网络。流畅优先减少桌面特效并优先协商 AVC420。画质优先请求高带宽和字体平滑。文字清晰减少动画、启用字体平滑。后两者均保留协商 AVC444 的能力 | 选择「应用并重新连接」后重新协商。重连会结束依赖此登录的关联终端 |
| VNC | 切换画质预设。自动模式结合收到的字节数和更新等待调整请求。文字清晰优先使用 ZRLE，撤销 JPEG 请求并刷新全图 | 在线调整。服务端可以忽略编码偏好 |

普通 RDP 的实际编码、帧率和码率由对端决定。VNC 的「更新等待」是从请求发出到更新完成的时间，包含服务器等待内容变化的时间。工具栏中的选择只影响当前窗格。希望下次连接沿用时，请编辑并保存会话。

现场优先只对 Node 共享的本机桌面生效。普通 RDP、VNC 的输入规则由对方服务器决定。

### 窗口模式与远程分辨率

普通 RDP 直接跟随窗格。节点桌面和 VNC 可在 **显示设置** 切换本次连接的窗口模式，编辑会话可保存默认模式。所有连接都保持画面比例。

| 连接 | 默认模式 | 调整远程分辨率 |
| --- | --- | --- |
| 普通 RDP，包括通过节点访问另一台主机 | 动态分辨率 | 窗格大小变化后，向远程登录会话请求新尺寸。不支持在线调整的服务器可能需要重新连接。 |
| 节点桌面 | 适应窗口 | 不改变现场分辨率。带宽自适应仍可改变传输画面的尺寸。 |
| VNC | 适应窗口 | 允许控制且服务器报告可调整的单屏布局时，才可在工具栏选择动态分辨率。服务器拒绝或超时会回到适应窗口。 |

新建和已有的普通 RDP 会话均按当前窗格尺寸和 DPI 登录，旧会话中保存的固定宽高不再生效。动态调整尚未完成时，画面会在本地等比例适配。

### 运行边界

- 仅支持已登录用户的普通交互桌面。首次共享需要先在本机解锁。管理员模式也不能操作 Windows 登录界面、锁屏或 UAC 安全桌面。
- 桌面使用 Windows 虚拟桌面坐标，支持单屏或全部同屏。虚拟桌面每边最多 32764 像素，总面积最多 8192 × 8192 像素。超过 RDP 单边 8192 像素限制时会缩小传输尺寸。DPI 和分辨率变更后等待新画面绘制，再操作鼠标。旧节点或非 Windows 节点可继续使用已有的指定主机 RDP 转发。
- Windows Media Foundation 可用时，客户端可以解码 RDP AVC420、AVC444 和 AVC444v2。Node 用 AVC420 传输视频，硬编不可用时尝试软编。缺少合适编码器或客户端没有 AVC 能力时走传统 RDP 位图更新。位图模式的大面积滚动更耗带宽。
- 系统音频通过 RDPSND 协商 Opus，取决于两端支持和节点音频设备。硬件编码需要支持低延迟 H.264 的 Windows 媒体组件和显卡驱动。
- Windows x64 的 MSVC 构建按需加载系统媒体库。缺少媒体组件时，普通 RDP 的 AAC 音频不参与协商，仍可使用双方支持的 Opus 或 PCM。Windows N 用户可通过系统的可选功能安装 Media Feature Pack 以恢复 H.264 和 AAC 支持。

## 开发与验收

`nexterm-core` 在加密连接中增加 `desktop` 能力和 `OPEN` 类型。主程序按 `desktop.nodeDesktop` 选择该通道。发起连接前校验节点标识和参数。节点检查权限策略、并发数量，并按 `require_confirm` 决定是否等待现场确认，交由 `nexterm-node-desktop` 启动同一 Node 程序的桌面工作进程。父子进程通过继承管道转发 RDP 数据、会话操作和指标。每个工作进程创建一次性的 TLS 身份和会话凭据，经已有加密连接的 `OPEN_OK` 传给控制端。控制端在提交登录前验证本次指纹，避免将节点证书写入普通 RDP 主机记录。

`nexterm-desktop-host` 实现交互桌面捕获、隐私提示、输入、音频和流量控制。`nexterm-clipboard` 负责 Windows 原生剪贴板和文件流。`nexterm-video` 封装系统 H.264 编解码器。参考了 [Glasshouse v0.1.1](https://github.com/Nandraj/glasshouse/tree/v0.1.1) 的共享桌面思路和 [RustDesk 的视频质量调节](https://github.com/rustdesk/rustdesk/blob/15624fb6f84f6edd4fc4b2e45f3ef13e168c4383/src/server/video_qos.rs)，运行时不依赖这两个程序。

在项目根目录使用 PowerShell。常规构建走现有 `npm run tauri:build`。以下测试使用本机回环、临时数据目录和合成画面。中继测试要求 `relay` 已安装其 npm 依赖。

```powershell
npm run build
npm run node-gui:build
cargo test --locked --manifest-path src-tauri/Cargo.toml --workspace --lib
cargo test --locked --manifest-path src-tauri/Cargo.toml -p nexterm --lib -- desktop::lab::rdp_test:: desktop::lab::vnc_test:: --ignored --test-threads=1
cargo test --locked --manifest-path src-tauri/Cargo.toml -p nexterm --lib node_suspend_resume_roundtrip -- --ignored --nocapture
cargo build --release --locked --manifest-path src-tauri/Cargo.toml -p nexterm-node-desktop --features test-pattern --example node-pattern
$env:NEXTERM_PATTERN_DIR = (Resolve-Path 'src-tauri/target/release/examples').Path
cargo test --release --locked --manifest-path src-tauri/Cargo.toml -p nexterm --lib desktop::lab::node_pattern -- --ignored --test-threads=1 --nocapture
cargo test --release --locked --manifest-path src-tauri/Cargo.toml -p nexterm --lib desktop::lab::node_lan_control_and_cadence -- --ignored --nocapture
cargo test --release --locked --manifest-path src-tauri/Cargo.toml -p nexterm-video compare_node_avc420_1080p -- --ignored --nocapture
cargo test --release --locked --manifest-path src-tauri/Cargo.toml -p nexterm --lib -- desktop::lab::node_priority_roundtrip desktop::lab::node_monitors_ desktop::lab::vnc_test:: --ignored --test-threads=1 --nocapture
cargo test --release --locked --manifest-path src-tauri/Cargo.toml -p nexterm --lib desktop::lab::node_bandwidth_matrix -- --ignored --nocapture
cargo test --release --locked --manifest-path src-tauri/Cargo.toml -p nexterm --lib desktop::lab::node_bandwidth_recovery -- --ignored --nocapture
```

多屏测试用三块带不同颜色标记的合成屏幕，在仅查看和控制两种授权下依次切换全部、3、1、2、全部，验证实际解码像素和输入授权的变化。现场优先测试用合成桌面模拟两次接管。观察界面反馈、RDP 有序确认和恢复后的新旧点击。普通 VNC 测试建立本机 RFB 3.8 连接，检查 Tight JPEG 像素、请求节奏、在线切换和无损重绘。这些合成测试均不向真实桌面发送输入。

设置过 `CARGO_TARGET_DIR` 时，按实际目录调整示例路径。未设置 `NEXTERM_PATTERN_DIR` 时，测试在进程内用双向流模拟继承管道。矩阵使用每方向 40 ms 固定传播延迟、256/512/1000/2000/5000 kbps 的双向限速和每档首帧后 36 秒的观测期。可用 `NEXTERM_BENCH_KBPS=256,512` 和 `NEXTERM_BENCH_SMOOTH=1` 比较预设流畅模式。恢复测试在发起桌面请求 16 秒后把限速从 256 kbps 提高到 5000 kbps，观察同一会话能否恢复原尺寸。

输出的 `MEASURE` 包含画面批次的到达时刻、尺寸变更、同一连接的节点查询耗时和统计。限速时 `wire` 各行依次给出从发起桌面请求起经过的毫秒数、节点发出的累计字节和控制端发出的累计字节。包括加密封装及查询，不含 TCP/IP 包头和之前的节点登录。静止补帧和空闲期计入平均值，画面批次不能直接换算成滚动帧率。测试消费真实解码帧并模拟画布确认，不能代表实际广域网抖动、鼠标到屏幕总延迟或 WebView 绘制速度。

在 Windows MSVC 上，可单独测量 3440 × 1440 合成动态画面的 WebView2 绘制速率。使用独立测试进程运行，每轮 8 秒。临时网页只接收回环对端的合成画面。测试将末次点击传给内存中的输入处理器，不会操作实际桌面。

```powershell
$env:NEXTERM_WEBVIEW_LAB = "1"
$env:NEXTERM_WEBVIEW_SHARED = "1"
$env:NEXTERM_WEBVIEW_QUALITY = "auto"
try {
    cargo test --release --locked --manifest-path src-tauri/Cargo.toml -p nexterm --lib desktop::lab::webview_test::node_webview2 -- --ignored --nocapture --test-threads=1
} finally {
    Remove-Item Env:NEXTERM_WEBVIEW_LAB, Env:NEXTERM_WEBVIEW_SHARED, Env:NEXTERM_WEBVIEW_QUALITY
}
```

将 `NEXTERM_WEBVIEW_SHARED` 设为 `0` 可以比较原始传输路径。将画质改为 `speed` 或 `quality` 可以比较两种优先级。设置 `NEXTERM_WEBVIEW_RECOVERY=1` 时测试延长到 20 秒，包含画面静止与原尺寸恢复。读数 `WEBVIEW_RENDER.renderFps` 只统计有新画面的刷新周期，`renderedPerSecond` 列出逐秒计数。测试不包含目标显卡抓屏、外部网络和显示器物理扫描。

在已解锁的 Windows 测试机上，可以单独运行 `cargo run --locked --manifest-path src-tauri/Cargo.toml -p nexterm-desktop-host --features test-pattern --example verify-input-origin`。该独立进程使用共享工作进程的消息窗口和事件识别逻辑，只发送一次零位移鼠标事件，不点击、不键入。只有收到并正确排除自身的 `WM_INPUT` 回送时才会通过。没有收到回送时，无法由这项测试判断该环境的回送识别结果。

在 Windows 可运行 `cargo test --locked --manifest-path src-tauri/Cargo.toml -p nexterm-clipboard --test isolated -- --ignored --nocapture`，用两个非交互式窗口站验证双向文本和文件流，不接触当前桌面的剪贴板。

若要验证打包的 Windows 程序，在可共享的已解锁测试机上将 `NEXTERM_WORKER_DIR` 设为两个 Node EXE 所在的目录。运行 `nexterm-node-desktop` 的 `packaged_workers_start_and_stop_with_their_parent_pipe` 以及主程序的 `desktop::lab::node_packaged_view_only` 忽略测试。后者会建立真实的仅查看本机回环连接，禁用剪贴板和音频，画面仅在内存中使用。

验收上游兼容性时，把 `scripts/fixtures/glasshouse-pattern.rs` 复制到独立的 Glasshouse v0.1.1 源码目录的 `examples/nexterm_pattern.rs`，在该目录中执行 `cargo build --locked --example nexterm_pattern`，将 `NEXTERM_GLASSHOUSE_FIXTURE` 设为该 EXE 路径，再运行主程序的 `desktop::lab::glasshouse_v011_pattern` 忽略测试。此样例使用上游的认证、TLS、RDP 服务端和动态测试图，截获发来的键鼠事件供断言，不会将它们注入当前桌面。
