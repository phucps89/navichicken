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
  const inFlight = useRef(new Set<number>());

  const row = useCallback(
    (index: number): IpcValue[] | undefined => blocks.get(Math.floor(index / BLOCK_ROWS))?.[index % BLOCK_ROWS],
    [blocks],
  );

  const requestRows = useCallback(
    (start: number, end: number) => {
      const last = Math.min(end, total - 1);
      for (let b = Math.floor(Math.max(0, start) / BLOCK_ROWS); b <= Math.floor(last / BLOCK_ROWS); b++) {
        if (blocks.has(b) || inFlight.current.has(b)) continue;
        inFlight.current.add(b);
        call(commands.fetchPage(resultId, b * BLOCK_ROWS, BLOCK_ROWS))
          .then((rows) => setBlocks((m) => new Map(m).set(b, rows)))
          .catch(setError)
          .finally(() => inFlight.current.delete(b));
      }
    },
    [blocks, resultId, total],
  );

  return { row, requestRows, error };
}
