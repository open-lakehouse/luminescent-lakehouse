// The in-app smoke test: `luminescent-desktop --smoke` runs the real binary in
// the real webview (WKWebView on macOS, WebKitGTK on Linux), these checks run
// once the UI is mounted, and the report goes back to Rust, which prints it and
// exits 0 or 1. It covers what a browser can't: IPC, the CSP, the proxy and
// the bundled assets.

import { getHost, hostFetch, ServiceUnavailableError } from "@open-lakehouse/host";
import {
  FACTORY,
  HEADWATERS,
  HEADWATERS_READ_SERVICE,
  UC_API_ROOT,
  UNITY_CATALOG,
  UNITY_CATALOG_RS,
} from "../integrations/services";
import { OVERLAYS as EMBED_OVERLAYS, embedBounds } from "../shell/EmbeddedServiceUi";
import { hostErrorMessage } from "../shell/shell-host";
import { commands, type EmbedBounds, events, type ServiceEmbed } from "./bindings";
import { hostQueryRunner, QueryFailedError } from "./query";
import { mcpAppChecks } from "./smoke-mcp-app";

/** The module `just desktop-smoke` binds to its local streaming server. */
export const SMOKE_ECHO = "smoke-echo";
/** What that server streams, in this many chunks. */
export const SMOKE_ECHO_CHUNKS = 5;
/** The instance and module the probe embed is found under (`instances::SMOKE_PROBE`). */
const SMOKE_PROBE = ["smoke/probe", "probe"] as const;
/** A module nothing binds. */
const UNBOUND = "smoke-unbound";

/** Run `sql` in the host's query engine against the current environment: its rows,
 *  or the error it failed with. */
async function query(sql: string): Promise<{ rows: number } | { error: QueryFailedError }> {
  let rows = 0;
  try {
    for await (const chunk of hostQueryRunner(null)(
      { sql },
      { signal: AbortSignal.timeout(TIMEOUT_MS) },
    )) {
      rows += chunk.numRows;
    }
    return { rows };
  } catch (e) {
    if (e instanceof QueryFailedError) return { error: e };
    throw e;
  }
}

const TIMEOUT_MS = 20_000;

async function waitFor(selector: string): Promise<Element> {
  const deadline = Date.now() + TIMEOUT_MS;
  for (;;) {
    const found = document.querySelector(selector);
    if (found) return found;
    if (Date.now() > deadline) throw new Error(`no ${selector} within ${TIMEOUT_MS / 1000}s`);
    await new Promise((r) => setTimeout(r, 50));
  }
}

/** Waits for `text` inside `selector`. */
async function waitForContent(selector: string, text: string): Promise<void> {
  const deadline = Date.now() + TIMEOUT_MS;
  while (!document.querySelector(selector)?.textContent?.includes(text)) {
    if (Date.now() > deadline) {
      throw new Error(`no "${text}" in ${selector} within ${TIMEOUT_MS / 1000}s`);
    }
    await new Promise((r) => setTimeout(r, 50));
  }
}

function click(selector: string) {
  const el = document.querySelector<HTMLElement>(selector);
  if (!el) throw new Error(`no ${selector}`);
  el.click();
}

/** Open the settings (the gear in the editor's activity bar) on `section`. */
async function openSettings(section: "general" | "workspaces" | "neon" | "doctor") {
  click('nav[aria-label="Views"] button[aria-label="Settings"]');
  await waitFor(`[data-testid="settings-${section}"]`);
  click(`[data-testid="settings-${section}"]`);
}

/** Close the settings, back to the workspace. */
async function closeSettings() {
  const deadline = Date.now() + TIMEOUT_MS;
  while (document.querySelector('[data-testid="settings"]')) {
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    if (Date.now() > deadline) throw new Error("the settings don't close");
    await new Promise((r) => setTimeout(r, 50));
  }
}

const SUB_TABS = '[role="tablist"][aria-label="Environment views"]';

/** The row the open environment's sub-tabs end: its run action and its ⋯ menu. */
function subTabRow(): HTMLElement | null {
  return document.querySelector(SUB_TABS)?.parentElement ?? null;
}

/** The open environment's editor tab. */
function envTab(): HTMLElement | null {
  return document.querySelector<HTMLElement>(
    '[role="tablist"][aria-label="Open editors"] [role="tab"][aria-selected="true"]',
  );
}

/** The open environment's state, as its editor tab's dot says (`running`, `failed`, …). */
function envState(): string | null {
  return envTab()?.querySelector("[data-run-state]")?.getAttribute("data-run-state") ?? null;
}

/** The open environment's hover card, if open; asks it to open (a pointer resting on
 *  the editor tab) when it isn't, so polling finds it after its delay. */
function envCard(): HTMLElement | null {
  // The open environment's: another's, hovered before a switch, can stay in the document.
  const name = envTab()?.textContent?.trim();
  const card = [...document.querySelectorAll<HTMLElement>('[aria-label^="About "]')].find(
    (c) => c.getAttribute("aria-label") === `About ${name}`,
  );
  if (card) return card;
  envTab()?.parentElement?.dispatchEvent(
    new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }),
  );
  return null;
}

/** The card's text, for errors. */
function cardText(): string {
  return envCard()?.textContent ?? "(no card)";
}

/** An open menu (one that just closed may still be in the document). */
const OPEN_MENU = '[role="menu"][data-state="open"]';

/** The ⋯ menu ending the sub-tabs: open it, or close it. */
function setMenu(open: boolean) {
  const menu = document.querySelector(OPEN_MENU);
  if (open && !menu) {
    subTabRow()
      ?.querySelector<HTMLButtonElement>('button[aria-label^="More actions for "]')
      ?.dispatchEvent(
        new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" }),
      );
  } else if (!open && menu) {
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  }
}

/** The ⋯ menu's entry `label`, if the menu is open. */
function menuEntry(label: string): HTMLElement | undefined {
  return [...document.querySelectorAll<HTMLElement>(`${OPEN_MENU} [role="menuitem"]`)].find(
    (i) => i.getAttribute("aria-label") === label,
  );
}

/** The open environment's action `label`, once there and enabled: its run action (at
 *  the end of the sub-tabs), else an entry of their ⋯ menu (opened for it). */
async function actionButton(label: string): Promise<HTMLElement> {
  const deadline = Date.now() + TIMEOUT_MS;
  // A menu an earlier entry was picked from still reads open for a moment;
  // its entries don't run any more. Let it go first (or close it).
  const settled = Date.now() + 1_000;
  while (document.querySelector('[role="menu"]') && Date.now() < settled) {
    await new Promise((r) => setTimeout(r, 50));
  }
  setMenu(false);
  for (;;) {
    const run = subTabRow()?.querySelector<HTMLButtonElement>(
      `button[aria-label="${CSS.escape(label)}"]`,
    );
    if (run && !run.disabled) return run;
    if (!run) {
      const item = menuEntry(label);
      if (item && !item.hasAttribute("data-disabled")) return item;
      // Look in the menu next time, or close it again if it was open.
      setMenu(!document.querySelector(OPEN_MENU));
    }
    if (Date.now() > deadline) {
      setMenu(false);
      throw new Error(`no enabled ${label} ("${cardText()}")`);
    }
    await new Promise((r) => setTimeout(r, 250));
  }
}

/** Whether the ⋯ menu offers `label`. */
async function menuOffers(label: string): Promise<boolean> {
  if (!subTabRow()?.querySelector('button[aria-label^="More actions for "]')) return false;
  setMenu(true);
  await new Promise((r) => setTimeout(r, 250));
  const offered = !!menuEntry(label);
  setMenu(false);
  return offered;
}

/** The card's Neon detail (opening Configure), if the card is open. */
function neonSelector(): HTMLButtonElement | undefined {
  for (const dt of envCard()?.querySelectorAll("dt") ?? []) {
    if (dt.textContent?.trim() === "Neon") {
      return dt.nextElementSibling?.querySelector("button") ?? undefined;
    }
  }
  return undefined;
}

