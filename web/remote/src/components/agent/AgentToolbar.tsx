import { Info } from "lucide-react";
import { useState } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { MAX_FONT, MIN_FONT } from "@/hooks/useTerminalPrefs";
import type { View } from "@/hooks/useViewChoice";

const TRIGGER = "h-7 min-h-0 px-2.5 text-xs";

/** Conversation/Terminal switch, terminal text size, why there is no conversation, and the watch-only badge. */
export function AgentToolbar({
  view,
  onPickView,
  canPick,
  fontSize,
  onStepFont,
  watchOnly,
  terminalOnly = null,
}: {
  view: View;
  onPickView(v: View): void;
  /** Whether there is a conversation to switch to. */
  canPick: boolean;
  fontSize: number;
  onStepFont(delta: number): void;
  watchOnly: boolean;
  /** The agent's name when its conversation can't be shown here (it gets the Terminal only). */
  terminalOnly?: string | null;
}) {
  return (
    <div className="flex min-h-11 shrink-0 items-center gap-1 border-b px-2 text-sm">
      {canPick && (
        <Tabs value={view} onValueChange={(v) => onPickView(v as View)}>
          <TabsList className="h-8 p-0.5">
            <TabsTrigger value="conversation" className={TRIGGER}>
              Conversation
            </TabsTrigger>
            <TabsTrigger value="terminal" className={TRIGGER}>
              Terminal
            </TabsTrigger>
          </TabsList>
        </Tabs>
      )}
      {view === "terminal" && (
        <>
          <Button
            variant="ghost"
            size="icon"
            aria-label="Smaller text"
            disabled={fontSize <= MIN_FONT}
            onClick={() => onStepFont(-1)}
          >
            A−
          </Button>
          <span className="w-8 text-center tabular-nums text-muted-foreground" aria-live="polite">
            {fontSize}
          </span>
          <Button
            variant="ghost"
            size="icon"
            aria-label="Larger text"
            disabled={fontSize >= MAX_FONT}
            onClick={() => onStepFont(1)}
          >
            A+
          </Button>
        </>
      )}
      <div className="flex-1" />
      {terminalOnly && <TerminalOnly name={terminalOnly} />}
      {watchOnly && <Badge variant="secondary">Watch only</Badge>}
    </div>
  );
}

/** A muted "Terminal only" mark that explains itself when tapped. */
function TerminalOnly({ name }: { name: string }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button
        variant="ghost"
        size="sm"
        className="gap-1.5 px-2 text-xs font-normal text-muted-foreground"
        onClick={() => setOpen(true)}
      >
        Terminal only
        <Info aria-hidden className="size-3.5" />
      </Button>
      <Sheet open={open} onOpenChange={setOpen}>
        <SheetContent side="bottom" className="p-4">
          <SheetHeader className="pr-10">
            <SheetTitle>Terminal only</SheetTitle>
            <SheetDescription>
              {name} doesn't share its conversation with openOrchestra yet. Everything works in the terminal.
            </SheetDescription>
          </SheetHeader>
        </SheetContent>
      </Sheet>
    </>
  );
}
