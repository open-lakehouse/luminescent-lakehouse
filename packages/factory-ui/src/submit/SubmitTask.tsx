// Submit a one-task plan. The form creates the plan and its task; the
// review shows where each session would run (ResolvePlacements, which needs
// the graph to exist); confirming approves the new revision and starts
// executing it. Each call is a step: one that fails says so, and resuming
// carries on from it with what the earlier steps made. Going back edits the
// nodes already made, and discarding deletes the plan.

import { create } from "@bufbuild/protobuf";
import {
  KIND,
  type NodePlacement,
  NodeSpecSchema,
  type PlacementChoice,
  PlacementChoiceSchema,
  PlanSchema,
  packPayload,
  type Repo,
  TaskSchema,
} from "@open-lakehouse/factory-client";
import { Button, Input, Label, Textarea } from "@open-lakehouse/ui-kit";
import { useQueryClient } from "@tanstack/react-query";
import { type ReactNode, useMemo, useState } from "react";
import { useFactoryClient } from "../context.js";
import { PLACEMENT_SOURCE_LABEL } from "../model.js";
import { keys, useEnvironments, usePlacements, useRepos } from "../queries.js";

export interface SubmitTaskProps {
  /** Called once execution has started, with the new plan's root and task. */
  onSubmitted?: (root: string, task: string) => void;
  /** Opens a plan in the host (after a submission, or one left halfway). */
  onOpenPlan?: (root: string) => void;
}

/** The task as the form holds it. */
export interface TaskForm {
  repo: string;
  title: string;
  body: string;
  acceptance: string;
  baseBranch: string;
  /** USD, as typed; empty for no cap. */
  budget: string;
  /** An environment name, `decide`, or empty for the defaults. */
  environment: string;
}

/** The calls a submission makes, in order. */
export type SubmitStep = "plan" | "task" | "approve" | "start";

export const SUBMIT_STEP_LABEL: Record<SubmitStep, string> = {
  plan: "Create the plan",
  task: "Create the task",
  approve: "Approve the revision",
  start: "Start execution",
};

const STEPS: SubmitStep[] = ["plan", "task", "approve", "start"];

/** The plan root's spec: the task's title, its body as the goal, the repo
 * and the budget. */
export function planSpec(form: TaskForm, repo: Repo | undefined) {
  return create(NodeSpecSchema, {
    title: form.title.trim(),
    body: form.body,
    payload: packPayload(PlanSchema, {
      goal: form.body,
      repos: repo ? [repo] : [{ slug: form.repo }],
      budgetUsd: Number(form.budget) || 0,
    }),
  });
}

/** The task's spec: repo, title, body, acceptance and base branch. */
export function taskSpec(form: TaskForm) {
  return create(NodeSpecSchema, {
    title: form.title.trim(),
    body: form.body,
    payload: packPayload(TaskSchema, {
      repo: form.repo,
      acceptance: form.acceptance,
      baseBranch: form.baseBranch.trim(),
    }),
  });
}

/** The submission's placement: one environment (or `decide`) for every
 * session, else the defaults. */
export function placementChoice(form: TaskForm): PlacementChoice {
  return create(PlacementChoiceSchema, { environment: form.environment });
}

const EMPTY: TaskForm = {
  repo: "",
  title: "",
  body: "",
  acceptance: "",
  baseBranch: "",
  budget: "",
  environment: "",
};

type Phase = "form" | "review" | "done";

interface Failure {
  step: SubmitStep;
  message: string;
}

const selectClass =
  "h-10 rounded-md border border-input bg-background px-2 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring";

