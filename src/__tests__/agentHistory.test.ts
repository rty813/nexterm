import {describe, expect, it} from "vitest";
import {contextPct, findOpenPane, historyKey, historySources, orderedTasks, projectOf, resumeCommand, resumeConfig, sourceKey, validateHistoryPage, type Conversation} from "../utils/agentHistory";
import {parseOsc7501, type AgentStatus} from "../utils/agentStatus";
import type {TerminalLeafNode} from "../types/domain";

const chat: Conversation = {app:"codex", id:"abc_22", title:"demo", cwd:"/home/me/it's mine", updated:1234};
const ssh = (paneId:string,host:string) => ({paneId,status:"connected",session:{id:paneId, host,port:22,username:"demo",protocol:"ssh"}} as TerminalLeafNode);
const one = ssh("a","one"), two = ssh("b","two");
const sources = historySources([one,two],[],"local");
const status:AgentStatus = {app:"codex", state:"working", source:"hook", since:1, sessionId:chat.id};
describe("Agent history", () => {
  it("rejects malformed metadata and transcript bodies from a remote source",()=>{
    expect(()=>validateHistoryPage({sessions:[{...chat,model:{id:"x"}}],total:1},"list")).toThrow();
    expect(()=>validateHistoryPage({messages:[{role:"user",text:{}}],more:false},"messages")).toThrow();
    expect(()=>validateHistoryPage({sessions:[chat],total:1},"list")).not.toThrow();
  });
  it("separates the same session ID on different hosts",()=>{
    expect(historyKey(sources[1],chat)).not.toBe(historyKey(sources[2],chat));
    expect(findOpenPane([one,two],{a:status,b:status},sources[2],chat)).toBe(two);
    expect(findOpenPane([one,two],{a:status},sources[2],chat)).toBeUndefined();
    expect(findOpenPane([one],{a:{...status,app:"claude"}},sources[1],chat)).toBeUndefined();
    expect(sourceKey({...one.session,node:"234"})).not.toBe(sourceKey(one.session));
  });
  it("validates id and escapes cwd before using a POSIX shell",()=>{
    expect(resumeConfig(sources[1],chat,false,"q")?.startupCommand).toBe("cd '/home/me/it'\\''s mine' && codex resume abc_22");
    expect(resumeConfig(sources[1],{...chat,cwd:"/tmp\nid"},false,"q")).toBeNull();
    for(const id of ["--help", "x;pwd", "a\nb", "$HOME", "x".repeat(161)]) expect(resumeCommand({...chat,id},false)).toBeNull();
    expect(resumeConfig(sources[0],chat,false,"q")).toMatchObject({protocol:"powershell",workingDir:chat.cwd,startupCommand:"codex resume abc_22"});
    expect(resumeCommand({...chat,app:"claude"},true)).toBe("claude --resume abc_22 --fork-session");
    expect(resumeCommand({...chat,app:"agy"},true)).toBeNull();
    expect(resumeCommand({...chat,app:"opencode"},false)).toBe("opencode --session abc_22");
  });
  it("prioritizes attention and binds by hook",()=>{
    expect(orderedTasks([one,two],{a:status,b:{...status,state:"blocked"}})[0].leaf).toBe(two);
    expect(parseOsc7501(":state=working:app=codex:sid=abc-13")?.sessionId).toBe("abc-13");
    expect(parseOsc7501(":state=working:app=codex:sid=bad/input")?.sessionId).toBeUndefined();
    expect(projectOf({...chat,cwd:"C:\\work\\测试\\"})).toBe("测试");
    expect(contextPct({...chat,used:1024,window:4096})).toBe(25);
    expect(contextPct(chat)).toBeNull();
  });
});
