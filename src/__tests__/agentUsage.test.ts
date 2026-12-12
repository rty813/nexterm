import {describe, expect, it} from "vitest";
import {readAgentFooter, mergeAgentStatus, withFooter} from "../utils/agentUsage";
import type {AgentStatus} from "../utils/agentStatus";
const base:AgentStatus = {app:"codex",state:"working",source:"hook",since:1,sessionId:"old"};
describe("Agent footer telemetry",()=>{
  it("reads model, effort and remaining context from Codex footer",()=>{
    expect(readAgentFooter(["message", "gpt-6.3-astra high · 71% context left · /home/orca"],"codex"))
      .toEqual({model:"gpt-6.3-astra",effort:"high",percent:29});
    expect(readAgentFooter(["gpt-6.3-astra (xhigh) · Context: 41%"],"codex"))
      .toEqual({model:"gpt-6.3-astra",effort:"xhigh",percent:41});
  });
  it("ignores prose, offscreen lines and out-of-range percentages",()=>{
    expect(readAgentFooter(["The gpt-6.3-astra high model is fast", "context: 999%"],"codex")).toEqual({});
    expect(readAgentFooter(["gpt-6.3-astra high · 71% context left", ...Array(6).fill("")],"codex")).toEqual({});
    expect(readAgentFooter(["Sonnet 4.5 · Context usage: 30%"],"claude"))
      .toEqual({model:"Sonnet 4.5",percent:30});
  });
  it("preserves same-session telemetry across duplicate legacy status hooks",()=>{
    const prev = {...base,footer:{model:"gpt-6.3-astra",percent:12}};
    expect(mergeAgentStatus(prev,{...base,sessionId:undefined,since:10})).toBe(prev);
    expect(mergeAgentStatus(prev,{...base,state:"done",sessionId:undefined,since:11}))
      .toMatchObject({sessionId:"old",footer:prev.footer,since:11});
  });
  it("clears telemetry on explicit session or CLI change",()=>{
    const prev = {...base,footer:{model:"old",percent:80}};
    expect(mergeAgentStatus(prev,{...base,sessionId:"new"}).footer).toBeUndefined();
    expect(mergeAgentStatus(prev,{...base,app:"claude",sessionId:undefined}).sessionId).toBeUndefined();
  });
  it("updates telemetry without redundant state changes",()=>{
    const next=withFooter(base,["gpt-6.3-astra high · 71% context left"]);
    expect(next.footer?.percent).toBe(29);
    expect(withFooter(next,["gpt-6.3-astra high · 71% context left"])).toBe(next);
    expect(withFooter(next,["working..."])).toBe(next);
    expect(withFooter(next,["gemini-3-pro · model selected"]).footer).toEqual({model:"gemini-3-pro"});
  });
});
