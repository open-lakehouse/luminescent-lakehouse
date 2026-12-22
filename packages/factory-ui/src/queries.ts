// react-query hooks over factory.v1. Reads are keyed per graph; every write
// invalidates its graph, and `useWatchGraph` invalidates on server-side
// changes (patching a changed run in place first), so views reconcile with
// edits made anywhere else. The watch reconnects when its stream ends, and
// refetches what it may have missed meanwhile.

import type { JsonObject, MessageInitShape, Registry } from "@bufbuild/protobuf";
import {
  type Attention,
  type Edge,
  type GetSchemaResponse,
  type NodeSpec,
  type NodeSpecSchema,
  type Phase,
  type PlacementChoiceSchema,
  type PlanState,
  payloadRegistry,
  Resolution,
  type Run,
  schemaRegistry,
} from "@open-lakehouse/factory-client";
import { useMutation, useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useMemo, useRef, useState } from "react";
import { useFactoryClient } from "./context.js";

export const keys = {
  schema: ["factory", "schema"] as const,
  graphs: ["factory", "graphs"] as const,
  graph: (root: string) => ["factory", "graph", root] as const,
  revisions: (root: string) => ["factory", "graph", root, "revisions"] as const,
  revision: (root: string, hash: string) => ["factory", "graph", root, "revision", hash] as const,
  diff: (root: string, base: string, target: string, compact: boolean) =>
    ["factory", "graph", root, "diff", base, target, compact] as const,
  annotations: (root: string, node: string) =>
    ["factory", "graph", root, "annotations", node] as const,
  runs: (root: string) => ["factory", "graph", root, "runs"] as const,
  plan: (root: string) => ["factory", "graph", root, "plan"] as const,
  run: (root: string, run: string) => ["factory", "graph", root, "run", run] as const,
  attention: (root: string, includeResolved: boolean) =>
    ["factory", "graph", root, "attention", includeResolved] as const,
  placements: (root: string, choice: string) =>
    ["factory", "graph", root, "placements", choice] as const,
  places: ["factory", "places"] as const,
  repos: ["factory", "repos"] as const,
  environments: ["factory", "environments"] as const,
};

function useSchemaResponse<T>(select: (r: GetSchemaResponse) => T) {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.schema,
    queryFn: () => client.getSchema({}),
    staleTime: Number.POSITIVE_INFINITY,
    select,
  });
}

const selectSchema = (r: GetSchemaResponse) => r.schema;
const selectRegistry = (r: GetSchemaResponse) => schemaRegistry(r.fileDescriptorSet);

/** The server's schema: kinds, edge kinds, gate conditions and task
 * extensions, with their display metadata. */
export function useSchema() {
  return useSchemaResponse(selectSchema);
}

/** A registry with every payload type the server's extensions register,
 * from GetSchema's descriptors; the built-in types until it loads. */
export function usePayloadRegistry(): Registry {
  return useSchemaResponse(selectRegistry).data ?? payloadRegistry;
}

export function useGraphs() {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.graphs,
    queryFn: async () => (await client.listGraphs({})).graphs,
  });
}

export function useGraph(root: string | undefined) {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.graph(root ?? ""),
    queryFn: () => client.getGraph({ root: root ?? "" }),
    enabled: !!root,
  });
}

/** The plan's lifecycle: its phase, the submitted and approved revisions,
 * its approval item, a return's notes. */
export function usePlanState(root: string | undefined) {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.plan(root ?? ""),
    queryFn: async (): Promise<PlanState | undefined> =>
      (await client.getPlanState({ root: root ?? "" })).plan,
    enabled: !!root,
  });
}

export function useRevisions(root: string | undefined) {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.revisions(root ?? ""),
    queryFn: async () => (await client.listRevisions({ root: root ?? "" })).revisions,
    enabled: !!root,
  });
}

