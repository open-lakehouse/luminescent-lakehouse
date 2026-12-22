// An in-memory factory.v1 service for tests and Storybook, served through
// `createRouterTransport`, so components run against the same client and
// transport seam they use in production.
//
// It mirrors the server's behavior closely enough to drive the UI: writes,
// a revision per content change, a keyed tree diff, drift and the ready set.
// It is not the server: its hash is FNV-1a, not SHA-256, and it checks only
// the rules the UI exercises (one parent, no cycles, allowed child kinds).

import {
  create,
  createFileRegistry,
  type DescMessage,
  isMessage,
  type JsonObject,
  type MessageInitShape,
  toBinary,
} from "@bufbuild/protobuf";
import {
  type Any,
  anyPack,
  FieldDescriptorProto_Label,
  FieldDescriptorProto_Type,
  type FileDescriptorProto,
  FileDescriptorProtoSchema,
  FileDescriptorSetSchema,
  type Timestamp,
  timestampNow,
} from "@bufbuild/protobuf/wkt";
import {
  Code,
  ConnectError,
  createConnectRouter,
  createRouterTransport,
  type Transport,
} from "@connectrpc/connect";
import { createFetchHandler } from "@connectrpc/connect/protocol";
import { createFactoryClient, type FactoryClient } from "./client.js";
import {
  ChangeKind,
  type DiffEntry,
  DiffEntrySchema,
  FactoryService,
  type MerkleNode,
  MerkleNodeSchema,
  Resolution,
  type Revision,
  RevisionSchema,
  type TextSection,
  TextSectionSchema,
} from "./gen/factory/v1/service_pb.js";
import {
  AmendmentDetailSchema,
  ArtifactSource,
  AskDetailSchema,
  type Attention,
  AttentionKind,
  AttentionSchema,
  type Environment,
  EnvironmentSchema,
  type NodePlacement,
  NodePlacementSchema,
  OmnigentSessionSchema,
  type PlacementChoice,
  PlacementSource,
  type Profile,
  ProfileSchema,
  ProposalDetailSchema,
  type Repo,
  RepoSchema,
  StepKind,
  StepState,
  SubSessionSchema,
} from "./gen/factory/workgraph/v1/execution_pb.js";
import {
  type Condition,
  ConditionSchema,
  type Edge,
  EdgeSchema,
  type Node,
  NodeMetadataSchema,
  NodeSchema,
  type NodeSpec,
  NodeSpecSchema,
  NodeStatusSchema,
  type PayloadKind,
  PayloadKindSchema,
  Phase,
  type Schema,
  SchemaSchema,
  Topology,
} from "./gen/factory/workgraph/v1/graph_pb.js";
import {
  DecisionSchema,
  GateSchema,
  PlanSchema,
  PrMergedSchema,
  TaskSchema,
} from "./gen/factory/workgraph/v1/kinds_pb.js";
import {
  type Annotation,
  AnnotationSchema,
  LearningSchema,
  PauseInfoSchema,
  PlanPhase,
  type PlanState,
  PlanStateSchema,
  type Run,
  RunSchema,
  RunState,
} from "./gen/factory/workgraph/v1/records_pb.js";
import {
  builtinFiles,
  CONDITION,
  EDGE,
  fileDescriptorSet,
  KIND,
  packPayload,
  shortKind,
  unpackPayload,
} from "./kinds.js";

/** The server's built-in schema: the built-in extension's kinds and gate
 * conditions, as factory-core's `builtin` module registers them. */
export function builtinSchema(): Schema {
  const items = [KIND.task, KIND.decision, KIND.gate];
  const ext = "builtin";
  const display = (icon: string, tone: string, cardFields: string[] = []) => ({
    icon,
    tone,
    cardFields,
  });
  return create(SchemaSchema, {
    nodeKinds: [
      {
        kind: KIND.plan,
        displayName: "Plan",
        root: true,
        allowedChildKinds: items,
        extension: ext,
        display: display("map", "violet", ["goal"]),
      },
      {
        kind: KIND.task,
        displayName: "Task",
        allowedChildKinds: items,
        extension: ext,
        display: display("list-checks", "sky", ["repo"]),
      },
      {
        kind: KIND.decision,
        displayName: "Decision",
        allowedChildKinds: [],
        extension: ext,
        display: display("split", "amber", ["outcome"]),
      },
      {
        kind: KIND.gate,
        displayName: "Gate",
        allowedChildKinds: [],
        extension: ext,
        display: display("hourglass", "slate"),
      },
    ],
    gateConditions: [
      { typeUrl: CONDITION.prMerged, displayName: "PR merged", extension: ext },
      { typeUrl: CONDITION.human, displayName: "Person", extension: ext },
      { typeUrl: CONDITION.notBefore, displayName: "Not before", extension: ext },
    ],
    edgeKinds: [
      {
        name: EDGE.childOf,
        inverse: "parent_of",
        topology: Topology.TREE,
        fromKinds: items,
        hashed: true,
      },
      {
        name: EDGE.blockedBy,
        inverse: "blocks",
        topology: Topology.DAG,
        fromKinds: items,
        toKinds: items,
        hashed: true,
      },
      { name: EDGE.relatesTo, inverse: "relates_to", topology: Topology.NETWORK },
      {
        name: EDGE.discoveredFrom,
        inverse: "led_to",
        topology: Topology.NETWORK,
        fromKinds: items,
        toKinds: items,
      },
    ],
  });
}

interface StoredRevision {
  revision: Revision;
  tree: MerkleNode;
  text: string;
  sections: TextSection[];
}

interface GraphState {
  root: string;
  nodes: Map<string, Node>;
  edges: Edge[];
  revisions: StoredRevision[];
  approved?: string;
  annotations: Annotation[];
  runs: Run[];
  attention: Attention[];
  /** The plan's lifecycle record, once a transition wrote one. */
  plan?: PlanState;
}

/** A ResolveAttention request, as the fake received it. */
export interface ResolutionCall {
  ref: string;
  /** The server's name for it: `accept`, `decline`, `retry`, `dismiss`,
   * `resume`, `cancel`, `drop` or `take_over`. */
  resolution: string;
  comment: string;
  content?: JsonObject;
}

/** A run-control request (PauseRun, ResumeRun, CancelRun, RetryRun,
 * StartRun, RefreshPullRequests), as the fake received it. */
export interface RunCall {
  method: "pauseRun" | "resumeRun" | "cancelRun" | "retryRun" | "startRun" | "refreshPullRequests";
  /** The run's ref; for StartRun, the node's. */
  run: string;
  reason?: string;
}

const RESOLUTION_NAME: Partial<Record<Resolution, string>> = {
  [Resolution.ACCEPT]: "accept",
  [Resolution.DECLINE]: "decline",
  [Resolution.RETRY]: "retry",
  [Resolution.DISMISS]: "dismiss",
  [Resolution.RESUME]: "resume",
  [Resolution.CANCEL]: "cancel",
  [Resolution.DROP]: "drop",
  [Resolution.TAKE_OVER]: "take_over",
};

const LIVE = [RunState.QUEUED, RunState.WORKING, RunState.INPUT_REQUIRED, RunState.PAUSED];

function fnv(s: string): string {
  // 64-bit FNV-1a as two 32-bit halves: deterministic, not cryptographic.
  let h1 = 0x811c9dc5;
  let h2 = 0xcbf29ce4;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    h1 = Math.imul(h1 ^ c, 0x01000193) >>> 0;
    h2 = Math.imul(h2 ^ c, 0x01000193) >>> 0;
  }
  return h1.toString(16).padStart(8, "0") + h2.toString(16).padStart(8, "0");
}

function bytesKey(spec: NodeSpec | undefined): string {
  if (!spec?.payload) return "";
  return Array.from(spec.payload.value, (b) => b.toString(16).padStart(2, "0")).join("");
}

/** The conditions a node's live run gives it, as the core derives them:
 * the run's state, so a queued run never reads as running. */
function runConditions(run: Run): Condition[] {
  const out: Condition[] = [];
  if (run.state === RunState.QUEUED) {
    if (run.waiting)
      out.push(
        create(ConditionSchema, {
          type: "Queued",
          status: true,
          reason: "WaitingForPlace",
          message: `waiting for a place in ${run.waiting.environment}`,
        }),
      );
    else if (run.steps.length === 0 && run.leaseHolder)
      out.push(
        create(ConditionSchema, {
          type: "Starting",
          status: true,
          reason: "CreatingSession",
          message: run.lastError?.message ?? "its session is being created",
        }),
      );
    else
      out.push(
        create(ConditionSchema, {
          type: "Queued",
          status: true,
          reason: "RunQueued",
          message: "the run waits for the reconciler",
        }),
      );
  } else {
    out.push(create(ConditionSchema, { type: "Running", status: true, reason: "LiveRun" }));
  }
  if (run.inbox)
    out.push(
      create(ConditionSchema, {
        type: "WaitingOnInbox",
        status: true,
        reason: "OpenItems",
        message: `${run.inbox.items.length} item(s) wait on a person`,
      }),
    );
  return out;
}

/** Whether `item` asks for a submitted plan's approval, not an amendment's. */
function isSubmission(item: Attention, root: string): boolean {
  return (
    item.node === root &&
    item.kind === AttentionKind.APPROVAL &&
    item.detail?.typeUrl !== `type.googleapis.com/${AmendmentDetailSchema.typeName}`
  );
}

/** What the fake service holds. Exposed for tests that assert on it. */
export class FakeFactory {
  readonly schema = builtinSchema();
  /** Descriptors of payload types beyond the built-in ones, as an
   * extension's would arrive in GetSchema. */
  readonly extraFiles: FileDescriptorProto[] = [];
  readonly graphs = new Map<string, GraphState>();
  private nextId = 1;
  private sequence = 0n;
  private listeners = new Set<(root: string) => void>();
  /** The open WatchGraph streams' drop hooks (see `dropWatches`). */
  readonly drops = new Set<(error?: Error) => void>();
  actor = "operator";
  /** Each capped environment's `max_sessions`, as the registry's would be. */
  readonly caps = new Map<string, number>();
  /** How many WatchGraph streams were opened, all told. */
  watchCount = 0;
  /** The registries ListRepos, ListEnvironments and ListProfiles serve. */
  repos: Repo[] = [];
  environments: Environment[] = [];
  defaultEnvironment = "";
  profiles: Profile[] = [];
  /** Every ResolveAttention, in order. */
  readonly resolutions: ResolutionCall[] = [];
  /** Every run-control call, in order. */
  readonly runCalls: RunCall[] = [];
  /** The code host's side of PRs, by URL: what a person did on GitHub
   * (`mergeOnHost`) that the runs show only after `RefreshPullRequests`. */
  readonly codeHost = new Map<
    string,
    { state?: string; checks?: string; reviewDecision?: string }
  >();
  /** Every StartExecution, in order. */
  readonly executions: { root: string; revision: string; choice?: PlacementChoice }[] = [];
  /** A method name (`approveRevision`) to the error its next call fails
   * with, once: a server failing partway through a flow. */
  readonly failures = new Map<string, Error>();

  /** Register an extension's payload types, as a server built with it
   * would: its descriptors, and its task extensions and gate conditions. */
  extend(ext: {
    files: FileDescriptorProto[];
    taskExtensions?: MessageInitShape<typeof PayloadKindSchema>[];
    gateConditions?: MessageInitShape<typeof PayloadKindSchema>[];
  }) {
    this.extraFiles.push(...ext.files);
    const kind = (k: MessageInitShape<typeof PayloadKindSchema>): PayloadKind =>
      create(PayloadKindSchema, k);
    this.schema.taskExtensions.push(...(ext.taskExtensions ?? []).map(kind));
    this.schema.gateConditions.push(...(ext.gateConditions ?? []).map(kind));
  }

