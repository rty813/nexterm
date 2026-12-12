import {describe,expect,it} from "vitest";
import {historyTree} from "../utils/agentTree";
import type {Conversation} from "../utils/agentHistory";
const row=(cwd:string,id=cwd):Conversation=>({app:"codex",id,cwd,title:id,updated:1});
describe("Agent history directory tree",()=>{
  it("compresses common paths while preserving directory sessions and counts",()=>{
    const [root]=historyTree([row("/home/orca/work","a"),row("/home/orca/work/app","b"),row("/home/orca/work/lib","c"),row("/home/orca/work/app","d")],"unknown");
    expect(root.label).toBe("/home/orca/work");
    expect(root.count).toBe(4);
    expect(root.items.map(x=>x.id)).toEqual(["a"]);
    expect(root.children.map(x=>[x.label,x.count])).toEqual([["app",2],["lib",1]]);
  });
  it("merges Windows paths independent of separator or case",()=>{
    const [root]=historyTree([row("C:\\Work\\App","a"),row("c:/work/app/","b")],"unknown");
    expect(root.count).toBe(2);
    expect(root.items).toHaveLength(2);
    expect(root.path).toBe("C:/Work/App");
  });
  it("preserves POSIX case and separate drives",()=>{
    expect(historyTree([row("/Work"),row("/work")],"unknown")[0].children).toHaveLength(2);
    expect(historyTree([row("C:/a"),row("D:/a")],"unknown")).toHaveLength(2);
  });
  it("preserves UNC server and share roots",()=>{
    const roots=historyTree([row("\\\\srv\\one\\a"),row("//srv/two/a")],"unknown");
    expect(roots.map(x=>x.label)).toEqual(["//srv/one/a","//srv/two/a"]);
    expect(roots[0].path).toBe("//srv/one/a");
  });
  it("groups unknown directories separately from real folder labels",()=>{
    const roots=historyTree([row("","a"),row("","b"),row("unknown")],"unknown");
    expect(roots.map(x=>x.count)).toEqual([2,1]);
    expect(historyTree([],"unknown")).toEqual([]);
  });
});
