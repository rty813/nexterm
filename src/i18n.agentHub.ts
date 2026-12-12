const zh = {
  unknownDir:"未记录目录", expand:"展开全部目录", collapse:"折叠全部目录", notFound:"当前会话还没有可读的历史记录。",
  noSession:"尚未关联会话", pendingUsage:"等待用量数据", readFailed:"读取会话用量失败", retry:"重试", screen:"从终端界面读取",
  title:"Agent 工作台", chats:"会话记录", tasks:"任务中心", search:"搜索会话、目录、分支…", full:"搜索对话全文", hint:"全文搜索会按需读取该来源的历史文件",
  source:"会话来源", here:"本机 Windows", all:"全部", stars:"收藏", archive:"已归档", archived:"移出归档", putAway:"归档", star:"收藏会话", unstar:"取消收藏",
  empty:"没有匹配的会话", emptyTasks:"没有正在跟踪的 Agent", start:"打开一个会话，查看消息和工具记录", startHint:"运行中的任务可以在任务中心查看。SSH 和 WSL 连接后可切换来源。",
  remote:"远端需安装 Python 3，查询只读取当前用户的历史。", loading:"正在读取…", refresh:"刷新", more:"加载更多", older:"上一页", newer:"下一页",
  unavailable:"没有可展示的消息。原始记录可能只包含摘要。", filter:"在此对话内查找…", jump:"跳转到终端", resume:"继续会话", split:"分屏恢复", fork:"分叉会话",
  copy:"复制恢复命令", copied:"已复制", close:"关闭", invalid:"当前记录的会话 ID 或目录无法用于恢复", running:"工作中", attention:"待处理",
  user:"用户", assistant:"助手", tool:"工具", result:"执行结果", event:"事件", diff:"文件变更", pending:"待审批", wait:"等待输入", done:"未读完成", ago:"{{seconds}} 秒前",
  usage:"上下文", in:"输入", out:"输出", speed:"生成速度", quota:"额度", openLog:"打开会话记录", noId:"安装或更新 Agent 状态 Hooks 后，在新会话中可关联历史和用量。",
  offline:"原连接已关闭，请重新连接后选择来源。", browser:"请在 Nexterm 桌面客户端中读取历史。", noData:"这条记录暂无用量信息",
  noDir:"记录缺少工作目录，将在默认目录启动。", grouped:"按目录分组", groupRecent:"按最近更新排序", role:"角色", earlier:"更早的任务", approvals:"MCP 审批",
};
const en: Record<keyof typeof zh, string> = {
  unknownDir:"No directory", expand:"Expand all directories", collapse:"Collapse all directories", notFound:"No history available yet for this session.",
  noSession:"No linked session", pendingUsage:"Waiting for usage", readFailed:"Could not read usage", retry:"Retry", screen:"Read from terminal",
  title:"Agent workbench", chats:"Conversations", tasks:"Tasks", search:"Search titles, folders, branches…", full:"Full text", hint:"Reads history files from this source on demand",
  source:"Source", here:"Local Windows", all:"All", stars:"Starred", archive:"Archived", archived:"Unarchive", putAway:"Archive", star:"Star", unstar:"Unstar",
  empty:"No conversations found", emptyTasks:"No tracked agents", start:"Choose a conversation to read its messages and tool calls", startHint:"See live work in Tasks. Connect to SSH or WSL to add a source.",
  remote:"Requires Python 3. Reads history for the connected user only.", loading:"Loading…", refresh:"Refresh", more:"Load more", older:"Older", newer:"Newer",
  unavailable:"No messages available. The original record may contain only a summary.", filter:"Find in this conversation…", jump:"Go to terminal", resume:"Resume", split:"Open in split", fork:"Fork",
  copy:"Copy resume command", copied:"Copied", close:"Close", invalid:"The session ID or working directory cannot be used for resuming", running:"Running", attention:"Needs attention",
  user:"You", assistant:"Assistant", tool:"Tool", result:"Result", event:"Event", diff:"File changes", pending:"Approval", wait:"Waiting for input", done:"Unread", ago:"{{seconds}}s ago",
  usage:"Context", in:"Input", out:"Output", speed:"Speed", quota:"Quota", openLog:"View conversation", noId:"Install or update Agent status hooks and start a session to link its history and usage.",
  offline:"The original connection closed. Reconnect and select the source again.", browser:"Open the Nexterm desktop client to read history.", noData:"Usage unavailable for this session",
  noDir:"No working directory recorded. The default will be used.", grouped:"Group by directory", groupRecent:"Sort by recent activity", role:"Role", earlier:"Earlier tasks", approvals:"MCP approvals",
};
export const hubResources = {"zh-CN": {hub: zh}, "en-US": {hub: en}};
