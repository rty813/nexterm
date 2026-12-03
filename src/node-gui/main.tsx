import React from "react";
import ReactDOM from "react-dom/client";
import "./i18n";
import { App } from "./App";
import "./node-gui.css";

// Keep WebView2's browser menu (Back / Refresh / Print ...) out of the app; text fields keep theirs.
window.addEventListener("contextmenu", (e) => {
  const el = e.target;
  if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) return;
  e.preventDefault();
});

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
