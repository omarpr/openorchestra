import { renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Agent } from "@/lib/api";
import { useAttentionBadge } from "./useAttentionBadge";

const agent = (id: string, status: Agent["status"]): Agent => ({
  id,
  title: id,
  agent_kind: "claude-code",
  project: "p",
  worktree: "w",
  branch: null,
  has_conversation: false,
  status,
  status_since: null,
  tool: null,
});

type Nav = { setAppBadge?: unknown; clearAppBadge?: unknown };

afterEach(() => {
  delete (navigator as Nav).setAppBadge;
  delete (navigator as Nav).clearAppBadge;
  document.title = "openOrchestra";
});

describe("useAttentionBadge", () => {
  it("counts waiting agents in the page title, and drops the count when none wait", () => {
    const { rerender, unmount } = renderHook(({ list }) => useAttentionBadge(list), {
      initialProps: { list: [agent("a", "waiting"), agent("b", "waiting"), agent("c", "running")] },
    });
    expect(document.title).toBe("(2) openOrchestra");
    rerender({ list: [agent("a", "idle")] });
    expect(document.title).toBe("openOrchestra");
    rerender({ list: [agent("a", "waiting")] });
    expect(document.title).toBe("(1) openOrchestra");
    unmount();
    expect(document.title).toBe("openOrchestra");
  });

  it("sets and clears the app badge where the browser has it", () => {
    const set = vi.fn(() => Promise.resolve());
    const clear = vi.fn(() => Promise.resolve());
    Object.assign(navigator, { setAppBadge: set, clearAppBadge: clear });
    const { rerender } = renderHook(({ list }) => useAttentionBadge(list), {
      initialProps: { list: [agent("a", "waiting"), agent("b", "waiting")] },
    });
    expect(set).toHaveBeenLastCalledWith(2);
    rerender({ list: [] });
    expect(clear).toHaveBeenCalled();
  });

  it("does nothing without the API, and a refused or throwing call is ignored", async () => {
    expect(() => renderHook(() => useAttentionBadge([agent("a", "waiting")]))).not.toThrow();
    const refused = vi.fn(() => Promise.reject(new Error("NotAllowedError")));
    Object.assign(navigator, { setAppBadge: refused });
    expect(() => renderHook(() => useAttentionBadge([agent("a", "waiting")]))).not.toThrow();
    expect(refused).toHaveBeenCalledWith(1);
    await Promise.resolve();
    Object.assign(navigator, {
      setAppBadge: () => {
        throw new Error("SecurityError");
      },
    });
    expect(() => renderHook(() => useAttentionBadge([agent("a", "waiting")]))).not.toThrow();
  });
});
