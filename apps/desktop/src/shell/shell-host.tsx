// The shell's own seam, next to `@open-lakehouse/host`'s: what the shell UI
// needs from the desktop beyond what service UIs get. The desktop provides it
// from src/host; tests provide a fake.

import type { Planner, WorkspaceStore } from "@open-lakehouse/env-editor";
import type { QueryRunner } from "@open-lakehouse/query-runner";
import { createContext, type ReactNode, useContext } from "react";
import type {
  AgentConnect_Serialize as AgentConnect,
  AgentError,
  AgentStatus_Serialize as AgentStatus,
  AgentsApplied_Serialize as AgentsApplied,
  AgentsView_Serialize as AgentsView,
  DatabricksProfile_Serialize as DatabricksProfile,
  DoctorReport,
  EffectiveView_Serialize as EffectiveView,
  EmbedBounds,
  HostError,
  Imported_Serialize as Imported,
  InstanceChange,
  InstanceStatus_Serialize as InstanceStatus,
  LogMessage,
  ModelsApplied_Serialize as ModelsApplied,
  ModelsChoice,
  ModelsInfo_Serialize as ModelsInfo,
  NeonBranch_Serialize as NeonBranch,
  NeonBranches_Serialize as NeonBranches,
  NeonGateway_Serialize as NeonGateway,
  NeonNeeds,
  NeonProject,
  NeonTarget_Serialize as NeonTarget,
  QuitPolicy,
  ReconcileReport,
  ReleaseInfo,
  SecretNeeds_Serialize as SecretNeeds,
  SendAck,
  ServiceUi,
  SessionInfo_Serialize as SessionInfo,
  SessionMessage_Serialize as SessionMessage,
  Settings_Serialize as Settings,
  VarInput,
  VarsView_Serialize as VarsView,
  VarTarget,
  WorkspaceInfo,
  WorkspaceRun_Serialize as WorkspaceRun,
} from "../host/bindings";

export type {
  AgentConnect_Serialize as AgentConnect,
  AgentError,
  AgentIdentity_Serialize as AgentIdentity,
  AgentStatus_Serialize as AgentStatus,
  AgentsApplied_Serialize as AgentsApplied,
  AgentsView_Serialize as AgentsView,
  BoundBranch,
  BranchChoice,
  CatalogRole_Serialize as CatalogRole,
  ChatMessage_Serialize as ChatMessage,
  ChatPart_Serialize as ChatPart,
  Daemon,
  DaemonFlavour,
  DatabricksProfile_Serialize as DatabricksProfile,
  DoctorReport,
  EffectiveEntry_Serialize as EffectiveEntry,
  EffectiveView_Serialize as EffectiveView,
  EmbedBounds,
  EnvironmentRun_Serialize as EnvironmentRun,
  GatewayModel,
  GatewayProblem_Serialize as GatewayProblem,
  Imported_Serialize as Imported,
  InstanceChange,
  InstanceLabel,
  InstanceStatus_Serialize as InstanceStatus,
  LayerRef,
  LogEntry,
  LogMessage,
  ModelsApplied_Serialize as ModelsApplied,
  ModelsChoice,
  ModelsInfo_Serialize as ModelsInfo,
  NeonBranch_Serialize as NeonBranch,
  NeonBranches_Serialize as NeonBranches,
  NeonGateway_Serialize as NeonGateway,
  NeonNeeds,
  NeonProject,
  NeonTarget_Serialize as NeonTarget,
  ProjectSource,
  QuitPolicy,
  ReconcileReport,
  ReleaseInfo,
  RoleCatalog_Serialize as RoleCatalog,
  RoutesApplied_Serialize as RoutesApplied,
  RouteView_Serialize as RouteView,
  SecretNeed_Serialize as SecretNeed,
  SecretNeeds_Serialize as SecretNeeds,
  SendAck,
  ServiceRow_Serialize as ServiceRow,
  ServiceUi,
  SessionInfo_Serialize as SessionInfo,
  SessionMessage_Serialize as SessionMessage,
  Settings_Serialize as Settings,
  Support,
  Tool,
  VarEntry,
  VarInput,
  VarsView_Serialize as VarsView,
  VarTarget,
  WorkspaceInfo,
  WorkspaceRun_Serialize as WorkspaceRun,
} from "../host/bindings";

/** A failed start or stop: what to show, and what `docker compose` printed. */
export class RunFailure extends Error {
  readonly output?: string;
  constructor(message: string, output?: string) {
    super(message);
    this.name = "RunFailure";
    this.output = output;
  }
}

