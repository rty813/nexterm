// Database files dropped on the window. Merged in i18n.ts.
export const fileDropResources: Record<"zh-CN" | "en-US", Record<string, unknown>> = {
  "zh-CN": {
    fileDrop: {
      title: "松开以打开 SQLite 数据库文件",
      othersUpload: "其他文件仍会上传到这个终端",
      invalid: "{{name}} 不是可以打开的 SQLite 数据库（可能是空文件、已加密或其他格式）",
      noPath: "无法取得 {{name}} 在本机的路径，请在新建会话中选择这个文件",
    },
  },
  "en-US": {
    fileDrop: {
      title: "Drop to open a SQLite database file",
      othersUpload: "Other files are still uploaded to this terminal",
      invalid: "{{name}} is not a SQLite database that can be opened (it may be empty, encrypted or another format)",
      noPath: "Couldn't get the path of {{name}} on this computer. Choose the file in a new session instead",
    },
  },
};
