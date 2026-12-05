// The environments in the frame: each one's run state, its Start and Stop (the run
// action and the ⋯ menu ending its sub-tabs, and Commit and start), the details in its
// hover card, and the bottom panel's Run and Logs, on the fake state and the real
// editor. Their apps are apps.test.tsx's.

import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import {
  action,
  appButton,
  appsActivity,
  card,
  cardText,
  cardValue,
  clickAction,
  clickMenuAction,
  clickSelector,
  closeMenu,
  commit,
  configureSection,
  envState,
  type Harness,
  isDisabled,
  menuAction,
  openCard,
  openLogsPanel,
  openMenu,
  openRunPanel,
  queryAction,
  queryMenuAction,
  queryTab,
  renderFrame,
  runFromPalette,
  selection,
  selector,
  tab,
} from "./frame.testing";
import type { ServiceRow } from "./shell-host";

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
});
afterEach(cleanup);

test("an environment without a revision can't start, and says why", async () => {
  await renderFrame();
  expect(envState()).toBe("stopped");
  const start = action("Start") as HTMLButtonElement;
  expect(start.disabled).toBe(true);
  expect(start.parentElement?.getAttribute("title")).toBe("Commit a revision first (History)");
});

test("Start runs the head revision and makes it current; Stop takes it down", async () => {
  const shell = await renderFrame();
  await commit(shell);
  await clickAction("Start");
  await waitFor(() => expect(envState()).toBe("running"));
  await waitFor(() => expect(cardText()).toContain("rev 1 · local slot 0"));
  // What starts becomes the current environment.
  await waitFor(() => expect(shell.host.environment.current()?.id).toBeDefined());

  // The gateway's URL is a card detail, with a copy button.
  expect(cardValue("Gateway")).toBe("http://localhost:9080");
  expect(within(await openCard()).getByRole("button", { name: "Copy Gateway" })).toBeDefined();

  openRunPanel();
  expect(screen.getByTestId("gateway-url").textContent).toContain("http://localhost:9080");
  expect(screen.getByTestId("run-services").textContent).toContain("unitycatalog");

  fireEvent.click(action("Stop"));
  await waitFor(() => expect(envState()).toBe("stopped"));
  expect(screen.queryByTestId("gateway-url") === null).toBe(true);
  expect(cardValue("Gateway")).toBeUndefined();
});

test("the Run panel's gateway opens the instance's apps", async () => {
  const shell = await renderFrame();
  await commit(shell);
  await shell.state.runStart(shell.dev);
  await waitFor(() => expect(envState()).toBe("running"));
  openRunPanel();
  fireEvent.click(await screen.findByTestId("gateway-url"));
  await waitFor(() => expect(appButton("Catalog")).toBeDefined());
});

test("⌘K runs an environment's Start and Stop, each with its CLI equivalent", async () => {
  const shell = await renderFrame();
  await commit(shell);
  fireEvent.keyDown(window, { key: "k", metaKey: true, ctrlKey: true });
  // The hint is the CLI's equivalent.
  await waitFor(() => expect(screen.getByText("trestle up local/dev@1")).toBeDefined());
  fireEvent.click(screen.getByText("Start dev"));
  await waitFor(() => expect(envState()).toBe("running"));
  await runFromPalette("Stop dev");
  await waitFor(() => expect(envState()).toBe("stopped"));
});

test("⌘K copies an environment's CLI command", async () => {
  const shell = await renderFrame();
  await commit(shell);
  let copied: string | undefined;
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: {
      writeText: async (text: string) => {
        copied = text;
      },
    },
  });
  await runFromPalette("Copy CLI: trestle up local/dev@1");
  await waitFor(() => expect(copied).toBe("trestle up local/dev@1"));
});

test("the canvas shows each service's state", async () => {
  const shell = await renderFrame();
  await commit(shell);
  await shell.state.runStart(shell.dev);
  await waitFor(() => expect(envState()).toBe("running"));
  await waitFor(() =>
    expect(
      document.querySelector('.react-flow [data-run-state="running"]') ??
        document.querySelectorAll('[data-run-state="running"]').length > 2,
    ).toBeTruthy(),
  );
});

