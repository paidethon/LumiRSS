import type { LumiTransport } from "@lumi/contracts";
import { HttpTransport } from "./http";
import { TauriIpcTransport } from "./tauri";

export { HttpTransport } from "./http";
export { TauriIpcTransport } from "./tauri";

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function createDefaultTransport(): LumiTransport {
  return isTauriRuntime() ? new TauriIpcTransport() : new HttpTransport();
}
