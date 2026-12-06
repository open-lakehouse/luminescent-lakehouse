import { afterEach, describe, expect, test } from "bun:test";
import { createFakeHost } from "@open-lakehouse/host/testing";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { Providers } from "../app";
import { createFakeShellHost } from "../host/fake-host";
import { DoctorView, doctorRows } from "./DoctorView";
import { DAEMON_DOWN_REPORT, READY_REPORT } from "./fixtures";
import type { DoctorReport } from "./shell-host";

afterEach(cleanup);

function renderDoctor({ doctor }: { doctor: () => Promise<DoctorReport> }) {
  const shell = createFakeShellHost({ doctor });
  return render(
    <Providers host={createFakeHost({ kind: "desktop" })} shell={shell}>
      <DoctorView />
    </Providers>,
  );
}

describe("doctorRows", () => {
  test("a ready machine is all ok, the optional CLIs only warnings", () => {
    const rows = doctorRows(READY_REPORT);
    expect(rows.map((r) => [r.id, r.level])).toEqual([
      ["docker", "ok"],
      ["compose", "ok"],
      ["daemon", "ok"],
      ["neon", "warn"],
      ["databricks", "warn"],
      ["kubectl", "warn"],
      ["helm", "warn"],
      ["kind", "warn"],
    ]);
    expect(rows[2]?.status).toBe("OrbStack 28.5.2");
  });

  test("a profile that can't refresh says how to sign in again", () => {
    const rows = doctorRows({
      ...READY_REPORT,
      databricks: { status: "found", path: "/opt/homebrew/bin/databricks", version: "1.26.0" },
      databricksProblems: [
        { instance: "i1", profile: "work", message: "run `databricks auth login -p work`" },
      ],
    });
    expect(rows.find((r) => r.id === "databricks")?.level).toBe("ok");
    const problem = rows.find((r) => r.id === "databricks-i1");
    expect(problem?.level).toBe("error");
    expect(problem?.hint).toContain("databricks auth login -p work");
  });

  test("the Kubernetes tools show their versions when found", () => {
    const rows = doctorRows({
      ...READY_REPORT,
      kubectl: { status: "found", path: "/opt/homebrew/bin/kubectl", version: "1.37.3" },
      helm: { status: "broken", path: "/opt/homebrew/bin/helm", message: "no answer within 10s" },
      kind: { status: "found", path: "/opt/homebrew/bin/kind", version: "0.33.0" },
    });
    const row = (id: string) => rows.find((r) => r.id === id);
    expect([row("kubectl")?.level, row("kubectl")?.status]).toEqual(["ok", "1.37.3"]);
    expect([row("helm")?.level, row("helm")?.detail]).toEqual(["error", "no answer within 10s"]);
    expect(row("kind")?.status).toBe("0.33.0");
  });

  test("a Databricks CLI says whether it deploys bundles", () => {
    const databricks = {
      status: "found",
      path: "/opt/homebrew/bin/databricks",
      version: "1.28.0",
    } as const;
    const supported = doctorRows({
      ...READY_REPORT,
      databricks,
      databricksBundles: { status: "supported" },
    }).find((r) => r.id === "databricks-bundles");
    expect(supported?.level).toBe("ok");
    const legacy = doctorRows({
      ...READY_REPORT,
      databricks,
      databricksBundles: {
        status: "unsupported",
        message: "`databricks bundle` isn't there (Error: No such command 'bundle'.)",
      },
    }).find((r) => r.id === "databricks-bundles");
    expect(legacy?.level).toBe("warn");
    expect(legacy?.detail).toContain("No such command 'bundle'");
    expect(legacy?.hint).toContain("legacy Python databricks-cli");
    expect(doctorRows(READY_REPORT).some((r) => r.id === "databricks-bundles")).toBe(false);
  });

  test("a stopped daemon says what to do", () => {
    const daemon = doctorRows(DAEMON_DOWN_REPORT)[2];
    expect(daemon?.level).toBe("error");
    expect(daemon?.hint).toContain("Start Docker Desktop");
  });
});

describe("DoctorView", () => {
  test("shows the report", async () => {
    renderDoctor({ doctor: async () => READY_REPORT });
    expect(await screen.findByText("Local environments can run")).toBeDefined();
    expect(screen.getByTestId("doctor-docker").textContent).toContain("29.5.2");
    expect(screen.getByTestId("doctor-path").textContent).toContain("/opt/homebrew/bin");
    expect(screen.getByTestId("doctor-kubectl").textContent).toContain("not found");
  });

  test("not ready when the daemon is down, and checks again on demand", async () => {
    let calls = 0;
    renderDoctor({
      doctor: async () => (++calls === 1 ? DAEMON_DOWN_REPORT : READY_REPORT),
    });
    expect(await screen.findByText("Local environments can't run yet")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: /Check again/ }));
    expect(await screen.findByText("Local environments can run")).toBeDefined();
    expect(calls).toBe(2);
  });

  test("a failing doctor is an alert, not a crash", async () => {
    renderDoctor({
      doctor: async () => {
        throw new Error("spawn failed");
      },
    });
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("spawn failed"));
  });
});
