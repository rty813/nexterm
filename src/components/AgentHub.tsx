import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import Markdown from "react-markdown";
import gfm from "remark-gfm";
import { Archive, ArchiveRestore, ArrowLeft, ArrowRight, Bot, Columns2, Copy, Folder, GitFork, ListFilter, RefreshCw, Search, Star, Terminal, X } from "lucide-react";
import { backend, isTauriRuntime } from "../services/backend";
import type { TerminalLeafNode } from "../types/domain";
import { agentDisplayName, type AgentStatus } from "../utils/agentStatus";
import { findOpenPane, historyKey, orderedTasks, taskOrder, projectOf, resumeCommand, type Conversation, type HistoryMessage, type HistorySource } from "../utils/agentHistory";
import type {OtherTask} from "../hooks/useAgentTasks";
import { tabTitle } from "../utils/layout";
import { Usage } from "./AgentStatusBar";

type Mark = {star?:boolean; archive?:boolean};
type Marks = Record<string, Mark>;
const storageKey = "nexterm.agent.marks.v1";
const loadMarks = ():Marks => {
  try { return JSON.parse(localStorage.getItem(storageKey) || "{}") || {}; } catch { return {}; }
};
const stamp = (ms: number) => new Date(ms).toLocaleString(undefined, {month:"short", day:"numeric", hour:"2-digit", minute:"2-digit"});
function useDelay(value: string) {
  const [v, set] = useState(value);
  useEffect(() => {
    const timer = window.setTimeout(() => set(value.trim()), 350);
    return () => window.clearTimeout(timer);
  }, [value]);
  return v;
}

function Message({message:m}: {message:HistoryMessage}) {
  const {t} = useTranslation();
  const name = m.name || t("hub."+m.role);
  if (m.role === "tool" || m.role === "result" || m.role === "diff") {
    return <details className="hub-tool">
      <summary>{name} <span>{m.text.slice(0, 110).split("\n")[0]}</span></summary>
      <pre>{m.role === "diff" ? m.text.split("\n").map((s,i) =>
        <span key={i} className={s.startsWith("+") ? "is-add" : s.startsWith("-") ? "is-delete" : ""}>{s}{"\n"}</span>) : m.text}</pre>
    </details>;
  }
  return <article className={"hub-msg is-"+m.role}>
    <strong>{name}</strong>{!!m.time && <time>{stamp(m.time)}</time>}
    {/* Saved transcripts are untrusted: never load remote images or activate links. */}
    {m.role === "assistant" ? <Markdown remarkPlugins={[gfm]} skipHtml components={{
      a: ({children}) => <span className="hub-link">{children}</span>, img: ({alt}) => <span>{alt}</span>,
    }}>{m.text}</Markdown> : <div className="hub-plain">{m.text}</div>}
  </article>;
}

type Mode = "resume"|"split"|"fork";
type Props = {
  sources:HistorySource[];
  leaves:TerminalLeafNode[];
  states:Record<string,AgentStatus>;
  initial:string;
  initialTasks:boolean;
  current?:AgentStatus;
  peers:OtherTask[];
  jump:(paneId:string)=>void;
  launch:(item:Conversation, source:HistorySource, mode:Mode)=>void;
  close:()=>void;
};