/** A revision's tree and text; `hash` empty for the current one. */
export function useRevision(root: string | undefined, hash: string | undefined) {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.revision(root ?? "", hash ?? ""),
    queryFn: () => client.getRevision({ root: root ?? "", rootHash: hash ?? "" }),
    enabled: !!root && hash !== undefined,
    // A revision with a hash never changes.
    staleTime: hash ? Number.POSITIVE_INFINITY : 0,
  });
}

export function useDiff(root: string | undefined, base: string, target: string, compact: boolean) {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.diff(root ?? "", base, target, compact),
    queryFn: async () =>
      (await client.diffRevisions({ root: root ?? "", base, target, compact })).entries,
    enabled: !!root && !!target,
  });
}

export function useAnnotations(root: string | undefined, node: string | undefined) {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.annotations(root ?? "", node ?? ""),
    queryFn: async () => (await client.listAnnotations({ node: node ?? "" })).annotations,
    enabled: !!root && !!node,
  });
}

export function useRuns(root: string | undefined) {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.runs(root ?? ""),
    queryFn: async () => (await client.listRuns({ root: root ?? "" })).runs,
    enabled: !!root,
  });
}

/** The places of every capped environment, across graphs: who holds them and
 * who waits, in line. Only fetched while `enabled` (a run on screen waits),
 * and polled then, since runs in other graphs move the line without this
 * graph's watch seeing it. */
export function usePlaces(enabled: boolean, pollMs = 10_000) {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.places,
    queryFn: async () => (await client.listPlaces({})).environments,
    enabled,
    refetchInterval: enabled ? pollMs : false,
  });
}

/** Where a watch is: on a stream (or opening its first), or between streams
 * after one ended. */
export type WatchStatus = "live" | "reconnecting";

export interface WatchOptions {
  /** The wait before the first reconnect, doubled after each failed one, up
   * to `maxMs`; reset once a stream delivers a message. */
  backoff?: { initialMs?: number; maxMs?: number };
}

/** The wait before reconnect `attempt` (0-based): exponential, capped, with
 * up to a fifth of jitter so clients behind one proxy don't return in step. */
export function backoffDelay(
  attempt: number,
  { initialMs = 500, maxMs = 30_000 }: NonNullable<WatchOptions["backoff"]> = {},
  random: () => number = Math.random,
): number {
  const base = Math.min(maxMs, initialMs * 2 ** attempt);
  return Math.round(base * (1 - 0.2 * random()));
}

function sleep(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    const t = setTimeout(resolve, ms);
    signal.addEventListener(
      "abort",
      () => {
        clearTimeout(t);
        resolve();
      },
      { once: true },
    );
  });
}

/** Invalidate the graph's queries whenever the server reports a change.
 *
 * A stream ends when a proxy or the server restarts. The watch then
 * reconnects with backoff, and on the first message of every stream after the
 * first it refetches the graph, its runs, revisions and annotations, and the
 * places, so whatever changed while it was away shows. */
