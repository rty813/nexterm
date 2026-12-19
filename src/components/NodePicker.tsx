import React, { useState } from "react";
import { useTranslation } from "react-i18next";
import type { ProtocolType } from "../types/domain";
import { useNodeStore } from "../services/nodes";
import { formatNodeId, parseDesktopNode, parseNodeId, protocolUsesNode } from "../utils/nodes";

interface Props {
  protocol: ProtocolType;
  /** The database engine (SQLite is a local file). */
  dbEngine?: string;
  /** The session's node ID or RDP direct IP address, or null for this computer. */
  value: string | null;
  onChange: (node: string | null) => void;
  /** Why no node can be picked now (another route is chosen, e.g. a via session). */
  disabledReason?: string;
  /** A node is the target itself, so there is no "this computer" option. */
  required?: boolean;
}

const LOCAL = "";
const ENTER = "__enter__";

/** "Via": this computer, a saved node, or a typed node target. */
export const NodePicker: React.FC<Props> = ({ protocol, dbEngine, value, onChange, disabledReason, required }) => {
  const { t } = useTranslation();
  const { nodes, status } = useNodeStore();
  const supported = protocolUsesNode(protocol, dbEngine);
  const label = t(required ? "nodes.desktop.node" : protocol === "api" ? "api.session.node" : "nodes.via");
  const saved = Boolean(value && nodes.some((n) => n.id === value));
  const direct = protocol === "rdp";
  const [touched, setTouched] = useState(false);
  const [typing, setTyping] = useState(Boolean(value && !saved));
  const [typed, setTyped] = useState(value && !saved ? formatNodeId(value) : "");

  if (!supported || disabledReason) {
    // A node saved on a session whose protocol changed is dropped on save (see SessionModal).
    const why = disabledReason ?? t("nodes.viaUnsupported");
    return (
      <label className="field">
        <span>{label}</span>
        <select className="text-input" disabled value={LOCAL} title={why}>
          <option value={LOCAL}>{t("nodes.viaLocal")}</option>
        </select>
        {!disabledReason && <span className="adv-hint">{why}</span>}
      </label>
    );
  }

  const selectValue = typing ? ENTER : value ?? LOCAL;
  const parse = direct ? parseDesktopNode : parseNodeId;
  const invalid = !parse(typed);
  const invalidMessage = t(direct ? "nodes.viaInvalidIp" : "nodes.viaInvalid");

  return (
    <div className="field node-picker">
      <span>{label}</span>
      <div className="node-picker-row">
        <select
          className="text-input"
          aria-label={label}
          required={required}
          value={selectValue}
          onChange={(e) => {
            const v = e.target.value;
            setTouched(false);
            if (v === ENTER) {
              setTyping(true);
              setTyped("");
              onChange(null);
            } else {
              setTyping(false);
              onChange(v || null);
            }
          }}
        >
          <option value={LOCAL} disabled={required}>{t(required ? "nodes.desktop.pick" : "nodes.viaLocal")}</option>
          {nodes.map((n) => {
            const online = status[n.id]?.online ?? n.online;
            return (
              <option key={n.id} value={n.id}>
                {`${online ? "● " : "○ "}${n.name || formatNodeId(n.id)} (${formatNodeId(n.id)})`}
              </option>
            );
          })}
          {value && !saved && !typing && <option value={value}>{t("nodes.viaUnsaved", { id: formatNodeId(value) })}</option>}
          <option value={ENTER}>{t(direct ? "nodes.viaEnterIp" : "nodes.viaEnter")}</option>
        </select>
        {typing && (
          <input
            className="text-input mono node-id-input"
            inputMode={direct ? "text" : "numeric"}
            autoComplete="off"
            spellCheck={false}
            aria-label={t(direct ? "nodes.viaEnterIp" : "nodes.viaEnter")}
            required
            ref={(el) => el?.setCustomValidity(invalid ? invalidMessage : "")}
            aria-invalid={touched && invalid}
            placeholder={direct ? t("nodes.dialog.idOrAddress") : "123 456 7890"}
            autoFocus
            value={typed}
            onChange={(e) => {
              const next = e.target.value;
              setTyped(next);
              onChange(parse(next));
            }}
            onBlur={() => {
              setTouched(true);
              const target = parse(typed);
              if (target) setTyped(formatNodeId(target));
            }}
          />
        )}
      </div>
      {typing && touched && invalid && <span className="lock-err">{invalidMessage}</span>}
    </div>
  );
};
