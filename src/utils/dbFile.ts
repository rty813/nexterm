/** Where a file-backed editor saves: the file it already has open, otherwise a path picked by the Save dialog. */
export async function savePath(current: string | null | undefined, pick: () => Promise<string | null>): Promise<string | null> {
  return current || (await pick());
}

/** The last segment of a Windows or POSIX path. */
export function fileName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}