export function useWatchGraph(root: string | undefined, options: WatchOptions = {}): WatchStatus {
  const client = useFactoryClient();
  const qc = useQueryClient();
  // Only a reconnect changes it, so a healthy watch never re-renders its host.
  const [reconnecting, setReconnecting] = useState(false);
  const initialMs = options.backoff?.initialMs;
  const maxMs = options.backoff?.maxMs;
  useEffect(() => {
    if (!root) return;
    setReconnecting(false);
    const abort = new AbortController();
    const refetch = async () => {
      await qc.invalidateQueries({ queryKey: keys.graph(root) });
      await qc.invalidateQueries({ queryKey: keys.graphs });
      await qc.invalidateQueries({ queryKey: keys.places });
    };
    (async () => {
      let last: string | undefined;
      let attempt = 0;
      let streams = 0;
      while (!abort.signal.aborted) {
        let first = true;
        try {
          for await (const change of client.watchGraph({ root }, { signal: abort.signal })) {
            const tag = `${change.revision}:${change.sequence}`;
            if (first) {
              first = false;
              attempt = 0;
              setReconnecting(false);
              // A reconnect: changes made meanwhile never reached this
              // client, and a restarted server may count anew, so the tag
              // can't tell. Refetch everything.
              if (streams > 0) await refetch();
              streams += 1;
            } else if (tag !== last) {
              await qc.invalidateQueries({ queryKey: keys.graph(root) });
              await qc.invalidateQueries({ queryKey: keys.graphs });
            }
            if (change.change.case === "plan") {
              qc.setQueryData(keys.plan(root), change.change.value);
            }
            if (change.change.case === "run") {
              // Patch the run in place so the canvas updates before the refetch.
              const run = change.change.value;
              qc.setQueryData<Run[]>(keys.runs(root), (runs) =>
                runs ? [...runs.filter((r) => r.ref !== run.ref), run] : runs,
              );
              await qc.invalidateQueries({ queryKey: keys.places });
            }
            last = tag;
          }
        } catch {
          // The stream failed (or was aborted on unmount): reconnect below.
        }
        if (abort.signal.aborted) break;
        setReconnecting(true);
        await sleep(backoffDelay(attempt, { initialMs, maxMs }), abort.signal);
        attempt += 1;
      }
    })();
    return () => abort.abort();
  }, [client, qc, root, initialMs, maxMs]);
  return reconnecting ? "reconnecting" : "live";
}

/** The write operations on one graph. Each invalidates the graph after. */
export function useGraphMutations(root: string | undefined) {
  const client = useFactoryClient();
  const qc = useQueryClient();
  const settle = async () => {
    if (!root) return;
    await qc.invalidateQueries({ queryKey: keys.graph(root) });
    await qc.invalidateQueries({ queryKey: keys.graphs });
  };
  const onSettled = settle;
  type Ref = Pick<Edge, "kind" | "from" | "to">;
  const createNode = useMutation({
    mutationFn: (a: {
      parent: string;
      kind: string;
      spec: MessageInitShape<typeof NodeSpecSchema>;
    }) => client.createNode({ parent: a.parent, kind: a.kind, spec: a.spec }),
    onSettled,
  });
  const updateNode = useMutation({
    mutationFn: (a: { ref: string; spec: NodeSpec; etag: string }) =>
      client.updateNode({ ref: a.ref, spec: a.spec, etag: a.etag }),
    onSettled,
  });
  const moveNode = useMutation({
    mutationFn: (a: { ref: string; newParent: string }) => client.moveNode(a),
    onSettled,
  });
  const deleteNode = useMutation({
    mutationFn: (a: { ref: string; recursive: boolean }) => client.deleteNode(a),
    onSettled,
  });
  const addEdge = useMutation({ mutationFn: (edge: Ref) => client.addEdge({ edge }), onSettled });
  const removeEdge = useMutation({
    mutationFn: (edge: Ref) => client.removeEdge({ edge }),
    onSettled,
  });
  const setPhase = useMutation({
    mutationFn: (a: { ref: string; phase: Phase }) => client.setPhase(a),
    onSettled,
  });
  /** Approve a revision without starting anything: an executing plan's
   * amendment. A submitted plan is approved and started with `approvePlan`. */
  const approve = useMutation({
    mutationFn: (rootHash: string) => client.approveRevision({ root: root ?? "", rootHash }),
    onSettled,
  });
  /** Hand the plan in for approval at its current revision. */
  const submitPlan = useMutation({
    mutationFn: (a: { note: string }) => client.submitPlan({ root: root ?? "", note: a.note }),
    onSettled,
  });
  /** Approve the submitted revision and start it, in one step. */
  const approvePlan = useMutation({
    mutationFn: (a: {
      revision: string;
      choice?: MessageInitShape<typeof PlacementChoiceSchema>;
    }) => client.approvePlan({ root: root ?? "", revision: a.revision, choice: a.choice }),
    onSettled,
  });
  /** Send the submitted plan back with notes. */
  const returnPlan = useMutation({
    mutationFn: (a: { revision: string; notes: string }) =>
      client.returnPlan({ root: root ?? "", revision: a.revision, notes: a.notes }),
    onSettled,
  });
  return {
    createNode,
    updateNode,
    moveNode,
    deleteNode,
    addEdge,
    removeEdge,
    setPhase,
    approve,
    submitPlan,
    approvePlan,
    returnPlan,
  };
}

