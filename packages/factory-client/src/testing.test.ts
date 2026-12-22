import { describe, expect, test } from "bun:test";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  ChangeKind,
  createFactoryClient,
  KIND,
  Phase,
  PlanPhase,
  PlanSchema,
  Resolution,
  RunState,
  TaskSchema,
} from "./index.js";
import { packPayload, unpackPayload } from "./kinds.js";
import { createFakeFactory, createFakeFactoryFetch, seedInbox, seedQueue } from "./testing.js";
import { createDefaultTransport } from "./transport.js";

describe("the fake factory, through the client", () => {
  test("serves the demo plan with a history and drift", async () => {
    const { client } = createFakeFactory({ seed: "demo" });
    const { graphs } = await client.listGraphs({});
    expect(graphs).toHaveLength(1);
    const root = graphs[0].root?.ref ?? "";
    const state = await client.getGraph({ root });
    expect(state.approvedRevision).not.toBe("");
    expect(state.drifted.length).toBeGreaterThan(0);
    const { revisions } = await client.listRevisions({ root });
    expect(revisions.length).toBeGreaterThan(5);
    expect(revisions[0].parentRootHash).toBe(revisions[1].rootHash);
    const diff = await client.diffRevisions({ root, base: state.approvedRevision, compact: true });
    const kinds = new Set(diff.entries.map((e) => e.change));
    expect(kinds.has(ChangeKind.ADDED)).toBe(true);
    expect(kinds.has(ChangeKind.MODIFIED)).toBe(true);
  });

  test("records a revision per write and derives readiness", async () => {
    const { client } = createFakeFactory();
    const root =
      (await client.createNode({ kind: KIND.plan, spec: { title: "P" } })).node?.ref ?? "";
    const a = (
      await client.createNode({
        parent: root,
        kind: KIND.task,
        spec: {
          title: "A",
          payload: packPayload(TaskSchema, { acceptance: "works", repo: "o/r" }),
        },
      })
    ).node;
    expect(unpackPayload(a?.spec?.payload)).toMatchObject({ acceptance: "works" });
    // A task needs a repo: this plan names none to inherit.
    await expect(
      client.createNode({ parent: root, kind: KIND.task, spec: { title: "No repo" } }),
    ).rejects.toThrow("needs a repo");
    const before = await client.getGraph({ root });
    await client.approveRevision({ root, rootHash: before.revision });
    const after = await client.getGraph({ root });
    const node = after.graph?.nodes.find((n) => n.ref === a?.ref);
    expect(node?.status?.phase).toBe(Phase.APPROVED);
    expect(node?.status?.conditions.find((c) => c.type === "Ready")?.status).toBe(true);
    await expect(client.moveNode({ ref: root, newParent: a?.ref ?? "" })).rejects.toThrow();
  });

  test("a client without a host or transport is the platform default", () => {
    expect(createFactoryClient()).toBeDefined();
  });
});

describe("the fake factory, over fetch", () => {
  const base = "http://factory.invalid";
  const asFetch = (fetch: (r: Request) => Promise<Response>) =>
    ((input: RequestInfo | URL, init?: RequestInit) =>
      fetch(new Request(input, init))) as typeof globalThis.fetch;

  test("answers the client's binary Connect calls", async () => {
    const { fetch } = createFakeFactoryFetch({ seed: "demo" });
    const client = createFactoryClient(createDefaultTransport(base, asFetch(fetch)));
    const { graphs } = await client.listGraphs({});
    expect(graphs.map((g) => g.root?.spec?.title)).toEqual(["Typed work graph on olai-store"]);
  });

  test("404s outside the service", async () => {
    const { fetch } = createFakeFactoryFetch({ seed: "demo" });
    expect((await fetch(new Request(`${base}/nope`, { method: "POST" }))).status).toBe(404);
  });
});