describe("lifecycle states", () => {
  test("no Docker: the containers are unknown, and Start says why", async () => {
    const shell = await renderFrame();
    await commit(shell);
    shell.state.setEngineProblem("Cannot connect to the Docker daemon");
    await clickAction("Start");
    await waitFor(() => expect(envState()).toBe("failed"));
    openRunPanel();
    await waitFor(() =>
      expect(screen.getAllByRole("alert").map((a) => a.textContent)).toContainEqual(
        expect.stringContaining("Cannot connect to the Docker daemon"),
      ),
    );
  });

  test("starting, healthy, then degraded, each from Docker's events", async () => {
    const shell = await renderFrame();
    await commit(shell);
    const started = await shell.state.runStart(shell.dev);
    if (started.status !== "ok") throw new Error("start");
    const id = started.data.id;
    await waitFor(() => expect(envState()).toBe("running"));

    const all = (over: Partial<ServiceRow>) =>
      started.data.services.map((s) => ({ ...s, ...over }) as ServiceRow);
    shell.state.setServices(id, all({ health: "starting", ready: false }));
    await waitFor(() => expect(envState()).toBe("starting"));
    // Its apps wait until it is up.
    expect(isDisabled(await menuAction("Apps"))).toBe(true);
    closeMenu();

    shell.state.setServices(id, all({ health: "unhealthy", ready: false }));
    await waitFor(() => expect(envState()).toBe("degraded"));

    shell.state.setServices(id, started.data.services);
    await waitFor(() => expect(envState()).toBe("running"));
  });

  test("a port conflict names the port and its owner", async () => {
    const shell = await renderFrame();
    await commit(shell);
    shell.state.failNextStart({ kind: "portsBusy", ports: ["5432 (ssh)"] });
    await clickAction("Start");
    await waitFor(() => expect(envState()).toBe("failed"));
    openRunPanel();
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("5432 (ssh)"));
  });
});

test("one at a time stops the workspace's other environment on start", async () => {
  const shell = await renderFrame();
  await commit(shell);
  const prod = await shell.state.stateCreateEnvironment(shell.workspaceId, "prod", null);
  if (prod.status !== "ok") throw new Error("prod");
  await commit(shell, prod.data.id);
  await shell.state.runStart(shell.dev);
  await waitFor(() => expect(envState()).toBe("running"));

  fireEvent.click(screen.getByRole("button", { name: "Settings" }));
  fireEvent.click(await screen.findByTestId("one-at-a-time"));
  await waitFor(() =>
    expect(screen.getByTestId("one-at-a-time").getAttribute("aria-checked")).toBe("true"),
  );
  fireEvent.keyDown(screen.getByTestId("settings"), { key: "Escape" });
  await waitFor(() => expect(screen.queryByTestId("settings") === null).toBe(true));

  // Open prod from the ⌘K palette and start it.
  fireEvent.keyDown(window, { key: "k", metaKey: true });
  fireEvent.click(await screen.findByText("Go to prod"));
  await waitFor(() => expect(envState()).toBe("stopped"));
  await clickAction("Start");
  await waitFor(() => expect(envState()).toBe("running"));
  const snapshot = await shell.state.runWorkspace(shell.workspaceId);
  if (snapshot.status !== "ok") throw new Error("run");
  const devRun = snapshot.data.environments.find((e) => e.name === "dev");
  expect(devRun?.instances.every((i) => i.desired === "stopped")).toBe(true);
  expect((await shell.run.settings()).oneAtATime).toEqual([shell.workspaceId]);
});

test("Logs follows the instance's containers, filtered by service", async () => {
  const shell = await renderFrame();
  await commit(shell);
  const started = await shell.state.runStart(shell.dev);
  if (started.status !== "ok") throw new Error("start");
  // Not a sub-tab any more: the bottom panel's, next to Run.
  expect(queryTab("Logs") === null).toBe(true);
  await waitFor(() => expect(envState()).toBe("running"));
  openLogsPanel();
  const lines = await screen.findByTestId("logs-lines");
  await waitFor(() => expect(lines.textContent).toContain("unitycatalog started"));

  shell.state.pushLogs(started.data.id, [
    { service: "postgres", container: "postgres-1", timestamp: null, text: "checkpoint" },
    { service: "rustfs", container: "rustfs-1", timestamp: null, text: "bucket ready" },
  ]);
  await waitFor(() => expect(lines.textContent).toContain("bucket ready"));

  fireEvent.click(screen.getByTestId("logs-filter-postgres"));
  await waitFor(() => expect(lines.textContent).not.toContain("bucket ready"));
  expect(lines.textContent).toContain("checkpoint");

  // Leaving the tab stops the stream.
  openRunPanel();
  expect(screen.queryByTestId("logs") === null).toBe(true);
});