/** One run of a graph (GetRun). Under the graph's keys, so its watch
 * refetches it. */
export function useRun(root: string | undefined, run: string | undefined) {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.run(root ?? "", run ?? ""),
    queryFn: async () => (await client.getRun({ root: root ?? "", run: run ?? "" })).run,
    enabled: !!root && !!run,
  });
}

/** An attention item with the graph it's on: items don't name their root,
 * and the views need it (an approval's diff, a link to a node or a run). */
export interface InboxItem {
  root: string;
  item: Attention;
}

export interface AttentionOptions {
  /** How often to refetch, since the inbox spans every graph and no one
   * watch sees them all. 15 s by default. */
  pollMs?: number;
}

/** The inbox: every graph's attention items (open ones, or every one with
 * `includeResolved`), newest first. One ListAttention per graph, so each item
 * knows its root, refetched on a timer and when the window regains focus. */
export function useAttention(includeResolved: boolean, { pollMs = 15_000 }: AttentionOptions = {}) {
  const client = useFactoryClient();
  const graphs = useGraphs();
  const roots = useMemo(
    () => (graphs.data ?? []).flatMap((g) => (g.root?.ref ? [g.root.ref] : [])),
    [graphs.data],
  );
  const inbox = useQueries({
    queries: roots.map((root) => ({
      queryKey: keys.attention(root, includeResolved),
      queryFn: async () => (await client.listAttention({ root, includeResolved })).items,
      refetchInterval: pollMs,
      refetchOnWindowFocus: true,
    })),
    combine: (results) => {
      const items: InboxItem[] = [];
      results.forEach((r, i) => {
        for (const item of r.data ?? []) items.push({ root: roots[i] as string, item });
      });
      const at = (x: InboxItem) => Number(x.item.createdAt?.seconds ?? 0n);
      items.sort((a, b) => at(b) - at(a) || b.item.ref.localeCompare(a.item.ref));
      return {
        items,
        isLoading: results.some((r) => r.isLoading),
        error: results.find((r) => r.error)?.error ?? null,
      };
    },
  });
  return {
    ...inbox,
    isLoading: graphs.isLoading || inbox.isLoading,
    error: graphs.error ?? inbox.error,
  };
}

/** Resolving inbox items. `cancelRun` ends an item's run first, for the
 * kinds whose cancel the reconciler doesn't act on (a stalled run, a review
 * escalation). Each invalidates the item's graph. */
export function useAttentionMutations() {
  const client = useFactoryClient();
  const qc = useQueryClient();
  const settle = async (root: string) => {
    await qc.invalidateQueries({ queryKey: keys.graph(root) });
  };
  return useMutation({
    mutationFn: async (a: {
      root: string;
      ref: string;
      resolution: Resolution;
      comment: string;
      content?: JsonObject;
      /** Cancel this run (with the comment as the reason) before resolving. */
      cancelRun?: string;
      /** A submitted plan's approval, decided through the plan's lifecycle:
       * accepting approves and starts it (`ApprovePlan`), declining returns
       * it with the comment as its notes (`ReturnPlan`). */
      plan?: { revision: string };
    }): Promise<Attention | undefined> => {
      if (a.plan) {
        if (a.resolution === Resolution.ACCEPT)
          await client.approvePlan({ root: a.root, revision: a.plan.revision });
        else await client.returnPlan({ root: a.root, revision: a.plan.revision, notes: a.comment });
        return undefined;
      }
      if (a.cancelRun) await client.cancelRun({ run: a.cancelRun, reason: a.comment });
      return (
        await client.resolveAttention({
          ref: a.ref,
          resolution: a.resolution,
          comment: a.comment,
          content: a.content,
        })
      ).item;
    },
    onSettled: async (_d, _e, a) => {
      await settle(a.root);
      if (a.plan) await qc.invalidateQueries({ queryKey: keys.graphs });
    },
  });
}

