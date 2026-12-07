import { render, screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { Agent } from "@/lib/api";
import { NoSelection } from "./NoSelection";

const agent = (id: string, status: Agent["status"]): Agent => ({
  id,
  title: `Tab ${id}`,
  agent_kind: "claude-code",
  project: "p",
  worktree: "w",
  branch: null,
  has_conversation: false,
  status,
  status_since: null,
  tool: null,
});

describe("NoSelection", () => {
  it("says nothing is shared, and how to share, when the list is empty", () => {
    render(<NoSelection agents={[]} />);
    expect(screen.getByRole("heading", { name: "Nothing shared yet" })).toBeInTheDocument();
    expect(
      screen.getByText(
        "On your Mac, click Remote in a tab's title bar, or right-click the tab and choose Allow remote control.",
      ),
    ).toBeInTheDocument();
    expect(screen.queryByRole("link")).not.toBeInTheDocument();
  });

  it("counts shared tabs and links straight to the one that needs input", () => {
    render(<NoSelection agents={[agent("a", "running"), agent("b", "waiting")]} />);
    expect(screen.getByText(/2 tabs are shared/)).toBeInTheDocument();
    expect(screen.getByRole("link", { name: /Tab b/ })).toHaveAttribute("href", "#/agent/b");
    expect(screen.getAllByRole("link")).toHaveLength(1);
  });

  it("lists every agent that needs input when more than one does", () => {
    render(<NoSelection agents={[agent("a", "waiting"), agent("b", "running"), agent("c", "waiting")]} />);
    const list = screen.getByRole("region", { name: "2 agents need you" });
    const links = within(list).getAllByRole("link");
    expect(links.map((l) => l.getAttribute("href"))).toEqual(["#/agent/a", "#/agent/c"]);
    expect(links[0]).toHaveTextContent("Tab a");
  });

  it("offers no shortcut when nothing waits", () => {
    render(<NoSelection agents={[agent("a", "running")]} />);
    expect(screen.getByText(/1 tab is shared/)).toBeInTheDocument();
    expect(screen.queryByRole("link")).not.toBeInTheDocument();
  });
});
