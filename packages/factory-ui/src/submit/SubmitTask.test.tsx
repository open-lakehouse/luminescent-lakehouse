import { afterEach, describe, expect, test } from "bun:test";
import { isMessage } from "@bufbuild/protobuf";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  KIND,
  PlanPhase,
  PlanSchema,
  RunState,
  TaskSchema,
  unpackPayload,
} from "@open-lakehouse/factory-client";
import { cleanup, fireEvent, waitFor } from "@testing-library/react";
import { renderWithFactory } from "../test-utils.js";
import { SubmitTask, type SubmitTaskProps } from "./SubmitTask.js";

afterEach(cleanup);

const DEMO_REPO = "open-lakehouse/luminescent-lakehouse";
const PRIVATE_REPO = "open-lakehouse/private-estate";

function setup(props: SubmitTaskProps = {}) {
  const r = renderWithFactory(() => <SubmitTask {...props} />);
  const before = new Set(r.fake.graphs.keys());
  const change = (label: string, value: string) =>
    fireEvent.change(r.getByLabelText(label), { target: { value } });
  const button = (name: string) => r.getByRole("button", { name }) as HTMLButtonElement;
  /** Fill the form (after the repos load) and go to the review. */
  const fill = async (repo = DEMO_REPO, environment = "") => {
    await waitFor(() => expect(r.getByRole("option", { name: repo })).toBeDefined());
    change("Repo", repo);
    change("Title", "Add a health endpoint");
    change("What to do (markdown)", "Serve `/healthz`.");
    change("Acceptance", "It returns 200.");
    change("Budget (USD)", "12.5");
    if (environment) {
      await waitFor(() => r.getByRole("option", { name: new RegExp(`^${environment}`) }));
      change("Environment", environment);
    }
    fireEvent.click(button("Review"));
    await waitFor(() => r.getByTestId("submit-review"));
  };
  /** The graph this submission made. */
  const made = () => {
    const root = [...r.fake.graphs.keys()].find((k) => !before.has(k));
    return root ? r.fake.graphs.get(root) : undefined;
  };
  return { ...r, change, button, fill, made };
}

