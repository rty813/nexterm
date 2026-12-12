import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { historyFolders, type HistoryFolder } from "../utils/agentTree";
import { PanelResizeHandle, type PanelResize } from "./PanelResizeHandle";
import { ChevronRight, ChevronsDownUp, ChevronsUpDown } from "lucide-react";
import { useTranslation } from "react-i18next";
import Markdown from "react-markdown";
import gfm from "remark-gfm";
import { Archive, ArchiveRestore, ArrowLeft, ArrowRight, Bot, Columns2, Copy, Folder, GitFork, ListFilter, RefreshCw, Search, Star, Terminal, X } from "lucide-react";
import { backend, isTauriRuntime } from "../services/backend";
import type { TerminalLeafNode } from "../types/domain";
import { agentDisplayName, type AgentStatus } from "../utils/agentStatus";
import { findOpenPane, historyKey, orderedTasks, taskOrder, resumeCommand, type AgentApp, type Conversation, type HistoryMessage, type HistorySource } from "../utils/agentHistory";
import type {OtherTask} from "../hooks/useAgentTasks";
import { tabTitle } from "../utils/layout";
import { Usage } from "./AgentStatusBar";
import { sourceKey as paneSourceKey } from "../utils/agentHistory";
import { Link2 } from "lucide-react";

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
  tasks:boolean;
  setTasks:(tasks:boolean)=>void;
  resize: PanelResize;
  activeId?: string;
  request?: {source:HistorySource;status:AgentStatus};
  consume:()=>void;
  peers:OtherTask[];
  link:(paneId:string,item:Conversation)=>void;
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