function Reader({source, item, active, running, launch, refresh}:{
  source:HistorySource; item:Conversation; active:boolean; running:boolean; launch:(mode:Mode)=>void; refresh:number;
}) {
  const {t} = useTranslation();
  const [query, setQuery] = useState("");
  const q = useDelay(query);
  const [cursors, setCursors] = useState([0]);
  const offset = cursors[cursors.length - 1];
  const [rows, setRows] = useState<HistoryMessage[]>([]);
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState("");
  const [copied, setCopied] = useState(false);
  const scroll = useRef<HTMLDivElement>(null);
  const limit = source.target === "local" ? 35 : 12;
  const {app, id} = item;
  const cmd = resumeCommand(item, false);
  useEffect(() => {
    let alive = true;
    let timer:number;
    const read = async (first:boolean) => {
      if (first) setBusy(true);
      try {
        const data = await backend.agentHistory<{messages:HistoryMessage[]; more:boolean}>(source.target,{op:"messages",app,id,q,offset,limit});
        if (!alive) return;
        const el = scroll.current;
        const bottom = !el || el.scrollHeight - el.clientHeight - el.scrollTop < 48;
        setError("");
        setMore(data.more);
        setRows(data.messages);
        if (first || bottom) requestAnimationFrame(() => {
          if (alive && scroll.current) scroll.current.scrollTop = offset || q ? 0 : scroll.current.scrollHeight;
        });
      } catch(e) { if (alive) setError(String(e)); }
      finally { if (alive) setBusy(false); }
      if (alive && running && !offset && !q) timer = window.setTimeout(() => void read(false), source.target === "local" ? 5000 : 16000);
    };
    void read(true);
    return () => { alive = false; window.clearTimeout(timer); };
  }, [app,id,source.target,offset,limit,q,refresh,running]);
  return <section className="hub-reader">
    <header>
      <div className="hub-line">
        <b title={item.title}>{item.title}</b>
        <button className="icon-btn" disabled={!cmd} title={copied ? t("hub.copied") : t("hub.copy")}
          onClick={() => {if (cmd) void backend.writeClipboard(cmd).then(()=>setCopied(true));}}>{copied ? "✓" : <Copy size={14}/>}</button>
      </div>
      <div className="hub-meta" title={id}>{agentDisplayName(app)} · {item.cwd || t("hub.noDir")} {item.branch && " · " + item.branch}</div>
      <Usage item={item}/>
      <div className="hub-line">
        <input type="search" className="text-input" value={query} placeholder={t("hub.filter")} onChange={e=>{setCursors([0]);setQuery(e.target.value);}}/>
        <button className="hub-btn" disabled={busy || !more || !rows.length} onClick={()=>setCursors([...cursors,offset+rows.length])}><ArrowLeft size={13}/>{t("hub.older")}</button>
        <button className="hub-btn" disabled={busy || !offset} onClick={()=>setCursors(cursors.slice(0,-1))}>{t("hub.newer")}<ArrowRight size={13}/></button>
      </div>
    </header>
    <div className="hub-transcript" ref={scroll}>
      {busy ? <p>{t("hub.loading")}</p> : error ? <p className="hub-error">{error}</p> :
        !rows.length ? <p>{t(q ? "hub.empty":"hub.unavailable")}</p> :
        rows.map((m,i)=><Message key={i+"-"+offset+"-"+q} message={m}/>)}
    </div>
    <footer className="hub-line">
      <span className="hub-meta" title={id}>{id}</span>
      {resumeCommand(item,true) && <button className="hub-btn" onClick={()=>launch("fork")}><GitFork size={14}/>{t("hub.fork")}</button>}
      {!active && <button className="hub-btn" disabled={!cmd} onClick={()=>launch("split")}><Columns2 size={14}/>{t("hub.split")}</button>}
      <button className="hub-btn primary" disabled={!active && !cmd} onClick={()=>launch("resume")}><Terminal size={14}/>{t(active?"hub.jump":"hub.resume")}</button>
    </footer>
  </section>;
}

