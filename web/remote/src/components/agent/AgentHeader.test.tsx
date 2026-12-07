import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { Agent } from "@/lib/api";
import { AgentHeader } from "./AgentHeader";

const agent = (title: string): Agent => ({
  id: "a1",
  title,
  agent_kind: "claude-code",
  project: "demo",
  worktree: "main",
  branch: "main",
  has_conversation: true,
  status: "waiting",
  status_since: null,
  tool: null,
});

// jsdom does no layout, so these check the classes that decide who gives up room at 390 px.
describe("AgentHeader", () => {
  it("lets a tab's own title keep its room on a phone while the project and branch shrink", () => {
    render(<AgentHeader id="a1" agent={agent("Claude · spec")} isTablet={false} />);
    const name = screen.getByTestId("header-name");
    expect(name.textContent).toBe("Claude · spec");
    expect(name.className).toContain("shrink-0");
    expect(name.className).toContain("max-w-[70%]");
    expect(name.className).not.toContain("max-w-[35%]");
    expect(screen.getByText("demo").className).not.toContain("shrink-0");
    expect(screen.getByText("WAITING", { exact: false })).toBeTruthy();
  });

  it("keeps the even split for a plain agent tab", () => {
    render(<AgentHeader id="a1" agent={agent("Claude")} isTablet={false} />);
    const name = screen.getByTestId("header-name");
    expect(name.textContent).toBe("Claude Code");
    expect(name.className).toContain("max-w-[35%]");
    expect(screen.getByText("demo").className).toContain("shrink-0");
  });
});
