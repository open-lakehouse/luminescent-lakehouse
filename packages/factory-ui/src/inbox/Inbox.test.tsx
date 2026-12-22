import { afterEach, describe, expect, test } from "bun:test";
import { AttentionKind, PlanPhase, Resolution } from "@open-lakehouse/factory-client";
import { type InboxSeed, seedInbox } from "@open-lakehouse/factory-client/testing";
import { cleanup, fireEvent, waitFor, within } from "@testing-library/react";
import { renderWithFactory } from "../test-utils.js";
import { Inbox, type InboxProps } from "./Inbox.js";

afterEach(cleanup);

function setup(props: InboxProps = {}) {
  let seed = {} as InboxSeed;
  let root = "";
  const r = renderWithFactory(
    () => <Inbox {...props} />,
    "demo",
    ({ fake }) => {
      root = [...fake.graphs.keys()][0] as string;
      seed = seedInbox(fake, root);
    },
  );
  const card = (ref: string) => waitFor(() => r.getByTestId(`attention-${ref}`));
  const comment = (el: HTMLElement, text: string) =>
    fireEvent.change(within(el).getByLabelText("Comment"), { target: { value: text } });
  const click = (el: HTMLElement, name: string) =>
    fireEvent.click(within(el).getByRole("button", { name }));
  return { ...r, seed, root, card, comment, click };
}