  /** The encoded descriptor set GetSchema returns. */
  descriptors(): Uint8Array {
    const set = fileDescriptorSet(builtinFiles);
    set.file.push(...this.extraFiles);
    return toBinary(FileDescriptorSetSchema, set);
  }

  private id(): string {
    return `mem:${String(this.nextId++).padStart(6, "0")}`;
  }

  private now(): Timestamp {
    return timestampNow();
  }

  graphOf(ref: string): GraphState {
    for (const g of this.graphs.values()) if (g.nodes.has(ref)) return g;
    throw new ConnectError(`no node ${ref}`, Code.NotFound);
  }

  private childrenOf(g: GraphState, ref: string): string[] {
    return g.edges
      .filter((e) => e.kind === EDGE.childOf && e.to === ref)
      .map((e) => e.from)
      .sort();
  }

  private descendants(g: GraphState, ref: string): string[] {
    const out: string[] = [];
    const stack = this.childrenOf(g, ref);
    while (stack.length) {
      const n = stack.pop() as string;
      out.push(n);
      stack.push(...this.childrenOf(g, n));
    }
    return out;
  }

  // --- canonical forms ---------------------------------------------------

  tree(g: GraphState): MerkleNode {
    const build = (ref: string): MerkleNode => {
      const n = g.nodes.get(ref) as Node;
      const blockers = g.edges
        .filter((e) => e.kind === EDGE.blockedBy && e.from === ref)
        .map((e) => e.to)
        .sort();
      const nodeHash = fnv(
        [n.kind, n.spec?.title.trim(), n.spec?.body.trim(), bytesKey(n.spec), ...blockers].join(
          "\0",
        ),
      );
      const children = this.childrenOf(g, ref).map(build);
      const subtreeHash = children.length
        ? fnv([nodeHash, ...children.map((c) => c.subtreeHash)].join("\0"))
        : nodeHash;
      return create(MerkleNodeSchema, {
        key: ref,
        kind: shortKind(n.kind),
        nodeHash,
        subtreeHash,
        label: n.spec?.title ?? "",
        children,
        attrs: { title: n.spec?.title ?? "", kind: shortKind(n.kind) },
      });
    };
    return build(g.root);
  }

  private render(g: GraphState): { text: string; sections: TextSection[] } {
    const lines: string[] = [];
    const sections: TextSection[] = [];
    const walk = (ref: string, depth: number) => {
      const n = g.nodes.get(ref) as Node;
      if (lines.length) lines.push("");
      const start = lines.length + 1;
      lines.push(`${"#".repeat(Math.min(depth, 6))} ${shortKind(n.kind)}: ${n.spec?.title ?? ""}`);
      const blockers = g.edges.filter((e) => e.kind === EDGE.blockedBy && e.from === ref);
      if (blockers.length) {
        lines.push(`blocked by: ${blockers.map((e) => g.nodes.get(e.to)?.spec?.title).join("; ")}`);
      }
      const payload = unpackPayload(n.spec?.payload) as Record<string, unknown> | undefined;
      for (const [k, v] of Object.entries(payload ?? {})) {
        if (k === "$typeName" || k === "$unknown") continue;
        if (Array.isArray(v)) {
          if (v.length === 0) continue;
          lines.push(`${k}:`, ...v.map((x) => `- ${String(x)}`));
        } else if (v !== "" && v !== undefined) lines.push(`${k}: ${String(v)}`);
      }
      if (n.spec?.body) lines.push("", ...n.spec.body.trim().split("\n"));
      sections.push(
        create(TextSectionSchema, { key: ref, startLine: start, endLine: lines.length }),
      );
      for (const c of this.childrenOf(g, ref)) walk(c, depth + 1);
    };
    walk(g.root, 1);
    return { text: `${lines.join("\n")}\n`, sections };
  }

  private record(g: GraphState): string {
    const tree = this.tree(g);
    const last = g.revisions.at(-1);
    if (last?.tree.subtreeHash === tree.subtreeHash) return tree.subtreeHash;
    const changes: Record<string, number> = {};
    for (const e of compact(diff(last?.tree, tree), last?.tree, tree)) {
      const name = changeName(e.change);
      changes[name] = (changes[name] ?? 0) + 1;
    }
    const { text, sections } = this.render(g);
    g.revisions.push({
      revision: create(RevisionSchema, {
        rootHash: tree.subtreeHash,
        parentRootHash: last?.revision.rootHash ?? "",
        sequence: BigInt(g.revisions.length + 1),
        provenance: { actor: this.actor, via: "control-room" },
        createdAt: this.now(),
        changes,
      }),
      tree,
      text,
      sections,
    });
    return tree.subtreeHash;
  }

  private changed(g: GraphState) {
    const hash = this.record(g);
    this.reopen(g, hash);
    this.sequence += 1n;
    for (const l of this.listeners) l(g.root);
  }

  // --- the plan's lifecycle ----------------------------------------------

  /** The plan's lifecycle, as the server keeps it: the record, or for a
   * graph without one, what its execution and approvals say. */
  planState(root: string): PlanState {
    const g = this.graphs.get(root);
    if (!g) throw new ConnectError(`no graph ${root}`, Code.NotFound);
    if (g.plan) return g.plan;
    const executed = [...this.executions].reverse().find((e) => e.root === root);
    if (executed)
      return create(PlanStateSchema, {
        root,
        phase: PlanPhase.EXECUTING,
        approvedRevision: executed.revision,
      });
    const open = g.attention.find((a) => !(a.resolved && a.applied) && isSubmission(a, root));
    if (open)
      return create(PlanStateSchema, {
        root,
        phase: PlanPhase.SUBMITTED,
        submittedRevision: this.tree(g).subtreeHash,
        approval: open.ref,
      });
    if (g.approved && g.approved === this.tree(g).subtreeHash)
      return create(PlanStateSchema, {
        root,
        phase: PlanPhase.SUBMITTED,
        submittedRevision: g.approved,
      });
    return create(PlanStateSchema, { root, phase: PlanPhase.DRAFT });
  }

  private transition(g: GraphState, state: PlanState) {
    g.plan = create(PlanStateSchema, {
      root: g.root,
      phase: state.phase,
      submittedRevision: state.submittedRevision,
      approval: state.approval,
      approvedRevision: state.approvedRevision,
      notes: state.notes,
      changedAt: this.now(),
      changedBy: { actor: this.actor, via: "control-room" },
    });
    this.touch(g);
    return g.plan;
  }

  /** Resolve an item as a transition does: applied, nothing left to do. */
  private settle(g: GraphState, ref: string, resolution: string, comment: string) {
    g.attention = g.attention.map((a) =>
      a.ref !== ref
        ? a
        : create(AttentionSchema, {
            ...a,
            ...(a.resolved
              ? {}
              : {
                  resolved: true,
                  resolution,
                  comment,
                  resolvedBy: this.actor,
                  resolvedAt: this.now(),
                }),
            applied: true,
          }),
    );
  }

  /** A content write to a submitted (or returned) plan: back to a draft,
   * its approval withdrawn. */
  private reopen(g: GraphState, hash: string) {
    const state = g.plan;
    if (!state || state.submittedRevision === hash) return;
    if (state.phase === PlanPhase.SUBMITTED) {
      if (state.approval)
        this.settle(g, state.approval, "withdrawn", "the plan changed after it was submitted");
      g.plan = create(PlanStateSchema, { ...state, phase: PlanPhase.DRAFT, approval: "" });
    } else if (state.phase === PlanPhase.RETURNED) {
      g.plan = create(PlanStateSchema, { ...state, phase: PlanPhase.DRAFT });
    }
  }

  /** SubmitPlan: SUBMITTED at the current revision, with one approval item. */
  submitPlan(root: string, note: string) {
    const g = this.graphs.get(root);
    if (!g) throw new ConnectError(`no graph ${root}`, Code.NotFound);
    const state = this.planState(root);
    const revision = this.record(g);
    if (state.phase === PlanPhase.SUBMITTED) {
      const open = g.attention.find((a) => a.ref === state.approval && !a.resolved);
      if (open && state.submittedRevision === revision) return { plan: state, approval: open };
      if (open) this.settle(g, open.ref, "withdrawn", "");
    } else if (
      state.phase !== PlanPhase.DRAFT &&
      state.phase !== PlanPhase.RETURNED &&
      state.phase !== PlanPhase.UNSPECIFIED
    ) {
      throw new ConnectError(`the plan ${root} is past approval`, Code.FailedPrecondition);
    }
    const title = g.nodes.get(root)?.spec?.title ?? "";
    const approval = this.raise({
      kind: AttentionKind.APPROVAL,
      node: root,
      summary: `Review the plan ${title} at revision ${revision.slice(0, 12)}`,
    });
    const plan = this.transition(g, {
      ...state,
      phase: PlanPhase.SUBMITTED,
      submittedRevision: revision,
      approval: approval.ref,
      notes: note,
    });
    return { plan, approval };
  }

  /** ApprovePlan: approve the submitted revision and start it, refused (with
   * nothing written) unless it's submitted at `revision` and placeable. */
  approvePlan(root: string, revision: string, choice: PlacementChoice | undefined) {
    const g = this.graphs.get(root);
    if (!g) throw new ConnectError(`no graph ${root}`, Code.NotFound);
    const state = this.planState(root);
    if (state.phase !== PlanPhase.SUBMITTED)
      throw new ConnectError(`the plan ${root} isn't submitted`, Code.FailedPrecondition);
    if (state.submittedRevision !== revision)
      throw new ConnectError(
        `${revision} isn't the submitted revision (${state.submittedRevision})`,
        Code.FailedPrecondition,
      );
    const problems = this.placements(root, choice).filter((p) => p.problem);
    if (problems.length)
      throw new ConnectError(
        `can't place every session: ${problems.map((p) => `${p.node} ${p.role}: ${p.problem}`).join("; ")}`,
        Code.FailedPrecondition,
      );
    if (g.approved !== revision) this.approve(root, revision);
    const placements = this.startExecution(root, revision, choice);
    if (state.approval) this.settle(g, state.approval, "accept", "");
    const plan = this.transition(g, {
      ...state,
      phase: PlanPhase.EXECUTING,
      approvedRevision: revision,
      notes: "",
    });
    return { plan, placements };
  }

  /** ReturnPlan: back with `notes`, its approval item declined with them. */
  returnPlan(root: string, revision: string, notes: string) {
    const g = this.graphs.get(root);
    if (!g) throw new ConnectError(`no graph ${root}`, Code.NotFound);
    if (!notes.trim())
      throw new ConnectError("say what to change: notes are required", Code.InvalidArgument);
    const state = this.planState(root);
    if (state.phase !== PlanPhase.SUBMITTED)
      throw new ConnectError(`the plan ${root} isn't submitted`, Code.FailedPrecondition);
    if (revision && revision !== state.submittedRevision)
      throw new ConnectError(`${revision} isn't the submitted revision`, Code.FailedPrecondition);
    if (state.approval) this.settle(g, state.approval, "decline", notes);
    return this.transition(g, { ...state, phase: PlanPhase.RETURNED, notes });
  }

  /** AbandonPlan: its live runs canceled, its open approvals withdrawn. */
  abandonPlan(root: string, reason: string) {
    const g = this.graphs.get(root);
    if (!g) throw new ConnectError(`no graph ${root}`, Code.NotFound);
    const state = this.planState(root);
    if (state.phase === PlanPhase.ABANDONED) return state;
    g.runs = g.runs.map((r) =>
      LIVE.includes(r.state)
        ? create(RunSchema, { ...r, state: RunState.CANCELED, error: "the plan was abandoned" })
        : r,
    );
    for (const a of g.attention)
      if (!a.resolved && a.node === root && a.kind === AttentionKind.APPROVAL)
        this.settle(g, a.ref, "withdrawn", "the plan was abandoned");
    return this.transition(g, { ...state, phase: PlanPhase.ABANDONED, notes: reason });
  }

