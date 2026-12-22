// One inbox item's frame: its kind, summary and where it's from, then the
// kind's own body, then either the comment and the kind's actions or, once
// resolved, who resolved it and how. The comment rides along with whichever
// action is taken.

import type { JsonObject } from "@bufbuild/protobuf";
import type { Resolution } from "@open-lakehouse/factory-client";
import { Badge, Button, Textarea } from "@open-lakehouse/ui-kit";
import { type ReactNode, useState } from "react";
import { ATTENTION_KIND_LABEL, date, resolutionLabel } from "../operate.js";
import { type InboxItem, useAttentionMutations, useGraph } from "../queries.js";

/** One way to resolve an item. */
export interface ItemAction {
  label: string;
  resolution: Resolution;
  /** The values sent along, read when the action is taken. */
  content?: () => JsonObject | undefined;
  /** Cancel this run first (the comment is its reason). */
  cancelRun?: string;
  /** A submitted plan's approval: decided through the plan's lifecycle
   * (`ApprovePlan`, or `ReturnPlan` with the comment as notes). */
  plan?: { revision: string };
  /** The action needs a comment (a return's notes). */
  needsComment?: boolean;
  disabled?: boolean;
  variant?: "default" | "outline" | "destructive" | "secondary" | "ghost";
}

export interface ItemLinks {
  onOpenRun?: (root: string, run: string) => void;
  onOpenNode?: (root: string, node: string) => void;
  onOpenSession?: (sessionId: string) => void;
}

export function ItemCard({
  entry,
  actions,
  children,
  resolvedDetail,
  links,
}: {
  entry: InboxItem;
  actions: ItemAction[];
  children?: ReactNode;
  /** What a resolved item shows besides who resolved it (a proposal's
   * outcome, a held amendment). */
  resolvedDetail?: ReactNode;
  links: ItemLinks;
}) {
  const { root, item } = entry;
  const [comment, setComment] = useState("");
  const resolve = useAttentionMutations();
  const graph = useGraph(root);
  const node = graph.data?.graph?.nodes.find((n) => n.ref === item.node);
  const created = date(item.createdAt);
  const resolvedAt = date(item.resolvedAt);
  return (
    <article
      aria-label={item.summary || ATTENTION_KIND_LABEL[item.kind]}
      data-testid={`attention-${item.ref}`}
      className="flex flex-col gap-2 rounded-lg border bg-card p-3 text-sm"
    >
      <header className="flex flex-wrap items-center gap-2">
        <Badge variant={item.resolved ? "outline" : "primary"}>
          {ATTENTION_KIND_LABEL[item.kind]}
        </Badge>
        <span className="font-medium">{item.summary}</span>
        {created ? (
          <time className="ml-auto text-xs text-muted-foreground" dateTime={created.toISOString()}>
            {created.toLocaleString()}
          </time>
        ) : null}
      </header>
      <p className="flex flex-wrap gap-x-3 gap-y-1 text-xs text-muted-foreground">
        <span>
          on{" "}
          {links.onOpenNode ? (
            <button
              type="button"
              className="underline"
              onClick={() => links.onOpenNode?.(root, item.node)}
            >
              {node?.spec?.title ?? item.node}
            </button>
          ) : (
            (node?.spec?.title ?? item.node)
          )}
        </span>
        {item.run ? (
          <span>
            run{" "}
            {links.onOpenRun ? (
              <button
                type="button"
                className="underline"
                aria-label={`Open run ${item.run}`}
                onClick={() => links.onOpenRun?.(root, item.run)}
              >
                {item.run}
              </button>
            ) : (
              <code>{item.run}</code>
            )}
          </span>
        ) : null}
      </p>
      {children}
      {item.resolved ? (
        <footer className="flex flex-col gap-1 border-t pt-2 text-xs" data-testid="resolved">
          <span>
            <span className="font-medium">{resolutionLabel(item)}</span>
            {resolvedAt ? ` · ${resolvedAt.toLocaleString()}` : ""}
            {!item.applied && item.resolution !== "answered_elsewhere" ? (
              <span className="text-muted-foreground"> · not acted on yet</span>
            ) : null}
          </span>
          {item.comment ? <q className="text-muted-foreground">{item.comment}</q> : null}
          {resolvedDetail}
        </footer>
      ) : (
        <div className="flex flex-col gap-2 border-t pt-2">
          <Textarea
            aria-label="Comment"
            placeholder="Comment (optional)"
            rows={2}
            value={comment}
            onChange={(e) => setComment(e.target.value)}
          />
          <div className="flex flex-wrap gap-2">
            {actions.map((a) => (
              <Button
                key={a.label}
                size="sm"
                variant={a.variant ?? "outline"}
                disabled={a.disabled || resolve.isPending || (a.needsComment && !comment.trim())}
                onClick={() =>
                  resolve.mutate({
                    root,
                    ref: item.ref,
                    resolution: a.resolution,
                    comment: comment.trim(),
                    content: a.content?.(),
                    cancelRun: a.cancelRun,
                    plan: a.plan,
                  })
                }
              >
                {a.label}
              </Button>
            ))}
          </div>
          {resolve.error ? (
            <p role="alert" className="text-xs text-destructive">
              {resolve.error.message}
            </p>
          ) : null}
        </div>
      )}
    </article>
  );
}
