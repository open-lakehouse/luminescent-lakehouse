import { afterEach, describe, expect, test } from "bun:test";
import { seedInbox, seedQueue, seedRunWaits } from "@open-lakehouse/factory-client/testing";
import { cleanup, fireEvent, waitFor, within } from "@testing-library/react";
import { renderWithFactory } from "../test-utils.js";
import { RunView, type RunViewProps } from "./RunView.js";

afterEach(cleanup);

type Seeder = (fake: Parameters<typeof seedInbox>[0], root: string) => string;

/** RunView on the run `pick` returns, after it shapes the demo. */
function setup(pick: Seeder, props: Partial<RunViewProps> = {}) {
  let root = "";
  let run = "";
  const r = renderWithFactory(
    () => <RunView root={root} run={run} {...props} />,
    "demo",
    ({ fake }) => {
      root = [...fake.graphs.keys()][0] as string;
      run = pick(fake, root);
    },
  );
  const view = () => waitFor(() => r.getByTestId("factory-run"));
  const button = (name: string) => r.getByRole("button", { name }) as HTMLButtonElement;
  return { ...r, root, run, view, button };
}

describe("RunView", () => {
  test("a working run: stage, state, cost, steps, PRs with their group position", async () => {
    const r = setup(() => "mem:run-1");
    const view = await r.view();
    await waitFor(() => expect(view.textContent).toContain("Build the core on olai-store"));
    expect(view.textContent).toContain("Run 1 (task.v1)");
    expect(view.textContent).toContain("in review");
    expect(r.getByTestId("run-state").textContent).toBe("working");
    expect(r.getByTestId("run-cost").textContent).toBe("$3.60");
    const review = r.getByTestId("step-1");
    expect(review.textContent).toContain("running");
    expect(review.textContent).toContain("factory-reviewer · codex · gpt-5.5 · in local");
    expect(review.textContent).toContain("$0.40");
    expect(r.getByTestId("pr-102").textContent).toContain("2 of 2 in olai-core");
    expect(r.getByTestId("pr-101").textContent).toContain("1 of 2 in olai-core");
    // Live, not paused: pause and cancel, no resume.
    expect(r.queryByRole("button", { name: "Resume" })).toBeNull();
    expect(r.button("Pause")).toBeDefined();
  });

  test("a paused run says who paused it, how and where; children nest under their parent", async () => {
    const opened: string[] = [];
    const r = setup((fake, root) => seedInbox(fake, root).runs.paused, {
      onOpenSession: (id) => opened.push(id),
    });
    await r.view();
    const paused = await waitFor(() => r.getByTestId("run-paused"));
    expect(paused.textContent).toContain(
      "Paused: ada@example.com sent a message on sess-demo-2-explore",
    );
    expect(paused.textContent).toContain("Hold on, the store's API changed");
    const explore = r.getByTestId("sub-session-sess-demo-2-explore");
    // grep was spawned by explore: it's listed inside explore's entry.
    const grep = within(explore).getByTestId("sub-session-sess-demo-2-grep");
    expect(grep.textContent).toContain("stopped");
    expect(grep.textContent).toContain("archived");
    fireEvent.click(r.button("Open session explore"));
    expect(opened).toEqual(["sess-demo-2-explore"]);
    expect(r.queryByRole("button", { name: "Pause" })).toBeNull();
    fireEvent.click(r.button("Resume"));
    await waitFor(() => expect(r.getByTestId("run-state").textContent).toBe("working"));
    expect(r.fake.runCalls).toEqual([{ method: "resumeRun", run: r.run }]);
  });

  test("pause sends its reason; cancel ends the run", async () => {
    const r = setup(() => "mem:run-1");
    await r.view();
    await waitFor(() => r.button("Pause"));
    fireEvent.change(r.getByLabelText("Reason"), { target: { value: "lunch" } });
    fireEvent.click(r.button("Pause"));
    await waitFor(() => expect(r.getByTestId("run-state").textContent).toBe("paused"));
    expect(r.getByTestId("run-paused").textContent).toContain("operator paused it");
    fireEvent.click(r.button("Cancel"));
    await waitFor(() => expect(r.getByTestId("run-state").textContent).toBe("canceled"));
    expect(r.fake.runCalls).toEqual([
      { method: "pauseRun", run: "mem:run-1", reason: "lunch" },
      { method: "cancelRun", run: "mem:run-1", reason: "lunch" },
    ]);
  });

  test("retrying a live run shows the attempt ending, and can't be asked twice", async () => {
    const r = setup(() => "mem:run-1");
    await r.view();
    await waitFor(() => r.button("Retry"));
    fireEvent.click(r.button("Retry"));
    const ending = await waitFor(() => r.button("Ending this attempt…"));
    expect(ending.disabled).toBe(true);
    expect(r.getByTestId("run-retrying").textContent).toContain("Ending this attempt");
    expect(r.fake.runCalls).toEqual([{ method: "retryRun", run: "mem:run-1" }]);
  });

  test("a waiting run shows its place in line", async () => {
    const r = setup((fake, root) => seedQueue(fake, root)[1] as string);
    await r.view();
    const waiting = await waitFor(() => {
      const w = r.getByTestId("run-waiting");
      expect(w.textContent).toContain("2nd of 2 in line");
      return w;
    });
    expect(waiting.textContent).toContain("Waiting for a place in sandbox");
    expect(waiting.textContent).toContain("1 of 1 places taken");
  });

  test("a run whose session can't start says it's starting, and why it keeps failing", async () => {
    const r = setup((fake, root) => seedRunWaits(fake, root).starting);
    await r.view();
    await waitFor(() => expect(r.getByTestId("run-state").textContent).toBe("starting"));
    const failing = r.getByTestId("run-last-error");
    expect(failing.textContent).toContain("Driving this run failed 86 times since");
    expect(failing.textContent).toContain("the inbox has it");
    expect(failing.textContent).toContain("HTTP 503: upstream unavailable");
    expect(r.queryByTestId("run-inbox-wait")).toBeNull();
  });

  test("a run waiting on the inbox says so, and opens it", async () => {
    let opened = 0;
    const r = setup((fake, root) => seedRunWaits(fake, root).inbox, {
      onOpenInbox: () => {
        opened += 1;
      },
    });
    await r.view();
    const wait = await waitFor(() => r.getByTestId("run-inbox-wait"));
    expect(wait.textContent).toContain("Waiting on the inbox: 1 item");
    expect(r.getByTestId("run-state").textContent).toBe("waiting on the inbox");
    expect(r.queryByTestId("run-last-error")).toBeNull();
    fireEvent.click(r.button("Open the inbox"));
    expect(opened).toBe(1);
  });

  test("a run whose host is offline says it waits for it", async () => {
    const r = setup((fake, root) => {
      const ref = seedRunWaits(fake, root).inbox;
      const run = fake.graphs.get(root)?.runs.find((x) => x.ref === ref);
      if (!run) throw new Error("no run");
      fake.putRun({
        ...run,
        offline: {
          $typeName: "factory.workgraph.v1.HostOutage",
          sessionId: "sess-inbox-1",
          hostId: "local",
          hostOnline: false,
          cause: "",
          error: "",
          retries: 0,
          raised: false,
        },
      });
      return ref;
    });
    await r.view();
    const wait = await waitFor(() => r.getByTestId("run-host-offline"));
    expect(wait.textContent).toContain("Waiting: the host local is offline");
    expect(wait.textContent).toContain("carries on when the host reconnects");
  });

  test("a run whose turn failed on the model's credential says it retries", async () => {
    const r = setup((fake, root) => {
      const ref = seedRunWaits(fake, root).inbox;
      const run = fake.graphs.get(root)?.runs.find((x) => x.ref === ref);
      if (!run) throw new Error("no run");
      fake.putRun({
        ...run,
        offline: {
          $typeName: "factory.workgraph.v1.HostOutage",
          sessionId: "sess-inbox-1",
          hostId: "local",
          hostOnline: false,
          cause: "credential",
          error: "claude_sdk_auth_failed: 403",
          retries: 0,
          raised: false,
        },
      });
      return ref;
    });
    await r.view();
    const wait = await waitFor(() => r.getByTestId("run-host-offline"));
    expect(wait.textContent).toContain("Waiting: the model's credential failed on the host local");
    expect(wait.textContent).toContain("retries the turn when the host reconnects");
  });

  test("an unknown run says so", async () => {
    const r = setup(() => "mem:nope");
    const alert = await waitFor(() => r.getByRole("alert"));
    expect(alert.textContent).toContain("no run mem:nope");
  });
});