/** What to show for a host operation's `error` (olai-stack-host's `HostError`). */
export function hostErrorMessage(error: HostError): string {
  switch (error.kind) {
    case "noRevision":
      return `${error.env} has no revision yet: commit one (History in the editor), then start it.`;
    case "unavailable":
      return error.tool === "docker"
        ? `Docker isn't available: ${error.message} (see Doctor).`
        : `${error.message} (see Doctor).`;
    case "notSignedIn":
      return `${error.message} (see Doctor).`;
    case "noNeon":
      return "The Neon CLI isn't installed (see Doctor).";
    case "noProject":
      return `Workspace ${error.workspace} has no Neon project: pick one in Configure → Neon.`;
    case "portsBusy":
      return `Host ports are in use: ${error.ports.join(", ")}.`;
    case "neon":
      return `Neon: ${error.message}`;
    case "needsBranch":
      return `${error.env} runs on Neon (${error.needs}): pick a branch to start it.`;
    case "databricks":
      return `Databricks: ${error.message}`;
    // The app doesn't bind kube contexts yet: `trestle up --kube-context` does.
    case "needsKubeContext":
      return `${error.env} runs on Kubernetes: start it with \`trestle up --kube-context <context>\`.`;
    case "toolchain":
      return `Kubernetes tools: ${error.problems.join("; ")} (see Doctor).`;
    case "kubernetes":
      return `Kubernetes: ${error.message}`;
    case "missingSecrets":
      return `Required secrets are not set: ${error.names.join(", ")}. Set them as variables, or in the environment the app starts from.`;
    case "noChanges":
      return `Nothing to commit: the draft is the same as revision #${error.head}.`;
    case "notFound":
    case "duplicate":
    case "invalid":
    case "conflict":
    case "compose":
    case "secret":
    case "release":
    case "deploy":
    case "store":
    case "other":
      return error.message;
  }
}

/** A failed host operation as a [`RunFailure`]: with what `docker compose` printed. */
export function runFailure(error: HostError): RunFailure {
  return new RunFailure(
    hostErrorMessage(error),
    error.kind === "compose" ? error.output : undefined,
  );
}

/** Running environments: trestle's instances, shared with `trestle up` / `down`. */
export interface RunHost {
  workspace(id: string): Promise<WorkspaceRun>;
  /**
   * Start the environment's head revision; resolves once it is healthy. On its Neon
   * target, if it has one (`NeonHost.setTarget`), as `trestle up --neon-branch` binds it.
   */
  start(environment: string): Promise<InstanceStatus>;
  /** What the head revision needs of a Neon branch: whether Start asks for one. */
  neonNeeds(environment: string): Promise<NeonNeeds>;
  /** Stop every instance of the environment. */
  stop(environment: string): Promise<void>;
  /** Stop one instance (one of two revisions side by side). */
  stopInstance(instance: string): Promise<void>;
  /** Make a running instance the current environment: the views reach its services. */
  use(instance: string): Promise<void>;
  /**
   * Stream the instance's logs: the last `tail` lines per service, then (with
   * `follow`) new ones. Returns a function that stops the stream.
   */
  logs(
    instance: string,
    options: { tail: number | null; follow: boolean },
    onMessage: (message: LogMessage) => void,
  ): () => void;
  /** The instance's UIs with a session of their own (MLflow, Jaeger, …): shown in its
   *  tab, or in a window of their own. */
  serviceUis(instance: string): Promise<ServiceUi[]>;
  /** How an agent on the laptop (Claude Code, Codex) reaches the instance's MLflow AI
   *  Gateway: the MLflow tab's snippet (`null` without MLflow). It holds no token. */
  connectAgent(instance: string): Promise<AgentConnect | null>;
  /** Open (or focus) one of them in its own window, on the instance's own host name;
   *  its embed, if any, closes. */
  openServiceWindow(instance: string, module: string): Promise<void>;
  /** Whether they can show inside the main window (not on Linux); else they open in
   *  their own window. */
  embedsSupported(): Promise<boolean>;
  /** Show one of them inside the main window over `bounds` (the tab's area, in CSS
   *  pixels), or hide it (`null`); its window, if open, closes. */
  embedServiceUi(instance: string, module: string, bounds: EmbedBounds | null): Promise<void>;
  /** Whether one of them is open in its own window (the user can close it). */
  serviceWindowOpen(instance: string, module: string): Promise<boolean>;
  /** One of their windows closed: by hand, for its embed, or as its instance stopped.
   *  Returns an unsubscribe. */
  onServiceWindowClosed(listener: (instance: string, module: string) => void): () => void;
  /** A container of any instance changed (Docker's events). Returns an unsubscribe. */
  subscribe(onChange: (change: InstanceChange) => void): () => void;
  /** What the launch's reconcile found; `null` until it ran. */
  reconciled(): Promise<ReconcileReport | null>;
  /** The launch's reconcile finished. Returns an unsubscribe. */
  onReconciled(onDone: () => void): () => void;
  /** The app's settings: the quit policy and the one-at-a-time workspaces. */
  settings(): Promise<Settings>;
  setQuit(quit: QuitPolicy): Promise<Settings>;
  setOneAtATime(workspace: string, on: boolean): Promise<Settings>;
}

