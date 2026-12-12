import { create } from "zustand";

/** Which explorer nodes are expanded (keys like `connId/db/schema/kind`). Nodes start collapsed. */
interface ExplorerUiState {
  expanded: Record<string, true>;
  toggle: (key: string) => void;
  setExpanded: (key: string, expanded: boolean) => void;
}

export const useExplorerUi = create<ExplorerUiState>((set) => ({
  expanded: {},
  toggle: (key) =>
    set((s) => {
      const expanded = { ...s.expanded };
      if (expanded[key]) delete expanded[key];
      else expanded[key] = true;
      return { expanded };
    }),
  setExpanded: (key, on) =>
    set((s) => {
      if (!!s.expanded[key] === on) return {};
      const expanded = { ...s.expanded };
      if (on) expanded[key] = true;
      else delete expanded[key];
      return { expanded };
    }),
}));
