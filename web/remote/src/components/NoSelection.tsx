import { EmptyState } from "@/components/EmptyState";
import { Button } from "@/components/ui/button";
import { SHARE_HOW, tabTitle } from "@/lib/agents";
import type { Agent } from "@/lib/api";
import { agentHref } from "@/lib/router";

/** The tablet's right side before an agent is picked: what's shared, and shortcuts to what needs you. */
export function NoSelection({ agents }: { agents: Agent[] }) {
  const waiting = agents.filter((a) => a.status === "waiting");
  const shared = agents.length;
  const summary =
    shared === 0
      ? SHARE_HOW
      : `${shared} ${shared === 1 ? "tab is" : "tabs are"} shared from your Mac. Pick one to watch it or reply.`;
  return (
    <EmptyState title={shared === 0 ? "Nothing shared yet" : "Pick a tab"} action={<Waiting agents={waiting} />}>
      {summary}
    </EmptyState>
  );
}

/** One shortcut for one waiting agent; with more, a list of them. */
function Waiting({ agents }: { agents: Agent[] }) {
  if (agents.length === 0) return null;
  if (agents.length === 1) {
    return (
      <Button asChild>
        <a href={agentHref(agents[0].id)}>Open “{tabTitle(agents[0])}”, it needs you</a>
      </Button>
    );
  }
  return (
    <section aria-labelledby="waiting-heading" className="flex w-full max-w-sm flex-col gap-2">
      <h3 id="waiting-heading" className="text-sm font-medium">
        {agents.length} agents need you
      </h3>
      <ul className="flex flex-col gap-2">
        {agents.map((a) => (
          <li key={a.id}>
            <Button asChild variant="outline" className="w-full justify-between gap-3">
              <a href={agentHref(a.id)}>
                <span className="truncate">{tabTitle(a)}</span>
                <span className="truncate text-xs font-normal text-muted-foreground">
                  {[a.project, a.worktree].filter(Boolean).join(" · ")}
                </span>
              </a>
            </Button>
          </li>
        ))}
      </ul>
    </section>
  );
}