/** The branch the Neon detail shows. */
function neonChoice(): string | undefined {
  return neonSelector()?.querySelector(".font-mono")?.textContent?.trim();
}

/** Show the bottom panel's tab `name` (Problems, Run, Logs). */
async function openPanelTab(name: string) {
  const deadline = Date.now() + TIMEOUT_MS;
  for (;;) {
    const tab = [
      ...document.querySelectorAll<HTMLElement>('[aria-label="Panel"] [role="tab"]'),
    ].find((t) => t.textContent?.trim() === name);
    if (tab) {
      tab.click();
      return;
    }
    if (Date.now() > deadline) throw new Error(`no ${name} tab in the bottom panel`);
    await new Promise((r) => setTimeout(r, 50));
  }
}

/** The open environment's sub-tab `name` (Diagram, Files, Changes). */
async function openSubTab(name: string) {
  const deadline = Date.now() + TIMEOUT_MS;
  for (;;) {
    const tab = [...document.querySelectorAll<HTMLElement>(`${SUB_TABS} [role="tab"]`)].find(
      (t) => t.textContent?.trim() === name,
    );
    if (tab && tab.getAttribute("aria-disabled") !== "true") {
      tab.click();
      return;
    }
    if (Date.now() > deadline) throw new Error(`${name} isn't there to open`);
    await new Promise((r) => setTimeout(r, 50));
  }
}

/** The Apps view on the instance the editor shows, on its app `name` (Catalog,
 *  Lineage, MLflow, …). */
async function openApp(name: string) {
  const deadline = Date.now() + TIMEOUT_MS;
  // Apps opens the view on the instance the editor shows, so click it even
  // when the view is open (on another revision, say). Right after a revision
  // starts, the ⋯ menu re-renders while its actions settle, and the click can
  // land on an entry that's already been replaced: click again while the view
  // hasn't opened.
  (await actionButton("Apps")).click();
  let clickAt = Date.now() + 2_000;
  for (;;) {
    await new Promise((r) => setTimeout(r, 50));
    const sidebar = document.querySelector('[data-testid="apps-sidebar"]');
    const app = [...(sidebar?.querySelectorAll<HTMLButtonElement>("button") ?? [])].find(
      (b) => b.textContent?.trim() === name,
    );
    if (app) {
      app.click();
      return;
    }
    if (!sidebar && Date.now() >= clickAt) {
      (await actionButton("Apps")).click();
      clickAt = Date.now() + 2_000;
    }
    if (Date.now() > deadline) {
      throw new Error(`no ${name} in the Apps view ("${sidebar?.textContent ?? "not open"}")`);
    }
  }
}

/** The Apps view's item in the activity bar. */
function appsActivity(): HTMLButtonElement {
  const item = document.querySelector<HTMLButtonElement>(
    'nav[aria-label="Views"] button[aria-label="Apps"]',
  );
  if (!item) throw new Error("no Apps in the activity bar");
  return item;
}

/** Back from the Apps view to the editor tabs, if it is open. */
function showEditor() {
  const item = appsActivity();
  if (item.getAttribute("aria-pressed") === "true") item.click();
}

/** Show the bottom panel's Run view (the open environment's revisions and containers). */
function openRunPanel() {
  const run = [...document.querySelectorAll<HTMLElement>("button")].find(
    (b) => b.textContent?.trim() === "Run",
  );
  if (!run) throw new Error("no Run panel");
  run.click();
}

