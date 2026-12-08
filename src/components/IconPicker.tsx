import React, { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { RotateCcw, Shapes, X } from "lucide-react";
import { QUICK_ICON_COLORS, QUICK_ICON_SHAPES, parseQuickIcon } from "../utils/quickCommands";
import { QuickIcon } from "./QuickIcon";

interface IconPickerPanelProps {
  /** "<shape>-<color>", or none for the default icon. */
  value?: string;
  /** A color or shape was picked; undefined: back to the default icon. */
  onChange: (icon: string | undefined) => void;
  /** A shape was picked or the icon reset (the picker can close). */
  onDone?: () => void;
}

/** Colors, then shapes in that color, and "default icon" (quick command icons). */
export const IconPickerPanel: React.FC<IconPickerPanelProps> = ({ value, onChange, onDone }) => {
  const { t } = useTranslation();
  const current = value ? parseQuickIcon(value) : null;
  const [color, setColor] = useState(current?.color ?? "dodgerblue");
  return (
    <div className="icon-picker">
      <div className="qm-icon-colors">
        {QUICK_ICON_COLORS.map((c) => (
          <button
            key={c}
            type="button"
            className={`qm-color ${color === c ? "on" : ""}`}
            style={{ background: c }}
            title={c}
            onClick={() => {
              setColor(c);
              if (current) onChange(`${current.shape}-${c}`);
            }}
          />
        ))}
      </div>
      <div className="qm-icon-grid">
        {QUICK_ICON_SHAPES.map((shape) => (
          <button
            key={shape}
            type="button"
            className={`qm-shape ${current?.shape === shape ? "on" : ""}`}
            title={shape}
            onClick={() => {
              onChange(`${shape}-${color}`);
              onDone?.();
            }}
          >
            <QuickIcon icon={`${shape}-${color}`} size={16} />
          </button>
        ))}
      </div>
      <button
        type="button"
        className="btn-ghost btn-sm icon-picker-reset"
        disabled={!value}
        onClick={() => {
          onChange(undefined);
          onDone?.();
        }}
      >
        <RotateCcw size={12} /> {t("iconPicker.reset")}
      </button>
    </div>
  );
};

interface IconPickerDialogProps {
  title: string;
  value?: string;
  onPick: (icon: string | undefined) => void;
  onClose: () => void;
}

/** "Change icon" of a session or folder in the sidebar: each pick is applied right away. */
export const IconPickerDialog: React.FC<IconPickerDialogProps> = ({ title, value, onPick, onClose }) => {
  const { t } = useTranslation();
  const [icon, setIcon] = useState(value);
  return (
    <div className="modal-backdrop" onMouseDown={onClose}>
      <div
        className="modal-panel icon-picker-panel"
        role="dialog"
        aria-modal="true"
        aria-labelledby="icon-picker-title"
        tabIndex={-1}
        ref={(el) => el?.focus()}
        onMouseDown={(e) => e.stopPropagation()}
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            e.preventDefault();
            onClose();
          }
        }}
      >
        <div className="modal-header">
          <h3 id="icon-picker-title">
            <Shapes size={15} /> {title}
          </h3>
          <button type="button" className="icon-btn" onClick={onClose} title={t("sessionModal.cancel")}>
            <X size={16} />
          </button>
        </div>
        <IconPickerPanel
          value={icon}
          onChange={(next) => {
            setIcon(next);
            onPick(next);
          }}
          onDone={onClose}
        />
      </div>
    </div>
  );
};

interface IconPickerButtonProps {
  value?: string;
  onChange: (icon: string | undefined) => void;
  /** Shown while no icon is set (the protocol mark). */
  fallback: React.ReactNode;
}

/** A field-sized button showing the icon, with the picker in a popover (session form). */
export const IconPickerButton: React.FC<IconPickerButtonProps> = ({ value, onChange, fallback }) => {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const wrapRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (!wrapRef.current?.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [open]);
  return (
    <div
      className="icon-picker-wrap"
      ref={wrapRef}
      onKeyDown={(e) => {
        if (open && e.key === "Escape") {
          // Close the popover, not the dialog.
          e.preventDefault();
          e.stopPropagation();
          setOpen(false);
        }
      }}
    >
      <button
        type="button"
        className={`qm-icon-btn ${open ? "open" : ""}`}
        title={t("iconPicker.title")}
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        {value ? <QuickIcon icon={value} size={15} /> : fallback}
      </button>
      {open && (
        <div className="qm-icon-pop icon-picker-pop">
          <IconPickerPanel value={value} onChange={onChange} onDone={() => setOpen(false)} />
        </div>
      )}
    </div>
  );
};
