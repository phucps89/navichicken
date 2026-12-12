import { create } from "zustand";
import type { ConnectionStatus_Serialize, ConnectionStatusView_Serialize, IpcError_Serialize } from "@/ipc/bindings";

/** Link state of an open connection (changes come from `connection-status` events). */
export type LinkState = "connected" | "reconnecting" | "down";

export interface OpenConnectionInfo {
  view: ConnectionStatusView_Serialize;
  link: LinkState;
  /** Why the SSH tunnel gave up, when `link` is `down`. */
  downError: IpcError_Serialize | null;
}

/** A failed "Open" from the tree: shown in a dialog. */
export interface OpenFailure {
  name: string;
  error: unknown;
}

interface SessionsState {
  open: Record<string, OpenConnectionInfo>;
  opening: Record<string, true>;
  /** The connection the status bar shows (the one opened last). */
  active: string | null;
  failure: OpenFailure | null;
  setOpening: (id: string, opening: boolean) => void;
  opened: (view: ConnectionStatusView_Serialize) => void;
  closed: (id: string) => void;
  applyStatus: (event: ConnectionStatus_Serialize) => void;
  setFailure: (failure: OpenFailure | null) => void;
  /** Forgets everything (the profile changed: its connections were closed). */
  reset: () => void;
}

function without<T>(map: Record<string, T>, id: string): Record<string, T> {
  const next = { ...map };
  delete next[id];
  return next;
}

export const useSessions = create<SessionsState>((set) => ({
  open: {},
  opening: {},
  active: null,
  failure: null,
  setOpening: (id, opening) =>
    set((s) => ({ opening: opening ? { ...s.opening, [id]: true } : without(s.opening, id) })),
  opened: (view) =>
    set((s) => ({
      open: { ...s.open, [view.conn_id]: { view, link: "connected", downError: null } },
      active: view.conn_id,
    })),
  closed: (id) =>
    set((s) => {
      const open = without(s.open, id);
      const active = s.active === id ? (Object.keys(open).at(-1) ?? null) : s.active;
      return { open, active };
    }),
  applyStatus: ({ conn_id, status }) =>
    set((s) => {
      if (status.state === "closed") {
        const open = without(s.open, conn_id);
        return { open, active: s.active === conn_id ? (Object.keys(open).at(-1) ?? null) : s.active };
      }
      const current = s.open[conn_id];
      if (!current) return {};
      const info: OpenConnectionInfo =
        status.state === "down"
          ? { ...current, link: "down", downError: status.error }
          : { ...current, link: status.state, downError: null };
      return { open: { ...s.open, [conn_id]: info } };
    }),
  setFailure: (failure) => set({ failure }),
  reset: () => set({ open: {}, opening: {}, active: null, failure: null }),
}));
