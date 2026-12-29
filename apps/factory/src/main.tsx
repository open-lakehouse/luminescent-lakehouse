// The control room as a standalone app. The host is registered before the UI
// renders, so the factory client resolves its binding.

import { registerHost } from "@open-lakehouse/host";
import { HostProvider } from "@open-lakehouse/host/react";
import { ThemeProvider, Toaster, TooltipProvider } from "@open-lakehouse/ui-kit";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { createWebHost, fakeFetch, serverFetch } from "./web-host";
import "./globals.css";

const host = createWebHost(
  import.meta.env.MODE === "fake"
    ? await fakeFetch()
    : serverFetch(import.meta.env.VITE_FACTORY_API),
);
registerHost(host);

const queryClient = new QueryClient({
  defaultOptions: { queries: { retry: 1, refetchOnWindowFocus: false } },
});

const root = document.getElementById("root");
if (!root) throw new Error("missing #root");
createRoot(root).render(
  <StrictMode>
    <ThemeProvider>
      <TooltipProvider>
        <QueryClientProvider client={queryClient}>
          <HostProvider host={host}>
            <App />
          </HostProvider>
        </QueryClientProvider>
      </TooltipProvider>
      <Toaster />
    </ThemeProvider>
  </StrictMode>,
);