test("Logs says when there is nothing to follow, and ⌘K opens it", async () => {
  const shell = await renderFrame();
  openLogsPanel();
  expect(screen.getByRole("region", { name: "Panel" }).textContent).toContain(
    "dev has no containers to follow",
  );
  openRunPanel();
  await commit(shell);
  await shell.state.runStart(shell.dev);
  await waitFor(() => expect(envState()).toBe("running"));
  await runFromPalette("Show logs of dev");
  expect(await screen.findByTestId("logs-lines")).toBeDefined();
});

test("the tree row's run action starts it, then stops it", async () => {
  const shell = await renderFrame();
  await commit(shell);
  const row = () =>
    screen.getAllByRole("treeitem", { hidden: true }).find((r) => r.textContent?.includes("dev"));
  const rowAction = (name: string) =>
    within(row() as HTMLElement).getByRole("button", { name, hidden: true }) as HTMLButtonElement;
  await waitFor(() => expect(rowAction("Start").disabled).toBe(false));
  // Rename, Duplicate and Remove are in its menu, beside it.
  expect(rowAction("More actions for dev")).toBeDefined();
  fireEvent.click(rowAction("Start"));
  await waitFor(() => expect(envState()).toBe("running"));
  fireEvent.click(rowAction("Stop"));
  await waitFor(() => expect(envState()).toBe("stopped"));
});

test("Commit and start commits the draft, then starts the new head", async () => {
  await renderFrame();
  fireEvent.click(screen.getByRole("tab", { name: "History", hidden: true }));
  const more = await screen.findByRole("button", { name: "More ways to commit", hidden: true });
  await waitFor(() => expect((more as HTMLButtonElement).disabled).toBe(false));
  fireEvent.pointerDown(more, { button: 0, ctrlKey: false, pointerType: "mouse" });
  fireEvent.click(await screen.findByRole("menuitem", { name: "Commit and start" }));
  await waitFor(() => expect(envState()).toBe("running"));
  await waitFor(() => expect(cardText()).toContain("rev 1 · local slot 0"));
});

test("a new revision starts next to the running one, and each stops on its own", async () => {
  const shell = await renderFrame();
  await commit(shell);
  await shell.state.runStart(shell.dev);
  await waitFor(() => expect(envState()).toBe("running"));
  // Only Stop while the head runs.
  expect(action("Stop")).toBeDefined();
  await openMenu();
  expect(queryMenuAction(/^Start/) === null).toBe(true);
  closeMenu();

  const snapshot = await shell.state.stateWorkspace(shell.workspaceId);
  if (snapshot.status !== "ok") throw new Error("snapshot");
  const selection = snapshot.data.environments[0]?.selection as { modules: string[] };
  await shell.state.stateSetSelection(shell.dev, {
    ...selection,
    modules: [...selection.modules, "headwaters"],
  });
  await commit(shell);

  await clickAction("Start #2");
  await waitFor(() => expect(cardText()).toContain("2 revisions"));
  expect(action("Stop all")).toBeDefined();
  // The revision switch: #2 started last and is current; #1 is a click away.
  expect(cardText()).toContain("rev 2");
  fireEvent.click(await menuAction("#1"));
  await waitFor(() => expect(cardText()).toContain("rev 1 · local slot 0"));

  openRunPanel();
  // Each on its own slot, so its own gateway.
  expect(screen.getAllByTestId("gateway-url").map((g) => g.textContent)).toEqual([
    expect.stringContaining("http://localhost:10080"),
    expect.stringContaining("http://localhost:9080"),
  ]);

  fireEvent.click(await menuAction("Stop #1"));
  await waitFor(() => expect(screen.queryByTestId("run-dev-r1") === null).toBe(true));
  expect(screen.getByTestId("run-dev-r2-state").textContent).toBe("running");
  await waitFor(() => expect(action("Stop")).toBeDefined());
  expect(queryAction("Stop all") === null).toBe(true);
});

