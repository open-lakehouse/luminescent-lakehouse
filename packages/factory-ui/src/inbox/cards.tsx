// The inbox's cards, one per attention kind: what each shows, and the
// resolutions it offers (docs/factory/operating.md).

import {
  type AmendmentDetail,
  type AskDetail,
  AttentionKind,
  type PauseInfo,
  type ProposalDetail,
  Resolution,
} from "@open-lakehouse/factory-client";
import { Button, Input, Label, Textarea } from "@open-lakehouse/ui-kit";
import { useMemo, useState } from "react";
import { PlanDiffView } from "../diff/PlanDiffView.js";
import { prLabel, pullRequests, shortHash, stageLabel, submittedRevision } from "../model.js";
import {
  askHolder,
  askShape,
  askTarget,
  attentionDetail,
  date,
  draftContent,
  type FormField,
  type FormValues,
  formContent,
  formDefaults,
  formFields,
  formProblems,
  isLive,
  type Picks,
  pausePassive,
  pauseSignal,
  proposalOutcome,
  questionContent,
  questionsAnswered,
  runStateLabel,
} from "../operate.js";
import {
  type InboxItem,
  useGraph,
  usePlanState,
  useRefreshOnFocus,
  useRepos,
  useRun,
} from "../queries.js";
import { type ItemAction, ItemCard, type ItemLinks } from "./ItemCard.js";

const selectClass =
  "h-9 rounded-md border border-input bg-background px-2 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring";

/** The card for `entry`, by its kind. */
export function AttentionCard({ entry, links }: { entry: InboxItem; links: ItemLinks }) {
  const detail = attentionDetail(entry.item);
  switch (entry.item.kind) {
    case AttentionKind.ASK:
      return detail.case === "ask" ? (
        <AskCard entry={entry} ask={detail.value} links={links} />
      ) : (
        <DismissCard entry={entry} links={links} />
      );
    case AttentionKind.APPROVAL:
      return (
        <ApprovalCard
          entry={entry}
          amendment={detail.case === "amendment" ? detail.value : undefined}
          links={links}
        />
      );
    case AttentionKind.PROPOSAL:
      return (
        <ProposalCard
          entry={entry}
          proposal={detail.case === "proposal" ? detail.value : undefined}
          links={links}
        />
      );
    case AttentionKind.STALLED:
    case AttentionKind.REVIEW_ESCALATION:
      return <RunTroubleCard entry={entry} links={links} />;
    case AttentionKind.INTERVENTION:
      return (
        <InterventionCard
          entry={entry}
          pause={detail.case === "pause" ? detail.value : undefined}
          links={links}
        />
      );
    case AttentionKind.MERGE:
      return <MergeCard entry={entry} links={links} />;
    case AttentionKind.CLEANUP:
      return (
        <ItemCard
          entry={entry}
          links={links}
          actions={[
            {
              label: "Delete the worktree",
              resolution: Resolution.ACCEPT,
              variant: "destructive",
            },
            { label: "Keep it", resolution: Resolution.DISMISS },
          ]}
        />
      );
    case AttentionKind.GATE:
      return (
        <ItemCard
          entry={entry}
          links={links}
          actions={[
            { label: "Confirm", resolution: Resolution.ACCEPT, variant: "default" },
            { label: "Dismiss", resolution: Resolution.DISMISS },
          ]}
        />
      );
    default:
      return <DismissCard entry={entry} links={links} />;
  }
}

function DismissCard({ entry, links }: { entry: InboxItem; links: ItemLinks }) {
  return (
    <ItemCard
      entry={entry}
      links={links}
      actions={[{ label: "Dismiss", resolution: Resolution.DISMISS }]}
    />
  );
}

function SessionLink({ id, links }: { id: string; links: ItemLinks }) {
  if (!id) return null;
  return links.onOpenSession ? (
    <button
      type="button"
      className="font-mono underline"
      aria-label={`Open session ${id}`}
      onClick={() => links.onOpenSession?.(id)}
    >
      {id}
    </button>
  ) : (
    <code>{id}</code>
  );
}

// --- ask ---------------------------------------------------------------------

