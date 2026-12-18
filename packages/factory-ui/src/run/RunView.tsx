// One run: its stage and state (and, while paused, who paused it and how;
// while starting or waiting on the inbox, that; the error driving it keeps
// failing with, while it does),
// each step with its session's status, cost and Omnigent link and the
// sub-agents' sessions under it, the PRs with their place in a PR group, its
// place in line while it waits, and the controls: pause, resume, retry and
// cancel. Live through the graph's watch.

import { isMessage } from "@bufbuild/protobuf";
import {
  DecisionRecordSchema,
  GateWaitSchema,
  type OmnigentSession,
  type PullRequest,
  RunState,
  type Step,
  StepKind,
  StepState,
  type SubSession,
  unpackPayload,
} from "@open-lakehouse/factory-client";
import { Badge, Button, Input } from "@open-lakehouse/ui-kit";
import { useState } from "react";
import { ordinal, prLabel, pullRequests, queuePlace, stageLabel, usd } from "../model.js";
import {
  date,
  hostOutage,
  hostOutageLabel,
  inboxWait,
  lastError,
  lastErrorLabel,
  pauseLabel,
  runActions,
  runSessions,
  runStateLabel,
  type SessionNode,
} from "../operate.js";
import { useGraph, usePlaces, useRun, useRunMutations, useWatchGraph } from "../queries.js";

export interface RunViewProps {
  /** The graph's root ref. */
  root: string;
  /** The run's ref. */
  run: string;
  /** Opens a session in the host; without it, a session links to its
   * Omnigent `ui_url`, if it has one. */
  onOpenSession?: (sessionId: string) => void;
  /** Opens the run's node (its plan) in the host. */
  onOpenNode?: (root: string, node: string) => void;
  /** Opens the inbox, from the note that the run waits on it. */
  onOpenInbox?: () => void;
}

const STEP_STATE_LABEL: Record<StepState, string> = {
  [StepState.UNSPECIFIED]: "",
  [StepState.PENDING]: "pending",
  [StepState.ACTIVE]: "active",
  [StepState.SUCCEEDED]: "succeeded",
  [StepState.FAILED]: "failed",
  [StepState.CANCELED]: "canceled",
};

