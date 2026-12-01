import { afterEach, describe, expect, test } from "bun:test";
import { seedQueue, seedRunWaits } from "@open-lakehouse/factory-client/testing";
import { cleanup, fireEvent, waitFor, within } from "@testing-library/react";
import { FactoryControlRoom, TaskRepoPrompt } from "./FactoryControlRoom.js";
import { renderWithFactory } from "./test-utils.js";

afterEach(cleanup);

describe("FactoryControlRoom under a host's factory binding", () => {
  test("lists plans, shows the revision chain, and switches to the diff", async () => {
    const r = renderWithFactory(() => <FactoryControlRoom />);
    await waitFor(() => expect(r.getByRole("list", { name: "Plans" })).toBeDefined());
    expect(r.getAllByText("Typed work graph on olai-store").length).toBeGreaterThan(0);
    await waitFor(() =>
      expect(r.getByTestId("revision-timeline").textContent).toContain("approved"),
    );
    // The service was reached through the host's binding, not a global.
    expect(r.getByTestId("plan-canvas")).toBeDefined();
    fireEvent.mouseDown(r.getByRole("tab", { name: "Diff" }));
    fireEvent.click(r.getByRole("tab", { name: "Diff" }));
    await waitFor(() => expect(r.getAllByRole("treeitem").length).toBeGreaterThan(3));
  });

  test("a submitted plan is approved and started in one step, which clears the drift", async () => {
    const r = renderWithFactory(() => <FactoryControlRoom />);
    const phase = () => r.getByTestId("plan-phase").textContent;
    await waitFor(() => expect(phase()).toBe("draft"));
    fireEvent.click(r.getByRole("button", { name: "Submit for approval" }));
    await waitFor(() => expect(phase()).toBe("awaiting approval"));
    // The timeline approves only an executing plan's amendments.
    expect(r.queryByRole("button", { name: "Approve current" })).toBeNull();
    fireEvent.click(r.getByRole("button", { name: "Approve and start" }));
    await waitFor(() => expect(phase()).toBe("executing"));
    const root = [...r.fake.graphs.keys()][0];
    expect(r.fake.drifted(r.fake.graphs.get(root) as never)).toEqual([]);
    expect(r.fake.executions).toEqual([expect.objectContaining({ root })]);
  });

  test("a submitted plan goes back with notes", async () => {
    const r = renderWithFactory(() => <FactoryControlRoom />);
    await waitFor(() => r.getByRole("button", { name: "Submit for approval" }));
    fireEvent.click(r.getByRole("button", { name: "Submit for approval" }));
    fireEvent.click(await waitFor(() => r.getByRole("button", { name: "Return…" })));
    const send = r.getByRole("button", { name: "Return with notes" }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    fireEvent.change(r.getByLabelText("Notes for the planner"), {
      target: { value: "Split the server task." },
    });
    fireEvent.click(send);
    await waitFor(() => expect(r.getByTestId("plan-phase").textContent).toBe("returned"));
    expect(r.getByTestId("returned-notes").textContent).toContain("Split the server task.");
    const root = [...r.fake.graphs.keys()][0];
    expect(r.fake.executions).toHaveLength(0);
    expect(r.fake.planState(root).notes).toBe("Split the server task.");
  });

  test("a node with a run shows its stage, PR group and sessions, which open in the host", async () => {
    const opened: string[] = [];
    const r = renderWithFactory(() => (
      <FactoryControlRoom onOpenSession={(s) => opened.push(s.sessionId)} />
    ));
    const card = await waitFor(() => r.getByTestId("run"));
    expect(card.textContent).toContain("in review");
    expect(card.textContent).toContain("#101 1/2");
    expect(card.textContent).toContain("#102 2/2");
    // The demo's gate names its condition through the PrMerged renderer.
    const chips = r.getAllByTestId("payload-chip").map((c) => c.textContent);
    expect(chips).toContain("Merged: Define factory.workgraph.v1");
    const node = card.closest("[data-testid^='work-node-']") as HTMLElement;
    fireEvent.click(node);
    const run = await waitFor(() => r.getByRole("region", { name: "Run" }));
    expect(run.textContent).toContain("task.v1");
    expect(run.textContent).toContain("factory-reviewer");
    expect(run.textContent).toContain("codex");
    expect(run.textContent).toContain("sess-demo-2");
    expect(run.textContent).toContain("in local (registry default)");
    // With the host's hook, a session opens there (the desktop's Agent view).
    const open = run.querySelectorAll("button[aria-label^='Open session']");
    expect(open.length).toBeGreaterThan(0);
    fireEvent.click(open[open.length - 1] as HTMLElement);
    expect(opened).toEqual(["sess-demo-2"]);
  });

  test("a queued run shows its environment and place in line, on its card and in the inspector", async () => {
    let line: string[] = [];
    const r = renderWithFactory(
      () => <FactoryControlRoom />,
      "demo",
      ({ fake }) => {
        line = seedQueue(fake, [...fake.graphs.keys()][0] as string);
      },
    );
    await waitFor(() => expect(r.getAllByTestId("run-queued")).toHaveLength(2));
    // The places load once a run waits, so the line positions follow.
    await waitFor(() =>
      expect(r.getAllByTestId("run-queued").map((c) => c.textContent)).toEqual(
        expect.arrayContaining(["queued · sandbox · 1st of 2", "queued · sandbox · 2nd of 2"]),
      ),
    );
    const first = r.fake.graphs
      .values()
      .next()
      .value?.runs.find((x) => x.ref === line[0]);
    fireEvent.click(r.getByTestId(`work-node-${first?.node}`));
    const waiting = await waitFor(() => r.getByTestId("run-waiting"));
    expect(waiting.textContent).toContain("Waiting for a place in sandbox");
    expect(waiting.textContent).toContain("1st in line, 1 of 1 places taken");
    // The inspector's markdown fields are plain text areas until edited:
    // reading a node doesn't load Monaco.
    expect(r.getAllByRole("textbox").some((t) => t.tagName === "TEXTAREA")).toBe(true);
  });

  test("a run that can't start reads as starting, not running, on its card and in the inspector", async () => {
    let starting = "";
    const r = renderWithFactory(
      () => <FactoryControlRoom />,
      "demo",
      ({ fake }) => {
        starting = seedRunWaits(fake, [...fake.graphs.keys()][0] as string).starting;
      },
    );
    const node = await waitFor(() => {
      const run = [...r.fake.graphs.values()][0]?.runs.find((x) => x.ref === starting);
      return r.getByTestId(`work-node-${run?.node}`);
    });
    await waitFor(() => expect(within(node).getByTestId("run").textContent).toContain("starting"));
    expect(node.textContent).toContain("Starting");
    expect(node.textContent).not.toContain("Running");
    fireEvent.click(node);
    const section = await waitFor(() => r.getByRole("region", { name: "Run" }));
    expect(within(section).getByTestId("run-state").textContent).toBe("starting");
    expect(within(section).getByTestId("run-last-error").textContent).toContain("HTTP 503");
  });

  test("a run waiting on the inbox says so on its card and in the inspector", async () => {
    let waiting = "";
    const r = renderWithFactory(
      () => <FactoryControlRoom />,
      "demo",
      ({ fake }) => {
        waiting = seedRunWaits(fake, [...fake.graphs.keys()][0] as string).inbox;
      },
    );
    const node = await waitFor(() => {
      const run = [...r.fake.graphs.values()][0]?.runs.find((x) => x.ref === waiting);
      return r.getByTestId(`work-node-${run?.node}`);
    });
    await waitFor(() =>
      expect(within(node).getByTestId("run").textContent).toContain("waiting on the inbox"),
    );
    expect(node.textContent).toContain("WaitingOnInbox");
    fireEvent.click(node);
    const section = await waitFor(() => r.getByRole("region", { name: "Run" }));
    expect(within(section).getByTestId("run-inbox-wait").textContent).toContain("1 item");
  });

  test("a new task asks for its repo when the plan has none to inherit", () => {
    const added: string[] = [];
    const r = renderWithFactory(() => (
      <TaskRepoPrompt repos={[]} onAdd={(repo) => added.push(repo)} onCancel={() => {}} />
    ));
    const add = r.getByRole("button", { name: "Add task" }) as HTMLButtonElement;
    expect(add.disabled).toBe(true);
    const input = r.getByLabelText("A task needs a repo:") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "not a repo" } });
    expect(add.disabled).toBe(true);
    fireEvent.change(input, { target: { value: "o/r" } });
    fireEvent.click(add);
    expect(added).toEqual(["o/r"]);
  });

  test("a node's run opens in the host's run view", async () => {
    const opened: [string, string][] = [];
    let root = "";
    let node = "";
    const r = renderWithFactory(
      () => <FactoryControlRoom onOpenRun={(g, run) => opened.push([g, run])} />,
      "demo",
      ({ fake }) => {
        root = [...fake.graphs.keys()][0] as string;
        node = fake.graphs.get(root)?.runs[0]?.node ?? "";
      },
    );
    fireEvent.click(await waitFor(() => r.getByTestId(`work-node-${node}`)));
    const run = await waitFor(() => r.getByRole("region", { name: "Run" }));
    fireEvent.click(within(run).getByRole("button", { name: "Open run" }));
    expect(opened).toEqual([[root, "mem:run-1"]]);
  });
});