function AskCard({ entry, ask, links }: { entry: InboxItem; ask: AskDetail; links: ItemLinks }) {
  const shape = askShape(ask);
  const [picks, setPicks] = useState<Picks>({});
  const fields = useMemo(() => formFields(ask.requestedSchema), [ask.requestedSchema]);
  const [values, setValues] = useState<FormValues>(() => formDefaults(fields));
  const target = askTarget(ask);
  const holder = askHolder(ask);
  const problems = shape === "form" ? formProblems(fields, values) : [];

  let accept: ItemAction;
  if (shape === "questions") {
    accept = {
      label: "Answer",
      resolution: Resolution.ACCEPT,
      variant: "default",
      content: () => questionContent(ask.questions, picks),
      disabled: !questionsAnswered(ask.questions, picks),
    };
  } else if (shape === "form") {
    accept = {
      label: "Send",
      resolution: Resolution.ACCEPT,
      variant: "default",
      content: () => formContent(fields, values),
      disabled: problems.length > 0,
    };
  } else {
    accept = { label: "Allow", resolution: Resolution.ACCEPT, variant: "default" };
  }
  const decline: ItemAction = {
    label: shape === "permission" ? "Deny" : "Decline",
    resolution: Resolution.DECLINE,
  };

  return (
    <ItemCard
      entry={entry}
      links={links}
      actions={[accept, decline]}
      resolvedDetail={
        // Why its answer wasn't delivered, or why the factory closed it.
        ask.outcome ? <span data-testid="ask-outcome">{sentence(ask.outcome)}</span> : null
      }
    >
      <p className="text-xs text-muted-foreground" data-testid="ask-from">
        {ask.subAgent ? (
          <>
            asked by the sub-agent{" "}
            <span className="font-medium text-foreground">{ask.subAgent}</span> (
            <SessionLink id={target} links={links} />) under{" "}
            <SessionLink id={holder} links={links} />
          </>
        ) : (
          <>
            asked on <SessionLink id={target} links={links} />
          </>
        )}
        {ask.tool && ask.tool !== "AskUserQuestion" ? ` · ${ask.tool}` : ""}
        {ask.policyName && ask.policyName !== ask.tool ? ` · policy ${ask.policyName}` : ""}
      </p>
      {ask.message ? <p>{ask.message}</p> : null}
      {shape === "questions" ? (
        <Questions ask={ask} itemRef={entry.item.ref} picks={picks} onChange={setPicks} />
      ) : null}
      {shape === "form" ? (
        <FormAsk
          fields={fields}
          values={values}
          onChange={setValues}
          itemRef={entry.item.ref}
          problems={problems}
        />
      ) : null}
      {shape === "permission" && ask.contentPreview ? (
        <pre className="max-h-48 overflow-auto rounded-md bg-muted p-2 text-xs">
          {prettyJson(ask.contentPreview)}
        </pre>
      ) : null}
    </ItemCard>
  );
}

/** `its tool call ended` → `Its tool call ended.` */
function sentence(text: string): string {
  const s = text.charAt(0).toUpperCase() + text.slice(1);
  return /[.!?]$/.test(s) ? s : `${s}.`;
}