export function RunView({ root, run: ref, onOpenSession, onOpenNode, onOpenInbox }: RunViewProps) {
  const query = useRun(root, ref);
  useWatchGraph(root);
  const run = query.data;
  const places = usePlaces(!!run?.waiting).data;
  const graph = useGraph(root);
  const m = useRunMutations(root);
  const [reason, setReason] = useState("");

  if (query.isLoading) return <p className="p-4 text-sm text-muted-foreground">Loading the run…</p>;
  if (query.error || !run) {
    return (
      <p role="alert" className="p-4 text-sm text-destructive">
        {query.error?.message ?? `No run ${ref}`}
      </p>
    );
  }

  const node = graph.data?.graph?.nodes.find((n) => n.ref === run.node);
  const actions = runActions(run);
  const queued = queuePlace(run, places);
  const prs = pullRequests(run);
  const sessionsByStep = new Map(runSessions(run).map((s) => [s.step, s]));
  const pending =
    m.pause.isPending || m.resume.isPending || m.retry.isPending || m.cancel.isPending;
  const error = m.pause.error ?? m.resume.error ?? m.retry.error ?? m.cancel.error;
  const pausedAt = date(run.pause?.at);
  const inbox = inboxWait(run);
  const failing = lastError(run);
  const outage = hostOutage(run);

  return (
    <section
      aria-label="Run"
      data-testid="factory-run"
      className="flex h-full min-h-0 flex-col gap-4 overflow-auto bg-background p-4 text-sm text-foreground"
    >
      <header className="flex flex-col gap-1">
        <h2 className="text-base font-medium">
          {onOpenNode ? (
            <button
              type="button"
              className="hover:underline"
              onClick={() => onOpenNode(root, run.node)}
            >
              {node?.spec?.title ?? run.node}
            </button>
          ) : (
            (node?.spec?.title ?? run.node)
          )}
        </h2>
        <p className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
          <span>
            Run {run.attempt}
            {run.executor ? ` (${run.executor})` : ""}
          </span>
          {run.stage ? <span className="text-foreground">{stageLabel(run.stage)}</span> : null}
          <Badge
            data-testid="run-state"
            variant={
              run.state === RunState.FAILED
                ? "destructive"
                : run.state === RunState.COMPLETED
                  ? "success"
                  : "primary"
            }
          >
            {runStateLabel(run)}
          </Badge>
          <span className="ml-auto" data-testid="run-cost">
            {usd(run.costUsd)}
          </span>
        </p>
      </header>

      {run.state === RunState.PAUSED && run.pause ? (
        <div
          className="rounded-md border border-amber-500/50 bg-amber-500/10 p-2"
          data-testid="run-paused"
        >
          Paused: {pauseLabel(run.pause)}
          {pausedAt ? ` at ${pausedAt.toLocaleString()}` : ""}.
          {run.pause.detail ? (
            <q className="block text-muted-foreground">{run.pause.detail}</q>
          ) : null}
        </div>
      ) : null}
      {run.retryRequested ? (
        <p className="rounded-md border border-dashed p-2" data-testid="run-retrying">
          Ending this attempt ({run.retryRequested}); the next one starts once it has.
        </p>
      ) : null}
      {run.error ? <p className="text-destructive">{run.error}</p> : null}
      {failing ? (
        <div
          role="alert"
          className="rounded-md border border-destructive/50 bg-destructive/10 p-2"
          data-testid="run-last-error"
        >
          <p>
            Driving this run {lastErrorLabel(failing)}
            {failing.raised ? "; the inbox has it" : "; the factory keeps trying"}.
          </p>
          <p className="break-words font-mono text-xs">{failing.message}</p>
        </div>
      ) : null}
      {outage ? (
        <p
          className="rounded-md border border-amber-500/50 bg-amber-500/10 p-2"
          data-testid="run-host-offline"
        >
          Waiting: {hostOutageLabel(outage)}
          {outage.since ? ` since ${outage.since.toLocaleString()}` : ""}.{" "}
          {outage.credential
            ? outage.hostOnline
              ? `The factory retries the turn${outage.retryAt ? ` at ${outage.retryAt.toLocaleString()}` : ""}${outage.raised ? "; the inbox has it" : ""}.`
              : "The factory retries the turn when the host reconnects."
            : outage.hostOnline
              ? "The factory restarts it if it doesn't come back."
              : "The run carries on when the host reconnects."}
        </p>
      ) : null}
      {inbox ? (
        <div
          className="flex flex-wrap items-center gap-2 rounded-md border border-sky-500/50 bg-sky-500/10 p-2"
          data-testid="run-inbox-wait"
        >
          <span>
            Waiting on the inbox: {inbox.items.length} item{inbox.items.length === 1 ? "" : "s"}
            {inbox.since ? `, since ${inbox.since.toLocaleString()}` : ""}.
          </span>
          {onOpenInbox ? (
            <Button size="xs" variant="outline" onClick={onOpenInbox}>
              Open the inbox
            </Button>
          ) : null}
        </div>
      ) : null}
      {queued ? (
        <p className="rounded-md border border-dashed p-2" data-testid="run-waiting">
          Waiting for a place in <span className="font-medium">{queued.environment}</span>
          {queued.position
            ? `: ${ordinal(queued.position)} of ${queued.waiting} in line, ${queued.held} of ${queued.max} places taken`
            : ""}
          {queued.since ? `, since ${queued.since.toLocaleString()}` : ""}.
        </p>
      ) : null}

      <fieldset className="flex flex-wrap items-center gap-2" aria-label="Run controls">
        <Input
          aria-label="Reason"
          placeholder="Reason (optional)"
          className="h-9 w-56"
          value={reason}
          onChange={(e) => setReason(e.target.value)}
        />
        {actions.pause ? (
          <Button
            size="sm"
            variant="outline"
            disabled={pending}
            onClick={() => m.pause.mutate({ run: run.ref, reason: reason.trim() })}
          >
            Pause
          </Button>
        ) : null}
        {actions.resume ? (
          <Button size="sm" disabled={pending} onClick={() => m.resume.mutate(run.ref)}>
            Resume
          </Button>
        ) : null}
        <Button
          size="sm"
          variant="outline"
          disabled={pending || !actions.retry}
          onClick={() => m.retry.mutate(run.ref)}
        >
          {actions.retrying ? "Ending this attempt…" : "Retry"}
        </Button>
        {actions.cancel ? (
          <Button
            size="sm"
            variant="destructive"
            disabled={pending}
            onClick={() => m.cancel.mutate({ run: run.ref, reason: reason.trim() })}
          >
            Cancel
          </Button>
        ) : null}
      </fieldset>
      {error ? (
        <p role="alert" className="text-xs text-destructive">
          {error.message}
        </p>
      ) : null}

      <section aria-label="Steps" className="flex flex-col gap-2">
        <h3 className="text-xs font-medium text-muted-foreground">Steps</h3>
        {run.steps.length ? (
          <ol className="flex flex-col gap-2">
            {run.steps.map((step) => (
              <StepItem
                key={step.index}
                step={step}
                session={sessionsByStep.get(step.index)}
                onOpenSession={onOpenSession}
              />
            ))}
          </ol>
        ) : (
          <p className="text-xs text-muted-foreground">No steps yet.</p>
        )}
      </section>

      {prs.length ? (
        <section aria-label="Pull requests" className="flex flex-col gap-1">
          <h3 className="text-xs font-medium text-muted-foreground">Pull requests</h3>
          <ul className="flex flex-col gap-1">
            {prs.map((pr) => (
              <PrItem key={pr.url} pr={pr} />
            ))}
          </ul>
        </section>
      ) : null}
    </section>
  );
}

