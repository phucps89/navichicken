import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { commands, type FindMatch, type FindPart } from "@/ipc/bindings";
import { call, IpcErrorException } from "@/ipc/client";

/** Typing pauses this long before a search is sent. */
export const FIND_DEBOUNCE_MS = 200;

/** What the find bar looks for. */
export interface FindOptions {
  text: string;
  matchCase: boolean;
  /** Only this column; `null`: every column. */
  column: number | null;
}

/** How a cell takes part in the search: the current match, another match, or neither. */
export type FindMark = "current" | "match" | null;

const NO_OPTIONS: FindOptions = { text: "", matchCase: false, column: null };

interface Found {
  matches: FindMatch[];
  capped: boolean;
  /** The parts searched: positions name rows of these (in this order) only. */
  parts: FindPart[];
  /** The options searched (`optionsKey`): matches of another text are never shown. */
  key: string;
}

const optionsKey = (text: string, matchCase: boolean, column: number | null) => JSON.stringify([text, matchCase, column]);

const sameMatch = (a: FindMatch) => (b: FindMatch) => a.row === b.row && a.col === b.col;

/**
 * Whether positions over `searched` still name the same rows over `parts`:
 * they start with the same results in the same orders (more pages loaded
 * since keep them; a sort or a reload does not).
 */
function stillValid(searched: FindPart[], parts: FindPart[] | undefined): boolean {
  return (
    parts !== undefined &&
    searched.length <= parts.length &&
    searched.every((p, i) => p.result_id === parts[i]!.result_id && p.generation === parts[i]!.generation)
  );
}

function isReordered(e: unknown): boolean {
  return e instanceof IpcErrorException && e.error.code === "run.result_reordered";
}

/**
 * Find in a grid's data (`find_in_results`): every buffered row of the
 * result (`parts`, in the order the grid shows), full values, not only the
 * rows on screen. A search is sent once typing pauses
 * ([`FIND_DEBOUNCE_MS`]); answers to older searches are dropped. Whenever
 * `parts` change (a sort, a reload, more pages loaded) the search runs
 * again, so match positions always name rows as shown. Until a search
 * answers, the matches found before are shown only for the same options and
 * only if their rows are still where they were (more pages loaded), never
 * for another text, after a sort or a reload. A failed search clears them.
 *
 * `reveal` is called with the match to show (scroll to and select): the
 * first one when an answer arrives for new options or for a new row order,
 * then on `next` / `previous` (wrapping around). An answer for the same
 * options over the same rows plus more pages keeps the current match when
 * it is still found.
 */
export function useGridFind(parts: FindPart[] | undefined, width: number, reveal: (m: FindMatch) => void) {
  const [open, setOpen] = useState(false);
  const [options, setOptions] = useState<FindOptions>(NO_OPTIONS);
  const [answer, setAnswer] = useState<Found | null>(null);
  const [currentAt, setCurrentAt] = useState<FindMatch | null>(null);
  const [error, setError] = useState<unknown>(null);
  // Bumped by every change of what to search (and by closing): older answers are dropped.
  const request = useRef(0);
  // The last answer: the next one keeps its current match only for the same
  // options over the same rows (plus more pages); otherwise it starts at its first.
  const lastAnswer = useRef<Found | null>(null);
  const revealRef = useRef(reveal);
  useEffect(() => {
    revealRef.current = reveal;
  });

  const partsKey = parts ? JSON.stringify(parts) : null;
  const column = options.column !== null && options.column < width ? options.column : null;
  const { text, matchCase } = options;

  useEffect(() => {
    const mine = ++request.current;
    if (!open || !parts || text === "") {
      lastAnswer.current = null;
      return;
    }
    const id = setTimeout(() => {
      const key = optionsKey(text, matchCase, column);
      call(commands.findInResults(parts, { text, match_case: matchCase, column })).then(
        (answer) => {
          if (mine !== request.current) return;
          const prev = lastAnswer.current;
          const keep = prev !== null && prev.key === key && stillValid(prev.parts, parts);
          const next = { ...answer, parts, key };
          lastAnswer.current = next;
          setAnswer(next);
          setError(null);
          const first = answer.matches[0] ?? null;
          setCurrentAt((at) => (keep && at && answer.matches.some(sameMatch(at)) ? at : first));
          if (!keep && first) revealRef.current(first);
        },
        (e: unknown) => {
          if (mine !== request.current) return;
          // A sort landed after `parts` were read: its new order is on its
          // way, and the search runs again with it.
          if (isReordered(e)) return;
          lastAnswer.current = null;
          setAnswer(null);
          setError(e);
        },
      );
    }, FIND_DEBOUNCE_MS);
    return () => clearTimeout(id);
    // `parts` is followed by its content (`partsKey`), not its identity.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, partsKey, text, matchCase, column]);

  // Shown while the bar is open, only for the options shown and only while
  // its positions name the rows shown (not for an older text, after a sort or
  // a reload: not until the new answer).
  const searching = open && text !== "";
  const found =
    searching && answer && answer.key === optionsKey(text, matchCase, column) && stillValid(answer.parts, parts)
      ? answer
      : null;
  const marks = useMemo(() => {
    const set = new Set<number>();
    for (const m of found?.matches ?? []) set.add(m.row * width + m.col);
    return set;
  }, [found, width]);
  const current = useMemo(() => {
    const i = found && currentAt ? found.matches.findIndex(sameMatch(currentAt)) : -1;
    return Math.max(0, i);
  }, [found, currentAt]);
  const currentMatch = found?.matches[current];

  const markOf = useCallback(
    (col: number, row: number): FindMark => {
      if (!marks.has(row * width + col)) return null;
      return currentMatch && currentMatch.row === row && currentMatch.col === col ? "current" : "match";
    },
    [marks, width, currentMatch],
  );

  const step = (delta: 1 | -1) => {
    const n = found?.matches.length ?? 0;
    if (!found || n === 0) return;
    const m = found.matches[(current + delta + n) % n];
    if (!m) return;
    setCurrentAt(m);
    revealRef.current(m);
  };

  return {
    open,
    options: { ...options, column },
    /** The matches of the last answer (`null`: no search shown). */
    found,
    /** Index of the current match in `found.matches`. */
    current,
    error: searching ? error : null,
    /** Opens the bar (it keeps the last search options). */
    show: useCallback(() => setOpen(true), []),
    /** Closes the bar and clears the highlights. */
    close: useCallback(() => setOpen(false), []),
    setOptions: useCallback((change: Partial<FindOptions>) => setOptions((o) => ({ ...o, ...change })), []),
    next: () => step(1),
    previous: () => step(-1),
    markOf,
  };
}

export type GridFind = ReturnType<typeof useGridFind>;
