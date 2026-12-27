import React, { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Database } from "lucide-react";
import { prepareDropPaths } from "../services/dropPaths";

/** Dialogs, the lock screen, and views that take files themselves (also beside their own drop areas). */
const NOT_HERE = ".modal-backdrop, .palette-backdrop, .lock-overlay, .sftp-panel, .files-pane, .adb-panel";
/** The part of the window the hint is drawn over. */
const REGIONS = ".split-slot, .group-tabbar-slot, .workspace-empty, [data-dock-panel], .dock-rail, .app-titlebar";

/** Files from outside. An image dragged out of a page also counts as "Files", but comes with HTML. */
const isFileDrag = (e: DragEvent) => {
  const types = e.dataTransfer?.types ?? [];
  return types.includes("Files") && !types.includes("text/html");
};

interface Props {
  onDrop: (files: File[], x: number, y: number) => void;
}

/**
 * Files dropped where nothing else takes them. Listens on the document, after every component:
 * a drag that one of them handled is stopped or already prevented by then. The dragover
 * decides, not the drop, because code editors take a drop without having taken the drag (they
 * insert text files and ignore binary ones, so a database is still ours).
 */
export const FileDropHint: React.FC<Props> = ({ onDrop }) => {
  const { t } = useTranslation();
  const [region, setRegion] = useState<HTMLElement | null>(null);
  const handler = useRef(onDrop);
  handler.current = onDrop;

  useEffect(() => {
    prepareDropPaths();
    let ours = false;
    const leave = () => {
      ours = false;
      setRegion(null);
    };
    // Before every component. If the last dragover did not get through to `over`, one took it.
    const overFirst = (e: DragEvent) => {
      if (!isFileDrag(e)) return;
      if (!ours) setRegion(null);
      ours = false;
    };
    const over = (e: DragEvent) => {
      if (!isFileDrag(e) || !(e.target instanceof Element)) return;
      if (e.defaultPrevented || e.target.closest(NOT_HERE)) return setRegion(null);
      e.preventDefault();
      e.dataTransfer!.dropEffect = "copy";
      ours = true;
      setRegion(e.target.closest<HTMLElement>(REGIONS) ?? document.body);
    };
    const drop = (e: DragEvent) => {
      if (ours && isFileDrag(e)) {
        e.preventDefault();
        // Folders cannot be read; one may be called "x.db".
        const entries = Array.from(e.dataTransfer!.items).map((it) => it.webkitGetAsEntry?.());
        const files = Array.from(e.dataTransfer!.files).filter((_, i) => !entries[i]?.isDirectory);
        if (files.length) handler.current(files, e.clientX, e.clientY);
      }
      leave();
    };
    // Out of the window, cancelled, or into a plugin's frame, which reports nothing here.
    const dragLeave = (e: DragEvent) => {
      if (!e.relatedTarget || e.relatedTarget instanceof HTMLIFrameElement) leave();
    };
    const dropFirst = () => setRegion(null);
    window.addEventListener("dragover", overFirst, true);
    window.addEventListener("drop", dropFirst, true);
    document.addEventListener("dragover", over);
    document.addEventListener("drop", drop);
    document.addEventListener("dragleave", dragLeave);
    return () => {
      window.removeEventListener("dragover", overFirst, true);
      window.removeEventListener("drop", dropFirst, true);
      document.removeEventListener("dragover", over);
      document.removeEventListener("drop", drop);
      document.removeEventListener("dragleave", dragLeave);
    };
  }, []);

  if (!region) return null;
  const { left, top, width, height } = region.getBoundingClientRect();
  const small = height < 130 || width < 200;
  return (
    <div className={`file-drop-hint${small ? " small" : ""}`} style={{ left, top, width, height }}>
      <div className="pane-drop-overlay">
        <div className="pane-drop-card">
          <Database size={small ? 14 : 22} />
          <strong>{t("fileDrop.title")}</strong>
        </div>
      </div>
    </div>
  );
};
