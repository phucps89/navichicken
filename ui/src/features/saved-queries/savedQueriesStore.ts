import { create } from "zustand";
import type { SavedQuery_Serialize } from "@/ipc/bindings";

/** The dialog opened from a saved query's context menu. */
export type SavedQueryDialog =
  | { kind: "rename"; query: SavedQuery_Serialize }
  | { kind: "delete"; query: SavedQuery_Serialize };

interface SavedQueriesUiState {
  dialog: SavedQueryDialog | null;
  show: (dialog: SavedQueryDialog | null) => void;
}

export const useSavedQueriesUi = create<SavedQueriesUiState>((set) => ({
  dialog: null,
  show: (dialog) => set({ dialog }),
}));
