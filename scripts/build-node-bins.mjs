// Builds the two remote node programs (release) and puts them where `tauri build` takes sidecars
// from (`src-tauri/binaries/<name>-<target triple>.exe`, see src-tauri/tauri.bundle.json): the
// installers then install nexterm-node.exe and nexterm-node-gui.exe next to nexterm.exe.
// Run by `npm run tauri:build` before `tauri build`.
import { execSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const run = (cmd) => execSync(cmd, { cwd: root, stdio: "inherit" });

const triple = execSync("rustc -vV", { encoding: "utf8" }).match(/^host: (\S+)$/m)[1];
const target = process.env.CARGO_TARGET_DIR ? resolve(process.env.CARGO_TARGET_DIR) : join(root, "src-tauri", "target");

run("npm run node-gui:release");
run("cargo build --release --manifest-path src-tauri/Cargo.toml -p nexterm-node");

const out = join(root, "src-tauri", "binaries");
const ext = process.platform === "win32" ? ".exe" : "";
mkdirSync(out, { recursive: true });
for (const name of ["nexterm-node", "nexterm-node-gui"]) {
  copyFileSync(join(target, "release", `${name}${ext}`), join(out, `${name}-${triple}${ext}`));
  console.log(`sidecar: binaries/${name}-${triple}${ext}`);
}