describe("the fake's queue and watch controls", () => {
  test("lists the capped environments' places, the line in waiting order", async () => {
    const { client, fake } = createFakeFactory({ seed: "demo" });
    const root = [...fake.graphs.keys()][0] as string;
    expect((await client.listPlaces({})).environments).toEqual([]);
    const line = seedQueue(fake, root);
    expect(line).toHaveLength(2);
    const [env] = (await client.listPlaces({})).environments;
    expect(env?.environment).toBe("sandbox");
    expect(env?.maxSessions).toBe(1);
    expect(env?.held.map((p) => p.run)).toEqual(["mem:run-1"]);
    expect(env?.waiting.map((p) => p.run)).toEqual(line);
    expect(env?.waiting.every((p) => p.root === root)).toBe(true);
  });

  test("dropping the watches ends every open stream", async () => {
    const { client, fake } = createFakeFactory({ seed: "demo" });
    const root = [...fake.graphs.keys()][0] as string;
    const stream = client.watchGraph({ root })[Symbol.asyncIterator]();
    await stream.next();
    expect(fake.watchCount).toBe(1);
    fake.dropWatches(new Error("gone"));
    // A plain error reaches the client as Connect's internal error.
    await expect(stream.next()).rejects.toThrow("internal");
    const again = client.watchGraph({ root })[Symbol.asyncIterator]();
    await again.next();
    fake.dropWatches();
    expect((await again.next()).done).toBe(true);
    expect(fake.watchCount).toBe(2);
  });
});

