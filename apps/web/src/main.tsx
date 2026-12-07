import React from "react";
import ReactDOM from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { App } from "./App";
import { createDefaultTransport } from "./transport";
import "./styles.css";

function cleanupLegacyServiceWorkers(): void {
  try {
    if (
      typeof window === "undefined" ||
      typeof navigator === "undefined" ||
      !("serviceWorker" in navigator)
    ) {
      return;
    }
    const sw = navigator.serviceWorker;
    if (!sw || typeof sw.getRegistrations !== "function") {
      return;
    }
    void sw
      .getRegistrations()
      .then(async (registrations) => {
        if (!Array.isArray(registrations) || registrations.length === 0) {
          return;
        }
        const hadActive =
          Boolean(sw.controller) ||
          registrations.some((registration) => Boolean(registration.active));
        await Promise.all(
          registrations.map((registration) => registration.unregister().catch(() => false)),
        );
        if (hadActive && "caches" in window && typeof window.caches?.keys === "function") {
          const cacheKeys = await window.caches.keys();
          await Promise.all(cacheKeys.map((key) => window.caches.delete(key).catch(() => false)));
        }
      })
      .catch(() => undefined);
  } catch {
    // Ignore restricted/sandboxed environments (jsdom, SSR, opaque origins).
  }
}

cleanupLegacyServiceWorkers();

const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      retry: 1,
      staleTime: 5_000,
    },
  },
});

const transport = createDefaultTransport();

const rootElement = document.getElementById("root");
if (rootElement) {
  ReactDOM.createRoot(rootElement).render(
    <React.StrictMode>
      <QueryClientProvider client={queryClient}>
        <App transport={transport} />
      </QueryClientProvider>
    </React.StrictMode>,
  );
}