// A check may return a detail for the report line.
const checks: [string, () => Promise<unknown>][] = [
  [
    "the shell mounts",
    async () => {
      await waitFor('[data-testid="shell"]');
    },
  ],
  [
    "the workspace shell renders the starter workspace",
    async () => {
      await waitFor('[data-testid="workspace-view"] [aria-label="Views"]');
    },
  ],
  [
    "the shared state holds the workspace",
    async () => {
      const result = await commands.workspaces();
      if (result.status === "error") throw new Error(result.error.kind);
      const names = result.data.map((w) => w.name);
      if (!names.includes("local")) throw new Error(`workspaces: ${names.join(", ") || "none"}`);
      // For the log: what the app reads, e.g. after a CLI write.
      const members = await Promise.all(
        result.data.map(async (w) => {
          const ws = await commands.workspaceSnapshot(w.id);
          const envs = ws.status === "ok" ? ws.data.environments.map((e) => e.name) : [];
          return `${w.name}: ${envs.join(", ")}`;
        }),
      );
      return members.join("; ");
    },
  ],
  [
    "a write reaches the UI as state-changed",
    async () => {
      const list = await commands.workspaces();
      const ws = list.status === "ok" ? list.data[0] : undefined;
      if (!ws) throw new Error("no workspace");
      const started = performance.now();
      let unlisten: (() => void) | undefined;
      const changed = new Promise<number>((resolve) => {
        void events.stateChanged
          .listen(() => resolve(performance.now() - started))
          .then((fn) => {
            unlisten = fn;
          });
      });
      await new Promise((r) => setTimeout(r, 100)); // let the listener register
      const created = await commands.createEnvironment(ws.id, "smoke-watch", null);
      if (created.status === "error") throw new Error(created.error.kind);
      const timeout = new Promise<never>((_, reject) =>
        setTimeout(() => reject(new Error("no state-changed within 2s")), 2000),
      );
      try {
        const ms = await Promise.race([changed, timeout]);
        return `after ${Math.round(ms)} ms`;
      } finally {
        unlisten?.();
        await commands.deleteEnvironment(created.data.id);
      }
    },
  ],
  [
    "the explorer removes an environment from the shared state",
    async () => {
      const list = await commands.workspaces();
      const ws = list.status === "ok" ? list.data[0] : undefined;
      if (!ws) throw new Error("no workspace");
      const created = await commands.createEnvironment(ws.id, "smoke-remove", null);
      if (created.status === "error") throw new Error(created.error.kind);
      const row = () =>
        [...document.querySelectorAll<HTMLElement>('[role="tree"] [role="treeitem"]')].find((el) =>
          el.textContent?.includes("smoke-remove"),
        );
      const until = async (what: string, ok: () => boolean | Promise<boolean>) => {
        const deadline = Date.now() + TIMEOUT_MS;
        while (!(await ok())) {
          if (Date.now() > deadline) throw new Error(`${what} within ${TIMEOUT_MS / 1000}s`);
          await new Promise((r) => setTimeout(r, 50));
        }
      };
      await until("no smoke-remove row", () => !!row());
      // Remove is in the row's ⋯ menu.
      const more = row()?.querySelector<HTMLElement>(
        'button[aria-label="More actions for smoke-remove"]',
      );
      if (!more) throw new Error("no ⋯ menu on the row");
      more.dispatchEvent(
        new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" }),
      );
      const removeEntry = () =>
        [...document.querySelectorAll<HTMLElement>(`${OPEN_MENU} [role="menuitem"]`)].find(
          (i) => i.textContent?.trim() === "Remove",
        );
      await until("no Remove in the row's menu", () => !!removeEntry());
      removeEntry()?.click();
      await until(
        "no removal confirmation",
        () => !!document.querySelector('[role="alertdialog"]'),
      );
      const confirm = [
        ...document.querySelectorAll<HTMLElement>('[role="alertdialog"] button'),
      ].find((b) => b.textContent === "Remove");
      if (!confirm) throw new Error("no Remove button in the confirmation");
      confirm.click();
      await until("the row stays", () => !row());
      await until("the store keeps it", async () => {
        const now = await commands.workspaceSnapshot(ws.id);
        return now.status === "ok" && !now.data.environments.some((e) => e.name === "smoke-remove");
      });
    },
  ],
  [
    "the run status answers",
    async () => {
      const list = await commands.workspaces();
      const ws = list.status === "ok" ? list.data[0] : undefined;
      if (!ws) throw new Error("no workspace");
      const run = await commands.workspaceRun(ws.id);
      if (run.status === "error") throw new Error(run.error.kind);
      return run.data.engineProblem
        ? `Docker unavailable: ${run.data.engineProblem}`
        : "Docker answers";
    },
  ],
  [
    "the native planner plans the default selection",
    async () => {
      const catalog = (await commands.catalog()) as {
        modules: unknown[];
        default_selection: unknown;
      };
      const plan = await commands.plan(catalog.default_selection, null, null);
      if (plan.status === "error") throw new Error(hostErrorMessage(plan.error));
      const files = (plan.data as { files: { path: string }[] }).files.map((f) => f.path);
      if (!files.includes("compose.yaml")) throw new Error(`files: ${files.join(", ")}`);
      return `${catalog.modules.length} modules, ${files.length} files`;
    },
  ],
  [
    "the doctor command answers",
    async () => {
      const result = await commands.doctor();
      if (result.status === "error") throw new Error(hostErrorMessage(result.error));
      const report = result.data;
      if (!Array.isArray(report.path)) throw new Error("report has no PATH");
      // For the log: what this machine (or runner) has.
      const where = (t: typeof report.docker) => (t.status === "missing" ? "missing" : t.path);
      return `docker ${where(report.docker)}, daemon ${report.daemon.status}, neon ${where(report.neon)}; PATH ${report.path.slice(0, 3).join(":")}…`;
    },
  ],
  [
    "the doctor view renders",
    async () => {
      await openSettings("doctor");
      await waitFor('[data-testid="doctor-daemon"]');
      await closeSettings();
    },
  ],
  [
    // Monaco and its workers (same-origin chunks) under the real CSP: a violation
    // fails the run.
    "Files shows a rendered file in Monaco",
    async () => {
      await waitFor(SUB_TABS);
      await openSubTab("Files");
      await waitForContent('[data-testid="monaco-file"] .monaco-editor .view-lines', "compose");
      await openSubTab("Diagram");
    },
  ],
  [
    "a stopped environment offers no apps, and the Apps view says nothing runs but the Factory",
    async () => {
      await waitFor(SUB_TABS);
      const state = envState();
      if (state !== "stopped") return `skipped (dev is ${state})`;
      if (await menuOffers("Apps")) throw new Error("its menu offers Apps");
      appsActivity().click();
      await waitFor('[data-testid="apps-empty"]');
      // The desktop's own app needs no environment.
      await waitFor('[data-testid="apps-desktop-factory"]');
      showEditor();
    },
  ],
  [
    // With `unity-catalog` bound (by hand with `SMOKE_SERVICES`, see scripts/smoke.sh,
    // or by a running instance), the proxy reaches it; the Apps views are the Docker phases'.
    "a bound Unity Catalog answers through the proxy",
    async () => {
      const binding = getHost()?.services.get(UNITY_CATALOG);
      if (!binding) return "unbound";
      const response = await binding.fetch(`${UC_API_ROOT}/catalogs`);
      const { catalogs = [] } = (await response.json()) as { catalogs?: { name: string }[] };
      return `${catalogs.length} catalog(s)`;
    },
  ],
  [
    // The engine runs in the host against the current environment's Unity Catalog:
    // with none bound, it says there is no environment rather than failing.
    "the query engine runs SQL in the host",
    async () => {
      const result = await query("SELECT 1 AS one");
      if (!getHost()?.services.get(UNITY_CATALOG)) {
        if (!("error" in result) || result.error.error.kind !== "noEnvironment") {
          throw new Error(`expected noEnvironment, got ${JSON.stringify(result)}`);
        }
        return "no environment";
      }
      if ("error" in result) throw result.error;
      if (result.rows !== 1) throw new Error(`${result.rows} rows`);
      return "1 row";
    },
  ],
  [
    "a bound headwaters answers through the proxy",
    async () => {
      const binding = getHost()?.services.get(HEADWATERS);
      if (!binding) return "unbound";
      const response = await binding.fetch(`${HEADWATERS_READ_SERVICE}/ListDatasets`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: "{}",
      });
      const { datasets = [] } = (await response.json()) as { datasets?: { name: string }[] };
      return `${datasets.length} dataset(s)`;
    },
  ],
  [
    "an unbound service is ServiceUnavailableError",
    async () => {
      const error = await hostFetch(UNBOUND)("/anything").then(
        () => null,
        (e: unknown) => e,
      );
      if (!(error instanceof ServiceUnavailableError)) {
        throw new Error(`expected ServiceUnavailableError, got ${String(error)}`);
      }
    },
  ],
  [
    "Rust refuses an unbound module",
    async () => {
      const { Channel } = await import("@tauri-apps/api/core");
      const result = await commands.serviceFetch(
        0,
        { key: UNBOUND, method: "GET", path: "/", headers: [], body: null },
        new Channel(),
      );
      if (result.status !== "error" || result.error.kind !== "unbound") {
        throw new Error(`expected unbound, got ${JSON.stringify(result)}`);
      }
    },
  ],
  [
    // The reference factory, served in-process (shell-core's `factory`): its demo plan.
    "the in-process factory answers with the demo plan",
    async () => {
      const binding = getHost()?.services.get(FACTORY);
      if (!binding) throw new Error(`${FACTORY} is not bound`);
      const response = await binding.fetch("/factory.v1.FactoryService/ListGraphs", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: "{}",
      });
      const text = await response.text();
      if (response.status !== 200) throw new Error(`status ${response.status}: ${text}`);
      if (!text.includes("Typed work graph on olai-store")) throw new Error(`body ${text}`);
      return `${binding.placement}, ${text.length} bytes`;
    },
  ],
  [
    "a bound service streams through the proxy",
    async () => {
      const binding = getHost()?.services.get(SMOKE_ECHO);
      if (!binding) throw new Error(`${SMOKE_ECHO} is not bound (run through just desktop-smoke)`);
      const response = await binding.fetch("/stream?chunks=5");
      if (response.status !== 200) throw new Error(`status ${response.status}`);
      const reader = response.body?.getReader();
      if (!reader) throw new Error("no body");
      let chunks = 0;
      let text = "";
      const decoder = new TextDecoder();
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        chunks++;
        text += decoder.decode(value, { stream: true });
      }
      const expected = Array.from({ length: SMOKE_ECHO_CHUNKS }, (_, i) => `chunk ${i}\n`).join("");
      if (text !== expected) throw new Error(`body ${JSON.stringify(text)}`);
      if (chunks < 2) throw new Error(`body arrived in ${chunks} chunk(s), not streamed`);
      return `${chunks} chunks`;
    },
  ],
];

/** Wait for `selector`'s text to be `text`, up to `ms`; `fail` aborts early. */
async function waitForText(
  selector: string,
  text: string,
  ms: number,
  fail?: () => string | null,
): Promise<void> {
  const deadline = Date.now() + ms;
  for (;;) {
    const el = document.querySelector(selector);
    if (el?.textContent === text) return;
    const problem = fail?.();
    if (problem) throw new Error(problem);
    if (Date.now() > deadline) {
      throw new Error(`${selector} is "${el?.textContent}", not "${text}", after ${ms / 1000}s`);
    }
    await new Promise((r) => setTimeout(r, 250));
  }
}

/** What the last Start or Stop failed with, from the Run panel. */
const runAlert = () =>
  document.querySelector('[data-testid="run-panel-dev"] [role="alert"]')?.textContent ?? null;

/** Catalogs the Docker phases create, one per revision's Unity Catalog. */
const R1_CATALOG = "smoke_r1";
const R2_CATALOG = "smoke_r2";
/** The dataset the start phase posts to revision 2's headwaters. */
const LINEAGE_NAMESPACE = "smoke";
const LINEAGE_DATASET = "smoke.lineage_check";