/** The workspace's Neon project (`trestle ws set-neon`, else the default): the
 *  branches an environment can run on. */
export interface NeonHost {
  /** A project's branches: the workspace's, or `project`. */
  branches(workspace: string, project?: string | null): Promise<NeonBranches>;
  /** Every project of the organizations the Neon CLI is signed in to. */
  projects(): Promise<NeonProject[]>;
  /** Where an environment runs on Neon (`null`: nowhere yet): what Start binds. */
  setTarget(environment: string, target: NeonTarget | null): Promise<Settings>;
  /** Make a branch now (in `project`, else the workspace's, from its parent), owned
   *  by trestle and expiring after `ttlHours` (else 7 days). */
  createBranch(
    workspace: string,
    name: string,
    options?: { project?: string | null; ttlHours?: number | null },
  ): Promise<NeonBranch>;
  /** Delete a branch trestle created, once nothing runs on it. */
  deleteBranch(workspace: string, branch: string): Promise<NeonBranch>;
  /** Reset a branch trestle created to its parent's data. */
  resetBranch(workspace: string, branch: string): Promise<void>;
  /** The release an environment's draft plans its Neon Functions from (`null`: it
   *  runs nothing on Neon yet). */
  release(environment: string): Promise<ReleaseInfo | null>;
  /** Pin another release, once its manifest is fetched (else nothing changes). */
  setRelease(environment: string, version: string): Promise<ReleaseInfo | null>;
}

/** Where an environment's models come from (docs/ai-gateway.md): provider keys, a
 *  Databricks CLI profile, or the Neon AI Gateway of its branch. */
export interface ModelsHost {
  get(environment: string): Promise<ModelsInfo>;
  /** Choose: its variables, and the `upstream` knob, committed when the draft is the
   *  head apart from it (else `needsCommit`). The Neon AI Gateway needs a branch. */
  set(environment: string, choice: ModelsChoice): Promise<ModelsApplied>;
  /** The AI Gateway of the environment's branch: its problems (plan, credits, region),
   *  and the models it serves (listed with a credential revoked again at once). */
  neonGateway(environment: string): Promise<NeonGateway>;
  /** The Databricks CLI's profiles. */
  profiles(): Promise<DatabricksProfile[]>;
  /** The head revision's declared secrets that nothing sets: Start fails without the
   *  `required` ones. */
  missingSecrets(environment: string): Promise<SecretNeeds>;
}

/** An environment's agents on the work graph (shell-core's `workgraph_agents`): one
 *  egress route per role of its branch's `workgraph` function, each with the key of a
 *  service account made for the environment. No call returns a key: keys go from the
 *  branch (or a paste) straight to the keychain. */
export interface WorkgraphAgentsHost {
  /** The draft's egress routes, the agents, and the roles the branch's function grants. */
  get(environment: string): Promise<AgentsView>;
  /** An agent per role in `roles`: account, key, route; a role left out loses its. */
  enable(environment: string, roles: string[]): Promise<AgentsApplied>;
  /** No agents: routes out, keys revoked and forgotten. */
  disable(environment: string): Promise<AgentsApplied>;
  /** A new key for `role`, handed to the running instances; the old one revoked. */
  rotate(environment: string, role: string): Promise<AgentsApplied>;
  /** `role`'s key set to `value` (a service account's `olk_` key), never shown again. */
  setKey(environment: string, role: string, value: string): Promise<AgentsApplied>;
}

/** An environment's variables (shell-core's `vars`), as `trestle var set` sets them: the
 *  workspace's, the environment's, the draft's (the next revision's), this machine's own,
 *  an instance's overrides. A secret's value goes to the keychain only; the var sets, and
 *  what `get` shows, hold its `keychain:<key>` reference. */
export interface VarsHost {
  /** The environment's var sets, and `instance`'s overrides. */
  get(environment: string, instance: string | null): Promise<VarsView>;
  /** Set `key` in `target`; resolves to where it went (a secret on a team's environment
   *  stays on this machine). */
  set(target: VarTarget, key: string, input: VarInput): Promise<VarTarget>;
  unset(target: VarTarget, key: string): Promise<void>;
  /** The instance's effective environment from the host, secrets masked: what it
   *  launches with, each variable's layer and the layers it shadows. */
  effective(instance: string): Promise<EffectiveView>;
}

