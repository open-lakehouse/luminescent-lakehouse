// Helpers for operating runs: an attention item's detail and what each kind's
// resolution sends, a paused run's story, a run's session tree and which run
// controls apply. Pure, so the inbox and the run view share them and tests
// check them without rendering.

import { create, isMessage, type JsonObject, type JsonValue } from "@bufbuild/protobuf";
import { type Timestamp, timestampDate } from "@bufbuild/protobuf/wkt";
import {
  type AmendmentDetail,
  AmendmentDetailSchema,
  type AskDetail,
  AskDetailSchema,
  type AskQuestion,
  type Attention,
  AttentionKind,
  type Node,
  type OmnigentSession,
  type PauseInfo,
  PauseInfoSchema,
  Phase,
  type ProposalDetail,
  ProposalDetailSchema,
  ReconcileNoteSchema,
  type Run,
  RunState,
  type SubSession,
  type TaskDraft,
  unpackPayload,
} from "@open-lakehouse/factory-client";
import { sessions } from "./model.js";

/** An attention item's detail, by what it is. */
export type AttentionDetail =
  | { case: "ask"; value: AskDetail }
  | { case: "proposal"; value: ProposalDetail }
  | { case: "amendment"; value: AmendmentDetail }
  | { case: "pause"; value: PauseInfo }
  | { case: "none" };

/** Unpack `item.detail`. A proposal raised before task drafts carries a
 * `ReconcileNote`, which reads as a proposal with its text alone. */
export function attentionDetail(item: Attention): AttentionDetail {
  const d = unpackPayload(item.detail);
  if (isMessage(d, AskDetailSchema)) return { case: "ask", value: d };
  if (isMessage(d, ProposalDetailSchema)) return { case: "proposal", value: d };
  if (isMessage(d, AmendmentDetailSchema)) return { case: "amendment", value: d };
  if (isMessage(d, PauseInfoSchema)) return { case: "pause", value: d };
  if (isMessage(d, ReconcileNoteSchema)) {
    return { case: "proposal", value: create(ProposalDetailSchema, { text: d.text }) };
  }
  return { case: "none" };
}

/** How an ask is answered: `AskUserQuestion`'s questions as a form of their
 * options, a form by its JSON Schema, or a permission's allow or deny. */
export type AskShape = "questions" | "form" | "permission";

export function askShape(ask: AskDetail): AskShape {
  if (ask.questions.length) return "questions";
  if (ask.mode === "form" && ask.requestedSchema) return "form";
  return "permission";
}

/** The session an ask belongs to (a sub-agent's, or the step's own). Older
 * items name only `session_id`, which is both. */
export function askTarget(ask: AskDetail): string {
  return ask.targetSessionId || ask.sessionId;
}

/** The step's session, which lists the ask. */
export function askHolder(ask: AskDetail): string {
  return ask.holderSessionId || ask.sessionId;
}

/** What a person picked for each question, by question text: one label, or
 * several for a multi-select question. */
export type Picks = Record<string, string[]>;

/** An accepted `AskUserQuestion`'s content: each question's answer by its
 * text, a label (a list of labels for a multi-select question). */
export function questionContent(questions: AskQuestion[], picks: Picks): JsonObject {
  const out: JsonObject = {};
  for (const q of questions) {
    const p = picks[q.question] ?? [];
    out[q.question] = q.multiSelect ? p : (p[0] ?? "");
  }
  return out;
}

/** Whether every question has an answer (a multi-select one may have none). */
export function questionsAnswered(questions: AskQuestion[], picks: Picks): boolean {
  return questions.every((q) => q.multiSelect || (picks[q.question]?.length ?? 0) > 0);
}

/** One field of a form ask, from an MCP elicitation schema: a flat object
 * of primitives, a string optionally an enum. */
export interface FormField {
  name: string;
  title: string;
  description: string;
  type: "string" | "number" | "integer" | "boolean";
  options?: string[];
  required: boolean;
  default?: JsonValue;
}

const asObject = (v: JsonValue | undefined): JsonObject | undefined =>
  v && typeof v === "object" && !Array.isArray(v) ? v : undefined;

