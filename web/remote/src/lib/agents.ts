import type { Agent } from "./api";

interface AgentMeta {
  /** Display name. */
  name: string;
  /** The desktop's own tab label for this kind (`terminal_label`), when it isn't the kind itself. */
  short?: string;
  /** openOrchestra reads this agent's conversation. */
  conversation?: boolean;
  /** Offer the Conversation view before the first transcript arrives. */
  conversationWhilePending?: boolean;
}

const AGENTS: Record<string, AgentMeta> = {
  "claude-code": { name: "Claude Code", short: "Claude", conversation: true, conversationWhilePending: true },
  pi: { name: "pi", short: "Pi", conversation: true },
  codex: { name: "Codex", short: "Codex", conversation: true, conversationWhilePending: true },
  kimi: { name: "Kimi", short: "Kimi" },
  grok: { name: "Grok", short: "Grok", conversation: true, conversationWhilePending: true },
  muse: { name: "Muse Code", short: "Muse" },
  antigravity: { name: "Antigravity", short: "Antigravity" },
  opencode: { name: "OpenCode", short: "OpenCode", conversation: true, conversationWhilePending: true },
  "cursor-agent": { name: "Cursor" },
  cursor: { name: "Cursor" },
};

/** Display name for an agent kind; "" for a shell. */
export const agentName = (kind: string | null) => (kind ? (AGENTS[kind]?.name ?? kind) : "");

/** Whether openOrchestra can show this agent kind's conversation at all. */
export const hasConversationSupport = (kind: string | null) => kind !== null && AGENTS[kind]?.conversation === true;

/** An agent tab whose conversation never shows here: it gets the Terminal only (shells don't count). */
export const isTerminalOnly = (agent: Pick<Agent, "agent_kind">) =>
  agent.agent_kind !== null && !hasConversationSupport(agent.agent_kind);

/** The agent's name when its tab gets the Terminal only, else null. */
export const terminalOnlyName = (agent: Pick<Agent, "agent_kind"> | undefined) =>
  agent && isTerminalOnly(agent) ? agentName(agent.agent_kind) : null;

/** Whether the switch is available before an agent publishes its first transcript. */
export const canOpenConversation = (agent: Agent | undefined) =>
  agent?.has_conversation === true || AGENTS[agent?.agent_kind ?? ""]?.conversationWhilePending === true;

/** A shell tab: no agent runs there. */
export const isShell = (agent: Pick<Agent, "agent_kind">) => agent.agent_kind === null;

/** The desktop shell title includes a prompt glyph; the web app has its own icon. */
export function tabTitle(agent: Pick<Agent, "agent_kind" | "title">): string {
  return isShell(agent) ? agent.title.replace(/^❯_\s*/, "") || "Shell" : agent.title;
}

/**
 * What the agent view's header calls the tab: the tab's own title when it says more than the desktop's
 * plain label for its kind (a factory stage such as "Claude · spec", or a numbered "Claude 2"), else the
 * agent's display name.
 */
export function headerName(agent: Pick<Agent, "agent_kind" | "title">): string {
  const kind = agent.agent_kind;
  const title = tabTitle(agent);
  if (kind === null) return title;
  return title !== (AGENTS[kind]?.short ?? kind) ? title : agentName(kind);
}

/**
 * Tabs of one place (project and worktree) that share a title get " 2", " 3", … in `list`'s order, which
 * is the Mac's tab order before the list is sorted by status.
 */
export function numberTitles(list: Agent[]): Agent[] {
  const seen = new Map<string, number>();
  return list.map((a) => {
    const key = JSON.stringify([a.project, a.worktree, tabTitle(a)]);
    const n = (seen.get(key) ?? 0) + 1;
    seen.set(key, n);
    return n === 1 ? a : { ...a, title: `${a.title} ${n}` };
  });
}

/** How to share a tab, said the same way everywhere. */
export const SHARE_HOW =
  "On your Mac, click Remote in a tab's title bar, or right-click the tab and choose Allow remote control.";

/** Why a conversation/terminal stream ended, as the server names it. */
export type Closure = "stopped" | "no_conversation" | "unmarked" | "disabled" | "revoked" | (string & {});

const CLOSED_COPY: Record<string, string> = {
  stopped: "Agent stopped",
  no_conversation: "The conversation isn't available. Use the terminal.",
  unmarked: "Remote control was turned off for this agent",
  disabled: "Remote control is off on the Mac",
  revoked: "This device was removed. Pair again.",
};

export function closureText(reason: Closure, shell: boolean): string {
  if (reason === "stopped" && shell) return "Shell closed";
  return CLOSED_COPY[reason] ?? "Disconnected";
}

/** Closures that end both views at once (the rest belong to the view that reported them). */
export const isRemoteWide = (r: Closure) => r === "unmarked" || r === "revoked" || r === "disabled";

/** Closures a new connection can clear; the rest need the user or the Mac to act. */
export const isRetryable = (r: Closure) => r !== "revoked" && r !== "stopped" && r !== "no_conversation";