/** `module.knob=value,…` as a selection's knob overrides. */
function knobOverrides(spec: string): Record<string, Record<string, string>> {
  const out: Record<string, Record<string, string>> = {};
  for (const part of spec
    .split(",")
    .map((p) => p.trim())
    .filter(Boolean)) {
    const eq = part.indexOf("=");
    const dot = part.indexOf(".");
    if (eq < 0 || dot < 0 || dot > eq) throw new Error(`bad knob \`${part}\``);
    const module = part.slice(0, dot);
    out[module] = { ...out[module], [part.slice(dot + 1, eq)]: part.slice(eq + 1) };
  }
  return out;
}

async function localDev() {
  const list = await commands.workspaces();
  const ws = list.status === "ok" ? list.data.find((w) => w.name === "local") : undefined;
  if (!ws) throw new Error("no local workspace");
  const snapshot = await commands.workspaceSnapshot(ws.id);
  const dev =
    snapshot.status === "ok" ? snapshot.data.environments.find((e) => e.name === "dev") : undefined;
  if (!dev) throw new Error("no dev");
  return dev;
}

/** Wait until `revision`'s row in the Run panel says running; its containers on
 *  failure. Resolves to its gateway URL. */
async function waitRunning(revision: number) {
  const row = `[data-testid="run-dev-r${revision}"]`;
  try {
    await waitFor(row);
    await waitForText(
      `${row} [data-testid="run-dev-r${revision}-state"]`,
      "running",
      840_000,
      () => (envState() === "failed" ? (runAlert() ?? "the start failed") : null),
    );
  } catch (e) {
    const table = document.querySelector(`${row} [data-testid="run-services"]`)?.textContent;
    throw new Error(`${e instanceof Error ? e.message : e}; containers: ${table ?? "none"}`);
  }
  return document.querySelector(`${row} [data-testid="gateway-url"]`)?.textContent ?? "";
}

/** Create `name` in the current environment's Unity Catalog, unless it's there (a
 *  data volume kept from an earlier run). */
async function ensureCatalog(name: string) {
  const uc = getHost()?.services.get(UNITY_CATALOG);
  if (!uc) throw new Error("unity-catalog isn't bound");
  const got = await uc.fetch(`${UC_API_ROOT}/catalogs/${name}`);
  if (got.ok) return;
  const created = await post(uc, "catalogs", {
    name,
    ...(window.__LL_SMOKE_UC__ === "unity-catalog-rs"
      ? { storage_root: await smokeStorage(uc, name) }
      : {}),
  });
  if (!created.ok) throw new Error(`creating ${name}: ${created.status} ${await created.text()}`);
}

type UcBinding = NonNullable<
  ReturnType<NonNullable<ReturnType<typeof getHost>>["services"]["get"]>
>;

