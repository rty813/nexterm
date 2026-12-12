import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Bot } from "lucide-react";
import { backend, isTauriRuntime } from "../services/backend";
import type { AgentStatus } from "../utils/agentStatus";
import { agentDisplayName } from "../utils/agentStatus";
import { contextPct, type Conversation, type HistorySource } from "../utils/agentHistory";

export function Usage({item}: {item: Conversation}) {
  const {t} = useTranslation();
  const percent = contextPct(item);
  return <span className="hub-usage">
    {item.model && <b>{item.model}</b>}
    {item.effort && <span>{item.effort}</span>}
    {item.used != null && <span title={`${item.used.toLocaleString()} / ${item.window?.toLocaleString() ?? "?"}`}>
      {t("hub.usage")} {percent != null ? <><progress max={100} value={percent} /> {percent}%</> : item.used.toLocaleString()}
    </span>}
    {item.input != null && <span>{t("hub.in")} {item.input.toLocaleString()}</span>}
    {item.output != null && <span>{t("hub.out")} {item.output.toLocaleString()}</span>}
    {item.speed != null && <span>{Number(item.speed).toFixed(1)} tok/s</span>}
    {item.quota && <span>{t("hub.quota")} {item.quota}</span>}
  </span>;
}

export const AgentStatusBar: React.FC<{status: AgentStatus; source?: HistorySource; open: () => void}> = ({status,source,open}) => {
  const {t} = useTranslation();
  const {sessionId, app, state} = status;
  const target = source?.target;
  const [record, setRecord] = useState<{target:string; item:Conversation}>();
  useEffect(() => {
    if (!target || !sessionId || !isTauriRuntime()) return;
    let alive = true;
    let timer: number;
    const update = async () => {
      try {
        const page = await backend.agentHistory<{sessions:Conversation[]}>(target, {op:"list", q:sessionId, limit:10});
        const item = page.sessions.find(s => s.id === sessionId && s.app === app);
        if (alive) setRecord(item ? {item, target} : undefined);
      } catch { /* the shell may have disconnected */ }
      if (alive && state === "working") timer = window.setTimeout(update, target === "local" ? 6000 : 20000);
    };
    timer = window.setTimeout(update, 700);
    return () => { alive = false; window.clearTimeout(timer); };
  }, [sessionId, target, app, state]);
  const item = record && record.target === target && record.item.id === sessionId && record.item.app === app ? record.item : undefined;
  return <button type="button" className="agent-bar" onClick={open} title={sessionId ? item?.title || t("hub.noData") : t("hub.noId")}>
    <Bot size={14} /><b>{agentDisplayName(app)}</b><span className={`hub-state is-${state}`}>{t("agent.state."+state)}</span>
    {item && <Usage item={item}/>}
  </button>;
};
