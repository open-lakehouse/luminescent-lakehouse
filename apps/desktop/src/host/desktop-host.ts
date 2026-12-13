// The desktop's hosts: the `LakehouseHost` every service UI binds through
// (`@open-lakehouse/host`), and the `ShellHost` with the shell's own commands.
// This directory is the only place that imports `@tauri-apps/api`; the UI
// under src/shell and src/integrations only sees these interfaces, so it runs
// on fakes in tests.

import type {
  EnvironmentRef,
  EnvironmentScope,
  LakehouseHost,
  ServiceBinding,
  ServiceDirectory,
} from "@open-lakehouse/host";
import { Channel, convertFileSrc } from "@tauri-apps/api/core";
import { AgentFailure, runFailure, type SessionMessage, type ShellHost } from "../shell/shell-host";
import {
  type AgentError,
  type CurrentEnvironment,
  commands,
  events,
  type HostError,
  type LogMessage,
  type ServiceWindowClosed,
} from "./bindings";
import { createNativePlanner } from "./native-planner";
import { hostQueryRunner } from "./query";
import { serviceFetch } from "./service-fetch";
import {
  createStateWorkspaceStore,
  listenStateChanged,
  stateErrorMessage,
  subscribeWith,
} from "./workspace-store";

function unwrapRun<T>(
  result: { status: "ok"; data: T } | { status: "error"; error: HostError },
): T {
  if (result.status === "error") throw runFailure(result.error);
  return result.data;
}

function unwrapAgent<T>(
  result: { status: "ok"; data: T } | { status: "error"; error: AgentError },
): T {
  if (result.status === "error") throw new AgentFailure(result.error);
  return result.data;
}

/** Ids for log streams, so a stop names its stream. */
let nextLogStream = 1;

function unwrapString<T>(
  result: { status: "ok"; data: T } | { status: "error"; error: string },
): T {
  if (result.status === "error") throw new Error(result.error);
  return result.data;
}

function unwrap<T>(result: { status: "ok"; data: T } | { status: "error"; error: HostError }): T {
  if (result.status === "error") throw new Error(stateErrorMessage(result.error));
  return result.data;
}

/** The services Rust binds now (without their URLs), re-read when the current
 *  environment changes. */
function serviceDirectory(): ServiceDirectory & { refresh(): Promise<void> } {
  let bindings = new Map<string, ServiceBinding>();
  return {
    get: (moduleId) => bindings.get(moduleId),
    list: () => [...bindings.keys()],
    async refresh() {
      const services = await commands.listServices();
      bindings = new Map(
        services.map((s) => [s.key, { fetch: serviceFetch(s.key), placement: s.placement }]),
      );
    },
  };
}

/** The id is the instance's. */
export function toRef(current: CurrentEnvironment | null): EnvironmentRef | null {
  if (!current) return null;
  return {
    id: current.instanceId,
    name: current.environment,
    workspace: current.workspace,
    revision: current.revision,
  };
}

/**
 * The current environment: the running instance started (or chosen) last, from
 * `environment-changed`. The services are rebound before subscribers hear of it, so
 * the views that remount on the new key find their bindings.
 */
async function liveEnvironment(directory: { refresh(): Promise<void> }): Promise<EnvironmentScope> {
  // The key comes from Rust (`CurrentEnvironment::key`), here and in every event.
  const initial = await commands.currentEnvironment();
  let current = toRef(initial.current ?? null);
  let key = initial.key;
  const listeners = new Set<() => void>();
  await events.environmentChanged.listen(async (event) => {
    await directory.refresh();
    current = toRef(event.payload.current ?? null);
    key = event.payload.key;
    for (const l of [...listeners]) l();
  });
  return {
    current: () => current,
    get key() {
      return key;
    },
    subscribe(onChange) {
      listeners.add(onChange);
      return () => listeners.delete(onChange);
    },
  };
}

