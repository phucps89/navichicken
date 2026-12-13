import { Channel } from "@tauri-apps/api/core";
import { useCallback, useRef, useState } from "react";
import { commands, type RunEvent_Serialize, type RunMode, type StatementResults_Serialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";
import { IDLE, type Message, resultIds, type RunState, summarize, totalMs } from "./runModel";

/**
 * Runs scripts on an editor session and keeps what the result panel shows.
 * Statements appear as they finish; the outcome then replaces them. One run
 * at a time; `cancel` stops it.
 *
 * When the safety gate asks (`needs_confirmation`), its items are shown for
 * confirming; `confirm` runs the same script with the same mode again with
 * the token (the token is bound to both), `dismissConfirm` drops the token.
 * The token belongs to the session that asked: when the tab's session changes
 * (the connection closed, the database switched) the confirmation is dropped
 * with a message instead of running anywhere else.
 */
export function useRunner(sessionId: string | null, afterRun: () => void) {
  const [state, setState] = useState<RunState>(IDLE);
  const running = useRef(false);
  const held = useRef<string[]>([]);
  /** The run the shown confirmation is for: its session, script, mode and token. */
  const [awaiting, setAwaiting] = useState<{ sessionId: string; script: string; mode: RunMode; token: string } | null>(
    null,
  );
  const [seenSession, setSeenSession] = useState(sessionId);
  if (sessionId !== seenSession) {
    setSeenSession(sessionId);
    if (awaiting) {
      setAwaiting(null);
      setState({ ...IDLE, messages: [{ kind: "confirm_expired" }] });
    }
  }

  const execute = useCallback(
    async (script: string, mode: RunMode, token: string | null) => {
      if (!sessionId || running.current) return;
      running.current = true;
      setAwaiting(null);
      // The previous results are replaced: let the backend drop their buffers.
      for (const id of held.current) call(commands.releaseResult(id)).catch(() => undefined);
      held.current = [];
      setState({ ...IDLE, running: true });

      const finished: StatementResults_Serialize[] = [];
      const channel = new Channel<RunEvent_Serialize>();
      channel.onmessage = (event) => {
        if (event.kind !== "statement_finished") return;
        finished.push({ index: event.index, results: event.results });
        const partial = summarize(finished);
        held.current = resultIds(partial.results);
        setState((s) => ({ ...s, ...partial }));
      };

      try {
        const outcome = await call(commands.runScript(sessionId, script, mode, token, channel));
        switch (outcome.kind) {
          case "completed": {
            const { results, messages } = summarize(outcome.statements);
            const warnings: Message[] = outcome.warnings.map((error) => ({ kind: "warning", error }));
            const done: Message = {
              kind: "done",
              statements: outcome.statements.length,
              ms: totalMs(outcome.statements),
              inTransaction: outcome.in_transaction,
            };
            held.current = resultIds(results);
            setState({ running: false, results, messages: [...warnings, ...messages, done], confirm: null });
            break;
          }
          case "needs_confirmation":
            setAwaiting({ sessionId, script, mode, token: outcome.token });
            setState({ ...IDLE, confirm: outcome.items });
            break;
          case "blocked":
            setState({
              ...IDLE,
              messages: [{ kind: "blocked", statement: outcome.statement_index + 1, code: outcome.code }],
            });
            break;
        }
      } catch (error) {
        // Refused before running (e.g. a statement that must run alone), or
        // the session failed: keep whatever finished, then the error.
        const partial = summarize(finished);
        setState({
          running: false,
          results: partial.results,
          messages: [...partial.messages, { kind: "error", statement: null, error, ms: null }],
          confirm: null,
        });
      } finally {
        running.current = false;
        afterRun();
      }
    },
    [sessionId, afterRun],
  );

  /** Cancels the running statement; `false` when nothing runs. */
  const cancel = useCallback((): boolean => {
    if (!running.current || !sessionId) return false;
    call(commands.cancelQuery(sessionId)).catch((error: unknown) =>
      setState((s) => ({ ...s, messages: [...s.messages, { kind: "error", statement: null, error, ms: null }] })),
    );
    return true;
  }, [sessionId]);

  const run = useCallback((script: string, mode: RunMode) => execute(script, mode, null), [execute]);

  /** Runs what the shown confirmation asked about, with its token, on the session that asked. */
  const confirm = useCallback(() => {
    if (!awaiting) return;
    if (awaiting.sessionId !== sessionId) {
      setAwaiting(null);
      setState({ ...IDLE, messages: [{ kind: "confirm_expired" }] });
      return;
    }
    void execute(awaiting.script, awaiting.mode, awaiting.token);
  }, [awaiting, sessionId, execute]);

  /** Drops the confirmation and its token; nothing runs. */
  const dismissConfirm = useCallback(() => {
    setAwaiting(null);
    setState({ ...IDLE, messages: [{ kind: "confirm_cancelled" }] });
  }, []);

  return { state, run, cancel, confirm, dismissConfirm };
}
