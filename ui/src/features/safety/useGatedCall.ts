import { useCallback, useLayoutEffect, useRef } from "react";
import { create } from "zustand";
import type { ConnectionView_Serialize, GatedOutcome_Serialize, IpcError_Serialize } from "@/ipc/bindings";
import type { ConfirmConnection, ConfirmItem } from "./ConfirmDialog";

/** What `GatedCallHost` shows for a gated call: a confirmation to answer, or why it was blocked. */
export type GatedDialog =
  | { id: number; kind: "confirm"; connection: ConfirmConnection; items: ConfirmItem[]; answer: (ok: boolean) => void }
  | { id: number; kind: "blocked"; connection: ConfirmConnection; error: IpcError_Serialize };

/** The dialogs of gated calls waiting to be shown, oldest first (`GatedCallHost` shows the first). */
export const useGatedDialogs = create<{ queue: GatedDialog[] }>(() => ({ queue: [] }));

let nextId = 0;

function push(dialog: GatedDialog) {
  useGatedDialogs.setState((s) => ({ queue: [...s.queue, dialog] }));
}

/** Removes dialog `id` (it was answered or dismissed). */
export function dismissGatedDialog(id: number) {
  useGatedDialogs.setState((s) => ({ queue: s.queue.filter((d) => d.id !== id) }));
}

/** Shows `items` and waits for the user: `true` once they confirm, `false` if they cancel. */
function askConfirmation(connection: ConfirmConnection, items: ConfirmItem[]): Promise<boolean> {
  return new Promise((resolve) => {
    const id = ++nextId;
    push({
      id,
      kind: "confirm",
      connection,
      items,
      answer: (ok) => {
        dismissGatedDialog(id);
        resolve(ok);
      },
    });
  });
}

/** [`useGatedCall`] for code outside a component: runs `run` on `connection` through the gate. */
export async function gatedCall<T>(
  connection: ConnectionView_Serialize,
  run: (token: string | null) => Promise<GatedOutcome_Serialize<T>>,
): Promise<T | null> {
  const shown: ConfirmConnection = { name: connection.config.name, environment: connection.config.environment };
  let outcome = await run(null);
  for (;;) {
    switch (outcome.kind) {
      case "done":
        return outcome.value;
      case "blocked":
        push({ id: ++nextId, kind: "blocked", connection: shown, error: { code: outcome.code, params: {}, detail: null } });
        return null;
      case "needs_confirmation":
        if (!(await askConfirmation(shown, outcome.items))) return null;
        outcome = await run(outcome.token);
    }
  }
}

/**
 * Runs a typed (Redis / MongoDB) operation through the safety gate. The
 * returned function calls `run(null, ...args)`; then by the outcome:
 * - `done`: resolves with its value;
 * - `needs_confirmation`: shows `ConfirmDialog` (each item's preview, and a
 *   field for its `type_name` that must be typed back exactly). Confirmed,
 *   `run(token, ...args)` is sent again; if the gate asks again (the
 *   operation changed, the token was refused), the dialog shows the new
 *   items and waits for another click: nothing runs without one. Cancelled:
 *   resolves `null`, nothing more is sent;
 * - `blocked`: shows `errors.<code>` (through the usual error text) and
 *   resolves `null`.
 * An error thrown by `run` rejects. Dialogs are shown by `GatedCallHost`.
 */
export function useGatedCall<T, A extends unknown[] = []>(
  run: (token: string | null, ...args: A) => Promise<GatedOutcome_Serialize<T>>,
  connection: ConnectionView_Serialize,
): (...args: A) => Promise<T | null> {
  const latest = useRef({ run, connection });
  useLayoutEffect(() => {
    latest.current = { run, connection };
  });
  return useCallback((...args: A) => {
    const { run, connection } = latest.current;
    return gatedCall(connection, (token) => run(token, ...args));
  }, []);
}
