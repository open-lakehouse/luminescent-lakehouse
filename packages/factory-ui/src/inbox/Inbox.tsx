// The operator's inbox: every graph's attention items, newest first, each as
// its kind's card with that kind's resolutions. It spans every graph, so it
// refetches on a timer and when the window regains focus rather than
// watching one graph.

import { Button, cn } from "@open-lakehouse/ui-kit";
import { useState } from "react";
import { useAttention } from "../queries.js";
import { AttentionCard } from "./cards.js";
import type { ItemLinks } from "./ItemCard.js";

export interface InboxProps extends ItemLinks {
  /** How often to refetch, in ms; 15 s by default. */
  pollMs?: number;
}

type Tab = "open" | "resolved";

export function Inbox({ pollMs, ...links }: InboxProps) {
  const [tab, setTab] = useState<Tab>("open");
  const inbox = useAttention(tab === "resolved", { pollMs });
  const items = tab === "resolved" ? inbox.items.filter((x) => x.item.resolved) : inbox.items;
  return (
    <section
      aria-label="Inbox"
      className="flex h-full min-h-0 flex-col bg-background text-foreground"
      data-testid="factory-inbox"
    >
      <header className="flex items-center gap-2 border-b px-4 py-2">
        <h2 className="font-medium">Inbox</h2>
        <fieldset className="ml-auto flex gap-1" aria-label="Show">
          {(["open", "resolved"] as const).map((t) => (
            <Button
              key={t}
              size="xs"
              variant="ghost"
              aria-pressed={tab === t}
              className={cn(tab === t && "bg-accent")}
              onClick={() => setTab(t)}
            >
              {t === "open" ? "Open" : "Resolved"}
            </Button>
          ))}
        </fieldset>
      </header>
      <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-auto p-4">
        {inbox.error ? (
          <p role="alert" className="text-sm text-destructive">
            {inbox.error.message}
          </p>
        ) : null}
        {inbox.isLoading ? (
          <p className="text-sm text-muted-foreground">Loading…</p>
        ) : !items.length ? (
          <p className="text-sm text-muted-foreground">
            {tab === "open" ? "Nothing needs you." : "Nothing resolved yet."}
          </p>
        ) : (
          items.map((entry) => <AttentionCard key={entry.item.ref} entry={entry} links={links} />)
        )}
      </div>
    </section>
  );
}
