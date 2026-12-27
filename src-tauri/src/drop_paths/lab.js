// The page of lab.rs. Its CSP blocks the ipc: protocol, so every invoke below goes through
// chrome.webview.postMessage and wry's handler, which must keep working beside the hook.
const { invoke, metadata } = window.__TAURI_INTERNALS__;
const label = metadata.currentWindow.label;
const errors = [];
let messages = 0;
let nextId = 1;
addEventListener("error", (e) => errors.push(String(e.message)));
addEventListener("unhandledrejection", (e) => errors.push(String(e.reason)));
const consoleError = console.error;
console.error = (...args) => (errors.push(args.map(String).join(" ")), consoleError(...args));
chrome.webview.addEventListener("message", () => messages++);

const frame = document.createElement("iframe");
frame.name = "nexterm-drop-paths";
frame.hidden = true;
document.documentElement.append(frame);
const bridge = frame.contentWindow.chrome.webview;

const ask = (files) =>
  new Promise((resolve) => {
    const id = nextId++;
    const on = (e) => {
      if (e.data?.id !== id) return;
      bridge.removeEventListener("message", on);
      resolve(e.data.paths);
    };
    bridge.addEventListener("message", on);
    setTimeout(() => resolve("no answer"), 2000);
    bridge.postMessageWithAdditionalObjects({ id }, files);
  });

addEventListener("dragover", (e) => e.preventDefault());
addEventListener("drop", async (e) => {
  e.preventDefault();
  const files = [...e.dataTransfer.files];
  const types = [...e.dataTransfer.types];
  // As in the app: read the header first, ask for the path after.
  const heads = await Promise.all(files.map((f) => f.slice(0, 16).text()));
  const paths = await ask(files);
  // A file made by a script has no path: WebView2 itself refuses to send it.
  const madeUp = await ask([new File(["x"], "made-up.db")]).catch((e) => e.name);
  await invoke("lab_report", { data: { label, types, heads, paths, madeUp } });
});
window.summary = () => invoke("lab_report", { data: { label, messages, errors } });
window.openOther = (options) => invoke("plugin:webview|create_webview_window", { options }).catch((e) => errors.push(String(e)));
void invoke("lab_report", { data: { label, ready: true } });
