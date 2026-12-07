import { useEffect } from "react";
import type { Agent } from "@/lib/api";

const TITLE = "openOrchestra";

type BadgeNavigator = Navigator & {
  setAppBadge?: (count?: number) => Promise<void>;
  clearAppBadge?: () => Promise<void>;
};

/** Ask the browser for an app badge where it has the API; never prompts, and ignores refusals. */
function badge(count: number) {
  const nav = navigator as BadgeNavigator;
  try {
    const done = count > 0 ? nav.setAppBadge?.(count) : nav.clearAppBadge?.();
    done?.catch(() => {});
  } catch {
    // No permission (iOS without notifications) or no support: the page title still says it.
  }
}

/** "(N) openOrchestra" in the page title, and the app badge, while N shared agents wait for you. */
export function useAttentionBadge(agents: Agent[]) {
  const waiting = agents.filter((a) => a.status === "waiting").length;
  useEffect(() => {
    document.title = waiting > 0 ? `(${waiting}) ${TITLE}` : TITLE;
    badge(waiting);
  }, [waiting]);
  useEffect(
    () => () => {
      document.title = TITLE;
      badge(0);
    },
    [],
  );
}