export default function AgentHub({sources, leaves, states, initial, initialTasks, current, peers, launch, jump, close}:Props) {
  const {t} = useTranslation();
  const [tasks, setTasks] = useState(initialTasks);
  const [sourceKey, setSource] = useState(initial);
  const source = sources.find(s => s.key === sourceKey);
  const target = source?.target;
  const [query, setQuery] = useState(current?.sessionId || "");
  const q = useDelay(query);
  const [full, setFull] = useState(false);
  const [group, setGroup] = useState(true);
  const [filter, setFilter] = useState<"all"|"stars"|"archive">("all");
  const [marks, setMarks] = useState<Marks>(loadMarks);
  const [selection, select] = useState(() => current?.sessionId ? JSON.stringify([initial,current.app,current.sessionId]) : "");
  const [rows, setRows] = useState<Conversation[]>([]);
  const [total, setTotal] = useState(0);
  const [page, setPage] = useState(0);
  const [nextOffset, setNextOffset] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [refresh, setRefresh] = useState(0);
  const [now, setNow] = useState(Date.now);
  const list = [...orderedTasks(leaves,states).map(({leaf,status})=>({paneId:leaf.paneId,title:tabTitle(leaf),status})),...peers]
    .sort((a,b)=>taskOrder(a.status,b.status));
  const limit = 60;
  const panel = useRef<HTMLDivElement>(null);
  useEffect(() => {
    panel.current?.focus();
    const onStorage = () => setMarks(loadMarks());
    window.addEventListener("storage",onStorage);
    return () => window.removeEventListener("storage",onStorage);
  },[]);
  useEffect(() => {
    if (!tasks) return;
    const id = window.setInterval(()=>setNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  },[tasks]);
  useEffect(() => {
    if (tasks || !target) return;
    let alive = true;
    setBusy(true); setError("");
    if (!page) {setRows([]);setTotal(0);}
    if (!isTauriRuntime()) {setBusy(false); setError(t("hub.browser"));return;}
    void backend.agentHistory<{sessions:Conversation[];total:number}>(target, {op:"list", q,fullText:full,offset:page,limit})
      .then(data=>{
        if (!alive) return;
        setTotal(data.total);
        setNextOffset(page+data.sessions.length);
        setRows(old=>{
          const next = page ? [...old,...data.sessions] : data.sessions;
          return Array.from(new Map(next.map(row=>[row.app+":"+row.id,row])).values());
        });
      }).catch(e=>{if(alive)setError(String(e));}).finally(()=>{if(alive)setBusy(false);});
    return () => {alive=false;};
  },[tasks,target,q,full,page,refresh,t]);
  const mark = (key:string, field:keyof Mark) => {
    const next = loadMarks();
    next[key] = {...next[key], [field]:!next[key]?.[field]};
    if (!next[key].archive && !next[key].star) delete next[key];
    localStorage.setItem(storageKey, JSON.stringify(next));
    setMarks(next);
  };
  const visible = rows.filter(r=>{
    if (!source) return false;
    const m = marks[historyKey(source,r)];
    return filter === "archive" ? m?.archive : !m?.archive && (filter === "all" || m?.star);
  });
  const groups = new Map<string,Conversation[]>();
  for (const item of visible) {
    const folder = group ? item.cwd || "—" : "";
    if (!groups.has(folder)) groups.set(folder,[]);
    groups.get(folder)!.push(item);
  }
  const chosen = visible.find(r=>source && historyKey(source,r)===selection);
  const active = chosen && source && findOpenPane(leaves,states,source,chosen);
  const live = active ? states[active.paneId] : peers.find(p=>p.key===source?.key && p.status.app===chosen?.app && p.status.sessionId===chosen?.id)?.status;
  return <div className="modal-backdrop hub-backdrop" onMouseDown={e=>{if(e.target===e.currentTarget)close();}} onKeyDown={e=>{if(e.key==="Escape")close();}}>
    <div className="modal-panel agent-hub" role="dialog" aria-modal="true" aria-label={t("hub.title")} tabIndex={-1} ref={panel}>
      <div className="hub-top">
        <Bot size={19}/><strong>{t("hub.title")}</strong>
        <button className={!tasks ? "selected":""} onClick={()=>{setTasks(false);setPage(0);}}>{t("hub.chats")}</button>
        <button className={tasks ? "selected":""} onClick={()=>setTasks(true)}>{t("hub.tasks")} · {list.length}</button>
        <button className="icon-btn" title={t("hub.close")} onClick={close}><X size={18}/></button>
      </div>
      {tasks ? <div className="hub-tasks">
        {!list.length && <p>{t("hub.emptyTasks")}</p>}
        {list.map(({paneId,title,status:s})=><button key={paneId} onClick={()=>jump(paneId)}>
          <span className={"hub-state is-"+s.state}>{t("agent.state."+s.state)}{s.kind && " · "+t("agent.kind."+s.kind,s.kind)}</span>
          <b>{agentDisplayName(s.app)}</b><span>{title}</span>
          <small>{t("hub.ago",{seconds:Math.max(0,Math.floor((now-s.since)/1000))})}</small><ArrowRight size={15}/>
        </button>)}
      </div> : <div className="hub-body">
        <aside>
          <header>
            <div className="hub-line">
              <select className="text-input" aria-label={t("hub.source")} value={sourceKey} onChange={e=>{setSource(e.target.value);setPage(0);select("");setRows([]);}}>
                {!source && <option value={sourceKey} disabled>{t("hub.offline")}</option>}
                {sources.map(s=><option key={s.key} value={s.key}>{s.label}</option>)}
              </select>
              <button className="icon-btn" title={t("hub.refresh")} onClick={()=>{setPage(0);setRefresh(refresh+1);}}><RefreshCw size={14}/></button>
            </div>
            {source?.leaf && <small>{t("hub.remote")}</small>}
            <div className="hub-line">
              <Search size={14}/>
              <input type="search" value={query} className="text-input" placeholder={t("hub.search")} onChange={e=>{setPage(0);setQuery(e.target.value);}}/>
              <button className={"icon-btn"+(group?" active":"")} title={t(group?"hub.groupRecent":"hub.grouped")} onClick={()=>setGroup(!group)}><ListFilter size={15}/></button>
            </div>
            <label title={t("hub.hint")}><input type="checkbox" checked={full} onChange={e=>{setFull(e.target.checked);setPage(0);}}/>{t("hub.full")}</label>
            <div className="hub-line hub-filters">
              {(["all","stars","archive"] as const).map(k=><button key={k} className={filter===k?"selected":""} onClick={()=>setFilter(k)}>{t("hub."+k)}</button>)}
            </div>
          </header>
          <div className="hub-list">
            {!source ? <p>{t("hub.offline")}</p> : error ? <p className="hub-error">{error}</p> : <>
              {Array.from(groups,([folder,items])=><div key={folder}>
                {group && <div className="hub-group" title={folder}><Folder size={13}/>{projectOf(items[0])}<small>{items.length}</small></div>}
                {items.map(item=>{
                  const key = historyKey(source,item);
                  const m = marks[key];
                  return <div key={key} className={"hub-row"+(chosen===item?" chosen":"")}>
                    <button className="hub-entry" title={item.title+"\n"+item.cwd} onClick={()=>select(key)} onDoubleClick={()=>launch(item,source,"resume")}>
                      <b>{item.title || item.id}</b>
                      <small>{agentDisplayName(item.app)} · {stamp(item.updated)} {item.branch && " · "+item.branch}</small>
                    </button>
                    <button className={"icon-btn"+(m?.star?" starred":"")} title={t(m?.star?"hub.unstar":"hub.star")} onClick={()=>mark(key,"star")}><Star size={13}/></button>
                    <button className="icon-btn" title={t(m?.archive?"hub.archived":"hub.putAway")} onClick={()=>mark(key,"archive")}>{m?.archive?<ArchiveRestore size={13}/>:<Archive size={13}/>}</button>
                  </div>;
                })}
              </div>)}
              {!busy && !visible.length && <p>{t("hub.empty")}</p>}
              {busy ? <p>{t("hub.loading")}</p> : nextOffset>page && nextOffset<total && <button className="hub-btn" onClick={()=>setPage(nextOffset)}>{t("hub.more")} · {rows.length}/{total}</button>}
            </>}
          </div>
        </aside>
        {chosen && source ? <Reader key={selection} source={source} item={chosen} active={!!live} running={live?.state==="working"} launch={mode=>launch(chosen,source,mode)} refresh={refresh}/> :
          <div className="hub-placeholder"><Bot size={35}/><strong>{t("hub.start")}</strong><span>{t("hub.startHint")}</span></div>}
      </div>}
    </div>
  </div>;
}
