import { useTranslation } from "react-i18next";
import { useNodeStore } from "../services/nodes";
import { nodeColor, nodeInitial, nodeLabel } from "../utils/nodes";

/**
 * A session's remote node as a small colored letter on the corner of its protocol icon (tabs,
 * session sidebar, session manager). The parent is `position: relative`; the full name is in the
 * tooltip. `corner="top"` where the bottom corner already shows something (the open dot).
 */
export function NodeMark({ node, corner = "bottom" }: { node: string; corner?: "top" | "bottom" }) {
  const { t } = useTranslation();
  const { nodes, status } = useNodeStore();
  const label = nodeLabel(node, nodes);
  const online = Boolean(status[node]?.online);
  return (
    <span
      className={`node-mark c${nodeColor(node)} ${corner} ${online ? "" : "off"}`}
      title={`${t("nodes.tabVia", { name: label })}${online ? "" : ` · ${t("nodes.offline")}`}`}
    >
      {nodeInitial(label)}
    </span>
  );
}