describe("the fake's inbox, registries and run control", () => {
  const setup = () => {
    const h = createFakeFactory({ seed: "demo" });
    const root = [...h.fake.graphs.keys()][0] as string;
    return { ...h, root, seed: seedInbox(h.fake, root) };
  };

  test("lists open items, and resolved ones on request", async () => {
    const { client, root, seed } = setup();
    const open = (await client.listAttention({ root })).items.map((a) => a.ref);
    expect(open).toContain(seed.questions);
    expect(open).not.toContain(seed.proposalAdded);
    const all = (await client.listAttention({ includeResolved: true })).items.map((a) => a.ref);
    expect(all).toContain(seed.proposalAdded);
  });

  test("records a resolution with its content, once", async () => {
    const { client, fake, seed } = setup();
    const { item } = await client.resolveAttention({
      ref: seed.questions,
      resolution: Resolution.ACCEPT,
      comment: "go",
      content: { "Which backend?": "memory" },
    });
    expect(item?.resolution).toBe("accept");
    expect(item?.resolvedBy).toBe("operator");
    expect(item?.content).toEqual({ "Which backend?": "memory" });
    expect(fake.resolutions).toEqual([
      {
        ref: seed.questions,
        resolution: "accept",
        comment: "go",
        content: { "Which backend?": "memory" },
      },
    ]);
    await expect(
      client.resolveAttention({ ref: seed.questions, resolution: Resolution.DECLINE }),
    ).rejects.toThrow("already resolved");
  });

  test("takes a review escalation over, and nothing else", async () => {
    const { client, fake, root, seed } = setup();
    await expect(
      client.resolveAttention({ ref: seed.merge, resolution: Resolution.TAKE_OVER }),
    ).rejects.toThrow("only a review escalation");
    const { item } = await client.resolveAttention({
      ref: seed.escalation,
      resolution: Resolution.TAKE_OVER,
    });
    expect(item?.resolution).toBe("take_over");
    const run = fake.graphs.get(root)?.runs.find((r) => r.ref === seed.runs.escalated);
    expect(run?.stage).toBe("awaiting_merge");
  });

  test("a run waiting on its merge reads AwaitingMerge, naming the PR", async () => {
    const { client, fake, root, seed } = setup();
    const node = fake.graphs.get(root)?.runs.find((r) => r.ref === seed.runs.merging)?.node;
    const { graph } = await client.getGraph({ root });
    const conds = graph?.nodes.find((n) => n.ref === node)?.status?.conditions ?? [];
    const merge = conds.find((c) => c.type === "AwaitingMerge");
    expect(merge?.message).toBe(
      "ready to merge: https://github.com/open-lakehouse/luminescent-lakehouse/pull/41",
    );
    expect(conds.some((c) => c.type === "AwaitingGate")).toBe(false);
  });

  test("a refresh brings a merge on the code host to its run, which completes", async () => {
    const { client, fake, root, seed } = setup();
    const url = "https://github.com/open-lakehouse/luminescent-lakehouse/pull/41";
    const before = await client.refreshPullRequests({ run: seed.runs.merging });
    expect(before.changed).toBe(false);

    fake.mergeOnHost(url);
    // Not seen until the refresh.
    const g = () => fake.graphs.get(root);
    expect(g()?.attention.find((a) => a.ref === seed.merge)?.resolved).toBe(false);
    const { run, changed } = await client.refreshPullRequests({ run: seed.runs.merging });
    expect(changed).toBe(true);
    expect(run?.state).toBe(RunState.COMPLETED);
    const pr = run?.artifacts[0]?.artifact;
    expect(pr?.case === "pullRequest" && pr.value.state).toBe("merged");
    const item = g()?.attention.find((a) => a.ref === seed.merge);
    expect(item).toMatchObject({ resolved: true, resolution: "merged", resolvedBy: "" });
    expect(fake.runCalls.map((c) => c.method)).toEqual([
      "refreshPullRequests",
      "refreshPullRequests",
    ]);
    await expect(client.refreshPullRequests({ run: "mem:nope" })).rejects.toThrow("no run");
  });

  test("pauses, resumes, retries and cancels runs as the server does", async () => {
    const { client, fake, seed } = setup();
    await expect(client.pauseRun({ run: seed.runs.paused })).resolves.toBeDefined();
    const resumed = (await client.resumeRun({ run: seed.runs.paused })).run;
    expect(resumed?.state).toBe(RunState.WORKING);
    await expect(client.resumeRun({ run: seed.runs.paused })).rejects.toThrow("isn't paused");
    const paused = (await client.pauseRun({ run: seed.runs.paused, reason: "lunch" })).run;
    expect(paused?.pause?.signal).toBe("operator");
    expect(paused?.pause?.detail).toBe("lunch");
    const retried = (await client.retryRun({ run: seed.runs.stalled })).run;
    expect(retried?.retryRequested).not.toBe("");
    const canceled = (await client.cancelRun({ run: seed.runs.stalled, reason: "stuck" })).run;
    expect(canceled?.state).toBe(RunState.CANCELED);
    expect(canceled?.error).toBe("stuck");
    await expect(client.cancelRun({ run: seed.runs.stalled })).rejects.toThrow("isn't live");
    const next = (await client.retryRun({ run: seed.runs.stalled })).run;
    expect(next?.attempt).toBe(2);
    expect(fake.runCalls.map((c) => c.method)).toEqual([
      "pauseRun",
      "resumeRun",
      "resumeRun",
      "pauseRun",
      "retryRun",
      "cancelRun",
      "cancelRun",
      "retryRun",
    ]);
  });

  test("places a new plan's sessions and starts its approved revision", async () => {
    const { client, fake } = createFakeFactory({ seed: "demo" });
    const { repos } = await client.listRepos({});
    const envs = await client.listEnvironments({});
    expect(envs.defaultEnvironment).toBe("local");
    const root =
      (
        await client.createNode({
          kind: KIND.plan,
          spec: { title: "P", payload: packPayload(PlanSchema, { repos: [repos[1]] }) },
        })
      ).node?.ref ?? "";
    await client.createNode({
      parent: root,
      kind: KIND.task,
      spec: { title: "T", payload: packPayload(TaskSchema, { repo: repos[1]?.slug }) },
    });
    // The private repo needs net:corp, which only `local` has.
    const sandbox = await client.resolvePlacements({ root, choice: { environment: "sandbox" } });
    expect(sandbox.placeable).toBe(true);
    expect(sandbox.placements.map((p) => [p.role, p.environment])).toEqual([
      ["executor", "local"],
      ["reviewer", "local"],
    ]);
    expect(sandbox.placements[0]?.note).toContain("sandbox lacks net:corp");
    const task = (await client.getGraph({ root })).graph?.nodes.find((n) => n.ref !== root);
    const strict = await client.resolvePlacements({
      root,
      choice: { nodes: { [task?.ref ?? ""]: "sandbox" } },
    });
    expect(strict.placeable).toBe(false);
    const { revision } = await client.getGraph({ root });
    await expect(client.startExecution({ root, revision })).rejects.toThrow("approved");
    await client.approveRevision({ root, rootHash: revision });
    await client.startExecution({ root, revision, choice: { environment: "local" } });
    expect(fake.executions).toHaveLength(1);
    expect((await client.listRuns({ root })).runs.map((r) => r.node)).toEqual([task?.ref ?? ""]);
  });

  test("submits, returns, reopens and approves a plan in one step", async () => {
    const { client, fake } = createFakeFactory({ seed: "demo" });
    const { repos } = await client.listRepos({});
    const root =
      (
        await client.createNode({
          kind: KIND.plan,
          spec: { title: "P", payload: packPayload(PlanSchema, { repos: [repos[0]] }) },
        })
      ).node?.ref ?? "";
    const task = { title: "T", payload: packPayload(TaskSchema, { repo: repos[0]?.slug }) };
    await client.createNode({ parent: root, kind: KIND.task, spec: task });
    const phase = async () => (await client.getPlanState({ root })).plan?.phase;
    expect(await phase()).toBe(PlanPhase.DRAFT);

    const submitted = await client.submitPlan({ root, note: "Ready." });
    expect(submitted.plan?.phase).toBe(PlanPhase.SUBMITTED);
    expect(submitted.approval?.ref).toBe(submitted.plan?.approval);
    const { graphs } = await client.listGraphs({});
    expect(graphs.find((g) => g.root?.ref === root)?.plan?.phase).toBe(PlanPhase.SUBMITTED);
    const revision = submitted.plan?.submittedRevision ?? "";

    await expect(client.returnPlan({ root, revision, notes: " " })).rejects.toThrow("notes");
    const returned = await client.returnPlan({ root, revision, notes: "Add tests." });
    expect(returned.plan?.phase).toBe(PlanPhase.RETURNED);
    await expect(client.approvePlan({ root, revision })).rejects.toThrow("isn't submitted");

    // A write reopens it; submitted again, it's approved and started at once.
    await client.createNode({ parent: root, kind: KIND.task, spec: { ...task, title: "Tests" } });
    expect(await phase()).toBe(PlanPhase.DRAFT);
    const again = await client.submitPlan({ root, note: "" });
    await expect(client.approvePlan({ root, revision })).rejects.toThrow("submitted revision");
    const approved = await client.approvePlan({
      root,
      revision: again.plan?.submittedRevision ?? "",
    });
    expect(approved.plan?.phase).toBe(PlanPhase.EXECUTING);
    expect(fake.executions).toHaveLength(1);
    expect((await client.listRuns({ root })).runs).toHaveLength(2);
    const items = fake.listAttention(root, true);
    expect(items.map((a) => a.resolution)).toEqual(["decline", "accept"]);

    const abandoned = await client.abandonPlan({ root, reason: "superseded" });
    expect(abandoned.plan?.phase).toBe(PlanPhase.ABANDONED);
    expect((await client.listRuns({ root })).runs.every((r) => r.state === RunState.CANCELED)).toBe(
      true,
    );
  });

  test("fails a method once when told to", async () => {
    const { client, fake } = createFakeFactory({ seed: "demo" });
    fake.failures.set("listRepos", new ConnectError("down", Code.Unavailable));
    await expect(client.listRepos({})).rejects.toThrow("down");
    await expect(client.listRepos({})).resolves.toBeDefined();
  });
});
