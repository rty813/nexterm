/**
 * Paths of dropped files. A File has none, so the files are posted to WebView2, which knows
 * where they came from; src-tauri/src/drop_paths.rs answers. Not on the page's own channel,
 * where wry's IPC fails on such a message, but through a hidden empty frame with its own.
 */
const FRAME = "nexterm-drop-paths";
const TIMEOUT_MS = 5000;

interface Bridge {
  postMessageWithAdditionalObjects?(message: unknown, objects: ArrayLike<unknown>): void;
  addEventListener(type: "message", listener: (e: MessageEvent) => void): void;
  removeEventListener(type: "message", listener: (e: MessageEvent) => void): void;
}

let frame: HTMLIFrameElement | null = null;
let nextId = 1;

/** Set the frame up ahead of the first drop. Without WebView2 there is nothing to ask. */
export function prepareDropPaths(): void {
  if (frame || !(window as { chrome?: { webview?: unknown } }).chrome?.webview) return;
  frame = document.createElement("iframe");
  // The backend listens to the frame by this name.
  frame.name = FRAME;
  frame.hidden = true;
  document.body.append(frame);
}

/**
 * One entry per file; null when it has no path (or WebView2 is too old to tell). Each file is
 * asked for on its own: WebView2 refuses a whole message when one file is not on the disk.
 */
export function droppedPaths(files: File[]): Promise<(string | null)[]> {
  prepareDropPaths();
  const bridge = (frame?.contentWindow as { chrome?: { webview?: Bridge } } | null | undefined)?.chrome?.webview;
  return Promise.all(files.map((f) => (bridge ? askPath(bridge, f) : null)));
}

export function askPath(bridge: Bridge, file: File): Promise<string | null> {
  return new Promise((resolve) => {
    const id = nextId++;
    const finish = (path: string | null) => {
      clearTimeout(timer);
      bridge.removeEventListener("message", onMessage);
      resolve(path);
    };
    const onMessage = (e: MessageEvent) => {
      const data = e.data as { id?: number; paths?: (string | null)[] } | null;
      if (data?.id === id) finish(data.paths?.[0] ?? null);
    };
    const timer = setTimeout(() => finish(null), TIMEOUT_MS);
    bridge.addEventListener("message", onMessage);
    try {
      bridge.postMessageWithAdditionalObjects!({ id }, [file]);
    } catch {
      // Not on the disk, or an old WebView2 without this call.
      finish(null);
    }
  });
}