export interface DesktopHosts {
  lakehouse: LakehouseHost;
  shell: ShellHost;
}

export async function createDesktopHosts(): Promise<DesktopHosts> {
  const services = serviceDirectory();
  await services.refresh();
  return {
    lakehouse: {
      kind: "desktop",
      environment: await liveEnvironment(services),
      services,
    },
    shell: {
      async doctor() {
        return unwrapRun(await commands.doctor());
      },
      planner: createNativePlanner(),
      // `mcp-app://localhost/sandbox.html` (`http://mcp-app.localhost/…` on Windows),
      // served by src-tauri/src/mcp_app.rs.
      mcpAppSandboxUrl: () => convertFileSrc("sandbox.html", "mcp-app"),
      agent: {
        status: async (instance, agent) => unwrapAgent(await commands.agentStatus(instance, agent)),
        create: async (instance, agent, title) =>
          unwrapAgent(await commands.sessionCreate(instance, agent, title ?? null)),
        subscribe: async (instance, sessionId, onMessage) => {
          let stopped = false;
          // Rust sends what it serializes; the generated type names the other side's.
          const channel = new Channel<SessionMessage>();
          channel.onmessage = (message) => {
            if (!stopped) onMessage(message);
          };
          unwrapAgent(
            await commands.sessionSubscribe(
              instance,
              sessionId,
              channel as unknown as Parameters<typeof commands.sessionSubscribe>[2],
            ),
          );
          return () => {
            stopped = true;
            void commands.sessionUnsubscribe(sessionId);
          };
        },
        send: async (instance, sessionId, text) =>
          unwrapAgent(await commands.sessionSend(instance, sessionId, text)),
        interrupt: async (instance, sessionId) => {
          unwrapAgent(await commands.sessionInterrupt(instance, sessionId));
        },
      },
      openExternal: async (url) => {
        unwrapString(await commands.openExternal(url));
      },
      workspaces: {
        location: async () => unwrap(await commands.stateLocation()),
        list: async () => unwrap(await commands.workspaces()),
        create: async (name, firstEnv) =>
          unwrap(await commands.createWorkspace(name, false, firstEnv)),
        store: (id, options) =>
          createStateWorkspaceStore(id, commands, listenStateChanged, options),
        subscribe: (onChange) => subscribeWith(listenStateChanged, onChange),
        environments: async (id) =>
          unwrap(await commands.workspaceSnapshot(id)).environments.map(({ id, name, head }) => ({
            id,
            name,
            head,
          })),
        pickDirectory: (title) => commands.pickDirectory(title),
        import: async (dir, workspace) => unwrap(await commands.import(dir, workspace, null)),
        exportWorkspace: async (id, parent) => unwrap(await commands.exportWorkspace(id, parent)),
        exportRevision: async (environment, revision, parent) =>
          unwrap(await commands.exportRevision(environment, revision, parent)),
      },
      run: {
        workspace: async (id) => unwrapRun(await commands.workspaceRun(id)),
        start: async (environment) => unwrapRun(await commands.start(environment)),
        neonNeeds: async (environment) => unwrapRun(await commands.neonNeeds(environment)),
        stop: async (environment) => {
          unwrapRun(await commands.stopEnvironment(environment));
        },
        stopInstance: async (instance) => {
          unwrapRun(await commands.stopInstance(instance));
        },
        use: async (instance) => {
          unwrapRun(await commands.useInstance(instance));
        },
        subscribe: (onChange) =>
          subscribeWith(
            (cb) => events.instanceChanged.listen((e) => cb(e.payload.change)),
            onChange,
          ),
        logs: (instance, { tail, follow }, onMessage) => {
          const id = nextLogStream++;
          let stopped = false;
          const channel = new Channel<LogMessage>();
          channel.onmessage = (message) => {
            if (!stopped) onMessage(message);
          };
          void commands.logs(id, instance, tail, follow, channel).then((result) => {
            if (result.status === "error")
              onMessage({ kind: "error", message: runFailure(result.error).message });
          });
          return () => {
            stopped = true;
            void commands.logsStop(id);
          };
        },
        serviceUis: async (instance) => unwrapRun(await commands.windowedUis(instance)),
        connectAgent: async (instance) => unwrapRun(await commands.connectAgent(instance)),
        openServiceWindow: async (instance, module) => {
          unwrapRun(await commands.openServiceWindow(instance, module));
        },
        embedsSupported: () => commands.serviceEmbedsSupported(),
        embedServiceUi: async (instance, module, bounds) => {
          unwrapRun(await commands.embedServiceUi(instance, module, bounds));
        },
        serviceWindowOpen: (instance, module) => commands.serviceWindow(instance, module),
        onServiceWindowClosed: (listener) =>
          subscribeWith<ServiceWindowClosed>(
            (cb) => events.serviceWindowClosed.listen((e) => cb(e.payload)),
            ({ instance, module }) => listener(instance, module),
          ),
        reconciled: () => commands.reconciled(),
        onReconciled: (onDone) =>
          subscribeWith((cb) => events.reconciled.listen(() => cb()), onDone),
        settings: () => commands.settingsGet(),
        setQuit: async (quit) => unwrapString(await commands.settingsSetQuit(quit)),
        setOneAtATime: async (workspace, on) =>
          unwrapString(await commands.settingsSetOneAtATime(workspace, on)),
      },
      neon: {
        branches: async (workspace, project) =>
          unwrapRun(await commands.neonBranches(workspace, project ?? null)),
        projects: async () => unwrapRun(await commands.neonProjects()),
        setTarget: async (environment, target) =>
          unwrapString(await commands.neonTargetSet(environment, target)),
        release: async (environment) => unwrap(await commands.draftRelease(environment)),
        setRelease: async (environment, version) =>
          unwrap(await commands.setRelease(environment, version)).release,
        createBranch: async (workspace, name, options) =>
          unwrapRun(
            await commands.createNeonBranch(
              workspace,
              options?.project ?? null,
              name,
              options?.ttlHours ?? null,
            ),
          ),
        deleteBranch: async (workspace, branch) =>
          unwrapRun(await commands.deleteNeonBranch(workspace, branch)),
        resetBranch: async (workspace, branch) => {
          unwrapRun(await commands.resetNeonBranch(workspace, branch));
        },
      },
      models: {
        get: async (environment) => unwrap(await commands.models(environment)),
        set: async (environment, choice) => unwrap(await commands.setModels(environment, choice)),
        neonGateway: async (environment) =>
          unwrapRun(await commands.modelsNeonGateway(environment)),
        profiles: async () => unwrapRun(await commands.databricksProfiles()),
        missingSecrets: async (environment) =>
          unwrapRun(await commands.missingSecrets(environment)),
      },
      workgraphAgents: {
        get: async (environment) => unwrapRun(await commands.agentsGet(environment)),
        enable: async (environment, roles) =>
          unwrapRun(await commands.agentsEnable(environment, roles)),
        disable: async (environment) => unwrapRun(await commands.agentsDisable(environment)),
        rotate: async (environment, role) =>
          unwrapRun(await commands.agentsRotate(environment, role)),
        setKey: async (environment, role, value) =>
          unwrapRun(await commands.agentsSetKey(environment, role, value)),
      },
      vars: {
        get: async (environment, instance) => unwrap(await commands.vars(environment, instance)),
        set: async (target, key, input) => unwrap(await commands.setVars(target, [[key, input]])),
        unset: async (target, key) => {
          unwrap(await commands.unsetVars(target, [key]));
        },
        effective: async (instance) => unwrapRun(await commands.effectiveView(instance)),
      },
      query: {
        runner: (instance) => hostQueryRunner(instance),
      },
    },
  };
}
