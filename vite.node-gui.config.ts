import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Frontend of the separate node program (src-tauri/crates/nexterm-node-gui): its own page
// (node-gui.html -> src/node-gui/), output and dev port, so the main app's build is untouched.
//   npm run node-gui:dev     dev server on 1430 (used by `tauri dev` of the node program)
//   npm run node-gui:build   type check + build into dist-node-gui/
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  build: {
    outDir: "dist-node-gui",
    emptyOutDir: true,
    rollupOptions: { input: "node-gui.html" },
  },
  server: {
    port: 1430,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**", "**/relay/**"] },
  },
});
