import { describe, expect, test } from "bun:test";
import { create } from "@bufbuild/protobuf";
import {
  AskDetailSchema,
  AttentionSchema,
  NodeSchema,
  OmnigentSessionSchema,
  PauseInfoSchema,
  Phase,
  ProposalDetailSchema,
  packPayload,
  ReconcileNoteSchema,
  RunSchema,
  RunState,
} from "@open-lakehouse/factory-client";
import {
  askShape,
  askTarget,
  attentionDetail,
  formContent,
  formFields,
  formProblems,
  pauseLabel,
  proposalOutcome,
  questionContent,
  questionsAnswered,
  resolutionLabel,
  runActions,
  sessionTree,
} from "./operate.js";

const { questions } = create(AskDetailSchema, {
  questions: [{ question: "Which?" }, { question: "Any of?", multiSelect: true }],
});

describe("asks", () => {
  test("answers questions by their text: a label, or labels for a multi-select", () => {
    expect(questionsAnswered(questions, { "Any of?": ["a"] })).toBe(false);
    expect(questionsAnswered(questions, { "Which?": ["x"] })).toBe(true);
    expect(questionContent(questions, { "Which?": ["x"] })).toEqual({
      "Which?": "x",
      "Any of?": [],
    });
  });

  test("shapes: questions, a form with a schema, else a permission", () => {
    expect(askShape(create(AskDetailSchema, { questions: [{ question: "q" }] }))).toBe("questions");
    expect(askShape(create(AskDetailSchema, { mode: "form", requestedSchema: {} }))).toBe("form");
    expect(askShape(create(AskDetailSchema, { mode: "form" }))).toBe("permission");
    expect(askShape(create(AskDetailSchema, { mode: "url" }))).toBe("permission");
  });

  test("an older ask's session is both its target and its holder", () => {
    expect(askTarget(create(AskDetailSchema, { sessionId: "s" }))).toBe("s");
    expect(askTarget(create(AskDetailSchema, { sessionId: "s", targetSessionId: "t" }))).toBe("t");
  });

  test("a form's values are typed by its schema; empty optional fields are left out", () => {
    const fields = formFields({
      type: "object",
      properties: {
        name: { type: "string" },
        n: { type: "integer", title: "Count" },
        x: { type: "number" },
        ok: { type: "boolean", default: true },
      },
      required: ["name"],
    });
    expect(fields.map((f) => [f.name, f.type, f.required])).toEqual([
      ["name", "string", true],
      ["n", "integer", false],
      ["x", "number", false],
      ["ok", "boolean", false],
    ]);
    expect(formProblems(fields, { name: "", n: "1.5", x: "", ok: false })).toEqual([
      "name is required",
      "Count must be a whole number",
    ]);
    expect(formContent(fields, { name: " a ", n: "2", x: "", ok: true })).toEqual({
      name: "a",
      n: 2,
      ok: true,
    });
  });
});

describe("attention", () => {
  const item = (init: Parameters<typeof create<typeof AttentionSchema>>[1]) =>
    create(AttentionSchema, init);

  test("unpacks each detail; an old proposal's note reads as its text", () => {
    const note = item({ detail: packPayload(ReconcileNoteSchema, { text: "split it" }) });
    const d = attentionDetail(note);
    expect(d.case === "proposal" && d.value.text).toBe("split it");
    expect(
      attentionDetail(item({ detail: packPayload(PauseInfoSchema, { signal: "stop" }) })).case,
    ).toBe("pause");
    expect(attentionDetail(item({})).case).toBe("none");
  });

  test("a proposal's outcome", () => {
    const resolved = { resolved: true, resolution: "accept" };
    const p = (init: Parameters<typeof create<typeof ProposalDetailSchema>>[1]) =>
      create(ProposalDetailSchema, init);
    expect(proposalOutcome(item({}), p({})).case).toBe("open");
    expect(proposalOutcome(item(resolved), p({})).case).toBe("pending");
    expect(proposalOutcome(item({ ...resolved, applied: true }), p({}))).toEqual({
      case: "nothing",
      reason: "nothing to add",
    });
    const proposed = create(NodeSchema, { ref: "t", status: { phase: Phase.PROPOSED } });
    expect(proposalOutcome(item(resolved), p({ added: "t" }), proposed).case).toBe(
      "waiting-approval",
    );
    expect(proposalOutcome(item(resolved), p({ added: "t" })).case).toBe("added");
    expect(proposalOutcome(item({ resolved: true, resolution: "decline" }), p({})).case).toBe(
      "declined",
    );
  });

  test("who resolved it; an ask answered in Omnigent says so", () => {
    expect(resolutionLabel(item({ resolution: "answered_elsewhere" }))).toBe(
      "answered in Omnigent",
    );
    expect(resolutionLabel(item({ resolution: "expired" }))).toBe("closed: its tool call ended");
    expect(resolutionLabel(item({ resolution: "resume", resolvedBy: "ada" }))).toBe(
      "resumed by ada",
    );
    expect(resolutionLabel(item({ resolution: "take_over", resolvedBy: "ada" }))).toBe(
      "taken over by ada",
    );
    // Resolved by its run's end: nobody named.
    expect(resolutionLabel(item({ resolution: "merged" }))).toBe("merged");
  });

  test("a pause: who, how and where", () => {
    expect(
      pauseLabel(create(PauseInfoSchema, { signal: "interrupt", actor: "ada", sessionId: "s" })),
    ).toBe("ada interrupted it on s");
  });

  test("a pause Omnigent names nobody for names nobody", () => {
    expect(pauseLabel(create(PauseInfoSchema, { signal: "interrupt", sessionId: "s" }))).toBe(
      "s was interrupted",
    );
    expect(pauseLabel(create(PauseInfoSchema, { signal: "operator" }))).toBe("the run was paused");
  });
});

describe("runs", () => {
  test("which controls apply", () => {
    const run = (init: Parameters<typeof create<typeof RunSchema>>[1]) =>
      runActions(create(RunSchema, init));
    expect(run({ state: RunState.WORKING })).toMatchObject({
      pause: true,
      resume: false,
      cancel: true,
      retry: true,
    });
    expect(run({ state: RunState.PAUSED })).toMatchObject({
      pause: false,
      resume: true,
      cancel: true,
    });
    expect(run({ state: RunState.FAILED })).toMatchObject({
      pause: false,
      cancel: false,
      retry: true,
    });
    expect(run({ state: RunState.WORKING, retryRequested: "r" })).toMatchObject({
      pause: false,
      retry: false,
      retrying: true,
    });
  });

  test("sub-agents nest under the session that spawned them", () => {
    const tree = sessionTree(
      create(OmnigentSessionSchema, {
        sessionId: "root",
        children: [
          { sessionId: "b", parentSessionId: "a" },
          { sessionId: "a", parentSessionId: "root" },
          { sessionId: "c", parentSessionId: "gone" },
        ],
      }),
    );
    expect(
      tree.map((n) => [n.session.sessionId, n.children.map((c) => c.session.sessionId)]),
    ).toEqual([
      ["a", ["b"]],
      ["c", []],
    ]);
  });
});
