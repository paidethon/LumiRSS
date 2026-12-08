import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

function resolveManualChunk(id: string): string | undefined {
  const normalized = id.replace(/\\/g, "/");
  if (
    normalized.includes("/src/vendor/foliate-js/") ||
    normalized.includes("/src/lib/foliate-bridge.")
  ) {
    return "foliate";
  }
  if (!normalized.includes("/node_modules/")) {
    return undefined;
  }
  if (
    normalized.includes("/node_modules/react/") ||
    normalized.includes("/node_modules/react-dom/") ||
    normalized.includes("/node_modules/scheduler/")
  ) {
    return "vendor-react";
  }
  if (
    normalized.includes("/node_modules/@tanstack/") ||
    normalized.includes("/node_modules/zustand/")
  ) {
    return "vendor-state";
  }
  if (
    normalized.includes("/node_modules/@base-ui/") ||
    normalized.includes("/node_modules/@floating-ui/")
  ) {
    return "vendor-ui";
  }
  if (normalized.includes("/node_modules/dompurify/")) {
    return "vendor-sanitize";
  }
  if (normalized.includes("/node_modules/@tauri-apps/")) {
    return "vendor-tauri";
  }
  return "vendor-misc";
}

export default defineConfig({
  plugins: [react()],
  build: {
    chunkSizeWarningLimit: 500,
    rollupOptions: {
      output: {
        manualChunks: resolveManualChunk,
      },
    },
  },
  server: {
    port: 5173,
    proxy: {
      "/api": {
        target: "http://127.0.0.1:8080",
        changeOrigin: false,
      },
    },
  },
  test: {
    environment: "jsdom",
    globals: true,
  },
});
