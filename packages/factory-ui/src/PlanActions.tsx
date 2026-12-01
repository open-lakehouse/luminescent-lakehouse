// The plan's lifecycle in the control room's header: its phase, and what a
// person does next. A draft is submitted, a submitted plan is approved and
// started in one step (or returned with notes), and a returned plan shows the
// notes it came back with.

import { PlanPhase } from "@open-lakehouse/factory-client";
import { Badge, Button, Textarea } from "@open-lakehouse/ui-kit";
import { useState } from "react";
import { PLAN_PHASE_LABEL, shortHash, submittedRevision } from "./model.js";
import { useGraphMutations, usePlanState } from "./queries.js";

export interface PlanActionsProps {
  root: string;
  readOnly?: boolean;
}

export function PlanActions({ root, readOnly }: PlanActionsProps) {
  const plan = usePlanState(root).data;
  const m = useGraphMutations(root);
  const [returning, setReturning] = useState(false);
  const [notes, setNotes] = useState("");
  if (!plan) return null;
  const phase = plan.phase;
  const submitted = submittedRevision(plan);
  const busy = m.submitPlan.isPending || m.approvePlan.isPending || m.returnPlan.isPending;
  const error = m.submitPlan.error ?? m.approvePlan.error ?? m.returnPlan.error;
  return (
    <div className="flex flex-col gap-1.5" data-testid="plan-actions">
      <div className="flex items-center gap-2 text-xs">
        <Badge
          variant={phase === PlanPhase.SUBMITTED ? "primary" : "outline"}
          data-testid="plan-phase"
          title={phase === PlanPhase.RETURNED && plan.notes ? plan.notes : undefined}
        >
          {PLAN_PHASE_LABEL[phase]}
        </Badge>
        {submitted ? <code title={submitted}>{shortHash(submitted)}</code> : null}
        {readOnly ? null : phase === PlanPhase.DRAFT ||
          phase === PlanPhase.UNSPECIFIED ||
          phase === PlanPhase.RETURNED ? (
          <Button
            size="sm"
            variant="outline"
            disabled={busy}
            onClick={() => m.submitPlan.mutate({ note: "" })}
          >
            Submit for approval
          </Button>
        ) : submitted ? (
          <>
            <Button
              size="sm"
              disabled={busy}
              onClick={() => m.approvePlan.mutate({ revision: submitted })}
            >
              Approve and start
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={busy}
              aria-expanded={returning}
              onClick={() => setReturning((r) => !r)}
            >
              Return…
            </Button>
          </>
        ) : null}
      </div>
      {phase === PlanPhase.RETURNED && plan.notes ? (
        <p className="text-xs text-muted-foreground" data-testid="returned-notes">
          Returned: {plan.notes}
        </p>
      ) : null}
      {returning && submitted && !readOnly ? (
        <div className="flex items-end gap-2">
          <Textarea
            aria-label="Notes for the planner"
            placeholder="What should change?"
            rows={2}
            value={notes}
            onChange={(e) => setNotes(e.target.value)}
          />
          <Button
            size="sm"
            variant="outline"
            disabled={busy || !notes.trim()}
            onClick={() =>
              m.returnPlan.mutate(
                { revision: submitted, notes: notes.trim() },
                {
                  onSuccess: () => {
                    setReturning(false);
                    setNotes("");
                  },
                },
              )
            }
          >
            Return with notes
          </Button>
        </div>
      ) : null}
      {error ? (
        <p role="alert" className="text-xs text-destructive">
          {error.message}
        </p>
      ) : null}
    </div>
  );
}