describe("on Neon", () => {
  /** dev's draft with Unity Catalog and headwaters as Neon Functions, committed
   *  unless `draft`. */
  async function onNeon(shell: Harness, { draft = false } = {}) {
    const snapshot = await shell.state.stateWorkspace(shell.workspaceId);
    if (snapshot.status !== "ok") throw new Error("snapshot");
    const selection = snapshot.data.environments[0]?.selection as { modules: string[] };
    const fn = { vendor: "neon-function", connection: { kind: "function" } };
    await shell.state.stateSetSelection(shell.dev, {
      ...selection,
      modules: [...new Set([...selection.modules, "unity-catalog-rs", "headwaters"])],
      hosted: { "unity-catalog-rs": fn, headwaters: fn },
    });
    if (!draft) await commit(shell);
  }

  test("a draft that runs something on Neon can pick its branch before a revision needs one", async () => {
    const shell = await renderFrame();
    await onNeon(shell, { draft: true });
    await waitFor(() => expect(selection("Neon")).toBe("pick a branch"));
    expect(card()?.querySelector('svg[aria-label="Neon"]')).not.toBeNull();
    // The card's detail opens Configure on its branch.
    await clickSelector("Neon");
    await waitFor(() => expect(configureSection()).toBe("neon"));
    fireEvent.click(await screen.findByTestId("neon-target-staging"));
    expect(screen.getByTestId("neon-target-save").textContent).toBe("Save");
    fireEvent.click(screen.getByTestId("neon-target-save"));
    await waitFor(() => expect(selection("Neon")).toBe("staging"));
    expect((await shell.run.settings()).neonTargets[shell.dev]).toEqual({
      project: null,
      branch: { kind: "existing", branch: "staging" },
    });
  });

  test("an environment on Neon shows its release, and picks another only once it is fetched", async () => {
    const shell = await renderFrame();
    await onNeon(shell, { draft: true });
    await clickSelector("Neon");
    await waitFor(() => expect(configureSection()).toBe("neon"));
    // Going onto Neon pinned the default release.
    await waitFor(() =>
      expect(screen.getByTestId("release-current").textContent).toBe(
        "v0.0.8 of open-lakehouse/luminescent-lakehouse",
      ),
    );
    // A release that can't be fetched says so, and changes nothing.
    fireEvent.change(screen.getByTestId("release-version"), { target: { value: "0.0.404" } });
    fireEvent.click(screen.getByTestId("release-save"));
    await waitFor(() =>
      expect(screen.getByTestId("release-form").textContent).toContain(
        "couldn't fetch release v0.0.404's manifest",
      ),
    );
    expect(screen.getByTestId("release-current").textContent).toContain("v0.0.8");
    // One that can be is pinned.
    fireEvent.change(screen.getByTestId("release-version"), { target: { value: "v0.0.7" } });
    fireEvent.click(screen.getByTestId("release-save"));
    await waitFor(() =>
      expect(screen.getByTestId("release-current").textContent).toContain("v0.0.7"),
    );
    const pinned = await shell.state.stateRelease(shell.dev);
    expect(pinned.status === "ok" && pinned.data?.version).toBe("0.0.7");
  });

  test("the picker makes a branch on the spot, and picks it", async () => {
    const shell = await renderFrame();
    await onNeon(shell);
    await clickSelector("Neon");
    await screen.findByTestId("neon-target-staging");
    fireEvent.click(screen.getByTestId("neon-create-open"));
    fireEvent.change(screen.getByTestId("neon-create-name"), { target: { value: "demo" } });
    fireEvent.change(screen.getByLabelText("New branch lifetime"), { target: { value: "24" } });
    fireEvent.click(screen.getByTestId("neon-create-submit"));
    const made = (await screen.findByTestId("neon-target-demo")) as HTMLInputElement;
    await waitFor(() => expect(made.checked).toBe(true));
    const branch = (await shell.neon.branches(shell.workspaceId)).branches.find(
      (b) => b.name === "demo",
    );
    expect(branch?.owned).toBe(true);
    fireEvent.click(screen.getByTestId("neon-target-save"));
    await waitFor(() => expect(selection("Neon")).toBe("demo"));

    // A name the project has is refused, and says so.
    await clickSelector("Neon");
    await screen.findByTestId("neon-target-demo");
    fireEvent.click(screen.getByTestId("neon-create-open"));
    fireEvent.change(screen.getByTestId("neon-create-name"), { target: { value: "demo" } });
    fireEvent.click(screen.getByTestId("neon-create-submit"));
    await waitFor(() =>
      expect(screen.getByTestId("neon-create-branch").textContent).toContain("already has"),
    );
  });

  test("the card shows where it runs on Neon, and Start asks only without a target", async () => {
    const started: unknown[] = [];
    const shell = await renderFrame({ onStartOn: (_env, target) => started.push(target) });
    await onNeon(shell);
    // No target yet: the card says so, and Configure marks it, before any Start.
    await waitFor(() => expect(selection("Neon")).toBe("pick a branch"));
    expect(selector("Neon")?.disabled).toBe(false);

    // Start opens Configure on what it waits on.
    await clickAction("Start");
    const section = await screen.findByTestId("configure-neon");
    expect(section.textContent).toContain("headwaters and unity-catalog as functions");
    expect(screen.getByTestId("configure-waiting")).toBeDefined();
    expect(screen.getByTestId("configure-nav-neon").getAttribute("data-warn")).toBe("true");
    fireEvent.click(await screen.findByTestId("neon-target-staging"));
    expect(screen.getByTestId("neon-target-save").textContent).toBe("Save and start");
    fireEvent.click(screen.getByTestId("neon-target-save"));
    await waitFor(() => expect(envState()).toBe("running"));
    expect(started).toEqual([{ project: null, branch: { kind: "existing", branch: "staging" } }]);
    expect(selection("Neon")).toBe("staging");
    expect(cardText()).toContain("local slot 0");
    // Unity Catalog runs as a function: no container of it, but its apps are there.
    await clickMenuAction("Apps");
    expect(appButton("Catalog")).toBeDefined();
    expect(appButton("Lineage")).toBeDefined();
    fireEvent.click(appsActivity());
    openRunPanel();
    expect(screen.getByTestId("run-services").textContent).not.toContain("unitycatalog");
    // While it runs, the target shows read-only.
    await clickSelector("Neon");
    expect(screen.getByTestId("configure-locked").textContent).toBe(
      "Stop dev to change its branch: Start binds it.",
    );
    expect((screen.getByTestId("neon-target-save") as HTMLButtonElement).disabled).toBe(true);
    expect(screen.queryByTestId("configure-waiting") === null).toBe(true);
    // The detail shows the branch but can't copy it: ⌘K can.
    let copied: string | undefined;
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          copied = text;
        },
      },
    });
    await runFromPalette("Copy dev's Neon branch name");
    await waitFor(() => expect(copied).toBe("staging"));

    // Stopped: Start runs on the target without asking.
    fireEvent.click(action("Stop"));
    await waitFor(() => expect(envState()).toBe("stopped"));
    await waitFor(() => expect(selection("Neon")).toBe("staging"));
    await clickAction("Start");
    await waitFor(() => expect(envState()).toBe("running"));
    expect(screen.queryByTestId("configure-waiting") === null).toBe(true);
    expect(started).toHaveLength(2);
  });

  test("the picker sets an environment's own project, or a new branch with a lifetime", async () => {
    const started: unknown[] = [];
    const shell = await renderFrame({ onStartOn: (_env, target) => started.push(target) });
    await onNeon(shell);
    await clickSelector("Neon");
    fireEvent.change(await screen.findByTestId("neon-target-project"), {
      target: { value: "quiet-lake-11" },
    });
    fireEvent.click(await screen.findByTestId("neon-target-main"));
    expect(screen.getByTestId("neon-target-save").textContent).toBe("Save");
    fireEvent.click(screen.getByTestId("neon-target-save"));
    await waitFor(() => expect(selection("Neon")).toBe("luminescent-us / main"));
    expect(envState()).toBe("stopped");
    expect((await shell.run.settings()).neonTargets[shell.dev]).toEqual({
      project: "quiet-lake-11",
      branch: { kind: "existing", branch: "main" },
    });

    // Back to the workspace's project, on a new branch for 12 hours.
    await clickSelector("Neon");
    fireEvent.change(await screen.findByTestId("neon-target-project"), {
      target: { value: "\0workspace" },
    });
    fireEvent.click(await screen.findByTestId("neon-target-new"));
    fireEvent.change(screen.getByLabelText("Lifetime"), { target: { value: "12" } });
    fireEvent.click(screen.getByTestId("neon-target-save"));
    await waitFor(() => expect(selection("Neon")).toBe("new branch"));
    await clickAction("Start");
    await waitFor(() => expect(envState()).toBe("running"));
    expect(started).toEqual([{ project: null, branch: { kind: "new", ttlHours: 12 } }]);
    // The branch made for it is its target from now on.
    expect(selection("Neon")).toBe("local-dev-r1");
    expect((await shell.run.settings()).neonTargets[shell.dev]?.branch).toEqual({
      kind: "existing",
      branch: "local-dev-r1",
    });
  });

  test("the run controls are actions; the card's branch and models open Configure", async () => {
    const shell = await renderFrame();
    await onNeon(shell);
    const snapshot = await shell.state.stateWorkspace(shell.workspaceId);
    if (snapshot.status !== "ok") throw new Error("snapshot");
    const draft = snapshot.data.environments[0]?.selection as { modules: string[] };
    await shell.state.stateSetSelection(shell.dev, {
      ...draft,
      modules: [...draft.modules, "mlflow"],
    });
    await commit(shell);
    await waitFor(() => expect(selection("Models")).toBe("choose"));
    // The actions are the run's; Variables is a section of Configure, not an action.
    expect(action("Start")).toBeDefined();
    expect(queryAction("Variables")).toBeNull();
    // Each detail opens Configure on its section, whose nav lists all three.
    await clickSelector("Models");
    await waitFor(() => expect(configureSection()).toBe("models"));
    expect(screen.getByTestId("configure-nav-models").getAttribute("data-warn")).toBe("true");
    await clickSelector("Neon");
    await waitFor(() => expect(configureSection()).toBe("neon"));
    expect(
      [...screen.getByRole("navigation", { name: "Configure" }).querySelectorAll("button")].map(
        (b) => b.getAttribute("data-testid"),
      ),
    ).toEqual([
      "configure-nav-neon",
      "configure-nav-models",
      "configure-nav-agents",
      "configure-nav-variables",
    ]);
    // ⌘K opens it from anywhere.
    fireEvent.click(tab("Diagram"));
    await runFromPalette("Configure dev");
    await waitFor(() => expect(configureSection()).toBe("neon"));
  });

  test("a Start waiting on Configure can be called off", async () => {
    const started: unknown[] = [];
    const shell = await renderFrame({ onStartOn: (_env, target) => started.push(target) });
    await onNeon(shell);
    await clickAction("Start");
    await screen.findByTestId("configure-waiting");
    expect(screen.getByTestId("neon-target-save").textContent).toBe("Save and start");
    fireEvent.click(screen.getByRole("button", { name: "Don't start" }));
    expect(screen.queryByTestId("configure-waiting") === null).toBe(true);
    fireEvent.click(await screen.findByTestId("neon-target-staging"));
    expect(screen.getByTestId("neon-target-save").textContent).toBe("Save");
    fireEvent.click(screen.getByTestId("neon-target-save"));
    await waitFor(() => expect(selection("Neon")).toBe("staging"));
    expect(envState()).toBe("stopped");
    expect(started).toEqual([]);
  });

  test("a local revision has no Neon target, and starts without asking", async () => {
    const asked: unknown[] = [];
    const shell = await renderFrame({ onStartOn: (_env, target) => asked.push(target) });
    await commit(shell);
    await openCard();
    expect(selector("Neon")).toBeUndefined();
    await clickAction("Start");
    await waitFor(() => expect(envState()).toBe("running"));
    expect(configureSection()).toBeNull();
    expect(asked).toEqual([]);
  });
});