/** Pause, resume, retry and cancel a run of `root`. Each invalidates the
 * graph, so the run and its inbox items refetch. */
export function useRunMutations(root: string | undefined) {
  const client = useFactoryClient();
  const qc = useQueryClient();
  const onSettled = async () => {
    if (root) await qc.invalidateQueries({ queryKey: keys.graph(root) });
  };
  const pause = useMutation({
    mutationFn: (a: { run: string; reason: string }) => client.pauseRun(a),
    onSettled,
  });
  const resume = useMutation({
    mutationFn: (run: string) => client.resumeRun({ run }),
    onSettled,
  });
  const retry = useMutation({ mutationFn: (run: string) => client.retryRun({ run }), onSettled });
  const cancel = useMutation({
    mutationFn: (a: { run: string; reason: string }) => client.cancelRun(a),
    onSettled,
  });
  return { pause, resume, retry, cancel };
}

/** How long after a refresh the inbox is read once more: the reconciler's
 * pass that the refresh woke completes the run and resolves its items. */
export const REFRESH_SETTLE_MS = 1_500;

/** Re-read a run's PRs from the code host (RefreshPullRequests), then the
 * graph `root` (its runs and inbox items) at once and again
 * `REFRESH_SETTLE_MS` later. */
export function useRefreshPullRequests(root: string | undefined) {
  const client = useFactoryClient();
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (run: string) => client.refreshPullRequests({ run }),
    onSettled: async () => {
      if (!root) return;
      await qc.invalidateQueries({ queryKey: keys.graph(root) });
      setTimeout(
        () => void qc.invalidateQueries({ queryKey: keys.graph(root) }),
        REFRESH_SETTLE_MS,
      );
    },
  });
}

/** While `armed`, re-read `run`'s PRs each time the window regains focus
 * (or the page becomes visible again): a person who left for the code host
 * to merge comes back to a card that's gone. A failed refresh (no code host
 * on the server) is left alone; the inbox's own poll still catches up. */
export function useRefreshOnFocus(
  root: string | undefined,
  run: string | undefined,
  armed: boolean,
) {
  const refresh = useRefreshPullRequests(root);
  const { mutate } = refresh;
  // Coming back fires both events; one refresh at a time.
  const busy = useRef(false);
  useEffect(() => {
    if (!armed || !run) return;
    const onFocus = () => {
      if (document.visibilityState === "hidden" || busy.current) return;
      busy.current = true;
      mutate(run, {
        onSettled: () => {
          busy.current = false;
        },
      });
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onFocus);
    return () => {
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onFocus);
    };
  }, [armed, run, mutate]);
  return refresh;
}

/** The repos plans may target (ListRepos). */
export function useRepos() {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.repos,
    queryFn: async () => (await client.listRepos({})).repos,
    staleTime: 60_000,
  });
}

/** The environments sessions run in, and the registry's default. */
export function useEnvironments() {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.environments,
    queryFn: () => client.listEnvironments({}),
    staleTime: 60_000,
  });
}

/** Where each session of `root` would run under `choice` (a dry run of
 * StartExecution's check). */
export function usePlacements(
  root: string | undefined,
  choice: MessageInitShape<typeof PlacementChoiceSchema>,
  enabled = true,
) {
  const client = useFactoryClient();
  return useQuery({
    queryKey: keys.placements(root ?? "", JSON.stringify(choice)),
    queryFn: () => client.resolvePlacements({ root: root ?? "", choice }),
    enabled: enabled && !!root,
  });
}