/** The fields of a form ask's `requested_schema`, in the schema's order.
 * A property of any other type reads as a string. */
export function formFields(schema: JsonObject | undefined): FormField[] {
  const props = asObject(schema?.properties);
  if (!props) return [];
  const required = new Set(
    Array.isArray(schema?.required) ? schema.required.filter((r) => typeof r === "string") : [],
  );
  return Object.entries(props).map(([name, raw]) => {
    const p = asObject(raw) ?? {};
    const t = p.type;
    const type = t === "number" || t === "integer" || t === "boolean" ? t : "string";
    const options = Array.isArray(p.enum) ? p.enum.map(String) : undefined;
    return {
      name,
      title: typeof p.title === "string" ? p.title : name,
      description: typeof p.description === "string" ? p.description : "",
      type,
      options,
      required: required.has(name),
      default: p.default,
    };
  });
}

/** A form field's value as the person entered it: text for the text and
 * number inputs, a flag for a checkbox. */
export type FormValues = Record<string, string | boolean>;

/** The starting values: each field's default, else empty. */
export function formDefaults(fields: FormField[]): FormValues {
  const out: FormValues = {};
  for (const f of fields) {
    if (f.type === "boolean") out[f.name] = f.default === true;
    else out[f.name] = f.default === undefined || f.default === null ? "" : String(f.default);
  }
  return out;
}

/** An accepted form ask's content: each field typed by the schema. Empty
 * optional fields are left out. */
export function formContent(fields: FormField[], values: FormValues): JsonObject {
  const out: JsonObject = {};
  for (const f of fields) {
    const v = values[f.name];
    if (f.type === "boolean") {
      out[f.name] = v === true;
      continue;
    }
    const s = typeof v === "string" ? v.trim() : "";
    if (!s) continue;
    out[f.name] = f.type === "string" ? s : Number(s);
  }
  return out;
}

/** The problems that stop a form from being sent: a required field left
 * empty, a number that isn't one. */
export function formProblems(fields: FormField[], values: FormValues): string[] {
  const out: string[] = [];
  for (const f of fields) {
    if (f.type === "boolean") continue;
    const s = typeof values[f.name] === "string" ? (values[f.name] as string).trim() : "";
    if (!s) {
      if (f.required) out.push(`${f.title} is required`);
      continue;
    }
    const n = Number(s);
    if (f.type === "number" && !Number.isFinite(n)) out.push(`${f.title} must be a number`);
    if (f.type === "integer" && !Number.isInteger(n)) out.push(`${f.title} must be a whole number`);
  }
  return out;
}

/** A proposal's draft as the accepted resolution's `content`: the keys the
 * reconciler lays over the draft. */
export function draftContent(draft: Pick<TaskDraft, "title" | "repo" | "body" | "baseBranch">) {
  return {
    title: draft.title,
    repo: draft.repo,
    body: draft.body,
    base_branch: draft.baseBranch,
  } satisfies JsonObject;
}

/** What came of a resolved proposal. */
export type ProposalOutcome =
  | { case: "open" }
  /** Accepted, and the reconciler hasn't acted on it yet. */
  | { case: "pending" }
  | { case: "added"; node: string }
  /** It added a task whose revision still needs a person's approval (a
   * repo outside the plan). */
  | { case: "waiting-approval"; node: string }
  | { case: "nothing"; reason: string }
  | { case: "declined" };

/** `added` is the node the proposal added, when it's in the graph at hand. */
export function proposalOutcome(
  item: Attention,
  detail: ProposalDetail,
  added?: Node,
): ProposalOutcome {
  if (!item.resolved) return { case: "open" };
  if (item.resolution === "decline") return { case: "declined" };
  if (detail.added) {
    return added?.status?.phase === Phase.PROPOSED
      ? { case: "waiting-approval", node: detail.added }
      : { case: "added", node: detail.added };
  }
  if (detail.outcome) return { case: "nothing", reason: detail.outcome };
  return item.applied ? { case: "nothing", reason: "nothing to add" } : { case: "pending" };
}

