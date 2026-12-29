// The standalone app's host: one environment, and a `factory` binding that is
// factory-server's Connect API, on this page's origin by default (the Vite
// dev server proxies it) or at `VITE_FACTORY_API`. `vite --mode fake` binds
// factory-client's in-memory fake instead.

import type { LakehouseHost, ServiceBinding } from "@open-lakehouse/host";

type Fetch = typeof globalThis.fetch;

/** factory-server's API at `apiBase`; request paths are relative to the service root. */
export function serverFetch(apiBase = ""): Fetch {
  return ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = input instanceof Request ? input.url : String(input);
    const target = /^https?:/.test(url) ? url : `${apiBase}${url}`;
    return globalThis.fetch(input instanceof Request ? new Request(target, input) : target, init);
  }) as Fetch;
}

/** The in-memory fake on the demo plan, with an inbox item of every kind. It
 * takes writes and starts over on reload. */
export async function fakeFetch(): Promise<Fetch> {
  const { createFakeFactoryFetch, seedInbox } = await import(
    "@open-lakehouse/factory-client/testing"
  );
  const { fake, fetch } = createFakeFactoryFetch({ seed: "demo" });
  for (const root of [...fake.graphs.keys()]) seedInbox(fake, root);
  return ((input: RequestInfo | URL, init?: RequestInit) =>
    fetch(
      input instanceof Request
        ? new Request(input, init)
        : new Request(new URL(input, globalThis.location.origin), init),
    )) as Fetch;
}

export function createWebHost(fetch: Fetch): LakehouseHost {
  const factory: ServiceBinding = { fetch, placement: "local" };
  const env = { id: "local", name: "local" };
  return {
    kind: "web",
    environment: { current: () => env, key: env.id, subscribe: () => () => {} },
    services: {
      get: (key) => (key === "factory" ? factory : undefined),
      list: () => ["factory"],
    },
  };
}
