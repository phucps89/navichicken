import { useCallback, useRef, useState } from "react";
import { commands, type IpcValue } from "@/ipc/bindings";
import { call } from "@/ipc/client";

/** Rows fetched per `fetch_page` call when the grid scrolls into rows it does not have. */
export const BLOCK_ROWS = 500;

/**
 * The rows of a buffered result, loaded block by block (500 rows) as the
 * grid scrolls to them. The first page arrives with the result itself.
 */
export function useResultRows(resultId: string, total: number, firstPage: IpcValue[][]) {
  const [blocks, setBlocks] = useState<ReadonlyMap<number, IpcValue[][]>>(() => new Map([[0, firstPage]]));
  const [error, setError] = useState<unknown>(null);
  // Blocks held or being fetched (in step with `blocks`, without waiting for a render).
  const loaded = useRef(new Set<number>([0]));
  const inFlight = useRef(new Set<number>());
  // Bumped by `reset`: blocks requested before it (old order) are dropped.
  const generation = useRef(0);
  // The rows the grid last asked for (what it shows): reloaded after a reset.
  const visible = useRef<[number, number] | null>(null);

  const row = useCallback(
    (index: number): IpcValue[] | undefined => blocks.get(Math.floor(index / BLOCK_ROWS))?.[index % BLOCK_ROWS],
    [blocks],
  );

  const load = useCallback(
    (start: number, end: number) => {
      const last = Math.min(end, total - 1);
      for (let b = Math.floor(Math.max(0, start) / BLOCK_ROWS); b <= Math.floor(last / BLOCK_ROWS); b++) {
        if (loaded.current.has(b) || inFlight.current.has(b)) continue;
        inFlight.current.add(b);
        const gen = generation.current;
        call(commands.fetchPage(resultId, b * BLOCK_ROWS, BLOCK_ROWS))
          .then((rows) => {
            if (gen !== generation.current) return;
            loaded.current.add(b);
            setBlocks((m) => new Map(m).set(b, rows));
          })
          .catch(setError)
          .finally(() => {
            if (gen === generation.current) inFlight.current.delete(b);
          });
      }
    },
    [resultId, total],
  );

  const requestRows = useCallback(
    (start: number, end: number) => {
      visible.current = [start, end];
      load(start, end);
    },
    [load],
  );

  /**
   * The rows were reordered (`sort_result`): start again from its first
   * page, and reload the rows the grid shows (it asks for rows only when
   * it scrolls, and a sort does not scroll it).
   */
  const reset = useCallback(
    (first: IpcValue[][]) => {
      generation.current += 1;
      inFlight.current = new Set();
      loaded.current = new Set([0]);
      setBlocks(new Map([[0, first]]));
      if (visible.current) load(...visible.current);
    },
    [load],
  );

  return { row, requestRows, reset, error };
}
