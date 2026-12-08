// File types of the file explorer (icon, colour and the "Type" column), by name.

export type FileKind =
  | "folder"
  | "image"
  | "video"
  | "audio"
  | "archive"
  | "code"
  | "text"
  | "json"
  | "sheet"
  | "pdf"
  | "doc"
  | "exec"
  | "key"
  | "config"
  | "file";

const BY_EXT: Record<string, FileKind> = {};
const add = (kind: FileKind, exts: string) => exts.split(" ").forEach((e) => (BY_EXT[e] = kind));
add("image", "png jpg jpeg gif bmp webp svg ico tif tiff heic avif psd");
add("video", "mp4 mkv mov avi wmv flv webm m4v ts mpg mpeg 3gp");
add("audio", "mp3 wav flac aac ogg m4a wma opus mid midi");
add("archive", "zip rar 7z tar gz tgz bz2 xz zst lz lzma tbz2 txz cab iso dmg jar war apk deb rpm whl");
add(
  "code",
  "js mjs cjs ts tsx jsx py rb go rs java kt kts c h cc cpp hpp cs php swift m scala lua pl r dart vue svelte html htm css scss less sql sh bash zsh fish ps1 bat cmd vbs asm s"
);
add("text", "txt log md markdown rst nfo out err csv tsv");
add("json", "json jsonc json5 geojson ipynb xml yaml yml toml");
add("sheet", "xls xlsx ods numbers");
add("pdf", "pdf");
add("doc", "doc docx odt rtf ppt pptx odp pages key epub");
add("exec", "exe msi dll so dylib bin run appimage elf o a lib sys out");
add("key", "pem crt cer key pub p12 pfx der csr gpg asc keystore jks");
add("config", "conf cfg ini env properties service socket timer plist reg");

// Names without (or regardless of) an extension.
const BY_NAME: Record<string, FileKind> = {
  dockerfile: "code",
  makefile: "code",
  cmakelists: "code",
  "cmakelists.txt": "code",
  ".bashrc": "config",
  ".zshrc": "config",
  ".profile": "config",
  ".bash_profile": "config",
  ".gitignore": "config",
  ".gitconfig": "config",
  ".env": "config",
  authorized_keys: "key",
  known_hosts: "key",
  id_rsa: "key",
  id_ed25519: "key",
  id_ecdsa: "key",
  readme: "text",
  license: "text",
};

export function extOf(name: string): string {
  const dot = name.lastIndexOf(".");
  return dot > 0 ? name.slice(dot + 1).toLowerCase() : "";
}

export function fileKind(name: string, dir: boolean): FileKind {
  if (dir) return "folder";
  const lower = name.toLowerCase();
  return BY_NAME[lower] ?? BY_EXT[extOf(lower)] ?? "file";
}

/** Text of the "Type" column: "Folder", "PNG", "File" (translated by the caller for the first and last). */
export function typeLabel(name: string, dir: boolean, link: boolean): { key: "folder" | "link" | "file" | null; ext: string } {
  if (dir) return { key: link ? "link" : "folder", ext: "" };
  const ext = extOf(name);
  if (link) return { key: "link", ext: "" };
  return ext ? { key: null, ext: ext.toUpperCase() } : { key: "file", ext: "" };
}
