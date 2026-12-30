/** Confirmation of the MCP tools create_session / update_session / delete_session. */
const zh = {
  title: { create: "{{client}} 申请新建会话", update: "{{client}} 申请修改会话", delete: "{{client}} 申请删除会话" },
  message: {
    create: "{{client}} 想在会话列表中保存一个新会话「{{name}}」：",
    update: "{{client}} 想修改已保存的会话「{{name}}」（{{target}}）：",
    delete: "{{client}} 想删除已保存的会话「{{name}}」（{{target}}）：",
  },
  note: {
    create: "只保存，不会连接。密码由你在首次连接时输入。",
    update: "未列出的设置保持不变。已打开的窗格不受影响，重新打开后使用新设置。",
    delete: "删除后不能撤销。已打开的窗格不会关闭。",
  },
  allow: { create: "保存会话", update: "保存修改", delete: "删除会话" },
  warning: {
    loginFollows: "连接地址或路由有变化。会话保存的密码或凭据今后会用于新的地址，请确认它可信。",
    loginCleared: "登录方式有变化，原来保存的密码会被清除，下次连接时需要重新输入。",
    referrers: "这些会话经由它连接，删除后会失去这条路由：{{names}}",
    duplicate: "已有连接目标相同的会话：{{names}}",
  },
  field: {
    name: "名称", group: "分组", notes: "备注", protocol: "协议", engine: "数据库类型", backend: "文件协议",
    host: "主机", port: "端口", username: "用户名", auth: "认证方式", private_key_path: "私钥文件", credential: "凭据",
    startup_command: "启动命令", working_dir: "启动目录", baud_rate: "波特率", domain: "域", database: "数据库", file: "数据库文件",
    read_only: "只读", path: "初始目录", https: "HTTPS", base_path: "根路径", region: "区域", bucket: "存储桶", path_style: "路径风格地址",
    via: "经由会话", jump_host: "跳板机", node: "远程节点", proxy: "代理",
  },
  value: { password: "密码", private_key: "私钥", none: "无", true: "是", false: "否" },
  empty: "未设置",
  comma: "、",
  saved: { create: "已保存会话「{{name}}」", update: "已修改会话「{{name}}」", delete: "已删除会话「{{name}}」" },
  expired: "请求已超时，没有保存任何更改",
};
const en: typeof zh = {
  title: { create: "{{client}} asks to create a session", update: "{{client}} asks to edit a session", delete: "{{client}} asks to delete a session" },
  message: {
    create: "{{client}} wants to save a new session \"{{name}}\" to your session list:",
    update: "{{client}} wants to edit the saved session \"{{name}}\" ({{target}}):",
    delete: "{{client}} wants to delete the saved session \"{{name}}\" ({{target}}):",
  },
  note: {
    create: "This only saves the session, it does not connect. You type the password when you first connect.",
    update: "Settings not listed stay as they are. Open panes are not affected until you reopen them.",
    delete: "This cannot be undone. Open panes stay open.",
  },
  allow: { create: "Save session", update: "Save changes", delete: "Delete session" },
  warning: {
    loginFollows: "The address or route changes. The session's saved password or credential will be used with the new address, so make sure you trust it.",
    loginCleared: "The login changes, so the saved password is removed. You will be asked for it the next time you connect.",
    referrers: "These sessions connect through it and will lose that route: {{names}}",
    duplicate: "Sessions with the same target already exist: {{names}}",
  },
  field: {
    name: "Name", group: "Group", notes: "Notes", protocol: "Protocol", engine: "Database type", backend: "File protocol",
    host: "Host", port: "Port", username: "User name", auth: "Authentication", private_key_path: "Private key file", credential: "Credential",
    startup_command: "Startup command", working_dir: "Start folder", baud_rate: "Baud rate", domain: "Domain", database: "Database", file: "Database file",
    read_only: "Read-only", path: "Initial folder", https: "HTTPS", base_path: "Root path", region: "Region", bucket: "Bucket", path_style: "Path-style address",
    via: "Via session", jump_host: "Jump host", node: "Remote node", proxy: "Proxy",
  },
  value: { password: "Password", private_key: "Private key", none: "None", true: "Yes", false: "No" },
  empty: "not set",
  comma: ", ",
  saved: { create: "Saved session \"{{name}}\"", update: "Updated session \"{{name}}\"", delete: "Deleted session \"{{name}}\"" },
  expired: "The request timed out. Nothing was saved.",
};
export const mcpSessionResources = { "zh-CN": { ai: { session: zh } }, "en-US": { ai: { session: en } } };