function StepItem({
  step,
  session,
  onOpenSession,
}: {
  step: Step;
  session?: { session: OmnigentSession; tree: SessionNode[] };
  onOpenSession?: (sessionId: string) => void;
}) {
  const payload = unpackPayload(step.payload);
  return (
    <li className="rounded-md border p-2" data-testid={`step-${step.index}`}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium">{step.name || `step ${step.index}`}</span>
        <span className="text-xs text-muted-foreground">{STEP_STATE_LABEL[step.state]}</span>
        {session ? (
          <>
            <SessionBadges
              status={session.session.status}
              stopped={session.session.stopped}
              archived={session.session.archived}
            />
            <span className="ml-auto text-xs">{usd(session.session.costUsd)}</span>
            <OpenSession
              id={session.session.sessionId}
              url={session.session.uiUrl}
              label={step.name || `step ${step.index}`}
              onOpenSession={onOpenSession}
            />
          </>
        ) : null}
      </div>
      {session ? (
        <>
          <p className="text-xs text-muted-foreground">
            {[
              session.session.spec?.agentName,
              session.session.spec?.harness,
              session.session.spec?.model,
              session.session.spec?.environment && `in ${session.session.spec.environment}`,
            ]
              .filter(Boolean)
              .join(" · ")}
          </p>
          <code className="text-[11px] text-muted-foreground">{session.session.sessionId}</code>
          {session.session.lastError ? (
            <p className="text-xs text-destructive">{session.session.lastError}</p>
          ) : null}
          {session.tree.length ? (
            <SubSessions nodes={session.tree} onOpenSession={onOpenSession} />
          ) : null}
        </>
      ) : step.kind === StepKind.WAIT && isMessage(payload, GateWaitSchema) ? (
        <p className="text-xs text-muted-foreground">
          {payload.gate ? `waiting on ${payload.gate}` : "waiting on its PRs"}
          {payload.observed ? `: ${payload.observed}` : ""}
        </p>
      ) : step.kind === StepKind.DECISION && isMessage(payload, DecisionRecordSchema) ? (
        <p className="text-xs text-muted-foreground">
          {payload.question}: {payload.answer}
          {payload.fallback ? " (fallback)" : ""}
        </p>
      ) : null}
    </li>
  );
}