/** The workspaces in trestle's shared state (what `trestle ws list` shows). */
export interface WorkspacesHost {
  /** Where the state lives, to show (`…/trestle/state.db`). */
  location(): Promise<string>;
  list(): Promise<WorkspaceInfo[]>;
  /** A new workspace, with one environment on the baseline selection. */
  create(name: string, firstEnv: string): Promise<WorkspaceInfo>;
  /**
   * The editor's store for workspace `id`. The editor shows a store's errors only
   * while loading, so a failed write is also reported to `onWriteError`, with a
   * `reload` (what a draft edited elsewhere needs).
   */
  store(
    id: string,
    options?: { onWriteError?: (error: Error, reload: () => void) => void },
  ): WorkspaceStore;
  /** The workspace's environments with their head revisions (store ids), for export. */
  environments(id: string): Promise<{ id: string; name: string; head: number | null }[]>;
  /** Ask for a directory with the native picker; `null` when cancelled. */
  pickDirectory(title: string): Promise<string | null>;
  /**
   * Import a directory: a workspace directory (`trestle-workspace.toml`) as a new
   * workspace, an environment directory (`env.toml`) as a new environment of `workspace`.
   */
  import(dir: string, workspace: string | null): Promise<Imported>;
  /** Export the head revisions to `<parent>/<workspace>`; resolves to that path. */
  exportWorkspace(id: string, parent: string): Promise<string>;
  /** Export a revision to `<parent>/<environment>-r<number>`; resolves to that path. */
  exportRevision(environment: string, revision: number, parent: string): Promise<string>;
  /** Any change to the state, from the app or the CLI. Returns an unsubscribe. */
  subscribe(onChange: () => void): () => void;
}

/** A failed agent command: what to show, and Omnigent's reason (`noAgent`, `noHost`, …). */
export class AgentFailure extends Error {
  constructor(readonly error: AgentError) {
    super(agentErrorMessage(error));
    this.name = "AgentFailure";
  }
}

export function agentErrorMessage(error: AgentError): string {
  switch (error.kind) {
    case "noOmnigent":
      return "The environment doesn't run Omnigent.";
    case "noAgent":
      return `The ${error.name} agent isn't installed on the environment's Omnigent.`;
    case "noHost":
      return "No Omnigent host is online to run the agent.";
    case "api":
      return `Omnigent answered ${error.status}: ${error.message}`;
    case "failed":
      return error.message;
  }
}

/** Agent sessions on an instance's Omnigent (the session commands): the Agent app's
 *  `lakehouse` agent, or any session the factory started. Failures reject with an
 *  {@link AgentFailure}. */
export interface AgentHost {
  /** Whether the agent named `agent` can run: Omnigent answers, the agent is installed, a
   *  host is online. */
  status(instance: string, agent: string): Promise<AgentStatus>;
  /** A new session of the agent named `agent`. */
  create(instance: string, agent: string, title?: string | null): Promise<SessionInfo>;
  /** Follow a session: a snapshot, then what changes. Resolves, once the stream is open,
   *  to an unsubscribe; subscribe before sending, as the stream has no replay. */
  subscribe(
    instance: string,
    sessionId: string,
    onMessage: (message: SessionMessage) => void,
  ): Promise<() => void>;
  send(instance: string, sessionId: string, text: string): Promise<SendAck>;
  interrupt(instance: string, sessionId: string): Promise<void>;
}

/** SQL in the host's query engine, against an instance's Unity Catalog. */
export interface QueryHost {
  /** A runner against `instance`'s Unity Catalog, or the current environment's when
   *  `null`. */
  runner(instance: string | null): QueryRunner;
}

export interface ShellHost {
  /** Probe Docker, Compose, the daemon and the Neon and Databricks CLIs. */
  doctor(): Promise<DoctorReport>;
  /** The environment editor's planner. */
  planner: Planner;
  workspaces: WorkspacesHost;
  run: RunHost;
  neon: NeonHost;
  models: ModelsHost;
  workgraphAgents: WorkgraphAgentsHost;
  vars: VarsHost;
  query: QueryHost;
  /** The MCP Apps sandbox proxy page, on an origin of its own: an MCP App's View
   *  runs inside it, never in the shell's origin (docs/desktop.md, "MCP App sandbox"). */
  mcpAppSandboxUrl(): string;
  agent: AgentHost;
  /** Open a web link (`http`/`https` only) in the system's browser: an MCP App's link. */
  openExternal(url: string): Promise<void>;
}

const ShellHostContext = createContext<ShellHost | null>(null);

export function ShellHostProvider({ host, children }: { host: ShellHost; children: ReactNode }) {
  return <ShellHostContext.Provider value={host}>{children}</ShellHostContext.Provider>;
}

export function useShellHost(): ShellHost {
  const host = useContext(ShellHostContext);
  if (!host) throw new Error("useShellHost must be used within a <ShellHostProvider>");
  return host;
}

/** Whether a local environment could run (the Neon CLI is optional). */
export function isReady(report: DoctorReport): boolean {
  return (
    report.docker.status === "found" &&
    report.compose.status === "found" &&
    report.daemon.status === "up"
  );
}
