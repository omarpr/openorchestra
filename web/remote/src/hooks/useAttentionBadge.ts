import { useEffect } from "react";
import type { Agent } from "@/lib/api";
import { hostName } from "@/lib/host";

type BadgeNavigator = Navigator & {
  setAppBadge?: (count?: number) => Promise<void>;
  clearAppBadge?: () => Promise<void>;
};

/** The page title the server stamped in: "<Mac> · openOrchestra", so tabs for two Macs stay apart. */
function baseTitle(): string {
  const host = hostName();
  return host ? `${host} · openOrchestra` : "openOrchestra";
}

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

/** "(N) <Mac> · openOrchestra" in the page title, and the app badge, while N shared agents wait for you. */
export function useAttentionBadge(agents: Agent[]) {
  const waiting = agents.filter((a) => a.status === "waiting").length;
  useEffect(() => {
    const base = baseTitle();
    document.title = waiting > 0 ? `(${waiting}) ${base}` : base;
    badge(waiting);
  }, [waiting]);
  useEffect(
    () => () => {
      document.title = baseTitle();
      badge(0);
    },
    [],
  );
}
