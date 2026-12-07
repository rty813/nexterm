import React, { useState } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { ChevronRight, Waypoints, X } from "lucide-react";
import { backend } from "../services/backend";
import { isWaitingForOwner, nodeStore, useNodeStore } from "../services/nodes";
import type { NodeConnected } from "../types/domain";
import { formatNodeId, parseNodeAddress, parseNodeId, passwordKind, stripNodeErrorCode } from "../utils/nodes";

interface Props {
  /** Prefilled (and fixed) node ID: a pane or a saved node asks for this node's password. */
  nodeId?: string;
  /** Why the password is asked for (e.g. the node no longer trusts this computer). */
  reason?: string;
  /** The remote access relay (`settings.remote.relayUrl`): what an empty node relay means. */
  defaultRelay: string;
  /** Relay saved for this node, if any. */
  nodeRelay?: string;
  /** Waiting tabs reconnect after this dialog (shown as a hint). */
  retryPanes?: boolean;
  onClose: (connected: NodeConnected | null) => void;
}

/**
 * Log in to a remote node with its password; the node is saved on success and can be renamed.
 * Instead of the 10-digit ID a LAN address (`192.168.1.20`, `my-pc:7590`) can be entered.
 */
export const NodeConnectDialog: React.FC<Props> = ({ nodeId, reason, defaultRelay, nodeRelay, retryPanes, onClose }) => {
  const { t } = useTranslation();
  const [idInput, setIdInput] = useState(nodeId ? formatNodeId(nodeId) : "");
  const [password, setPassword] = useState("");
  const [trust, setTrust] = useState(true);
  const [advanced, setAdvanced] = useState(Boolean(nodeRelay && nodeRelay !== defaultRelay));
  const [relay, setRelay] = useState(nodeRelay || defaultRelay);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(reason ? stripNodeErrorCode(reason) : "");
  const [connected, setConnected] = useState<NodeConnected | null>(null);
  const [name, setName] = useState("");

  const id = parseNodeId(idInput);
  const address = id ? null : parseNodeAddress(idInput);
  const invalidTarget = idInput.trim().length > 0 && !id && !address;
  const kind = password ? passwordKind(password) : null;
  const { status } = useNodeStore();
  // Without an ID in the field (an address) the reply's ID is unknown here: any waiting node counts.
  const waiting =
    busy &&
    (id ? isWaitingForOwner(status[id]) : Object.values(status).some((s) => isWaitingForOwner(s)));
  const canSubmit = Boolean((id || address) && kind && !busy);

  const submit = async () => {
    if ((!id && !address) || !kind || busy) return;
    setBusy(true);
    setError("");
    try {
      // Only an address that differs from the remote access relay is saved with the node;
      // pass "" when clearing a previously saved custom relay back to the default.
      const r = relay.trim();
      const explicit = r && r !== defaultRelay.trim() ? r : nodeRelay ? "" : undefined;
      // An address in the ID field is the target itself; the backend saves it with the node.
      // A node ID uses the saved LAN address (edited on the node card), then the relay.
      const res = await backend.nodeConnect(id ?? address!, password, trust, explicit);
      nodeStore.upsert(res.node, res.status);
      setConnected(res);
      setName(res.node.name);
      setPassword("");
    } catch (e) {
      setError(stripNodeErrorCode(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const finish = async () => {
    if (!connected) return onClose(null);
    const next = name.trim();
    if (next && next !== connected.node.name) {
      try {
        await nodeStore.rename(connected.node.id, next);
      } catch (e) {
        setError(String(e));
        return;
      }
    }
    onClose(connected);
  };

  const close = () => (connected ? void finish() : onClose(null));

  return createPortal(
    <div
      className="modal-backdrop"
      onMouseDown={(e) => {
        e.stopPropagation();
        if (e.target === e.currentTarget && !busy) close();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        // The form dialogs underneath close on a window-level Escape unless it was handled.
        e.preventDefault();
        e.stopPropagation();
        if (!busy) close();
      }}
    >
      <div className="modal-panel node-connect-panel" role="dialog" aria-modal="true" aria-labelledby="node-connect-title">
        <div className="modal-header">
          <h3 id="node-connect-title">
            <Waypoints size={15} /> {nodeId ? t("nodes.dialog.titleFor", { id: formatNodeId(nodeId) }) : t("nodes.dialog.title")}
          </h3>
          <button type="button" className="icon-btn" onClick={close} disabled={busy} title={t("nodes.dialog.cancel")}>
            <X size={16} />
          </button>
        </div>

        {connected ? (
          <form
            className="modal-body"
            onSubmit={(e) => {
              e.preventDefault();
              e.stopPropagation();
              void finish();
            }}
          >
            <div className="xserver-status on">
              <Waypoints size={16} />
              <div>
                <b>{t("nodes.dialog.done", { name: connected.node.name || formatNodeId(connected.node.id) })}</b>
                <div className="adv-hint mono">{formatNodeId(connected.node.id)}</div>
              </div>
            </div>
            {connected.trustError && <div className="lock-err">{t("nodes.dialog.trustFailed", { error: connected.trustError })}</div>}
            <label className="field">
              <span>{t("nodes.dialog.name")}</span>
              <input className="text-input" autoFocus value={name} onChange={(e) => setName(e.target.value)} />
            </label>
            {retryPanes && <p className="adv-hint">{t("nodes.dialog.retryPanes")}</p>}
            {error && <div className="lock-err">{error}</div>}
            <div className="modal-footer">
              <button type="submit" className="btn-primary">
                {t("nodes.dialog.close")}
              </button>
            </div>
          </form>
        ) : (
          <form
            className="modal-body"
            onSubmit={(e) => {
              e.preventDefault();
              e.stopPropagation();
              void submit();
            }}
          >
            <label className="field">
              <span>{t("nodes.dialog.id")}</span>
              <input
                className="text-input mono node-id-input"
                placeholder={t("nodes.dialog.idOrAddress")}
                autoFocus={!nodeId}
                readOnly={Boolean(nodeId)}
                value={idInput}
                onChange={(e) => setIdInput(e.target.value)}
                onBlur={() => {
                  const typed = parseNodeId(idInput);
                  if (typed) setIdInput(formatNodeId(typed));
                }}
              />
              {invalidTarget && <span className="lock-err">{t("nodes.dialog.invalidTarget")}</span>}
            </label>
            <label className="field">
              <span>
                {t("nodes.dialog.password")}
                {kind && <em className="node-pw-kind"> · {t(kind === "oneTime" ? "nodes.dialog.kindOneTime" : "nodes.dialog.kindPermanent")}</em>}
              </span>
              <input
                className="text-input"
                type="password"
                autoComplete="off"
                autoFocus={Boolean(nodeId)}
                placeholder={t("nodes.dialog.passwordPh")}
                value={password}
                onChange={(e) => setPassword(e.target.value)}
              />
              {password && !kind && <span className="adv-hint">{t("nodes.dialog.kindInvalid")}</span>}
            </label>
            <div>
              <label className="checkbox-row">
                <input type="checkbox" checked={trust} onChange={(e) => setTrust(e.target.checked)} />
                <span>{t("nodes.dialog.trust")}</span>
              </label>
              <p className="adv-hint">{t("nodes.dialog.trustHint")}</p>
            </div>

            <button type="button" className={`node-adv-toggle ${advanced ? "open" : ""}`} onClick={() => setAdvanced((v) => !v)} aria-expanded={advanced}>
              <ChevronRight size={13} /> {t("nodes.dialog.advanced")}
            </button>
            {advanced && (
              <div className="node-adv">
                <label className="field">
                  <span>{t("nodes.dialog.relayUrl")}</span>
                  <input
                    className="text-input mono"
                    placeholder={t("nodes.dialog.relayUrlPh")}
                    value={relay}
                    onChange={(e) => setRelay(e.target.value)}
                  />
                </label>
              </div>
            )}

            {waiting && <div className="node-waiting">{t("nodes.dialog.waitingOwner")}</div>}
            {error && <div className="lock-err node-error">{error}</div>}

            <div className="modal-footer">
              <button type="button" className="btn-secondary" onClick={close} disabled={busy}>
                {t("nodes.dialog.cancel")}
              </button>
              <button type="submit" className="btn-primary" disabled={!canSubmit}>
                {busy ? t(waiting ? "nodes.dialog.waiting" : "nodes.dialog.connecting") : t("nodes.dialog.submit")}
              </button>
            </div>
          </form>
        )}
      </div>
    </div>,
    document.body,
  );
};
