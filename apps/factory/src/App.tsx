// The standalone app's pages, routed by the query string so a link from
// anywhere (workgraph-mcp's `--control-room-url`, a tool result) opens one:
//
//   ?plan=<root>              the plan in the control room (the default page)
//   ?plan=<root>&run=<ref>    one run
//   ?view=inbox               the inbox
//   ?view=new                 submitting a task

import { FactoryControlRoom, Inbox, RunView, SubmitTask } from "@open-lakehouse/factory-ui";
import { Button, cn } from "@open-lakehouse/ui-kit";
import { useEffect, useState } from "react";

export type Route =
  | { page: "plans"; plan?: string }
  | { page: "run"; plan: string; run: string }
  | { page: "inbox" }
  | { page: "new" };

export function parseRoute(search: string): Route {
  const q = new URLSearchParams(search);
  const plan = q.get("plan") ?? undefined;
  const run = q.get("run");
  if (plan && run) return { page: "run", plan, run };
  if (q.get("view") === "inbox") return { page: "inbox" };
  if (q.get("view") === "new") return { page: "new" };
  return { page: "plans", plan };
}

export function routeSearch(route: Route): string {
  const q = new URLSearchParams();
  if (route.page === "inbox" || route.page === "new") q.set("view", route.page);
  if ((route.page === "plans" || route.page === "run") && route.plan) q.set("plan", route.plan);
  if (route.page === "run") q.set("run", route.run);
  const s = q.toString();
  return s ? `?${s}` : window.location.pathname;
}

function useRoute(): [Route, (r: Route) => void] {
  const [route, setRoute] = useState(() => parseRoute(window.location.search));
  useEffect(() => {
    const onPop = () => setRoute(parseRoute(window.location.search));
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);
  const go = (r: Route) => {
    window.history.pushState(null, "", routeSearch(r));
    setRoute(r);
  };
  return [route, go];
}

const TABS = [
  { page: "plans", label: "Plans" },
  { page: "inbox", label: "Inbox" },
  { page: "new", label: "New task" },
] as const;

export function App() {
  const [route, go] = useRoute();
  const openPlan = (plan: string) => go({ page: "plans", plan });
  const openRun = (plan: string, run: string) => go({ page: "run", plan, run });
  const current = route.page === "run" ? "plans" : route.page;
  return (
    <div className="flex h-full min-h-0 flex-col">
      <nav className="flex items-center gap-1 border-b px-2 py-1" aria-label="Pages">
        {TABS.map((t) => (
          <Button
            key={t.page}
            size="xs"
            variant="ghost"
            aria-current={current === t.page ? "page" : undefined}
            className={cn(current === t.page && "bg-accent")}
            onClick={() => go({ page: t.page })}
          >
            {t.label}
          </Button>
        ))}
      </nav>
      <main className="min-h-0 flex-1">
        {route.page === "plans" ? (
          // A new plan restarts the control room on it.
          <FactoryControlRoom key={route.plan ?? ""} initialRoot={route.plan} onOpenRun={openRun} />
        ) : null}
        {route.page === "run" ? (
          <RunView
            root={route.plan}
            run={route.run}
            onOpenNode={(root) => openPlan(root)}
            onOpenInbox={() => go({ page: "inbox" })}
          />
        ) : null}
        {route.page === "inbox" ? (
          <Inbox onOpenRun={openRun} onOpenNode={(root) => openPlan(root)} />
        ) : null}
        {route.page === "new" ? (
          <SubmitTask onSubmitted={(root) => openPlan(root)} onOpenPlan={openPlan} />
        ) : null}
      </main>
    </div>
  );
}