describe("Inbox", () => {
  test("lists every open item, newest first, a card per kind", async () => {
    const r = setup();
    await r.card(r.seed.questions);
    const refs = r
      .getAllByRole("article")
      .map((a) => a.getAttribute("data-testid")?.replace("attention-", ""));
    expect(refs).toEqual([
      r.seed.merge,
      r.seed.escalation,
      r.seed.stalled,
      r.seed.proposal,
      r.seed.approval,
      r.seed.permission,
      r.seed.form,
      r.seed.questions,
      r.seed.intervention,
    ]);
  });

  test("an AskUserQuestion is a form of its options, keyed by question text", async () => {
    const r = setup();
    const card = await r.card(r.seed.questions);
    expect(within(card).getByTestId("ask-from").textContent).toContain(
      "asked by the sub-agent explore",
    );
    const answer = within(card).getByRole("button", { name: "Answer" });
    expect((answer as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(within(card).getByLabelText(/postgres/));
    fireEvent.click(within(card).getByLabelText("clippy"));
    fireEvent.click(within(card).getByLabelText("doctests"));
    fireEvent.click(within(card).getByLabelText("clippy"));
    r.comment(card, "postgres first");
    expect((answer as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(answer);
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.resolutions[0]).toEqual({
      ref: r.seed.questions,
      resolution: "accept",
      comment: "postgres first",
      content: {
        "Which backend should the conformance suite target first?": "postgres",
        "Which checks should block the PR?": ["doctests"],
      },
    });
    // Resolved, it leaves the open list.
    await waitFor(() => expect(r.queryByTestId(`attention-${r.seed.questions}`)).toBeNull());
  });

  test("a form ask renders its schema and sends typed values", async () => {
    const r = setup();
    const card = await r.card(r.seed.form);
    const send = within(card).getByRole("button", { name: "Send" }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    fireEvent.change(within(card).getByLabelText("Crate name *"), {
      target: { value: "olai-core" },
    });
    fireEvent.change(within(card).getByLabelText("Channel *"), { target: { value: "beta" } });
    fireEvent.change(within(card).getByLabelText("Retries"), { target: { value: "3" } });
    fireEvent.click(within(card).getByLabelText("Publish to crates.io"));
    expect(send.disabled).toBe(false);
    fireEvent.click(send);
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.resolutions[0]?.content).toEqual({
      crate: "olai-core",
      publish: true,
      retries: 3,
      channel: "beta",
    });
  });

  test("a permission ask is allowed or denied, with its comment", async () => {
    const r = setup();
    const card = await r.card(r.seed.permission);
    expect(card.textContent).toContain('"branch": "factory/olai-core-2"');
    r.comment(card, "not yet");
    r.click(card, "Deny");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.resolutions[0]).toEqual({
      ref: r.seed.permission,
      resolution: "decline",
      comment: "not yet",
    });
  });

  test("an approval shows the revision's diff, then approves", async () => {
    const r = setup();
    const card = await r.card(r.seed.approval);
    expect(card.textContent).toContain("a task the planner added after approval");
    await waitFor(() =>
      expect(within(card).getByTestId("approval-diff").textContent).toContain("Serve the schema"),
    );
    r.click(card, "Approve");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.resolutions[0]).toMatchObject({ ref: r.seed.approval, resolution: "accept" });
  });

  test("a submitted plan's approval approves and starts it, or returns it with notes", async () => {
    for (const how of ["approve", "return"] as const) {
      cleanup();
      const r = setup();
      const root = r.root;
      // The pending amendment approval aside, the plan is submitted.
      r.fake.resolveAttention(r.seed.approval, Resolution.DISMISS, "");
      const { approval } = r.fake.submitPlan(root, "Ready.");
      const card = await r.card(approval.ref);
      if (how === "approve") {
        r.click(card, "Approve and start");
        await waitFor(() => expect(r.fake.executions).toHaveLength(1));
        expect(r.fake.planState(root).phase).toBe(PlanPhase.EXECUTING);
      } else {
        const back = within(card).getByRole("button", {
          name: "Return with notes",
        }) as HTMLButtonElement;
        expect(back.disabled).toBe(true);
        r.comment(card, "Add tests first.");
        r.click(card, "Return with notes");
        await waitFor(() => expect(r.fake.planState(root).phase).toBe(PlanPhase.RETURNED));
        expect(r.fake.planState(root).notes).toBe("Add tests first.");
        expect(r.fake.executions).toHaveLength(0);
      }
      // Decided through the lifecycle, not as a bare resolution.
      expect(r.fake.resolutions.map((x) => x.ref)).not.toContain(approval.ref);
    }
  });

  test("a proposal's draft is edited and sent as content on accept", async () => {
    const r = setup();
    const card = await r.card(r.seed.proposal);
    const title = within(card).getByLabelText("Title") as HTMLInputElement;
    expect(title.value).toBe("olai-store migrations");
    fireEvent.change(title, { target: { value: "Split out the migrations" } });
    fireEvent.change(within(card).getByLabelText("Base branch"), {
      target: { value: "factory/olai-core-1" },
    });
    r.click(card, "Accept and add the task");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.resolutions[0]).toEqual({
      ref: r.seed.proposal,
      resolution: "accept",
      comment: "",
      content: {
        title: "Split out the migrations",
        repo: "open-lakehouse/luminescent-lakehouse",
        body: "Move the schema migrations out of the adapter.",
        base_branch: "factory/olai-core-1",
      },
    });
  });

  test("a proposal is declined with a comment", async () => {
    const r = setup();
    const card = await r.card(r.seed.proposal);
    r.comment(card, "keep them together");
    r.click(card, "Decline");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.resolutions[0]).toEqual({
      ref: r.seed.proposal,
      resolution: "decline",
      comment: "keep them together",
    });
  });

  test("a stalled run is retried", async () => {
    const r = setup();
    const card = await r.card(r.seed.stalled);
    r.click(card, "Retry");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.resolutions[0]).toMatchObject({ ref: r.seed.stalled, resolution: "retry" });
    expect(r.fake.runCalls).toEqual([]);
  });

  test("a stalled run's task can be dropped", async () => {
    const r = setup();
    const card = await r.card(r.seed.stalled);
    r.click(card, "Drop the task");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.resolutions[0]).toMatchObject({ ref: r.seed.stalled, resolution: "drop" });
    expect(r.fake.runCalls).toEqual([]);
  });

  test("a kept worktree is deleted, or kept", async () => {
    const r = setup();
    for (const ref of ["mem:att-cleanup-1", "mem:att-cleanup-2"]) {
      r.fake.putAttention({
        ref,
        kind: AttentionKind.CLEANUP,
        node: r.root,
        summary: "the worktree of `factory/run-1` on host `local` is kept",
        createdAt: { seconds: BigInt(Math.floor(Date.now() / 1000)) },
      });
    }
    r.click(await r.card("mem:att-cleanup-1"), "Delete the worktree");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    r.click(await r.card("mem:att-cleanup-2"), "Keep it");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(2));
    expect(r.fake.resolutions.map((x) => x.resolution)).toEqual(["accept", "dismiss"]);
  });

  test("cancelling a review escalation cancels its run, then resolves it", async () => {
    const r = setup();
    const card = await r.card(r.seed.escalation);
    await waitFor(() =>
      expect(within(card).getByTestId("run-trouble").textContent).toContain(
        "the reviewer requested changes three times",
      ),
    );
    r.comment(card, "out of rounds");
    r.click(card, "Cancel the run");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.runCalls).toEqual([
      { method: "cancelRun", run: r.seed.runs.escalated, reason: "out of rounds" },
    ]);
    expect(r.fake.resolutions[0]).toEqual({
      ref: r.seed.escalation,
      resolution: "cancel",
      comment: "out of rounds",
    });
  });

  test("a merge item's primary action is its PR on GitHub; Hide only dismisses", async () => {
    const r = setup();
    const card = await r.card(r.seed.merge);
    const prs = await waitFor(() => within(card).getByTestId("merge-prs"));
    const link = within(prs).getByRole("link");
    expect(link.getAttribute("href")).toBe(
      "https://github.com/open-lakehouse/luminescent-lakehouse/pull/41",
    );
    expect(link.getAttribute("target")).toBe("_blank");
    expect(link.textContent).toBe("Review and merge on GitHub");
    expect(within(prs).getByTestId("merge-pr").textContent).toBe(
      "open-lakehouse/luminescent-lakehouse#41 feat(factory): the control room",
    );
    expect(prs.textContent).toContain("checks passing · approved");
    expect(within(card).getByTestId("merge-next").textContent).toBe(
      "This clears itself once the factory sees the merge.",
    );
    expect(
      within(card)
        .getAllByRole("button")
        .map((b) => b.textContent),
    ).toEqual(["Hide"]);
    r.click(card, "Hide");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.resolutions[0]).toMatchObject({ ref: r.seed.merge, resolution: "dismiss" });
  });

  test("back from the PR, the merge card re-reads it and goes once merged", async () => {
    const r = setup();
    const card = await r.card(r.seed.merge);
    const refreshes = () => r.fake.runCalls.filter((c) => c.method === "refreshPullRequests");
    // Focus before the PR was opened from the card asks nothing.
    fireEvent.focus(window);
    expect(refreshes()).toHaveLength(0);

    const link = await waitFor(() => within(card).getByRole("link"));
    // The test's DOM would follow the link to GitHub; the card's own click
    // handler still runs.
    const stay = (e: Event) => e.preventDefault();
    document.addEventListener("click", stay);
    fireEvent.click(link);
    document.removeEventListener("click", stay);
    // Merged on GitHub; the factory hasn't seen it yet.
    r.fake.mergeOnHost("https://github.com/open-lakehouse/luminescent-lakehouse/pull/41");
    fireEvent.focus(window);
    // Coming back to the tab fires both; it refreshes once.
    fireEvent(document, new Event("visibilitychange"));
    await waitFor(() =>
      expect(refreshes()).toEqual([{ method: "refreshPullRequests", run: r.seed.runs.merging }]),
    );
    await waitFor(() => expect(r.queryByTestId(`attention-${r.seed.merge}`)).toBeNull());
    const item = r.fake.graphs.get(r.root)?.attention.find((a) => a.ref === r.seed.merge);
    expect(item).toMatchObject({ resolved: true, resolution: "merged", resolvedBy: "" });
    expect(r.fake.resolutions).toHaveLength(0);
  });

  test("a review escalation can be taken over: the run waits on the merge", async () => {
    const r = setup();
    const card = await r.card(r.seed.escalation);
    await waitFor(() => within(card).getByRole("button", { name: "Take over" }));
    expect(
      within(card)
        .getAllByRole("button")
        .map((b) => b.textContent),
    ).toEqual(["Retry", "Take over", "Cancel the run"]);
    r.click(card, "Take over");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.resolutions[0]).toMatchObject({
      ref: r.seed.escalation,
      resolution: "take_over",
    });
    expect(r.fake.runCalls).toEqual([]);
    const run = [...r.fake.graphs.values()]
      .flatMap((g) => g.runs)
      .find((x) => x.ref === r.seed.runs.escalated);
    expect(run?.stage).toBe("awaiting_merge");
  });

  test("an intervention says who stepped in, how and where, then resumes", async () => {
    const opened: string[] = [];
    const r = setup({ onOpenSession: (id) => opened.push(id) });
    const card = await r.card(r.seed.intervention);
    const info = within(card).getByTestId("intervention").textContent ?? "";
    expect(info).toContain("ada@example.com sent a message on sess-demo-2-explore");
    expect(info).toContain("Hold on, the store's API changed");
    r.click(card, "Open session sess-demo-2-explore");
    expect(opened).toEqual(["sess-demo-2-explore"]);
    r.click(card, "Resume");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.resolutions[0]).toMatchObject({ ref: r.seed.intervention, resolution: "resume" });
  });

  test("an intervention cancels the paused run", async () => {
    const r = setup();
    const card = await r.card(r.seed.intervention);
    r.comment(card, "start over");
    r.click(card, "Cancel the run");
    await waitFor(() => expect(r.fake.resolutions).toHaveLength(1));
    expect(r.fake.resolutions[0]).toEqual({
      ref: r.seed.intervention,
      resolution: "cancel",
      comment: "start over",
    });
    // The reconciler cancels a paused run: the card doesn't call CancelRun.
    expect(r.fake.runCalls).toEqual([]);
  });

  test("resolved items say who resolved them, and what came of them", async () => {
    const nodes: string[] = [];
    const r = setup({ onOpenNode: (_root, node) => nodes.push(node) });
    await r.card(r.seed.questions);
    fireEvent.click(r.getByRole("button", { name: "Resolved" }));
    const elsewhere = await r.card(r.seed.answeredElsewhere);
    expect(within(elsewhere).getByTestId("resolved").textContent).toContain("answered in Omnigent");
    const expired = await r.card(r.seed.askExpired);
    const closed = within(expired).getByTestId("resolved").textContent ?? "";
    expect(closed).toContain("closed: its tool call ended");
    expect(closed).not.toContain("not acted on yet");
    expect(within(expired).getByTestId("ask-outcome").textContent).toBe(
      "Its tool call ended before anyone answered.",
    );

    const added = await r.card(r.seed.proposalAdded);
    const footer = within(added).getByTestId("resolved").textContent ?? "";
    expect(footer).toContain("accepted by operator");
    expect(footer).toContain("Good catch");
    expect(within(added).getByTestId("proposal-outcome").textContent).toContain("Added a task.");
    r.click(added, "Open Control-room UI");
    expect(nodes).toEqual([r.seed.added.approved]);

    const waiting = await r.card(r.seed.proposalWaiting);
    await waitFor(() =>
      expect(within(waiting).getByTestId("proposal-outcome").textContent).toContain(
        "waiting on approval",
      ),
    );
    const nothing = await r.card(r.seed.proposalNothing);
    expect(within(nothing).getByTestId("proposal-outcome").textContent).toContain(
      "Added nothing: nothing to add",
    );
    const held = await r.card(r.seed.amendmentHeld);
    expect(within(held).getByTestId("amendment-held").textContent).toContain("is held");
    expect(within(held).getByTestId("resolved").textContent).toContain("declined by operator");
    // No open item on the resolved tab.
    expect(r.queryByTestId(`attention-${r.seed.questions}`)).toBeNull();
  });

  test("refetches on its interval, so items raised on any graph show", async () => {
    const r = setup({ pollMs: 20 });
    await r.card(r.seed.questions);
    // Stored without telling any watcher, as another graph's change would be.
    r.fake.putAttention({
      ref: "mem:att-late",
      kind: AttentionKind.STALLED,
      node: r.root,
      summary: "Raised later",
      createdAt: { seconds: BigInt(Math.floor(Date.now() / 1000)) },
    });
    await r.card("mem:att-late");
  });

  test("links an item's run and node to the host", async () => {
    const runs: string[] = [];
    const r = setup({ onOpenRun: (_root, run) => runs.push(run) });
    const card = await r.card(r.seed.stalled);
    r.click(card, `Open run ${r.seed.runs.stalled}`);
    expect(runs).toEqual([r.seed.runs.stalled]);
  });
});