function SubSessions({
  nodes,
  onOpenSession,
}: {
  nodes: SessionNode[];
  onOpenSession?: (sessionId: string) => void;
}) {
  return (
    <ul className="mt-1 flex flex-col gap-1 border-l pl-3" aria-label="Sub-agents">
      {nodes.map(({ session, children }) => (
        <li key={session.sessionId} data-testid={`sub-session-${session.sessionId}`}>
          <SubSessionRow session={session} onOpenSession={onOpenSession} />
          {children.length ? <SubSessions nodes={children} onOpenSession={onOpenSession} /> : null}
        </li>
      ))}
    </ul>
  );
}

function SubSessionRow({
  session,
  onOpenSession,
}: {
  session: SubSession;
  onOpenSession?: (sessionId: string) => void;
}) {
  return (
    <div className="flex flex-wrap items-center gap-2 text-xs">
      <span className="font-medium">{session.name || "sub-agent"}</span>
      <SessionBadges
        status={session.status}
        stopped={session.stopped}
        archived={session.archived}
      />
      <code className="text-[11px] text-muted-foreground">{session.sessionId}</code>
      <OpenSession
        id={session.sessionId}
        url={session.uiUrl}
        label={session.name || session.sessionId}
        onOpenSession={onOpenSession}
      />
    </div>
  );
}

function SessionBadges(p: { status: string; stopped: boolean; archived: boolean }) {
  return (
    <>
      {p.status ? <span className="text-xs text-muted-foreground">{p.status}</span> : null}
      {p.stopped ? (
        <Badge variant="outline" className="px-1 py-0 text-[10px]">
          stopped
        </Badge>
      ) : null}
      {p.archived ? (
        <Badge variant="outline" className="px-1 py-0 text-[10px]">
          archived
        </Badge>
      ) : null}
    </>
  );
}

function OpenSession({
  id,
  url,
  label,
  onOpenSession,
}: {
  id: string;
  url: string;
  label: string;
  onOpenSession?: (sessionId: string) => void;
}) {
  if (onOpenSession && id) {
    return (
      <button
        type="button"
        className="text-xs underline"
        aria-label={`Open session ${label}`}
        onClick={() => onOpenSession(id)}
      >
        open
      </button>
    );
  }
  if (!url) return null;
  return (
    <a
      href={url}
      target="_blank"
      rel="noreferrer"
      className="text-xs underline"
      aria-label={`Open session ${label} in Omnigent`}
    >
      Omnigent
    </a>
  );
}

function PrItem({ pr }: { pr: PullRequest }) {
  const group = pr.group?.name
    ? `${pr.group.position} of ${pr.group.of || "?"} in ${pr.group.name}`
    : "";
  return (
    <li className="flex flex-wrap items-center gap-2" data-testid={`pr-${pr.number}`}>
      <a href={pr.url} target="_blank" rel="noreferrer" className="underline">
        {prLabel(pr)}
      </a>
      <span className="truncate" title={pr.title}>
        {pr.title}
      </span>
      {group ? <span className="text-xs text-muted-foreground">{group}</span> : null}
      <span className="ml-auto text-xs text-muted-foreground">
        {[pr.state, pr.draft && "draft", pr.checks, pr.reviewDecision].filter(Boolean).join(" · ")}
      </span>
    </li>
  );
}