const RESOLVED: Record<string, string> = {
  accept: "accepted",
  decline: "declined",
  retry: "retried",
  dismiss: "dismissed",
  resume: "resumed",
  cancel: "canceled",
  drop: "dropped",
  take_over: "taken over",
  merged: "merged",
  withdrawn: "withdrawn (the plan changed)",
};

/** How an item was resolved, and by whom: `accepted by ada`, or `answered
 * in Omnigent` for an ask answered there. */
export function resolutionLabel(item: Attention): string {
  if (item.resolution === "answered_elsewhere") return "answered in Omnigent";
  if (item.resolution === "expired") return "closed: its tool call ended";
  const how = RESOLVED[item.resolution] ?? item.resolution;
  return item.resolvedBy ? `${how} by ${item.resolvedBy}` : how;
}

export const ATTENTION_KIND_LABEL: Record<AttentionKind, string> = {
  [AttentionKind.UNSPECIFIED]: "item",
  [AttentionKind.ASK]: "ask",
  [AttentionKind.APPROVAL]: "approval",
  [AttentionKind.GATE]: "gate",
  [AttentionKind.STALLED]: "stalled",
  [AttentionKind.REVIEW_ESCALATION]: "review escalation",
  [AttentionKind.BUDGET]: "budget",
  [AttentionKind.PROPOSAL]: "proposal",
  [AttentionKind.INTERVENTION]: "intervention",
  [AttentionKind.CLEANUP]: "cleanup",
  [AttentionKind.MERGE]: "merge",
};

const PAUSE_SIGNAL: Record<string, string> = {
  message: "sent a message",
  interrupt: "interrupted it",
  stop: "stopped it",
  archive: "archived it",
  operator: "paused it",
};

/** How a person stepped in: `sent a message`, `paused it`. */
export function pauseSignal(signal: string): string {
  return PAUSE_SIGNAL[signal] ?? signal;
}

const PAUSE_PASSIVE: Record<string, string> = {
  message: "got a message",
  interrupt: "was interrupted",
  stop: "was stopped",
  archive: "was archived",
  operator: "was paused",
};

/** What happened, without naming anyone (when Omnigent didn't say who):
 * `was interrupted`, `got a message`. */
export function pausePassive(signal: string): string {
  return PAUSE_PASSIVE[signal] ?? signal;
}

/** Who stepped in, how, and where: `ada sent a message on sess-2`. With no
 * actor, nobody is named: `sess-2 was interrupted`, `the run was paused`. */
export function pauseLabel(p: PauseInfo): string {
  if (!p.actor) {
    return `${p.sessionId || "the run"} ${pausePassive(p.signal)}`;
  }
  const where = p.sessionId ? ` on ${p.sessionId}` : "";
  return `${p.actor} ${pauseSignal(p.signal)}${where}`;
}

export function date(t: Timestamp | undefined): Date | undefined {
  return t ? timestampDate(t) : undefined;
}

/** A sub-agent's session with its own sub-agents below it. */
export interface SessionNode {
  session: SubSession;
  children: SessionNode[];
}

/** A step session's sub-agents as a tree under it. A child whose parent
 * isn't listed hangs off the step's session. */
export function sessionTree(session: OmnigentSession): SessionNode[] {
  const nodes = new Map<string, SessionNode>(
    session.children.map((c) => [c.sessionId, { session: c, children: [] }]),
  );
  const top: SessionNode[] = [];
  for (const n of nodes.values()) {
    const parent = nodes.get(n.session.parentSessionId);
    if (parent && parent !== n) parent.children.push(n);
    else top.push(n);
  }
  return top;
}

/** A run's session steps, each with its sub-agents' tree. */
export function runSessions(run: Run | undefined) {
  return sessions(run).map((s) => ({ ...s, tree: sessionTree(s.session) }));
}

const LIVE = new Set([RunState.QUEUED, RunState.WORKING, RunState.INPUT_REQUIRED, RunState.PAUSED]);

export function isLive(run: Run): boolean {
  return LIVE.has(run.state);
}

