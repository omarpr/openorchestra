import { describe, expect, it } from "vitest";
import {
  agentName,
  canOpenConversation,
  closureText,
  hasConversationSupport,
  headerName,
  isRemoteWide,
  isRetryable,
  isTerminalOnly,
  numberTitles,
} from "./agents";
import type { Agent } from "./api";

const tab = (id: string, title: string, worktree = "w", agent_kind: string | null = "claude-code"): Agent => ({
  id,
  title,
  agent_kind,
  project: "p",
  worktree,
  branch: null,
  has_conversation: false,
  status: "idle",
  status_since: null,
  tool: null,
});

describe("agents", () => {
  it("names agent kinds, and nothing for a shell", () => {
    expect(agentName("claude-code")).toBe("Claude Code");
    expect(agentName("grok")).toBe("Grok");
    expect(agentName("muse")).toBe("Muse Code");
    expect(agentName("antigravity")).toBe("Antigravity");
    expect(agentName("weird")).toBe("weird");
    expect(agentName("cursor-agent")).toBe("Cursor");
    expect(agentName("cursor")).toBe("Cursor");
    expect(agentName(null)).toBe("");
  });

  it("offers Grok's conversation before its first transcript, like Claude Code's", () => {
    const agent = (agent_kind: string | null) =>
      ({ agent_kind, has_conversation: false }) as Parameters<typeof canOpenConversation>[0];
    expect(canOpenConversation(agent("grok"))).toBe(true);
    expect(canOpenConversation(agent("claude-code"))).toBe(true);
    expect(canOpenConversation(agent("kimi"))).toBe(false);
    expect(canOpenConversation(agent(null))).toBe(false);
  });

  it("knows which agents share a conversation; the rest are Terminal only, shells aside", () => {
    for (const kind of ["claude-code", "codex", "opencode", "pi", "grok"]) {
      expect(hasConversationSupport(kind)).toBe(true);
      expect(isTerminalOnly({ agent_kind: kind })).toBe(false);
    }
    for (const kind of ["kimi", "muse", "antigravity", "cursor-agent", "aider"]) {
      expect(hasConversationSupport(kind)).toBe(false);
      expect(isTerminalOnly({ agent_kind: kind })).toBe(true);
    }
    expect(isTerminalOnly({ agent_kind: null })).toBe(false);
  });

  it("numbers same-titled tabs of one place in tab order, and only those", () => {
    const list = [
      tab("a", "Claude"),
      tab("b", "Claude · spec"),
      tab("c", "Claude"),
      tab("d", "Claude", "other"),
      tab("e", "Claude"),
      tab("f", "❯_ shell", "w", null),
      tab("g", "shell", "w", null),
    ];
    expect(numberTitles(list).map((a) => a.title)).toEqual([
      "Claude",
      "Claude · spec",
      "Claude 2",
      "Claude",
      "Claude 3",
      "❯_ shell",
      "shell 2",
    ]);
  });

  it("names the tab in the header by its own title only when it says more than the agent's label", () => {
    expect(headerName(tab("a", "Claude"))).toBe("Claude Code");
    expect(headerName(tab("a", "Claude · spec"))).toBe("Claude · spec");
    expect(headerName(tab("a", "Claude 2"))).toBe("Claude 2");
    expect(headerName(tab("a", "Grok", "w", "grok"))).toBe("Grok");
    expect(headerName(tab("a", "Muse", "w", "muse"))).toBe("Muse Code");
    expect(headerName(tab("a", "aider", "w", "aider"))).toBe("aider");
    expect(headerName(tab("a", "Shell", "w", null))).toBe("Shell");
  });

  it("explains closures, shell-aware", () => {
    expect(closureText("stopped", false)).toBe("Agent stopped");
    expect(closureText("stopped", true)).toBe("Shell closed");
    expect(closureText("something-new", false)).toBe("Disconnected");
  });

  it("knows which closures a retry can clear and which end both views", () => {
    expect(["disabled", "unmarked", "x"].every(isRetryable)).toBe(true);
    expect(["revoked", "stopped", "no_conversation"].some(isRetryable)).toBe(false);
    expect(isRemoteWide("disabled")).toBe(true);
    expect(isRemoteWide("stopped")).toBe(false);
  });
});
