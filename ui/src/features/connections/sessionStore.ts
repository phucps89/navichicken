import { create } from "zustand";
import type { ConnectionStatus_Serialize, ConnectionStatusView_Serialize, IpcError_Serialize } from "@/ipc/bindings";

/** Link state of an open connection (changes come from `connection-status` events). */
export type LinkState = "connected" | "reconnecting" | "down";

export interface OpenConnectionInfo {
  view: ConnectionStatusView_Serialize;
  link: LinkState;
  /** Why the SSH tunnel gave up, when `link` is `down`. */
  downError: IpcError_Serialize | null;
  /**
   * Differs every time the connection is opened. Server-side state (result
   * ids, pages) belongs to one opening: queries key on it so a reopened
   * connection never shows rows of the previous one.
   */
  generation: number;
}

let nextGeneration = 0;

/** A failed "Open" from the tree: shown in a dialog. */
export interface OpenFailure {
  name: string;
  error: unknown;
}

/** An open connection whose SSH tunnel gave up: shown in a dialog. */
export interface LostConnection {
  connId: string;
  error: IpcError_Serialize;
}

interface SessionsState {
  open: Record<string, OpenConnectionInfo>;
  opening: Record<string, true>;
  /** The connection the status bar shows (the one opened last). */
  active: string | null;
  failure: OpenFailure | null;
  lost: LostConnection | null;
  /**
   * Connections the app closed for a reason the user should hear until they
   * open it again: `settings_changed`, its environment or read-only flag was
   * saved while it was open (the backend closed it to apply them).
   */
  closedBecause: Record<string, "settings_changed">;
  setOpening: (id: string, opening: boolean) => void;
  opened: (view: ConnectionStatusView_Serialize) => void;
  closed: (id: string) => void;
  /** Closed by the backend because its safety settings were saved while it was open. */
  closedForSettings: (id: string) => void;
  applyStatus: (event: ConnectionStatus_Serialize) => void;
  setFailure: (failure: OpenFailure | null) => void;
  setLost: (lost: LostConnection | null) => void;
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
  lost: null,
  closedBecause: {},
  setOpening: (id, opening) =>
    set((s) => ({ opening: opening ? { ...s.opening, [id]: true } : without(s.opening, id) })),
  opened: (view) =>
    set((s) => {
      // "Open" on a connection that is already up returns it unchanged; one
      // whose tunnel was down is reopened on the server.
      const current = s.open[view.conn_id];
      const generation = current && current.link !== "down" ? current.generation : ++nextGeneration;
      return {
        open: { ...s.open, [view.conn_id]: { view, link: "connected", downError: null, generation } },
        active: view.conn_id,
        closedBecause: without(s.closedBecause, view.conn_id),
      };
    }),
  closed: (id) =>
    set((s) => {
      const open = without(s.open, id);
      const active = s.active === id ? (Object.keys(open).at(-1) ?? null) : s.active;
      return { open, active, closedBecause: without(s.closedBecause, id) };
    }),
  closedForSettings: (id) =>
    set((s) => {
      const open = without(s.open, id);
      const active = s.active === id ? (Object.keys(open).at(-1) ?? null) : s.active;
      return { open, active, closedBecause: { ...s.closedBecause, [id]: "settings_changed" } };
    }),
  applyStatus: ({ conn_id, status }) =>
    set((s) => {
      if (status.state === "closed") {
        const open = without(s.open, conn_id);
        return { open, active: s.active === conn_id ? (Object.keys(open).at(-1) ?? null) : s.active };
      }
      const current = s.open[conn_id];
      if (!current) return {};
      if (status.state === "down") {
        return {
          open: { ...s.open, [conn_id]: { ...current, link: "down", downError: status.error } },
          lost: { connId: conn_id, error: status.error },
        };
      }
      return { open: { ...s.open, [conn_id]: { ...current, link: status.state, downError: null } } };
    }),
  setFailure: (failure) => set({ failure }),
  setLost: (lost) => set({ lost }),
  reset: () => set({ open: {}, opening: {}, active: null, failure: null, lost: null, closedBecause: {} }),
}));