function prettyJson(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

function Questions({
  ask,
  itemRef,
  picks,
  onChange,
}: {
  ask: AskDetail;
  itemRef: string;
  picks: Picks;
  onChange: (p: Picks) => void;
}) {
  return (
    <div className="flex flex-col gap-3">
      {ask.questions.map((q, qi) => {
        const name = `${itemRef}-q${qi}`;
        const picked = picks[q.question] ?? [];
        return (
          <fieldset key={q.question} className="flex flex-col gap-1">
            <legend className="mb-1 text-sm">
              {q.header ? <span className="font-medium">{q.header}: </span> : null}
              {q.question}
              {q.multiSelect ? (
                <span className="text-xs text-muted-foreground"> (pick any)</span>
              ) : null}
            </legend>
            {q.options.map((o) => (
              <label key={o.label} className="flex items-start gap-2">
                <input
                  type={q.multiSelect ? "checkbox" : "radio"}
                  name={name}
                  value={o.label}
                  checked={picked.includes(o.label)}
                  onChange={(e) => {
                    const next = q.multiSelect
                      ? e.target.checked
                        ? [...picked, o.label]
                        : picked.filter((l) => l !== o.label)
                      : [o.label];
                    onChange({ ...picks, [q.question]: next });
                  }}
                  className="mt-1"
                />
                <span>
                  {o.label}
                  {o.description ? (
                    <span className="block text-xs text-muted-foreground">{o.description}</span>
                  ) : null}
                </span>
              </label>
            ))}
          </fieldset>
        );
      })}
    </div>
  );
}

function FormAsk({
  fields,
  values,
  onChange,
  itemRef,
  problems,
}: {
  fields: FormField[];
  values: FormValues;
  onChange: (v: FormValues) => void;
  itemRef: string;
  problems: string[];
}) {
  const set = (name: string, v: string | boolean) => onChange({ ...values, [name]: v });
  return (
    <div className="flex flex-col gap-2">
      {fields.map((f) => {
        const id = `${itemRef}-${f.name}`;
        const label = `${f.title}${f.required ? " *" : ""}`;
        if (f.type === "boolean") {
          return (
            <label key={f.name} className="flex items-center gap-2">
              <input
                id={id}
                type="checkbox"
                checked={values[f.name] === true}
                onChange={(e) => set(f.name, e.target.checked)}
              />
              {label}
            </label>
          );
        }
        return (
          <div key={f.name} className="flex flex-col gap-1">
            <Label htmlFor={id} className="text-xs text-muted-foreground">
              {label}
            </Label>
            {f.options ? (
              <select
                id={id}
                className={selectClass}
                value={String(values[f.name] ?? "")}
                onChange={(e) => set(f.name, e.target.value)}
              >
                <option value="">Choose…</option>
                {f.options.map((o) => (
                  <option key={o} value={o}>
                    {o}
                  </option>
                ))}
              </select>
            ) : (
              <Input
                id={id}
                type={f.type === "string" ? "text" : "number"}
                value={String(values[f.name] ?? "")}
                onChange={(e) => set(f.name, e.target.value)}
              />
            )}
            {f.description ? (
              <span className="text-xs text-muted-foreground">{f.description}</span>
            ) : null}
          </div>
        );
      })}
      {problems.length ? (
        <p className="text-xs text-muted-foreground">{problems.join("; ")}</p>
      ) : null}
    </div>
  );
}

// --- approval ----------------------------------------------------------------

function ApprovalCard({
  entry,
  amendment,
  links,
}: {
  entry: InboxItem;
  amendment?: AmendmentDetail;
  links: ItemLinks;
}) {
  const { root, item } = entry;
  const graph = useGraph(item.resolved ? undefined : root);
  const planState = usePlanState(item.resolved || amendment ? undefined : root);
  const base = graph.data?.approvedRevision ?? "";
  // A submitted plan's own approval: one step approves and starts it, and
  // returning it sends the comment back as notes. An amendment's approves
  // its revision.
  const submitted =
    !amendment && planState.data?.approval === item.ref
      ? submittedRevision(planState.data)
      : undefined;
  const target = amendment?.revision || submitted || graph.data?.revision || "";
  const actions: ItemAction[] = submitted
    ? [
        {
          label: "Approve and start",
          resolution: Resolution.ACCEPT,
          variant: "default",
          plan: { revision: submitted },
        },
        {
          label: "Return with notes",
          resolution: Resolution.DECLINE,
          plan: { revision: submitted },
          needsComment: true,
        },
      ]
    : [
        { label: "Approve", resolution: Resolution.ACCEPT, variant: "default" },
        { label: "Decline", resolution: Resolution.DECLINE },
      ];
  const held =
    item.resolved && item.resolution === "decline" && amendment ? (
      <span data-testid="amendment-held">
        Revision <code title={amendment.revision}>{shortHash(amendment.revision)}</code> is held: a
        later revision asks again.
      </span>
    ) : null;
  return (
    <ItemCard entry={entry} links={links} resolvedDetail={held} actions={actions}>
      {amendment?.reasons.length ? (
        <ul className="list-disc pl-5 text-xs">
          {amendment.reasons.map((r) => (
            <li key={r}>{r}</li>
          ))}
        </ul>
      ) : null}
      {!item.resolved && target ? (
        <div className="max-h-80 overflow-auto rounded-md border" data-testid="approval-diff">
          <PlanDiffView root={root} base={base} target={target} modes={["tree"]} />
        </div>
      ) : null}
    </ItemCard>
  );
}

// --- proposal ----------------------------------------------------------------

function ProposalCard({
  entry,
  proposal,
  links,
}: {
  entry: InboxItem;
  proposal?: ProposalDetail;
  links: ItemLinks;
}) {
  const { root, item } = entry;
  const draft = proposal?.draft;
  const [edit, setEdit] = useState({
    title: draft?.title ?? "",
    repo: draft?.repo ?? "",
    body: draft?.body ?? "",
    baseBranch: draft?.baseBranch ?? "",
  });
  const repos = useRepos();
  const graph = useGraph(root);
  const added = proposal?.added
    ? graph.data?.graph?.nodes.find((n) => n.ref === proposal.added)
    : undefined;
  const outcome = proposal ? proposalOutcome(item, proposal, added) : undefined;
  const repoOptions = useMemo(() => {
    const slugs = (repos.data ?? []).map((r) => r.slug);
    return edit.repo && !slugs.includes(edit.repo) ? [edit.repo, ...slugs] : slugs;
  }, [repos.data, edit.repo]);
  const id = (f: string) => `${item.ref}-${f}`;

  const openAdded = (node: string) =>
    links.onOpenNode ? (
      <button type="button" className="underline" onClick={() => links.onOpenNode?.(root, node)}>
        Open {added?.spec?.title ?? "the task"}
      </button>
    ) : null;
  let resolvedDetail = null;
  switch (outcome?.case) {
    case "added":
      resolvedDetail = (
        <span data-testid="proposal-outcome">Added a task. {openAdded(outcome.node)}</span>
      );
      break;
    case "waiting-approval":
      resolvedDetail = (
        <span data-testid="proposal-outcome">
          Added a task, waiting on approval. {openAdded(outcome.node)}
        </span>
      );
      break;
    case "nothing":
      resolvedDetail = <span data-testid="proposal-outcome">Added nothing: {outcome.reason}.</span>;
      break;
    case "pending":
      resolvedDetail = <span data-testid="proposal-outcome">Accepted; adding the task…</span>;
      break;
  }

  return (
    <ItemCard
      entry={entry}
      links={links}
      resolvedDetail={resolvedDetail}
      actions={[
        {
          label: draft ? "Accept and add the task" : "Accept",
          resolution: Resolution.ACCEPT,
          variant: "default",
          content: draft ? () => draftContent(edit) : undefined,
          disabled: !!draft && (!edit.title.trim() || !edit.repo),
        },
        { label: "Decline", resolution: Resolution.DECLINE },
      ]}
    >
      {proposal?.text ? <p className="whitespace-pre-wrap">{proposal.text}</p> : null}
      {draft && !item.resolved ? (
        <fieldset className="grid gap-2 rounded-md border p-2" aria-label="Task draft">
          <div className="flex flex-col gap-1">
            <Label htmlFor={id("title")} className="text-xs text-muted-foreground">
              Title
            </Label>
            <Input
              id={id("title")}
              value={edit.title}
              onChange={(e) => setEdit({ ...edit, title: e.target.value })}
            />
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor={id("repo")} className="text-xs text-muted-foreground">
              Repo
            </Label>
            <select
              id={id("repo")}
              className={selectClass}
              value={edit.repo}
              onChange={(e) => setEdit({ ...edit, repo: e.target.value })}
            >
              {repoOptions.map((r) => (
                <option key={r} value={r}>
                  {r}
                </option>
              ))}
            </select>
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor={id("body")} className="text-xs text-muted-foreground">
              Body
            </Label>
            <Textarea
              id={id("body")}
              rows={3}
              value={edit.body}
              onChange={(e) => setEdit({ ...edit, body: e.target.value })}
            />
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor={id("base")} className="text-xs text-muted-foreground">
              Base branch
            </Label>
            <Input
              id={id("base")}
              placeholder="the repo's default"
              value={edit.baseBranch}
              onChange={(e) => setEdit({ ...edit, baseBranch: e.target.value })}
            />
          </div>
        </fieldset>
      ) : null}
    </ItemCard>
  );
}

// --- stalled, review escalation ----------------------------------------------

function RunTroubleCard({ entry, links }: { entry: InboxItem; links: ItemLinks }) {
  const { root, item } = entry;
  const run = useRun(root, item.run || undefined).data;
  const live = run ? isLive(run) : true;
  const actions: ItemAction[] = [
    { label: "Retry", resolution: Resolution.RETRY, variant: "default", disabled: !item.run },
  ];
  // An escalated run's PRs can be taken over: no more review rounds, and
  // the run completes when the person merges.
  if (
    item.kind === AttentionKind.REVIEW_ESCALATION &&
    item.run &&
    live &&
    (!run || run.stage === "escalated")
  ) {
    actions.push({ label: "Take over", resolution: Resolution.TAKE_OVER });
  }
  actions.push(
    live && item.run
      ? {
          label: "Cancel the run",
          resolution: Resolution.CANCEL,
          cancelRun: item.run,
          variant: "destructive",
        }
      : { label: "Dismiss", resolution: Resolution.DISMISS },
  );
  // A stalled run's node can be dropped, so the plan finishes without it.
  if (item.kind === AttentionKind.STALLED && item.node) {
    actions.splice(1, 0, { label: "Drop the task", resolution: Resolution.DROP });
  }
  return (
    <ItemCard entry={entry} links={links} actions={actions}>
      {run ? (
        <p className="text-xs text-muted-foreground" data-testid="run-trouble">
          Run {run.attempt}: {runStateLabel(run)}
          {run.stage ? `, ${stageLabel(run.stage)}` : ""}
          {run.error ? <span className="block text-destructive">{run.error}</span> : null}
        </p>
      ) : null}
    </ItemCard>
  );
}

// --- merge -------------------------------------------------------------------

/** A reviewed run's PRs waiting on a person's merge. Each PR not merged
 * yet is the card's primary action: review and merge it on the code host.
 * The merge resolves the item (`merged`), so the card goes by itself. After
 * a PR was opened from here, coming back to the window re-reads the run's
 * PRs (RefreshPullRequests), so it goes within seconds rather than at the
 * factory's next poll. "Hide" only dismisses the card: the run still ends
 * the item, merged or not. */
function MergeCard({ entry, links }: { entry: InboxItem; links: ItemLinks }) {
  const { root, item } = entry;
  const run = useRun(root, item.run || undefined).data;
  const prs = pullRequests(run).filter((p) => p.state !== "merged");
  const [opened, setOpened] = useState(false);
  useRefreshOnFocus(root, item.run || undefined, opened && !item.resolved);
  return (
    <ItemCard
      entry={entry}
      links={links}
      actions={[{ label: "Hide", resolution: Resolution.DISMISS, variant: "ghost" }]}
    >
      {prs.length > 0 ? (
        <ul className="flex flex-col gap-2" data-testid="merge-prs">
          {prs.map((pr) => (
            <li key={pr.url} className="flex flex-col items-start gap-1">
              <Button asChild size="sm" variant="default">
                <a
                  href={pr.url}
                  target="_blank"
                  rel="noreferrer"
                  aria-label={`Review and merge ${pr.repo}${prLabel(pr)} on GitHub`}
                  onClick={() => setOpened(true)}
                >
                  Review and merge on GitHub
                </a>
              </Button>
              <span className="text-xs" data-testid="merge-pr">
                <span className="font-mono">
                  {pr.repo}
                  {prLabel(pr)}
                </span>
                {pr.title ? ` ${pr.title}` : ""}
              </span>
              {prFacts(pr) ? (
                <span className="text-xs text-muted-foreground">{prFacts(pr)}</span>
              ) : null}
            </li>
          ))}
        </ul>
      ) : null}
      {!item.resolved ? (
        <p className="text-xs text-muted-foreground" data-testid="merge-next">
          This clears itself once the factory sees the merge.
        </p>
      ) : null}
    </ItemCard>
  );
}

/** What the code host last said of a PR's checks and review, if anything. */
function prFacts(pr: { checks: string; reviewDecision: string; draft: boolean }): string {
  const facts = [
    pr.draft ? "draft" : "",
    pr.checks ? `checks ${pr.checks}` : "",
    pr.reviewDecision ? pr.reviewDecision.replaceAll("_", " ") : "",
  ];
  return facts.filter(Boolean).join(" · ");
}

// --- intervention ------------------------------------------------------------

function InterventionCard({
  entry,
  pause,
  links,
}: {
  entry: InboxItem;
  pause?: PauseInfo;
  links: ItemLinks;
}) {
  const at = date(pause?.at);
  return (
    <ItemCard
      entry={entry}
      links={links}
      actions={[
        { label: "Resume", resolution: Resolution.RESUME, variant: "default" },
        { label: "Cancel the run", resolution: Resolution.CANCEL, variant: "destructive" },
      ]}
    >
      {pause ? (
        <div className="flex flex-col gap-1 text-xs" data-testid="intervention">
          {pause.actor ? (
            <span>
              <span className="font-medium">{pause.actor}</span> {pauseSignal(pause.signal)}
              {pause.sessionId ? (
                <>
                  {" "}
                  on <SessionLink id={pause.sessionId} links={links} />
                </>
              ) : null}
              {at ? ` at ${at.toLocaleString()}` : ""}
            </span>
          ) : (
            // Omnigent didn't say who: name nobody.
            <span>
              {pause.sessionId ? <SessionLink id={pause.sessionId} links={links} /> : "The run"}{" "}
              {pausePassive(pause.signal)}
              {at ? ` at ${at.toLocaleString()}` : ""}
            </span>
          )}
          {pause.detail ? <q className="text-muted-foreground">{pause.detail}</q> : null}
        </div>
      ) : null}
    </ItemCard>
  );
}