function post(uc: UcBinding, path: string, body: unknown): Promise<Response> {
  return uc.fetch(`${UC_API_ROOT}/${path}`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
}

/** Where `catalog` keeps its data on mangrove's server, which wants a storage root
 *  under a registered external location (as scripts/demo-seed.ts registers one). It
 *  only records the cloud URLs, so a placeholder credential will do. */
async function smokeStorage(uc: UcBinding, catalog: string): Promise<string> {
  const url = "s3://luminescent-smoke";
  for (const [path, body] of [
    [
      "credentials",
      {
        name: "smoke",
        purpose: "STORAGE",
        aws_iam_role: { role_arn: "arn:aws:iam::000000000000:role/luminescent-smoke" },
      },
    ],
    ["external-locations", { name: "smoke", url, credential_name: "smoke" }],
  ] as const) {
    const got = await uc.fetch(`${UC_API_ROOT}/${path}/smoke`);
    if (got.ok) continue;
    const made = await post(uc, path, body);
    if (!made.ok) throw new Error(`creating ${path} smoke: ${made.status} ${await made.text()}`);
  }
  return `${url}/${catalog}`;
}

/** The Catalog app's text, on the instance the editor shows, once it lists `name`. */
async function catalogViewWith(name: string): Promise<string> {
  await openApp("Catalog");
  await waitForContent('[data-testid="catalog-view"]', name);
  const text = document.querySelector('[data-testid="catalog-view"]')?.textContent ?? "";
  showEditor();
  return text;
}

async function waitCurrentRevision(revision: number, ms = 10_000) {
  const deadline = Date.now() + ms;
  for (;;) {
    const current = getHost()?.environment.current();
    if (current?.name === "dev" && current.revision === revision) return current;
    if (Date.now() > deadline) {
      throw new Error(`dev #${revision} isn't current (${current?.name} #${current?.revision})`);
    }
    await new Promise((r) => setTimeout(r, 100));
  }
}

/** The cookie questions for dev's MLflow embed: a cookie its page sets sticks on its
 *  host label, isn't seen on another label, and outlives the embed (Pop out, then
 *  Show here builds a new webview). */
async function embedCookies(instance: string): Promise<string> {
  const PROBE = "ll_smoke_probe";
  const probe = async (set: boolean) => {
    const result = await commands.smokeEmbedCookies(instance, "mlflow", set);
    if (result.status === "error") throw new Error(JSON.stringify(result.error));
    return result.data;
  };
  // The page may still be loading: set it until it sticks.
  const deadline = Date.now() + TIMEOUT_MS;
  let cookies = await probe(true);
  while (!cookies.own.includes(PROBE)) {
    if (Date.now() > deadline) throw new Error(`no ${PROBE} cookie: ${JSON.stringify(cookies)}`);
    await new Promise((r) => setTimeout(r, 250));
    cookies = await probe(true);
  }
  if (cookies.otherLabel.includes(PROBE)) throw new Error("another host label sees the cookie");

  click(MLFLOW_WINDOW_BUTTON);
  await waitForGone(instance);
  const showHere = [...document.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.textContent?.trim() === "Show here",
  );
  if (!showHere) throw new Error("no Show here after Pop out");
  showHere.click();
  const back = Date.now() + TIMEOUT_MS;
  for (;;) {
    const embed = await commands.serviceEmbed(instance, "mlflow");
    if (embed.status === "ok" && embed.data) break;
    if (Date.now() > back) throw new Error("Show here built no embed");
    await new Promise((r) => setTimeout(r, 100));
  }
  if (!(await probe(false)).own.includes(PROBE)) throw new Error("the cookie went with the embed");
  return "its cookie stays on its label, through Pop out and back";
}

/** dev #1's MLflow in Apps: embedded over the view's area (its cookies through Pop
 *  out and back), or, where the host can't embed, in its own window. */
async function mlflowInApps(instance: string): Promise<string> {
  await openApp("MLflow");
  if (!(await commands.serviceEmbedsSupported())) {
    // Linux: the window only.
    await waitForContent('[data-testid="service-ui-mlflow"]', "opens in its own window");
    click(MLFLOW_WINDOW_BUTTON);
    await waitForWindow(instance);
    const embed = await commands.serviceEmbed(instance, "mlflow");
    if (embed.status === "error" || embed.data) throw new Error("an embed exists anyway");
    return "no embeds on this platform: it opens in its own window";
  }
  const area = await waitFor('[data-testid="service-embed"]');
  const embed = await waitEmbedOver(instance, "mlflow", area, () => whyNoEmbed(area));
  const url = new URL(embed.url);
  if (!url.hostname.endsWith(".localhost")) throw new Error(`embed at ${embed.url}`);
  const cookies = await embedCookies(instance);
  const b = embed.bounds;
  // It follows the area: the window resized, and the sidebar hidden and back. Pop out
  // and back (the cookie checks) mounted a new area: find it by its test id.
  const follows = await followsArea(instance, "mlflow", '[data-testid="service-embed"]');
  const closed = await closingTheWindowRestores(instance);
  return `${embed.url} at ${b.width}×${b.height}+${b.x}+${b.y}, loaded; ${follows}; ${cookies}; ${closed}`;
}

/** Pop out, then close the window as its close button does: the pane shows MLflow in
 *  place again, loaded over its area (#369). */
async function closingTheWindowRestores(instance: string): Promise<string> {
  click(MLFLOW_WINDOW_BUTTON);
  await waitForWindow(instance);
  await waitForContent('[data-testid="service-ui-mlflow"]', "is open in its own window");
  const closed = await commands.smokeCloseServiceWindow(instance, "mlflow");
  if (closed.status === "error") throw new Error(JSON.stringify(closed.error));
  const area = await waitFor('[data-testid="service-embed"]');
  await waitEmbedOver(instance, "mlflow", area, () => whyNoEmbed(area));
  const button = document.querySelector(MLFLOW_WINDOW_BUTTON)?.textContent ?? "";
  if (!button.includes("Pop out")) throw new Error(`the header's button reads "${button}"`);
  return "closing its window puts it back in place";
}

/** The main window's size the smoke resizes to, and back (tauri builds it at 1280×820). */
const WINDOW = { width: 1280, height: 820 };
const SMALLER = { width: 1080, height: 700 };

/** Until `area`'s layout differs from `before`. */
async function areaChanges(area: () => Element, before: EmbedBounds, what: string) {
  const deadline = Date.now() + TIMEOUT_MS;
  while (near(areaOf(area()), before)) {
    if (Date.now() > deadline) {
      throw new Error(
        `${what} didn't change the area (${JSON.stringify(before)}; viewport ${window.innerWidth}×${window.innerHeight})`,
      );
    }
    await new Promise((r) => setTimeout(r, 50));
  }
}

async function resizeMain(size: { width: number; height: number }) {
  const resized = await commands.smokeResizeMain(size.width, size.height);
  if (resized.status === "error") throw new Error(JSON.stringify(resized.error));
}

/** The env-editor's Toggle sidebar (⌘B / Ctrl+B). */
function toggleSidebar() {
  const mac = navigator.platform.startsWith("Mac");
  document.dispatchEvent(
    new KeyboardEvent("keydown", { key: "b", metaKey: mac, ctrlKey: !mac, bubbles: true }),
  );
}

/** The embed stays over its area (`selector`; EmbeddedServiceUi follows it) after the
 *  window shrinks and grows back, and after the sidebar hides and shows again. */
async function followsArea(instance: string, module: string, selector: string) {
  const area = () => {
    const el = document.querySelector(selector);
    if (!el) throw new Error(`no ${selector}`);
    return el;
  };
  const over = () => {
    const el = area();
    return waitEmbedOver(instance, module, el, () => whyNoEmbed(el));
  };
  let before = areaOf(area());
  try {
    await resizeMain(SMALLER);
    await areaChanges(area, before, "resizing the window");
    await over();
    before = areaOf(area());
  } finally {
    await resizeMain(WINDOW);
  }
  await areaChanges(area, before, "growing the window back");
  await over();
  before = areaOf(area());
  toggleSidebar();
  try {
    await areaChanges(area, before, "hiding the sidebar");
    await over();
    before = areaOf(area());
  } finally {
    toggleSidebar();
  }
  await areaChanges(area, before, "showing the sidebar");
  await over();
  return `follows a resize to ${SMALLER.width}×${SMALLER.height} and the sidebar`;
}

/** `el`'s area in whole CSS pixels, as the embed's bounds are given. */
function areaOf(el: Element): EmbedBounds {
  const r = el.getBoundingClientRect();
  return {
    x: Math.round(r.left),
    y: Math.round(r.top),
    width: Math.round(r.width),
    height: Math.round(r.height),
  };
}

/** Where the embed's native frame should be for `want`, an area of the main page:
 *  the main webview's frame, plus where its page starts in it (its viewport is
 *  smaller than the frame by what WebKit leaves above and left of it: the title bar,
 *  on macOS's full-size content view), plus the area. Derived from the page's own
 *  viewport, not the host's origin, so an embed placed at the page's coordinates
 *  alone (one title bar too high, #366) fails. */
function nativeFrameFor(embed: ServiceEmbed, want: EmbedBounds): EmbedBounds {
  const main = embed.mainFrame;
  return {
    x: main.x + (main.width - window.innerWidth) + want.x,
    y: main.y + (main.height - window.innerHeight) + want.y,
    width: want.width,
    height: want.height,
  };
}

const near = (a: EmbedBounds, b: EmbedBounds) =>
  (["x", "y", "width", "height"] as const).every((k) => Math.abs(a[k] - b[k]) <= 1);

/** Until the instance's `module` embed covers `area` (to a pixel: what the host
 *  reports, and its native frame) and its page has finished loading: a page WebKit
 *  refuses (App Transport Security) never does, and shows blank. `why` explains a
 *  missing or misplaced embed on timeout. */
async function waitEmbedOver(
  instance: string,
  module: string,
  area: Element,
  why: () => string = () => "",
): Promise<ServiceEmbed> {
  const deadline = Date.now() + TIMEOUT_MS;
  for (;;) {
    const result = await commands.serviceEmbed(instance, module);
    if (result.status === "error") throw new Error(JSON.stringify(result.error));
    const embed = result.data;
    const want = areaOf(area);
    const placed = embed && near(embed.bounds, want);
    const framed = embed && near(embed.frame, nativeFrameFor(embed, want));
    if (embed && placed && framed && embed.loaded) return embed;
    if (Date.now() > deadline) {
      const state = !embed
        ? "no embed"
        : !placed
          ? "misplaced"
          : !framed
            ? `its native frame isn't over the area (want ${JSON.stringify(nativeFrameFor(embed, want))}; viewport ${window.innerWidth}×${window.innerHeight})`
            : "its page never loaded";
      throw new Error(
        `${state}: the embed is ${JSON.stringify(embed)}, the area ${JSON.stringify(want)}; ${why()}`,
      );
    }
    await new Promise((r) => setTimeout(r, 100));
  }
}

/**
 * The service UI checks without an instance (LUMINESCENT_SMOKE_UIS): a probe page
 * smoke-echo serves on a host label of its own over plain http, as a gateway serves
 * MLflow, embedded through the same host path as a service UI. It must load (on macOS,
 * App Transport Security lets `<label>.localhost` through only by the bundle's
 * Info.plist), run its script (the beacon smoke-echo counts: not a blank webview), and
 * sit over its area. GitHub's macOS runners have no Docker, so this is what checks the
 * release bundle's embeds in CI.
 */
const probeChecks: [string, () => Promise<unknown>][] = [
  [
    "a probe page on a plain-http .localhost host label loads in an embed over its area",
    async () => {
      if (!window.__LL_SMOKE_UIS__) return "skipped (LUMINESCENT_SMOKE_UIS unset)";
      if (!(await commands.serviceEmbedsSupported())) return "skipped (no embeds on this platform)";
      // macOS 15 doesn't resolve `<label>.localhost`, so no service UI loads there (#404).
      if (!(await commands.hostLabelsResolve()))
        return "skipped (this machine doesn't resolve <label>.localhost: #404)";
      const [instance, module] = SMOKE_PROBE;
      const area = document.createElement("div");
      area.dataset.testid = "smoke-probe-area";
      // Anchored to all four sides, so a resize changes it.
      Object.assign(area.style, {
        position: "fixed",
        left: "120px",
        top: "96px",
        right: "160px",
        bottom: "120px",
        pointerEvents: "none",
      });
      document.body.append(area);
      const seen = async () => {
        const res = await hostFetch(SMOKE_ECHO)("/probe-seen");
        if (!res.ok) throw new Error(`/probe-seen: ${res.status}`);
        return Number(await res.text());
      };
      try {
        const before = await seen();
        const placed = await commands.smokeEmbedProbe(areaOf(area), false);
        if (placed.status === "error") throw new Error(JSON.stringify(placed.error));
        const embed = await waitEmbedOver(instance, module, area);
        const deadline = Date.now() + TIMEOUT_MS;
        while ((await seen()) <= before) {
          if (Date.now() > deadline) throw new Error("the page loaded, but its script never ran");
          await new Promise((r) => setTimeout(r, 100));
        }
        const b = embed.bounds;
        // Placed again after the window shrinks (the content view's height changes,
        // which a frame in bottom-up coordinates depends on), and grows back.
        let last = areaOf(area);
        try {
          await resizeMain(SMALLER);
          await areaChanges(() => area, last, "resizing the window");
          last = areaOf(area);
          await commands.smokeEmbedProbe(last, false);
          await waitEmbedOver(instance, module, area);
        } finally {
          await resizeMain(WINDOW);
        }
        await areaChanges(() => area, last, "growing the window back");
        await commands.smokeEmbedProbe(areaOf(area), false);
        await waitEmbedOver(instance, module, area);
        const f = embed.frame;
        return `${embed.url} at ${b.width}×${b.height}+${b.x}+${b.y} (frame +${f.x}+${f.y}), loaded, its script ran; placed again after a resize`;
      } finally {
        await commands.smokeEmbedProbe(null, true);
        area.remove();
      }
    },
  ],
];

/** What the component sees of `area`: where it would place the embed, or what
 *  keeps it hidden (an overlay over it, a modal's aria-hidden, a hidden page). */
function whyNoEmbed(area: Element): string {
  if (!(area instanceof HTMLElement)) return "the area is gone";
  const bounds = embedBounds(area);
  if (bounds) return `it would place it at ${JSON.stringify(bounds)}`;
  if (document.hidden) return "the page is hidden";
  const hidden = area.closest('[aria-hidden="true"],[inert]');
  if (hidden) return `hidden under ${describe(hidden)}`;
  const over = [...document.querySelectorAll(EMBED_OVERLAYS)]
    .filter((o) => !area.contains(o))
    .map(describe);
  return `covered by ${over.join(", ") || "nothing it lists"}`;
}

const describe = (el: Element) =>
  `<${el.tagName.toLowerCase()} role=${el.getAttribute("role")}> "${(el.textContent ?? "").trim().slice(0, 80)}"`;

/** MLflow's Pop out (Open window where it can't embed): not the header's first
 *  button, which is Connect an agent. */
const MLFLOW_WINDOW_BUTTON = '[data-testid="service-ui-mlflow"] [data-testid="service-ui-window"]';

/** Until the instance's MLflow window is open, or the button reports an error. */
async function waitForWindow(instance: string) {
  const deadline = Date.now() + TIMEOUT_MS;
  for (;;) {
    const alert = document.querySelector('[data-testid="service-ui-mlflow"] [role="alert"]');
    if (alert) throw new Error(`Open window: ${alert.textContent}`);
    if (await commands.serviceWindow(instance, "mlflow")) return;
    if (Date.now() > deadline) throw new Error("Open window opened no window");
    await new Promise((r) => setTimeout(r, 100));
  }
}

/** Close what a failed check may leave open over the editor (a dialog, Apps), so
 *  the checks after it start from the editor. */
async function backToEditor() {
  const deadline = Date.now() + TIMEOUT_MS;
  while (document.querySelector('[role="dialog"],[role="alertdialog"]')) {
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    if (Date.now() > deadline) throw new Error("a dialog doesn't close");
    await new Promise((r) => setTimeout(r, 50));
  }
  showEditor();
}

/** Until the instance's MLflow embed is closed (popped out). */
async function waitForGone(instance: string) {
  const deadline = Date.now() + TIMEOUT_MS;
  for (;;) {
    const embed = await commands.serviceEmbed(instance, "mlflow");
    if (embed.status === "ok" && !embed.data) return;
    if (Date.now() > deadline) throw new Error("Pop out left the embed");
    await new Promise((r) => setTimeout(r, 100));
  }
}

/**
 * The first launch: through the Run view, revision 1 of dev, then revision 2 (with
 * headwaters, under LUMINESCENT_SMOKE_LINEAGE) next to it. Each gets a catalog of its
 * own, so the views show that no data crosses between them. They stay running for the
 * second launch.
 */
const dockerStartChecks: [string, () => Promise<unknown>][] = [
  [
    "Start runs dev #1 on Docker until every container is healthy",
    async () => {
      const dev = await localDev();
      if (dev.head == null) {
        const selection = dev.selection as {
          modules: string[];
          knob_overrides?: Record<string, unknown>;
        };
        const knobs = knobOverrides(window.__LL_SMOKE_KNOBS__ ?? "");
        // Either Unity Catalog serves the views as `unity-catalog`.
        const uc = window.__LL_SMOKE_UC__;
        const withUc = uc
          ? [...selection.modules.filter((m) => !m.startsWith("unity-catalog")), uc]
          : selection.modules;
        // MLflow, for its embed in dev's tab (LUMINESCENT_SMOKE_UIS).
        const modules = window.__LL_SMOKE_UIS__ ? [...new Set([...withUc, "mlflow"])] : withUc;
        // With MLflow, its Models are chosen in the same commit (provider keys, the
        // default upstream), so Start doesn't ask (ModelsDialog) and #1 stays #1.
        const overrides: Record<string, Record<string, string>> = modules.includes("mlflow")
          ? { mlflow: { upstream: "keys" } }
          : {};
        for (const layer of [selection.knob_overrides ?? {}, knobs]) {
          for (const [module, set] of Object.entries(layer)) {
            overrides[module] = { ...overrides[module], ...(set as Record<string, string>) };
          }
        }
        const set = await commands.setSelection(
          dev.id,
          { ...selection, modules, knob_overrides: overrides },
          dev.draftVersion,
        );
        if (set.status === "error") throw new Error(set.error.kind);
        const committed = await commands.commit(dev.id, "smoke: dev #1");
        if (committed.status === "error") throw new Error(committed.error.kind);
      }
      const start = await actionButton("Start");
      openRunPanel();
      const started = Date.now();
      start.click();
      const url = await waitRunning(1);
      if (!url.startsWith("http://localhost:")) throw new Error(`gateway: "${url}"`);
      return `${Math.round((Date.now() - started) / 1000)} s, ${url}`;
    },
  ],
  [
    "the started instance is the current environment, its gateway's services bound",
    async () => {
      await waitCurrentRevision(1, 5000);
      const bound = (await commands.listServices()).map((s) => s.key);
      if (!bound.includes(UNITY_CATALOG)) throw new Error(`bound: ${bound.join(", ")}`);
      return bound.join(", ");
    },
  ],
  [
    "the Catalog view shows dev #1's Unity Catalog",
    async () => {
      await ensureCatalog(R1_CATALOG);
      await catalogViewWith(R1_CATALOG);
      return R1_CATALOG;
    },
  ],
  [
    "the query engine plans against dev #1's Unity Catalog",
    async () => {
      const one = await query("SELECT 1 AS one");
      if ("error" in one) throw one.error;
      // A table the catalog doesn't have: the engine asked it, and says so.
      const missing = await query(`SELECT * FROM ${R1_CATALOG}.smoke.missing`);
      if (!("error" in missing) || missing.error.error.kind !== "invalid") {
        throw new Error(`expected invalid, got ${JSON.stringify(missing)}`);
      }
      return missing.error.message.includes("not found") ? "unknown table refused" : "refused";
    },
  ],
  [
    "Logs follows dev #1's containers",
    async () => {
      await openPanelTab("Logs");
      await waitForContent('[data-testid="logs-lines"]', "|");
      const lines = document.querySelectorAll('[data-testid="logs-lines"] > div').length;
      await openPanelTab("Run");
      return `${lines} lines`;
    },
  ],
  [
    "dev #1's MLflow shows in Apps, a child webview on its own host over the view's area",
    async () => {
      if (!window.__LL_SMOKE_UIS__) return "skipped (LUMINESCENT_SMOKE_UIS unset)";
      const current = (await commands.currentEnvironment()).current;
      if (!current) throw new Error("no current instance");
      try {
        return await mlflowInApps(current.instanceId);
      } finally {
        await backToEditor();
      }
    },
  ],
  [
    "dev #1's MLflow API answers through the proxy, and the webview sees no URL or credential",
    async () => {
      if (!window.__LL_SMOKE_UIS__) return "skipped (LUMINESCENT_SMOKE_UIS unset)";
      const res = await hostFetch("mlflow")("/api/2.0/mlflow/experiments/search?max_results=1");
      const body = await res.text();
      if (!res.ok) throw new Error(`MLflow: ${res.status} ${body.slice(0, 200)}`);
      if (!JSON.parse(body).experiments) throw new Error(`MLflow: ${body.slice(0, 200)}`);
      // What the UI sees of the directory: a key and a placement, nothing else.
      const services = await commands.listServices();
      for (const s of services) {
        const fields = Object.keys(s).sort().join(",");
        if (fields !== "key,placement") throw new Error(`a service shows ${fields}`);
      }
      const seen = [
        JSON.stringify(services),
        JSON.stringify([...res.headers.entries()]),
        body,
      ].join("\n");
      // No base URL, and no token the app was given (LUMINESCENT_SERVICE_TOKENS).
      const leaks = [/:\/\/(localhost|127\.0\.0\.1|envoy)/, /olk_/, /bearer /i].filter((re) =>
        re.test(seen),
      );
      if (leaks.length > 0) throw new Error(`the webview saw ${leaks.join(", ")}`);
      return `${services.map((s) => `${s.key} (${s.placement})`).join(", ")}; no URL or token`;
    },
  ],
  [
    "dev #2 starts next to #1, on its own slot",
    async () => {
      const dev = await localDev();
      const selection = dev.selection as { modules: string[] };
      // A second revision: headwaters, or else a module dropped and back is no change,
      // so the lineage-less run adds the knob a revision must differ by.
      const next = window.__LL_SMOKE_LINEAGE__
        ? { ...selection, modules: [...new Set([...selection.modules, HEADWATERS])] }
        : {
            ...selection,
            knob_overrides: {
              ...(selection as { knob_overrides?: Record<string, Record<string, string>> })
                .knob_overrides,
              postgres: {
                ...(selection as { knob_overrides?: Record<string, Record<string, string>> })
                  .knob_overrides?.postgres,
                data: "volume",
              },
            },
          };
      const set = await commands.setSelection(dev.id, next, dev.draftVersion);
      if (set.status === "error") throw new Error(set.error.kind);
      const committed = await commands.commit(dev.id, "smoke: dev #2");
      if (committed.status === "error") throw new Error(`commit: ${committed.error.kind}`);
      (await actionButton("Start #2")).click();
      const url = await waitRunning(2);
      const first = document.querySelector('[data-testid="run-dev-r1-state"]')?.textContent;
      if (first !== "running") throw new Error(`#1 is ${first}`);
      await waitCurrentRevision(2);
      return url;
    },
  ],
  [
    "the Catalog view shows dev #2's catalog, and none of #1's",
    async () => {
      await ensureCatalog(R2_CATALOG);
      const text = await catalogViewWith(R2_CATALOG);
      if (text.includes(R1_CATALOG)) throw new Error(`${R1_CATALOG} shows under #2`);
      return R2_CATALOG;
    },
  ],
  [
    "the Lineage view reads dev #2's headwaters at <gateway>/lineage/",
    async () => {
      if (!window.__LL_SMOKE_LINEAGE__) return "skipped (LUMINESCENT_SMOKE_LINEAGE unset)";
      const headwaters = getHost()?.services.get(HEADWATERS);
      if (!headwaters) throw new Error("headwaters isn't bound");
      const now = new Date().toISOString();
      const event = {
        eventType: "COMPLETE",
        eventTime: now,
        producer: "https://github.com/open-lakehouse/luminescent-lakehouse/apps/desktop/smoke",
        schemaURL: "https://openlineage.io/spec/2-0-2/OpenLineage.json#/definitions/RunEvent",
        run: { runId: crypto.randomUUID() },
        job: { namespace: LINEAGE_NAMESPACE, name: "smoke_job" },
        inputs: [],
        outputs: [{ namespace: LINEAGE_NAMESPACE, name: LINEAGE_DATASET }],
      };
      const posted = await headwaters.fetch("/api/v1/lineage/batch", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify([event]),
      });
      if (!posted.ok) throw new Error(`posting lineage: ${posted.status} ${await posted.text()}`);
      // headwaters projects events into datasets on its own time: wait on its read API.
      const posted_at = Date.now();
      for (;;) {
        const listed = await headwaters.fetch(`${HEADWATERS_READ_SERVICE}/ListDatasets`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ namespace: LINEAGE_NAMESPACE }),
        });
        if (!listed.ok)
          throw new Error(`listing datasets: ${listed.status} ${await listed.text()}`);
        const { datasets = [] } = (await listed.json()) as {
          datasets?: { id?: { name?: string } }[];
        };
        if (datasets.some((d) => d.id?.name === LINEAGE_DATASET)) break;
        if (Date.now() - posted_at > 90_000) {
          throw new Error(`${LINEAGE_DATASET} isn't listed 90 s after posting it`);
        }
        await new Promise((r) => setTimeout(r, 1000));
      }
      const projected = Date.now() - posted_at;
      await openApp("Lineage");
      await waitFor('[data-testid="lineage-view"]');
      click('[data-testid="lineage-page-datasets"]');
      await waitForContent('[data-testid="lineage-view"]', LINEAGE_DATASET);
      showEditor();
      return `${LINEAGE_DATASET}, listed after ${projected} ms`;
    },
  ],
];