export default function AgentHub({sources, leaves, states, initial, tasks, setTasks, resize, activeId, request, consume, peers, launch, jump, close, link}:Props) {
  const {t} = useTranslation();
  const [sourceKey, setSource] = useState(initial);
  const source = sources.find(s => s.key === sourceKey);
  const target = source?.target;
  const [query, setQuery] = useState("");
  const q = useDelay(query);
  const [full, setFull] = useState(false);
  const [group, setGroup] = useState(true);
  const [filter, setFilter] = useState<"all"|"stars"|"archive">("all");
  const [marks, setMarks] = useState<Marks>(loadMarks);
  const [detail,setDetail] = useState<{item: Conversation;source:HistorySource}>();
  const [expandAll,setExpandAll] = useState<boolean>();
  const [toggles,setToggles] = useState<Record<string,boolean>>({});
  const [lookupError,setLookupError] = useState("");
  const [looking,setLooking] = useState(false);
  const dialog = useRef<HTMLDivElement>(null);
  const selection = detail && historyKey(detail.source,detail.item);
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

  useEffect(() => {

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
  useEffect(() => {
    if (!detail) return;
    const prior = document.activeElement;
    dialog.current?.focus();
    return () => { if (prior instanceof HTMLElement && prior.isConnected) prior.focus({preventScroll:true}); };
  }, [detail]);
  useEffect(() => { setToggles({}); setExpandAll(undefined); },[sourceKey,q,filter]);
  useEffect(()=>{
    if(!request) return;
    const {source:targetSource,status} = request;
    setLookupError("");
    setSource(targetSource.key);
    setPage(0);
    setQuery("");
    if (!status.sessionId) { setLooking(false);setTasks(false);setFilter("all");setGroup(true);consume();return; }
    let alive = true;
    setLooking(true);
    void backend.agentHistory<{sessions:Conversation[]}>(targetSource.target,{op:"list",app:status.app as AgentApp,id:status.sessionId,limit:1})
      .then(data=>{
        if (!alive) return;
        const item=data.sessions.find(s=>s.app===status.app && s.id===status.sessionId);
        if (item) setDetail({item,source:targetSource});
        else setLookupError(t("hub.notFound"));
      }).catch(e=>{ if(alive) setLookupError(String(e)); })
      .finally(()=>{ if(alive) {setLooking(false);consume();} });
    return ()=>{alive=false;};
  },[request,t]);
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
  const folders = useMemo(()=>historyFolders(visible,t("hub.unknownDir")),[rows,sourceKey,filter,marks,group,t]);
  const renderEntry = (item:Conversation) => {
    if (!source) return null;
    const key = historyKey(source,item);
    const m = marks[key];
    return <div key={key} className={"hub-row"+(selection===key?" chosen":"")}>
      <button className="hub-entry" title={item.title+"\n"+item.cwd} onClick={()=>setDetail({item,source})}>
        <b>{item.title || item.id}</b>
        <small>{agentDisplayName(item.app)} · {stamp(item.updated)} {item.branch && " · "+item.branch}</small>
      </button>
      <button className={"icon-btn"+(m?.star?" starred":"")} title={t(m?.star?"hub.unstar":"hub.star")} onClick={()=>mark(key,"star")}><Star size={13}/></button>
      <button className="icon-btn" title={t(m?.archive?"hub.archived":"hub.putAway")} onClick={()=>mark(key,"archive")}>{m?.archive?<ArchiveRestore size={13}/>:<Archive size={13}/>}</button>
    </div>;
  };
  const renderFolder = (node:HistoryFolder) => {
    const expanded = toggles[node.key] ?? expandAll ?? (!!q || folders.length === 1);
    return <div key={node.key} className="hub-branch">
      <button type="button" className="hub-group" title={node.path} aria-expanded={expanded}
        onClick={()=>setToggles(prev=>({...prev,[node.key]:!expanded}))}>
        <ChevronRight size={13}/><Folder size={14}/><span>{node.path}</span><small>{node.items.length}</small>
      </button>
      {expanded && <div className="hub-children">
        {node.items.map(renderEntry)}
      </div>}
    </div>;
  };
  const bound = detail && sources.find(s=>s.key===detail.source.key);
  const active = detail && bound && findOpenPane(leaves,states,bound,detail.item);
  const current = leaves.find(l=>l.paneId===activeId);
  const canLink = current && bound && detail && current.status==="connected" &&
    paneSourceKey(current.session)===bound.key && states[current.paneId]?.app===detail.item.app &&
    !states[current.paneId].sessionId && !detail.item.parentId;
  const live = active ? states[active.paneId] : peers.find(p=>p.key===bound?.key && p.status.app===detail?.item.app && p.status.sessionId===detail?.item.id)?.status;
  return <aside className="side-panel agent-hub hub-dock" aria-label={t("hub.title")} style={{width:resize.width}}>
      <PanelResizeHandle {...resize}/>
      <div className="hub-top">
        <Bot size={17}/><strong>{t("hub.title")}</strong>
        <button className="icon-btn" title={t("hub.close")} onClick={close}><X size={16}/></button>
      </div>
      <div className="hub-tabs">
        <button aria-pressed={tasks} onClick={()=>setTasks(true)}>{t("hub.tasks")} · {list.length}</button>
        <button aria-pressed={!tasks} onClick={()=>{setTasks(false);setPage(0);}}>{t("hub.chats")}</button>
      </div>
      {looking && <div className="side-panel-empty">{t("hub.loading")}</div>}
      {lookupError && <button className="hub-error" onClick={()=>setLookupError("")}>{lookupError} ×</button>}
      {tasks ? <div className="hub-tasks">
        {!list.length && <p>{t("hub.emptyTasks")}</p>}
        {list.map(({paneId,title,status:s})=><button key={paneId} aria-current={paneId===activeId} onClick={()=>jump(paneId)} title={[s.title,title,s.cwd].filter(Boolean).join("\n")}>
          <span className={"hub-state is-"+s.state}>{t("agent.state."+s.state)}{s.kind && " · "+t("agent.kind."+s.kind,s.kind)}</span>
          <b>{agentDisplayName(s.app)}</b><span className="hub-task-name">{s.title || title}</span>
          <span className="hub-task-cwd">{s.cwd || t("hub.unknownDir")}</span>
          <span className="hub-task-host">{s.title ? title : t("hub.untitled")}</span>
          <small>{t("hub.ago",{seconds:Math.max(0,Math.floor((now-s.since)/1000))})}</small><ArrowRight size={15}/>
        </button>)}
      </div> : <div className="hub-body">
        <aside>
          <header>
            <div className="hub-line">
              <select className="text-input" aria-label={t("hub.source")} value={sourceKey} onChange={e=>{setSource(e.target.value);setPage(0);setRows([]);}}>
                {!source && <option value={sourceKey} disabled>{t("hub.offline")}</option>}
                {sources.map(s=><option key={s.key} value={s.key}>{s.label}</option>)}
              </select>
              <button className="icon-btn" title={t("hub.refresh")} onClick={()=>{setPage(0);setRefresh(refresh+1);}}><RefreshCw size={14}/></button>
            </div>
            {source?.leaf && <small>{t("hub.remote")}</small>}
            <div className="hub-line">
              <Search size={14}/>
              <input type="search" value={query} className="text-input" placeholder={t("hub.search")} onChange={e=>{setPage(0);setQuery(e.target.value);}}/>
              {group && <button className="icon-btn" title={t(expandAll ?? !!q ? "hub.collapse":"hub.expand")} onClick={()=>{setToggles({});setExpandAll(!(expandAll ?? !!q));}}>
                {(expandAll ?? !!q) ? <ChevronsDownUp size={15}/> : <ChevronsUpDown size={15}/>}
              </button>}
              <button className={"icon-btn"+(group?" active":"")} title={t(group?"hub.groupRecent":"hub.grouped")} onClick={()=>setGroup(!group)}><ListFilter size={15}/></button>
            </div>
            <label title={t("hub.hint")}><input type="checkbox" checked={full} onChange={e=>{setFull(e.target.checked);setPage(0);}}/>{t("hub.full")}</label>
            <div className="hub-line hub-filters">
              {(["all","stars","archive"] as const).map(k=><button key={k} className={filter===k?"selected":""} onClick={()=>setFilter(k)}>{t("hub."+k)}</button>)}
            </div>
          </header>
          <div className="hub-list">
            {!source ? <p>{t("hub.offline")}</p> : error ? <p className="hub-error">{error}</p> : <>
              {group ? folders.map(renderFolder) : visible.map(renderEntry)}
              {!busy && !visible.length && <p>{t("hub.empty")}</p>}
              {busy ? <p>{t("hub.loading")}</p> : nextOffset>page && nextOffset<total && <button className="hub-btn" onClick={()=>setPage(nextOffset)}>{t("hub.more")} · {rows.length}/{total}</button>}
            </>}
          </div>
        </aside>
      </div>}
      {detail && createPortal(<div className="modal-backdrop hub-backdrop"
        onMouseDown={e=>{if(e.target===e.currentTarget)setDetail(undefined);}}
        onKeyDown={e=>{if(e.key==="Escape"){e.stopPropagation();setDetail(undefined);}}}>
        <div ref={dialog} className="modal-panel agent-hub hub-detail" tabIndex={-1} role="dialog" aria-modal="true" aria-label={detail.item.title}>
          <div className="hub-top"><Bot size={17}/><strong>{detail.source.label}</strong>
            {canLink && current && !live && <button className="hub-btn" onClick={()=>{link(current.paneId,detail.item);setDetail(undefined);}}><Link2 size={13}/>{t("hub.linkPane")}</button>}
            <button className="icon-btn" title={t("hub.close")} onClick={()=>setDetail(undefined)}><X size={16}/></button>
          </div>
          {bound ? <Reader key={selection} source={bound} item={detail.item} active={!!live} running={live?.state==="working"}
            launch={mode=>{ launch(detail.item,bound,mode); setDetail(undefined); }} refresh={refresh}/> :
            <div className="side-panel-empty">{t("hub.offline")}</div>}
        </div>
      </div>,document.body)}
  </aside>;
}