describe("SubmitTask", () => {
  test("creates the plan and task, reviews the placements, approves and starts", async () => {
    const submitted: [string, string][] = [];
    const r = setup({ onSubmitted: (root, task) => submitted.push([root, task]) });
    await r.fill(DEMO_REPO, "sandbox");
    const g = r.made();
    if (!g) throw new Error("no plan made");
    const [plan, task] = [...g.nodes.values()];
    expect(plan?.kind).toBe(KIND.plan);
    expect(plan?.spec?.title).toBe("Add a health endpoint");
    const p = unpackPayload(plan?.spec?.payload);
    expect(isMessage(p, PlanSchema) && p.repos.map((x) => x.slug)).toEqual([DEMO_REPO]);
    expect(isMessage(p, PlanSchema) && p.budgetUsd).toBe(12.5);
    expect(isMessage(p, PlanSchema) && p.goal).toBe("Serve `/healthz`.");
    expect(task?.kind).toBe(KIND.task);
    const t = unpackPayload(task?.spec?.payload);
    expect(isMessage(t, TaskSchema) && [t.repo, t.acceptance]).toEqual([
      DEMO_REPO,
      "It returns 200.",
    ]);
    expect(task?.spec?.body).toBe("Serve `/healthz`.");

    // The review: both sessions in the chosen sandbox.
    const table = await waitFor(() => r.getByRole("table", { name: "Placements" }));
    expect(table.textContent).toContain("executor");
    expect(table.textContent).toContain("reviewer");
    expect(table.textContent).toContain("chosen at submission");
    expect(g.approved).toBeUndefined();

    fireEvent.click(r.button("Approve and start"));
    await waitFor(() => r.getByTestId("submit-done"));
    expect(g.approved).toBe(r.fake.tree(g).subtreeHash);
    expect(r.fake.executions).toEqual([
      expect.objectContaining({ root: g.root, revision: g.approved }),
    ]);
    expect(r.fake.executions[0]?.choice?.environment).toBe("sandbox");
    expect(g.runs.map((x) => [x.node, x.state])).toEqual([[task?.ref, RunState.QUEUED]]);
    expect(submitted).toEqual([[g.root, task?.ref ?? ""]]);
  });

  test("a placement that can't be met blocks the start", async () => {
    const r = setup();
    // The private repo needs net:corp, which only `local` has: without it,
    // nothing fits.
    r.fake.environments = r.fake.environments.filter((e) => e.name !== "local");
    await r.fill(PRIVATE_REPO);
    await waitFor(() => r.getByTestId("unplaceable"));
    expect(r.button("Approve and start").disabled).toBe(true);
    expect(r.getByRole("table").textContent).toContain("no environment meets net:corp");
  });

  test("a failure partway says which step, and resuming carries on from it", async () => {
    const r = setup();
    await r.fill();
    await waitFor(() => r.getByRole("table", { name: "Placements" }));
    r.fake.failures.set("submitPlan", new ConnectError("store down", Code.Unavailable));
    fireEvent.click(r.button("Approve and start"));
    const alert = await waitFor(() => r.getByRole("alert"));
    expect(alert.textContent).toContain("Submit the plan failed: [unavailable] store down");
    expect(alert.textContent).toContain("Done: create the plan, create the task.");
    expect(alert.textContent).toContain("Resume from “submit the plan”");
    expect(r.made()?.approved).toBeUndefined();
    const graphs = r.fake.graphs.size;

    fireEvent.click(r.button("Resume"));
    await waitFor(() => r.getByTestId("submit-done"));
    expect(r.fake.graphs.size).toBe(graphs);
    expect(r.made()?.nodes.size).toBe(2);
    expect(r.fake.executions).toHaveLength(1);
  });

  test("resuming after a failed approval doesn't submit again", async () => {
    const r = setup();
    await r.fill();
    await waitFor(() => r.getByRole("table", { name: "Placements" }));
    r.fake.failures.set("approvePlan", new ConnectError("busy", Code.Unavailable));
    fireEvent.click(r.button("Approve and start"));
    await waitFor(() =>
      expect(r.getByRole("alert").textContent).toContain("Approve and start failed"),
    );
    const items = r.made()?.attention.length;
    expect(items).toBe(1);
    fireEvent.click(r.button("Resume"));
    await waitFor(() => r.getByTestId("submit-done"));
    expect(r.made()?.attention.length).toBe(items);
    expect(r.fake.executions).toHaveLength(1);
    expect(r.fake.planState(r.made()?.root ?? "").phase).toBe(PlanPhase.EXECUTING);
  });

  test("a failed task creation keeps the plan, and resuming adds only the task", async () => {
    const r = setup();
    await waitFor(() => r.getByRole("option", { name: DEMO_REPO }));
    r.change("Repo", DEMO_REPO);
    r.change("Title", "T");
    // The plan's CreateNode succeeds; the task's fails.
    let calls = 0;
    const create = r.fake.createNode.bind(r.fake);
    r.fake.createNode = (...args) => {
      calls += 1;
      if (calls === 2) throw new ConnectError("no room", Code.ResourceExhausted);
      return create(...args);
    };
    fireEvent.click(r.button("Review"));
    await waitFor(() =>
      expect(r.getByRole("alert").textContent).toContain("Create the task failed"),
    );
    expect(r.made()?.nodes.size).toBe(1);
    fireEvent.click(r.button("Resume"));
    await waitFor(() => r.getByTestId("submit-review"));
    expect(r.made()?.nodes.size).toBe(2);
    expect(r.fake.graphs.size).toBe(2);
  });

  test("back edits the nodes it made; discard deletes the plan", async () => {
    const r = setup();
    await r.fill();
    fireEvent.click(r.button("Back"));
    r.change("Title", "Add a readiness endpoint");
    fireEvent.click(r.button("Save and review"));
    await waitFor(() => r.getByTestId("submit-review"));
    const g = r.made();
    expect([...(g?.nodes.values() ?? [])].map((n) => n.spec?.title)).toEqual([
      "Add a readiness endpoint",
      "Add a readiness endpoint",
    ]);
    fireEvent.click(r.button("Discard"));
    await waitFor(() => expect(r.made()).toBeUndefined());
    expect((r.getByLabelText("Title") as HTMLInputElement).value).toBe("");
  });
});