/**
 * The second launch, on the same state: the app reconciles with what still runs,
 * makes the last current instance current again, switches back to #1 with its data,
 * and stops both.
 */
const dockerResumeChecks: [string, () => Promise<unknown>][] = [
  [
    "the launch adopted both running revisions",
    async () => {
      const deadline = Date.now() + 60_000;
      for (;;) {
        const report = await commands.reconciled();
        if (report) {
          const adopted = report.adopted.map((i) => i.label);
          for (const want of ["local/dev #1", "local/dev #2"]) {
            if (!adopted.includes(want)) {
              throw new Error(
                `adopted: ${adopted.join(", ") || "none"}; stale: ${report.stale.map((i) => i.label).join(", ")}`,
              );
            }
          }
          return adopted.join(", ");
        }
        if (Date.now() > deadline) throw new Error("no reconcile within 60 s");
        await new Promise((r) => setTimeout(r, 250));
      }
    },
  ],
  [
    "the last current instance, dev #2, is current again",
    async () => {
      const current = await waitCurrentRevision(2, 20_000);
      return getHost()?.environment.key ?? current.id;
    },
  ],
  [
    "#1 in dev's revision switch: its Catalog app shows #1's catalog, and none of #2's",
    async () => {
      (await actionButton("#1")).click();
      await openApp("Catalog");
      await waitCurrentRevision(1);
      showEditor();
      const text = await catalogViewWith(R1_CATALOG);
      if (text.includes(R2_CATALOG)) throw new Error(`${R2_CATALOG} shows under #1`);
      return R1_CATALOG;
    },
  ],
  [
    "Stop all takes both revisions down",
    async () => {
      const stop = await actionButton("Stop all");
      openRunPanel();
      stop.click();
      const deadline = Date.now() + 180_000;
      while (envState() !== "stopped") {
        if (envState() === "failed") throw new Error(runAlert() ?? "the stop failed");
        if (Date.now() > deadline) throw new Error(`dev is ${envState()} after 180 s`);
        await new Promise((r) => setTimeout(r, 250));
      }
      const left = document.querySelectorAll('[data-testid^="run-dev-r"][data-testid$="-state"]');
      if (left.length > 0) throw new Error(`${left.length} revisions still listed`);
    },
  ],
];

