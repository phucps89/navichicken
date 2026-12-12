import { useCallback, useEffect, useState } from "react";
import { commands, type SessionStateView_Serialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";

const NO_STATE: SessionStateView_Serialize = { in_transaction: false, manual_tx: false, database: null };

function closeQuietly(id: string) {
  // Closing a session the backend already dropped (connection closed) is fine.
  call(commands.closeEditorSession(id)).catch(() => undefined);
}

/** A value that belongs to one session target (or session id); stale ones are ignored. */
interface Owned<T> {
  owner: string;
  value: T;
}

function owned<T>(o: Owned<T> | null, owner: string | null): T | null {
  return o !== null && owner !== null && o.owner === owner ? o.value : null;
}

/**
 * The editor session of one tab: opened while its connection is open (on
 * `database`), closed when the tab closes, the connection closes or the
 * database changes. Also tracks the session's transaction state.
 */
export function useEditorSession(connId: string | null, database: string | null, connectionOpen: boolean) {
  /** What the session is opened for; a change opens a new session. */
  const target = connId && connectionOpen ? `${connId}\u0000${database ?? ""}` : null;
  const [opened, setOpened] = useState<Owned<string> | null>(null);
  const [openError, setOpenError] = useState<Owned<unknown> | null>(null);
  const [txState, setTxState] = useState<Owned<SessionStateView_Serialize> | null>(null);
  const [actionError, setActionError] = useState<Owned<unknown> | null>(null);

  const sessionId = owned(opened, target);

  useEffect(() => {
    if (!target || !connId) return;
    let current = true;
    let id: string | null = null;
    call(commands.openEditorSession(connId, database))
      .then(async (newId) => {
        if (!current) return closeQuietly(newId);
        id = newId;
        setOpened({ owner: target, value: newId });
        setTxState({ owner: newId, value: await call(commands.sessionState(newId)) });
      })
      .catch((error: unknown) => {
        if (current) setOpenError({ owner: target, value: error });
      });
    return () => {
      current = false;
      if (id) closeQuietly(id);
    };
  }, [target, connId, database]);

  /** Re-reads the transaction state (after a run, a commit, a rollback). */
  const refresh = useCallback(async () => {
    if (!sessionId) return;
    try {
      setTxState({ owner: sessionId, value: await call(commands.sessionState(sessionId)) });
    } catch (error) {
      setActionError({ owner: sessionId, value: error });
    }
  }, [sessionId]);

  /** Runs a transaction command, then re-reads the state; errors are shown in the bar. */
  const txAction = useCallback(
    async (action: (id: string) => Promise<unknown>) => {
      if (!sessionId) return;
      setActionError(null);
      try {
        await action(sessionId);
      } catch (error) {
        setActionError({ owner: sessionId, value: error });
      }
      await refresh();
    },
    [sessionId, refresh],
  );

  return {
    sessionId,
    error: owned(openError, target) ?? owned(actionError, sessionId),
    state: owned(txState, sessionId) ?? NO_STATE,
    refresh,
    setManual: (on: boolean) => txAction((id) => call(commands.setManualTransaction(id, on))),
    commit: () => txAction((id) => call(commands.commit(id))),
    rollback: () => txAction((id) => call(commands.rollback(id))),
  };
}