export const RUN_STATE_LABEL: Record<RunState, string> = {
  [RunState.UNSPECIFIED]: "unknown",
  [RunState.QUEUED]: "queued",
  [RunState.WORKING]: "working",
  [RunState.INPUT_REQUIRED]: "waiting on a person",
  [RunState.COMPLETED]: "completed",
  [RunState.FAILED]: "failed",
  [RunState.CANCELED]: "canceled",
  [RunState.PAUSED]: "paused",
};

/** Whether a queued run's first session is being created: the reconciler
 * holds it, and it isn't waiting for a place. */
export function isStarting(run: Run): boolean {
  return (
    run.state === RunState.QUEUED && !run.waiting && run.steps.length === 0 && !!run.leaseHolder
  );
}

/** A run's state for display: `starting` while its session is being
 * created, `waiting on the inbox` while one of its sessions waits on an ask
 * or a proposal, else its `RunState`'s label. */
export function runStateLabel(run: Run): string {
  if (isStarting(run)) return "starting";
  if (run.inbox && isLive(run) && run.state !== RunState.PAUSED) return "waiting on the inbox";
  return RUN_STATE_LABEL[run.state];
}

/** What a run waits on in the inbox, while it does. */
export function inboxWait(run: Run): { items: string[]; since?: Date } | undefined {
  if (!run.inbox || !isLive(run)) return undefined;
  return { items: run.inbox.items, since: date(run.inbox.since) };
}

/** A live run's session whose runner is gone, which the run waits for
 * (`Run.offline`): its host is offline, or only its runner is. Or its turn
 * failed on the model's credential (`cause: credential`), which the factory
 * retries: when the host reconnects, or at `retryAt`. */
export function hostOutage(run: Run):
  | {
      sessionId: string;
      hostId: string;
      hostOnline: boolean;
      since?: Date;
      credential: boolean;
      error: string;
      retryAt?: Date;
      raised: boolean;
    }
  | undefined {
  const o = run.offline;
  if (!o || !isLive(run)) return undefined;
  return {
    sessionId: o.sessionId,
    hostId: o.hostId,
    hostOnline: o.hostOnline,
    since: date(o.since),
    credential: o.cause === "credential",
    error: o.error,
    retryAt: date(o.retryAt),
    raised: o.raised,
  };
}

/** `the host local is offline`, `the runner of sess-1 is gone`, or `the
 * model's credential failed on the host local`. */
export function hostOutageLabel(o: {
  sessionId: string;
  hostId: string;
  hostOnline: boolean;
  credential?: boolean;
}): string {
  const host = o.hostId ? `the host ${o.hostId}` : `the host of ${o.sessionId}`;
  if (o.credential) return `the model's credential failed on ${host}`;
  if (o.hostOnline) return `the runner of ${o.sessionId} is gone`;
  return `${host} is offline`;
}

/** The error driving a run keeps failing with: the message, how often and
 * since when, and whether a person was told (a `stalled` item). */
export function lastError(
  run: Run,
): { message: string; count: number; since?: Date; at?: Date; raised: boolean } | undefined {
  const e = run.lastError;
  if (!e || !isLive(run)) return undefined;
  return {
    message: e.message,
    count: e.count,
    since: date(e.firstAt),
    at: date(e.at),
    raised: e.raised,
  };
}

/** `failed 3 times since 10:52:01`, or `failed once`. */
export function lastErrorLabel(e: { count: number; since?: Date }): string {
  const times = e.count === 1 ? "once" : `${e.count} times`;
  return `failed ${times}${e.since && e.count > 1 ? ` since ${e.since.toLocaleTimeString()}` : ""}`;
}

/** Which run controls apply, by the server's rules: pause a live run that
 * isn't paused, resume a paused one, cancel a live one, and retry any run
 * unless a retry is already ending this attempt. */
export function runActions(run: Run) {
  const live = isLive(run);
  const retrying = !!run.retryRequested;
  return {
    pause: live && run.state !== RunState.PAUSED && !retrying,
    resume: run.state === RunState.PAUSED,
    cancel: live,
    retry: !retrying,
    /** A retry is ending this attempt before the next one starts. */
    retrying,
  };
}