  subscribe(listener: (root: string) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  currentSequence(): bigint {
    return this.sequence;
  }

  revision(g: GraphState, hash?: string): StoredRevision {
    const rev = hash
      ? // Not findLast: the desktop, whose Playwright build serves this fake, targets ES2022.
        [...g.revisions].reverse().find((r) => r.revision.rootHash === hash)
      : g.revisions.at(-1);
    if (!rev) throw new ConnectError(`no revision ${hash}`, Code.NotFound);
    return rev;
  }

  drifted(g: GraphState): string[] {
    if (!g.approved) return [];
    const current = this.tree(g);
    if (current.subtreeHash === g.approved) return [];
    const base = this.revision(g, g.approved).tree;
    return compact(diff(base, current), base, current).map((e) => e.key);
  }

  /** The graph's nodes with derived conditions. */
  withConditions(g: GraphState): Node[] {
    const drifted = new Set(this.drifted(g));
    const phase = (r: string) => g.nodes.get(r)?.status?.phase ?? Phase.UNSPECIFIED;
    const resolved = (r: string) => phase(r) === Phase.DONE || phase(r) === Phase.DROPPED;
    const now = Date.now() / 1000;
    return [...g.nodes.values()].map((n) => {
      const conds: Condition[] = [];
      const open = g.edges
        .filter((e) => e.kind === EDGE.blockedBy && e.from === n.ref && !resolved(e.to))
        .map((e) => e.to);
      if (open.length) {
        conds.push(
          create(ConditionSchema, {
            type: "Blocked",
            status: true,
            reason: "OpenBlockers",
            message: `waiting on ${open.map((r) => g.nodes.get(r)?.spec?.title).join(", ")}`,
          }),
        );
      }
      const run = g.runs.find(
        (r) =>
          r.node === n.ref &&
          [RunState.QUEUED, RunState.WORKING, RunState.INPUT_REQUIRED, RunState.PAUSED].includes(
            r.state,
          ),
      );
      // As the core: a run without a lease yet is live; one whose lease
      // ran out has stalled.
      const live = run
        ? run.leaseExpiry === undefined || Number(run.leaseExpiry.seconds) >= now
        : undefined;
      if (live === true && run) {
        conds.push(...runConditions(run));
        if (run?.stage === "in_review" || run?.stage === "fixing")
          conds.push(
            create(ConditionSchema, { type: "InReview", status: true, reason: "RunInReview" }),
          );
        if (run?.stage === "awaiting_merge")
          conds.push(
            create(ConditionSchema, {
              type: "AwaitingMerge",
              status: true,
              reason: "RunAwaitingMerge",
              message: `ready to merge: ${run.artifacts
                .flatMap((a) =>
                  a.artifact.case === "pullRequest" && a.artifact.value.state !== "merged"
                    ? [a.artifact.value.url]
                    : [],
                )
                .join(", ")}`,
            }),
          );
        if (run?.stage === "awaiting_gate")
          conds.push(
            create(ConditionSchema, { type: "AwaitingGate", status: true, reason: "RunAwaiting" }),
          );
      }
      if (live === false)
        conds.push(
          create(ConditionSchema, { type: "Stalled", status: true, reason: "LeaseExpired" }),
        );
      if (drifted.has(n.ref)) {
        conds.push(
          create(ConditionSchema, {
            type: "Drifted",
            status: true,
            reason: "ChangedSinceApproval",
          }),
        );
      }
      if (n.ref !== g.root && !resolved(n.ref)) {
        const openChildren = this.childrenOf(g, n.ref).some((c) => !resolved(c));
        let ready = false;
        let reason = "Dispatchable";
        if (phase(n.ref) !== Phase.APPROVED) reason = "NotApproved";
        else if (open.length) reason = "OpenBlockers";
        else if (run) reason = "HasRun";
        else if (openChildren) reason = "OpenChildren";
        else if (drifted.has(n.ref)) reason = "Drifted";
        else ready = true;
        conds.unshift(create(ConditionSchema, { type: "Ready", status: ready, reason }));
      }
      return create(NodeSchema, {
        ...n,
        status: create(NodeStatusSchema, { phase: phase(n.ref), conditions: conds }),
      });
    });
  }

  // --- writes ------------------------------------------------------------

  createNode(parent: string, kind: string, spec: NodeSpec): Node {
    const nodeKind = this.schema.nodeKinds.find((k) => k.kind === kind);
    if (!nodeKind) throw new ConnectError(`unknown kind ${kind}`, Code.InvalidArgument);
    if (!spec.title.trim()) throw new ConnectError("a node needs a title", Code.InvalidArgument);
    const ref = this.id();
    const node = create(NodeSchema, {
      ref,
      kind,
      spec,
      status: { phase: Phase.PROPOSED },
      metadata: { backend: "memory", etag: "1", createdBy: this.actor, createdAt: this.now() },
    });
    if (!parent) {
      if (!nodeKind.root)
        throw new ConnectError(`${shortKind(kind)} can't be a root`, Code.InvalidArgument);
      const g: GraphState = {
        root: ref,
        nodes: new Map([[ref, node]]),
        edges: [],
        revisions: [],
        annotations: [],
        runs: [],
        attention: [],
      };
      this.graphs.set(ref, g);
      this.changed(g);
      return node;
    }
    const g = this.graphOf(parent);
    const pkind = this.schema.nodeKinds.find((k) => k.kind === g.nodes.get(parent)?.kind);
    if (!pkind?.allowedChildKinds.includes(kind)) {
      throw new ConnectError(
        `a ${shortKind(pkind?.kind ?? "")} can't have a ${shortKind(kind)} child`,
        Code.InvalidArgument,
      );
    }
    if (kind === KIND.task) this.checkRepo(g, spec);
    g.nodes.set(ref, node);
    g.edges.push(create(EdgeSchema, { kind: EDGE.childOf, from: ref, to: parent }));
    this.changed(g);
    return node;
  }

  /** As the core: a task needs a repo, its own or its plan's only one. */
  private checkRepo(g: GraphState, spec: NodeSpec) {
    const payload = unpackPayload(spec.payload);
    const task = isMessage(payload, TaskSchema) ? payload : undefined;
    if (task?.repo) return;
    const unpacked = unpackPayload(g.nodes.get(g.root)?.spec?.payload);
    const plan = isMessage(unpacked, PlanSchema) ? unpacked : undefined;
    if (plan?.repos.length === 1 && plan.repos[0]?.slug) return;
    throw new ConnectError(
      `every task needs a repo, its own or its plan's only one; ${spec.title} has none`,
      Code.InvalidArgument,
    );
  }

  updateNode(ref: string, spec: NodeSpec | undefined, etag: string): Node {
    const g = this.graphOf(ref);
    const node = g.nodes.get(ref) as Node;
    if (etag && node.metadata?.etag !== etag) {
      throw new ConnectError(`${ref} changed since etag ${etag}`, Code.Aborted);
    }
    if (spec && node.kind === KIND.task) this.checkRepo(g, spec);
    const next = create(NodeSchema, {
      ...node,
      spec: spec ?? node.spec,
      metadata: create(NodeMetadataSchema, {
        labels: node.metadata?.labels,
        backend: node.metadata?.backend,
        createdBy: node.metadata?.createdBy,
        createdAt: node.metadata?.createdAt,
        etag: String(Number(node.metadata?.etag ?? "0") + 1),
        updatedAt: this.now(),
      }),
    });
    g.nodes.set(ref, next);
    this.changed(g);
    return next;
  }

  moveNode(ref: string, newParent: string): Node {
    const g = this.graphOf(ref);
    if (ref === g.root) throw new ConnectError("the root can't be moved", Code.FailedPrecondition);
    if (ref === newParent || this.descendants(g, ref).includes(newParent)) {
      throw new ConnectError("a node can't move below itself", Code.FailedPrecondition);
    }
    if (!g.nodes.has(newParent))
      throw new ConnectError("a node can only move within its graph", Code.FailedPrecondition);
    const pkind = this.schema.nodeKinds.find((k) => k.kind === g.nodes.get(newParent)?.kind);
    if (!pkind?.allowedChildKinds.includes(g.nodes.get(ref)?.kind ?? "")) {
      throw new ConnectError("that parent can't hold this kind", Code.InvalidArgument);
    }
    const e = g.edges.find((x) => x.kind === EDGE.childOf && x.from === ref);
    if (e) e.to = newParent;
    this.changed(g);
    return g.nodes.get(ref) as Node;
  }

  deleteNode(ref: string, recursive: boolean) {
    const g = this.graphOf(ref);
    const below = this.descendants(g, ref);
    if (below.length && !recursive) {
      throw new ConnectError(`${ref} has nodes below it`, Code.FailedPrecondition);
    }
    const gone = new Set([ref, ...below]);
    if (ref === g.root) {
      this.graphs.delete(ref);
      return;
    }
    for (const r of gone) g.nodes.delete(r);
    g.edges = g.edges.filter((e) => !gone.has(e.from) && !gone.has(e.to));
    this.changed(g);
  }

  addEdge(edge: Edge) {
    const kind = this.schema.edgeKinds.find((k) => k.name === edge.kind);
    if (!kind) throw new ConnectError(`unknown edge kind ${edge.kind}`, Code.InvalidArgument);
    if (kind.topology === Topology.TREE) {
      throw new ConnectError("the hierarchy changes through create and move", Code.InvalidArgument);
    }
    if (edge.from === edge.to) throw new ConnectError("no self-edges", Code.InvalidArgument);
    const g = this.graphOf(edge.from);
    if (!g.nodes.has(edge.to))
      throw new ConnectError("an edge can't join two graphs", Code.InvalidArgument);
    const allows = (list: string[], k: string) => list.length === 0 || list.includes(k);
    if (
      !allows(kind.fromKinds, g.nodes.get(edge.from)?.kind ?? "") ||
      !allows(kind.toKinds, g.nodes.get(edge.to)?.kind ?? "")
    ) {
      throw new ConnectError(`${edge.kind} can't join those kinds`, Code.InvalidArgument);
    }
    if (g.edges.some((e) => e.kind === edge.kind && e.from === edge.from && e.to === edge.to)) {
      throw new ConnectError("the edge exists", Code.AlreadyExists);
    }
    if (kind.topology === Topology.DAG) {
      const stack = [edge.to];
      const seen = new Set<string>();
      while (stack.length) {
        const n = stack.pop() as string;
        if (n === edge.from)
          throw new ConnectError(`${edge.kind} would form a cycle`, Code.FailedPrecondition);
        if (seen.has(n)) continue;
        seen.add(n);
        for (const e of g.edges) if (e.kind === edge.kind && e.from === n) stack.push(e.to);
      }
    }
    g.edges.push(create(EdgeSchema, { kind: edge.kind, from: edge.from, to: edge.to }));
    this.changed(g);
  }

  removeEdge(edge: Edge) {
    const g = this.graphOf(edge.from);
    const before = g.edges.length;
    g.edges = g.edges.filter(
      (e) => !(e.kind === edge.kind && e.from === edge.from && e.to === edge.to),
    );
    if (g.edges.length === before) throw new ConnectError("no such edge", Code.NotFound);
    this.changed(g);
  }

  setPhase(ref: string, phase: Phase): Node {
    const g = this.graphOf(ref);
    const node = g.nodes.get(ref) as Node;
    const next = create(NodeSchema, { ...node, status: create(NodeStatusSchema, { phase }) });
    g.nodes.set(ref, next);
    this.changed(g);
    return next;
  }

  approve(root: string, hash: string): StoredRevision {
    const g = this.graphs.get(root);
    if (!g) throw new ConnectError(`no graph ${root}`, Code.NotFound);
    const current = this.record(g);
    if (current !== hash)
      throw new ConnectError(`${hash} isn't the current revision`, Code.FailedPrecondition);
    for (const [ref, n] of g.nodes) {
      if (n.status?.phase === Phase.PROPOSED) {
        g.nodes.set(
          ref,
          create(NodeSchema, { ...n, status: create(NodeStatusSchema, { phase: Phase.APPROVED }) }),
        );
      }
    }
    g.approved = hash;
    this.changed(g);
    return this.revision(g, hash);
  }

  annotate(node: string, kind: string, payload: Annotation["payload"]): Annotation {
    const g = this.graphOf(node);
    const a = create(AnnotationSchema, {
      ref: this.id(),
      node,
      kind,
      payload,
      provenance: { actor: this.actor, via: "control-room" },
      createdAt: this.now(),
    });
    g.annotations.push(a);
    this.sequence += 1n;
    for (const l of this.listeners) l(g.root);
    return a;
  }

  /** Store `run` without telling watchers, as a change made while a client
   * wasn't listening would be. */
  putRun(run: Run) {
    const g = this.graphOf(run.node);
    g.runs = [...g.runs.filter((r) => r.ref !== run.ref), run];
  }

  /** End every open WatchGraph stream: with `error`, as a dropped connection
   * does, or cleanly, as a restarting proxy does. */
  dropWatches(error?: Error) {
    for (const drop of [...this.drops]) drop(error);
  }

  /** The places of every capped environment, as ListPlaces reports them. A
   * run holds a place in its `environment` while it's live, has a step and
   * isn't waiting for a merge or a person; it waits while `waiting` is set. */
  places() {
    const live = [RunState.QUEUED, RunState.WORKING, RunState.INPUT_REQUIRED, RunState.PAUSED];
    const all = [...this.graphs.values()].flatMap((g) => g.runs.map((run) => ({ g, run })));
    const seconds = (r: Run) =>
      Number(r.waiting?.since?.seconds ?? 0n) * 1e9 + (r.waiting?.since?.nanos ?? 0);
    return [...this.caps].map(([environment, maxSessions]) => ({
      environment,
      maxSessions,
      held: all
        .filter(
          ({ run }) =>
            live.includes(run.state) &&
            !run.waiting &&
            run.environment === environment &&
            run.steps.length > 0 &&
            run.stage !== "awaiting_merge" &&
            run.stage !== "escalated",
        )
        .map(({ g, run }) => ({ run: run.ref, root: g.root, node: run.node })),
      waiting: all
        .filter(({ run }) => live.includes(run.state) && run.waiting?.environment === environment)
        .sort((a, b) => seconds(a.run) - seconds(b.run) || a.run.ref.localeCompare(b.run.ref))
        .map(({ g, run }) => ({
          run: run.ref,
          root: g.root,
          node: run.node,
          since: run.waiting?.since,
        })),
    }));
  }

  /** Tell watchers about a change that isn't plan content (a run, an
   * attention item): the sequence moves, the revision doesn't. */
  private touch(g: GraphState) {
    this.sequence += 1n;
    for (const l of this.listeners) l(g.root);
  }

  /** Fail with the error queued for `method`, once (see `failures`). */
  takeFailure(method: string) {
    const error = this.failures.get(method);
    if (!error) return;
    this.failures.delete(method);
    throw error;
  }

  // --- attention ---------------------------------------------------------

  /** Store `item` on its node's graph without telling watchers. */
  putAttention(item: MessageInitShape<typeof AttentionSchema>) {
    const a = create(AttentionSchema, item);
    const g = this.graphOf(a.node);
    g.attention = [...g.attention.filter((x) => x.ref !== a.ref), a];
    return a;
  }

  /** Raise `item`, as the reconciler does: stored, and watchers told. */
  raise(item: MessageInitShape<typeof AttentionSchema>) {
    const a = this.putAttention({ createdAt: this.now(), ...item, ref: item.ref || this.id() });
    this.touch(this.graphOf(a.node));
    return a;
  }

  listAttention(root: string, includeResolved: boolean): Attention[] {
    const gs = root ? [this.graphOf(root)] : [...this.graphs.values()];
    return gs.flatMap((g) => g.attention).filter((a) => includeResolved || !a.resolved);
  }

  /** Record a resolution as the server does. Acting on it is the
   * reconciler's job, which the fake doesn't do: `applied` stays unset. */
  resolveAttention(ref: string, resolution: Resolution, comment: string, content?: JsonObject) {
    const name = RESOLUTION_NAME[resolution];
    if (!name) throw new ConnectError("resolution is required", Code.InvalidArgument);
    const g = [...this.graphs.values()].find((x) => x.attention.some((a) => a.ref === ref));
    const item = g?.attention.find((a) => a.ref === ref);
    if (!g || !item) throw new ConnectError(`attention ${ref}`, Code.NotFound);
    if (item.resolved)
      throw new ConnectError(`${ref} is already resolved`, Code.FailedPrecondition);
    if (name === "take_over" && item.kind !== AttentionKind.REVIEW_ESCALATION)
      throw new ConnectError("only a review escalation can be taken over", Code.InvalidArgument);
    this.resolutions.push({
      ref,
      resolution: name,
      comment,
      ...(content ? { content } : {}),
    });
    const next = create(AttentionSchema, {
      ...item,
      resolved: true,
      resolution: name,
      comment,
      content,
      resolvedBy: this.actor,
      resolvedAt: this.now(),
    });
    g.attention = g.attention.map((a) => (a.ref === ref ? next : a));
    // Taken over, as the reconciler applies it: the escalated run waits on
    // the person's merge.
    const run = name === "take_over" ? g.runs.find((r) => r.ref === item.run) : undefined;
    if (run && LIVE.includes(run.state) && run.stage === "escalated") {
      this.storeRun(g, create(RunSchema, { ...run, stage: "awaiting_merge" }));
      g.attention = g.attention.map((a) => (a.ref === ref ? { ...a, applied: true } : a));
    }
    this.touch(g);
    return next;
  }

  // --- runs ----------------------------------------------------------------

  private findRun(ref: string): { g: GraphState; run: Run } {
    for (const g of this.graphs.values()) {
      const run = g.runs.find((r) => r.ref === ref);
      if (run) return { g, run };
    }
    throw new ConnectError(`no run ${ref}`, Code.NotFound);
  }

  private storeRun(g: GraphState, run: Run): Run {
    const next = create(RunSchema, { ...run, updatedAt: this.now() });
    g.runs = [...g.runs.filter((r) => r.ref !== run.ref), next];
    this.touch(g);
    return next;
  }

  private queueRun(
    g: GraphState,
    node: string,
    attempt: number,
    extra: Omit<MessageInitShape<typeof RunSchema>, "$typeName"> = {},
  ): Run {
    return this.storeRun(
      g,
      create(RunSchema, {
        ref: `mem:run-${String(this.nextId++).padStart(6, "0")}`,
        node,
        attempt,
        state: RunState.QUEUED,
        executor: g.nodes.get(node)?.kind === KIND.plan ? "plan.v1" : "task.v1",
        createdAt: this.now(),
        ...extra,
      }),
    );
  }

  /** PauseRun: holds a live run, raising an `intervention`. */
  pauseRun(ref: string, reason: string): Run {
    this.runCalls.push({ method: "pauseRun", run: ref, reason });
    const { g, run } = this.findRun(ref);
    if (!LIVE.includes(run.state))
      throw new ConnectError(`${ref} isn't live`, Code.FailedPrecondition);
    if (run.state === RunState.PAUSED) return run;
    const pause = create(PauseInfoSchema, {
      signal: "operator",
      actor: this.actor,
      at: this.now(),
      detail: reason,
    });
    this.raise({
      kind: AttentionKind.INTERVENTION,
      node: run.node,
      run: ref,
      summary: `${this.actor} paused the run`,
      detail: anyPack(PauseInfoSchema, pause),
    });
    return this.storeRun(g, create(RunSchema, { ...run, state: RunState.PAUSED, pause }));
  }

  /** ResumeRun: resolves the run's `intervention` with `resume`; the
   * reconciler carries the run on. The fake does that at once. */
  resumeRun(ref: string): Run {
    this.runCalls.push({ method: "resumeRun", run: ref });
    const { g, run } = this.findRun(ref);
    if (run.state !== RunState.PAUSED)
      throw new ConnectError(`${ref} isn't paused`, Code.FailedPrecondition);
    for (const a of g.attention) {
      if (a.run === ref && a.kind === AttentionKind.INTERVENTION && !a.resolved)
        this.resolveAttention(a.ref, Resolution.RESUME, "");
    }
    return this.storeRun(
      g,
      create(RunSchema, { ...run, state: RunState.WORKING, pause: undefined }),
    );
  }

  cancelRun(ref: string, reason: string): Run {
    this.runCalls.push({ method: "cancelRun", run: ref, reason });
    const { g, run } = this.findRun(ref);
    if (!LIVE.includes(run.state))
      throw new ConnectError(`${ref} isn't live`, Code.FailedPrecondition);
    return this.storeRun(
      g,
      create(RunSchema, {
        ...run,
        state: RunState.CANCELED,
        error: reason || "canceled",
        leaseHolder: "",
      }),
    );
  }

  /** RetryRun: on a live run, asks the reconciler to end it first
   * (`retry_requested`); on an ended one, queues the next attempt. */
  retryRun(ref: string): Run {
    this.runCalls.push({ method: "retryRun", run: ref });
    const { g, run } = this.findRun(ref);
    if (LIVE.includes(run.state))
      return this.storeRun(g, create(RunSchema, { ...run, retryRequested: "retried" }));
    return this.queueRun(g, run.node, run.attempt + 1);
  }

  /** Merge the PR at `url` on the code host. Its run doesn't see it until
   * `RefreshPullRequests` (or the server's next poll, which the fake has
   * none of). */
  mergeOnHost(url: string) {
    this.codeHost.set(url, { ...this.codeHost.get(url), state: "merged" });
  }

  /** RefreshPullRequests: the code host's side of the run's open PRs
   * (`codeHost`) lands on the run. Once every PR of a run waiting on its
   * merge is merged, the run completes and its `merge` and
   * `review_escalation` items resolve `merged`, as the reconciler's pass
   * after it does. */
  refreshPullRequests(ref: string): { run: Run; changed: boolean } {
    this.runCalls.push({ method: "refreshPullRequests", run: ref });
    const { g, run } = this.findRun(ref);
    let changed = false;
    const artifacts = run.artifacts.map((a) => {
      if (a.artifact.case !== "pullRequest") return a;
      const pr = a.artifact.value;
      const host = this.codeHost.get(pr.url);
      if (!host || pr.state === "merged" || pr.state === "closed") return a;
      const next = { ...pr, ...host };
      if (
        next.state === pr.state &&
        next.checks === pr.checks &&
        next.reviewDecision === pr.reviewDecision
      )
        return a;
      changed = true;
      return {
        ...a,
        source: ArtifactSource.CODE_HOST,
        artifact: { case: "pullRequest", value: next },
      };
    }) as Run["artifacts"];
    if (!changed) return { run, changed };
    const prs = artifacts.flatMap((a) =>
      a.artifact.case === "pullRequest" ? [a.artifact.value] : [],
    );
    const merged =
      LIVE.includes(run.state) &&
      run.stage === "awaiting_merge" &&
      prs.length > 0 &&
      prs.every((p) => p.state === "merged");
    if (merged) {
      g.attention = g.attention.map((a) =>
        a.run === ref &&
        !a.resolved &&
        (a.kind === AttentionKind.MERGE || a.kind === AttentionKind.REVIEW_ESCALATION)
          ? create(AttentionSchema, {
              ...a,
              resolved: true,
              resolution: "merged",
              resolvedBy: "",
              resolvedAt: this.now(),
              applied: true,
            })
          : a,
      );
    }
    const next = this.storeRun(
      g,
      create(RunSchema, {
        ...run,
        artifacts,
        ...(merged ? { state: RunState.COMPLETED, stage: "merged" } : {}),
      }),
    );
    return { run: next, changed };
  }

  startRun(node: string, profile: string, environment: string): Run {
    this.runCalls.push({ method: "startRun", run: node });
    const g = this.graphOf(node);
    if (g.runs.some((r) => r.node === node && LIVE.includes(r.state)))
      throw new ConnectError(`${node} has a live run`, Code.FailedPrecondition);
    const attempts = g.runs.filter((r) => r.node === node).map((r) => r.attempt);
    return this.queueRun(g, node, Math.max(0, ...attempts) + 1, { profile, environment });
  }

  // --- placement -------------------------------------------------------------

  /** Where each session of the graph would run under `choice`, by the
   * server's rules: a per-node choice is strict, the submission's environment
   * a preference, then the profile's default, the registry's default, and the
   * first eligible environment. */
  placements(root: string, choice: PlacementChoice | undefined): NodePlacement[] {
    const g = this.graphs.get(root);
    if (!g) throw new ConnectError(`no graph ${root}`, Code.NotFound);
    const out: NodePlacement[] = [];
    const place = (node: string, role: string, profileName: string, extra: string[]) => {
      const profile = this.profiles.find((p) => p.name === profileName);
      const requires = [...new Set([...extra, ...(profile?.requires ?? [])])].sort();
      const fits = (e: Environment) => requires.every((r) => e.capabilities.includes(r));
      const eligible = this.environments.filter(fits).map((e) => e.name);
      const p = create(NodePlacementSchema, {
        node,
        role,
        profile: profileName,
        requires,
        eligible,
      });
      const known = (name: string) => this.environments.find((e) => e.name === name);
      const perNode = choice?.nodes[node];
      if (perNode) {
        if (perNode === "decide") Object.assign(p, { source: PlacementSource.DECIDE });
        else if (!known(perNode)) p.problem = `no environment ${perNode}`;
        else if (!eligible.includes(perNode))
          p.problem = `${perNode} doesn't meet ${requires.join(", ")}`;
        else Object.assign(p, { environment: perNode, source: PlacementSource.NODE });
        out.push(p);
        return;
      }
      const wanted = choice?.environment ?? "";
      if (wanted === "decide") {
        p.source = PlacementSource.DECIDE;
        if (!eligible.length) p.problem = `no environment meets ${requires.join(", ")}`;
        out.push(p);
        return;
      }
      if (wanted) {
        const env = known(wanted);
        if (!env) {
          p.problem = `no environment ${wanted}`;
          out.push(p);
          return;
        }
        if (eligible.includes(wanted)) {
          Object.assign(p, { environment: wanted, source: PlacementSource.SUBMISSION });
          out.push(p);
          return;
        }
        p.note = `${wanted} lacks ${requires.filter((r) => !env.capabilities.includes(r)).join(", ")}`;
      }
      const fallbacks: [string | undefined, PlacementSource][] = [
        [profile?.environment, PlacementSource.PROFILE],
        [this.defaultEnvironment, PlacementSource.REGISTRY],
        [eligible[0], PlacementSource.ELIGIBLE],
      ];
      const hit = fallbacks.find(([name]) => name && eligible.includes(name));
      if (hit) Object.assign(p, { environment: hit[0], source: hit[1] });
      else p.problem = `no environment meets ${requires.join(", ") || "the defaults"}`;
      out.push(p);
    };
    const unpacked = unpackPayload(g.nodes.get(root)?.spec?.payload);
    const plan = isMessage(unpacked, PlanSchema) ? unpacked : undefined;
    const planRepos = plan?.repos ?? [];
    if (plan?.plannerProfile) place(root, "planner", plan.plannerProfile, []);
    for (const n of g.nodes.values()) {
      if (n.kind !== KIND.task) continue;
      const payload = unpackPayload(n.spec?.payload);
      const task = isMessage(payload, TaskSchema) ? payload : undefined;
      const repo =
        this.repos.find((r) => r.slug === task?.repo) ??
        planRepos.find((r) => r.slug === task?.repo);
      const needs = [...(repo?.requires ?? []), ...(task?.requires ?? [])];
      place(n.ref, "executor", task?.profile || "executor", needs);
      place(n.ref, "reviewer", task?.reviewProfile || "reviewer", needs);
    }
    return out;
  }

  /** StartExecution: the approved revision, placed; queues a run for each
   * task ready to dispatch. */
  startExecution(root: string, revision: string, choice: PlacementChoice | undefined) {
    const g = this.graphs.get(root);
    if (!g) throw new ConnectError(`no graph ${root}`, Code.NotFound);
    if (!g.approved || g.approved !== revision)
      throw new ConnectError(`${revision} isn't the approved revision`, Code.FailedPrecondition);
    const placements = this.placements(root, choice);
    const problems = placements.filter((p) => p.problem);
    if (problems.length)
      throw new ConnectError(
        problems.map((p) => `${p.node} ${p.role}: ${p.problem}`).join("; "),
        Code.FailedPrecondition,
      );
    this.executions.push({ root, revision, choice });
    for (const n of this.withConditions(g)) {
      const ready = n.status?.conditions.find((c) => c.type === "Ready")?.status;
      if (n.kind === KIND.task && ready) this.queueRun(g, n.ref, 1);
    }
    return placements;
  }
}

function changeName(c: ChangeKind): string {
  return (
    {
      [ChangeKind.ADDED]: "added",
      [ChangeKind.REMOVED]: "removed",
      [ChangeKind.MODIFIED]: "modified",
      [ChangeKind.MODIFIED_DESCENDANTS]: "modified-descendants",
      [ChangeKind.MOVED]: "moved",
      [ChangeKind.UNSPECIFIED]: "unspecified",
    } as Record<ChangeKind, string>
  )[c];
}

interface Indexed {
  node: MerkleNode;
  parent: string;
}

function index(root: MerkleNode): Map<string, Indexed> {
  const m = new Map<string, Indexed>();
  const walk = (n: MerkleNode) => {
    for (const c of n.children) {
      m.set(c.key, { node: c, parent: n.key });
      walk(c);
    }
  };
  walk(root);
  return m;
}

/** The keyed tree diff, with the server's key-sorted semantics. */
export function diff(before: MerkleNode | undefined, after: MerkleNode | undefined): DiffEntry[] {
  if (!after) return [];
  const b = index(after);
  type Extra = { contentChanged?: boolean; fromParent?: string; toParent?: string };
  const entry = (n: MerkleNode, change: ChangeKind, extra: Extra = {}) =>
    create(DiffEntrySchema, { key: n.key, kind: n.kind, label: n.label, change, ...extra });
  if (!before) return [...b.values()].map(({ node }) => entry(node, ChangeKind.ADDED));
  if (before.subtreeHash === after.subtreeHash) return [];
  const a = index(before);
  const out: DiffEntry[] = [];
  for (const [key, cur] of b) {
    const prev = a.get(key);
    if (!prev) {
      out.push(entry(cur.node, ChangeKind.ADDED));
      continue;
    }
    const moved = prev.parent !== cur.parent;
    const own = prev.node.nodeHash !== cur.node.nodeHash;
    if (prev.node.subtreeHash === cur.node.subtreeHash && !moved) continue;
    const change = moved
      ? ChangeKind.MOVED
      : own
        ? ChangeKind.MODIFIED
        : ChangeKind.MODIFIED_DESCENDANTS;
    out.push(
      entry(cur.node, change, {
        contentChanged: own,
        ...(moved ? { fromParent: prev.parent, toParent: cur.parent } : {}),
      }),
    );
  }
  for (const [key, prev] of a) if (!b.has(key)) out.push(entry(prev.node, ChangeKind.REMOVED));
  return out;
}

/** Drop descendant-only entries; collapse added/removed subtrees. */
export function compact(
  entries: DiffEntry[],
  before?: MerkleNode,
  after?: MerkleNode,
): DiffEntry[] {
  const bi = before ? index(before) : new Map<string, Indexed>();
  const ai = after ? index(after) : new Map<string, Indexed>();
  const changed = new Map(entries.map((e) => [e.key, e.change]));
  return entries.filter((e) => {
    if (e.change === ChangeKind.MODIFIED_DESCENDANTS) return false;
    if (e.change !== ChangeKind.ADDED && e.change !== ChangeKind.REMOVED) return true;
    const idx = e.change === ChangeKind.REMOVED ? bi : ai;
    let p = idx.get(e.key)?.parent;
    while (p) {
      if (changed.get(p) === e.change) return false;
      p = idx.get(p)?.parent;
    }
    return true;
  });
}

function routes(fake: FakeFactory) {
  const graph = (root: string) => {
    const g = fake.graphs.get(root);
    if (!g) throw new ConnectError(`no graph ${root}`, Code.NotFound);
    return g;
  };
  const rev = (g: GraphState, r: StoredRevision) =>
    create(RevisionSchema, { ...r.revision, approved: r.revision.rootHash === g.approved });
  return {
    getSchema: () => ({ schema: fake.schema, fileDescriptorSet: fake.descriptors() }),
    listGraphs: () => ({
      graphs: [...fake.graphs.values()].map((g) => ({
        root: fake.withConditions(g).find((n) => n.ref === g.root),
        nodeCount: g.nodes.size,
        revision: fake.tree(g).subtreeHash,
        approvedRevision: g.approved ?? "",
        driftedCount: fake.drifted(g).length,
        plan: fake.planState(g.root),
      })),
    }),
    getPlanState: (req: { root: string }) => ({ plan: fake.planState(req.root) }),
    submitPlan: (req: { root: string; note: string }) => fake.submitPlan(req.root, req.note),
    approvePlan: (req: { root: string; revision: string; choice?: PlacementChoice }) =>
      fake.approvePlan(req.root, req.revision, req.choice),
    returnPlan: (req: { root: string; revision: string; notes: string }) => ({
      plan: fake.returnPlan(req.root, req.revision, req.notes),
    }),
    abandonPlan: (req: { root: string; reason: string }) => ({
      plan: fake.abandonPlan(req.root, req.reason),
    }),
    getGraph: (req: { root: string }) => {
      const g = graph(req.root);
      return {
        graph: { root: g.root, nodes: fake.withConditions(g), edges: g.edges },
        revision: fake.tree(g).subtreeHash,
        approvedRevision: g.approved ?? "",
        drifted: fake.drifted(g),
      };
    },
    async *watchGraph(req: { root: string }, ctx: { signal: AbortSignal }) {
      fake.watchCount += 1;
      const g = graph(req.root);
      const queue: string[] = [];
      let wake: (() => void) | undefined;
      let dropped: { error?: Error } | undefined;
      const drop = (error?: Error) => {
        dropped = { error };
        wake?.();
      };
      fake.drops.add(drop);
      const off = fake.subscribe((root) => {
        if (root !== req.root) return;
        queue.push(root);
        wake?.();
      });
      try {
        yield { revision: fake.tree(g).subtreeHash, sequence: fake.currentSequence() };
        while (!ctx.signal.aborted) {
          if (dropped) {
            if (dropped.error) throw dropped.error;
            return;
          }
          if (!queue.length) {
            await new Promise<void>((resolve) => {
              wake = resolve;
              ctx.signal.addEventListener("abort", () => resolve(), { once: true });
            });
            continue;
          }
          queue.shift();
          const cur = fake.graphs.get(req.root);
          if (!cur) return;
          yield { revision: fake.tree(cur).subtreeHash, sequence: fake.currentSequence() };
        }
      } finally {
        off();
        fake.drops.delete(drop);
      }
    },
    createNode: (req: { parent: string; kind: string; spec?: NodeSpec }) => ({
      node: fake.createNode(req.parent, req.kind, req.spec ?? create(NodeSpecSchema)),
    }),
    updateNode: (req: { ref: string; spec?: NodeSpec; etag: string }) => ({
      node: fake.updateNode(req.ref, req.spec, req.etag),
    }),
    moveNode: (req: { ref: string; newParent: string }) => ({
      node: fake.moveNode(req.ref, req.newParent),
    }),
    deleteNode: (req: { ref: string; recursive: boolean }) => {
      fake.deleteNode(req.ref, req.recursive);
      return {};
    },
    addEdge: (req: { edge?: Edge }) => {
      if (!req.edge) throw new ConnectError("edge is required", Code.InvalidArgument);
      fake.addEdge(req.edge);
      return {};
    },
    removeEdge: (req: { edge?: Edge }) => {
      if (!req.edge) throw new ConnectError("edge is required", Code.InvalidArgument);
      fake.removeEdge(req.edge);
      return {};
    },
    setPhase: (req: { ref: string; phase: Phase }) => ({ node: fake.setPhase(req.ref, req.phase) }),
    annotate: (req: { node: string; kind: string; payload?: Annotation["payload"] }) => ({
      annotation: fake.annotate(req.node, req.kind, req.payload),
    }),
    listAnnotations: (req: { node: string }) => ({
      annotations: fake.graphOf(req.node).annotations.filter((a) => a.node === req.node),
    }),
    listRuns: (req: { root: string }) => ({ runs: graph(req.root).runs }),
    listPlaces: () => ({ environments: fake.places() }),
    getRun: (req: { root: string; run: string }) => {
      const run = graph(req.root).runs.find((r) => r.ref === req.run);
      if (!run) throw new ConnectError(`no run ${req.run}`, Code.NotFound);
      return { run };
    },
    listRevisions: (req: { root: string }) => {
      const g = graph(req.root);
      return { revisions: [...g.revisions].reverse().map((r) => rev(g, r)) };
    },
    getRevision: (req: { root: string; rootHash: string }) => {
      const g = graph(req.root);
      const r = fake.revision(g, req.rootHash || undefined);
      return { revision: rev(g, r), tree: r.tree, text: r.text, sections: r.sections };
    },
    diffRevisions: (req: { root: string; base: string; target: string; compact: boolean }) => {
      const g = graph(req.root);
      const target = fake.revision(g, req.target || undefined).tree;
      const base = req.base ? fake.revision(g, req.base).tree : undefined;
      const raw = diff(base, target);
      return { entries: req.compact ? compact(raw, base, target) : raw };
    },
    approveRevision: (req: { root: string; rootHash: string }) => {
      const g = graph(req.root);
      return { revision: rev(g, fake.approve(req.root, req.rootHash)) };
    },
    listAttention: (req: { root: string; includeResolved: boolean }) => ({
      items: fake.listAttention(req.root, req.includeResolved),
    }),
    resolveAttention: (req: {
      ref: string;
      resolution: Resolution;
      comment: string;
      content?: JsonObject;
    }) => ({ item: fake.resolveAttention(req.ref, req.resolution, req.comment, req.content) }),
    listRepos: () => ({ repos: fake.repos }),
    listEnvironments: () => ({
      environments: fake.environments,
      defaultEnvironment: fake.defaultEnvironment,
    }),
    listProfiles: () => ({ profiles: fake.profiles }),
    resolvePlacements: (req: { root: string; choice?: PlacementChoice }) => {
      const placements = fake.placements(req.root, req.choice);
      return { placements, placeable: placements.every((p) => !p.problem) };
    },
    startExecution: (req: { root: string; revision: string; choice?: PlacementChoice }) => ({
      placements: fake.startExecution(req.root, req.revision, req.choice),
    }),
    startRun: (req: { node: string; profile: string; environment: string }) => ({
      run: fake.startRun(req.node, req.profile, req.environment),
    }),
    cancelRun: (req: { run: string; reason: string }) => ({
      run: fake.cancelRun(req.run, req.reason),
    }),
    pauseRun: (req: { run: string; reason: string }) => ({
      run: fake.pauseRun(req.run, req.reason),
    }),
    resumeRun: (req: { run: string }) => ({ run: fake.resumeRun(req.run) }),
    retryRun: (req: { run: string }) => ({ run: fake.retryRun(req.run) }),
    refreshPullRequests: (req: { run: string }) => fake.refreshPullRequests(req.run),
  };
}

/** The routes, each failing first with the error `fake.failures` queues
 * for it. WatchGraph, a stream, is left as it is. */
function serve(fake: FakeFactory) {
  const r = routes(fake) as Record<string, (...args: never[]) => unknown>;
  for (const [name, handler] of Object.entries(r)) {
    if (name === "watchGraph") continue;
    r[name] = (...args: never[]) => {
      fake.takeFailure(name);
      return handler(...args);
    };
  }
  return r;
}

export interface FakeFactoryHandle {
  fake: FakeFactory;
  transport: Transport;
  client: FactoryClient;
}

/** An in-memory factory service. With `seed: "demo"`, it holds the demo plan. */
export function createFakeFactory(options: { seed?: "demo" } = {}): FakeFactoryHandle {
  const fake = new FakeFactory();
  if (options.seed === "demo") seedDemo(fake);
  const transport = createRouterTransport(({ service }) => {
    // The handlers are typed loosely above; the router checks shapes at runtime.
    service(FactoryService, serve(fake) as never);
  });
  return { fake, transport, client: createFactoryClient(transport) };
}

/**
 * An in-memory factory service over `fetch`: Connect's HTTP protocol (binary or JSON)
 * at `/factory.v1.FactoryService/<Method>`, as factory-server serves it. For a host
 * whose binding is a `fetch` (the desktop's mocked IPC in its Playwright build).
 */
export function createFakeFactoryFetch(options: { seed?: "demo" } = {}): {
  fake: FakeFactory;
  fetch: (request: Request) => Promise<Response>;
} {
  const fake = new FakeFactory();
  if (options.seed === "demo") seedDemo(fake);
  const router = createConnectRouter().service(FactoryService, serve(fake) as never);
  const handlers = new Map(
    router.handlers.map((h) => [h.requestPath, createFetchHandler(h)] as const),
  );
  return {
    fake,
    fetch: async (request) => {
      const handler = handlers.get(new URL(request.url).pathname);
      return handler ? handler(request) : new Response(null, { status: 404 });
    },
  };
}

const spec = (title: string, payload: NodeSpec["payload"], body = "") =>
  create(NodeSpecSchema, { title, body, payload });

const REPO = "open-lakehouse/luminescent-lakehouse";

const task = (title: string, acceptance: string, touchedPaths: string[]) =>
  spec(
    title,
    packPayload(TaskSchema, {
      acceptance,
      touchedPaths,
      repo: REPO,
      profile: "executor",
      reviewProfile: "reviewer",
    }),
  );

const secs = (offset: number) => ({ seconds: BigInt(Math.floor(Date.now() / 1000) + offset) });

/** A session step, as the reconciler records one. */
const sessionStep = (
  index: number,
  name: string,
  state: StepState,
  session: {
    id: string;
    profile: string;
    agent: string;
    harness: string;
    model: string;
    status: string;
    cost: number;
  },
) => ({
  index,
  name,
  kind: StepKind.SESSION,
  state,
  payload: packPayload(OmnigentSessionSchema, {
    sessionId: session.id,
    status: session.status,
    costUsd: session.cost,
    spec: {
      profile: session.profile,
      agentId: `ag_${session.agent}`,
      agentName: session.agent,
      agentVersion: "4",
      harness: session.harness,
      model: session.model,
      hostType: "external",
      hostId: "local",
      branch: "factory/olai-core",
      baseBranch: "main",
      environment: "local",
      placementSource: PlacementSource.REGISTRY,
    },
  }),
});

const groupedPr = (number: number, layer: number, title: string, base: string) => ({
  step: 0,
  source: ArtifactSource.REPORTED,
  artifact: {
    case: "pullRequest" as const,
    value: {
      url: `https://github.com/${REPO}/pull/${number}`,
      repo: REPO,
      number,
      title,
      head: `factory/olai-core-${layer}`,
      base,
      state: "open",
      checks: "passing",
      reviewDecision: "review_required",
      group: { name: "olai-core", position: layer, of: 2 },
    },
  },
});

/** A queue on the demo plan (after `seedDemo`): the `sandbox` environment
 * capped at one place, the demo's running task holding it, and up to two other
 * tasks waiting, the first since ten minutes ago. Returns the waiting runs'
 * refs, in line. */
export function seedQueue(fake: FakeFactory, root: string): string[] {
  const g = fake.graphs.get(root);
  if (!g) throw new Error(`no graph ${root}`);
  fake.caps.set("sandbox", 1);
  for (const run of g.runs) {
    if (run.state === RunState.WORKING) {
      fake.putRun({ ...run, environment: "sandbox" });
    }
  }
  const busy = new Set(g.runs.map((r) => r.node));
  const idle = [...g.nodes.values()].filter((n) => n.kind === KIND.task && !busy.has(n.ref));
  return idle.slice(0, 2).map((node, i) => {
    const ref = `mem:run-queued-${i + 1}`;
    fake.putRun(
      create(RunSchema, {
        ref,
        node: node.ref,
        attempt: 1,
        state: RunState.QUEUED,
        executor: "task.v1",
        environment: "sandbox",
        waiting: { environment: "sandbox", since: secs(-600 + i * 120) },
        createdAt: secs(-600 + i * 120),
        updatedAt: secs(-600 + i * 120),
      }),
    );
    return ref;
  });
}

/** Runs that wait or fail on the demo plan (after `seedDemo`), on two of
 * its tasks without a run:
 * - `starting`: queued, held by the reconciler, its first session failing to
 *   start for ten minutes (Omnigent answers 503), so a `stalled` item says so;
 * - `inbox`: its implementer idle, waiting on a proposal it made.
 * Returns their refs and the proposal's. */
export function seedRunWaits(
  fake: FakeFactory,
  root: string,
): { starting: string; inbox: string; proposal: string } {
  const g = fake.graphs.get(root);
  if (!g) throw new Error(`no graph ${root}`);
  const busy = new Set(g.runs.map((r) => r.node));
  const [first, second] = [...g.nodes.values()].filter(
    (n) => n.kind === KIND.task && !busy.has(n.ref),
  );
  if (!first || !second) throw new Error("the demo has no two idle tasks");
  const message = "internal: omnigent: HTTP 503: upstream unavailable";
  fake.putRun(
    create(RunSchema, {
      ref: "mem:run-starting",
      node: first.ref,
      attempt: 1,
      state: RunState.QUEUED,
      executor: "task.v1",
      leaseHolder: "reconciler-1",
      leaseExpiry: secs(30),
      lastError: { message, count: 86, firstAt: secs(-610), at: secs(-5), raised: true },
      createdAt: secs(-615),
      updatedAt: secs(-5),
    }),
  );
  fake.putAttention({
    ref: "mem:att-starting",
    kind: AttentionKind.STALLED,
    node: first.ref,
    run: "mem:run-starting",
    summary: `driving it keeps failing: ${message}`,
    createdAt: secs(-10),
  });
  const proposal = fake.putAttention({
    ref: "mem:att-no-change",
    kind: AttentionKind.PROPOSAL,
    node: second.ref,
    run: "mem:run-inbox",
    summary: "This task names no repo change",
    detail: packPayload(ProposalDetailSchema, {
      text: "There's nothing to change for this task; drop it?",
    }),
    createdAt: secs(-180),
  }).ref;
  fake.putRun(
    create(RunSchema, {
      ref: "mem:run-inbox",
      node: second.ref,
      attempt: 1,
      state: RunState.INPUT_REQUIRED,
      executor: "task.v1",
      stage: "implementing",
      leaseHolder: "reconciler-1",
      leaseExpiry: secs(30),
      sessionId: "sess-inbox-1",
      steps: [
        {
          index: 0,
          kind: StepKind.SESSION,
          state: StepState.ACTIVE,
          name: "implement",
          payload: packPayload(OmnigentSessionSchema, {
            sessionId: "sess-inbox-1",
            status: "idle",
          }),
          startedAt: secs(-400),
        },
      ],
      inbox: { items: [proposal], since: secs(-180) },
      createdAt: secs(-420),
      updatedAt: secs(-180),
    }),
  );
  return { starting: "mem:run-starting", inbox: "mem:run-inbox", proposal };
}

/** The registries: the demo's repo and one that needs the corporate
 * network, `local` (the default) and a `sandbox` with Rust and Node, and the
 * profiles the demo's tasks name. */
export function seedRegistry(fake: FakeFactory) {
  fake.repos = [
    create(RepoSchema, {
      slug: REPO,
      defaultBranch: "main",
      criteria: "AGENTS.md",
      releaseTool: "release-plz",
      requires: ["toolchain:rust"],
    }),
    create(RepoSchema, {
      slug: "open-lakehouse/private-estate",
      defaultBranch: "main",
      criteria: "AGENTS.md",
      requires: ["net:corp"],
    }),
  ];
  fake.environments = [
    create(EnvironmentSchema, {
      name: "local",
      description: "The operator's machine",
      capabilities: ["toolchain:rust", "toolchain:node", "net:corp"],
      placement: { target: { case: "host", value: { host: "local", workspaceRoot: "/work" } } },
    }),
    create(EnvironmentSchema, {
      name: "sandbox",
      description: "A managed sandbox on the factory image",
      capabilities: ["toolchain:rust", "toolchain:node"],
      placement: {
        target: { case: "managed", value: { provider: "omnigent", sandboxProfile: "factory" } },
      },
    }),
  ];
  fake.defaultEnvironment = "local";
  fake.profiles = [
    create(ProfileSchema, { name: "planner", agent: "factory-planner", model: "opus" }),
    create(ProfileSchema, { name: "executor", agent: "factory-executor", model: "opus" }),
    create(ProfileSchema, {
      name: "reviewer",
      agent: "factory-reviewer",
      harness: "codex",
      model: "gpt-5.5",
    }),
  ];
}

/** The demo plan, as factory-core's `demo::seed` builds it. Returns its root. */
export function seedDemo(fake: FakeFactory): string {
  seedRegistry(fake);
  fake.actor = "factory-planner";
  const root = fake.createNode(
    "",
    KIND.plan,
    spec(
      "Typed work graph on olai-store",
      packPayload(PlanSchema, {
        goal: "An approved plan runs end to end on olai-store, with no GitHub issues.",
        rubric: [
          "The conformance suite passes on every backend.",
          "Every revision names its actor.",
        ],
        criteria: ["AGENTS.md"],
        repos: [{ slug: REPO, defaultBranch: "main", criteria: "AGENTS.md" }],
        plannerProfile: "planner",
      }),
      "Store the factory's plans in olai-store and show them in the control room.",
    ),
  ).ref;
  const protos = fake.createNode(
    root,
    KIND.task,
    task("Define factory.workgraph.v1", "The node envelope, edge kinds and schema are protos.", [
      "crates/factory-proto/proto/**",
    ]),
  ).ref;
  const core = fake.createNode(
    root,
    KIND.task,
    task(
      "Build the core on olai-store",
      "Writes are validated and every change records a revision.",
      ["crates/factory-core/**"],
    ),
  ).ref;
  const server = fake.createNode(
    root,
    KIND.task,
    task(
      "Serve factory.v1 over Connect",
      "The control room reads and edits plans only through FactoryService.",
      ["crates/factory-server/**"],
    ),
  ).ref;
  const ui = fake.createNode(
    root,
    KIND.task,
    task("Control-room UI", "Plans render as graphs, and any two revisions diff.", [
      "packages/factory-ui/**",
    ]),
  ).ref;
  fake.addEdge(create(EdgeSchema, { kind: EDGE.blockedBy, from: core, to: protos }));
  fake.addEdge(create(EdgeSchema, { kind: EDGE.blockedBy, from: server, to: core }));
  const decision = fake.createNode(
    root,
    KIND.decision,
    spec(
      "Where do revisions live?",
      packPayload(DecisionSchema, {
        question: "Store revisions in the work-graph backend or a separate factory store?",
        options: ["same olai-store", "separate SQLite"],
      }),
    ),
  ).ref;
  fake.addEdge(create(EdgeSchema, { kind: EDGE.blockedBy, from: core, to: decision }));
  const gate = fake.createNode(
    root,
    KIND.gate,
    spec(
      "The protos are merged",
      packPayload(GateSchema, {
        condition: packPayload(PrMergedSchema, { task: protos }),
      }),
      "The core builds on the generated types.",
    ),
  ).ref;
  fake.addEdge(create(EdgeSchema, { kind: EDGE.blockedBy, from: core, to: gate }));

  fake.actor = "operator";
  const g = fake.graphOf(root);
  fake.approve(root, fake.tree(g).subtreeHash);
  fake.setPhase(protos, Phase.DONE);
  fake.setPhase(gate, Phase.DONE);
  fake.updateNode(
    decision,
    spec(
      "Where do revisions live?",
      packPayload(DecisionSchema, {
        question: "Store revisions in the work-graph backend or a separate factory store?",
        options: ["same olai-store", "separate SQLite"],
        outcome: "same olai-store",
      }),
    ),
    "",
  );
  fake.setPhase(decision, Phase.DONE);

  fake.actor = "factory-executor";
  fake.putRun(
    create(RunSchema, {
      ref: "mem:run-1",
      node: core,
      attempt: 1,
      state: RunState.WORKING,
      sessionId: "sess-demo-2",
      leaseExpiry: secs(3600),
      promptName: "factory.dispatch.executor",
      promptVersion: "3",
      createdAt: secs(-1800),
      updatedAt: secs(-60),
      executor: "task.v1",
      stage: "in_review",
      steps: [
        sessionStep(0, "implement", StepState.SUCCEEDED, {
          id: "sess-demo-1",
          profile: "executor",
          agent: "factory-executor",
          harness: "claude-sdk",
          model: "opus",
          status: "idle",
          cost: 3.2,
        }),
        sessionStep(1, "review", StepState.ACTIVE, {
          id: "sess-demo-2",
          profile: "reviewer",
          agent: "factory-reviewer",
          harness: "codex",
          model: "gpt-5.5",
          status: "running",
          cost: 0.4,
        }),
      ],
      artifacts: [
        groupedPr(101, 1, "feat(factory): store work graphs in olai-store", "main"),
        groupedPr(102, 2, "feat(factory): record a revision on every write", "factory/olai-core-1"),
      ],
      costUsd: 3.6,
    }),
  );
  const adapter = fake.createNode(
    core,
    KIND.task,
    task("olai-store adapter", "Nodes are objects named [graph, node].", [
      "crates/factory-core/src/olai.rs",
    ]),
  ).ref;
  fake.createNode(
    core,
    KIND.task,
    task("Revision log", "Revisions chain by parent root hash.", [
      "crates/factory-core/src/factory.rs",
    ]),
  );
  fake.annotate(
    core,
    KIND.learning,
    packPayload(LearningSchema, {
      lesson: "olai-store deletes an object's associations with it.",
      evidence: ["trestle/crates/olai-store/src/store.rs"],
    }),
  );

  fake.actor = "factory-planner";
  const schemaTask = fake.createNode(
    root,
    KIND.task,
    task("Serve the schema", "GetSchema returns every node and edge kind.", [
      "crates/factory-server/src/lib.rs",
    ]),
  ).ref;
  fake.moveNode(schemaTask, server);
  fake.updateNode(
    server,
    task(
      "Serve factory.v1 over Connect",
      "The control room reads and edits plans only through FactoryService, over Connect JSON and binary.",
      ["crates/factory-server/**"],
    ),
    "",
  );
  fake.addEdge(create(EdgeSchema, { kind: EDGE.blockedBy, from: ui, to: server }));
  fake.addEdge(create(EdgeSchema, { kind: EDGE.discoveredFrom, from: adapter, to: core }));
  fake.addEdge(create(EdgeSchema, { kind: EDGE.relatesTo, from: ui, to: decision }));
  fake.actor = "operator";
  return root;
}

/** A stand-in for an extension this client has no code for: an
 * `example.v1.Note` message (`text`, `count`) known only by its descriptor,
 * as a private extension's payloads reach the control room. */
export function exampleExtension() {
  const file = create(FileDescriptorProtoSchema, {
    name: "example/v1/note.proto",
    package: "example.v1",
    syntax: "proto3",
    messageType: [
      {
        name: "Note",
        field: [
          {
            name: "text",
            jsonName: "text",
            number: 1,
            type: FieldDescriptorProto_Type.STRING,
            label: FieldDescriptorProto_Label.OPTIONAL,
          },
          {
            name: "count",
            jsonName: "count",
            number: 2,
            type: FieldDescriptorProto_Type.UINT32,
            label: FieldDescriptorProto_Label.OPTIONAL,
          },
        ],
      },
    ],
  });
  const note = createFileRegistry(file, () => undefined).getMessage("example.v1.Note");
  if (!note) throw new Error("example.v1.Note doesn't resolve");
  const typeUrl = "type.googleapis.com/example.v1.Note";
  return {
    file,
    typeUrl,
    /** A Note packed into an `Any`. */
    pack: (text: string, count: number): Any =>
      anyPack(note as DescMessage, create(note as DescMessage, { text, count })),
    /** Register it on `fake` as both a task extension and a gate condition. */
    register(fake: FakeFactory) {
      fake.extend({
        files: [file],
        taskExtensions: [{ typeUrl, displayName: "Note", extension: "example" }],
        gateConditions: [{ typeUrl, displayName: "Noted", extension: "example" }],
      });
    },
  };
}

/** The refs `seedInbox` raised, by what they are. */
export interface InboxSeed {
  /** Open items. */
  questions: string;
  form: string;
  permission: string;
  approval: string;
  proposal: string;
  stalled: string;
  escalation: string;
  /** A reviewed PR waiting on a person's merge. */
  merge: string;
  intervention: string;
  /** Resolved items. */
  proposalAdded: string;
  proposalWaiting: string;
  proposalNothing: string;
  answeredElsewhere: string;
  /** An ask whose tool call ended before the operator's accept landed. */
  askExpired: string;
  amendmentHeld: string;
  /** The runs they're on. */
  runs: { paused: string; stalled: string; escalated: string; merging: string };
  /** The tasks the resolved proposals added (approved, and not yet). */
  added: { approved: string; waiting: string };
}

/** An inbox on the demo plan (after `seedDemo`), one item of every kind.
 * The demo's run is paused by a person messaging its reviewer's sub-agent,
 * with that sub-agent asking questions; a second task's run has stalled, a
 * third's review escalated, and a fourth's PR waits on a person's merge. Resolved: proposals that added a task (approved,
 * and waiting on approval) or nothing, an ask answered in Omnigent, and a
 * declined amendment. */
export function seedInbox(fake: FakeFactory, root: string): InboxSeed {
  const g = fake.graphs.get(root);
  if (!g) throw new Error(`no graph ${root}`);
  const byTitle = (title: string) => {
    const n = [...g.nodes.values()].find((x) => x.spec?.title === title);
    if (!n) throw new Error(`no node ${title}`);
    return n.ref;
  };
  const core = byTitle("Build the core on olai-store");
  const server = byTitle("Serve factory.v1 over Connect");
  const adapter = byTitle("olai-store adapter");
  const ui = byTitle("Control-room UI");
  const schemaTask = byTitle("Serve the schema");
  const demo = g.runs.find((r) => r.ref === "mem:run-1");
  if (!demo) throw new Error("no demo run");

  // The demo run, paused: a person messaged the reviewer's explore sub-agent.
  const pause = create(PauseInfoSchema, {
    signal: "message",
    actor: "ada@example.com",
    sessionId: "sess-demo-2-explore",
    at: secs(-300),
    detail: "Hold on, the store's API changed",
  });
  const review = demo.steps[1];
  const reviewSession = unpackPayload(review?.payload);
  const steps = demo.steps.map((s) =>
    s.index === 1 && isMessage(reviewSession, OmnigentSessionSchema)
      ? {
          ...s,
          payload: packPayload(OmnigentSessionSchema, {
            ...reviewSession,
            status: "waiting",
            children: [
              create(SubSessionSchema, {
                sessionId: "sess-demo-2-explore",
                parentSessionId: "sess-demo-2",
                name: "explore",
                status: "waiting",
                uiUrl: "https://omnigent.example/sessions/sess-demo-2-explore",
              }),
              create(SubSessionSchema, {
                sessionId: "sess-demo-2-grep",
                parentSessionId: "sess-demo-2-explore",
                name: "grep",
                status: "idle",
                stopped: true,
                archived: true,
              }),
            ],
          }),
        }
      : s,
  );
  fake.putRun(create(RunSchema, { ...demo, state: RunState.PAUSED, pause, steps }));

  const stalledRun = create(RunSchema, {
    ref: "mem:run-stalled",
    node: server,
    attempt: 1,
    state: RunState.WORKING,
    executor: "task.v1",
    stage: "implementing",
    sessionId: "sess-stalled",
    leaseExpiry: secs(-900),
    createdAt: secs(-7200),
    updatedAt: secs(-900),
    steps: [
      sessionStep(0, "implement", StepState.ACTIVE, {
        id: "sess-stalled",
        profile: "executor",
        agent: "factory-executor",
        harness: "claude-sdk",
        model: "opus",
        status: "running",
        cost: 1.1,
      }),
    ],
    costUsd: 1.1,
  });
  const escalatedRun = create(RunSchema, {
    ref: "mem:run-escalated",
    node: adapter,
    attempt: 2,
    state: RunState.WORKING,
    executor: "task.v1",
    stage: "escalated",
    error: "the reviewer requested changes three times",
    createdAt: secs(-5400),
    updatedAt: secs(-600),
    costUsd: 5.25,
  });
  // Reviewed and passed: its PR waits on a person's merge.
  const mergingRun = create(RunSchema, {
    ref: "mem:run-merging",
    node: ui,
    attempt: 1,
    state: RunState.WORKING,
    executor: "task.v1",
    stage: "awaiting_merge",
    createdAt: secs(-3600),
    updatedAt: secs(-300),
    costUsd: 2.4,
    artifacts: [
      {
        step: 0,
        source: ArtifactSource.OMNIGENT,
        artifact: {
          case: "pullRequest",
          value: {
            url: `https://github.com/${REPO}/pull/41`,
            repo: REPO,
            number: 41,
            title: "feat(factory): the control room",
            head: "factory/control-room",
            base: "main",
            state: "open",
            checks: "passing",
            reviewDecision: "approved",
          },
        },
      },
    ],
  });
  fake.putRun(stalledRun);
  fake.putRun(escalatedRun);
  fake.putRun(mergingRun);

  const at = (offset: number) => ({ createdAt: secs(offset) });
  const ask = (
    ref: string,
    detail: MessageInitShape<typeof AskDetailSchema>,
    summary: string,
    offset: number,
  ) =>
    fake.putAttention({
      ref,
      kind: AttentionKind.ASK,
      node: core,
      run: demo.ref,
      step: 1,
      summary,
      detail: packPayload(AskDetailSchema, detail),
      ...at(offset),
    }).ref;

  const questions = ask(
    "mem:att-questions",
    {
      sessionId: "sess-demo-2-explore",
      targetSessionId: "sess-demo-2-explore",
      holderSessionId: "sess-demo-2",
      elicitationId: "el-1",
      tool: "AskUserQuestion",
      mode: "form",
      subAgent: "explore",
      message: "Two questions before I go on",
      questions: [
        {
          question: "Which backend should the conformance suite target first?",
          header: "Backend",
          options: [
            { label: "memory", description: "Fast, no setup" },
            { label: "postgres", description: "What production runs" },
          ],
        },
        {
          question: "Which checks should block the PR?",
          header: "Checks",
          multiSelect: true,
          options: [
            { label: "clippy", description: "" },
            { label: "nextest", description: "" },
            { label: "doctests", description: "" },
          ],
        },
      ],
    },
    "explore asks which backend to target first",
    -240,
  );
  const form = ask(
    "mem:att-form",
    {
      sessionId: "sess-demo-2",
      targetSessionId: "sess-demo-2",
      holderSessionId: "sess-demo-2",
      elicitationId: "el-2",
      tool: "release_settings",
      mode: "form",
      message: "Release settings for the new crate",
      requestedSchema: {
        type: "object",
        properties: {
          crate: { type: "string", title: "Crate name" },
          publish: { type: "boolean", title: "Publish to crates.io" },
          retries: { type: "integer", title: "Retries", minimum: 0 },
          channel: { type: "string", title: "Channel", enum: ["stable", "beta"] },
        },
        required: ["crate", "channel"],
      },
    },
    "The executor asks for the release settings",
    -200,
  );
  const permission = ask(
    "mem:att-permission",
    {
      sessionId: "sess-demo-2",
      targetSessionId: "sess-demo-2",
      holderSessionId: "sess-demo-2",
      elicitationId: "el-3",
      tool: "factory_pushes",
      policyName: "factory_pushes",
      mode: "url",
      message: "Push to factory/olai-core-2?",
      contentPreview: JSON.stringify({ remote: "origin", branch: "factory/olai-core-2" }),
    },
    "Allow a push to factory/olai-core-2",
    -180,
  );

  const current = fake.tree(g).subtreeHash;
  const approval = fake.putAttention({
    ref: "mem:att-approval",
    kind: AttentionKind.APPROVAL,
    node: root,
    summary: "An amendment needs approval",
    detail: packPayload(AmendmentDetailSchema, {
      revision: current,
      reasons: ["Serve the schema: a task the planner added after approval"],
    }),
    ...at(-160),
  }).ref;
  const proposal = fake.putAttention({
    ref: "mem:att-proposal",
    kind: AttentionKind.PROPOSAL,
    node: adapter,
    run: escalatedRun.ref,
    summary: "Split the adapter's migrations into their own task",
    detail: packPayload(ProposalDetailSchema, {
      text: "The adapter's **migrations** are a change of their own; reviewing them apart is easier.",
      draft: {
        title: "olai-store migrations",
        repo: REPO,
        body: "Move the schema migrations out of the adapter.",
        baseBranch: "",
      },
    }),
    ...at(-140),
  }).ref;
  const stalled = fake.putAttention({
    ref: "mem:att-stalled",
    kind: AttentionKind.STALLED,
    node: server,
    run: stalledRun.ref,
    summary: "No progress for 15 minutes",
    ...at(-120),
  }).ref;
  const escalation = fake.putAttention({
    ref: "mem:att-escalation",
    kind: AttentionKind.REVIEW_ESCALATION,
    node: adapter,
    run: escalatedRun.ref,
    summary: "Review didn't converge after 3 rounds",
    ...at(-100),
  }).ref;
  const merge = fake.putAttention({
    ref: "mem:att-merge",
    kind: AttentionKind.MERGE,
    node: ui,
    run: mergingRun.ref,
    summary: `ready to merge: https://github.com/${REPO}/pull/41`,
    ...at(-90),
  }).ref;
  const intervention = fake.putAttention({
    ref: "mem:att-intervention",
    kind: AttentionKind.INTERVENTION,
    node: core,
    run: demo.ref,
    summary: "ada@example.com messaged explore",
    detail: packPayload(PauseInfoSchema, pause),
    ...at(-300),
  }).ref;

  const resolved = (offset: number, by = "operator", resolution = "accept") => ({
    resolved: true,
    resolution,
    resolvedBy: by,
    resolvedAt: secs(offset),
    applied: true,
    createdAt: secs(offset - 60),
  });
  const draft = (title: string) => ({ title, repo: REPO, body: `${title}.`, baseBranch: "" });
  const proposalAdded = fake.putAttention({
    ref: "mem:att-proposal-added",
    kind: AttentionKind.PROPOSAL,
    node: server,
    summary: "Add the control-room UI",
    detail: packPayload(ProposalDetailSchema, {
      text: "The API needs a UI.",
      draft: draft("Control-room UI"),
      added: ui,
    }),
    comment: "Good catch",
    ...resolved(-3000),
  }).ref;
  const proposalWaiting = fake.putAttention({
    ref: "mem:att-proposal-waiting",
    kind: AttentionKind.PROPOSAL,
    node: server,
    summary: "Serve the schema",
    detail: packPayload(ProposalDetailSchema, {
      text: "Clients need the schema.",
      draft: draft("Serve the schema"),
      added: schemaTask,
    }),
    ...resolved(-2800),
  }).ref;
  const proposalNothing = fake.putAttention({
    ref: "mem:att-proposal-nothing",
    kind: AttentionKind.PROPOSAL,
    node: core,
    summary: "Note: the store deletes associations",
    detail: packPayload(ProposalDetailSchema, {
      text: "olai-store deletes an object's associations with it.",
      outcome: "nothing to add",
    }),
    ...resolved(-2600),
  }).ref;
  const answeredElsewhere = fake.putAttention({
    ref: "mem:att-answered",
    kind: AttentionKind.ASK,
    node: core,
    run: demo.ref,
    step: 0,
    summary: "Allow a push to factory/olai-core-1",
    detail: packPayload(AskDetailSchema, {
      sessionId: "sess-demo-1",
      tool: "factory_pushes",
      mode: "url",
      message: "Push to factory/olai-core-1?",
    }),
    ...resolved(-2400, "", "answered_elsewhere"),
  }).ref;
  const askExpired = fake.putAttention({
    ref: "mem:att-expired",
    kind: AttentionKind.ASK,
    node: core,
    run: demo.ref,
    step: 0,
    summary: "Allow a push to factory/olai-core-1",
    detail: packPayload(AskDetailSchema, {
      sessionId: "sess-demo-1",
      elicitationId: "elicit_3",
      supersededIds: ["elicit_1", "elicit_2"],
      tool: "factory_pushes",
      mode: "url",
      message: "Push to factory/olai-core-1?",
      turn: 2,
      outcome: "its tool call ended before anyone answered",
    }),
    ...resolved(-2300, "", "expired"),
  }).ref;
  const amendmentHeld = fake.putAttention({
    ref: "mem:att-amendment-held",
    kind: AttentionKind.APPROVAL,
    node: root,
    summary: "An amendment needs approval",
    detail: packPayload(AmendmentDetailSchema, {
      revision: g.revisions.at(-2)?.revision.rootHash ?? current,
      reasons: ["A task on open-lakehouse/private-estate, outside the plan's repos"],
    }),
    comment: "Not this quarter",
    ...resolved(-2200, "operator", "decline"),
  }).ref;

  return {
    questions,
    form,
    permission,
    approval,
    proposal,
    stalled,
    escalation,
    merge,
    intervention,
    proposalAdded,
    proposalWaiting,
    proposalNothing,
    answeredElsewhere,
    askExpired,
    amendmentHeld,
    runs: {
      paused: demo.ref,
      stalled: stalledRun.ref,
      escalated: escalatedRun.ref,
      merging: mergingRun.ref,
    },
    added: { approved: ui, waiting: schemaTask },
  };
}
