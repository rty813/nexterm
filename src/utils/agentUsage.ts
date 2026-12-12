import type { AgentStatus } from "./agentStatus";
import type { Conversation } from "./agentHistory";

export type FooterUsage = { model?: string; effort?: string; percent?: number };

/** Match CLI footer rows, never arbitrary model names in scrollback. */
export function readAgentFooter(lines:string[], app:string): FooterUsage {
  const footer = lines.slice(-6).map(line=>line.trim());
  const result:FooterUsage = {};
  for (const line of footer) {
    const model = line.match(/^(?:[│┃╰─·•\s]+)?((?:gpt-\d|o[134](?:-|$)|claude-|gemini-)[\w.-]*|(?:Opus|Sonnet|Haiku)\s+\d+(?:\.\d+)?)(?:\s+\(?(minimal|low|medium|high|xhigh|max|auto)\)?)?(?=\s*(?:[·•│|]|$))/i);
    if (model && /[·•│|]|context|high|medium|low/i.test(line)) {
      result.model = model[1];
      if (model[2]) result.effort = model[2];
    }
    const left = line.match(/\b(\d{1,3})%\s*(?:context\s+left|上下文剩余)/i);
    const used = line.match(/\b(\d{1,3})%\s*(?:context\s+used|of context used)/i)
      ?? line.match(/(?:context(?:\s+(?:usage|used))?|上下文(?:占用)?)[:：\s]+(\d{1,3})%/i);
    if (left && +left[1] <= 100) result.percent = 100 - Number(left[1]);
    else if (used && +used[1] <= 100) result.percent = Number(used[1]);
    else if (app === "claude") {
      const rate = line.match(/context window.*?(\d{1,3})% (left|remaining)/i);
      if (rate && +rate[1]<=100) result.percent = 100-Number(rate[1]);
    }
  }
  return result;
}

/** A second status-only hook can arrive after the session-aware one. Keep the
 * identity and time for that state, but never carry metadata across CLI changes. */
export function mergeAgentStatus(prev:AgentStatus | undefined, next:AgentStatus):AgentStatus {
  if (!prev || prev.app !== next.app || (next.sessionId && prev.sessionId !== next.sessionId)) return next;
  const status = {
    ...next, sessionId:next.sessionId || prev.sessionId,
    footer:next.footer ?? prev.footer,
    since:prev.state===next.state && prev.kind===next.kind ? prev.since : next.since,
  };
  return status.state===prev.state && status.kind===prev.kind && status.source===prev.source &&
    status.footer===prev.footer ? prev : status;
}

export function withFooter(prev:AgentStatus, lines:string[]):AgentStatus {
  const read = readAgentFooter(lines,prev.app);
  if (!read.model && read.percent==null) return prev;
  const footer = read.model && read.model !== prev.footer?.model ? read : {...prev.footer,...read};
  if (footer.model===prev.footer?.model && footer.effort===prev.footer?.effort && footer.percent===prev.footer?.percent) return prev;
  return {...prev,footer};
}

export function hasUsage(item?:Partial<Conversation>) {
  return !!item && (item.used!=null || item.input!=null || item.output!=null || !!item.quota || item.speed!=null);
}