export function SubmitTask({ onSubmitted, onOpenPlan }: SubmitTaskProps) {
  const client = useFactoryClient();
  const qc = useQueryClient();
  const repos = useRepos();
  const envs = useEnvironments();
  const [form, setForm] = useState<TaskForm>(EMPTY);
  const [phase, setPhase] = useState<Phase>("form");
  const [root, setRoot] = useState<string>();
  const [task, setTask] = useState<string>();
  const [done, setDone] = useState<Set<SubmitStep>>(new Set());
  const [failure, setFailure] = useState<Failure>();
  const [busy, setBusy] = useState(false);
  const choice = useMemo(() => placementChoice(form), [form]);
  const placements = usePlacements(root, { environment: choice.environment }, phase === "review");

  const repo = (repos.data ?? []).find((r) => r.slug === form.repo);
  const set = (k: keyof TaskForm) => (v: string) => setForm((f) => ({ ...f, [k]: v }));
  const valid = !!form.repo && !!form.title.trim();

  const settle = async () => {
    await qc.invalidateQueries({ queryKey: keys.graphs });
    if (root) await qc.invalidateQueries({ queryKey: keys.graph(root) });
  };

  /** Run `fn` as `step`, recording it done or failed. */
  const run = async <T,>(step: SubmitStep, fn: () => Promise<T>): Promise<T> => {
    try {
      const out = await fn();
      setDone((d) => new Set(d).add(step));
      return out;
    } catch (e) {
      setFailure({ step, message: e instanceof Error ? e.message : String(e) });
      throw e;
    }
  };

  /** Create the plan and its task, or update them after going back. */
  const createNodes = async () => {
    setFailure(undefined);
    setBusy(true);
    try {
      let planRef = root;
      if (!planRef) {
        const res = await run("plan", () =>
          client.createNode({ parent: "", kind: KIND.plan, spec: planSpec(form, repo) }),
        );
        planRef = res.node?.ref ?? "";
        setRoot(planRef);
      } else {
        await run("plan", () =>
          client.updateNode({ ref: planRef as string, spec: planSpec(form, repo), etag: "" }),
        );
      }
      if (!task) {
        const res = await run("task", () =>
          client.createNode({ parent: planRef as string, kind: KIND.task, spec: taskSpec(form) }),
        );
        setTask(res.node?.ref ?? "");
      } else {
        await run("task", () => client.updateNode({ ref: task, spec: taskSpec(form), etag: "" }));
      }
      setPhase("review");
    } catch {
      // Recorded in `failure`.
    } finally {
      setBusy(false);
      await settle();
    }
  };

  /** Approve the current revision and start it, from `from` on. */
  const start = async (from: SubmitStep = "approve") => {
    if (!root || !task) return;
    setFailure(undefined);
    setBusy(true);
    try {
      let revision = "";
      if (from === "approve") {
        await run("approve", async () => {
          const current = await client.getGraph({ root });
          revision = current.revision;
          await client.approveRevision({ root, rootHash: revision });
        });
      } else {
        revision = (await client.getGraph({ root })).approvedRevision;
      }
      await run("start", () => client.startExecution({ root, revision, choice }));
      setPhase("done");
      onSubmitted?.(root, task);
    } catch {
      // Recorded in `failure`.
    } finally {
      setBusy(false);
      await settle();
    }
  };

  const resume = () => {
    if (!failure) return;
    if (failure.step === "plan" || failure.step === "task") void createNodes();
    else void start(failure.step);
  };

  const discard = async () => {
    if (!root) return;
    setBusy(true);
    try {
      await client.deleteNode({ ref: root, recursive: true });
      setRoot(undefined);
      setTask(undefined);
      setDone(new Set());
      setFailure(undefined);
      setForm(EMPTY);
      setPhase("form");
    } catch (e) {
      setFailure({ step: "plan", message: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
      await settle();
    }
  };

  return (
    <section
      aria-label="Submit a task"
      data-testid="factory-submit"
      className="flex h-full min-h-0 flex-col gap-4 overflow-auto bg-background p-4 text-sm text-foreground"
    >
      <h2 className="text-base font-medium">Submit a task</h2>
      {phase === "form" ? (
        <form
          className="flex max-w-2xl flex-col gap-3"
          onSubmit={(e) => {
            e.preventDefault();
            if (valid && !busy) void createNodes();
          }}
        >
          <Field label="Repo" htmlFor="submit-repo">
            <select
              id="submit-repo"
              className={selectClass}
              value={form.repo}
              onChange={(e) => set("repo")(e.target.value)}
              required
            >
              <option value="">Choose a repo…</option>
              {(repos.data ?? []).map((r) => (
                <option key={r.slug} value={r.slug}>
                  {r.slug}
                </option>
              ))}
            </select>
          </Field>
          <Field label="Title" htmlFor="submit-title">
            <Input
              id="submit-title"
              value={form.title}
              onChange={(e) => set("title")(e.target.value)}
              required
            />
          </Field>
          <Field label="What to do (markdown)" htmlFor="submit-body">
            <Textarea
              id="submit-body"
              rows={6}
              value={form.body}
              onChange={(e) => set("body")(e.target.value)}
            />
          </Field>
          <Field label="Acceptance" htmlFor="submit-acceptance">
            <Textarea
              id="submit-acceptance"
              rows={3}
              value={form.acceptance}
              onChange={(e) => set("acceptance")(e.target.value)}
            />
          </Field>
          <div className="grid grid-cols-3 gap-3">
            <Field label="Base branch" htmlFor="submit-base">
              <Input
                id="submit-base"
                placeholder={repo?.defaultBranch || "default branch"}
                value={form.baseBranch}
                onChange={(e) => set("baseBranch")(e.target.value)}
              />
            </Field>
            <Field label="Budget (USD)" htmlFor="submit-budget">
              <Input
                id="submit-budget"
                type="number"
                min={0}
                step="any"
                placeholder="no cap"
                value={form.budget}
                onChange={(e) => set("budget")(e.target.value)}
              />
            </Field>
            <Field label="Environment" htmlFor="submit-env">
              <select
                id="submit-env"
                className={selectClass}
                value={form.environment}
                onChange={(e) => set("environment")(e.target.value)}
              >
                <option value="">
                  Defaults
                  {envs.data?.defaultEnvironment ? ` (${envs.data.defaultEnvironment})` : ""}
                </option>
                {(envs.data?.environments ?? []).map((e) => (
                  <option key={e.name} value={e.name}>
                    {e.name}
                    {e.description ? `: ${e.description}` : ""}
                  </option>
                ))}
                <option value="decide">Let the Decider pick</option>
              </select>
            </Field>
          </div>
          <div className="flex gap-2">
            <Button type="submit" disabled={!valid || busy}>
              {root ? "Save and review" : "Review"}
            </Button>
            {root ? (
              <Button
                type="button"
                variant="outline"
                disabled={busy}
                onClick={() => setPhase("review")}
              >
                Back to the review
              </Button>
            ) : null}
          </div>
        </form>
      ) : null}

      {phase === "review" ? (
        <div className="flex max-w-3xl flex-col gap-3" data-testid="submit-review">
          <p>
            <span className="font-medium">{form.title}</span> on <code>{form.repo}</code>
            {form.budget ? `, budget $${form.budget}` : ""}.
          </p>
          <h3 className="text-xs font-medium text-muted-foreground">Where each session runs</h3>
          {placements.isLoading ? (
            <p className="text-muted-foreground">Placing…</p>
          ) : placements.error ? (
            <p role="alert" className="text-destructive">
              {placements.error.message}
            </p>
          ) : (
            <Placements rows={placements.data?.placements ?? []} />
          )}
          {placements.data && !placements.data.placeable ? (
            <p className="text-destructive" data-testid="unplaceable">
              Some sessions can't be placed. Go back and pick another environment.
            </p>
          ) : null}
          <div className="flex gap-2">
            <Button
              disabled={busy || !placements.data?.placeable || !!failure}
              onClick={() => void start()}
            >
              Approve and start
            </Button>
            <Button variant="outline" disabled={busy} onClick={() => setPhase("form")}>
              Back
            </Button>
            <Button variant="destructive" disabled={busy} onClick={() => void discard()}>
              Discard
            </Button>
          </div>
        </div>
      ) : null}

      {phase === "done" && root ? (
        <p data-testid="submit-done">
          Started. The task runs once the reconciler picks it up.{" "}
          {onOpenPlan ? (
            <button type="button" className="underline" onClick={() => onOpenPlan(root)}>
              Open the plan
            </button>
          ) : null}
        </p>
      ) : null}

      {done.size || failure ? (
        <Progress done={done} failure={failure} busy={busy} onResume={resume}>
          {failure && root && onOpenPlan ? (
            <button type="button" className="underline" onClick={() => onOpenPlan(root)}>
              Open the plan
            </button>
          ) : null}
        </Progress>
      ) : null}
    </section>
  );
}

function Field({
  label,
  htmlFor,
  children,
}: {
  label: string;
  htmlFor: string;
  children: ReactNode;
}) {
  return (
    <div className="flex flex-col gap-1.5">
      <Label htmlFor={htmlFor} className="text-xs text-muted-foreground">
        {label}
      </Label>
      {children}
    </div>
  );
}

function Placements({ rows }: { rows: NodePlacement[] }) {
  if (!rows.length) return <p className="text-muted-foreground">No sessions to place.</p>;
  return (
    <table className="w-full text-left text-xs" aria-label="Placements">
      <thead className="text-muted-foreground">
        <tr>
          <th className="py-1 font-normal">Role</th>
          <th className="py-1 font-normal">Profile</th>
          <th className="py-1 font-normal">Environment</th>
          <th className="py-1 font-normal">Why</th>
        </tr>
      </thead>
      <tbody>
        {rows.map((p) => (
          <tr key={`${p.node}-${p.role}`} className="border-t align-top">
            <td className="py-1">{p.role}</td>
            <td className="py-1">{p.profile}</td>
            <td className="py-1">
              {p.environment || (p.problem ? "none" : "the Decider picks")}
              {p.eligible.length ? (
                <span className="block text-muted-foreground">fits: {p.eligible.join(", ")}</span>
              ) : null}
            </td>
            <td className="py-1">
              {p.problem ? (
                <span className="text-destructive">{p.problem}</span>
              ) : (
                PLACEMENT_SOURCE_LABEL[p.source]
              )}
              {p.note ? <span className="block text-muted-foreground">{p.note}</span> : null}
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

function Progress({
  done,
  failure,
  busy,
  onResume,
  children,
}: {
  done: Set<SubmitStep>;
  failure?: Failure;
  busy: boolean;
  onResume: () => void;
  children?: ReactNode;
}) {
  const made = STEPS.filter((s) => done.has(s) && s !== failure?.step);
  return (
    <div
      className="flex max-w-2xl flex-col gap-2 rounded-md border p-3"
      data-testid="submit-progress"
    >
      <ol className="flex flex-col gap-0.5 text-xs">
        {STEPS.map((s) => (
          <li key={s} data-testid={`submit-step-${s}`}>
            {failure?.step === s ? "✗" : done.has(s) ? "✓" : "·"} {SUBMIT_STEP_LABEL[s]}
          </li>
        ))}
      </ol>
      {failure ? (
        <div role="alert" className="flex flex-col gap-2 text-xs">
          <p className="text-destructive">
            {SUBMIT_STEP_LABEL[failure.step]} failed: {failure.message}
          </p>
          <p>
            {made.length
              ? `Done: ${made.map((s) => SUBMIT_STEP_LABEL[s].toLowerCase()).join(", ")}. `
              : ""}
            Resume from “{SUBMIT_STEP_LABEL[failure.step].toLowerCase()}”.
          </p>
          <div className="flex gap-2">
            <Button size="sm" disabled={busy} onClick={onResume}>
              Resume
            </Button>
            {children}
          </div>
        </div>
      ) : null}
    </div>
  );
}
