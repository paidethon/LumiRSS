import { create } from "zustand";

export type StreamFilter = "all" | "unread" | "starred" | "later" | "library";
export type ThemeScheme = "stone-light" | "paper-ink" | "stone-dark";

interface UiState {
  filter: StreamFilter;
  selectedSubscriptionId: string | null;
  selectedDocId: string | null;
  sentenceFocusMode: boolean;
  activeSentenceIndex: number;
  theme: ThemeScheme;
  einkMode: boolean;
  setFilter: (filter: StreamFilter) => void;
  setSelectedSubscriptionId: (id: string | null) => void;
  selectDocument: (id: string | null) => void;
  setSentenceFocusMode: (enabled: boolean) => void;
  setActiveSentenceIndex: (index: number) => void;
  setTheme: (theme: ThemeScheme) => void;
  setEinkMode: (enabled: boolean) => void;
}

function applyDomTheme(theme: ThemeScheme, eink: boolean): void {
  if (typeof document === "undefined") return;
  document.documentElement.setAttribute("data-theme", theme);
  document.documentElement.setAttribute("data-eink", eink ? "true" : "false");
}

export const useUiStore = create<UiState>((set) => ({
  filter: "all",
  selectedSubscriptionId: null,
  selectedDocId: null,
  sentenceFocusMode: false,
  activeSentenceIndex: 0,
  theme: "stone-light",
  einkMode: false,
  setFilter: (filter) => set({ filter }),
  setSelectedSubscriptionId: (selectedSubscriptionId) => set({ selectedSubscriptionId }),
  // Opening an article NEVER auto-marks it read; only updates UI selection & resets sentence cursor.
  selectDocument: (selectedDocId) => set({ selectedDocId, activeSentenceIndex: 0 }),
  setSentenceFocusMode: (sentenceFocusMode) => set({ sentenceFocusMode, activeSentenceIndex: 0 }),
  setActiveSentenceIndex: (activeSentenceIndex) => set({ activeSentenceIndex }),
  setTheme: (theme) =>
    set((s) => {
      applyDomTheme(theme, s.einkMode);
      return { theme };
    }),
  setEinkMode: (einkMode) =>
    set((s) => {
      applyDomTheme(s.theme, einkMode);
      return { einkMode };
    }),
}));
