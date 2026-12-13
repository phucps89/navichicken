import { create } from "zustand";
import type { ConnectionView_Serialize, Group_Serialize } from "@/ipc/bindings";

/** What the connection form edits: a saved connection, or a new one (optionally in a group). */
export type FormTarget = { mode: "edit"; connection: ConnectionView_Serialize } | { mode: "new"; groupId: string | null };

export type TreeDialog =
  | { kind: "new-group"; parentId: string | null }
  | { kind: "rename-group"; group: Group_Serialize }
  | { kind: "delete-group"; group: Group_Serialize }
  | { kind: "delete-connection"; connection: ConnectionView_Serialize };

interface ConnectionsUiState {
  filter: string;
  /** Group ids the user collapsed (groups start expanded). */
  collapsed: Record<string, true>;
  form: FormTarget | null;
  dialog: TreeDialog | null;
  setFilter: (filter: string) => void;
  toggle: (groupId: string) => void;
  openForm: (form: FormTarget | null) => void;
  show: (dialog: TreeDialog | null) => void;
}

export const useConnectionsUi = create<ConnectionsUiState>((set) => ({
  filter: "",
  collapsed: {},
  form: null,
  dialog: null,
  setFilter: (filter) => set({ filter }),
  toggle: (groupId) =>
    set((s) => {
      const collapsed = { ...s.collapsed };
      if (collapsed[groupId]) delete collapsed[groupId];
      else collapsed[groupId] = true;
      return { collapsed };
    }),
  openForm: (form) => set({ form }),
  show: (dialog) => set({ dialog }),
}));