describe("Models", () => {
  /** dev's draft with `modules` added, committed. */
  async function withModules(shell: Harness, modules: string[]) {
    const snapshot = await shell.state.stateWorkspace(shell.workspaceId);
    if (snapshot.status !== "ok") throw new Error("snapshot");
    const selection = snapshot.data.environments[0]?.selection as { modules: string[] };
    await shell.state.stateSetSelection(shell.dev, {
      ...selection,
      modules: [...new Set([...selection.modules, ...modules])],
    });
    await commit(shell);
  }

  test("the first Start of an environment with MLflow asks where its models come from", async () => {
    const shell = await renderFrame();
    await withModules(shell, ["mlflow"]);
    await clickAction("Start");
    const section = await screen.findByTestId("configure-models");
    expect(section.textContent).toContain("Models for dev");
    expect(screen.getByTestId("configure-waiting")).toBeDefined();
    // Not on a Neon branch: the Neon AI Gateway isn't offered, and says why.
    expect((screen.getByTestId("models-neon") as HTMLInputElement).disabled).toBe(true);
    expect(screen.getByTestId("models-neon-reason").textContent).toContain("Pick a Neon branch");
    // A profile of the CLI: the U2M one is picked first.
    fireEvent.click(screen.getByTestId("models-databricks"));
    const select = (await screen.findByTestId("models-profile")) as HTMLSelectElement;
    expect(select.value).toBe("work");
    expect(screen.getByTestId("models-save").textContent).toBe("Save and start");
    fireEvent.click(screen.getByTestId("models-save"));
    await waitFor(() => expect(envState()).toBe("running"));
    expect(shell.models.choices.get(shell.dev)).toEqual({
      kind: "databricksProfile",
      profile: "work",
      host: "https://dbc-1.cloud.databricks.com",
    });
    await waitFor(() => expect(selection("Models")).toBe("Databricks · work"));
    // With the provider's logo.
    expect(card()?.querySelector('svg[aria-label="Databricks"]')).not.toBeNull();
    // While it runs, the choice shows read-only.
    expect(screen.getByTestId("configure-locked").textContent).toBe(
      "Stop dev to change its models: Start binds it.",
    );
    expect((screen.getByTestId("models-save") as HTMLButtonElement).disabled).toBe(true);

    // Chosen: the next Start doesn't ask.
    fireEvent.click(action("Stop"));
    await waitFor(() => expect(envState()).toBe("stopped"));
    await clickAction("Start");
    await waitFor(() => expect(envState()).toBe("running"));
    expect(screen.queryByTestId("configure-waiting") === null).toBe(true);
  });

  test("a Start that would miss a required secret says which before it runs", async () => {
    const shell = await renderFrame({
      models: {
        missing: () => ({
          required: [{ name: "DATABRICKS_HOST", help: "The workspace's URL." }],
          optional: [],
        }),
      },
    });
    await withModules(shell, ["omnigent"]);
    await shell.models.set(shell.dev, { kind: "keys" });
    await clickAction("Start");
    const missing = await screen.findByTestId("models-missing");
    expect(missing.textContent).toContain("DATABRICKS_HOST");
    expect(missing.textContent).toContain("The workspace's URL.");
    fireEvent.click(screen.getByTestId("models-save"));
    // Still missing: it doesn't start.
    await waitFor(() => expect(screen.getByTestId("models-save")).toBeDefined());
    expect(envState()).toBe("stopped");
  });

  test("the Models action changes the choice without starting", async () => {
    const shell = await renderFrame();
    await withModules(shell, ["mlflow"]);
    await waitFor(() => expect(selection("Models")).toBe("choose"));
    await clickSelector("Models");
    await screen.findByTestId("configure-models");
    expect(screen.getByTestId("models-save").textContent).toBe("Save");
    expect(screen.getByTestId("models-no-keys")).toBeDefined();
    fireEvent.click(screen.getByTestId("models-save"));
    await waitFor(() => expect(shell.models.choices.get(shell.dev)).toEqual({ kind: "keys" }));
    await waitFor(() => expect(selection("Models")).toBe("Provider keys"));
    expect(envState()).toBe("stopped");
    // ⌘K opens it too, from another sub-tab.
    fireEvent.click(tab("Diagram"));
    expect(configureSection()).toBeNull();
    await runFromPalette("Choose dev's models…");
    await waitFor(() => expect(configureSection()).toBe("models"));
  });

  /** dev runs MLflow and a Neon Function, committed, on branch `staging` (its card's
   *  picker): the Neon AI Gateway is offered. */
  async function onBranch(shell: Harness) {
    const snapshot = await shell.state.stateWorkspace(shell.workspaceId);
    if (snapshot.status !== "ok") throw new Error("snapshot");
    const draft = snapshot.data.environments[0]?.selection as { modules: string[] };
    const fn = { vendor: "neon-function", connection: { kind: "function" } };
    await shell.state.stateSetSelection(shell.dev, {
      ...draft,
      modules: [...new Set([...draft.modules, "mlflow", "unity-catalog-rs"])],
      hosted: { "unity-catalog-rs": fn },
    });
    await commit(shell);
    await clickSelector("Neon");
    fireEvent.click(await screen.findByTestId("neon-target-staging"));
    fireEvent.click(screen.getByTestId("neon-target-save"));
    await waitFor(() => expect(selection("Neon")).toBe("staging"));
  }

  async function pickNeon() {
    await clickSelector("Models");
    await screen.findByTestId("configure-models");
    const neon = screen.getByTestId("models-neon") as HTMLInputElement;
    expect(neon.disabled).toBe(false);
    fireEvent.click(neon);
  }

  test("on a branch, the Neon AI Gateway lists the branch's models and is chosen", async () => {
    const shell = await renderFrame();
    await onBranch(shell);
    await pickNeon();
    const models = await screen.findByTestId("models-neon-models");
    expect(models.textContent).toContain("3 models on branch staging, 2 locked for the account");
    expect(models.textContent).toContain("claude-opus-5-5");
    // MLflow asks for a model the account may not call yet.
    expect(screen.getByTestId("models-neon-missing").textContent).toContain("claude-sonnet-5-5");
    fireEvent.click(screen.getByTestId("models-save"));
    await waitFor(() =>
      expect(shell.models.choices.get(shell.dev)).toEqual({ kind: "neonAiGateway" }),
    );
    await waitFor(() => expect(selection("Models")).toBe("Neon AI Gateway"));
  });

  test("no credits is an error on the option, with the way to add them", async () => {
    const shell = await renderFrame({ models: { gateway: "credits" } });
    await onBranch(shell);
    await pickNeon();
    const problem = await screen.findByTestId("models-neon-problem");
    expect(problem.getAttribute("data-problem")).toBe("credits");
    expect(problem.textContent).toContain("no Neon AI Gateway credits");
    fireEvent.click(screen.getByTestId("models-neon-console"));
    expect(shell.opened).toEqual([
      "https://console.neon.tech/app/org-fake/billing#ai_gateway_credits",
    ]);
    // Credits can come later: it may still be chosen.
    expect((screen.getByTestId("models-save") as HTMLButtonElement).disabled).toBe(false);
    // Once they are bought, asking again lists the models.
    shell.models.setGateway("ok");
    fireEvent.click(screen.getByTestId("models-neon-recheck"));
    await screen.findByTestId("models-neon-models");
  });

  test("a free plan or a region without the gateway can't be chosen", async () => {
    for (const [scenario, text] of [
      ["paidPlan", "needs a paid Neon plan"],
      ["region", "(azure-eastus2) has no Neon AI Gateway"],
    ] as const) {
      const shell = await renderFrame({ models: { gateway: scenario } });
      await onBranch(shell);
      await pickNeon();
      const problem = await screen.findByTestId("models-neon-problem");
      expect(problem.textContent).toContain(text);
      expect((screen.getByTestId("models-save") as HTMLButtonElement).disabled).toBe(true);
      fireEvent.click(screen.getByTestId("models-neon-console"));
      expect(shell.opened[0]).toContain("/branches/br-fake/ai-gateway");
      cleanup();
    }
  });

  test("an environment without MLflow or Omnigent starts without asking", async () => {
    const shell = await renderFrame();
    await commit(shell);
    await openCard();
    expect(selector("Models")).toBeUndefined();
    await clickAction("Start");
    await waitFor(() => expect(envState()).toBe("running"));
  });
});
