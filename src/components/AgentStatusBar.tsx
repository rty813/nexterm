
import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Bot, RefreshCw } from "lucide-react";
import { backend, isTauriRuntime } from "../services/backend";
import type { AgentStatus } from "../utils/agentStatus";
import { agentDisplayName } from "../utils/agentStatus";
import { contextPct, type AgentApp, type Conversation, type HistorySource } from "../utils/agentHistory";
import { hasUsage } from "../utils/agentUsage";

export function Usage({item, percent:screenPercent}: {item: Conversation; percent?:number}) {
  const {t} = useTranslation();
  const percent = screenPercent ?? contextPct(item);
  return <span className="hub-usage">
    {item.model && <b>{item.model}</b>}
    {item.effort && <span>{item.effort}</span>}
    {(item.used != null || percent != null) && <span title={item.used == null ? undefined : item.used.toLocaleString()+" / "+(item.window?.toLocaleString() ?? "?")}>
      {t("hub.usage")} {percent != null ? <><progress max={100} value={Math.min(100,percent)} /> {percent}%</> : item.used!.toLocaleString()}
    </span>}
    {item.input != null && <span>{t("hub.in")} {item.input.toLocaleString()}</span>}
    {item.output != null && <span>{t("hub.out")} {item.output.toLocaleString()}</span>}
    {item.speed != null && <span>{Number(item.speed).toFixed(1)} tok/s</span>}
    {item.quota && <span>{t("hub.quota")} {item.quota}</span>}
  </span>;
}

type Props = {paneId:string; status:AgentStatus; source?:HistorySource; open:(status:AgentStatus)=>void};
export const AgentStatusBar: React.FC<Props> = ({status,source,open}) => {
  const {t} = useTranslation();
  const {sessionId, app, state, footer} = status;
  const target = source?.target;
  const key = JSON.stringify([target,app,sessionId]);
  const [record,setRecord] = useState<{key:string;item?:Conversation;error?:string}>();
  const [retry,setRetry] = useState(0);
  const supported = ["codex","claude","agy","opencode"].includes(app);
  useEffect(() => {
    if (!target || !sessionId || !supported || !isTauriRuntime()) return;
    let alive = true;
    let timer:number;
    const update = async () => {
      try {
        const page = await backend.agentHistory<{sessions:Conversation[]}>(target, {op:"list", app:app as AgentApp, id:sessionId, limit:1});
        const item = page.sessions.find(s=>s.id===sessionId && s.app===app);
        if (alive) setRecord({key,item});
      } catch(e) {
        if (alive) setRecord(prev=>({key,item:prev?.key===key ? prev.item : undefined,error:String(e)}));
      }
      const interval = target==="local" ? 6000 : 15000;
      if (alive) timer = window.setTimeout(update, state==="working" ? interval : interval*2);
    };
    timer = window.setTimeout(update, retry ? 0 : 500);
    return () => { alive = false; window.clearTimeout(timer); };
  }, [key, target, sessionId, app, supported, state, retry]);
  const current = record?.key===key ? record : undefined;
  const item = current?.item;
  const snapshot:Conversation = {
    ...(item ?? {app:app as AgentApp,id:sessionId || "",title:"",cwd:"",updated:0}),
    model:footer?.model || item?.model, effort:footer?.effort || item?.effort,
  };
  const screen = !!footer && (!!footer.model || footer.percent!=null);
  const notice = !sessionId ? "hub.noSession" : current?.error ? "hub.readFailed" : !hasUsage(item) && footer?.percent==null ? "hub.pendingUsage" : undefined;
  const title = current?.error || (!sessionId ? t("hub.noId") : item?.title || t("hub.openLog"));
  return <div className="agent-bar">
    <button type="button" className="agent-bar-open" onClick={()=>open(status)} title={title}>
      <Bot size={14}/><b>{agentDisplayName(app)}</b><span className={"hub-state is-"+state}>{t("agent.state."+state)}</span>
      <span title={screen ? t("hub.screen") : undefined}><Usage item={snapshot} percent={footer?.percent}/></span>
      {notice && <span className={current?.error ? "hub-error" : "hub-meta"}>{t(notice)}</span>}
    </button>
    {sessionId && supported && <button type="button" className="agent-bar-retry" onClick={()=>setRetry(n=>n+1)} title={t("hub.retry")}><RefreshCw size={12}/></button>}
  </div>;
};