/** What `just desktop-demo-seed` creates, for the views to show. */
const DEMO_CATALOG = "demo";
const DEMO_SCHEMA = "sales";
const DEMO_DATASET = "demo.sales.daily_revenue";

const DEMO_JOB = "build_daily_revenue";
/** The environment the Neon phase runs: Unity Catalog, its PDP and headwaters as Neon
 *  Functions. */
const NEON_ENV = "neon-demo";
/** The Cedar PDP, the release's `authz` function. */
const OLAI_PDP = "olai-pdp";

/** Open environment `name`'s tab through the ⌘K palette's Go to. */
async function openEnvironment(name: string) {
  window.dispatchEvent(new KeyboardEvent("keydown", { key: "k", metaKey: true, bubbles: true }));
  const deadline = Date.now() + TIMEOUT_MS;
  for (;;) {
    const item = [...document.querySelectorAll<HTMLElement>('[role="dialog"] *')].find(
      (el) => el.children.length === 0 && el.textContent?.trim() === `Go to ${name}`,
    );
    if (item) {
      item.click();
      break;
    }
    if (Date.now() > deadline) throw new Error(`no "Go to ${name}" in the palette`);
    await new Promise((r) => setTimeout(r, 50));
  }
  await waitForContent("body", name);
}

/**
 * The Neon phase (needs Docker for the gateway, and the Neon CLI signed in): an
 * environment whose Unity Catalog, its PDP and headwaters run as functions (from the
 * default release, deployed to the branch) points at branch
 * `branch` (its card's Neon target), starts there, and its tabs show the branch's
 * seeded data.
 */
function neonChecks(branch: string): [string, () => Promise<unknown>][] {
  return [
    [
      `${NEON_ENV} starts on Neon branch ${branch}, its functions bound`,
      async () => {
        const list = await commands.workspaces();
        const ws = list.status === "ok" ? list.data.find((w) => w.name === "local") : undefined;
        if (!ws) throw new Error("no local workspace");
        const snapshot = await commands.workspaceSnapshot(ws.id);
        let env =
          snapshot.status === "ok"
            ? snapshot.data.environments.find((e) => e.name === NEON_ENV)
            : undefined;
        if (!env) {
          const fn = { vendor: "neon-function", connection: { kind: "function" } };
          // The release's `unitycatalog` requires its `authz` (olai-pdp) as a function too;
          // going onto Neon pins the default release, whose manifest it plans from.
          const created = await commands.createEnvironment(ws.id, NEON_ENV, {
            modules: [UNITY_CATALOG_RS, HEADWATERS, OLAI_PDP],
            hosted: { [UNITY_CATALOG_RS]: fn, [HEADWATERS]: fn, [OLAI_PDP]: fn },
          });
          if (created.status === "error") throw new Error(stateErrorText(created.error));
          env = created.data;
        }
        if (env.head == null) {
          const committed = await commands.commit(env.id, null);
          if (committed.status === "error") throw new Error(stateErrorText(committed.error));
        }
        await closeSettings();
        await openEnvironment(NEON_ENV);
        // Pick the branch on its Configure tab, opened from the card's detail (unless it
        // already points there), then Start.
        // (It shows once the head revision's Neon needs are in, after the commit.)
        const picker = await (async () => {
          const until = Date.now() + TIMEOUT_MS;
          for (;;) {
            const found = neonSelector();
            if (found) return found;
            if (Date.now() > until) throw new Error(`no Neon detail in the card ("${cardText()}")`);
            await new Promise((r) => setTimeout(r, 100));
          }
        })();
        if (neonChoice() !== branch) {
          picker.click();
          await waitFor(`[data-testid="neon-target-${CSS.escape(branch)}"]`);
          click(`[data-testid="neon-target-${CSS.escape(branch)}"]`);
          click('[data-testid="neon-target-save"]');
          const until = Date.now() + TIMEOUT_MS;
          while (neonChoice() !== branch) {
            if (Date.now() > until) throw new Error(`the card's Neon is ${neonChoice()}`);
            await new Promise((r) => setTimeout(r, 100));
          }
        }
        (await actionButton("Start")).click();
        const deadline = Date.now() + 840_000;
        while (envState() !== "running") {
          if (envState() === "failed") throw new Error(runAlert() ?? "failed");
          if (Date.now() > deadline) throw new Error(`${NEON_ENV} is ${envState()}`);
          await new Promise((r) => setTimeout(r, 250));
        }
        // Running on the branch, its card names it.
        const named = Date.now() + TIMEOUT_MS;
        while (neonChoice() !== branch) {
          if (Date.now() > named) throw new Error(`card: ${cardText()}`);
          await new Promise((r) => setTimeout(r, 100));
        }
        await openApp("Catalog");
        const bound = await (async () => {
          const until = Date.now() + TIMEOUT_MS;
          for (;;) {
            const now = (await commands.listServices()).map((s) => `${s.key} (${s.placement})`);
            if (now.some((b) => b.startsWith(`${UNITY_CATALOG} (remote`))) return now;
            if (Date.now() > until) throw new Error(`bound: ${now.join(", ")}`);
            await new Promise((r) => setTimeout(r, 100));
          }
        })();
        return bound.join(", ");
      },
    ],
    [
      `${NEON_ENV}'s Catalog shows the branch's seeded catalog`,
      async () => {
        const started = Date.now();
        await waitForContent('[data-testid="catalog-view"]', DEMO_CATALOG);
        const uc = getHost()?.services.get(UNITY_CATALOG);
        if (!uc) throw new Error(`${UNITY_CATALOG} isn't bound`);
        const response = await uc.fetch(
          `${UC_API_ROOT}/tables?catalog_name=${DEMO_CATALOG}&schema_name=${DEMO_SCHEMA}`,
        );
        if (!response.ok) throw new Error(`listing tables: ${response.status}`);
        const { tables = [] } = (await response.json()) as { tables?: { name: string }[] };
        if (tables.length === 0) throw new Error(`no tables in ${DEMO_CATALOG}.${DEMO_SCHEMA}`);
        return `${Date.now() - started} ms; ${DEMO_CATALOG}.${DEMO_SCHEMA}: ${tables.map((t) => t.name).join(", ")}`;
      },
    ],
    [
      `${NEON_ENV}'s Lineage shows the branch's seeded datasets and jobs`,
      async () => {
        await openApp("Lineage");
        await waitFor('[data-testid="lineage-view"]');
        click('[data-testid="lineage-page-datasets"]');
        await waitForContent('[data-testid="lineage-view"]', DEMO_DATASET);
        click('[data-testid="lineage-page-jobs"]');
        await waitForContent('[data-testid="lineage-view"]', DEMO_JOB);
        showEditor();
        (await actionButton("Stop")).click();
        const deadline = Date.now() + 180_000;
        while (envState() !== "stopped") {
          if (Date.now() > deadline) throw new Error(`${NEON_ENV} is ${envState()} after 180 s`);
          await new Promise((r) => setTimeout(r, 250));
        }
        return `${DEMO_DATASET}, ${DEMO_JOB}`;
      },
    ],
  ];
}

/** A state error's text, for a check's failure. */
function stateErrorText(error: { kind: string; message?: string }): string {
  return error.message ?? error.kind;
}

export async function runSmoke(violations: string[]) {
  const passed: string[] = [];
  const failures: string[] = [];
  const neon = window.__LL_SMOKE_NEON__;
  const all = [
    ...checks,
    ...mcpAppChecks,
    ...(window.__LL_SMOKE_DOCKER__ === "resume" ? [] : probeChecks),
    ...(window.__LL_SMOKE_DOCKER__ === "start" ? dockerStartChecks : []),
    ...(window.__LL_SMOKE_DOCKER__ === "resume" ? dockerResumeChecks : []),
    ...(neon ? neonChecks(neon) : []),
  ];
  for (const [name, check] of all) {
    try {
      const detail = await check();
      passed.push(typeof detail === "string" ? `${name} (${detail})` : name);
    } catch (e) {
      failures.push(`${name}: ${e instanceof Error ? e.message : String(e)}`);
    }
  }
  if (violations.length === 0) passed.push("no CSP violations");
  else failures.push(...violations.map((v) => `CSP: ${v}`));
  await commands.smokeReport({ passed, failures });
}
